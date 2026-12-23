//! 릴레이 웹소켓 연결 (`<relay>/node/ws`, 노드 토큰)
//!
//! 릴레이가 명령 대기열로 `web_session`을 보내면 붙고, 웹 세션이 하나도 없는 채로 `IDLE`이 지나면 닫는다.
//! 평소에는 열어 두지 않는다. 주고받는 것은 한 줄 JSON이다:
//! - 릴레이 → 데몬: `{t:"open", sid, user}` · `{t:"close", sid}` · `{t:"req", sid, id, method, path, body?}` · `{t:"cancel", sid, id}`
//! - 데몬 → 릴레이: `{t:"hello", version, protocol}` · `{t:"res", sid, id, status, body}` · `{t:"chunk", sid, id, body}` · `{t:"event", id, kind, data}`
//!
//! 콘솔 스트림(`…/console/stream`)은 한 요청에 콘솔 답을 `chunk`로 여러 번 보내고 끝에 `res`를 보낸다.
//! 대기열·실행 자리를 붙잡지 않고 세션마다 `STREAMS_PER_SESSION`개까지 연다. `cancel`·`close`·연결이 끊기면 멈춘다
//!
//! 이벤트는 세션을 가리지 않고 한 번 보내고, 릴레이가 그 PC의 세션들에 나눠 준다.

use super::exec;
use crate::ipc::{handlers::logs::EXPORT_MAX_BYTES, IPCServer};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig, Message};
use tokio_util::sync::CancellationToken;

/// 브라우저가 이 번호를 보고 지원하는 데몬인지 판단한다
pub const PROTOCOL: u32 = 1;
/// 세션이 없는 채로 이만큼 지나면 닫는다
const IDLE: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(60)
};
/// 한 세션이 함께 여는 콘솔 스트림 수
const STREAMS_PER_SESSION: usize = 8;
/// 열려 있는 콘솔 스트림: (세션, 요청 id) → 멈추는 토큰
#[derive(Default)]
struct Streams(HashMap<(String, String), CancellationToken>);

/// 스트림을 멈춘다. `id`가 없으면 그 세션의 것 모두
fn cancel_streams(streams: &mut Streams, sid: &str, id: Option<&Value>) {
    let id = id.map(Value::to_string);
    streams.0.retain(|(s, i), token| {
        let hit = s == sid && id.as_deref().is_none_or(|id| i == id);
        if hit {
            token.cancel();
        }
        !hit
    });
}

/// 연결을 살려 두는 ping 간격 (nginx·릴레이 유휴 끊김보다 짧게)
const PING: Duration = if cfg!(test) {
    Duration::from_millis(150)
} else {
    Duration::from_secs(25)
};
/// 릴레이 연결과 작은 프레임 송신의 제한 시간
const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// 동시에 실행하는 원격 요청 수
const IN_FLIGHT: usize = 8;
/// 실행 중과 기다리는 요청을 합한 상한. 넘치면 쌓지 않고 바로 `remote_busy`로 답한다
const QUEUED: usize = 32;
/// 한 메시지 상한. 로그 내보내기 본문과 JSON 필드를 함께 담을 수 있다
const MAX_MESSAGE: usize = 16 << 20;
/// 세션이 남은 채 끊기면 다시 붙어 보는 시간: 릴레이가 끊긴 PC의 웹 세션을 쥐고 기다리는 시간(`WEB_GRACE_MS`)과 같다
const RECONNECT_FOR: Duration = Duration::from_secs(30);
/// 다시 붙기 간격 (1초부터 두 배씩, 이만큼까지)
const RECONNECT_MAX_WAIT: Duration = Duration::from_secs(8);

/// `failures`번째 다시 붙기 전 대기. 끊긴 지 `RECONNECT_FOR`가 지났으면 None (릴레이가 세션을 끝냈다)
fn reconnect_wait(failures: u32, dropped_for: Duration) -> Option<Duration> {
    let left = RECONNECT_FOR.checked_sub(dropped_for).filter(|left| !left.is_zero())?;
    Some(crate::utils::exp_backoff(Duration::from_secs(1), RECONNECT_MAX_WAIT, failures).min(left))
}

static RUNNING: Mutex<Option<CancellationToken>> = Mutex::new(None);

/// 연결은 프로세스에 하나라서, 그것을 여는 시험은 하나씩 돈다
#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 연결이 없으면 연다. 이미 있으면 그대로 둔다 (릴레이는 새 세션마다 `web_session`을 보낸다)
pub fn ensure(server: IPCServer, relay_base: &str, token: &str) {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running.as_ref().is_some_and(|c| !c.is_cancelled()) {
        return;
    }
    let cancel = CancellationToken::new();
    *running = Some(cancel.clone());
    let url = ws_url(relay_base);
    let token = token.to_string();
    tokio::spawn(async move {
        let mut failures = 0;
        let mut dropped_at = std::time::Instant::now();
        while !cancel.is_cancelled() {
            match connect_once(&server, &url, &token, &cancel, &mut failures).await {
                Ok(Ended::Idle) | Ok(Ended::Cancelled) => break,
                Ok(Ended::Dropped) | Err(_) => {
                    // 붙었다가 끊겼으면(`connect_once`가 실패 수를 0으로 되돌렸다) 그때부터 다시 잰다
                    if failures == 0 {
                        dropped_at = std::time::Instant::now();
                    }
                    let Some(wait) = reconnect_wait(failures + 1, dropped_at.elapsed()) else { break };
                    failures += 1;
                    // 기다리는 중에 멈추면 다시 붙지 않는다
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
        cancel.cancel();
    });
}

/// 연결을 닫는다 (릴레이 연결 해제·토큰 교체 때)
pub fn stop() {
    if let Some(cancel) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        cancel.cancel();
    }
}

/// `https://relay` → `wss://relay/node/ws` (모의 릴레이는 http → ws)
pub fn ws_url(relay_base: &str) -> String {
    let base = relay_base.trim_end_matches('/');
    let base = base
        .strip_prefix("https://")
        .map(|r| format!("wss://{r}"))
        .or_else(|| base.strip_prefix("http://").map(|r| format!("ws://{r}")));
    format!("{}/node/ws", base.unwrap_or_else(|| relay_base.to_string()))
}

/// 웹으로 보내는 이벤트. 화면은 목록을 다시 읽을 때만 쓰므로 종류와 인스턴스 id만 담는다
/// (경로·콘솔 줄·오류 원문은 PC 밖으로 내보내지 않는다). `notices.changed`는 종 패널이 알림함을 다시 읽게 한다
fn web_event(event: &crate::events::Event) -> Option<Value> {
    let kind = event.kind.as_str();
    if !(kind.starts_with("instance.") || kind.starts_with("module.") || kind == "action.run" || kind == crate::notices::CHANGED) {
        return None;
    }
    let mut data = serde_json::Map::new();
    if let Some(id) = event.data.get("instanceId").filter(|v| v.is_string()) {
        data.insert("instanceId".into(), id.clone());
    }
    Some(json!({ "t": "event", "id": event.id, "kind": kind, "data": data }))
}

#[derive(Debug, PartialEq)]
enum Ended {
    Idle,
    Cancelled,
    /// 세션이 남은 채 끊겼다
    Dropped,
}

/// 한 프레임을 다 쓸 때까지의 제한이다. 큰 응답은 크기에 비례해 웹 로그 내보내기의 60초까지 허용한다
fn send_timeout(bytes: usize) -> Duration {
    let seconds = (bytes.min(EXPORT_MAX_BYTES) * 60).div_ceil(EXPORT_MAX_BYTES);
    IO_TIMEOUT.max(Duration::from_secs(seconds as u64))
}

/// 연결 중이거나 송신이 막힌 동안에도 중단할 수 있다
async fn socket_io<T, E: std::fmt::Display>(
    cancel: &CancellationToken,
    timeout: Duration,
    operation: impl Future<Output = Result<T, E>>,
) -> Result<Option<T>, String> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Ok(None),
        result = tokio::time::timeout(timeout, operation) => {
            result.map_err(|e| e.to_string())?.map(Some).map_err(|e| e.to_string())
        }
    }
}

async fn connect_once(
    server: &IPCServer,
    url: &str,
    token: &str,
    cancel: &CancellationToken,
    failures: &mut u32,
) -> Result<Ended, String> {
    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    let auth = format!("Bearer {token}").parse().map_err(|_| "bad token".to_string())?;
    request.headers_mut().insert("Authorization", auth);
    request.headers_mut().insert(
        "X-Saba-Client",
        tokio_tungstenite::tungstenite::http::HeaderValue::from_static("1"),
    );
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let tls = saba_chan_updater_lib::tls::client_config().map_err(|e| e.to_string())?;
    let connector = tokio_tungstenite::Connector::Rustls(tls);
    let connect = tokio_tungstenite::connect_async_tls_with_config(request, Some(config), false, Some(connector));
    let Some((socket, _)) = socket_io(cancel, IO_TIMEOUT, connect).await? else {
        return Ok(Ended::Cancelled);
    };
    let (mut sink, mut stream) = socket.split();

    let hello = json!({ "t": "hello", "version": crate::relay_agent::AGENT_VERSION, "protocol": PROTOCOL });
    if socket_io(cancel, IO_TIMEOUT, sink.send(Message::Text(hello.to_string().into()))).await?.is_none() {
        return Ok(Ended::Cancelled);
    }
    // 붙었으니 다시 붙기 횟수를 새로 센다 (몇 시간 붙어 있던 연결이 예전 끊김 때문에 포기하지 않게)
    *failures = 0;

    let (out_tx, mut out_rx) = replies();
    let mut sessions = HashMap::new();
    let queue = Arc::new(Semaphore::new(QUEUED));
    let slots = Arc::new(Semaphore::new(IN_FLIGHT));
    let mut streams = Streams::default();
    let mut events = crate::events::bus().subscribe(None).rx;
    let ping = tokio::time::sleep(PING);
    tokio::pin!(ping);
    let mut awaiting_pong = false;
    let idle = tokio::time::sleep(IDLE);
    tokio::pin!(idle);

    loop {
        let message = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = tokio::time::timeout(Duration::from_secs(1), sink.send(Message::Close(None))).await;
                return Ok(Ended::Cancelled);
            }
            () = &mut idle, if sessions.is_empty() => {
                let _ = socket_io(cancel, IO_TIMEOUT, sink.send(Message::Close(None))).await;
                return Ok(Ended::Idle);
            }
            () = &mut ping => {
                // 절전으로 다음 틱까지 놓쳤다면, 밀린 틱을 소진하지 말고 한 번 새로 묻는다.
                if awaiting_pong && !sessions.is_empty() && ping.deadline().elapsed() < PING {
                    return Ok(Ended::Dropped);
                }
                Message::Ping(Default::default())
            }
            Some(out) = next_reply(&mut out_rx, &mut streams) => Message::Text(out.to_string().into()),
            event = events.recv() => {
                let frame = match event {
                    Ok(e) => match web_event(&e) {
                        Some(frame) => frame,
                        None => continue,
                    },
                    // 뒤처졌다: 브라우저가 목록을 다시 읽게 한다
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => json!({ "t": "event", "kind": "resync", "data": {} }),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => continue,
                };
                Message::Text(frame.to_string().into())
            }
            msg = stream.next() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Pong(_))) => {
                        awaiting_pong = false;
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        let live = !sessions.is_empty();
                        return Ok(if live { Ended::Dropped } else { Ended::Idle });
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.to_string()),
                };
                let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                let sid = frame.get("sid").and_then(Value::as_str).unwrap_or_default().to_string();
                match frame.get("t").and_then(Value::as_str) {
                    Some("open") if !sid.is_empty() => {
                        let user = frame.get("user").and_then(Value::as_str).map(str::to_string);
                        sessions.insert(sid, user);
                        continue;
                    }
                    Some("cancel") => {
                        cancel_streams(&mut streams, &sid, frame.get("id"));
                        continue;
                    }
                    Some("close") => {
                        cancel_streams(&mut streams, &sid, None);
                        sessions.remove(&sid);
                        if sessions.is_empty() {
                            idle.as_mut().reset(tokio::time::Instant::now() + IDLE);
                        }
                        continue;
                    }
                    Some("req") => {
                        // 열지 않은 세션의 요청은 받지 않는다 (릴레이가 세션을 연 뒤에만 보낸다)
                        let Some(user) = sessions.get(&sid) else { continue };
                        let Some(busy) = dispatch(server, &frame, sid, user.clone(), &out_tx, &queue, &slots, &mut streams) else { continue };
                        Message::Text(busy.to_string().into())
                    }
                    _ => continue,
                }
            }
        };
        let is_ping = message.is_ping();
        let write_started = awaiting_pong.then(tokio::time::Instant::now);
        if socket_io(cancel, send_timeout(message.len()), sink.send(message))
            .await?
            .is_none()
        {
            return Ok(Ended::Cancelled);
        }
        if is_ping {
            // Ping을 다 보낸 뒤부터 한 주기 동안만 Pong을 기다린다.
            awaiting_pong = true;
            ping.as_mut().reset(tokio::time::Instant::now() + PING);
        } else if write_started.is_some_and(|start| start.elapsed() >= PING) {
            // 큰 로그를 쓰느라 한 주기 내내 수신을 못 했다. 바로 끊지 않고 새 Ping으로 확인한다.
            awaiting_pong = false;
        }
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        for token in self.0.values() {
            token.cancel();
        }
    }
}

enum Reply {
    Response(Value),
    Chunk(Value, CancellationToken),
    End(Value, CancellationToken, (String, String)),
}

/// 송신 큐가 차면 요청 작업과 스트림이 기다린다. 소켓보다 빨리 답을 쌓지 않는다
fn replies() -> (mpsc::Sender<Reply>, mpsc::Receiver<Reply>) {
    mpsc::channel(IN_FLIGHT)
}

/// 거둔 스트림의 대기 중인 조각과 끝 답은 같은 id의 새 스트림으로 보내지 않는다
async fn next_reply(rx: &mut mpsc::Receiver<Reply>, streams: &mut Streams) -> Option<Value> {
    while let Some(reply) = rx.recv().await {
        match reply {
            Reply::Response(frame) => return Some(frame),
            Reply::Chunk(frame, token) if !token.is_cancelled() => return Some(frame),
            Reply::End(frame, token, key) if !token.is_cancelled() => {
                streams.0.remove(&key);
                return Some(frame);
            }
            _ => {}
        }
    }
    None
}

/// 요청 한 건을 대기열에 넣는다. 자리가 없으면 바로 바쁘다고 답한다. 콘솔 스트림은 대기열 밖에서 연다
#[allow(clippy::too_many_arguments)]
fn dispatch(
    server: &IPCServer,
    frame: &Value,
    sid: String,
    user: Option<String>,
    out: &mpsc::Sender<Reply>,
    queue: &Arc<Semaphore>,
    slots: &Arc<Semaphore>,
    streams: &mut Streams,
) -> Option<Value> {
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    // 이 호출자가 송신 큐를 비운다. 429까지 같은 큐에서 자리를 기다리면 교착된다
    let busy = || json!({
        "t": "res", "sid": sid, "id": id, "status": 429,
        "body": { "success": false, "error": "Too many requests", "error_code": "remote_busy" }
    });
    let req = request_of(frame);
    if exec::is_stream(&req) {
        let token = CancellationToken::new();
        let key = (sid.clone(), id.to_string());
        if let Some(previous) = streams.0.get(&key) {
            previous.cancel();
        } else if streams.0.keys().filter(|(s, _)| *s == sid).count() >= STREAMS_PER_SESSION {
            return Some(busy());
        }
        streams.0.insert(key.clone(), token.clone());
        let (server, out) = (server.clone(), out.clone());
        tokio::spawn(async move {
            let chunk = |body: Value| async {
                let mut frame = json!({ "t": "chunk", "sid": sid, "id": id });
                frame["body"] = body;
                out.send(Reply::Chunk(frame, token.clone())).await.is_ok()
            };
            // 라우터를 기다리거나 송신 큐가 꽉 찼을 때도 취소가 먼저다
            tokio::select! {
                biased;
                _ = token.cancelled() => {}
                _ = async {
                    if let Some(res) = exec::stream(&server, req, user, chunk).await {
                        let mut frame = json!({ "t": "res", "sid": sid, "id": id, "status": res.status });
                        frame["body"] = res.body;
                        let _ = out.send(Reply::End(frame, token.clone(), key)).await;
                    }
                } => {}
            }
        });
        return None;
    }
    let Ok(place) = queue.clone().try_acquire_owned() else {
        return Some(busy());
    };
    let (server, out, slots) = (server.clone(), out.clone(), slots.clone());
    tokio::spawn(async move {
        let _place = place;
        let Ok(_slot) = (tokio::select! {
            biased;
            _ = out.closed() => return,
            slot = slots.acquire_owned() => slot,
        }) else { return };
        let res = exec::run(&server, req, user).await;
        let mut frame = json!({ "t": "res", "sid": sid, "id": id, "status": res.status });
        frame["body"] = res.body;
        let _ = out.send(Reply::Response(frame)).await;
    });
    None
}

fn request_of(frame: &Value) -> exec::Request {
    exec::Request {
        method: frame
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        path: frame
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        body: frame.get("body").cloned().filter(|b| !b.is_null()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::handshake::server::{Request as HsRequest, Response as HsResponse};

    async fn server(tmp: &std::path::Path) -> IPCServer {
        crate::ipc::auth::ensure_test_token();
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(
            tmp.join("modules").to_str().unwrap(),
            tmp.join("instances").to_str().unwrap(),
        );
        sup.initialize().await.unwrap();
        IPCServer::new(
            std::sync::Arc::new(tokio::sync::RwLock::new(sup)),
            "127.0.0.1:0",
            crate::daemon_log::DaemonLogBuffer::new(),
        )
    }

    #[test]
    fn web_events_carry_only_the_kind_and_instance() {
        let event = |kind: &str, data: Value| crate::events::Event { id: 9, kind: kind.into(), data, replay: false };
        let exit = event(
            "instance.exit",
            json!({ "at": 1, "instanceId": "i1", "evidence": "console: C:/Users/me/crash.txt" }),
        );
        assert_eq!(
            web_event(&exit),
            Some(json!({ "t": "event", "id": 9, "kind": "instance.exit", "data": { "instanceId": "i1" } }))
        );
        assert!(web_event(&event("module.installed", json!({ "path": "C:/x" }))).is_some());
        // 화면이 쓰지 않는 이벤트는 보내지 않는다 (백업 오류 원문 등)
        assert_eq!(web_event(&event("backup.done", json!({ "error": "C:/x" }))), None);
        // 알림함이 바뀌면 종 패널이 다시 읽는다 (예약 백업 실패처럼 위 종류가 아닌 이벤트로 바뀐 것도)
        assert_eq!(
            web_event(&event("notices.changed", json!({ "unread": 2 }))),
            Some(json!({ "t": "event", "id": 9, "kind": "notices.changed", "data": {} }))
        );
    }

    /// 세션이 남은 채 끊기면 릴레이가 세션을 쥐고 기다리는 동안(30초) 계속 다시 붙어 보고, 그 뒤에는 그만둔다
    #[test]
    fn reconnects_keep_trying_for_the_relay_grace() {
        assert_eq!(reconnect_wait(1, Duration::ZERO), Some(Duration::from_secs(1)));
        let mut waited = Duration::ZERO;
        let mut failures = 0;
        while let Some(wait) = reconnect_wait(failures + 1, waited) {
            failures += 1;
            waited += wait;
        }
        assert!(waited >= Duration::from_secs(30) && failures > 3, "{failures} tries over {waited:?}");
        assert_eq!(reconnect_wait(failures + 1, Duration::from_secs(31)), None);
    }

    #[test]
    fn large_log_exports_get_the_web_clients_send_window() {
        assert_eq!(send_timeout(1024), Duration::from_secs(15));
        assert_eq!(send_timeout(EXPORT_MAX_BYTES / 2), Duration::from_secs(30));
        assert_eq!(send_timeout(EXPORT_MAX_BYTES), Duration::from_secs(60));
        assert_eq!(send_timeout(MAX_MESSAGE), Duration::from_secs(60));
    }

    #[test]
    fn relay_urls_become_websocket_urls() {
        assert_eq!(ws_url("https://saba.example/"), "wss://saba.example/node/ws");
        assert_eq!(ws_url("http://127.0.0.1:9000"), "ws://127.0.0.1:9000/node/ws");
    }

    async fn next_frame<S>(stream: &mut S) -> Value
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("frame in time")
            {
                Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).unwrap(),
                Some(Ok(Message::Close(_))) | None => return json!({ "t": "closed" }),
                Some(Ok(_)) => continue,
                Some(Err(e)) => panic!("{e}"),
            }
        }
    }

    /// 모의 릴레이: 노드 토큰을 확인하고, 세션을 열어 요청 하나를 보내고, 이벤트를 받고, 닫으면 데몬이 끊는다
    #[tokio::test]
    async fn serves_a_web_session_through_the_relay() {
        let _one = TEST_LOCK.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let relay = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut auth = None;
            let ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &HsRequest, res: HsResponse| {
                auth = req
                    .headers()
                    .get("Authorization")
                    .map(|v| v.to_str().unwrap().to_string());
                assert_eq!(req.uri().path(), "/node/ws");
                // 운영 nginx 는 데몬 경로에 X-Saba-Client 를 요구한다
                assert_eq!(
                    req.headers().get("X-Saba-Client").map(|v| v.as_bytes()),
                    Some(&b"1"[..])
                );
                Ok(res)
            })
            .await
            .unwrap();
            let (mut sink, mut stream) = ws.split();
            let hello = next_frame(&mut stream).await;
            sink.send(Message::Text(
                json!({ "t": "open", "sid": "s1", "user": "u1" }).to_string().into(),
            ))
            .await
            .unwrap();
            // 열지 않은 세션의 요청은 답하지 않는다
            sink.send(Message::Text(
                json!({ "t": "req", "sid": "nope", "id": 1, "method": "GET", "path": "/api/instances" }).to_string().into(),
            ))
            .await
            .unwrap();
            sink.send(Message::Text(
                json!({ "t": "req", "sid": "s1", "id": 2, "method": "GET", "path": "/api/config/node-token" })
                    .to_string().into(),
            ))
            .await
            .unwrap();
            sink.send(Message::Text(
                json!({ "t": "req", "sid": "s1", "id": 3, "method": "GET", "path": "/api/instances" }).to_string().into(),
            ))
            .await
            .unwrap();
            let mut answers = HashMap::new();
            let mut saw_event = false;
            while answers.len() < 2 || !saw_event {
                let frame = next_frame(&mut stream).await;
                match frame["t"].as_str() {
                    Some("res") => {
                        answers.insert(frame["id"].as_i64().unwrap(), frame);
                        if answers.len() == 2 {
                            crate::events::emit("instance.remote_test", json!({ "instanceId": "i1", "path": "C:/x" }));
                        }
                    }
                    Some("event") if frame["kind"] == "instance.remote_test" => {
                        assert_eq!(frame["data"], json!({ "instanceId": "i1" }), "no paths in web events");
                        saw_event = true;
                    }
                    _ => {}
                }
            }
            sink.send(Message::Text(json!({ "t": "close", "sid": "s1" }).to_string().into()))
                .await
                .unwrap();
            // 다른 시험이 낸 이벤트가 끼어들 수 있다 (버스는 프로세스에 하나)
            let after_close = loop {
                let frame = next_frame(&mut stream).await;
                if frame["t"] != "event" {
                    break frame;
                }
            };
            (auth, hello, answers, after_close)
        });

        ensure(server.clone(), &base, "sbn_host.secret");
        let (auth, hello, answers, after_close) = tokio::time::timeout(Duration::from_secs(10), relay)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(auth.as_deref(), Some("Bearer sbn_host.secret"));
        assert_eq!(hello["t"], "hello");
        assert_eq!(hello["protocol"], PROTOCOL);
        assert!(!answers.contains_key(&1), "request for an unopened session is dropped");
        assert_eq!(answers[&2]["status"], 403);
        assert_eq!(answers[&2]["body"]["error_code"], "remote_not_allowed");
        assert_eq!(answers[&3]["status"], 200);
        assert_eq!(answers[&3]["sid"], "s1");
        assert_eq!(
            after_close["t"], "closed",
            "the daemon hangs up once no session is left"
        );
        stop();
    }

    /// 대기열이 차면 요청을 쌓지 않고 바로 바쁘다고 답한다
    #[tokio::test]
    async fn requests_beyond_the_queue_are_answered_busy() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let (out_tx, _out_rx) = replies();
        let queue = Arc::new(Semaphore::new(0));
        let slots = Arc::new(Semaphore::new(IN_FLIGHT));
        let frame = json!({ "t": "req", "sid": "s1", "id": 7, "method": "GET", "path": "/health" });
        let res = dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, &mut Streams::default()).unwrap();
        assert_eq!(res["id"], 7);
        assert_eq!(res["status"], 429);
        assert_eq!(res["body"]["error_code"], "remote_busy");
    }

    async fn recv(rx: &mut mpsc::Receiver<Reply>, streams: &mut Streams, ms: u64) -> Option<Value> {
        tokio::time::timeout(Duration::from_millis(ms), next_reply(rx, streams)).await.ok().flatten()
    }

    /// 콘솔 스트림은 답을 조각(chunk)으로 흘려보내고, 대기열·실행 자리를 붙잡지 않으며, 거두면(cancel) 멈춘다
    #[tokio::test]
    async fn a_console_stream_is_sent_in_chunks_until_it_is_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        server.daemon_log_buffer.push("INFO".into(), "t".into(), "hello stream".into());
        let (out_tx, mut out_rx) = replies();
        // 대기열이 꽉 차 있어도 스트림은 연다
        let queue = Arc::new(Semaphore::new(0));
        let slots = Arc::new(Semaphore::new(0));
        let mut streams = Streams::default();
        let frame = json!({ "t": "req", "sid": "s1", "id": 4, "method": "GET", "path": "/api/daemon/console/stream" });
        assert!(dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, &mut streams).is_none());
        let first = recv(&mut out_rx, &mut streams, 2000).await.expect("first chunk");
        assert_eq!((first["t"].as_str(), first["sid"].as_str(), first["id"].as_i64()), (Some("chunk"), Some("s1"), Some(4)));
        assert!(first["body"]["lines"].to_string().contains("hello stream"), "{first}");

        server.daemon_log_buffer.push("INFO".into(), "t".into(), "second".into());
        let next = recv(&mut out_rx, &mut streams, 2000).await.expect("next chunk");
        assert!(next["body"]["lines"].to_string().contains("second") && !next["body"]["lines"].to_string().contains("hello stream"));

        cancel_streams(&mut streams, "s1", Some(&json!(4)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        server.daemon_log_buffer.push("INFO".into(), "t".into(), "after cancel".into());
        assert!(recv(&mut out_rx, &mut streams, 300).await.is_none(), "a cancelled stream sends nothing more");
    }

    #[tokio::test]
    async fn cancelling_a_repeated_stream_id_stops_all_output() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let (out_tx, mut out_rx) = replies();
        let (queue, slots) = (Arc::new(Semaphore::new(QUEUED)), Arc::new(Semaphore::new(IN_FLIGHT)));
        let mut streams = Streams::default();
        let frame = json!({ "t": "req", "sid": "s1", "id": 4, "method": "GET", "path": "/api/daemon/console/stream" });
        let open = |streams: &mut Streams| dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, streams);
        assert!(open(&mut streams).is_none());
        assert_eq!(recv(&mut out_rx, &mut streams, 2000).await.unwrap()["t"], "chunk");
        server.daemon_log_buffer.push("INFO".into(), "t".into(), "queued before cancel".into());
        tokio::time::timeout(Duration::from_secs(2), async {
            while out_rx.is_empty() {
                tokio::task::yield_now().await;
            }
        }).await.expect("queued chunk");
        assert!(open(&mut streams).is_none());
        cancel_streams(&mut streams, "s1", Some(&json!(4)));
        server.daemon_log_buffer.push("INFO".into(), "t".into(), "after duplicate cancel".into());
        drop(out_tx);
        let reply = tokio::time::timeout(Duration::from_secs(1), next_reply(&mut out_rx, &mut streams))
            .await
            .expect("both subscriptions must exit");
        assert!(reply.is_none(), "a cancelled subscription still sent output");
    }

    #[tokio::test]
    async fn a_disconnected_relay_releases_waiting_requests_without_a_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let (out_tx, out_rx) = replies();
        let queue = Arc::new(Semaphore::new(1));
        let slots = Arc::new(Semaphore::new(0));
        let frame = json!({ "id": 1, "method": "GET", "path": "/health" });
        assert!(dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, &mut Streams::default()).is_none());
        assert_eq!(queue.available_permits(), 0);
        drop(out_rx);
        let _released = tokio::time::timeout(Duration::from_secs(1), queue.acquire())
            .await
            .expect("a queued request must exit when the relay disconnects")
            .unwrap();
    }

    #[tokio::test]
    async fn a_slow_relay_limits_pending_responses_without_losing_them() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let (out_tx, mut out_rx) = replies();
        let (queue, slots) = (Arc::new(Semaphore::new(QUEUED)), Arc::new(Semaphore::new(IN_FLIGHT)));
        let mut streams = Streams::default();
        for id in 0..QUEUED {
            let frame = json!({ "id": id, "method": "GET", "path": "/api/config/node-token" });
            assert!(dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, &mut streams).is_none());
        }
        tokio::task::yield_now().await;
        assert!(out_rx.len() <= IN_FLIGHT, "pending replies: {}", out_rx.len());
        let mut answers = Vec::new();
        for _ in 0..QUEUED {
            let reply = recv(&mut out_rx, &mut streams, 1000).await.expect("each accepted request gets a reply");
            answers.push(reply["id"].as_u64().unwrap() as usize);
        }
        answers.sort_unstable();
        assert_eq!(answers, (0..QUEUED).collect::<Vec<_>>());
    }

    /// 세션이 닫히면 그 세션의 스트림도 멈춘다
    #[tokio::test]
    async fn closing_a_session_stops_its_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let (out_tx, mut out_rx) = replies();
        let (queue, slots) = (Arc::new(Semaphore::new(QUEUED)), Arc::new(Semaphore::new(IN_FLIGHT)));
        let mut streams = Streams::default();
        let frame = json!({ "t": "req", "sid": "s1", "id": 1, "method": "GET", "path": "/api/daemon/console/stream" });
        assert!(dispatch(&server, &frame, "s1".into(), None, &out_tx, &queue, &slots, &mut streams).is_none());
        tokio::time::timeout(Duration::from_secs(2), out_rx.recv()).await.unwrap().unwrap();
        cancel_streams(&mut streams, "s1", None);
        tokio::time::sleep(Duration::from_millis(50)).await;
        server.daemon_log_buffer.push("INFO".into(), "t".into(), "after close".into());
        assert!(tokio::time::timeout(Duration::from_millis(300), out_rx.recv()).await.is_err());
    }

    #[tokio::test]
    async fn stopping_interrupts_an_unanswered_websocket_handshake() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/node/ws", listener.local_addr().unwrap());
        let cancel = CancellationToken::new();
        let mut failures = 0;
        let connect = connect_once(&server, &url, "test", &cancel, &mut failures);
        tokio::pin!(connect);
        let (_tcp, _) = tokio::select! {
            accepted = listener.accept() => accepted.unwrap(),
            result = &mut connect => panic!("unexpected handshake result: {result:?}"),
        };
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), connect).await.expect("stop must interrupt connect");
        assert_eq!(result, Ok(Ended::Cancelled));
    }

    #[tokio::test]
    async fn an_open_session_stays_connected_until_the_relay_stops_answering_pings() {
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/node/ws", listener.local_addr().unwrap());
        let cancel = CancellationToken::new();
        let mut failures = 0;
        let link = connect_once(&server, &url, "test", &cancel, &mut failures);
        tokio::pin!(link);
        let open = async {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut relay = tokio_tungstenite::accept_async(tcp).await.unwrap();
            assert_eq!(next_frame(&mut relay).await["t"], "hello");
            relay
                .send(Message::Text(json!({ "t": "open", "sid": "s1" }).to_string().into()))
                .await
                .unwrap();
            relay
        };
        let mut relay = tokio::select! {
            result = &mut link => panic!("unexpected disconnect: {result:?}"),
            relay = tokio::time::timeout(Duration::from_secs(3), open) => relay.unwrap(),
        };

        for round in 1..=3 {
            loop {
                let frame = tokio::select! {
                    result = &mut link => panic!("unexpected disconnect before ping {round}: {result:?}"),
                    frame = tokio::time::timeout(Duration::from_secs(3), relay.next()) => frame.unwrap(),
                };
                match frame {
                    Some(Ok(Message::Ping(_))) => break,
                    Some(Ok(Message::Text(_))) => continue, // 다른 시험이 보낸 이벤트
                    other => panic!("expected ping {round}, got {other:?}"),
                }
            }
            if round == 2 {
                // 절전·대형 로그 송신 중에는 루프가 여러 틱 동안 Pong을 읽지 못한다.
                tokio::time::sleep(PING * 3).await;
                assert!(
                    tokio::time::timeout(PING / 3, &mut link).await.is_err(),
                    "disconnect on resume"
                );
            }
            relay.flush().await.unwrap();
        }
        // 단방향 끊김: 릴레이에서 Ping은 오지만 데몬이 보낸 Ping을 읽지 않아 Pong은 오지 않는다.
        let ended = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                tokio::select! {
                    result = &mut link => break result,
                    () = tokio::time::sleep(PING / 3) => relay.send(Message::Ping(Default::default())).await.unwrap(),
                }
            }
        })
        .await
        .expect("missing pong must trigger reconnect");
        assert_eq!(ended, Ok(Ended::Dropped));
    }

    /// 다시 붙기를 기다리는 중에 멈추면 더 붙지 않는다
    #[tokio::test]
    async fn stop_during_backoff_does_not_reconnect() {
        let _one = TEST_LOCK.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let server = server(tmp.path()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            // 웹소켓이 아닌 상대: 받자마자 끊어서 연결 실패로 만든다
            while let Ok((tcp, _)) = listener.accept().await {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(tcp);
            }
        });
        ensure(server, &base, "sbn_host.secret");
        while accepted.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
