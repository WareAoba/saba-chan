//! 렌더러가 부르는 Rust 명령

use crate::daemon::{is_allowed_request, parse_method, DaemonClient};
use crate::{lifecycle, settings, tray, window, AppState};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

// ── 데몬 ──

/// 데몬 HTTP 요청. 성공·HTTP 오류 모두 {status, data}, 연결 실패 {status:0, error, code}
#[tauri::command(rename_all = "camelCase")]
pub async fn daemon_request(
    app: AppHandle,
    window: WebviewWindow,
    method: String,
    path: String,
    body: Option<Value>,
    timeout_ms: Option<u64>,
    response_type: Option<String>,
    target: Option<String>,
) -> Value {
    // 바탕화면 오버레이와 그 우클릭 판은 읽기와 서버 켜고 끄기만 (overlay::allows_request)
    let overlay = crate::overlay::limited(window.label());
    let allowed = |m: &reqwest::Method| is_allowed_request(m, &path) && (!overlay || crate::overlay::allows_request(m, &path));
    let Some(method) = parse_method(&method).filter(allowed) else {
        return json!({ "status": 0, "error": format!("Invalid daemon request: {path}"), "code": "EINVAL" });
    };
    let client = app.state::<AppState>().client.clone();
    let timeout = Duration::from_millis(timeout_ms.unwrap_or(5000));
    // 합쳐 보기(G1c)는 요청마다 데몬을 고른다 (`local`이면 이 PC). 없으면 상단 바에서 고른 데몬
    let target = DaemonClient::normalize_target(target);
    match client.send_to(method, &path, body.as_ref(), timeout, target.as_deref()).await {
        Ok(res) => {
            let data = match response_type.as_deref() {
                Some("base64") => Value::String(base64::engine::general_purpose::STANDARD.encode(&res.body)),
                Some("text") => Value::String(String::from_utf8_lossy(&res.body).into_owned()),
                _ => res.data(),
            };
            json!({ "status": res.status, "data": data })
        }
        Err(e) => json!({ "status": 0, "error": e.message, "code": e.code }),
    }
}

/// 동의 종류 → (데몬 경로 머리, 확인 창 문구 키). 렌더러는 이 경로에 직접 POST할 수 없다 (daemon::is_allowed_request)
fn consent_kind(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "unisolated" => Some(("/api/sandbox/unisolated", "consent.unisolated")),
        "extension-gui" => Some(("/api/sandbox/extension-gui", "consent.extension_gui")),
        _ => None,
    }
}

/// 동의를 기록할 데몬: 익스텐션 GUI는 번들을 주는 이 PC 데몬(`local`), 모듈 격리 해제는 고른 데몬(서버를 돌리는 곳)
fn consent_target(kind: &str) -> Option<&'static str> {
    (kind == "extension-gui").then_some("local")
}

/// 구성요소 이름은 `module-<이름>`·`ext-<id>` 꼴만 받는다 (경로·창 문구에 그대로 넣는다)
fn consent_path(kind: &str, component: &str) -> Option<(String, &'static str)> {
    let (base, key) = consent_kind(kind)?;
    let ok = !component.is_empty()
        && component.len() <= 128
        && component.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && component != "."
        && component != "..";
    ok.then(|| (format!("{base}/{component}"), key))
}

/// 확인되지 않은 구성요소 동의: 네이티브 확인 창에서 사용자가 허락했을 때만 데몬에 기록한다.
/// 취소하면 {success:false, error_code:"canceled"}
#[tauri::command]
pub async fn sandbox_consent_allow(app: AppHandle, window: WebviewWindow, kind: String, component: String) -> Value {
    let Some((path, key)) = consent_path(&kind, &component) else {
        return json!({ "success": false, "error": "Invalid consent request", "error_code": "invalid_request" });
    };
    let state = app.state::<AppState>();
    let vars = [("component", component.as_str())];
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(state.t(&format!("{key}.message"), &vars))
        .title(state.t(&format!("{key}.title"), &vars))
        .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
        .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancelCustom(
            state.t("consent.allow", &[]),
            state.t("cancel", &[]),
        ))
        .parent(&window)
        .show(move |ok| {
            let _ = tx.send(ok);
        });
    if !rx.await.unwrap_or(false) {
        return json!({ "success": false, "error_code": "canceled" });
    }
    match state.client.call_to(reqwest::Method::POST, &path, Some(&json!({})), 10000, consent_target(&kind)).await {
        Ok(data) => data,
        Err(e) => e.error_body(json!({ "success": false })),
    }
}

#[tauri::command]
pub fn app_ready(app: AppHandle) {
    lifecycle::app_ready(&app);
}

/// `/health`는 토큰 없이도 200을 준다. 보낸 토큰이 맞을 때만 실행 중으로 본다: 토큰이 어긋나면 API가 모두 401이다
#[tauri::command]
pub async fn daemon_status(app: AppHandle) -> Value {
    let client = &app.state::<AppState>().client;
    let (health, mut identity) = client.verified_health(1000).await;
    // 데몬이 다시 떠서 토큰이 바뀌었으면 한 번 다시 읽어 본다
    if !identity && health.is_ok() {
        let before = client.token();
        if client.load_token() && client.token() != before {
            identity = client.identity_valid(1000).await;
        }
    }
    if identity {
        lifecycle::resume_init(&app);
    }
    daemon_status_body(health, identity)
}

/// `in_parent_job`: 데몬을 띄운 프로그램이 꺼지면 데몬도 함께 꺼질 수 있다 (데몬의 `/health` `stops_with_launcher`)
fn daemon_status_body(health: Result<Value, String>, identity_valid: bool) -> Value {
    match health {
        Ok(v) if identity_valid => {
            let in_parent_job = v["stops_with_launcher"].as_bool().unwrap_or(false);
            json!({ "running": true, "message": "Daemon is running", "in_parent_job": in_parent_job })
        }
        Ok(_) => {
            json!({ "running": false, "error_code": "token_invalid", "message": "Daemon is running but rejects this app's token" })
        }
        Err(e) => json!({ "running": false, "message": format!("Daemon not responding: {}", e) }),
    }
}

#[tauri::command]
pub async fn daemon_restart(app: AppHandle) -> Value {
    lifecycle::daemon_restart(&app).await
}

/// React 종료 확인 창의 답
#[tauri::command]
pub fn app_close_response(app: AppHandle, choice: String) {
    window::close_answered();
    match choice.as_str() {
        // 인터페이스만 종료 — 창을 모두 닫고 트레이로 남는다, 데몬 유지
        "exit-interface" => {
            tauri::async_runtime::spawn(async move { lifecycle::interface_only_quit(&app).await });
        }
        "quit" => {
            if let Some(w) = app.get_webview_window(window::MAIN) {
                let _ = w.hide();
            }
            tauri::async_runtime::spawn(async move { lifecycle::clean_quit(&app).await });
        }
        _ => {}
    }
}

/// 트레이 팝업 버튼: open_window | switch_to_cli | start_daemon | stop_daemon | quit_all, 닫기만은 close. 팝업은 늘 닫는다.
/// async: 창 열기가 창을 새로 만들 수 있다 (동기 명령에서 창을 만들면 Windows에서 교착한다)
#[tauri::command]
pub async fn tray_action(app: AppHandle, action: String) -> Value {
    if let Some(w) = app.get_webview_window(window::TRAY_POPUP) {
        let _ = w.destroy();
    }
    json!({ "ok": action == "close" || tray::action(&app, &action) })
}

/// 트레이 팝업 렌더러가 잰 내용 높이(논리 px). 그 높이로 아이콘 옆에 놓고 보인다
#[tauri::command]
pub fn tray_popup_fit(app: AppHandle, height: f64) {
    window::fit_popup(&app, &window::TRAY, height);
}

// ── 바탕화면 오버레이 (`overlay.rs`) ──

/// 오버레이 렌더러가 잰 내용 크기(논리 px)와 웹뷰 배율. 아래 가운데 점을 지키며 크기를 맞추고 보인다
#[tauri::command]
pub fn overlay_fit(app: AppHandle, width: f64, height: f64, dpr: f64) {
    crate::overlay::fit(&app, width, height, dpr);
}

/// 펫을 우클릭했다: 펫 옆의 우클릭 판(`overlay-menu`)을 열거나 닫는다.
/// async: 창을 만든다 (동기 명령에서 창을 만들면 Windows에서 교착한다)
#[tauri::command]
pub async fn overlay_menu(app: AppHandle) -> bool {
    crate::overlay::toggle_menu(&app)
}

/// 우클릭 판 렌더러가 잰 내용 높이(논리 px). 그 높이로 펫 옆에 놓고 보인다
#[tauri::command]
pub fn overlay_menu_fit(app: AppHandle, height: f64) {
    crate::overlay::fit_menu(&app, height);
}

/// 우클릭 판의 크기 막대: 펫 크기(%)를 바꾸고 멈추면 저장한다. 고른 크기를 돌려준다
#[tauri::command]
pub fn overlay_set_scale(app: AppHandle, scale: f64) -> u32 {
    crate::overlay::set_scale(&app, scale)
}

/// 오버레이의 셸 동작: open_app(+ `route` `server:<id>`면 그 서버) | hide. async: 메인 창을 새로 만들 수 있다
#[tauri::command]
pub async fn overlay_action(app: AppHandle, action: String, route: Option<String>) -> Value {
    json!({ "ok": crate::overlay::action(&app, &action, route.as_deref()).await })
}

/// 설정 화면: {enabled, available, supported}
#[tauri::command]
pub async fn overlay_state(app: AppHandle) -> Value {
    crate::overlay::state(&app).await
}

/// 설정 화면의 켜기 스위치
#[tauri::command]
pub async fn overlay_set_enabled(app: AppHandle, enabled: bool) -> Value {
    json!({ "ok": crate::overlay::set_enabled(&app, enabled).await })
}

/// 오버레이를 끌기 시작한다. 셸이 끌어 옮긴 자리만 기억하도록(OS가 옮긴 자리와 가르도록) 창 끌기를 셸이 시작한다
#[tauri::command]
pub fn overlay_drag(app: AppHandle) {
    crate::overlay::drag(&app);
}

/// 익스텐션을 켜고 끄거나 설치·삭제한 뒤 메인 창이 부른다: 오버레이 창을 띄울지 다시 본다
#[tauri::command]
pub async fn overlay_sync(app: AppHandle) {
    crate::overlay::sync(&app).await;
}

/// 업데이트 적용 — 업데이터는 데몬이 띄운다. GUI는 다시 띄울 자기 경로만 알려 주고 종료한다
#[tauri::command]
pub async fn updater_launch_apply(app: AppHandle) -> Value {
    launch_updater_via(&app, "/api/updates/launch-updater").await
}

/// 상단 바 업데이트 알약 '준비됨'의 지금 다시 시작 — 데몬이 실패한 판 표시를 지우고 받아 둔 것으로 같은 길을 탄다
#[tauri::command]
pub async fn updater_restart(app: AppHandle) -> Value {
    launch_updater_via(&app, "/api/updates/restart").await
}

/// 사바 스토리지 '사바쨩 버전'의 직전 버전으로 되돌리기 — 데몬이 업데이터를 되돌리기로 띄우고 같은 길을 탄다
#[tauri::command]
pub async fn updater_rollback(app: AppHandle) -> Value {
    launch_updater_via(&app, "/api/updates/rollback").await
}

/// 업데이터를 띄우는 데몬 경로(`launch-updater`·`restart`·`rollback`, 응답이 같다)에 다시 띄울 자기 경로를 실어 보낸다
async fn launch_updater_via(app: &AppHandle, path: &str) -> Value {
    let relaunch: Vec<String> = std::env::current_exe()
        .map(|p| vec![p.to_string_lossy().into_owned()])
        .unwrap_or_default();
    let client = app.state::<AppState>().client.clone();
    match client
        .post(path, &json!({ "relaunch": relaunch, "gui_stays": true }), 10000)
        .await
    {
        Ok(data) if data["success"].as_bool() == Some(true) => {
            let handoff = update_handoff(&data);
            match handoff {
                UpdateHandoff::Quit => {
                    tracing::info!("[Updater] Daemon launched the updater; quitting GUI");
                    lifecycle::spawn_clean_quit(app, 500);
                }
                UpdateHandoff::AwaitDaemon => {
                    tracing::info!("[Updater] Daemon launched the updater; the GUI is unchanged and stays open");
                    app.state::<AppState>().life.expect_daemon_update();
                }
                UpdateHandoff::Stay => tracing::info!("[Updater] The daemon applied the update without restarting"),
            }
            launch_result(&data, handoff)
        }
        // 실패 이유는 데몬이 준 것(`error`·구성요소별 `errors`)만 넘긴다: 렌더러가 `errors`를 먼저 보인다
        Ok(data) => {
            let errors = data.get("errors").cloned().unwrap_or_else(|| json!([]));
            let mut body = json!({ "ok": false, "errors": errors });
            if let Some(error) = data.get("error").filter(|e| e.as_str().is_some_and(|s| !s.is_empty())) {
                body["error"] = error.clone();
            }
            body
        }
        Err(e) => e.error_body(json!({ "ok": false })),
    }
}

/// 업데이터를 띄우는 데몬 답에 따라 GUI가 할 일
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateHandoff {
    /// GUI도 바뀐다: 끝나고 업데이터가 다시 띄운다
    Quit,
    /// 데몬만 내려가 바뀐다: GUI는 남아 다시 뜬 데몬을 기다린다
    AwaitDaemon,
    /// 데몬이 내려가지 않았다 (`restart`가 받을 것이 없거나 모듈·익스텐션만 적용했다)
    Stay,
}

/// 데몬이 내려가지 않으면(`daemon_stopping`·`updater_launched`가 모두 거짓) 그대로 둔다.
/// 내려가면 GUI가 업데이트 대상이 아닐 때(`gui_restart: false`)만 남고, 그 밖에는 끝난다
fn update_handoff(launch: &Value) -> UpdateHandoff {
    let stopping =
        launch["daemon_stopping"].as_bool() == Some(true) || launch["updater_launched"].as_bool() == Some(true);
    if !stopping {
        UpdateHandoff::Stay
    } else if launch["gui_restart"].as_bool() == Some(false) {
        UpdateHandoff::AwaitDaemon
    } else {
        UpdateHandoff::Quit
    }
}

/// 렌더러에 돌려줄 결과: 데몬 답의 `daemon_stopping`·`updater_launched`·`errors`를 그대로 싣는다
fn launch_result(launch: &Value, handoff: UpdateHandoff) -> Value {
    json!({
        "ok": true,
        "gui_restart": handoff == UpdateHandoff::Quit,
        "updater_launched": launch["updater_launched"].as_bool().unwrap_or(false),
        "daemon_stopping": launch["daemon_stopping"].as_bool().unwrap_or(false),
        "errors": launch.get("errors").cloned().unwrap_or_else(|| json!([])),
    })
}

// ── 제거 ──

const INSTALLER_NAMES: &[&str] = &[
    "saba-chan-installer.exe",
    "Saba-chan Installer.exe",
    "saba-chan-installer",
];

fn find_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|d| INSTALLER_NAMES.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

#[cfg(windows)]
fn registry_install_location() -> Option<PathBuf> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Saba-chan")
        .ok()?;
    let loc: String = key.get_value("InstallLocation").ok()?;
    Some(PathBuf::from(loc.trim()))
}

#[cfg(not(windows))]
fn registry_install_location() -> Option<PathBuf> {
    None
}

/// 설치 루트·하위·상위·exe 폴더, 없으면 레지스트리 InstallLocation에서 인스톨러를 찾는다
fn find_installer(install_root: &Path) -> Option<PathBuf> {
    let mut dirs = vec![
        install_root.to_path_buf(),
        install_root.join("saba-chan-gui"),
        install_root.join(".."),
    ];
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir);
    }
    find_in(&dirs).or_else(|| registry_install_location().and_then(|d| find_in(&[d])))
}

/// 지울 프로그램과 인자. 창 제거기(`--uninstall`)가 있으면 그것을, 없는 설치(맥 .dmg 앱 묶음, 리눅스 묶음)는
/// GUI 옆 CLI(`--yes uninstall`, 같은 제거 라이브러리, 설정·서버는 남긴다)를 쓴다
fn uninstall_command(install_root: &Path, exe_dir: Option<&Path>) -> Option<(PathBuf, &'static [&'static str])> {
    if let Some(installer) = find_installer(install_root) {
        return Some((installer, &["--uninstall"]));
    }
    if cfg!(windows) {
        return None;
    }
    let cli = exe_dir?.join("saba-chan-cli");
    cli.is_file().then_some((cli, &["--yes", "uninstall"]))
}

/// 제거기를 분리 실행하고 GUI를 끝낸다 (cleanQuit이 데몬도 끈다)
#[tauri::command]
pub fn launch_uninstaller(app: AppHandle) -> Value {
    let state = app.state::<AppState>();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let Some((installer, args)) = uninstall_command(&state.install_root, exe_dir.as_deref()) else {
        return json!({ "success": false, "error": "Installer not found" });
    };
    tracing::info!("[Uninstall] Launching installer: {} {:?}", installer.display(), args);
    let mut cmd = std::process::Command::new(&installer);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(_) => {
            lifecycle::spawn_clean_quit(&app, 500);
            json!({ "success": true })
        }
        Err(e) => {
            tracing::error!("[Uninstall] Failed to launch installer: {}", e);
            json!({ "success": false, "error": e.to_string() })
        }
    }
}

// ── 설정·언어 ──

/// 로컬 설정 파일의 읽고-합치고-쓰기를 한 번에 하나씩
static LOCAL_SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 바꾼 칸만 받는다(JSON Merge Patch). 데몬이 응답하면 API(`PATCH`)로만 저장한다(단일 원천, 데몬이 잠근 채 합친다).
/// 데몬이 아예 응답하지 않을 때만 지금 로컬 설정에 같은 규칙으로 합쳐 파일에 쓴다
pub async fn save_settings(state: &AppState, s: &Value) -> bool {
    match state.client.patch("/api/config/gui", s, 5000).await {
        Ok(_) => return true,
        Err(e) if e.status.is_some() => {
            tracing::error!("[saveSettings] Daemon rejected settings: {}", e.message);
            return false;
        }
        Err(_) => {}
    }
    let _guard = LOCAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let mut merged = state.settings();
    saba_chan_updater_lib::config_file::merge_patch(&mut merged, s);
    save_local(state, &merged)
}

fn save_local(state: &AppState, s: &Value) -> bool {
    match settings::write_gui_section(&state.data_dir, s) {
        Ok(()) => {
            tracing::info!("[saveSettings] Daemon not reachable: saved locally");
            true
        }
        Err(e) => {
            tracing::error!("[saveSettings] Local save failed: {}", e);
            false
        }
    }
}

#[tauri::command]
pub fn settings_local_load(app: AppHandle) -> Value {
    app.state::<AppState>().settings()
}

/// 데몬이 응답하지 않을 때만 JS가 부른다. 로컬 설정에 덮어 쓰고 다른 네임스페이스는 보존
#[tauri::command]
pub fn settings_local_save(app: AppHandle, settings: Value) -> bool {
    let state = app.state::<AppState>();
    let _guard = LOCAL_SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let merged = settings::merge(state.settings(), &settings);
    // 연결 주소는 바꾸지 않는다: 지금 데몬은 옛 포트에 있고, 새 포트는 데몬을 다시 띄울 때 쓴다
    save_local(&state, &merged)
}

#[tauri::command]
pub fn settings_get_path(app: AppHandle) -> String {
    settings::config_path(&app.state::<AppState>().data_dir)
        .to_string_lossy()
        .into_owned()
}

#[tauri::command]
pub fn language_get(app: AppHandle) -> String {
    settings::language(&app.state::<AppState>().settings())
}

/// 저장은 데몬 API(실패 시 로컬). 트레이 문구도 새 언어로.
/// 데몬은 재시작하지 않는다 — 실행 중인 서버가 모두 끝나기 때문
#[tauri::command]
pub async fn language_set(app: AppHandle, language: String) -> Value {
    let state = app.state::<AppState>();
    let success = save_settings(&state, &json!({ "language": language })).await;
    state.reload_i18n(&language);
    tray::update_menu(&app);
    json!({ "success": success, "language": language })
}

/// 다룰 데몬: 고른 원격 데몬 hostId, 없으면 이 PC
#[tauri::command]
pub fn daemon_target_get(app: AppHandle) -> Value {
    json!({ "target": app.state::<AppState>().client.target() })
}

/// 다룰 데몬을 바꾼다. 이 뒤의 데몬 요청과 이벤트 스트림이 그 데몬으로 간다.
/// 저장하지 않는다: 앱을 열면 늘 메인 데몬(설정 `mainDaemon`)부터 보인다
#[tauri::command]
pub async fn daemon_target_set(app: AppHandle, target: Option<String>) -> Value {
    let state = app.state::<AppState>();
    let target = crate::daemon::DaemonClient::normalize_target(target);
    if state.client.target() != target {
        // 팝아웃 콘솔은 메인 창처럼 다시 읽히지 않으니 닫는다 (남기면 이전 데몬의 instanceId로 새 데몬에 명령한다)
        window::close_popouts(&app);
        state.client.set_target(target.clone());
        // 오버레이도 고른 데몬을 따른다: 새 데몬의 익스텐션·서버로 다시 띄운다
        crate::overlay::close(&app);
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move { crate::overlay::sync(&app2).await });
    }
    json!({ "success": true, "target": state.client.target() })
}

// ── 대화상자 ──

#[derive(Deserialize)]
pub struct FileFilter {
    name: String,
    extensions: Vec<String>,
}

fn default_filters() -> Vec<FileFilter> {
    let f = |name: &str, ext: &str| FileFilter {
        name: name.into(),
        extensions: vec![ext.into()],
    };
    if cfg!(windows) {
        vec![f("Executable Files", "exe"), f("All Files", "*")]
    } else if cfg!(target_os = "macos") {
        vec![f("Applications", "app"), f("All Files", "*")]
    } else {
        vec![f("All Files", "*")]
    }
}

fn with_filters<R: tauri::Runtime>(
    mut b: tauri_plugin_dialog::FileDialogBuilder<R>,
    filters: &[FileFilter],
) -> tauri_plugin_dialog::FileDialogBuilder<R> {
    for f in filters {
        // 리눅스(GTK)는 "*"를 "*.*"로 바꿔 확장자 없는 파일을 숨긴다. 필터가 없으면 모든 파일이 보인다
        if cfg!(target_os = "linux") && f.extensions.iter().all(|e| e == "*") {
            continue;
        }
        let exts: Vec<&str> = f.extensions.iter().map(String::as_str).collect();
        b = b.add_filter(&f.name, &exts);
    }
    b
}

type PathReply = tokio::sync::oneshot::Sender<Option<String>>;

fn reply(tx: PathReply) -> impl FnOnce(Option<tauri_plugin_dialog::FilePath>) + Send + 'static {
    move |p| {
        let _ = tx.send(p.map(|p| p.to_string()));
    }
}

#[tauri::command]
pub async fn dialog_open_file(app: AppHandle, filters: Option<Vec<FileFilter>>) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let filters = filters.unwrap_or_else(default_filters);
    with_filters(app.dialog().file(), &filters).pick_file(reply(tx));
    rx.await.ok().flatten()
}

#[tauri::command]
pub async fn dialog_open_folder(app: AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(reply(tx));
    rx.await.ok().flatten()
}

#[tauri::command(rename_all = "camelCase")]
pub async fn dialog_save_file(
    app: AppHandle,
    default_path: Option<String>,
    filters: Option<Vec<FileFilter>>,
) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut b = with_filters(app.dialog().file(), &filters.unwrap_or_default());
    if let Some(dp) = default_path.filter(|p| !p.is_empty()) {
        let dp = PathBuf::from(dp);
        if let Some(dir) = dp.parent().filter(|d| d.is_dir()) {
            b = b.set_directory(dir);
        }
        if let Some(name) = dp.file_name() {
            b = b.set_file_name(name.to_string_lossy());
        }
    }
    b.save_file(reply(tx));
    rx.await.ok().flatten()
}

// ── 셸·로그·버전·알림 ──

#[tauri::command]
pub fn shell_open_external(app: AppHandle, url: Option<String>) -> Value {
    let state = app.state::<AppState>();
    let Some(url) = url.filter(|u| !u.is_empty()) else {
        return json!({ "error": state.t("errors.url_missing", &[]) });
    };
    if !window::is_web_url(&url) {
        return json!({ "error": state.t("errors.url_not_web", &[]) });
    }
    match app.opener().open_url(url, None::<&str>) {
        Ok(()) => json!({ "success": true }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

#[tauri::command]
pub fn shell_open_path(app: AppHandle, path: Option<String>) -> Value {
    let state = app.state::<AppState>();
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return json!({ "error": state.t("errors.path_missing", &[]) });
    };
    // 폴더만 연다: 파일 경로를 셸에 넘기면 그 파일이 실행된다
    if !is_folder(&path) {
        return json!({ "error": state.t("errors.path_not_folder", &[]) });
    }
    let res = app.opener().open_path(path, None::<&str>);
    opened(res, state.t("errors.open_folder_failed", &[]))
}

/// 셸이 폴더를 열었는지: 실패하면 번역된 문구를 돌려준다 (원래 오류는 로그에만)
fn opened<E: std::fmt::Display>(res: Result<(), E>, failed: String) -> Value {
    match res {
        Ok(()) => json!({ "success": true }),
        Err(e) => {
            tracing::warn!("[Shell] open folder failed: {}", e);
            json!({ "error": failed })
        }
    }
}

fn is_folder(path: &str) -> bool {
    let path = std::path::Path::new(path);
    // macOS는 앱 묶음(.app 등)도 폴더지만 `open`이 그 앱을 실행한다
    path.is_dir() && !(cfg!(target_os = "macos") && is_bundle(path))
}

/// macOS 묶음: `.app` 폴더이거나 `Contents/Info.plist`가 있는 폴더
fn is_bundle(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) || path.join("Contents").join("Info.plist").is_file()
}

#[tauri::command]
pub fn logs_open_folder(app: AppHandle) -> Value {
    let state = app.state::<AppState>();
    let dir = state.data_dir.join("logs");
    if !dir.exists() {
        return json!({ "error": state.t("errors.no_log_folder", &[]) });
    }
    let res = app.opener().open_path(dir.to_string_lossy(), None::<&str>);
    opened(res, state.t("errors.open_folder_failed", &[]))
}

#[tauri::command]
pub fn app_get_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// OS 알림 (렌더러의 포트 충돌 알림 등)
#[tauri::command]
pub fn notify(app: AppHandle, title: String, body: String) {
    lifecycle::show_notification(&app, &title, &body, false);
}

// ── 콘솔 팝아웃 ──

/// 창을 만드는 명령은 async여야 한다: 동기 명령은 메인 스레드에서 돌아서, Windows에서는 창 생성이 끝나지 않고 GUI가 멈춘다
#[tauri::command(rename_all = "camelCase")]
pub async fn console_popout(app: AppHandle, instance_id: String, server_name: Option<String>) -> Value {
    window::open_popout(&app, &instance_id, server_name.as_deref().unwrap_or(""))
        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
}

#[tauri::command]
pub fn console_popout_list(app: AppHandle) -> Vec<String> {
    window::popout_list(&app)
}

#[tauri::command(rename_all = "camelCase")]
pub fn console_popin(app: AppHandle, instance_id: String) -> Value {
    window::popin(&app, &instance_id)
}

/// PIP를 닫는다. `reopen`: 다음에 다시 띄울지 (PIP의 닫기 버튼은 false, 서버가 꺼져 메인 창이 닫으면 true)
#[tauri::command(rename_all = "camelCase")]
pub async fn console_popout_close(app: AppHandle, instance_id: String, reopen: bool) -> Value {
    window::close_popout(&app, &instance_id, reopen).await
}

/// 다시 띄울 PIP의 instanceId (닫힐 때 기억해 둔 것)
#[tauri::command]
pub fn console_popout_saved(app: AppHandle) -> Vec<String> {
    window::popouts_to_reopen(&app.state::<AppState>().settings())
}

#[tauri::command(rename_all = "camelCase")]
pub fn console_toggle_always_on_top(app: AppHandle, instance_id: String, pinned: bool) -> Value {
    window::toggle_always_on_top(&app, &instance_id, pinned)
}

// ── 창 제어 (호출한 창에 적용) ──

#[tauri::command]
pub fn window_minimize(window: WebviewWindow) {
    let _ = window.minimize();
}

#[tauri::command]
pub fn window_maximize(window: WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

#[tauri::command]
pub fn window_is_maximized(window: WebviewWindow) -> bool {
    window.is_maximized().unwrap_or(false)
}

/// 테마 바탕색(`#rrggbb`)을 창과 웹뷰 바탕에 칠한다 (크기를 바꾸는 중 흰 바탕이 비치지 않게)
#[tauri::command]
pub fn window_set_background(window: WebviewWindow, color: String, theme: Option<tauri::Theme>) {
    // 창 단위로 재질의 테마를 바꾼다. None이면 Windows의 테마 변경을 다시 따른다.
    #[cfg(windows)]
    if let Err(err) = window.set_theme(theme) {
        tracing::warn!("창 테마 적용 실패: {err}");
    }
    #[cfg(not(windows))]
    let _ = theme;
    window::set_background(&window, &color);
}

/// 창 바탕 반투명(`gui.windowBackdrop`)을 이 창에 적용한다. 이 컴퓨터에서 쓸 수 있는 것과 켜졌는지를 돌려준다
#[tauri::command]
pub fn window_set_backdrop(window: WebviewWindow, config: serde_json::Value) -> serde_json::Value {
    window::set_backdrop(&window, config)
}

/// 메인 창이면 닫기 요청이 가로채여 app:closeRequest가 된다
#[tauri::command]
pub fn window_close(window: WebviewWindow) {
    let _ = window.close();
}

#[cfg(test)]
mod tests {

    /// 익스텐션 GUI 허락은 번들을 주는 이 PC 데몬에 기록한다 (원격 데몬을 고른 동안에도)
    #[test]
    fn gui_consent_goes_to_this_pcs_daemon() {
        assert_eq!(super::consent_target("extension-gui"), Some("local"));
        assert_eq!(super::consent_target("unisolated"), None);
    }

    #[test]
    fn a_failed_open_reports_the_translated_message_not_success() {
        let failed = "Couldn't open the folder".to_string();
        assert_eq!(opened(Err("os error 2"), failed.clone()), json!({ "error": failed }));
        assert_eq!(opened(Ok::<(), &str>(()), failed), json!({ "success": true }));
    }

    use super::*;

    /// 창 제거기가 없는 설치(맥 .dmg 앱 묶음, 리눅스 묶음)는 옆의 CLI로 지운다. 창 제거기가 있으면 그것을 쓴다
    #[cfg(unix)]
    #[test]
    fn without_the_window_uninstaller_the_cli_next_to_the_app_uninstalls() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(uninstall_command(dir, Some(dir)), None);
        std::fs::write(dir.join("saba-chan-cli"), b"").unwrap();
        assert_eq!(uninstall_command(dir, Some(dir)), Some((dir.join("saba-chan-cli"), &["--yes", "uninstall"][..])));
        std::fs::write(dir.join("saba-chan-installer"), b"").unwrap();
        assert_eq!(uninstall_command(dir, Some(dir)), Some((dir.join("saba-chan-installer"), &["--uninstall"][..])));
    }

    /// 데몬만 바뀌었으면 GUI는 끝나지 않고 다시 뜬 데몬을 기다린다. 데몬이 내려가지 않으면 기다리지도 않는다
    #[test]
    fn the_gui_quits_for_an_update_only_when_it_is_replaced() {
        let stopping = |gui_restart: bool| json!({"success": true, "updater_launched": true, "daemon_stopping": true, "gui_restart": gui_restart});
        assert_eq!(update_handoff(&stopping(true)), UpdateHandoff::Quit);
        assert_eq!(update_handoff(&stopping(false)), UpdateHandoff::AwaitDaemon);
        // `restart`가 받을 것이 없거나 모듈·익스텐션만 적용했다: 데몬은 그대로다
        let unchanged = json!({"success": true, "updater_launched": false, "daemon_stopping": false, "gui_restart": false, "errors": []});
        assert_eq!(update_handoff(&unchanged), UpdateHandoff::Stay);
    }

    /// 셸 결과에 데몬 답의 `daemon_stopping`·`updater_launched`·`errors`를 그대로 싣는다 (렌더러가 다시 읽을지 정한다)
    #[test]
    fn the_shell_result_carries_whether_the_daemon_stops() {
        let unchanged = json!({"success": true, "updater_launched": false, "daemon_stopping": false, "gui_restart": false, "errors": ["x"]});
        assert_eq!(
            launch_result(&unchanged, UpdateHandoff::Stay),
            json!({"ok": true, "gui_restart": false, "updater_launched": false, "daemon_stopping": false, "errors": ["x"]})
        );
        let stopping =
            json!({"success": true, "updater_launched": true, "daemon_stopping": true, "gui_restart": false});
        assert_eq!(
            launch_result(&stopping, UpdateHandoff::AwaitDaemon),
            json!({"ok": true, "gui_restart": false, "updater_launched": true, "daemon_stopping": true, "errors": []})
        );
    }

    /// `/health` 본문 문자열만으로 데몬 신원을 인정하지 않는다.
    #[test]
    fn the_daemon_counts_as_running_only_when_our_token_is_valid() {
        let running = |r: Result<Value, String>, identity| daemon_status_body(r, identity)["running"].clone();
        assert_eq!(running(Ok(json!({ "ok": true, "token": "valid" })), false), json!(false));
        assert_eq!(running(Ok(json!({ "ok": true, "token": "invalid" })), false), json!(false));
        assert_eq!(running(Ok(json!({ "ok": true })), true), json!(true));
        assert_eq!(running(Err("connection refused".into()), false), json!(false));
        assert_eq!(
            daemon_status_body(Ok(json!({ "token": "invalid" })), false)["error_code"],
            json!("token_invalid")
        );
    }

    /// 데몬이 알려 주는 `stops_with_launcher`로 GUI를 띄운 프로그램과 함께 끝날 수 있는지 알린다
    #[test]
    fn the_daemons_own_answer_decides_whether_it_stops_with_its_launcher() {
        let health = |stops: Value| Ok(json!({ "ok": true, "token": "valid", "stops_with_launcher": stops }));
        assert_eq!(daemon_status_body(health(json!(true)), true)["in_parent_job"], json!(true));
        assert_eq!(daemon_status_body(health(json!(false)), true)["in_parent_job"], json!(false));
        assert_eq!(
            daemon_status_body(Err("connection refused".into()), false)["in_parent_job"],
            Value::Null
        );
    }

    #[test]
    fn consent_path_takes_only_known_kinds_and_plain_names() {
        assert_eq!(
            consent_path("extension-gui", "ext-docker"),
            Some(("/api/sandbox/extension-gui/ext-docker".into(), "consent.extension_gui"))
        );
        assert_eq!(consent_path("unisolated", "module-palworld").unwrap().0, "/api/sandbox/unisolated/module-palworld");
        for (kind, component) in [
            ("other", "ext-x"),
            ("unisolated", ""),
            ("unisolated", ".."),
            ("unisolated", "a/b"),
            ("unisolated", "a%2fb"),
            ("extension-gui", "ext-x?y=1"),
            ("extension-gui", "ext x"),
        ] {
            assert!(consent_path(kind, component).is_none(), "{kind} {component:?}");
        }
    }

    /// 셸도 바꾼 칸만 넘긴다. 데몬이 없으면 지금 로컬 설정에 칸 단위로 합쳐 써서 다른 값을 지우지 않는다
    #[tokio::test]
    async fn a_local_save_keeps_the_settings_it_was_not_given() {
        let dir = tempfile::tempdir().unwrap();
        let popouts = json!({ "a": { "width": 800, "reopen": true }, "b": { "reopen": true } });
        settings::write_gui_section(dir.path(), &json!({ "theme": "dark", "consolePopouts": popouts })).unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let state = AppState {
            client: std::sync::Arc::new(crate::daemon::DaemonClient::new(
                format!("http://{closed}"),
                dir.path().join("token"),
            )),
            data_dir: dir.path().to_path_buf(),
            install_root: dir.path().to_path_buf(),
            after_update: false,
            tray_start: false,
            i18n: std::sync::RwLock::new(crate::i18n::I18n::load("ko", None)),
            life: crate::lifecycle::Lifecycle::default(),
        };
        assert!(save_settings(&state, &json!({ "language": "ja" })).await);
        let saved = state.settings();
        assert_eq!(saved["theme"], "dark");
        assert_eq!(saved["language"], "ja");
        // PIP 하나의 한 칸만 바꿔도 그 PIP의 다른 칸과 다른 PIP는 남는다
        assert!(save_settings(&state, &json!({ "consolePopouts": { "a": { "reopen": false } } })).await);
        assert_eq!(
            state.settings()["consolePopouts"],
            json!({ "a": { "width": 800, "reopen": false }, "b": { "reopen": true } })
        );
    }

    #[test]
    fn open_path_accepts_only_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.bat");
        std::fs::write(&file, "echo").unwrap();
        assert!(is_folder(dir.path().to_str().unwrap()));
        assert!(!is_folder(file.to_str().unwrap()));
        assert!(!is_folder(dir.path().join("missing").to_str().unwrap()));
        // macOS에서는 앱 묶음을 열면 앱이 실행되므로 폴더로 보지 않는다
        let app = dir.path().join("X.app");
        let plain = dir.path().join("server");
        std::fs::create_dir_all(plain.join("Contents")).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        let framework = dir.path().join("Lib.bundle");
        std::fs::create_dir_all(framework.join("Contents")).unwrap();
        std::fs::write(framework.join("Contents/Info.plist"), "").unwrap();
        assert!(is_bundle(&app) && is_bundle(&framework) && !is_bundle(&plain));
        assert_eq!(is_folder(app.to_str().unwrap()), !cfg!(target_os = "macos"));
        assert!(is_folder(plain.to_str().unwrap()));
    }
}
