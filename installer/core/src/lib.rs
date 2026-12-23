//! Saba-chan 설치·제거 엔진 (창과 무관)
//!
//! 창 인스톨러(`installer/gui`)와 `saba-chan-cli install`이 같은 설치 순서를 쓴다.
//! 진행은 `InstallHooks::progress`로 알리고, 권한 상승은 창 인스톨러만 `InstallHooks::elevate_create_dir`로 한다.

#[cfg(target_os = "windows")]
pub mod registry;
pub mod release;
pub mod runtime_bootstrap;
pub mod shortcuts;
pub mod traces;
pub mod uninstall;
pub mod user_path;

pub use release::VerifiedRelease;
use saba_chan_updater_lib::component_dirs;
use saba_chan_updater_lib::config_file::ConfigFile;
use saba_chan_updater_lib::constants;
pub use saba_chan_updater_lib::profile::Profile;
use saba_chan_updater_lib::relay::{self, ReleaseManifest};
use saba_chan_updater_lib::UpdateManager;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 설치기 버전 — 설치기 컴포넌트(`versions.toml` installer)와 같이 간다
const INSTALLER_VERSION: &str = env!("CARGO_PKG_VERSION");

// 타입

/// 설치 진행 상태
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InstallProgress {
    pub step: String,
    pub message: String,
    pub percent: i32,
    pub complete: bool,
    pub error: Option<String>,
    pub installed_components: Vec<String>,
    /// 현재 다운로드 중인 파일 이름
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_file: Option<String>,
    /// 현재 다운로드 수신 바이트
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_received: Option<u64>,
    /// 현재 다운로드 전체 바이트 (Content-Length)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_total: Option<u64>,
    /// 설치는 끝났지만 실패한 단계 (완료 때만)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// 설치 로그 경로 (경고가 있을 때만)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    /// 실패 종류 (화면이 번역 문구를 고른다. `message`는 원문 그대로 함께 보인다)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// 사용 가능한 모듈 정보
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    /// 이 모듈이 요구하는 익스텐션 ID 목록 (예: ["steamcmd", "ue4-ini"])
    #[serde(default)]
    pub required_extensions: Vec<String>,
    /// 언어 → 이름·설명 (카탈로그 meta, 모듈 locales에서). 없으면 `name`·`description`
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub display_names: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub descriptions: HashMap<String, String>,
    /// 모듈이 선언한 OS·CPU (`module_support` 이름). 비었으면 선언하지 않았다
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// 이 OS·CPU에서 돌지 않는 이유 (`"os"`·`"arch"`). 돌면 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_reason: Option<String>,
}

/// 설치가 어느 경로로 끝나든 임시 폴더를 지운다 (실패하고 다시 시도하면 새 프로세스는 다른 폴더를 쓴다)
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 이 구성에 들지 않는 GUI 실행 파일·바로가기를 지우고, 그 구성요소의 설치 기록(installed-manifest, `records`의 파일 해시)을 뺀다.
/// GUI를 지우지 못하면 기록을 그대로 두고 실패한다: 남은 GUI를 업데이터가 더는 손대지 않게 되기 때문이다.
/// 파일 해시 기록을 고치지 못한 것은 경고로 돌려준다 (무결성 검사에 "파일 없음"으로 보일 뿐이다)
fn drop_parts_outside(
    profile: Profile,
    install_dir: &Path,
    records: &Path,
    installed: &mut HashMap<String, String>,
) -> Result<Option<String>, String> {
    if !profile.includes("gui") {
        shortcuts::remove_shortcuts_into(install_dir, shortcuts::ALL_SHORTCUT_NAMES);
        for exe in saba_chan_updater_lib::GUI_EXE_NAMES
            .iter()
            .map(|name| install_dir.join(name))
            .filter(|exe| exe.is_file())
        {
            std::fs::remove_file(&exe).map_err(|e| format!("Failed to remove {}: {}", exe.display(), e))?;
        }
    }
    installed.retain(|key, _| profile.includes(key));
    Ok(
        saba_chan_updater_lib::integrity::retain_at(records, |key| profile.includes(key))
            .err()
            .map(|e| format!("Failed to update {}: {}", records.display(), e)),
    )
}

/// 설치 설정 (스냅샷)
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_path: PathBuf,
    pub language: String,
    /// 데스크톱이면 GUI와 바로가기까지, 헤드리스면 GUI 없이 설치한다. `install-profile.json`에 적는다
    pub profile: Profile,
    // 바로가기는 Windows에서만 만든다
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcut: bool,
    pub selected_modules: Vec<String>,
    /// 미리 받아 둔 검증된 manifest. 없으면 설치가 받는다
    pub release: Option<VerifiedRelease>,
    /// 설치할 때 고른 업데이트 채널 (`release::CHANNELS`). 그 채널의 최신 판을 받고(미리 받은 `release`도 같은 채널로 받은 것이어야 한다),
    /// 설치 뒤의 업데이트도 그 채널로 받게 `config.json`의 `updates.channel`에 적는다. 없으면 설치기 빌드의 채널로 받고 설정은 건드리지 않는다
    pub channel: Option<String>,
    /// 모듈 메타데이터 (required_extensions 해석용)
    pub module_metadata: Vec<ModuleInfo>,
    /// 설치 폴더에 `saba-chan-installer.exe`로 남길 제거기 (창 인스톨러는 자기 exe). 없으면 남기지 않는다
    pub uninstaller_exe: Option<PathBuf>,
    /// 모듈·익스텐션을 둘 폴더 (그 아래 `modules`·`extensions`). 없으면 지금 위치(처음이면 데이터 폴더). 있던 파일은 옮긴다
    pub components_dir: Option<PathBuf>,
}

/// 설치가 부르는 바깥 동작
pub trait InstallHooks: Send + Sync {
    /// 단계마다 (다운로드는 받는 동안 계속). 받기와 같은 작업에서 불리므로 막지 않는다 (무거운 일은 채널로 넘긴다)
    fn progress(&self, progress: &InstallProgress);

    /// 쓸 수 없는 설치 폴더를 권한 상승으로 만든다. 기본은 상승하지 않고 이유를 돌려준다
    fn elevate_create_dir(&self, dir: &Path) -> Result<(), String> {
        Err(format!(
            "{} is not writable; choose another folder or run with administrator rights",
            dir.display()
        ))
    }
}

// 설치

/// 그 폴더에 설치하려면 관리자 확인이 필요한지 (설치 버튼의 방패, 설치 폴더 준비). 폴더를 만들지 않고
/// 가장 가까운 있는 폴더에 시험 파일을 써 본다 (만들 수 있는 곳이면 그 아래도 쓸 수 있다)
pub fn needs_admin(dir: &Path) -> bool {
    let Some(existing) = dir.ancestors().find(|d| d.is_dir()) else {
        return true;
    };
    let probe = existing.join(".saba-write-test");
    match std::fs::write(&probe, b"test") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(_) => true,
    }
}

/// 설치 폴더 준비: 받을 수 있는 곳인지 확인하고, 만들고, 쓸 수 없으면 권한을 올려 만든다.
/// 창 인스톨러는 설치 화면(애니메이션)으로 넘어가기 전에 이것만 먼저 불러 권한 확인을 끝낸다.
/// 실패하면 (오류 코드, 메시지), 설치는 이어가되 알릴 일이 있으면 `Ok(Some(경고))`
pub fn prepare_install_dir(
    install_dir: &Path,
    hooks: &dyn InstallHooks,
) -> Result<Option<String>, (&'static str, String)> {
    // 설치 폴더는 제거기가 통째로 지울 수 있다: 상대 경로나 사용자 데이터·모듈·익스텐션 폴더와 겹치는 곳은 받지 않는다
    if let Err(reason) = check_install_dir(install_dir, &component_dirs::Layout::current()) {
        return Err((
            "invalid_install_dir",
            format!("Cannot install into {} ({})", install_dir.display(), reason),
        ));
    }
    // 한 PC에는 설치본 하나만 둔다: 설치본들이 사용자 데이터 폴더(설정·인스턴스·기록)를 함께 쓴다
    if let Some(other) = other_install(install_dir) {
        return Err((
            "installed_elsewhere",
            format!(
                "Saba-chan is already installed in {}. Update or remove that install first.",
                other.display()
            ),
        ));
    }
    // 설치기가 새로 만든 폴더만 전용 폴더로 표시한다 (제거기가 폴더째 지워도 되는 곳).
    // 원래 있던 빈 폴더(드라이브 루트, 문서 폴더 등)는 나중에 다른 파일이 생길 수 있어 표시하지 않는다
    let dedicated = !install_dir.is_dir() || install_dir.join(uninstall::INSTALL_MARKER).is_file();
    let _ = std::fs::create_dir_all(install_dir); // 이미 있어도 OK

    let needs_elevation = needs_admin(install_dir);

    if needs_elevation {
        hooks.progress(&InstallProgress {
            step: "elevate".into(),
            message: "Requesting administrator privileges...".into(),
            percent: 1,
            ..Default::default()
        });
        if let Err(elev_err) = hooks.elevate_create_dir(install_dir) {
            return Err(("elevation_failed", format!("Failed to create directory: {}", elev_err)));
        }
    }

    // 폴더를 만든 바로 뒤에 표시한다: 미리 준비한 뒤 설치하거나, 내려받다 실패한 뒤 다시 시도해도 전용 폴더로 남는다
    if dedicated {
        if let Err(e) = std::fs::write(install_dir.join(uninstall::INSTALL_MARKER), b"") {
            return Ok(Some(format!("Failed to mark the install folder: {}", e)));
        }
    }
    Ok(None)
}

/// 설치 실행. 마지막 진행(완료 또는 실패)을 알리고 돌려준다
pub async fn install(config: InstallOptions, hooks: &dyn InstallHooks) -> InstallProgress {
    let emit = |step: &str, msg: &str, pct: i32| {
        hooks.progress(&InstallProgress {
            step: step.to_string(),
            message: msg.to_string(),
            percent: pct,
            ..Default::default()
        });
    };
    let fail = |code: &str, msg: &str| {
        // 안내하는 로그 파일에 실패 원인이 남도록 먼저 기록한다
        tracing::error!("[{}] {}", code, msg);
        let p = InstallProgress {
            step: "error".into(),
            message: msg.to_string(),
            error: Some(msg.to_string()),
            log_path: Some(log_file_path().display().to_string()),
            error_code: Some(code.to_string()),
            ..Default::default()
        };
        hooks.progress(&p);
        p
    };

    // 설치는 계속하되 사용자가 알아야 하는 실패 (로그 파일과 완료 화면에 남는다)
    let warnings = std::sync::Mutex::new(Vec::<String>::new());
    let warn = |msg: String| {
        tracing::warn!("{}", msg);
        if let Ok(mut w) = warnings.lock() {
            w.push(msg);
        }
    };

    if let Some(chosen) = config.channel.as_deref().filter(|c| !release::CHANNELS.contains(c)) {
        return fail("channel_invalid", &format!("Unknown update channel: {}", chosen));
    }

    // Step 1: 설치 디렉토리 생성 + 쓰기 권한 확인 (0-5%)
    emit("prepare", "Creating install directory...", 2);
    let install_dir = config.install_path.clone();
    match prepare_install_dir(&install_dir, hooks) {
        Ok(Some(w)) => warn(w),
        Ok(None) => {}
        Err((code, msg)) => return fail(code, &msg),
    }

    // 모듈·익스텐션 위치는 받기 전에 확인한다 (옮기기는 데몬을 끈 뒤)
    if let Some(chosen) = &config.components_dir {
        if let Err(e) = check_components_dir(chosen, &component_dirs::Layout::current(), &install_dir) {
            return fail(
                "components_dir_invalid",
                &format!("Cannot use {} for modules and extensions ({})", chosen.display(), e),
            );
        }
    }

    // Step 2: 서명된 릴리즈 manifest (5-10%)
    emit("fetch", "Fetching release information...", 7);
    let manifest = match config.release.clone() {
        Some(m) => m,
        None => match release::fetch_latest(config.channel.as_deref()).await {
            Ok(m) => m,
            Err(e) => return fail(e.code(), &e.to_string()),
        },
    }
    .for_profile(config.profile);

    // 설치기 자체가 이 릴리즈를 설치할 수 있는 버전인지
    if let Some(required_version) = release::required_installer_version(&manifest, config.uninstaller_exe.is_some()) {
        if version_compare(INSTALLER_VERSION, required_version) == std::cmp::Ordering::Less {
            return fail(
                "installer_outdated",
                &format!(
                    "This installer (v{}) is outdated. Version v{} or later is required. \
                     Please download the latest installer.",
                    INSTALLER_VERSION, required_version
                ),
            );
        }
    }

    // Step 3: R2에서 받고 SHA-256 확인 후 압축 해제 (10-45%)
    // 하나라도 실패하면 설치를 멈춘다. 반쯤 설치된 앱은 업데이터도 고치기 어렵다.
    // 필수 컴포넌트가 빠진 릴리즈는 기존 설치를 건드리기 전에 멈춘다
    let components = match release::installable(&manifest, config.profile, installer_from_release(config.uninstaller_exe.is_some())) {
        Ok(c) => c,
        Err(missing) => {
            let msg = format!("The release is missing required components: {}", missing.join(", "));
            return fail("release_incomplete", &msg);
        }
    };

    let total = components.len().max(1);
    let mut installed = Vec::new();
    let temp_dir = release::work_dir();
    let _cleanup = RemoveOnDrop(temp_dir.clone());
    let _ = std::fs::create_dir_all(&temp_dir);

    // 모두 받고 검증한 뒤에야 설치 폴더를 건드린다: 받다 실패해도 있던 설치는 그대로 돈다
    let fetched = fetch_all(&components, &temp_dir, |i, key, info, temp_file| {
        let pct = 10 + (i * 30 / total) as i32;
        emit("download", &format!("Downloading {}...", key), pct);
        let file_name = info.filename.clone();
        let key_name = key.to_string();
        let progress_cb = move |received: u64, total_bytes: Option<u64>| {
            let mb_received = received as f64 / 1_048_576.0;
            let msg = match total_bytes {
                Some(total) => format!(
                    "Downloading {} — {:.1}/{:.1} MB ({}%)",
                    key_name,
                    mb_received,
                    total as f64 / 1_048_576.0,
                    received * 100 / total.max(1)
                ),
                None => format!("Downloading {} — {:.1} MB", key_name, mb_received),
            };
            hooks.progress(&InstallProgress {
                step: "download".to_string(),
                message: msg,
                percent: pct,
                download_file: Some(file_name.clone()),
                download_received: Some(received),
                download_total: total_bytes,
                ..Default::default()
            });
        };
        async move { release::download(info, &temp_file, progress_cb).await }
    })
    .await;
    let fetched = match fetched {
        Ok(f) => f,
        Err((code, msg)) => return fail(code, &msg),
    };

    // 덮어쓰기 설치: 이 폴더의 데몬이 떠 있으면 먼저 끈다 (파일 잠금 방지)
    if let Err(e) = uninstall::stop_saba_processes(&install_dir, uninstall::Scope::Install).await {
        return fail("daemon_running", &e);
    }
    // 깨진 기록은 사본으로 옮겨 두고 새로 쓴다 (빈 표로 읽어 덮어쓰면 그 내용이 흔적 없이 사라진다)
    let mut installed_versions = UpdateManager::read_installed_manifest_for_update().unwrap_or_else(|e| {
        tracing::warn!("installed-manifest.json could not be read: {}", e);
        UpdateManager::load_installed_manifest()
    });
    let placed = place_components(&install_dir, &components, &fetched, |i, key| {
        emit(
            "extract",
            &format!("Extracting {}...", key),
            40 + (i * 5 / total) as i32,
        );
    });
    if let Err((key, e)) = placed {
        return fail("extract_failed", &format!("Failed to extract {}: {}", key, e));
    }
    for (key, info) in &components {
        installed_versions.insert(key.to_string(), info.version.clone());
        installed.push(key.to_string());
    }

    // Step 3.4: 고른 위치로 모듈·익스텐션 폴더를 옮긴다 (있던 파일은 복사·검증 뒤 옮기고, 실패하면 그대로 둔다)
    if let Some(chosen) = &config.components_dir {
        emit("components-dir", "Moving modules and extensions...", 45);
        match move_components(chosen) {
            Ok(left) => left
                .into_iter()
                .for_each(|p| warn(format!("Could not remove {} after moving it", p.display()))),
            Err(e) => {
                return fail(
                    "components_dir_failed",
                    &format!("Could not move modules and extensions to {}: {}", chosen.display(), e),
                )
            }
        }
    }

    // Step 4: 모듈 다운로드 및 설치 (45-55%)
    install_modules(hooks, &manifest, &config.selected_modules, &config.module_metadata, &mut installed, &warn).await;

    // Step 5: 포터블 Python 다운로드 + venv 생성 (55-70%)
    emit("runtime-python", "Preparing Python runtime...", 57);
    prepare_python(hooks, &install_dir, &mut installed, &warn).await;

    // Step 7: 설정 파일 생성 (85-88%)
    emit("config", "Setting up configuration...", 86);
    setup_config(&install_dir);

    // Step 8: 언어 설정 저장 (88-90%)
    emit("config-lang", "Saving language settings...", 89);
    save_language_setting(&config.language);
    if let Some(channel) = &config.channel {
        save_channel_setting(&ConfigFile::default_location(), channel);
    }

    // Step 9: 레지스트리 등록 (90-95%). 제거 항목이 없는 설치(CLI)도 폴더 목록에는 남겨, 다른 설치본을 지울 때 공용 데이터를 지키게 한다
    emit("registry", "Registering application...", 92);
    if let Err(e) = saba_chan_updater_lib::uninstall_entry::remember_install(&installs_file(), &install_dir) {
        warn(format!("Failed to record the install folder: {}", e));
    }
    #[cfg(target_os = "windows")]
    {
        if let Err(e) =
            registry::register_uninstall_entry(&install_dir, manifest.display_version(), config.uninstaller_exe.as_deref())
        {
            warn(format!("Failed to register in Installed apps: {}", e));
        }
    }

    // Step 10: 바로가기 (95-100%). 헤드리스 설치는 GUI가 없어 만들지 않는다. 리눅스는 앱 메뉴 항목이다
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if config.profile == Profile::Desktop {
        emit("shortcuts", "Creating shortcuts...", 96);
        let gui_exe = saba_chan_updater_lib::find_gui_exe(&install_dir);
        let app_name = localized_app_name(&config.language);

        // 이 설치가 전에 만든 바로가기 제거 (언어 변경 시 이전 이름의 잔재 방지).
        // 다른 폴더에 설치된 같은 이름의 바로가기는 둔다
        shortcuts::remove_shortcuts_into(&install_dir, shortcuts::ALL_SHORTCUT_NAMES);

        match &gui_exe {
            Some(gui_exe) => {
                if config.create_desktop_shortcut {
                    if let Err(e) = shortcuts::create_desktop_shortcut(gui_exe, app_name) {
                        warn(format!("Desktop shortcut failed: {}", e));
                    }
                }
                if config.create_start_menu_shortcut {
                    if let Err(e) = shortcuts::create_start_menu_shortcut(gui_exe, app_name) {
                        warn(format!("Start menu shortcut failed: {}", e));
                    }
                }
            }
            None => warn(format!(
                "No GUI executable in {}; shortcuts not created",
                install_dir.display()
            )),
        }
    }

    // 짧은 명령 `saba-chan`: Windows는 설치 폴더의 `bin`(실행기 하나)을 사용자 PATH에 넣는다. 리눅스·맥은 `~/.local/bin`에 링크를 둔다
    match user_path::add(&install_dir) {
        Ok(true) => tracing::info!("[Install] Added {} to the user PATH", install_dir.join(user_path::BIN_DIR).display()),
        Ok(false) => {}
        Err(e) => warn(format!("The saba-chan command was not added to PATH: {}", e)),
    }

    // 맥: 바로가기 대신 앱 묶음(`~/Applications/Saba-chan.app`)의 묶음 정보·아이콘을 제자리에 놓는다.
    // 헤드리스로 덮으면 GUI가 지워지므로 열리지 않는 묶음 정보를 걷는다
    #[cfg(target_os = "macos")]
    if config.profile == Profile::Desktop {
        emit("shortcuts", "Creating the app bundle...", 96);
        if let Err(e) = saba_chan_updater_lib::app_bundle::place_files(&install_dir) {
            warn(format!("App bundle files were not placed: {}", e));
        }
    } else {
        saba_chan_updater_lib::app_bundle::remove_shell(&install_dir);
    }

    // Step 10.5: 설치한 버전 기록 (업데이터가 같은 파일을 읽는다)
    emit("manifest", "Recording installed versions...", 98);
    // 설치 폴더에 남긴 제거기 사본도 기록한다. 업데이터가 이 버전을 보고 사본을 바꾼다
    // 복사가 실패해 옛 사본이 남았으면 기록하지 않는다 (새 버전으로 적으면 업데이터가 옛 사본을 안 바꾼다)
    let copy = install_dir.join(saba_chan_updater_lib::INSTALLER_EXE);
    if config
        .uninstaller_exe
        .as_deref()
        .is_some_and(|me| is_copy_of(&copy, me))
    {
        installed_versions.insert("installer".to_string(), INSTALLER_VERSION.to_string());
    }
    // 데스크톱 설치 위에 헤드리스로 덮으면 남은 GUI와 그 기록을 지운다 (업데이터가 다시 손대지 않아 낡은 채 남는다)
    match drop_parts_outside(
        config.profile,
        &install_dir,
        &saba_chan_updater_lib::integrity::records_path(),
        &mut installed_versions,
    ) {
        Ok(problem) => problem.into_iter().for_each(&warn),
        Err(e) => return fail("profile_failed", &e),
    }
    // 업데이터·데몬이 이 구성에 드는 것만 받는다 (헤드리스 설치에 GUI가 끌려 들어오지 않게)
    // 기록이 없으면 데스크톱으로 읽히므로, 헤드리스는 기록하지 못하면 설치를 실패로 끝낸다 (조용히 GUI를 받게 되지 않게)
    // 헤드리스 위에 데스크톱으로 덮다가 기록하지 못해도 실패다 (헤드리스 기록이 남아 새 GUI가 업데이트에서 빠진다)
    if let Err(e) = config.profile.save() {
        if config.profile != Profile::Desktop || Profile::load() != Profile::Desktop {
            return fail("profile_failed", &format!("Failed to write install profile: {}", e));
        }
        warn(format!("Failed to write install profile: {}", e));
    }
    if let Err(e) = UpdateManager::save_installed_manifest(&installed_versions) {
        warn(format!("Failed to write installed manifest: {}", e));
    }
    // 0.1.12 전 설치 위에 덮었으면 이제 설치기가 업데이트를 맡는다: 남은 옛 업데이터와 그 기록을 걷는다
    saba_chan_updater_lib::retire_legacy_updater_at(
        &install_dir,
        &saba_chan_updater_lib::constants::resolve_installed_manifest_path(),
        &saba_chan_updater_lib::integrity::records_path(),
    );

    // 완료. 레지스트리·바로가기 등 실패한 단계는 숨기지 않고 완료 화면에 함께 보여 준다
    let warnings = warnings.into_inner().unwrap_or_default();
    let final_progress = InstallProgress {
        step: "complete".into(),
        message: if warnings.is_empty() {
            format!("{} components installed!", installed.len())
        } else {
            format!(
                "{} components installed, with problems:\n{}\nLog: {}",
                installed.len(),
                warnings.join("\n"),
                log_file_path().display()
            )
        },
        percent: 100,
        complete: true,
        installed_components: installed,
        log_path: (!warnings.is_empty()).then(|| log_file_path().display().to_string()),
        warnings,
        ..Default::default()
    };
    hooks.progress(&final_progress);

    // 임시 디렉토리 정리
    final_progress
}


/// 단계 하나를 알린다
fn emit_step(hooks: &dyn InstallHooks, step: &str, message: &str, percent: i32) {
    hooks.progress(&InstallProgress { step: step.to_string(), message: message.to_string(), percent, ..Default::default() });
}

/// 고른 모듈과 그 모듈이 쓰는 익스텐션을 받아 둔다 (익스텐션은 켠다). 하나가 실패해도 나머지는 계속한다
async fn install_modules(
    hooks: &dyn InstallHooks,
    manifest: &ReleaseManifest,
    selected: &[String],
    metadata: &[ModuleInfo],
    installed: &mut Vec<String>,
    warn: &(dyn Fn(String) + Sync),
) {
    if selected.is_empty() {
        return;
    }
    emit_step(hooks, "modules-download", "Downloading game modules...", 47);

    let modules_dir = constants::resolve_modules_dir();
    for module_id in selected {
        let key = format!("{}{}", relay::MODULE_PREFIX, module_id);
        let Some(info) = manifest.components.get(&key) else {
            warn(format!("Module '{}' is not in the release", module_id));
            continue;
        };
        emit_step(hooks, "modules-download", &format!("Installing module: {}...", module_id), 49);
        match release::install_addon(&key, info, &modules_dir.join(module_id)).await {
            Ok(()) => installed.push(format!("module:{}", module_id)),
            Err(e) => warn(format!("Failed to install module '{}': {}", module_id, e)),
        }
    }

    // ── Fix 3: 모듈 의존 익스텐션 자동 설치 ──
    emit_step(hooks, "extensions", "Checking required extensions...", 54);
    let required_extensions = collect_required_extensions(selected, metadata);

    if !required_extensions.is_empty() {
        tracing::info!("선택된 모듈에 필요한 익스텐션: {:?}", required_extensions);

        let (ext_names, failed) = install_required_extensions(hooks, manifest, &required_extensions).await;
        // 고른 모듈이 쓰는 것이니 켜 둔다 (데몬이 시작할 때 `extensions.enabled`를 읽는다)
        if let Err(e) = enable_extensions(&ConfigFile::default_location(), &ext_names) {
            warn(format!("Installed extensions could not be enabled ({}); enable them in Settings → Extensions", e));
        }
        for name in ext_names {
            installed.push(format!("extension:{}", name));
        }
        for e in failed {
            warn(e);
        }
    }
}

/// 포터블 Python과 venv를 준비한다. 기존 런타임이 손상되었으면 지우고 다시 받는다.
/// 실패해도 설치는 계속한다: 데몬이 시작할 때 다시 시도한다
/// Python을 받는 동안은 다른 컴포넌트처럼 받은 크기를 알린다 (화면이 멈춰 보이지 않게)
async fn prepare_python(hooks: &dyn InstallHooks, install_dir: &Path, installed: &mut Vec<String>, warn: &(dyn Fn(String) + Sync)) {
    let runtime_data_dir = runtime_bootstrap::resolve_runtime_data_dir(install_dir);
    let _ = std::fs::create_dir_all(&runtime_data_dir);
    let on_download = |received: u64, total: Option<u64>| {
        let mb = received as f64 / 1_048_576.0;
        let message = match total {
            Some(total) => format!("Downloading Python — {:.1}/{:.1} MB ({}%)", mb, total as f64 / 1_048_576.0, received * 100 / total.max(1)),
            None => format!("Downloading Python — {:.1} MB", mb),
        };
        hooks.progress(&InstallProgress {
            step: "runtime-python".to_string(),
            message,
            percent: 57,
            download_file: Some("Python".to_string()),
            download_received: Some(received),
            download_total: total,
            ..Default::default()
        });
    };
    match runtime_bootstrap::setup_python_with_repair(&runtime_data_dir, &on_download).await {
        Ok(python_path) => {
            tracing::info!("Python 환경 준비 완료: {}", python_path.display());
            installed.push("runtime:python".to_string());
        }
        Err(e) => warn(format!("Python runtime was not prepared ({}); Saba-chan will retry on first start", e)),
    }
}

// 맥 앱 묶음: 처음 켤 때 준비 (`--setup`)

/// 고른 모듈을 앱 묶음에 든 코어(`core_version`, 실행 파일은 모두 같은 판)로 돌 수 있는 것과 아닌 것으로 나눈다.
/// 모듈·익스텐션끼리의 요구는 받는 쪽이 맞추므로 실행 파일 컴포넌트에 대한 요구만 본다
fn modules_for_bundled_core(manifest: &ReleaseManifest, selected: &[String], core_version: &str) -> (Vec<String>, Vec<String>) {
    let is_addon = |k: &str| k.starts_with(relay::MODULE_PREFIX) || k.starts_with(relay::EXTENSION_PREFIX);
    let bundled: HashMap<String, String> =
        manifest.components.keys().filter(|k| !is_addon(k)).map(|k| (k.clone(), core_version.to_string())).collect();
    selected.iter().cloned().partition(|id| {
        let key = format!("{}{}", relay::MODULE_PREFIX, id);
        let Some(requires) = manifest.components.get(&key).and_then(|c| c.requires.as_ref()) else { return true };
        let on_core: HashMap<String, String> =
            requires.iter().filter(|(k, _)| !is_addon(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        saba_chan_updater_lib::unmet_requires(&key, &on_core, &bundled).is_empty()
    })
}

/// 준비 설정. 앱 묶음(.dmg에서 끌어 넣은 앱)은 실행 파일이 이미 있으니 받지 않고, 고른 모듈·익스텐션과 Python만 준비한다
#[derive(Debug, Clone)]
pub struct SetupOptions {
    /// 앱 묶음의 실행 파일 폴더 (`Saba-chan.app/Contents/MacOS`)
    pub install_path: PathBuf,
    pub language: String,
    pub selected_modules: Vec<String>,
    /// 미리 받아 둔 검증된 manifest. 없고 고른 모듈이 있으면 받는다
    pub release: Option<VerifiedRelease>,
    pub module_metadata: Vec<ModuleInfo>,
}

/// 처음 켤 때 준비: 모듈·익스텐션, Python, 언어, `saba-chan` 명령어를 준비하고 이 자리를 준비된 것으로 적는다.
/// 마지막 진행(완료 또는 실패)을 알리고 돌려준다
pub async fn setup(config: SetupOptions, hooks: &dyn InstallHooks) -> InstallProgress {
    let warnings = std::sync::Mutex::new(Vec::<String>::new());
    let warn = |msg: String| {
        tracing::warn!("{}", msg);
        if let Ok(mut w) = warnings.lock() {
            w.push(msg);
        }
    };
    let mut installed = Vec::new();

    if !config.selected_modules.is_empty() {
        emit_step(hooks, "fetch", "Fetching release information...", 7);
        let manifest = match config.release.clone() {
            Some(m) => Ok(m),
            // 앱 묶음의 준비는 채널을 고르지 않는다: 그 빌드의 채널
            None => release::fetch_latest(None).await,
        };
        match manifest {
            Ok(m) => {
                let manifest = m.for_profile(Profile::Desktop);
                // 앱 묶음의 코어는 이번에 바뀌지 않는다: 그보다 새 코어가 필요한 모듈은 받아도 데몬이 거절한다
                let (runnable, too_new) = modules_for_bundled_core(&manifest, &config.selected_modules, env!("CARGO_PKG_VERSION"));
                for id in too_new {
                    warn(format!("Game module '{}' needs a newer Saba-chan; update the app, then get it in Saba Storage", id));
                }
                install_modules(hooks, &manifest, &runnable, &config.module_metadata, &mut installed, &warn).await;
            }
            // 모듈은 앱의 사바 스토리지에서도 받을 수 있다: 준비는 계속한다
            Err(e) => warn(format!("Game modules were not downloaded ({}); get them in Saba Storage", e)),
        }
    }

    emit_step(hooks, "runtime-python", "Preparing Python runtime...", 57);
    prepare_python(hooks, &config.install_path, &mut installed, &warn).await;

    emit_step(hooks, "config-lang", "Saving language settings...", 89);
    save_language_setting(&config.language);

    // 앱보다 먼저 CLI로 데몬을 띄워 두었으면 그 데몬은 빈 모듈 목록을 기억하고 있다
    if installed.iter().any(|c| c.starts_with("module:") || c.starts_with("extension:")) {
        if let Some(api) = uninstall::DaemonApi::from_config() {
            let extensions: Vec<String> = installed.iter().filter_map(|c| c.strip_prefix("extension:")).map(str::to_string).collect();
            for id in api.reload_addons(&extensions).await {
                warn(format!("Extension '{}' was not turned on in the running Saba-chan; restart the app", id));
            }
        }
    }

    emit_step(hooks, "command", "Registering the saba-chan command...", 94);
    if let Err(e) = finish_setup(&config.install_path, &installs_file()) {
        warn(e);
    }

    let warnings = warnings.into_inner().unwrap_or_default();
    let done = InstallProgress {
        step: "complete".into(),
        message: format!("{} items prepared", installed.len()),
        percent: 100,
        complete: true,
        installed_components: installed,
        log_path: (!warnings.is_empty()).then(|| log_file_path().display().to_string()),
        warnings,
        ..Default::default()
    };
    hooks.progress(&done);
    done
}

/// 준비의 끝: `saba-chan` 명령어를 이 자리로 잇고, 이 자리를 설치 목록에 적는다 (GUI가 다음부터 준비 화면을 띄우지 않는다).
/// 앱을 옮겼거나 예전 판에서 올라온 자리는 창 없이 이것만 한다 (`--setup --quiet`). 명령어를 잇지 못해도 목록에는 적는다
pub fn finish_setup(install_dir: &Path, installs: &Path) -> Result<(), String> {
    let linked = user_path::add(install_dir).map_err(|e| format!("The saba-chan command was not registered: {}", e));
    saba_chan_updater_lib::uninstall_entry::remember_install(installs, install_dir)
        .map_err(|e| format!("Failed to record the install folder: {}", e))?;
    linked.map(|_| ())
}

// 설치 폴더·언어

/// 설치 폴더로 쓸 수 있는가: 절대 경로이고, 드라이브 루트가 아니며, 사용자 데이터·모듈·익스텐션 폴더와 겹치지 않는다
pub fn check_install_dir(dir: &Path, layout: &component_dirs::Layout) -> Result<(), &'static str> {
    if !dir.is_absolute() {
        return Err("not_absolute");
    }
    if dir.parent().is_none() {
        return Err("root_or_home");
    }
    if layout
        .home
        .as_deref()
        .is_some_and(|h| saba_chan_updater_lib::same_path(h, dir))
    {
        return Err("root_or_home");
    }
    let overlaps = |p: &Path| saba_chan_updater_lib::paths_overlap(p, dir);
    if overlaps(&layout.data_dir) || overlaps(&layout.modules) || overlaps(&layout.extensions) {
        return Err("overlaps_data");
    }
    Ok(())
}

/// 모듈·익스텐션 위치로 `chosen`을 쓸 수 있는가 (지금 위치와 같으면 된다).
/// 둘을 다 옮긴 뒤의 배치로 본다: 두 폴더가 서로 겹치거나 설치 폴더와 겹치면 안 된다
/// (설치 폴더 안이면 다음 설치에서 `check_install_dir`가 거절한다)
pub fn check_components_dir(
    chosen: &Path,
    layout: &component_dirs::Layout,
    install_dir: &Path,
) -> Result<(), component_dirs::PathError> {
    let mut finals = Vec::new();
    for kind in component_dirs::Kind::ALL {
        match component_dirs::target_for(kind, chosen, layout) {
            // 옮길 자리는 비어 있어야 한다: 하나를 옮긴 뒤에야 다른 하나가 막혀 반쯤 옮겨지지 않게 미리 본다
            Ok(target) if std::fs::read_dir(&target).is_ok_and(|mut it| it.next().is_some()) || target.is_file() => {
                return Err(component_dirs::PathError::new("not_empty", target.display().to_string()));
            }
            // 원본 안 링크도 미리 본다: 옮기는 도중에 거절되면 앞서 옮긴 폴더를 되돌리지 못할 수 있다
            Ok(_) if component_dirs::first_link(layout.dir(kind)).is_some() => {
                let link = component_dirs::first_link(layout.dir(kind)).unwrap_or_default();
                return Err(component_dirs::PathError::new("has_link", link.display().to_string()));
            }
            Ok(target) => finals.push(target),
            Err(e) if e.code == "same_as_current" => finals.push(layout.dir(kind).to_path_buf()),
            Err(e) => return Err(e),
        }
    }
    if saba_chan_updater_lib::paths_overlap(&finals[0], &finals[1]) {
        return Err(component_dirs::PathError::new("overlaps_other", finals[1].display().to_string()));
    }
    let real = component_dirs::real_path;
    let inside_install = |t: &PathBuf| saba_chan_updater_lib::paths_overlap(t, install_dir) || saba_chan_updater_lib::paths_overlap(&real(t), &real(install_dir));
    if let Some(inside) = finals.iter().find(|t| inside_install(t)) {
        return Err(component_dirs::PathError::new("overlaps_install", inside.display().to_string()));
    }
    Ok(())
}

/// 모듈·익스텐션 폴더를 `chosen` 아래로 옮긴다 (데몬이 꺼진 뒤). 지우지 못하고 남은 원래 파일을 돌려준다.
/// 환경 변수로 고정된 폴더는 건드리지 않는다
fn move_components(chosen: &Path) -> Result<Vec<PathBuf>, component_dirs::PathError> {
    let config = ConfigFile::default_location();
    let mut left = Vec::new();
    // 옮긴 것 (종류, 원래 폴더, 새 폴더): 다음 것이 실패하면 되돌려 둘 다 원래 자리에 둔다
    let mut done: Vec<(component_dirs::Kind, PathBuf, PathBuf)> = Vec::new();
    for kind in component_dirs::Kind::ALL {
        if component_dirs::resolve(kind).1 == component_dirs::Source::Env {
            tracing::warn!("{} is fixed by {}; not moving it", kind.dir_name(), kind.env_var());
            continue;
        }
        // 앞에서 옮긴 폴더가 반영되게 매번 다시 읽는다
        let layout = component_dirs::Layout::current();
        let before = layout.dir(kind).to_path_buf();
        match component_dirs::move_to(kind, chosen, &layout, &config) {
            Ok(Some((path, moved))) => {
                tracing::info!("Moved {} to {}", kind.dir_name(), path.display());
                left.extend(moved.left_behind);
                done.push((kind, before, path));
            }
            Ok(None) => {}
            Err(mut e) => {
                for (kind, old, new) in done.into_iter().rev() {
                    let back = component_dirs::relocate(&new, &old, || {
                        component_dirs::commit_move(&config, kind, &new, &old, &layout.data_dir)
                    });
                    if let Err(back) = back {
                        tracing::error!("Could not move {} back to {}: {}", kind.dir_name(), old.display(), back);
                        e.detail = format!("{}; {} stayed in {}", e.detail, kind.dir_name(), new.display());
                    }
                }
                return Err(e);
            }
        }
    }
    Ok(left)
}

/// 설치에 쓸 폴더: 고른 폴더가 비어 있지 않고 사바쨩 설치도 아니면 그 아래 `Saba-chan` 폴더.
/// 제거기가 설치 폴더를 지우므로 사용자 파일이 든 폴더에 바로 풀지 않는다
pub fn dedicated_install_dir(chosen: &Path) -> PathBuf {
    if chosen.as_os_str().is_empty()
        || !chosen.is_dir()
        || is_empty_dir(chosen)
        || uninstall::looks_like_install_dir(chosen)
        // 이 설치기가 만든 전용 폴더(설치가 도중에 실패해 표시만 남았어도)
        || chosen.join(uninstall::INSTALL_MARKER).is_file()
    {
        chosen.to_path_buf()
    } else {
        chosen.join("Saba-chan")
    }
}

pub fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut it| it.next().is_none())
        .unwrap_or(false)
}

/// 이 PC에 이미 있는 설치 폴더: 설치 목록과 "설치된 앱" 항목 중 데몬 실행 파일이 남은 곳
pub fn existing_install() -> Option<PathBuf> {
    found_installs(&installs_file(), &install_entries()).next()
}

/// `chosen`에 설치하면 막히는지: 다른 폴더에 남은 설치본 (`install`도 같은 이유로 멈춘다)
pub fn other_install(chosen: &Path) -> Option<PathBuf> {
    install_elsewhere(chosen, &installs_file(), &install_entries())
}

/// `chosen` 말고 다른 곳에 남은 설치본
fn install_elsewhere(chosen: &Path, installs: &Path, entries: &[(String, String)]) -> Option<PathBuf> {
    found_installs(installs, entries).find(|dir| !saba_chan_updater_lib::same_path(dir, chosen))
}

fn found_installs<'a>(installs: &Path, entries: &'a [(String, String)]) -> impl Iterator<Item = PathBuf> + use<'a> {
    let listed = saba_chan_updater_lib::uninstall_entry::listed_installs(installs);
    listed
        .into_iter()
        .chain(entries.iter().map(|(_, loc)| loc.clone()))
        .map(PathBuf::from)
        .filter(|dir| dir.join(saba_chan_updater_lib::CORE_EXE).is_file())
}

fn installs_file() -> PathBuf {
    saba_chan_updater_lib::uninstall_entry::installs_file()
}

/// "설치된 앱" 항목은 기본 데이터 폴더를 쓰는 설치본이다: 데이터 폴더를 따로 정한 설치(`SABA_DATA_DIR`)는 그 폴더의 설치 목록만 본다
fn install_entries() -> Vec<(String, String)> {
    if std::env::var_os("SABA_DATA_DIR").is_some_and(|d| !d.is_empty()) {
        return Vec::new();
    }
    saba_chan_updater_lib::uninstall_entry::entries()
}

/// 기본 설치 폴더: 이미 설치돼 있으면 그 자리 (그 자리를 업데이트한다), 아니면 `constants::default_install_dir`
pub fn default_install_path() -> String {
    existing_install()
        .unwrap_or_else(constants::default_install_dir)
        .to_string_lossy()
        .into_owned()
}

/// 설치 화면의 처음 언어: 앱에서 고른 언어, 없으면 OS 언어, 그것도 없으면 영어
pub fn preferred_language() -> String {
    load_main_app_language()
        .and_then(|lang| constants::resolve_locale(&lang))
        .or_else(|| sys_locale::get_locale().and_then(|locale| constants::resolve_locale(&locale)))
        .unwrap_or_else(|| "en".to_string())
}

/// 로그 파일: 창 인스톨러는 stderr가 보이지 않는다. 실패한 단계를 나중에 확인할 수 있게 파일에도 남긴다
pub fn log_file_path() -> PathBuf {
    std::env::temp_dir().join("saba-chan-installer.log")
}

// 헬퍼 함수

/// 설치 언어에 맞는 앱 표시 이름을 반환한다 (바로가기 이름, Windows 전용).
#[cfg_attr(not(windows), allow(dead_code))]
fn localized_app_name(language: &str) -> &'static str {
    match language {
        "ko" => "사바쨩",
        "ja" => "サバちゃん",
        _ => "Saba-chan",
    }
}

fn load_main_app_language() -> Option<String> {
    ConfigFile::default_location()
        .section("gui")
        .get("language")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 컴포넌트를 모두 `temp_dir`에 받고(`fetch`가 SHA-256까지 확인) 풀지 않고 끝까지 읽어 확인한다(`verify_zip`).
/// 하나라도 받지 못하거나 깨졌으면 무엇도 적용하기 전에 실패 종류와 이유를 돌려준다. 받은 zip 경로를 같은 순서로 돌려준다
async fn fetch_all<'a, F, Fut>(
    components: &[(&'a String, &'a relay::ManifestComponent)],
    temp_dir: &Path,
    mut fetch: F,
) -> Result<Vec<PathBuf>, (&'static str, String)>
where
    F: FnMut(usize, &'a String, &'a relay::ManifestComponent, PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut zips = Vec::new();
    for (i, (key, info)) in components.iter().enumerate() {
        let zip = temp_dir.join(&info.filename);
        fetch(i, key, info, zip.clone())
            .await
            .map_err(|e| ("download_failed", format!("Failed to download {}: {}", key, e)))?;
        let checked = if is_bare_installer(key, &zip) { Ok(()) } else { saba_chan_updater_lib::verify_zip(&zip) };
        checked.map_err(|e| ("extract_failed", format!("Failed to extract {}: {}", key, e)))?;
        zips.push(zip);
    }
    Ok(zips)
}

/// Windows 릴리즈의 설치기는 zip이 아니라 `saba-chan-installer.exe` 그대로다. 다른 컴포넌트는 모두 zip으로 받는다
fn is_bare_installer(key: &str, path: &Path) -> bool {
    key == "installer" && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// 받은 컴포넌트를 모두 둔다 (실패한 컴포넌트의 키와 이유). 하나라도 실패하면 앞서 둔 컴포넌트까지 이전 파일로 되돌린다:
/// 일부만 새 판인 설치는 기록(installed-manifest)과도 어긋나고 업데이터도 고치기 어렵다
fn place_components(
    install_dir: &Path,
    components: &[(&String, &relay::ManifestComponent)],
    fetched: &[PathBuf],
    mut on_each: impl FnMut(usize, &str),
) -> Result<(), (String, anyhow::Error)> {
    let mut replacing = saba_chan_updater_lib::Replacing::default();
    for (i, ((key, info), file)) in components.iter().zip(fetched).enumerate() {
        on_each(i, key);
        if let Err(e) = place_component(&mut replacing, key, file, &release::target_dir(install_dir, info)) {
            tracing::error!("Placing {} failed, restoring the previous files: {}", key, e);
            replacing.restore();
            return Err((key.to_string(), e));
        }
        let _ = std::fs::remove_file(file);
    }
    replacing.keep();
    Ok(())
}

/// 받은 컴포넌트를 둔다: zip은 풀고, zip이 아닌 설치기는 그 이름으로 복사한다.
/// 덮어쓸 파일은 `replacing`에 비켜 둔다 (켜진 서버의 saba-runner처럼 잠긴 exe도 업데이터처럼 이름을 바꿔 둔다)
fn place_component(
    replacing: &mut saba_chan_updater_lib::Replacing,
    key: &str,
    file: &Path,
    target_dir: &Path,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(target_dir)?;
    if is_bare_installer(key, file) {
        replacing.place_file(file, &target_dir.join(saba_chan_updater_lib::INSTALLER_EXE))
    } else {
        replacing.extract(file, target_dir).map(|_| ())
    }
}

/// 업데이트·제거를 맡을 설치기를 릴리즈에서 받는가. 창 설치기는 Windows에서만 자기 사본을 설치 폴더에 남기므로
/// (`registry::register_uninstall_entry`) 다른 OS의 창 설치와 CLI 설치는 릴리즈의 것을 받는다
fn installer_from_release(running_installer: bool) -> bool {
    !running_installer || !cfg!(windows)
}

fn setup_config(install_dir: &Path) {
    // 설정은 코드에 내장되므로 config 파일 생성 불필요
    // 필수 디렉터리만 생성 (언어 설정은 다음 단계 `save_language_setting`이 저장한다)
    let _ = std::fs::create_dir_all(install_dir.join("locales"));
    let _ = std::fs::create_dir_all(constants::resolve_modules_dir());
}

/// 설치 시 고른 언어를 GUI 설정(`config.json`의 `gui.language`)에 넣는다. 다른 키는 보존.
fn save_language_setting(language: &str) {
    let result = ConfigFile::default_location().update(|doc| {
        let gui = doc.entry("gui".to_string()).or_insert_with(|| serde_json::json!({}));
        if !gui.is_object() {
            *gui = serde_json::json!({});
        }
        gui["language"] = serde_json::Value::String(language.to_string());
    });
    if let Err(e) = result {
        tracing::warn!("Failed to save language setting: {}", e);
    }
}

/// 설치할 때 고른 업데이트 채널을 업데이트 설정(`config.json`의 `updates.channel`)에 넣는다. 다른 키는 보존.
fn save_channel_setting(config: &ConfigFile, channel: &str) {
    let result = config.update(|doc| {
        let updates = doc.entry("updates".to_string()).or_insert_with(|| serde_json::json!({}));
        if !updates.is_object() {
            *updates = serde_json::json!({});
        }
        updates["channel"] = serde_json::Value::String(channel.to_string());
    });
    if let Err(e) = result {
        tracing::warn!("Failed to save update channel: {}", e);
    }
}

// Fix 1: 버전 비교 유틸리티

/// semver 문자열 비교 (major.minor.patch)
fn version_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use saba_chan_updater_lib::version::SemVer;
    match (SemVer::parse(a), SemVer::parse(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        // 읽을 수 없는 버전은 막지 않는다 (서명된 manifest가 주는 값이다)
        _ => std::cmp::Ordering::Equal,
    }
}

// Fix 3: 모듈 의존 익스텐션 자동 설치

/// 선택된 모듈의 required_extensions를 수집 (중복 제거)
fn collect_required_extensions(selected_modules: &[String], module_metadata: &[ModuleInfo]) -> Vec<String> {
    let mut extensions: Vec<String> = Vec::new();
    for module_id in selected_modules {
        if let Some(meta) = module_metadata.iter().find(|m| m.id == *module_id) {
            for ext in &meta.required_extensions {
                if !extensions.contains(ext) {
                    extensions.push(ext.clone());
                }
            }
        }
    }
    extensions
}

/// 필요한 익스텐션을 릴리즈 manifest의 `ext-*` 컴포넌트에서 받아 설치 (SHA-256 검증)
async fn install_required_extensions(
    hooks: &dyn InstallHooks,
    manifest: &ReleaseManifest,
    required_extensions: &[String],
) -> (Vec<String>, Vec<String>) {
    let extensions_dir = constants::resolve_extensions_dir();
    let mut installed = Vec::new();
    let mut failed = Vec::new();
    for ext_id in required_extensions {
        let key = format!("{}{}", relay::EXTENSION_PREFIX, ext_id);
        let Some(info) = manifest.components.get(&key) else {
            failed.push(format!("Extension {} is not in this release", ext_id));
            continue;
        };
        hooks.progress(&InstallProgress {
            step: "extensions".to_string(),
            message: format!("Installing extension: {}...", ext_id),
            percent: 54,
            download_file: Some(info.filename.clone()),
            ..Default::default()
        });

        let target_dir = extension_target(&extensions_dir, ext_id, info.install_dir.as_deref());
        match release::install_addon(&key, info, &target_dir).await {
            Ok(()) => {
                tracing::info!("익스텐션 '{}' 설치 완료: {}", ext_id, target_dir.display());
                installed.push(ext_id.clone());
            }
            Err(e) => failed.push(format!("Failed to install extension {}: {}", ext_id, e)),
        }
    }
    (installed, failed)
}

/// 익스텐션을 켠 것으로 적는다: `config.json`의 `extensions.enabled`에 더한다 (있던 것은 그대로, 데몬처럼 정렬)
fn enable_extensions(config: &ConfigFile, ids: &[String]) -> std::io::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    config
        .update(|doc| {
            let section = doc.entry("extensions".to_string()).or_insert_with(|| serde_json::json!({}));
            if !section.is_object() {
                *section = serde_json::json!({});
            }
            let mut enabled: Vec<String> = section
                .get("enabled")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            enabled.extend(ids.iter().cloned());
            enabled.sort_unstable();
            enabled.dedup();
            section["enabled"] = serde_json::json!(enabled);
        })
        .map(|_| ())
}

/// 익스텐션을 풀 폴더: 익스텐션 폴더 아래, manifest `install_dir`(`extensions/<이름>`)의 마지막 이름이나 id.
/// Python이 `import extensions.<이름>`으로 부르므로 하이픈은 밑줄로 (업데이터 `resolve_ext_dir`와 같은 규칙)
fn extension_target(extensions_dir: &Path, ext_id: &str, install_dir: Option<&str>) -> PathBuf {
    let name = install_dir
        .and_then(|d| Path::new(d).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| ext_id.to_string());
    extensions_dir.join(name.replace('-', "_"))
}

/// `copy`가 `original` 자신이거나 내용이 같은지
fn is_copy_of(copy: &Path, original: &Path) -> bool {
    if copy == original {
        return copy.is_file();
    }
    matches!((std::fs::read(copy), std::fs::read(original)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 설치 목록과 무결성 기록은 프로세스의 데이터 폴더를 쓴다. 다른 시험과 환경 변수를 공유하지 않는다.
    pub(super) fn with_test_install(name: &str, check: impl FnOnce(&Path)) {
        const ROOT: &str = "SABA_INSTALLER_TEST_ROOT";
        if let Some(dir) = std::env::var_os(ROOT) {
            let root = PathBuf::from(dir);
            assert_eq!(constants::resolve_data_dir(), root.join("data"));
            check(&root);
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"])
            .env(ROOT, root)
            .env("SABA_DATA_DIR", root.join("data"))
            .env_remove("SABA_MODULES_PATH")
            .env_remove("SABA_EXTENSIONS_DIR")
            .env("TMPDIR", root)
            .env("TMP", root)
            .env("TEMP", root)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&output.stderr));
    }

    /// 실행 파일 그대로 받는 것은 설치기뿐이다: 다른 컴포넌트의 zip 아닌 파일은 설치기 자리에 복사하지 않고 풀다 실패한다
    #[test]
    fn only_the_installer_is_placed_as_a_bare_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("saba-core-linux-x64.tar.gz");
        std::fs::write(&file, b"not a zip").unwrap();
        let dir = tmp.path().join("install");
        let mut replacing = saba_chan_updater_lib::Replacing::default();
        assert!(place_component(&mut replacing, "saba-core", &file, &dir).is_err());
        assert!(!dir.join(saba_chan_updater_lib::INSTALLER_EXE).exists());
        let exe = tmp.path().join("saba-chan-installer.exe");
        std::fs::write(&exe, b"exe").unwrap();
        place_component(&mut replacing, "installer", &exe, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join(saba_chan_updater_lib::INSTALLER_EXE)).unwrap(), b"exe");
    }

    /// 덮어쓰기 설치가 둘째 컴포넌트에서 실패하면 앞서 푼 첫째까지 이전 파일로 되돌린다 (판이 섞인 설치가 남지 않게)
    #[test]
    fn a_failed_overwrite_install_puts_the_earlier_components_back() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("install");
        std::fs::create_dir_all(dir.join("locales")).unwrap();
        let exe = saba_chan_updater_lib::CORE_EXE;
        for (name, body) in [(exe, "old core"), ("locales/ko.json", "old ko")] {
            std::fs::write(dir.join(name), body).unwrap();
        }
        let comp = |file: &str, install_dir: &str| relay::ManifestComponent {
            version: "0.1.14".into(),
            filename: file.into(),
            size_bytes: None,
            sha256: "0".repeat(64),
            url: "https://example.invalid/x.zip".into(),
            install_dir: Some(install_dir.into()),
            requires: None,
            meta: None,
            reads_runner_formats: None,
        };
        let zip_of = |name: &str, files: &[&str]| {
            let path = tmp.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for file in files {
                zip.start_file(*file, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(b"new").unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let broken = tmp.path().join("core.zip");
        std::fs::write(&broken, b"not a zip").unwrap();
        let (k1, k2, k3) = ("locales".to_string(), "saba-core".to_string(), "zz-broken".to_string());
        let (c1, c2, c3) = (comp("locales.zip", "locales"), comp("core.zip", "."), comp("broken.zip", "."));
        let components = vec![(&k1, &c1), (&k2, &c2), (&k3, &c3)];
        let fetched = vec![zip_of("locales.zip", &["ko.json", "ja.json"]), zip_of("good-core.zip", &[exe, "i18n.py"]), broken];

        let (key, _) = place_components(&dir, &components, &fetched, |_, _| {}).unwrap_err();

        assert_eq!(key, "zz-broken");
        let mut left: Vec<String> = walk(&dir).into_iter().map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
        left.sort();
        assert_eq!(left, vec!["locales/ko.json".to_string(), exe.to_string()]);
        assert_eq!(std::fs::read_to_string(dir.join(exe)).unwrap(), "old core");
        assert_eq!(std::fs::read_to_string(dir.join("locales/ko.json")).unwrap(), "old ko");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] })
            .collect()
    }

    /// 설치 폴더에 설치기가 꼭 남는다: Windows 창 설치는 자기 사본을 남기고, 그 밖에는 릴리즈의 것을 받는다
    #[test]
    fn every_install_leaves_an_installer_to_apply_updates() {
        assert!(installer_from_release(false), "the CLI has no copy of the installer");
        assert_eq!(installer_from_release(true), !cfg!(windows));
    }

    #[test]
    fn installed_extensions_are_enabled_next_to_the_ones_already_on() {
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigFile::at(dir.path());
        config
            .set_section("extensions", serde_json::json!({ "enabled": ["zeta"], "settings": { "zeta": { "k": 1 } } }))
            .unwrap();

        enable_extensions(&config, &["ue4-ini".to_string(), "steamcmd".to_string(), "zeta".to_string()]).unwrap();

        let section = config.section("extensions");
        assert_eq!(section["enabled"], serde_json::json!(["steamcmd", "ue4-ini", "zeta"]));
        assert_eq!(section["settings"]["zeta"]["k"], 1, "other keys stay");
    }

    /// 설치할 때 고른 업데이트 채널은 `config.json`의 `updates.channel`에 남아 이후 업데이트도 그 채널로 받는다.
    /// 다시 설치할 때는 그 값이 미리 골라져 있다 (고를 수 없는 값이면 설치기 빌드의 채널)
    #[test]
    fn the_channel_chosen_at_install_is_kept_for_later_updates() {
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigFile::at(dir.path());
        let bundled = saba_chan_updater_lib::versions::bundled().channel.clone();
        assert_eq!(release::default_channel(&config), bundled, "nothing chosen yet");
        config.set_section("updates", serde_json::json!({ "auto_apply": false })).unwrap();

        save_channel_setting(&config, "beta");

        let section = config.section("updates");
        assert_eq!(section["channel"], "beta");
        assert_eq!(section["auto_apply"], false, "other keys stay");
        assert_eq!(release::default_channel(&config), "beta");

        config.set_section("updates", serde_json::json!({ "channel": "nightly" })).unwrap();
        assert_eq!(release::default_channel(&config), bundled, "not a channel the installer offers");
    }

    /// 고를 수 없는 채널로는 아무것도 하기 전에 멈춘다 (폴더를 만들거나 릴레이에 묻지 않는다)
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unknown_channel_stops_before_anything_is_touched() {
        let root = tempfile::tempdir().unwrap();
        let hooks = Recorder(Default::default());
        let options = InstallOptions {
            install_path: root.path().join("Saba-chan"),
            language: "en".into(),
            profile: Profile::Headless,
            create_desktop_shortcut: false,
            create_start_menu_shortcut: false,
            selected_modules: Vec::new(),
            release: None,
            channel: Some("nightly".into()),
            module_metadata: Vec::new(),
            uninstaller_exe: None,
            components_dir: None,
        };

        let last = install(options, &hooks).await;

        assert_eq!(last.error_code.as_deref(), Some("channel_invalid"), "{:?}", last);
        assert!(!root.path().join("Saba-chan").exists());
    }

    #[test]
    fn extensions_land_in_the_chosen_extensions_folder() {
        let ext = Path::new("/games/saba/extensions");
        assert_eq!(
            extension_target(ext, "ue4-ini", Some("extensions/ue4_ini")),
            ext.join("ue4_ini")
        );
        assert_eq!(extension_target(ext, "steam-cmd", None), ext.join("steam_cmd"));
    }

    #[test]
    fn install_dir_must_be_absolute_and_apart_from_user_data() {
        let root = std::env::temp_dir().join("saba-install-check");
        let data = root.join("AppData").join("saba-chan");
        let layout = component_dirs::Layout {
            data_dir: data.clone(),
            home: Some(root.join("home")),
            modules: data.join("modules"),
            extensions: root.join("Games").join("extensions"),
        };
        assert_eq!(
            check_install_dir(&root.join("Programs").join("Saba-chan"), &layout),
            Ok(())
        );
        assert_eq!(check_install_dir(Path::new("Saba-chan"), &layout), Err("not_absolute"));
        assert_eq!(check_install_dir(&root.join("home"), &layout), Err("root_or_home"));
        // 제거기가 설치 폴더를 지울 때 사용자 데이터가 함께 지워지지 않게
        assert_eq!(check_install_dir(&data, &layout), Err("overlaps_data"));
        assert_eq!(check_install_dir(&root.join("AppData"), &layout), Err("overlaps_data"));
        assert_eq!(check_install_dir(&root.join("Games"), &layout), Err("overlaps_data"));
        let drive_root = std::env::temp_dir().ancestors().last().unwrap().to_path_buf();
        assert_eq!(check_install_dir(&drive_root, &layout), Err("root_or_home"));
    }

    #[test]
    fn components_dir_is_checked_for_both_kinds() {
        let root = std::env::temp_dir().join("saba-components-check");
        let data = root.join("data");
        let layout = component_dirs::Layout {
            data_dir: data.clone(),
            home: None,
            modules: data.join("modules"),
            extensions: root.join("x").join("extensions"),
        };
        let install = root.join("Programs").join("Saba-chan");
        assert_eq!(check_components_dir(&root.join("games"), &layout, &install), Ok(()));
        // 모듈은 이미 그 자리(기본)여도 익스텐션을 옮길 수 있으면 된다
        assert_eq!(check_components_dir(&data, &layout, &install), Ok(()));
        assert_eq!(
            check_components_dir(Path::new("relative"), &layout, &install).unwrap_err().code,
            "not_absolute"
        );
        // 다 옮긴 뒤의 배치로 본다. `...\modules`를 고르면 익스텐션이 새 모듈 폴더 안에 들어간다
        assert_eq!(
            check_components_dir(&root.join("games").join("modules"), &layout, &install).unwrap_err().code,
            "overlaps_other"
        );
        // 설치 폴더 안에 두면 다음 설치(같은 폴더)를 거절하게 된다
        assert_eq!(check_components_dir(&install, &layout, &install).unwrap_err().code, "overlaps_install");
    }

    // 설치 폴더 사본이 이 설치기와 다르면(복사 실패로 옛 사본이 남음) 새 버전으로 기록하지 않는다
    #[test]
    fn only_a_matching_installer_copy_is_recorded() {
        let root = std::env::temp_dir().join(format!("saba-installer-copy-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let me = root.join("me.exe");
        let copy = root.join("copy.exe");
        std::fs::write(&me, b"new").unwrap();
        std::fs::write(&copy, b"old").unwrap();
        assert!(!is_copy_of(&copy, &me));
        std::fs::write(&copy, b"new").unwrap();
        assert!(is_copy_of(&copy, &me));
        assert!(is_copy_of(&me, &me));
        assert!(!is_copy_of(&root.join("missing.exe"), &me));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 창 인스톨러는 그림 애니메이션 전에 설치 폴더를 먼저 준비한다 (쓸 수 없으면 그때 권한을 올린다).
    /// 미리 만든 새 폴더도 설치가 만든 전용 폴더로 남아야 한다: 나중의 설치·제거가 폴더째 다룬다
    #[test]
    fn preparing_the_install_folder_first_keeps_it_dedicated() {
        struct NoHooks;
        impl InstallHooks for NoHooks {
            fn progress(&self, _: &InstallProgress) {}
        }
        with_test_install("tests::preparing_the_install_folder_first_keeps_it_dedicated", |root| {
            let dir = root.join("Saba-chan");
            prepare_install_dir(&dir, &NoHooks).unwrap();
            assert!(dir.is_dir());
            assert!(dir.join(uninstall::INSTALL_MARKER).is_file(), "a folder the installer made is marked");
            // 설치가 다시 준비해도 (이미 있는 폴더) 표시는 그대로다
            prepare_install_dir(&dir, &NoHooks).unwrap();
            assert!(dir.join(uninstall::INSTALL_MARKER).is_file());

            // 원래 있던 폴더는 표시하지 않는다
            let existing = root.join("existing");
            std::fs::create_dir_all(&existing).unwrap();
            prepare_install_dir(&existing, &NoHooks).unwrap();
            assert!(!existing.join(uninstall::INSTALL_MARKER).is_file());

            // 이 시험의 설치 목록에도 다른 폴더에 설치된 기록이 있으면 막는다.
            std::fs::write(dir.join(saba_chan_updater_lib::CORE_EXE), b"test").unwrap();
            saba_chan_updater_lib::uninstall_entry::remember_install(&installs_file(), &dir).unwrap();
            assert_eq!(prepare_install_dir(&existing, &NoHooks).unwrap_err().0, "installed_elsewhere");
        });
    }

    /// 설치기 버전 검사는 프리릴리스 꼬리까지 SemVer로 비교한다 (숫자 조각만 모으면 0.1.12-beta.4가 0.1.13-beta.1보다 높아 보인다)
    #[test]
    fn installer_version_check_compares_prereleases_as_semver() {
        use std::cmp::Ordering::*;
        assert_eq!(version_compare("0.1.12-beta.4", "0.1.13-beta.1"), Less);
        assert_eq!(version_compare("0.1.13-beta.1", "0.1.13"), Less);
        assert_eq!(version_compare("0.1.13-beta.2", "0.1.13-beta.1"), Greater);
        assert_eq!(version_compare("v0.1.13", "0.1.13"), Equal);
    }

    #[test]
    fn a_folder_with_other_files_gets_its_own_saba_chan_subfolder() {
        let root = std::env::temp_dir().join(format!("saba-install-dir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(dedicated_install_dir(&root), root, "an empty folder is used as is");
        assert_eq!(
            dedicated_install_dir(&root.join("new")),
            root.join("new"),
            "a new folder is used as is"
        );

        // 지난 설치가 표시만 남기고 실패한 폴더는 이 설치기가 만든 폴더다: 그 안에 또 만들지 않는다
        std::fs::write(root.join(uninstall::INSTALL_MARKER), b"").unwrap();
        assert_eq!(dedicated_install_dir(&root), root, "a folder a failed install marked is reused");
        std::fs::remove_file(root.join(uninstall::INSTALL_MARKER)).unwrap();

        std::fs::write(root.join("notes.txt"), b"").unwrap();
        assert_eq!(dedicated_install_dir(&root), root.join("Saba-chan"));

        let core = format!("saba-core{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(root.join(core), b"").unwrap();
        assert_eq!(
            dedicated_install_dir(&root),
            root,
            "an existing install is updated in place"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_headless_install_over_a_desktop_one_drops_the_gui() {
        let tmp = tempfile::tempdir().unwrap();
        let gui = tmp.path().join(saba_chan_updater_lib::GUI_EXE_NAMES[0]);
        std::fs::write(&gui, b"").unwrap();
        let mut installed: HashMap<String, String> = [("gui", "0.1.8"), ("saba-core", "0.1.9")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // 업데이터가 적용한 GUI는 파일 해시 기록이 있다: 남기면 무결성 검사가 지운 GUI를 "파일 없음"으로 보인다
        let records = tmp.path().join("installed-files.json");
        std::fs::write(&records, r#"{"gui":{"a":"0"},"saba-core":{"b":"1"}}"#).unwrap();

        assert_eq!(
            drop_parts_outside(Profile::Desktop, tmp.path(), &records, &mut installed),
            Ok(None)
        );
        assert!(
            gui.is_file() && installed.contains_key("gui"),
            "a desktop install keeps the GUI"
        );

        assert_eq!(
            drop_parts_outside(Profile::Headless, tmp.path(), &records, &mut installed),
            Ok(None)
        );
        assert!(!gui.exists());
        assert_eq!(installed.keys().collect::<Vec<_>>(), ["saba-core"]);
        let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&records).unwrap()).unwrap();
        assert_eq!(kept.as_object().unwrap().keys().collect::<Vec<_>>(), ["saba-core"]);
    }

    // 둘째 컴포넌트가 깨졌으면 첫째도 적용하지 않는다: 받기·검증이 모두 끝나야 설치 폴더를 건드린다
    #[tokio::test]
    async fn a_broken_second_archive_stops_before_anything_is_applied() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let comp = |file: &str| relay::ManifestComponent {
            version: "0.1.10".into(),
            filename: file.into(),
            size_bytes: None,
            sha256: "0".repeat(64),
            url: "https://example.invalid/x.zip".into(),
            install_dir: None,
            requires: None,
            meta: None,
            reads_runner_formats: None,
        };
        let (core, gui) = (comp("core.zip"), comp("gui.zip"));
        let (k1, k2) = ("saba-core".to_string(), "gui".to_string());
        let components = vec![(&k1, &core), (&k2, &gui)];
        let fake = |_: usize, _: &String, info: &relay::ManifestComponent, dest: PathBuf| {
            let good = info.filename == "core.zip";
            async move {
                if good {
                    let mut zip = zip::ZipWriter::new(std::fs::File::create(&dest).unwrap());
                    zip.start_file("saba-core", zip::write::SimpleFileOptions::default()).unwrap();
                    zip.write_all(b"bin").unwrap();
                    zip.finish().unwrap();
                } else {
                    std::fs::write(&dest, b"not a zip").unwrap();
                }
                Ok(())
            }
        };

        let err = fetch_all(&components, tmp.path(), fake).await.unwrap_err();
        assert_eq!(err.0, "extract_failed", "{}", err.1);
        assert!(err.1.contains("gui"), "{}", err.1);

        let offline = |_: usize, key: &String, _: &relay::ManifestComponent, _: PathBuf| {
            let fail = key == "gui";
            async move {
                if fail {
                    Err("offline".to_string())
                } else {
                    Ok(())
                }
            }
        };
        let only_core = vec![(&k2, &gui)];
        assert_eq!(
            fetch_all(&only_core, tmp.path(), offline).await.unwrap_err().0,
            "download_failed"
        );

        let left: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_dir())
            .collect();
        assert!(left.is_empty(), "no check folder is left behind");
    }

    // 한 PC 한 설치: 데몬 실행 파일이 남은 다른 폴더가 있으면 그곳을 알려 준다. 같은 폴더·지워진 폴더는 막지 않는다
    #[test]
    fn another_install_on_this_pc_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let (here, there, gone) = (
            tmp.path().join("here"),
            tmp.path().join("there"),
            tmp.path().join("gone"),
        );
        for dir in [&here, &there, &gone] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(here.join(saba_chan_updater_lib::CORE_EXE), b"").unwrap();
        let installs = tmp.path().join("installs.json");
        std::fs::write(&installs, serde_json::to_vec(&[&here, &gone]).unwrap()).unwrap();

        assert_eq!(
            install_elsewhere(&here, &installs, &[]),
            None,
            "updating in place is fine"
        );
        assert_eq!(install_elsewhere(&there, &installs, &[]), Some(here.clone()));

        // 설치 목록에 없는 옛 설치도 "설치된 앱" 항목으로 찾는다
        std::fs::write(&installs, b"[]").unwrap();
        let entries = [("Saba-chan".to_string(), here.to_string_lossy().into_owned())];
        assert_eq!(install_elsewhere(&there, &installs, &entries), Some(here.clone()));
        assert_eq!(install_elsewhere(&there, &tmp.path().join("missing.json"), &[]), None);
    }

    #[cfg(unix)]
    struct Recorder(std::sync::Mutex<Vec<InstallProgress>>);

    #[cfg(unix)]
    impl InstallHooks for Recorder {
        fn progress(&self, progress: &InstallProgress) {
            self.0.lock().unwrap().push(progress.clone());
        }
    }

    // 설치 버튼의 관리자 확인 방패: 고른 폴더를 만들지 않고, 가장 가까운 있는 폴더에 쓸 수 있는지로 판단한다
    #[test]
    fn a_writable_location_needs_no_admin_and_is_not_created() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("Saba-chan");
        assert!(!needs_admin(&dir));
        assert!(!tmp.path().join("a").exists());
        assert!(!needs_admin(tmp.path()));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "probe file is removed");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_location_needs_admin() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let root = std::fs::write(tmp.path().join("probe"), b"").is_ok();
        let needs = needs_admin(&tmp.path().join("Saba-chan"));
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        // root는 권한과 무관하게 쓸 수 있어 이 확인이 뜻이 없다
        if !root {
            assert!(needs);
        }
    }

    // 창 없이 부르면 권한 상승을 하지 않는다: 쓸 수 없는 폴더에서 아무것도 받지 않고 이유와 함께 멈춘다
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unwritable_folder_stops_without_elevation() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("saba-install-ro-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        // root는 권한과 무관하게 쓸 수 있어 이 확인이 뜻이 없다
        if std::fs::write(root.join("probe"), b"").is_ok() {
            eprintln!("skipped: running as root, permissions are not enforced");
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let hooks = Recorder(Default::default());
        let options = InstallOptions {
            install_path: root.join("Saba-chan"),
            language: "en".into(),
            profile: Profile::Headless,
            create_desktop_shortcut: false,
            create_start_menu_shortcut: false,
            selected_modules: Vec::new(),
            release: None,
            channel: None,
            module_metadata: Vec::new(),
            uninstaller_exe: None,
            components_dir: None,
        };

        let last = install(options, &hooks).await;

        assert_eq!(last.error_code.as_deref(), Some("elevation_failed"), "{:?}", last);
        assert!(last.message.contains("not writable"), "{}", last.message);
        assert_eq!(
            hooks.0.lock().unwrap().last().map(|p| p.step.clone()).as_deref(),
            Some("error")
        );
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 준비를 마치면 이 자리가 설치 목록에 남아, 앱이 다음부터 준비 화면 없이 열린다
    /// 앱 묶음의 코어보다 새 코어가 필요한 모듈은 준비에서 받지 않는다 (받아도 데몬이 거절한다)
    #[test]
    fn setup_skips_modules_that_need_a_newer_core() {
        let comp = |requires: &[(&str, &str)]| relay::ManifestComponent {
            version: "1.0.0".into(),
            filename: "m.zip".into(),
            size_bytes: None,
            sha256: "0".repeat(64),
            url: "https://example.invalid/m.zip".into(),
            install_dir: None,
            requires: (!requires.is_empty()).then(|| requires.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
            meta: None,
            reads_runner_formats: None,
        };
        let manifest = ReleaseManifest {
            version: "0.2.0".into(),
            channel: "stable".into(),
            platform: "macos-arm64".into(),
            released_at: None,
            is_critical: false,
            components: [
                ("saba-core".to_string(), comp(&[])),
                ("module-old".to_string(), comp(&[("saba-core", ">=0.1.0")])),
                ("module-new".to_string(), comp(&[("saba-core", ">=0.2.0")])),
                ("module-ext".to_string(), comp(&[("ext-steamcmd", ">=9.0.0")])),
                ("module-plain".to_string(), comp(&[])),
            ]
            .into_iter()
            .collect(),
            platforms: Default::default(),
        };
        let picked: Vec<String> = ["old", "new", "ext", "plain"].map(String::from).to_vec();
        let (ok, too_new) = modules_for_bundled_core(&manifest, &picked, "0.1.13");
        assert_eq!(ok, ["old", "ext", "plain"]);
        assert_eq!(too_new, ["new"]);
    }

    #[test]
    fn finishing_setup_marks_the_app_as_ready() {
        use saba_chan_updater_lib::app_bundle::{launch_for, Launch};
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("Saba-chan.app/Contents/MacOS");
        std::fs::create_dir_all(&app).unwrap();
        let installs = tmp.path().join("installs.json");
        let modules = tmp.path().join("modules");
        let records = tmp.path().join("installed-files.json");
        assert_eq!(launch_for(&app, &installs, &modules, &records), Launch::Setup);
        finish_setup(&app, &installs).unwrap();
        assert_eq!(launch_for(&app, &installs, &modules, &records), Launch::Ready);
    }
}
