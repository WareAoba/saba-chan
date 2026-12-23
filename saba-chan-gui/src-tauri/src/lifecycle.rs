//! 데몬 수명 — 기동·재사용·종료, 클라이언트 등록·heartbeat, 백그라운드 초기화, 앱 종료 경로

use crate::events::{self, Feed, SseEvent};
use crate::{emit_main, settings, sounds, tray, AppState};
use saba_chan_updater_lib::constants::daemon_stop_timeout;
use serde_json::{json, Value};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager};
#[cfg(not(windows))]
use tauri_plugin_notification::NotificationExt;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// 데몬만 업데이트할 때 다시 뜬 데몬을 기다리는 상한 (데몬 종료 대기 30초 + 적용 + 다시 띄움에 넉넉히)
const DAEMON_UPDATE_LIMIT: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Lifecycle {
    /// 이 GUI가 띄운 데몬. 강제 종료는 이 PID에만 한다
    child: Mutex<Option<Child>>,
    /// 이 GUI가 띄우지 않았지만 이미 떠 있어 붙은 데몬 (트레이가 꺼짐으로 보이지 않게)
    attached_daemon: AtomicBool,
    /// 이 GUI가 데몬을 띄운 적이 있다. 오프닝은 이 값으로 정한다: 붙은 데몬 표시(`attached_daemon`)는 heartbeat가
    /// 닿을 때마다 켜므로, 첫 박자가 ready보다 먼저 닿으면 새로 띄운 기동도 붙은 것으로 보였다
    launched_daemon: AtomicBool,
    /// 사용자가 트레이에서 데몬을 껐다: 데몬이 없어도 상주 GUI는 남아 다시 켤 수 있게 한다 (`TRAY_STOP_*`)
    stopped_from_tray: AtomicU8,
    init_started: AtomicBool,
    /// 초기화를 아직 마치지 않았는가. 데몬 단계에서 실패하거나 끊기면 daemon_restart가 성공한 뒤 나머지를 마친다
    init_pending_daemon: AtomicBool,
    /// 처음 데몬 확인이 실패로 끝났다 (`daemon_failed`). 그 뒤 데몬이 뜬 것을 보면 나머지 초기화를 잇는다
    init_stalled: AtomicBool,
    ready_sent: AtomicBool,
    /// 이 GUI는 그대로 두고 데몬만 업데이트하러 내려간 때: 다시 뜬 데몬에 붙으면 한 번 완료를 알린다.
    /// 그동안 이 GUI는 데몬을 띄우지 않고 트레이만 든 채로도 끝나지 않는다. `DAEMON_UPDATE_LIMIT`가 지나면 없는 것으로 본다
    daemon_updating: Mutex<Option<std::time::Instant>>,
    /// 트레이만 든 채 데몬이 없다고 본 heartbeat 수 (닿으면 0)
    daemon_missed_beats: AtomicU8,
    /// 이 GUI가 데몬 종료를 요청했다 (다시 시작·트레이에서 끄기·앱 종료). 그 종료는 갑자기 꺼진 것이 아니다
    daemon_stop_asked: AtomicBool,
    quitting: AtomicBool,
    client_id: Mutex<Option<String>>,
    last_status: Mutex<Option<Value>>,
    update_alerts: Mutex<UpdateAlerts>,
    events_stop: Arc<AtomicBool>,
    heartbeat_task: Mutex<Option<JoinHandle<()>>>,
    events_task: Mutex<Option<JoinHandle<()>>>,
    /// 다른 인터페이스(CLI의 `gui`)가 이 GUI를 띄우며 고른 서버. 렌더러가 준비되면(app_ready) 넘긴다
    open_server: Mutex<Option<String>>,
    /// 렌더러가 리스너를 달았다 (app_ready를 한 번 받았다). open_server 잠금 안에서만 바꾼다
    renderer_ready: AtomicBool,
    /// 데몬 재시작은 한 번에 하나만. 겹치면 child가 이미 죽은 프로세스를 가리킬 수 있다
    restart_lock: tokio::sync::Mutex<()>,
}

/// 모듈·익스텐션 업데이트 OS 알림·소리를 낼지 정한다. 같은 목록은 한 번만 알리고,
/// 이 GUI가 뜬 뒤 처음 읽은 상태(이미 있던 업데이트)는 소리 없이 기억만 한다: 창을 다시 열 때마다·오프닝 중에
/// 같은 알림이 울리지 않게. 그 업데이트는 앱 안 알림(상단 바·알림함)으로 보인다
#[derive(Default)]
struct UpdateAlerts {
    last_key: Option<String>,
    primed: bool,
}

impl UpdateAlerts {
    /// 확인에 성공한 상태 하나. `key`: 알릴 모듈·익스텐션 목록의 지문(없으면 None). 알려야 하면 true
    fn note(&mut self, key: Option<&str>) -> bool {
        let first = !std::mem::replace(&mut self.primed, true);
        let Some(key) = key else { return false };
        if self.last_key.as_deref() == Some(key) {
            return false;
        }
        self.last_key = Some(key.to_string());
        !first
    }

    /// 받을 업데이트가 없어졌다: 다시 생기면 알린다
    fn cleared(&mut self) {
        self.last_key = None;
        self.primed = true;
    }
}

fn sleep(ms: u64) -> tokio::time::Sleep {
    tokio::time::sleep(Duration::from_millis(ms))
}

fn replace_task(slot: &Mutex<Option<JoinHandle<()>>>, task: Option<JoinHandle<()>>) {
    if let Some(old) = std::mem::replace(&mut *slot.lock().unwrap(), task) {
        old.abort();
    }
}

// ── 상태 표시 ──

/// 렌더러에 초기화 단계 전달. 새로고침한 렌더러에 다시 보내려고 마지막 값을 기억한다
pub fn send_status(app: &AppHandle, step: &str, message: &str) {
    emit_status(
        app,
        json!({ "step": step, "message": message, "ts": jiff::Timestamp::now().as_millisecond() }),
    );
}

fn emit_status(app: &AppHandle, payload: Value) {
    *app.state::<AppState>().life.last_status.lock().unwrap() = Some(payload.clone());
    emit_main(app, "status:update", payload);
}

/// 초기화를 마쳤다는 `ready`. `opening`: 이번 기동에서 이 GUI가 데몬을 띄웠는가 (이미 떠 있던 데몬에 붙었으면 false).
/// 렌더러는 데몬까지 모두 준비한 기동에서만 오프닝을 재생한다
fn ready_status(message: &str, launched: bool) -> Value {
    json!({ "step": "ready", "message": message, "ts": jiff::Timestamp::now().as_millisecond(), "opening": launched })
}

/// 새로 붙은 렌더러(새로고침·트레이에서 다시 연 창)에 다시 보내는 마지막 단계: 이미 끝난 기동이라 오프닝은 없다
fn replayed_status(mut last: Value) -> Value {
    if last["step"] == "ready" {
        last["opening"] = json!(false);
    }
    last
}

fn status_t(app: &AppHandle, step: &str, key: &str) {
    let msg = app.state::<AppState>().t(key, &[]);
    send_status(app, step, &msg);
}

/// `--open-server=<id>`: 다른 인터페이스(CLI의 `gui`)가 고른 서버
pub fn open_server_arg<I: IntoIterator<Item = String>>(args: I) -> Option<String> {
    args.into_iter()
        .find_map(|a| a.strip_prefix("--open-server=").map(str::to_string))
        .filter(|id| !id.is_empty())
}

/// 그 서버를 화면에 연다. 렌더러가 아직 준비 전이면 app_ready 때 연다
pub fn open_server(app: &AppHandle, id: String) {
    if let Some(id) = app.state::<AppState>().life.want_server(id) {
        emit_main(app, "app:openServer", json!({ "instanceId": id }));
    }
}

/// `--tray`: 데몬이 띄운 상주 GUI (창 없이 트레이만)
pub fn tray_arg<I: IntoIterator<Item = String>>(args: I) -> bool {
    args.into_iter().any(|a| a == "--tray")
}

/// 렌더러가 리스너를 단 뒤 부른다. 처음이면 초기화 시작, 다시 부르면(새로고침·트레이에서 다시 연 창) 마지막 상태를 다시 보낸다
pub fn app_ready(app: &AppHandle) {
    // 새로 뜬(재로드한) 렌더러는 그 전 닫기 요청을 받지 못했다: 멈춘 것으로 보지 않는다
    crate::window::close_answered();
    let life = &app.state::<AppState>().life;
    if let Some(id) = life.renderer_ready() {
        emit_main(app, "app:openServer", json!({ "instanceId": id }));
    }
    if !begin_init(app) {
        if let Some(last) = life.last_status.lock().unwrap().clone() {
            emit_main(app, "status:update", replayed_status(last));
        }
    }
}

/// 백그라운드 초기화(데몬 확인·기동, 등록, heartbeat)를 한 번만 시작한다. 이미 시작했으면 false.
/// 창이 있으면 렌더러의 app_ready가, `--tray`로 떴으면 setup이 부른다
pub fn begin_init(app: &AppHandle) -> bool {
    if app.state::<AppState>().life.init_started.swap(true, Ordering::SeqCst) {
        return false;
    }
    status_t(app, "ui", "init.ui_loaded");
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run_background_init(&app).await });
    true
}

async fn run_background_init(app: &AppHandle) {
    app.state::<AppState>().life.begin_init();
    status_t(app, "init", "init.start");
    let up = ensure_daemon(app).await;
    tray::update_menu(app);
    if !up {
        app.state::<AppState>().life.init_stalled.store(true, Ordering::SeqCst);
        // ready를 보내지 않는다: 렌더러가 다시 시도 / 그대로 열기를 고른다
        status_t(app, "daemon_failed", "daemon.failed_to_start");
        return;
    }
    finish_background_init(app).await;
}

async fn finish_background_init(app: &AppHandle) {
    let state = app.state::<AppState>();
    if !state.life.claim_init_finish() {
        return;
    }
    // 실제 데이터는 렌더러가 가져온다. 여기서는 로딩 표시만 넘긴다
    status_t(app, "modules", "init.modules");
    status_t(app, "instances", "init.instances");

    register_with_daemon(app).await;
    start_heartbeat(app);
    start_events(app);
    // 바탕화면 오버레이를 쓸 익스텐션이 켜져 있으면 띄운다
    crate::overlay::sync(app).await;

    emit_status(
        app,
        ready_status(&state.t("init.ready", &[]), state.life.launched_daemon()),
    );

    // 업데이터가 다시 띄웠으면 첫 ready 뒤 한 번 알린다
    if state.after_update && !state.life.ready_sent.swap(true, Ordering::SeqCst) {
        tracing::info!("[Updater] Detected --after-update flag, notifying renderer");
        emit_main(
            app,
            "updates:completed",
            json!({ "message": state.t("updates.completed", &[]), "timestamp": saba_chan_updater_lib::timestamp::utc_now() }),
        );
    }
}

/// 나머지 초기화를 백그라운드에서 마친다. 겹쳐 불러도 한 번만 한다 (`claim_init_finish`)
fn spawn_init_finish(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { finish_background_init(&app).await });
}

/// 데몬이 떠 있는 것을 확인했다 (`daemon_status`, 트레이에서 켠 데몬): 데몬을 못 띄워 멈춘 초기화가 있으면 나머지를 잇는다.
/// 처음 확인이 아직 도는 동안에는 잇지 않는다 (그 확인이 스스로 마친다)
pub fn resume_init(app: &AppHandle) {
    if app.state::<AppState>().life.init_stalled() {
        tracing::info!("[Init] The daemon is up after a failed start; finishing initialization");
        spawn_init_finish(app);
        tray::update_menu(app);
    }
}

/// 트레이에서 켠 데몬이 뜨기를 기다려 멈춘 초기화를 잇는다. 멈춘 초기화가 없으면 기다리지 않는다
pub async fn resume_init_when_up(app: &AppHandle) {
    if app.state::<AppState>().life.init_stalled() && wait_for_new_daemon(app).await {
        resume_init(app);
    }
}

// ── 데몬 기동 ──

/// 개발: 저장소의 target/release(없으면 debug), 배포: 설치 루트
fn daemon_path(install_root: &Path) -> PathBuf {
    if cfg!(debug_assertions) {
        let release = install_root.join("target").join("release").join(saba_chan_updater_lib::CORE_EXE);
        if release.exists() {
            return release;
        }
        return install_root.join("target").join("debug").join(saba_chan_updater_lib::CORE_EXE);
    }
    install_root.join(saba_chan_updater_lib::CORE_EXE)
}

impl Lifecycle {
    /// 데몬만 업데이트한다 (GUI는 남는다)
    pub fn expect_daemon_update(&self) {
        *self.daemon_updating.lock().unwrap() = Some(std::time::Instant::now());
    }

    /// 설치기가 데몬을 바꾸는 중인가 (상한이 지났으면 아니다: 다시 뜨지 않은 데몬을 사용자가 띄울 수 있게)
    fn daemon_updating(&self) -> bool {
        self.daemon_updating.lock().unwrap().is_some_and(|at| at.elapsed() < DAEMON_UPDATE_LIMIT)
    }

    /// 다시 뜬 데몬에 붙었다: 데몬만 업데이트하던 중이었으면 한 번만 true. 상한이 지난 뒤 붙은 것은 업데이트가 아니다
    fn daemon_update_done(&self) -> bool {
        self.daemon_updating.lock().unwrap().take().is_some_and(|at| at.elapsed() < DAEMON_UPDATE_LIMIT)
    }

    /// 트레이만 든 GUI가 데몬을 따라 끝날 때가 됐나: 이번 heartbeat에도 없으면(`gone`) 센다. 연달아 두 번 없어야 끝난다.
    /// 설치기가 데몬만 바꾸는 동안 이 GUI가 그 사실을 모를 수 있다(CLI가 시작한 업데이트 등): 한 번 기다리면 다시 뜬 데몬에 붙는다
    fn daemon_gone_long_enough(&self, gone: bool) -> bool {
        if !gone {
            self.daemon_missed_beats.store(0, Ordering::SeqCst);
            return false;
        }
        self.daemon_missed_beats.fetch_add(1, Ordering::SeqCst).saturating_add(1) >= 2
    }

    /// 서버를 열라는 요청. 렌더러가 이미 준비됐으면 지금 보낼 id를, 아니면 맡아 두고 None
    fn want_server(&self, id: String) -> Option<String> {
        let mut pending = self.open_server.lock().unwrap();
        if self.renderer_ready.load(Ordering::SeqCst) {
            return Some(id);
        }
        *pending = Some(id);
        None
    }

    /// 렌더러가 준비됐다: 맡아 둔 서버 열기 요청을 꺼낸다
    fn renderer_ready(&self) -> Option<String> {
        let mut pending = self.open_server.lock().unwrap();
        self.renderer_ready.store(true, Ordering::SeqCst);
        pending.take()
    }

    fn shows_running(&self, own_alive: bool) -> bool {
        own_alive || self.attached_daemon.load(Ordering::SeqCst)
    }

    /// heartbeat가 본 데몬 응답 여부를 붙은 데몬 상태에 반영한다. 바뀌었으면 true (트레이를 다시 만든다)
    fn note_reachable(&self, reachable: bool) -> bool {
        self.attached_daemon.swap(reachable, Ordering::SeqCst) != reachable
    }

    /// 초기화 시작. 끝내기 전에 끊기면(렌더러가 멈춤을 알린다) 다시 시도가 나머지를 마친다
    fn begin_init(&self) {
        self.init_pending_daemon.store(true, Ordering::SeqCst);
    }

    fn init_unfinished(&self) -> bool {
        self.init_pending_daemon.load(Ordering::SeqCst)
    }

    /// 데몬을 못 띄워 멈춘 초기화가 남아 있는가 (처음 확인이 실패로 끝났고, 아직 아무도 나머지를 맡지 않았다)
    fn init_stalled(&self) -> bool {
        self.init_stalled.load(Ordering::SeqCst) && self.init_unfinished()
    }

    /// 나머지 초기화를 맡는다. 원래 초기화와 다시 시도가 겹쳐도 한 번만 true
    fn claim_init_finish(&self) -> bool {
        self.init_pending_daemon.swap(false, Ordering::SeqCst)
    }

    /// 이 GUI가 데몬을 새로 띄웠다: 예전에 붙었던 데몬 표시는 버린다 (이제는 띄운 데몬의 생사만 본다)
    fn own_daemon_started(&self) {
        self.attached_daemon.store(false, Ordering::SeqCst);
        self.launched_daemon.store(true, Ordering::SeqCst);
    }

    fn launched_daemon(&self) -> bool {
        self.launched_daemon.load(Ordering::SeqCst)
    }

    fn take_stopped_child(&self, pid: Option<u32>) -> Option<Child> {
        self.child.lock().unwrap().take_if(|child| Some(child.id()) == pid)
    }
}

/// 트레이만 든 GUI가 데몬을 따라 끝날 때: 데몬이 없고, 창이 없고, 트레이에서 끈 것이 아니다
fn should_follow_daemon_out(daemon_reached: bool, resident: bool, stopped_from_tray: bool) -> bool {
    !daemon_reached && resident && !stopped_from_tray
}

/// 종료 요청에도 프로세스를 남기는가: 마지막 창이 닫혀 온 요청(code 없음)은 트레이로 남는다. `app.exit()`는 code가 있다.
/// 창 목록으로 가리지 않는다: 팝업을 없애는 사이 새 메인 창이 목록에 먼저 들어와 있을 수 있다
pub fn keeps_running_on_exit_request(code: Option<i32>) -> bool {
    code.is_none()
}

/// 트레이의 데몬 끄기 뒤 표시를 남기는가: 데몬이 종료 요청을 받아들였으면 남긴다 (꺼지는 동안 잠시 답할 수 있다)
pub fn tray_stop_stands(shutdown_accepted: bool) -> bool {
    shutdown_accepted
}

/// 트레이에서 끈 표시: 없음 → 끄기 요청함 → 데몬이 사라진 것을 봄 → (다시 닿으면) 없음
const TRAY_STOP_NONE: u8 = 0;
const TRAY_STOP_ASKED: u8 = 1;
const TRAY_STOP_GONE: u8 = 2;

/// heartbeat 한 번 뒤의 트레이에서 끈 표시. 끄는 중인 데몬은 잠시 답하므로, 사라진 것을 본 뒤 다시 닿아야 지운다
fn tray_stop_after_heartbeat(stop: u8, reached: bool) -> u8 {
    match (stop, reached) {
        (TRAY_STOP_ASKED, false) => TRAY_STOP_GONE,
        (TRAY_STOP_GONE, true) => TRAY_STOP_NONE,
        (s, _) => s,
    }
}

/// 트레이에서 데몬을 끄거나 켰다 (끈 동안에는 데몬이 없어도 상주 GUI가 남는다)
pub fn note_tray_stop(app: &AppHandle, stopped: bool) {
    let stop = if stopped { TRAY_STOP_ASKED } else { TRAY_STOP_NONE };
    app.state::<AppState>()
        .life
        .stopped_from_tray
        .store(stop, Ordering::SeqCst);
}

/// 연결이 거부된 것만 데몬이 없다고 본다. 시간 초과는 바쁜 데몬일 수 있다
fn heartbeat_reached<T>(res: &Result<T, crate::daemon::CallError>) -> bool {
    res.as_ref()
        .err()
        .is_none_or(|e| e.status.is_some() || e.code != "ECONNREFUSED")
}

/// 트레이에 보일 데몬 상태: 이 GUI가 띄운 데몬이 살아 있거나, 이미 떠 있던 데몬에 붙었다
pub fn daemon_running(app: &AppHandle) -> bool {
    let alive = own_daemon_alive(app);
    app.state::<AppState>().life.shows_running(alive)
}

/// 이 GUI가 띄운 데몬이 아직 살아 있는가 (끝났으면 놓는다)
pub fn own_daemon_alive(app: &AppHandle) -> bool {
    own_daemon_exit(app).is_none()
}

/// 이 GUI가 띄운 데몬이 끝났으면 놓고 그 종료 상태를 돌려준다 (돌고 있으면 None, 상태를 모르면 Some(None))
fn own_daemon_exit(app: &AppHandle) -> Option<Option<std::process::ExitStatus>> {
    let state = app.state::<AppState>();
    let mut guard = state.life.child.lock().unwrap();
    match guard.as_mut().map(|c| c.try_wait()) {
        Some(Ok(None)) => None,
        Some(Ok(Some(status))) => {
            tracing::info!("Core Daemon exited with {}", status);
            *guard = None;
            Some(Some(status))
        }
        Some(Err(_)) | None => {
            *guard = None;
            Some(None)
        }
    }
}

/// 데몬이 갑자기 꺼졌는가: 한 번은 답한(떠 있던) 데몬이 정상 종료(코드 0)가 아니게 끝났고,
/// 이 GUI가 끄라고 하지 않았고(다시 시작·트레이·앱 종료), 업데이트가 갈아 끼우는 중도 아니다.
/// 종료 요청(GUI·CLI)에 따른 데몬은 0으로 끝난다. 뜨다 실패한 것(이미 떠 있음 2 등)은 데몬 화면이 따로 알린다
fn daemon_went_down(exit_ok: Option<bool>, was_up: bool, stop_asked: bool, quitting: bool, updating: bool) -> bool {
    exit_ok != Some(true) && was_up && !stop_asked && !quitting && !updating
}

pub fn start_daemon(app: &AppHandle) {
    let state = app.state::<AppState>();
    // 설치기가 데몬 파일을 바꾸는 중이다: 옛 파일로 띄우면 교체가 막히거나 다시 뜰 데몬과 포트를 다툰다. 설치기가 다시 띄운다
    if state.life.daemon_updating() {
        tracing::info!("[Daemon] An update is replacing the daemon; not starting it now");
        return;
    }
    let root = state.install_root.clone();
    let path = daemon_path(&root);
    tracing::info!(
        "[Daemon] rootDir: {} daemonPath: {} exists: {}",
        root.display(),
        path.display(),
        path.exists()
    );
    if !path.exists() {
        tracing::error!("[Daemon] NOT FOUND: {}", path.display());
        return;
    }
    let s = state.settings();
    // 저장된 포트는 데몬을 새로 띄울 때 적용한다: 띄우는 데몬과 같은 포트로 연결 주소를 맞춘다
    state.refresh_ipc_base();
    let mut cmd = Command::new(&path);
    cmd.arg("--spawned")
        .current_dir(&root)
        .env("RUST_LOG", "info")
        .env("SABA_LANG", settings::language(&s))
        .env("SABA_IPC_PORT", settings::daemon_port(&s).to_string())
        .env("SABA_INSTANCES_PATH", state.data_dir.join("instances"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    detach(&mut cmd, true);
    let spawned = cmd.spawn().or_else(|e| {
        // GUI를 띄운 쪽의 job이 breakaway를 막으면 CreateProcess가 거부된다: 그때는 떼지 않고 띄운다.
        // 그러면 GUI를 띄운 프로그램이 꺼질 때 데몬도 함께 꺼질 수 있어 데몬이 `/health` `stops_with_launcher`로 알린다
        if cfg!(windows) {
            tracing::warn!(
                "[Daemon] spawn with job breakaway failed ({}), retrying without: the daemon will run inside the job of the program that launched this app and may stop when that program exits",
                e
            );
            detach(&mut cmd, false);
            cmd.spawn()
        } else {
            Err(e)
        }
    });

    match spawned {
        Ok(mut child) => {
            let pid = child.id();
            tracing::info!("[Daemon] spawned with PID: {}", pid);
            // 로그는 GUI가 살아 있는 동안 받고, 그 뒤에는 데몬 버퍼(/api/daemon/console)에 남는다
            if let Some(out) = child.stdout.take() {
                pipe_log(out);
            }
            if let Some(err) = child.stderr.take() {
                pipe_log(err);
            }
            *state.life.child.lock().unwrap() = Some(child);
            state.life.daemon_stop_asked.store(false, Ordering::SeqCst);
            state.life.own_daemon_started();
            watch_daemon_exit(app.clone(), pid);
        }
        Err(e) => tracing::error!("Failed to start Core Daemon: {}", e),
    }
}

/// GUI가 꺼져도 데몬이 살아 있게 떼어 놓는다. 콘솔 창은 띄우지 않는다.
/// `breakaway`: GUI를 띄운 쪽이 kill-on-close job에 넣었어도 데몬은 빠져나온다
fn detach(cmd: &mut Command, breakaway: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(if breakaway {
            flags | CREATE_BREAKAWAY_FROM_JOB
        } else {
            flags
        });
    }
    #[cfg(not(windows))]
    let _ = breakaway;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 터미널의 Ctrl+C가 데몬까지 가지 않게 프로세스 그룹을 나눈다
        cmd.process_group(0);
    }
}

/// 데몬 출력 → GUI 로그 (tracing WARN/ERROR는 warn으로)
fn pipe_log<R: std::io::Read + Send + 'static>(r: R) {
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(r).lines() {
            let Ok(line) = line else { break };
            let text = line.trim();
            if text.is_empty() {
                continue;
            }
            if text
                .split_whitespace()
                .any(|w| w.contains("WARN") || w.contains("ERROR"))
            {
                tracing::warn!("[Daemon] {}", text);
            } else {
                tracing::info!("[Daemon] {}", text);
            }
        }
    });
}

/// 데몬이 끝나면 놓고 트레이를 갱신한다. 갑자기 꺼졌으면 효과음과 OS 알림으로 알린다
fn watch_daemon_exit(app: AppHandle, pid: u32) {
    tauri::async_runtime::spawn(async move {
        let mut was_up = false;
        loop {
            sleep(1000).await;
            let same = app
                .state::<AppState>()
                .life
                .child
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.id())
                == Some(pid);
            if !same {
                return;
            }
            if !was_up {
                was_up = health_ok(&app, 500).await;
            }
            if let Some(status) = own_daemon_exit(&app) {
                tray::update_menu(&app);
                let life = &app.state::<AppState>().life;
                if daemon_went_down(
                    status.map(|s| s.success()),
                    was_up,
                    life.daemon_stop_asked.load(Ordering::SeqCst),
                    life.quitting.load(Ordering::SeqCst),
                    life.daemon_updating(),
                ) {
                    notify_daemon_down(&app);
                }
                return;
            }
        }
    });
}

/// 사바쨩 본체가 갑자기 꺼졌다: 크래시 감시·자동 재시작·디스코드 연동이 멈춘다 (효과음 `DaemonDown`, OS 알림은 창이 앞에 없을 때)
fn notify_daemon_down(app: &AppHandle) {
    let state = app.state::<AppState>();
    tracing::warn!("[Daemon] Core Daemon went down unexpectedly");
    sounds::play(app, sounds::Cue::DaemonDown);
    if state.settings()["osNotifications"] == json!(false) {
        return;
    }
    let in_front = app.get_webview_window(crate::window::MAIN).is_some_and(|w| {
        w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true) && w.is_focused().unwrap_or(false)
    });
    if !in_front {
        let silent = sounds::toast_silent(&state.settings(), Some(sounds::Cue::DaemonDown));
        show_notification(app, &state.t("notify.title", &[]), &state.t("notify.daemon_down", &[]), silent);
    }
}

fn force_kill(child: &mut Child) {
    #[cfg(windows)]
    {
        // /T 없이: 서버는 saba-runner가 쥐고 있어 데몬만 끊고, 다음 기동 때 다시 붙는다
        use saba_chan_updater_lib::process::{hide_console, system_tool};
        let _ = hide_console(&mut Command::new(system_tool("taskkill")))
            .args(["/PID", &child.id().to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = child.kill();
    }
    let _ = child.try_wait();
}

#[derive(Debug, PartialEq, Eq)]
enum StopDeadline {
    ForceOwn,
    Release,
    Watch,
    Recheck,
}

fn stop_deadline(timeout: Duration, restarting: bool, quitting: bool) -> StopDeadline {
    if timeout <= daemon_stop_timeout(None) {
        StopDeadline::ForceOwn
    } else if quitting {
        StopDeadline::Release
    } else if restarting {
        StopDeadline::Recheck
    } else {
        StopDeadline::Watch
    }
}

/// 종료 요청을 받아들였으면 true. 백업을 마치고 있는 데몬은 강제 종료하지 않는다.
pub async fn stop_daemon(app: &AppHandle) -> bool {
    stop_and_wait(app, false).await
}

async fn stop_and_wait(app: &AppHandle, restarting: bool) -> bool {
    let state = app.state::<AppState>();
    state.life.daemon_stop_asked.store(true, Ordering::SeqCst);
    let pid = state.life.child.lock().unwrap().as_ref().map(Child::id);
    let owned = pid.is_some();
    let request = || async { state.client.post("/api/daemon/shutdown", &json!({}), 2000).await };
    let shutdown = request().await;
    let mut timeout = daemon_stop_timeout(shutdown.as_ref().ok());
    let accepted = match shutdown {
        Ok(_) => {
            tracing::info!("Daemon shutdown requested via API");
            state.life.attached_daemon.store(false, Ordering::SeqCst);
            true
        }
        Err(e) => {
            tracing::warn!("Daemon shutdown API failed: {}", e.message);
            false
        }
    };
    if !owned {
        if !restarting {
            return accepted;
        }
        if timeout == daemon_stop_timeout(None) {
            timeout = Duration::from_secs(15);
        }
    }
    let mut start = Instant::now();
    loop {
        // 붙은 데몬은 프로세스를 볼 수 없다. 바쁜 것과 종료를 구분한다.
        let alive = if owned {
            own_daemon_alive(app)
        } else {
            heartbeat_reached(&state.client.get("/health", 500).await)
        };
        if !alive {
            return true;
        }
        if start.elapsed() < timeout {
            sleep(if owned { 200 } else { 500 }).await;
            continue;
        }
        match stop_deadline(timeout, restarting, state.life.quitting.load(Ordering::SeqCst)) {
            StopDeadline::Release => {
                // on_exit에서도 강제로 끝내지 않도록 핸들만 놓는다.
                drop(state.life.take_stopped_child(pid));
                return accepted;
            }
            StopDeadline::Watch => return accepted, // 트레이는 watch_daemon_exit가 갱신한다.
            StopDeadline::Recheck => {
                // 재시작은 보류한 채 종료 요청에 백업이 아직 표시되는 동안만 대기를 연장한다.
                if state.life.child.lock().unwrap().as_ref().is_some_and(|child| Some(child.id()) != pid) {
                    return false;
                }
                let Ok(reply) = request().await else {
                    return !own_daemon_alive(app) && !health_ok(app, 500).await;
                };
                timeout = daemon_stop_timeout(Some(&reply));
                start = Instant::now();
            }
            StopDeadline::ForceOwn => {
                if !owned {
                    return false;
                }
                let Some(mut child) = state.life.take_stopped_child(pid) else {
                    return !own_daemon_alive(app);
                };
                tracing::warn!("Daemon did not exit in {:?}, force killing PID {}", timeout, child.id());
                force_kill(&mut child);
                return true;
            }
        }
    }
}

async fn health_ok(app: &AppHandle, timeout_ms: u64) -> bool {
    app.state::<AppState>().client.get("/health", timeout_ms).await.is_ok()
}

/// 토큰 재로드 후 challenge 응답을 검증한다 (최대 3회, 500ms 간격).
async fn reload_token_until_valid(app: &AppHandle) -> bool {
    let client = app.state::<AppState>().client.clone();
    for retry in 0..3 {
        client.load_token();
        if client.identity_valid(1000).await {
            tracing::info!("Token refreshed and verified");
            return true;
        }
        if let Err(e) = client.get("/health", 500).await {
            tracing::warn!("[Auth] Token verify attempt {} failed: {}", retry + 1, e.message);
        }
        sleep(500).await;
    }
    tracing::warn!("[Auth] Token verification failed after 3 retries, proceeding anyway");
    false
}

/// 데몬이 새로 뜨는 동안 기다린다. 새 토큰을 만들므로 매번 다시 읽고, 토큰이 맞을 때까지 기다린다
/// (/health는 토큰 없이도 답하므로, 응답만 보고 끝내면 렌더러 첫 요청이 옛 토큰으로 401을 받는다)
async fn wait_for_new_daemon(app: &AppHandle) -> bool {
    let client = app.state::<AppState>().client.clone();
    let mut alive = false;
    // 포트가 열리기 전에는 HTTP를 묻지 않는다 (Windows는 닫힌 포트의 거절에도 1초 넘게 걸린다). 열리면 바로 확인한다
    for _ in 0..100 {
        sleep(100).await;
        if !client.listening(200).await {
            continue;
        }
        client.load_token();
        if client.identity_valid(800).await { return true; }
        alive |= client.get("/health", 500).await.is_ok();
    }
    if alive {
        tracing::warn!("[Auth] New daemon is up but the token file did not match yet");
    }
    false
}

async fn launch_new_daemon(app: &AppHandle) -> bool {
    tracing::info!("No daemon detected, attempting to launch new one...");
    status_t(app, "daemon", "daemon.starting");
    start_daemon(app);
    // 첫 실행은 데이터 폴더 준비로 느릴 수 있다 (최대 10초)
    if wait_for_new_daemon(app).await {
        tracing::info!("Daemon is now running");
        status_t(app, "daemon", "daemon.started");
        return true;
    }
    tracing::warn!("Daemon did not respond after startup");
    false
}

/// 떠 있는 데몬이 있으면 재사용하고, 없으면 띄운다. 데몬이 응답하지 않으면 false
async fn ensure_daemon(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    state.client.load_token();
    status_t(app, "daemon", "daemon.checking");
    // 포트가 닫혀 있으면 데몬이 없다: HTTP 연결 거절을 기다리지 않고 바로 띄운다
    if !state.client.listening(200).await {
        return launch_new_daemon(app).await;
    }
    match state.client.get("/health", 1000).await {
        Ok(_) => {
            if !state.client.identity_valid(1000).await && !reload_token_until_valid(app).await {
                tracing::info!("Existing daemon detected (stale token). Reloading token...");
                return false;
            }
            tracing::info!("Existing daemon identity verified on IPC port.");
            status_t(app, "daemon", "daemon.existing_running");
            state.life.attached_daemon.store(true, Ordering::SeqCst);
            true
        }
        // 401 = 예전 데몬이 떠 있지만 토큰이 맞지 않음 (이전 세션 토큰)
        Err(e) if e.status == Some(401) => {
            tracing::info!("Existing daemon detected (auth failed — stale token). Reloading token...");
            if !reload_token_until_valid(app).await { return false; }
            status_t(app, "daemon", "daemon.existing_running");
            state.life.attached_daemon.store(true, Ordering::SeqCst);
            true
        }
        Err(e) if e.status.is_none() && (e.code == "ECONNREFUSED" || e.code == "ETIMEDOUT") => {
            launch_new_daemon(app).await
        }
        Err(e) => {
            // 데몬은 떠 있지만 다른 문제 — 경고만 하고 진행
            tracing::warn!("Unexpected error checking daemon: {}", e.message);
            let msg = state.t("daemon.check_warning", &[("error", &e.message)]);
            send_status(app, "daemon", &msg);
            state.client.identity_valid(1000).await
        }
    }
}

// ── 클라이언트 등록·heartbeat (데몬이 GUI 생존 여부를 추적) ──

/// 창이 열리거나 닫혀 상주 여부가 바뀌었다: 다음 heartbeat를 기다리지 않고 데몬에 알린다 (등록 전이면 등록이 알린다)
pub fn report_resident(app: &AppHandle, resident: bool) {
    report_gui_window(app, resident);
    let Some(id) = app.state::<AppState>().life.client_id.lock().unwrap().clone() else {
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let body = json!({ "resident": resident });
        let _ = app
            .state::<AppState>()
            .client
            .post(&format!("/api/client/{id}/heartbeat"), &body, 3000)
            .await;
    });
}

/// 업데이트 쪽에 GUI 창이 열려 있는지 알린다: 창이 열려 있으면 데몬이 GUI 교체를 '준비됨'으로 미루고,
/// 트레이에만 있으면 자동으로 바꾼다. 알리기만 하므로 결과는 보지 않는다
fn report_gui_window(app: &AppHandle, resident: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = app
            .state::<AppState>()
            .client
            .put("/api/updates/gui-window", &gui_window_body(resident), 3000)
            .await;
    });
}

/// 사용자가 보는 창이 없고 트레이만 들었으면(`resident`) 창이 닫힌 것이다
fn gui_window_body(resident: bool) -> Value {
    json!({ "open": !resident })
}

async fn register_with_daemon(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    // PID·설치 폴더: 인스톨러가 이 설치의 GUI를 찾아 끌 수 있게. resident: 창 없이 트레이만 들었다
    let body = json!({
        "kind": "gui",
        "pid": std::process::id(),
        "installRoot": state.install_root.to_string_lossy(),
        "resident": crate::window::tray_only_now(app),
    });
    match state.client.post("/api/client/register", &body, 3000).await {
        Ok(v) => {
            let id = v
                .get("client_id")
                .and_then(|i| i.as_str().map(String::from).or_else(|| Some(i.to_string())));
            tracing::info!("[Heartbeat] Registered with daemon as client: {:?}", id);
            *state.life.client_id.lock().unwrap() = id;
            // 다시 뜬 데몬(업데이트 뒤 등)은 창 상태를 모른다
            report_gui_window(app, crate::window::tray_only_now(app));
            true
        }
        Err(e) => {
            tracing::warn!("[Heartbeat] Failed to register with daemon: {}", e.message);
            false
        }
    }
}

fn start_heartbeat(app: &AppHandle) {
    let app2 = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(HEARTBEAT_INTERVAL);
        tick.tick().await;
        loop {
            tick.tick().await;
            let state = app2.state::<AppState>();
            let Some(id) = state.life.client_id.lock().unwrap().clone() else {
                // 처음 등록이 실패했으면(데몬이 늦게 뜸 등) 주기마다 다시 시도한다
                if register_with_daemon(&app2).await {
                    notify_daemon_updated(&app2);
                }
                continue;
            };
            let resident = crate::window::tray_only_now(&app2);
            tray::refresh_icon(&app2);
            let res = state
                .client
                .post(
                    &format!("/api/client/{id}/heartbeat"),
                    &json!({ "resident": resident }),
                    3000,
                )
                .await;
            // 연결이 안 되면 데몬이 없다: 이 GUI 밖에서 꺼진 데몬을 트레이가 실행 중으로 보이지 않게
            let reached = heartbeat_reached(&res);
            if state.life.note_reachable(reached) {
                tray::update_menu(&app2);
            }
            // 트레이에서 끈 데몬이 사라진 뒤 (어디서든) 다시 떴으면 표시를 지운다: 이제 밖에서 꺼지면 함께 끝난다
            // 그 사이 트레이가 표시를 바꿨으면(끄기·켜기) 트레이 쪽을 둔다
            let stop = state.life.stopped_from_tray.load(Ordering::SeqCst);
            let next = tray_stop_after_heartbeat(stop, reached);
            if next != stop {
                let _ = state
                    .life
                    .stopped_from_tray
                    .compare_exchange(stop, next, Ordering::SeqCst, Ordering::SeqCst);
            }
            // 창 없이 트레이만 든 GUI는 데몬이 밖에서 꺼지면(CLI의 완전히 종료 등) 함께 끝난다.
            // 트레이에서 직접 끈 것이면 다시 켤 수 있게 남는다
            let tray_stopped = state.life.stopped_from_tray.load(Ordering::SeqCst) != TRAY_STOP_NONE;
            // 데몬만 업데이트하는 동안 창을 닫아 트레이만 남았어도 끝나지 않는다: 설치기는 데몬만 다시 띄운다
            // 밖에서 시작한 데몬만 업데이트는 이 GUI가 모르므로 한 heartbeat 더 기다린다
            let gone = should_follow_daemon_out(reached, resident, tray_stopped)
                && !own_daemon_alive(&app2)
                && !state.life.daemon_updating();
            if state.life.daemon_gone_long_enough(gone) {
                tracing::info!("[Tray] The daemon is gone and no window is open; quitting");
                state.life.quitting.store(true, Ordering::SeqCst);
                stop_background(&state);
                tray::remove(&app2);
                exit_app(&app2);
                return;
            }
            if let Err(e) = res {
                // 데몬이 재시작되었을 수 있으므로 재등록
                if e.status == Some(404) || e.code == "ECONNREFUSED" {
                    tracing::warn!("[Heartbeat] Lost registration, re-registering...");
                    if register_with_daemon(&app2).await {
                        notify_daemon_updated(&app2);
                    }
                }
            }
        }
    });
    replace_task(&app.state::<AppState>().life.heartbeat_task, Some(task));
}

/// 데몬만 업데이트하고 다시 붙었으면 GUI를 다시 띄운 업데이트(`--after-update`)처럼 완료를 알린다
fn notify_daemon_updated(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.life.daemon_update_done() {
        tracing::info!("[Updater] The updated daemon is back; notifying renderer");
        emit_main(
            app,
            "updates:completed",
            json!({ "message": state.t("updates.completed", &[]), "timestamp": saba_chan_updater_lib::timestamp::utc_now() }),
        );
    }
}

/// 클라이언트 해제. shutdown이면 데몬에 종료도 요청한다
async fn unregister_from_daemon(app: &AppHandle, shutdown: bool) {
    let state = app.state::<AppState>();
    replace_task(&state.life.heartbeat_task, None);
    let Some(id) = state.life.client_id.lock().unwrap().take() else {
        return;
    };
    let qs = if shutdown { "?shutdown=true" } else { "" };
    match state
        .client
        .delete(&format!("/api/client/{id}/unregister{qs}"), 2000)
        .await
    {
        Ok(_) => tracing::info!(
            "[Heartbeat] Unregistered from daemon{}",
            if shutdown { " (with shutdown request)" } else { "" }
        ),
        Err(e) => tracing::warn!("[Heartbeat] Failed to unregister: {}", e.message),
    }
}

// ── 이벤트 스트림·업데이트 알림 ──

fn start_events(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.life.events_stop.store(false, Ordering::SeqCst);
    let (client, stop) = (state.client.clone(), state.life.events_stop.clone());
    // 화면은 고른 데몬을 따르고, 원격을 고른 동안에도 이 PC 데몬의 중대 알림·크래시 소리는 따로 받는다
    let stream = |feed: Feed| {
        let (app2, app_live) = (app.clone(), app.clone());
        let cues = Mutex::new(sounds::EventCues::default());
        events::run_event_stream(
            client.clone(),
            stop.clone(),
            feed,
            move |ev: SseEvent, from: Option<&str>| {
                let cue = cues.lock().unwrap().cue_for(&ev).filter(|c| feed.plays(*c));
                notify_critical(&app2, &ev, feed, from, cue);
                if let Some(cue) = cue {
                    match sounds::remote_requester(&ev).map(str::to_string) {
                        None => sounds::play(&app2, cue),
                        // 원격으로 시킨 일: 이 PC가 누른 것이면 울리지 않는다. 이 PC의 hostId는 이 PC 데몬이 안다
                        Some(requester) => {
                            let app3 = app2.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = app3.state::<AppState>();
                                let own = state.client.get("/api/remote/settings", 3000).await.unwrap_or_default();
                                if !sounds::asked_by_this_pc(&requester, own["hostId"].as_str()) {
                                    sounds::play(&app3, cue);
                                }
                            });
                        }
                    }
                }
                if ev.kind == "update.restarting" && from.is_none() {
                    on_daemon_swap(&app2, &ev.data);
                }
                if from.is_none() && matches!(ev.kind.as_str(), "update.status" | "update.progress") {
                    // 이 PC 데몬의 업데이트 상태·받기 진행: 원격을 골라도 메인 창의 업데이트 화면은 이 PC 것을 보인다
                    emit_main(&app2, "updates:event", &ev);
                    if ev.kind == "update.status" {
                        on_update_status(&app2, &ev.data);
                    }
                }
                if feed == Feed::Chosen {
                    emit_main(&app2, "events:message", &ev);
                    crate::overlay::emit(&app2, "events:message", &ev);
                }
            },
            // 화면은 고른 데몬의 스트림만 본다: 붙지 못하는 동안 폴링으로 메운다
            move |up: bool| {
                if feed == Feed::Chosen {
                    emit_main(&app_live, "events:live", up);
                }
                // 이 PC 데몬에 (다시) 붙었다: 붙지 못한 동안의 업데이트 상태를 한 번 읽는다 (데몬이 다시 뜬 처음 붙기에는 버퍼가 없다)
                let local = feed == Feed::LocalWhileRemote || app_live.state::<AppState>().client.target().is_none();
                if up && local {
                    let app3 = app_live.clone();
                    tauri::async_runtime::spawn(async move { read_update_status(&app3).await });
                }
            },
        )
    };
    let (chosen, local) = (stream(Feed::Chosen), stream(Feed::LocalWhileRemote));
    let task = tauri::async_runtime::spawn(async move {
        tokio::join!(chosen, local);
    });
    replace_task(&state.life.events_task, Some(task));
}

/// 이 PC 데몬이 업데이터를 띄우고 곧 내려간다 (자동 적용·CLI처럼 이 GUI가 부르지 않았어도).
/// 이 GUI가 바뀌면 데몬이 끄기 전에 스스로 끝난다: 데몬은 끄지 않고(스스로 내려간다) 띄운 데몬도 놓는다.
/// 바뀌지 않으면 데몬만 바뀌는 동안 데몬을 띄우거나 꺼짐을 알리거나 트레이와 함께 끝나지 않고 다시 뜬 데몬에 붙는다
fn on_daemon_swap(app: &AppHandle, data: &Value) {
    let state = app.state::<AppState>();
    if !swap_closes_gui(data, std::process::id()) {
        tracing::info!("[Updater] The daemon is being updated; waiting for it to come back");
        state.life.expect_daemon_update();
        return;
    }
    if state.life.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("[Updater] The update replaces this GUI; quitting before the daemon closes it");
    drop(state.life.child.lock().unwrap().take());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        stop_background(&app.state::<AppState>());
        tray::remove(&app);
        exit_app(&app);
    });
}

/// `update.restarting`의 끌 GUI(`closingGuis`, PID)에 이 GUI가 들었나
fn swap_closes_gui(data: &Value, own_pid: u32) -> bool {
    data["closingGuis"]
        .as_array()
        .is_some_and(|pids| pids.iter().any(|p| p.as_u64() == Some(u64::from(own_pid))))
}

/// 이 PC 데몬의 업데이트 상태를 한 번 읽어 `update.status`를 받은 것처럼 다룬다 (메인 창에도 넘긴다)
async fn read_update_status(app: &AppHandle) {
    let state = app.state::<AppState>();
    let data = match state.client.get("/api/updates/status", 5000).await {
        Ok(d) => d,
        Err(e) => return tracing::warn!("[UpdateChecker] Check failed: {}", e.message),
    };
    emit_main(app, "updates:event", SseEvent { id: None, kind: "update.status".into(), data: data.clone() });
    on_update_status(app, &data);
}

/// 데몬이 알린 업데이트 상태(`update.status`, 상태 조회와 같은 본문)를 보고 새 업데이트가 생겼을 때만 알린다
fn on_update_status(app: &AppHandle, data: &Value) {
    let state = app.state::<AppState>();
    let Some(notice) = events::update_notice(data) else {
        if events::updates_cleared(data) {
            // 받을 것이 없어졌다: 남은 업데이트 알림을 지우고, 다시 생기면 OS 알림도 다시 띄운다
            state.life.update_alerts.lock().unwrap().cleared();
            emit_main(
                app,
                "updates:available",
                json!({ "count": 0, "names": [], "components": [] }),
            );
        }
        return;
    };
    tracing::info!(
        "[UpdateChecker] {} update(s) available: {}",
        notice.names.len(),
        notice.names.join(", ")
    );
    // 앱 구성요소(코어·GUI·CLI·업데이터)는 데몬이 묻지 않고 적용하고 상단 바 알약이 보인다: OS 알림은 모듈·익스텐션만
    let addon_names: Vec<String> = notice.payload["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["update_available"].as_bool().unwrap_or(false))
        // 종류는 데몬이 정한다(`kind`)
        .filter(|c| matches!(c["kind"].as_str(), Some("module" | "extension")))
        .filter_map(|c| c["display_name"].as_str().map(String::from))
        .collect();
    let addon_key = {
        let mut sorted = addon_names.clone();
        sorted.sort();
        sorted.join("\0")
    };
    // 확인과 기록을 한 잠금 안에서: 이벤트와 다시 붙을 때의 읽기가 겹쳐도 한 번만 알린다
    let is_new = state
        .life
        .update_alerts
        .lock()
        .unwrap()
        .note((!addon_names.is_empty()).then_some(addon_key.as_str()));
    if is_new {
        let count = addon_names.len().to_string();
        let names = addon_names.join(", ");
        show_notification(
            app,
            &state.t("updates.notification_title", &[]),
            &state.t("updates.notification_body", &[("count", &count), ("names", &names)]),
            sounds::toast_silent(&state.settings(), Some(sounds::Cue::UpdateAvailable)),
        );
        sounds::play(app, sounds::Cue::UpdateAvailable);
        sounds::request_attention(app);
    } else {
        tracing::info!("[UpdateChecker] Skipping OS notification — no new module or extension updates");
    }
    emit_main(app, "updates:available", notice.payload);
}

/// 크래시처럼 꼭 알아야 할 일은 OS 알림으로도 (설정 `osNotifications`, 기본 켬).
/// 앱 창이 앞에 있으면(보이고, 최소화되지 않고, 포커스) 앱 안 알림으로 충분하다. 트레이에만 떠 있어도 이벤트 스트림은 받으므로 알린다.
/// 원격을 고른 동안 받은 이 PC의 일은 화면에 보이지 않으므로 창이 앞에 있어도 알린다. 원격 데몬(`from`)의 일은 그 이름을 붙인다.
/// 같은 일로 앱 효과음(`cue`)이 울리면 OS 알림은 소리 없이 띄운다
fn notify_critical(app: &AppHandle, ev: &SseEvent, feed: Feed, from: Option<&str>, cue: Option<sounds::Cue>) {
    let state = app.state::<AppState>();
    let Some(body) = events::critical_notice(ev, &state.i18n.read().unwrap()) else { return };
    if state.settings()["osNotifications"] == json!(false) {
        tracing::info!("[Notify] {} — OS notifications off", ev.kind);
        return;
    }
    let in_front = app
        .get_webview_window(crate::window::MAIN)
        .is_some_and(|w| {
            w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true) && w.is_focused().unwrap_or(false)
        });
    if in_front && feed.shown_in_app() {
        return tracing::info!("[Notify] {} — window in front, in-app notice only", ev.kind);
    }
    let silent = sounds::toast_silent(&state.settings(), cue);
    let Some(host_id) = from.map(str::to_string) else {
        return show_notification(app, &state.t("notify.title", &[]), &body, silent);
    };
    // 원격 데몬 이름은 이 PC의 데몬이 안다 (`/api/remote/daemons`는 늘 이 PC가 답한다)
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app2.state::<AppState>();
        let list = state.client.get("/api/remote/daemons", 3000).await.unwrap_or_default();
        let name = events::daemon_name(&list, &host_id);
        let body = events::on_daemon(body, Some(&name), &state.i18n.read().unwrap());
        show_notification(&app2, &state.t("notify.title", &[]), &body, silent);
    });
}

/// OS 알림. 로딩 화면·오프닝 동안에는 모아 두었다가 끝나면 띄운다 (`sounds::sound_hold`)
pub fn show_notification(app: &AppHandle, title: &str, body: &str, silent: bool) {
    let held = sounds::quiet()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .hold_toast(std::time::Instant::now(), title, body);
    if held {
        return tracing::info!("[Notify] Held until the opening ends");
    }
    toast_now(app, title, body, silent);
}

/// Windows는 토스트를 직접 띄운다: 알림 플러그인은 결과를 버려 실패해도 기록이 남지 않는다.
/// `silent`: 앱 효과음이 같이 울리는 알림. 토스트는 기본 알림음을 내므로(0.8.1부터) 끈다
#[cfg(windows)]
fn toast_now(_app: &AppHandle, title: &str, body: &str, silent: bool) {
    use saba_chan_updater_lib::notify_app_id;
    use tauri_winrt_notification::{IconCrop, Toast};
    let (title, body) = (title.to_string(), body.to_string());
    // WinRT 호출은 비동기 작업 스레드 밖, 전용 스레드에서 한다
    std::thread::spawn(move || {
        let mut toast = Toast::new(notify_app_id::GUI_APP_ID).title(&title).text1(&body);
        if silent {
            toast = toast.sound(None);
        }
        if let Some(icon) = notify_app_id::icon_path().filter(|p| p.is_file()) {
            toast = toast.icon(&icon, IconCrop::Square, "");
        }
        match toast.show() {
            Ok(()) => tracing::info!("[Notify] Notification shown"),
            Err(e) => tracing::warn!("[Notify] Failed to show notification: {:?}", e),
        }
    });
}

/// macOS는 UserNotifications로 낸다. 앱 묶음 밖에서 띄운 개발 실행은 알림 플러그인으로 낸다
#[cfg(target_os = "macos")]
fn toast_now(app: &AppHandle, title: &str, body: &str, silent: bool) {
    if !crate::mac_notify::show(title, body, silent) {
        plugin_notification(app, title, body);
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn toast_now(app: &AppHandle, title: &str, body: &str, _silent: bool) {
    plugin_notification(app, title, body);
}

/// 알림 플러그인은 소리를 따로 넣지 않는다 (소리를 주지 않으면 OS 기본 동작)
#[cfg(not(windows))]
fn plugin_notification(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        tracing::warn!("[Notify] Failed to show notification: {}", e);
    }
}

// ── 재시작 ──

/// 데몬 다시 시작
pub async fn daemon_restart(app: &AppHandle) -> Value {
    let state = app.state::<AppState>();
    let _turn = state.life.restart_lock.lock().await;
    if !stop_and_wait(app, true).await || state.life.quitting.load(Ordering::SeqCst) {
        return json!({ "success": false, "error": state.t("daemon.failed_to_start", &[]) });
    }
    tracing::info!("Starting daemon...");
    state.refresh_ipc_base(); // 포트 변경 반영
    start_daemon(app);
    if !wait_for_new_daemon(app).await {
        state.client.load_token();
        return json!({ "success": false, "error": state.t("daemon.failed_to_start", &[]) });
    }
    // 기동 실패로 멈춘 초기화가 있으면 이어서 끝낸다 (렌더러는 ready를 받고 메인 화면으로 간다)
    if state.life.init_unfinished() {
        tray::update_menu(app);
        spawn_init_finish(app);
    }
    tray::update_menu(app);
    json!({ "success": true, "message": "Daemon restarted successfully" })
}

// ── 종료 ──

fn stop_background(state: &AppState) {
    state.life.events_stop.store(true, Ordering::SeqCst);
    replace_task(&state.life.events_task, None);
    replace_task(&state.life.heartbeat_task, None);
}

/// 인터페이스만 종료 — 창(메인·팝아웃)을 모두 닫아 웹뷰를 내리고 트레이로 남는다. 데몬과 등록은 그대로
pub async fn interface_only_quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.life.quitting.load(Ordering::SeqCst) {
        return;
    }
    tracing::info!("Closing every window; staying in the tray");
    // 다음 창의 렌더러가 준비될 때까지 서버 열기 요청을 맡아 둔다
    state.life.renderer_ready.store(false, Ordering::SeqCst);
    crate::window::close_answered();
    crate::window::close_all(app);
}

/// 완전히 종료 — 클라이언트 해제·데몬 종료 요청 후 데몬이 끝나길 기다린다
pub async fn clean_quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.life.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("Starting clean quit sequence...");
    // 데몬이 종료되면서 관리 중인 봇 프로세스도 함께 정리된다
    unregister_from_daemon(app, true).await;
    stop_background(&state);
    stop_daemon(app).await;
    tray::remove(app);
    tracing::info!("Clean quit sequence completed");
    exit_app(app);
}

/// 이벤트 루프에 종료를 요청한다. 웹뷰가 이미 죽어 요청이 닿지 않으면(Tauri가
/// "failed to exit"만 남기고 돌아온다) 창만 남은 채 멈추므로, 1초 뒤에도 살아 있으면
/// 정리(on_exit)를 직접 하고 프로세스를 끝낸다
fn exit_app(app: &AppHandle) {
    app.exit(0);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(EXIT_WATCHDOG);
        tracing::warn!("Event loop did not exit; forcing process exit");
        on_exit(&app);
        std::process::exit(0);
    });
}

/// 업데이터는 GUI 종료를 기다리지 않고 2초 뒤 새 GUI를 띄우는 경우가 있다. 그보다 먼저 끝나야
/// 새 GUI가 단일 인스턴스에 걸려 그냥 꺼지지 않는다
const EXIT_WATCHDOG: Duration = Duration::from_millis(1000);

pub fn spawn_clean_quit(app: &AppHandle, delay_ms: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        sleep(delay_ms).await;
        clean_quit(&app).await;
    });
}

/// 프로세스가 끝나기 직전 (RunEvent::Exit). 위 종료 경로를 거치지 않았으면
/// 기다릴 수 없으니 클라이언트를 짧게 해제하고 자기가 띄운 데몬만 정리한다
pub fn on_exit(app: &AppHandle) {
    let state = app.state::<AppState>();
    stop_background(&state);
    if let Some(id) = state.life.client_id.lock().unwrap().take() {
        let client = state.client.clone();
        let _ = tauri::async_runtime::block_on(async move {
            tokio::time::timeout(
                Duration::from_secs(1),
                client.delete(&format!("/api/client/{id}/unregister"), 1000),
            )
            .await
        });
    }
    if let Some(mut child) = state.life.child.lock().unwrap().take() {
        if matches!(child.try_wait(), Ok(None)) {
            tracing::info!("Force killing own daemon process at exit");
            force_kill(&mut child);
        }
    }
    tracing::info!("Cleanup completed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_backup_can_finish_after_the_gui_deadline() {
        let pending = daemon_stop_timeout(Some(&json!({ "backup_in_progress": true })));
        assert_eq!(stop_deadline(pending, false, true), StopDeadline::Release);
        assert_eq!(stop_deadline(pending, false, false), StopDeadline::Watch);
        assert_eq!(stop_deadline(pending, true, false), StopDeadline::Recheck);
        assert_eq!(stop_deadline(pending, true, true), StopDeadline::Release);
        assert_eq!(stop_deadline(daemon_stop_timeout(None), true, false), StopDeadline::ForceOwn);
    }

    #[test]
    fn a_late_stop_releases_only_its_own_child_handle() {
        // 게임이나 데몬을 띄우지 않고 이 시험 프로그램의 종료된 자식 핸들만 쓴다.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let life = Lifecycle::default();
        *life.child.lock().unwrap() = Some(child);
        assert!(life.take_stopped_child(Some(pid + 1)).is_none());
        assert!(life.take_stopped_child(Some(pid)).is_some());
        assert!(life.child.lock().unwrap().is_none());
    }

    /// 이 GUI가 뜬 뒤 처음 읽은 업데이트(이미 있던 것)는 소리·OS 알림 없이 기억만 하고, 그 뒤 새로 생긴 목록만 알린다
    #[test]
    fn update_alerts_skip_what_was_already_there_when_the_gui_started() {
        let mut a = UpdateAlerts::default();
        assert!(!a.note(Some("Palworld")), "already pending at startup: silent");
        assert!(!a.note(Some("Palworld")), "same list again: silent");
        assert!(a.note(Some("Minecraft\0Palworld")), "a new update while running: alert");
        a.cleared();
        assert!(a.note(Some("Palworld")), "came back after being cleared: alert");

        let mut none_at_start = UpdateAlerts::default();
        assert!(!none_at_start.note(None));
        assert!(none_at_start.note(Some("Palworld")), "found after startup: alert");
    }

    /// 오프닝은 이 GUI가 데몬을 띄운 기동의 첫 ready에서만. 새로 붙은 렌더러에 다시 보내는 ready는 오프닝 없이
    #[test]
    fn opening_only_for_the_startup_that_launched_the_daemon() {
        // 이 GUI가 데몬을 띄웠다. ready 전에 heartbeat 첫 박자가 닿아도(붙은 데몬 표시가 켜져도) 오프닝은 그대로다
        let launched = Lifecycle::default();
        launched.own_daemon_started();
        launched.note_reachable(true);
        assert_eq!(ready_status("ok", launched.launched_daemon())["opening"], json!(true));
        let attached = Lifecycle::default();
        attached.attached_daemon.store(true, Ordering::SeqCst);
        assert_eq!(
            ready_status("ok", attached.launched_daemon())["opening"],
            json!(false),
            "attached to a daemon that was already up"
        );
        assert_eq!(replayed_status(ready_status("ok", true))["opening"], json!(false));
        let daemon = json!({ "step": "daemon", "message": "m" });
        assert_eq!(replayed_status(daemon.clone()), daemon);
    }

    /// 데몬이 스스로 업데이터를 띄웠다고 알리면(`update.restarting`) 끌 GUI 목록에 든 GUI만 스스로 끝나고, 나머지는 데몬을 기다린다
    #[test]
    fn only_a_gui_the_update_closes_quits_for_the_daemon_swap() {
        let ev = json!({ "closingGuis": [41, 42] });
        assert!(swap_closes_gui(&ev, 42));
        assert!(!swap_closes_gui(&ev, 7), "an unchanged GUI stays and waits for the new daemon");
        assert!(!swap_closes_gui(&json!({ "closingGuis": [] }), 42));
        assert!(!swap_closes_gui(&json!({}), 42), "nothing said: stay");
    }

    /// 트레이에만 남은 GUI는 창이 닫힌 것으로 알린다 (데몬이 GUI 교체를 자동으로 한다)
    #[test]
    fn a_tray_only_gui_reports_its_window_closed() {
        assert_eq!(gui_window_body(true), json!({ "open": false }));
        assert_eq!(gui_window_body(false), json!({ "open": true }));
    }

    /// 사바쨩 본체가 갑자기 꺼졌다고 알리는 것은 떠 있던 데몬이 비정상으로 끝났을 때뿐이다
    #[test]
    fn only_an_unexpected_daemon_exit_is_announced() {
        // 크래시·작업 관리자 강제 종료(코드 1·101 등)·상태를 모르는 종료
        assert!(daemon_went_down(Some(false), true, false, false, false));
        assert!(daemon_went_down(None, true, false, false, false));
        // 종료 요청(GUI·CLI)을 받은 데몬은 0으로 끝난다
        assert!(!daemon_went_down(Some(true), true, false, false, false));
        // 뜨다 실패한 데몬(이미 떠 있음 등)은 데몬 화면이 알린다
        assert!(!daemon_went_down(Some(false), false, false, false, false));
        // 이 GUI가 끄게 했거나(다시 시작·트레이) 앱을 끄는 중이거나 업데이트가 갈아 끼우는 중
        assert!(!daemon_went_down(Some(false), true, true, false, false));
        assert!(!daemon_went_down(Some(false), true, false, true, false));
        assert!(!daemon_went_down(Some(false), true, false, false, true));
    }

    /// 데몬만 업데이트하고 다시 붙으면 완료를 한 번만 알린다 (재등록마다 쌓이지 않게)
    #[test]
    fn a_daemon_only_update_is_announced_once_after_reattaching() {
        let life = Lifecycle::default();
        assert!(!life.daemon_update_done(), "no update, nothing to announce");
        assert!(!life.daemon_updating());
        life.expect_daemon_update();
        assert!(life.daemon_updating(), "the GUI neither starts the daemon nor quits while it is replaced");
        assert!(life.daemon_update_done());
        assert!(!life.daemon_update_done());
        assert!(!life.daemon_updating());
        // 다시 뜨지 않은 채 상한이 지나면 업데이트 중이 아니고, 나중에 붙어도 완료로 알리지 않는다
        *life.daemon_updating.lock().unwrap() = std::time::Instant::now().checked_sub(DAEMON_UPDATE_LIMIT);
        assert!(!life.daemon_updating());
        assert!(!life.daemon_update_done());
    }

    #[test]
    fn a_tray_stop_clears_only_when_the_daemon_comes_back_after_it_was_gone() {
        // 끄는 중인 데몬은 잠시 heartbeat에 답한다: 그것은 다시 뜬 것이 아니다
        let s = tray_stop_after_heartbeat(TRAY_STOP_ASKED, true);
        assert_eq!(s, TRAY_STOP_ASKED);
        let s = tray_stop_after_heartbeat(s, false);
        assert_eq!(s, TRAY_STOP_GONE);
        assert_eq!(tray_stop_after_heartbeat(s, false), TRAY_STOP_GONE);
        assert_eq!(
            tray_stop_after_heartbeat(s, true),
            TRAY_STOP_NONE,
            "started again from elsewhere"
        );
        assert_eq!(tray_stop_after_heartbeat(TRAY_STOP_NONE, true), TRAY_STOP_NONE);
    }

    #[test]
    fn closing_the_last_window_never_ends_the_tray_app() {
        // 팝업의 창 열기: 팝업을 없애는 사이 메인 창이 만들어지고 있어도 끝나지 않는다 (PC: 0.2초 만에 종료)
        assert!(keeps_running_on_exit_request(None));
        assert!(!keeps_running_on_exit_request(Some(0)), "app.exit() ends it");
    }

    #[test]
    fn a_tray_stop_stands_once_the_daemon_accepted_it() {
        // 받아들인 데몬은 잠시 /health에 답할 수 있다: 그것으로 표시를 지우면 상주 GUI가 데몬을 따라 끝난다 (PC)
        assert!(tray_stop_stands(true));
        assert!(
            !tray_stop_stands(false),
            "the daemon refused: it was not stopped from the tray"
        );
    }

    #[test]
    fn a_tray_only_gui_quits_with_the_daemon_unless_the_tray_stopped_it() {
        assert!(should_follow_daemon_out(false, true, false));
        assert!(
            !should_follow_daemon_out(true, true, false),
            "the daemon is still there"
        );
        assert!(!should_follow_daemon_out(false, false, false), "a window is open");
        assert!(
            !should_follow_daemon_out(false, true, true),
            "stopped from the tray: stay to start it again"
        );
    }

    // 데몬이 잠깐 내려간 것(밖에서 시작한 데몬만 업데이트 등)으로는 끝나지 않는다: 연달아 두 번 없을 때 끝난다
    #[test]
    fn a_tray_only_gui_waits_one_more_heartbeat_before_following_the_daemon_out() {
        let life = Lifecycle::default();
        assert!(!life.daemon_gone_long_enough(true), "gone once: the installer may be bringing it back");
        assert!(!life.daemon_gone_long_enough(false), "back again");
        assert!(!life.daemon_gone_long_enough(true));
        assert!(life.daemon_gone_long_enough(true), "still gone a heartbeat later");
    }

    #[test]
    fn the_tray_argument_is_read() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(tray_arg(args(&["gui", "--tray"])));
        assert!(!tray_arg(args(&["gui", "--spawned-by-daemon"])));
    }

    /// CLI의 `gui`가 붙인 서버 id만 읽는다
    #[test]
    fn the_open_server_argument_is_read() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(open_server_arg(args(&["gui", "--open-server=inst-1"])), Some("inst-1".into()));
        assert_eq!(open_server_arg(args(&["gui", "--open-server="])), None);
        assert_eq!(open_server_arg(args(&["gui", "--after-update"])), None);
    }

    /// 렌더러가 준비되기 전에 온 서버 열기는 맡아 뒀다가 준비될 때 한 번 넘기고, 그 뒤로는 바로 넘긴다
    #[test]
    fn an_open_server_request_waits_for_the_renderer() {
        let life = Lifecycle::default();
        assert_eq!(life.want_server("a".into()), None);
        assert_eq!(life.renderer_ready(), Some("a".into()));
        assert_eq!(life.renderer_ready(), None);
        assert_eq!(life.want_server("b".into()), Some("b".into()));
    }

    #[test]
    fn a_daemon_found_already_running_shows_as_running_until_stopped() {
        let life = Lifecycle::default();
        assert!(!life.shows_running(false));
        life.attached_daemon.store(true, Ordering::SeqCst);
        assert!(
            life.shows_running(false),
            "이 GUI가 띄우지 않은 데몬도 트레이에 실행 중으로 보인다"
        );
        life.attached_daemon.store(false, Ordering::SeqCst);
        assert!(!life.shows_running(false));
        assert!(life.shows_running(true));
    }

    #[test]
    fn heartbeat_reachability_updates_the_attached_daemon() {
        let life = Lifecycle::default();
        life.attached_daemon.store(true, Ordering::SeqCst);
        // 붙은 데몬이 이 GUI 밖에서 꺼지면 heartbeat가 알아채 트레이를 바꾼다
        assert!(life.note_reachable(false));
        assert!(!life.shows_running(false));
        assert!(
            !life.note_reachable(false),
            "바뀐 것이 없으면 트레이를 다시 만들지 않는다"
        );
        assert!(life.note_reachable(true));
        assert!(life.shows_running(false));
    }

    #[test]
    fn only_a_refused_connection_means_the_daemon_is_gone() {
        let err = |status, code| crate::daemon::CallError {
            status,
            body: None,
            message: String::new(),
            code,
        };
        // 바쁜 데몬이 3초 안에 답하지 못한 것은 꺼진 것이 아니다 (트레이가 깜빡이지 않게)
        assert!(heartbeat_reached::<()>(&Err(err(None, "ETIMEDOUT"))));
        assert!(heartbeat_reached::<()>(&Err(err(Some(404), ""))));
        assert!(heartbeat_reached::<()>(&Ok(())));
        assert!(!heartbeat_reached::<()>(&Err(err(None, "ECONNREFUSED"))));
    }

    #[test]
    fn an_init_that_never_finished_is_finished_once_by_a_retry() {
        let life = Lifecycle::default();
        life.begin_init();
        // 초기화가 데몬 단계에서 끊겨도 다시 시도가 나머지를 한 번만 마친다
        assert!(life.init_unfinished());
        assert!(life.claim_init_finish());
        assert!(!life.init_unfinished());
        assert!(
            !life.claim_init_finish(),
            "다시 시도와 원래 초기화가 겹쳐도 두 번 마치지 않는다"
        );
    }

    /// 데몬을 못 띄워 멈춘 초기화는 나중에 데몬이 뜬 것을 볼 때 잇는다. 처음 확인이 도는 동안과 마친 뒤에는 잇지 않는다
    #[test]
    fn a_daemon_seen_up_resumes_only_an_init_that_stalled() {
        let life = Lifecycle::default();
        assert!(!life.init_stalled(), "초기화를 시작하기 전");
        life.begin_init();
        assert!(!life.init_stalled(), "처음 데몬 확인이 도는 중: 그 확인이 스스로 마친다");
        life.init_stalled.store(true, Ordering::SeqCst);
        assert!(life.init_stalled());
        assert!(life.claim_init_finish());
        assert!(!life.init_stalled(), "이미 이었다: 데몬 상태를 다시 물어도 두 번 잇지 않는다");
    }

    #[test]
    fn spawning_our_own_daemon_drops_the_attached_mark() {
        let life = Lifecycle::default();
        life.attached_daemon.store(true, Ordering::SeqCst);
        life.own_daemon_started();
        // 띄운 데몬이 죽으면 트레이에 꺼짐으로 보여야 한다
        assert!(!life.shows_running(false));
    }
}
