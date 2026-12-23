//! 포트포워딩 확인: 친구가 밖에서 이 PC의 게임 서버에 닿는지 릴레이가 대신 접속해 본다
//!
//! 확인할 포트는 모듈이 `[[settings.fields]] public = "tcp" | "udp" | "both"`로 선언한 것뿐이다 (게임 이름으로 나누지 않는다).
//! 1. 서버가 꺼져 있으면 그 포트에 잠깐 시험 리스너를 연다. 켜져 있으면 게임이 연 포트를 그대로 쓴다.
//! 2. 릴레이 `POST /api/port-check`에 일회용 확인값(nonce)과 포트를 보낸다. 릴레이는 요청이 온 공인 주소의 그 포트로만 보낸다.
//!    PC의 공개 주소(도메인·IP, `remote_daemon::configured_address`)를 정했으면 `host`로 싣는다. 릴레이는 그 주소가 이 PC를 가리킬 때만 보내고,
//!    아니면 `hostResult`(mismatch·unresolved)만 답한다 → 판정 `host_mismatch`·`host_unresolved`
//! 3. 시험 리스너가 확인값을 받았으면 열림. 켜진 서버의 TCP는 릴레이의 접속 결과로, 켜진 서버의 UDP는 알 수 없음(서버를 끄면 확인된다).
//!
//! 공유기가 공인 주소를 받지 못한 경우(CGNAT)는 UPnP로 공유기가 아는 바깥 주소를 물어 릴레이가 본 주소와 견준다.
//! 시험 리스너를 여는 동안 같은 인스턴스의 시작은 기다리고, 시작하는 중인 인스턴스의 포트는 잡지 않는다 (`begin_start`). 결과는 인스턴스마다 마지막 한 번을 메모리에 둔다.

use crate::instance::ServerInstance;
use crate::module_loader::ModuleSettings;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

/// 확인값을 보낸 뒤 시험 리스너가 받기를 기다리는 시간 (릴레이는 TCP를 다 보낸 뒤에 답한다)
const RECEIVE_GRACE: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_millis(1500) };
/// 방화벽 설정 읽기를 기다리는 최대 시간
const FIREWALL_READ_LIMIT: Duration = Duration::from_secs(10);
/// 릴레이 요청 시간 (릴레이의 TCP 접속 한도 3초 + 여유)
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
/// 한 번에 확인하는 포트 수 (릴레이 `MAX_PORTS`와 같다)
pub const MAX_PORTS: usize = 16;
/// 데몬이 켜진 뒤 자동 확인까지 (자동 시작하는 서버가 먼저 포트를 열게)
const BOOT_DELAY: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

/// module.toml 설정 필드의 `public` 값 → 프로토콜
pub fn protocols_of(public: &str) -> Option<&'static [Protocol]> {
    match public {
        "tcp" => Some(&[Protocol::Tcp]),
        "udp" => Some(&[Protocol::Udp]),
        "both" => Some(&[Protocol::Tcp, Protocol::Udp]),
        _ => None,
    }
}

/// 밖에 여는 포트 하나
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicPort {
    /// 설정 필드 이름
    pub field: String,
    pub port: u16,
    pub protocol: Protocol,
}

fn as_port(v: &Value) -> Option<u16> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .and_then(|p| u16::try_from(p).ok())
    .filter(|p| *p > 0)
}

/// 이 인스턴스가 밖에 여는 포트: `public`을 선언한 설정 필드의 값 (인스턴스 값, 없으면 모듈 기본값)
pub fn public_ports(instance: &ServerInstance, settings: Option<&ModuleSettings>) -> Vec<PublicPort> {
    let mut out = Vec::new();
    for field in settings.map(|s| s.fields.as_slice()).unwrap_or_default() {
        let Some(protocols) = field.public.as_deref().and_then(protocols_of) else { continue };
        let core = if field.name == "port" { instance.port } else { None };
        let value = core
            .or_else(|| instance.module_settings.get(&field.name).and_then(as_port))
            .or_else(|| field.default.as_ref().and_then(|d| serde_json::to_value(d).ok()).as_ref().and_then(as_port));
        let Some(port) = value else { continue };
        for &protocol in protocols {
            out.push(PublicPort { field: field.name.clone(), port, protocol });
        }
    }
    out
}

/// 확인할 인스턴스 하나
#[derive(Debug, Clone)]
pub struct Target {
    pub instance_id: String,
    pub running: bool,
    pub ports: Vec<PublicPort>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortStatus {
    Open,
    Closed,
    /// 켜진 서버의 UDP: 게임이 답하지 않아 알 수 없다 (서버를 끄면 확인된다). 릴레이가 공인 주소를 보지 못했을 때도
    Unknown,
    /// 서버가 꺼져 있는데 다른 프로그램이 그 포트를 쓰고 있다
    InUse,
    /// 닿지 않았고, 이 PC 방화벽(Windows)이 그 포트로 들어오는 연결을 막는다
    Firewall,
    /// 닿지 않았고, 이 PC 방화벽은 허용한다: 공유기에서 포트포워딩되지 않았다
    Router,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortResult {
    pub field: String,
    pub port: u16,
    pub protocol: Protocol,
    pub status: PortStatus,
}

/// 공유기와 공인 주소
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Nat {
    /// 이 PC에 공인 주소가 바로 있다
    Direct,
    /// 공유기가 공인 주소를 받았다 (포트포워딩하면 된다)
    Router,
    /// 공유기가 받은 바깥 주소가 통신사 공유 대역이거나 릴레이가 본 주소와 다르다: 포트포워딩으로 열 수 없다
    Cgnat,
    /// 공유기가 UPnP에 답하지 않아 모른다
    Unknown,
}

/// 인터넷에서 닿는 IPv4 유니캐스트 주소인가 (CGNAT 공유 대역 100.64.0.0/10도 아니다)
fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 198 && (o[1] & 0xfe) == 18))
}

/// 릴레이가 본 주소(`observed`), 그 주소로 가는 길의 이 PC 주소(`route_local`), 공유기가 UPnP로 알려 준 바깥 주소(`gateway`)
pub fn classify_nat(observed: IpAddr, route_local: Option<IpAddr>, gateway: Option<IpAddr>) -> Nat {
    if route_local == Some(observed) {
        return Nat::Direct;
    }
    match gateway {
        // 사설 주소면 공유기 아래 공유기(이중 NAT)일 수 있다: 바깥 공유기에서 포트포워딩하면 열리므로 단정하지 않는다
        Some(IpAddr::V4(g)) if g.is_private() => Nat::Unknown,
        Some(IpAddr::V4(g)) if !is_public_v4(g) => Nat::Cgnat,
        Some(g) if g != observed => Nat::Cgnat,
        Some(_) => Nat::Router,
        None => Nat::Unknown,
    }
}

/// 인스턴스 하나의 결과
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub instance_id: String,
    /// RFC3339
    pub checked_at: String,
    /// 릴레이가 본 이 PC의 공인 주소
    pub address: Option<String>,
    pub public_address: bool,
    /// 확인한 공개 주소(정했을 때만)와 릴레이가 찾아 본 결과 `match`·`mismatch`·`unresolved`, 그 주소가 가리키는 곳
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_result: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resolved: Vec<String>,
    pub nat: Nat,
    pub running: bool,
    /// open: 모두 열림, firewall: 이 PC 방화벽이 막는 포트가 있다, router: 방화벽은 허용하는데 공유기가 넘겨주지 않는다,
    /// closed: 닫힌 포트가 있다 (방화벽을 읽지 못해 원인을 가리지 못했다), cgnat: 공유기에 공인 주소가 없다, unknown: 닫힌 것은 없지만 모두 확인하지 못했다,
    /// no_ports: 모듈이 밖에 여는 포트를 선언하지 않았다, host_mismatch·host_unresolved: 공개 주소가 이 PC를 가리키지 않는다·찾을 수 없다 (확인하지 않았다)
    pub verdict: &'static str,
    /// 고칠 방법 안내 문구 키 (`port_check.hint.<hint>`). 보통 `verdict`와 같고, 방화벽은 OS마다 고치는 곳이 달라 맥은 `firewall_macos`
    pub hint: &'static str,
    pub ports: Vec<PortResult>,
}

fn hint(verdict: &'static str, os: &str) -> &'static str {
    match (verdict, os) {
        ("firewall", "macos") => "firewall_macos",
        _ => verdict,
    }
}

/// 공개 주소가 이 PC를 가리키지 않아 확인하지 못했으면 그 판정 (포트가 없으면 없다)
fn host_verdict(host_result: Option<&str>, ports: &[PortResult]) -> Option<&'static str> {
    match host_result {
        _ if ports.is_empty() => None,
        Some("mismatch") => Some("host_mismatch"),
        Some("unresolved") => Some("host_unresolved"),
        _ => None,
    }
}

fn verdict(nat: Nat, ports: &[PortResult]) -> &'static str {
    if ports.is_empty() {
        "no_ports"
    } else if ports.iter().all(|p| p.status == PortStatus::Open) {
        // 확인값을 실제로 받았으면 NAT 추정보다 앞선다
        "open"
    } else if nat == Nat::Cgnat {
        "cgnat"
    } else if ports.iter().any(|p| p.status == PortStatus::Firewall) {
        "firewall"
    } else if ports.iter().any(|p| p.status == PortStatus::Router) {
        "router"
    } else if ports.iter().any(|p| p.status == PortStatus::Closed) {
        "closed"
    } else if ports.iter().all(|p| p.status == PortStatus::Open) {
        "open"
    } else {
        "unknown"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    /// 릴레이에 연결하지 않았다 (노드 토큰 없음)
    NotPaired,
    /// 같은 인스턴스(또는 같은 공인 주소)를 이미 확인하고 있다
    Busy,
    RateLimited,
    /// 릴레이가 요청을 받지 않았다(400). 그 요청을 모르는 옛 릴레이면 다시 보내도 같다
    Rejected,
    /// 릴레이에 닿지 못했거나 알 수 없는 답
    Relay(String),
}

impl CheckError {
    pub fn code(&self) -> &'static str {
        match self {
            CheckError::NotPaired => "node_token_missing",
            CheckError::Busy => "port_check_busy",
            CheckError::RateLimited => "rate_limited",
            CheckError::Rejected | CheckError::Relay(_) => "relay_unreachable",
        }
    }
}

/// 릴레이 주소와 서명할 노드 토큰
#[derive(Debug, Clone)]
pub struct Relay {
    pub base: String,
    pub token: String,
    /// 이 PC가 정한 공개 주소 (없으면 릴레이가 본 주소로 확인한다)
    pub host: Option<String>,
}

// ── 시험 리스너를 여는 동안: 같은 인스턴스의 시작을 기다리게 한다 ──

#[derive(Default)]
struct Holds {
    /// 시험 리스너로 포트를 잡고 있는 인스턴스
    checking: HashSet<String>,
    /// 시작하는 중인 인스턴스 (같은 인스턴스의 시작이 둘이면 둘 다 센다)
    starting: HashMap<String, usize>,
}

static HOLDS: Mutex<Option<Holds>> = Mutex::new(None);
static RELEASED: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn with_holds<R>(f: impl FnOnce(&mut Holds) -> R) -> R {
    f(HOLDS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Holds::default))
}

/// 확인 중인 인스턴스 묶음. 놓으면(drop) 기다리던 시작이 이어진다
struct Hold(Vec<String>);

impl Hold {
    /// 하나라도 이미 확인 중이면 None. 시작하는 중인 인스턴스를 함께 돌려준다 (그 포트에는 리스너를 열지 않는다)
    fn take(ids: &[String]) -> Option<(Hold, HashSet<String>)> {
        with_holds(|h| {
            if ids.iter().any(|id| h.checking.contains(id)) {
                return None;
            }
            h.checking.extend(ids.iter().cloned());
            let starting = ids.iter().filter(|id| h.starting.contains_key(*id)).cloned().collect();
            Some((Hold(ids.to_vec()), starting))
        })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        with_holds(|h| {
            for id in &self.0 {
                h.checking.remove(id);
            }
        });
        RELEASED.notify_waiters();
    }
}

#[cfg(test)]
fn is_held(instance_id: &str) -> bool {
    with_holds(|h| h.checking.contains(instance_id))
}

/// 시작하는 동안 쥔다. 놓기 전에 시작한 확인은 이 인스턴스의 포트에 리스너를 열지 않는다
pub struct Starting(String);

impl Drop for Starting {
    fn drop(&mut self) {
        with_holds(|h| {
            if let Some(n) = h.starting.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    h.starting.remove(&self.0);
                }
            }
        });
    }
}

/// 시작 경로가 부른다: 이 인스턴스의 포트를 확인 중이면 끝날 때까지(길어야 몇 초) 기다린 뒤 시작한다고 적는다
pub async fn begin_start(instance_id: &str) -> Starting {
    let deadline = tokio::time::Instant::now() + RELAY_TIMEOUT + Duration::from_secs(5);
    loop {
        let notified = RELEASED.notified();
        let entered = with_holds(|h| {
            // 기다림이 너무 길면 그냥 시작한다 (확인보다 시작이 먼저다)
            if h.checking.contains(instance_id) && tokio::time::Instant::now() < deadline {
                return false;
            }
            *h.starting.entry(instance_id.to_string()).or_default() += 1;
            true
        });
        if entered {
            return Starting(instance_id.to_string());
        }
        let _ = tokio::time::timeout_at(deadline, notified).await;
    }
}

// ── 시험 리스너 ──

type Seen = Arc<Mutex<HashSet<(u16, Protocol)>>>;
/// 포트마다 방화벽 판정 (시험에서 바꿔 끼운다)
type FirewallCheck = fn(&[firewall::Query]) -> Vec<Option<firewall::Verdict>>;

fn expected_line(nonce: &str) -> Vec<u8> {
    format!("saba-chan-port-check {}\n", nonce).into_bytes()
}

/// 포트마다 리스너를 열고, 확인값을 받으면 `seen`에 적는다. 열지 못한 포트(다른 프로그램이 쓴다)를 돌려준다
async fn open_listeners(
    ports: &[(u16, Protocol)],
    bind_ip: IpAddr,
    nonce: &str,
    seen: &Seen,
    stop: &CancellationToken,
) -> (HashSet<(u16, Protocol)>, Vec<tokio::task::JoinHandle<()>>) {
    let mut busy = HashSet::new();
    let mut tasks = Vec::new();
    let line = Arc::new(expected_line(nonce));
    for &(port, protocol) in ports {
        let addr = SocketAddr::new(bind_ip, port);
        let (seen, stop, line) = (seen.clone(), stop.clone(), line.clone());
        match protocol {
            Protocol::Tcp => match tokio::net::TcpListener::bind(addr).await {
                Ok(listener) => {
                    tasks.push(tokio::spawn(async move {
                        // 받은 연결도 확인이 끝나면 닫는다 (남은 연결이 포트를 잡아 이어지는 서버 시작이 실패하지 않게)
                        let mut conns = tokio::task::JoinSet::new();
                        loop {
                            let (mut sock, _) = tokio::select! {
                                _ = stop.cancelled() => {
                                    conns.shutdown().await;
                                    return;
                                }
                                accepted = listener.accept() => match accepted { Ok(a) => a, Err(_) => continue },
                            };
                            let (seen, line) = (seen.clone(), line.clone());
                            conns.spawn(async move {
                                let mut buf = Vec::with_capacity(64);
                                let read = tokio::time::timeout(Duration::from_secs(3), async {
                                    let mut chunk = [0u8; 64];
                                    while buf.len() < 128 {
                                        match sock.read(&mut chunk).await {
                                            Ok(0) | Err(_) => break,
                                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                                        }
                                        if buf.ends_with(b"\n") {
                                            break;
                                        }
                                    }
                                });
                                let _ = read.await;
                                if buf == *line {
                                    seen.lock().unwrap_or_else(|e| e.into_inner()).insert((port, Protocol::Tcp));
                                }
                            });
                        }
                    }));
                }
                Err(_) => {
                    busy.insert((port, protocol));
                }
            },
            Protocol::Udp => match tokio::net::UdpSocket::bind(addr).await {
                Ok(socket) => {
                    tasks.push(tokio::spawn(async move {
                        let mut buf = [0u8; 128];
                        loop {
                            let n = tokio::select! {
                                _ = stop.cancelled() => return,
                                got = socket.recv_from(&mut buf) => match got { Ok((n, _)) => n, Err(_) => continue },
                            };
                            if buf[..n] == line[..] {
                                seen.lock().unwrap_or_else(|e| e.into_inner()).insert((port, Protocol::Udp));
                            }
                        }
                    }));
                }
                Err(_) => {
                    busy.insert((port, protocol));
                }
            },
        }
    }
    (busy, tasks)
}

// ── 릴레이 ──

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayAnswer {
    address: String,
    public_address: bool,
    probes: Vec<RelayProbe>,
    /// 공개 주소를 실었을 때만 (옛 릴레이는 `host`를 모르고 본 주소로 확인한다)
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    host_result: Option<String>,
    #[serde(default)]
    resolved: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RelayProbe {
    port: u16,
    protocol: Protocol,
    result: String,
}

/// 공인 IPv4 주소로 나가도록 IPv4에서만 보낸다 (친구는 대개 IPv4로 붙는다). 프록시를 거치면 프록시 주소를 확인하게 되므로 쓰지 않는다
fn relay_client() -> Result<reqwest::Client, CheckError> {
    saba_chan_updater_lib::tls::http_client_builder()
        .timeout(RELAY_TIMEOUT)
        .no_proxy()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .build()
        .map_err(|e| CheckError::Relay(e.to_string()))
}

async fn ask_relay(relay: &Relay, nonce: &str, ports: &[(u16, Protocol)]) -> Result<RelayAnswer, CheckError> {
    let path = "/api/port-check";
    let mut body = json!({
        "nonce": nonce,
        "ports": ports.iter().map(|(port, protocol)| json!({ "port": port, "protocol": protocol })).collect::<Vec<_>>(),
    });
    if let Some(host) = &relay.host {
        body["host"] = json!(host);
    }
    let body = body.to_string();
    let req = crate::relay_client::signed_request(&relay_client()?, reqwest::Method::POST, &relay.base, path, &relay.token, Some(body))
        .ok_or(CheckError::NotPaired)?;
    let res = req.header("X-Saba-Client", "1").send().await.map_err(|e| CheckError::Relay(e.to_string()))?;
    match res.status().as_u16() {
        200 => res.json::<RelayAnswer>().await.map_err(|_| CheckError::Relay("invalid relay response".into())),
        409 => Err(CheckError::Busy),
        429 => Err(CheckError::RateLimited),
        401 => Err(CheckError::NotPaired),
        400 => Err(CheckError::Rejected),
        code => Err(CheckError::Relay(format!("relay answered {}", code))),
    }
}

/// 친구에게 안내할 이 PC의 공인 IPv4를 물은 결과 (`public_ipv4`)
#[derive(Debug, PartialEq)]
pub enum Ipv4Lookup {
    Found(Ipv4Addr),
    /// 다시 물어도 같다: 그 답을 모르는 옛 릴레이(빈 포트 목록을 거절), 공인 주소가 아님, 통신사가 나눠 쓰는 주소(CGNAT)
    Unusable,
    /// 일시 실패(닿지 못함·한도·알 수 없는 답). IPv4로 닿지 못하는 IPv6 전용 회선도 여기다
    Later,
}

/// 이 PC의 공인 IPv4 주소. 포트 없이 확인을 부르면 릴레이는 아무 데도 보내지 않고 요청이 온 주소만 답한다
pub async fn public_ipv4(relay: &Relay) -> Ipv4Lookup {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let (answer, gateway) = tokio::join!(ask_relay(relay, &nonce, &[]), gateway_external_ip());
    ipv4_lookup(answer, gateway)
}

/// 공유기가 CGNAT 뒤라고 알려 주면 그 IPv4는 밖에서 닿지 않는다. 공유기가 알려 주지 않아 모르면 릴레이가 본 IPv4를 쓴다
/// (대개 공유기의 UPnP가 꺼진 보통 회선이다)
fn ipv4_lookup(answer: Result<RelayAnswer, CheckError>, gateway: Option<IpAddr>) -> Ipv4Lookup {
    let answer = match answer {
        Ok(answer) => answer,
        Err(CheckError::Rejected) => return Ipv4Lookup::Unusable,
        Err(_) => return Ipv4Lookup::Later,
    };
    match answer.address.parse::<Ipv4Addr>() {
        Ok(v4) if answer.public_address && classify_nat(v4.into(), route_local(v4.into()), gateway) != Nat::Cgnat => Ipv4Lookup::Found(v4),
        _ => Ipv4Lookup::Unusable,
    }
}

/// 이 주소로 가는 길에서 쓰는 이 PC의 주소 (보내지는 않는다: UDP connect는 길만 고른다)
fn route_local(observed: IpAddr) -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind((bind_ip(), 0)).ok()?;
    socket.connect((observed, 9)).ok()?;
    socket.local_addr().ok().map(|a| a.ip())
}

/// 공유기가 UPnP로 알려 주는 바깥 주소
async fn gateway_external_ip() -> Option<IpAddr> {
    if cfg!(test) {
        return None;
    }
    let mut options = igd_next::SearchOptions::default();
    options.timeout = Some(Duration::from_secs(2));
    let gateway = igd_next::aio::tokio::search_gateway(options).await.ok()?;
    tokio::time::timeout(Duration::from_secs(3), gateway.get_external_ip()).await.ok()?.ok()
}

/// 인스턴스들의 포트를 한 번에 확인한다. `bind_ip`는 시험 리스너 주소 (데몬은 모든 주소, 시험은 루프백)
pub async fn run(relay: &Relay, targets: &[Target], bind_ip: IpAddr) -> Result<Vec<Report>, CheckError> {
    run_with(relay, targets, bind_ip, firewall::verdicts).await
}

/// `firewall`: 그 포트를 받는 프로그램(꺼진 서버는 이 데몬, 켜진 서버는 포트를 연 프로세스)을 방화벽이 막는가.
/// 닿지 않은 포트의 원인을 하나로 가린다: 막으면 방화벽, 허용하면 공유기, 읽지 못하면 닫힘
async fn run_with(
    relay: &Relay,
    targets: &[Target],
    bind_ip: IpAddr,
    firewall: FirewallCheck,
) -> Result<Vec<Report>, CheckError> {
    let ids: Vec<String> = targets.iter().map(|t| t.instance_id.clone()).collect();
    let (_hold, starting) = Hold::take(&ids).ok_or(CheckError::Busy)?;
    // 시작하는 중인 서버는 켜진 것으로 본다: 포트를 잡지 않고, 아직 열리지 않았을 수 있어 접속 결과도 쓰지 않는다
    let targets: Vec<Target> =
        targets.iter().map(|t| Target { running: t.running || starting.contains(&t.instance_id), ..t.clone() }).collect();
    let targets = targets.as_slice();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let seen: Seen = Arc::default();
    let stop = CancellationToken::new();
    let _stop_listeners = stop.clone().drop_guard();

    // 꺼진 서버는 시험 리스너로, 켜진 서버는 TCP만 릴레이 접속 결과로 본다
    let listen: Vec<(u16, Protocol)> = unique(targets.iter().filter(|t| !t.running).flat_map(|t| t.ports.iter()));
    let (busy, listeners) = open_listeners(&listen, bind_ip, &nonce, &seen, &stop).await;
    // 방화벽 판정은 릴레이를 기다리는 동안 따로 읽는다 (규칙이 많으면 시간이 걸린다)
    let queries: Vec<firewall::Query> = listen
        .iter()
        .filter(|p| !busy.contains(p))
        .map(|&(port, protocol)| (port, protocol, firewall::Program::Daemon))
        .chain(unique(targets.iter().filter(|t| t.running).flat_map(|t| t.ports.iter())).into_iter().map(|(port, protocol)| (port, protocol, firewall::Program::Listener)))
        .collect();
    let firewall_read = tokio::task::spawn_blocking({
        let queries = queries.clone();
        move || firewall(&queries)
    });
    let live_tcp = unique(targets.iter().filter(|t| t.running && !starting.contains(&t.instance_id)).flat_map(|t| t.ports.iter()).filter(|p| p.protocol == Protocol::Tcp));
    let mut ask: Vec<(u16, Protocol)> = listen.iter().filter(|p| !busy.contains(p)).copied().collect();
    for p in live_tcp {
        if !ask.contains(&p) {
            ask.push(p);
        }
    }
    ask.truncate(MAX_PORTS);
    // 한 번에 실을 수 없어 묻지 않은 포트는 닫힘이 아니라 모름이다
    let asked: HashSet<(u16, Protocol)> = ask.iter().copied().collect();

    let (answer, gateway) = if ask.is_empty() {
        (None, None)
    } else {
        let (answer, gateway) = tokio::join!(ask_relay(relay, &nonce, &ask), gateway_external_ip());
        if answer.is_ok() {
            tokio::time::sleep(RECEIVE_GRACE).await;
        }
        (Some(answer), gateway)
    };
    // 포트를 실제로 닫은 뒤에 붙잡기를 푼다 (기다리던 서버 시작이 그 포트를 연다)
    stop.cancel();
    for task in listeners {
        let _ = task.await;
    }
    let answer = answer.transpose()?;
    // 방화벽 읽기가 오래 걸려도 결과와 이 서버의 시작을 붙잡지 않는다: 시간이 넘으면 판정 없이 낸다
    let firewalled: HashMap<firewall::Query, firewall::Verdict> = match tokio::time::timeout(FIREWALL_READ_LIMIT, firewall_read).await.unwrap_or_else(|_| Ok(Vec::new())) {
        Ok(verdicts) => queries.into_iter().zip(verdicts).filter_map(|(q, v)| Some((q, v?))).collect(),
        Err(_) => HashMap::new(),
    };
    let seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let tcp_results: HashMap<(u16, Protocol), &str> =
        answer.iter().flat_map(|a| &a.probes).map(|p| ((p.port, p.protocol), p.result.as_str())).collect();
    let observed = answer.as_ref().and_then(|a| a.address.parse::<IpAddr>().ok());
    let public_address = answer.as_ref().is_some_and(|a| a.public_address);
    // 공개 주소가 이 PC를 가리키지 않으면 릴레이가 아무 데도 보내지 않았다: 닫힘이 아니라 모름
    let host_result = answer.as_ref().and_then(|a| a.host_result.clone());
    let probed = matches!(host_result.as_deref(), None | Some("match"));
    let nat = observed.filter(|_| public_address).map(|o| classify_nat(o, route_local(o), gateway)).unwrap_or(Nat::Unknown);

    // 닿지 않은 포트의 원인. 이 PC에 공인 주소가 바로 있으면 공유기 탓이 아니다
    let unreachable = |port: u16, protocol: Protocol, program: firewall::Program| match firewalled.get(&(port, protocol, program)) {
        Some(firewall::Verdict::Blocked) => PortStatus::Firewall,
        Some(firewall::Verdict::Allowed) if nat != Nat::Direct => PortStatus::Router,
        _ => PortStatus::Closed,
    };

    let checked_at = saba_chan_updater_lib::timestamp::utc_now();
    Ok(targets
        .iter()
        .map(|t| {
            let ports: Vec<PortResult> = t
                .ports
                .iter()
                .map(|p| {
                    let key = (p.port, p.protocol);
                    let status = if !t.running && busy.contains(&key) {
                        PortStatus::InUse
                    } else if t.running && p.protocol == Protocol::Udp {
                        // 게임이 답하지 않아 닿았는지 모른다. 방화벽이 막는 것만은 확실히 알 수 있다
                        match firewalled.get(&(p.port, p.protocol, firewall::Program::Listener)) {
                            Some(firewall::Verdict::Blocked) => PortStatus::Firewall,
                            _ => PortStatus::Unknown,
                        }
                    } else if !public_address || !probed || !asked.contains(&key) {
                        PortStatus::Unknown
                    } else if !t.running {
                        if seen.contains(&key) {
                            PortStatus::Open
                        } else {
                            unreachable(p.port, p.protocol, firewall::Program::Daemon)
                        }
                    } else {
                        match tcp_results.get(&key) {
                            Some(&"connected") => PortStatus::Open,
                            Some(_) => unreachable(p.port, p.protocol, firewall::Program::Listener),
                            None => PortStatus::Unknown,
                        }
                    };
                    PortResult { field: p.field.clone(), port: p.port, protocol: p.protocol, status }
                })
                .collect();
            let verdict = host_verdict(host_result.as_deref(), &ports).unwrap_or_else(|| verdict(nat, &ports));
            Report {
                instance_id: t.instance_id.clone(),
                checked_at: checked_at.clone(),
                address: answer.as_ref().map(|a| a.address.clone()),
                public_address,
                host: answer.as_ref().and_then(|a| a.host.clone()),
                host_result: host_result.clone(),
                resolved: answer.as_ref().map(|a| a.resolved.clone()).unwrap_or_default(),
                nat,
                running: t.running,
                verdict,
                hint: hint(verdict, std::env::consts::OS),
                ports,
            }
        })
        .collect())
}

fn unique<'a>(ports: impl Iterator<Item = &'a PublicPort>) -> Vec<(u16, Protocol)> {
    let mut out: Vec<(u16, Protocol)> = Vec::new();
    for p in ports {
        if !out.contains(&(p.port, p.protocol)) {
            out.push((p.port, p.protocol));
        }
    }
    out
}

// ── 마지막 결과 ──

static LAST: Mutex<Option<HashMap<String, Report>>> = Mutex::new(None);

fn remember(reports: &[Report]) {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let map = last.get_or_insert_with(HashMap::new);
    for r in reports {
        map.insert(r.instance_id.clone(), r.clone());
    }
}

/// 이 인스턴스의 마지막 확인 결과
pub fn last(instance_id: &str) -> Option<Report> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(instance_id).cloned())
}

/// 지운 인스턴스의 결과를 버린다
pub fn forget(instance_id: &str) {
    if let Some(map) = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(instance_id);
    }
}

// ── 데몬에서 부르기 ──

/// 확인할 인스턴스 (없는 id는 뺀다). 밖에 여는 포트를 선언하지 않은 인스턴스도 `ports`가 빈 채로 넣는다
pub async fn targets(state: &crate::ipc::IPCServer, ids: &[String]) -> Vec<Target> {
    let sup = state.supervisor.read().await;
    let mut out = Vec::new();
    for id in ids {
        let Some(instance) = sup.instance_store.get(id).cloned() else { continue };
        let module = sup.module_loader.get_module(&instance.module_name).ok();
        let ports = public_ports(&instance, module.as_ref().and_then(|m| m.metadata.settings.as_ref()));
        out.push(Target { running: sup.is_running(id).await, instance_id: instance.id, ports });
    }
    out
}

async fn relay_target(state: &crate::ipc::IPCServer) -> Result<Relay, CheckError> {
    let token = crate::relay_client::load_node_token().ok_or(CheckError::NotPaired)?;
    let base = relay_base(&state.config_store.get_bot_config().await.cloud.relay_url)?;
    let host = crate::remote_daemon::configured_address(&crate::remote_daemon::config::settings_in(&saba_chan_updater_lib::config_file::ConfigFile::default_location()));
    Ok(Relay { base, token, host })
}

/// 노드 토큰을 실어 보낼 릴레이 주소. 릴레이 연결과 같이 https(루프백만 http)가 아니면 보내지 않는다
fn relay_base(configured: &str) -> Result<String, CheckError> {
    match crate::config_store::relay_url_problem(configured) {
        Some(problem) => Err(CheckError::Relay(problem)),
        None => Ok(crate::relay_client::signed_relay_url(configured, None)),
    }
}

fn bind_ip() -> IpAddr {
    // 시험은 루프백에만 묶는다 (Windows가 시험 바이너리마다 방화벽 허용 창을 띄우지 않게)
    if cfg!(test) { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { IpAddr::V4(Ipv4Addr::UNSPECIFIED) }
}

/// 확인하고 결과를 남긴다. 결과마다 `instance.port_check` 이벤트를 낸다
pub async fn check(state: &crate::ipc::IPCServer, ids: &[String]) -> Result<Vec<Report>, CheckError> {
    let targets = targets(state, ids).await;
    // 포트를 선언하지 않은 인스턴스는 릴레이에 묻지 않는다
    let (with_ports, without): (Vec<Target>, Vec<Target>) = targets.into_iter().partition(|t| !t.ports.is_empty());
    let mut reports = if with_ports.is_empty() { Vec::new() } else { run(&relay_target(state).await?, &with_ports, bind_ip()).await? };
    let checked_at = saba_chan_updater_lib::timestamp::utc_now();
    reports.extend(without.into_iter().map(|t| Report {
        instance_id: t.instance_id,
        checked_at: checked_at.clone(),
        address: None,
        public_address: false,
        host: None,
        host_result: None,
        resolved: Vec::new(),
        nat: Nat::Unknown,
        running: t.running,
        verdict: "no_ports",
        hint: "no_ports",
        ports: Vec::new(),
    }));
    remember(&reports);
    for r in &reports {
        crate::events::emit("instance.port_check", json!({ "instanceId": r.instance_id, "verdict": r.verdict }));
    }
    Ok(reports)
}

/// 자동 확인이 켜져 있고 릴레이에 연결돼 있으면 조용히 확인한다 (실패는 로그만)
pub async fn auto_check(state: &crate::ipc::IPCServer, ids: Vec<String>) {
    if !state.config_store.get_gui_settings().await.auto_port_check || crate::relay_client::load_node_token().is_none() {
        return;
    }
    // 릴레이 한 번에 실을 수 있는 만큼씩 나눈다
    let targets = targets(state, &ids).await;
    let mut batch: Vec<String> = Vec::new();
    let mut count = 0;
    for t in targets.iter().filter(|t| !t.ports.is_empty()) {
        if count + t.ports.len() > MAX_PORTS && !batch.is_empty() {
            log_auto(check(state, &std::mem::take(&mut batch)).await);
            count = 0;
        }
        count += t.ports.len();
        batch.push(t.instance_id.clone());
    }
    if !batch.is_empty() {
        log_auto(check(state, &batch).await);
    }
}

fn log_auto(result: Result<Vec<Report>, CheckError>) {
    match result {
        Ok(reports) => {
            for r in reports.iter().filter(|r| r.verdict != "open") {
                tracing::info!("Port check for {}: {}", r.instance_id, r.verdict);
            }
        }
        Err(e) => tracing::info!("Automatic port check skipped: {}", e.code()),
    }
}

/// 데몬이 켜질 때: 잠시 뒤 모든 인스턴스를 자동 확인한다
pub async fn auto_on_start(state: crate::ipc::IPCServer) {
    tokio::select! {
        _ = state.shutdown_token.cancelled() => return,
        _ = tokio::time::sleep(BOOT_DELAY) => {}
    }
    let ids: Vec<String> = state.supervisor.read().await.instance_store.list().iter().map(|i| i.id.clone()).collect();
    auto_check(&state, ids).await;
}

mod firewall;

#[cfg(test)]
mod tests;
