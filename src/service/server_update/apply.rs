//! 게임 서버 업데이트 확인과 적용 (켜진 서버 예고·자동 업데이트는 `server_update/mod.rs`)

use axum::http::StatusCode;
use serde_json::{json, Value};

use crate::ipc::IPCServer;
use crate::service::Failure;

/// `server.check_update` hook이 공통 문맥(`extension::hook_context`) 위에 더 받는 값. 설치 값은 모듈 `[install]` 그대로(`install`)이고 인스턴스에 복사해 두지 않는다:
/// 모듈이 앱 ID를 바꾸면 기존 서버의 확인도 따라간다. `branch`는 사용자가 고른 브랜치(`<방식>_beta`), 없으면 모듈 `[install] beta`.
/// `app_id`는 `install.app_id`와 같은 값이다 (0.1.14-beta.1까지의 익스텐션이 읽는다)
fn check_update_context(
    instance: &crate::instance::ServerInstance,
    instance_dir: &std::path::Path,
    install: Option<&crate::module_loader::ModuleInstallConfig>,
) -> Value {
    let branch = install.and_then(|cfg| instance.install_branch(&cfg.method).or(cfg.beta.as_deref()));
    json!({
        "install_dir": install_dir_of(instance, instance_dir, install).to_string_lossy(),
        "install": install,
        "app_id": install.and_then(|cfg| cfg.app_id),
        "branch": branch,
    })
}

/// 게임 서버 업데이트 확인 결과 (`check-update`의 답). 인스턴스가 없으면 None.
/// 서버를 켤 때도 뒤에서 불러 새 빌드가 있으면 알린다 (`server.rs` `announce_updates`)
pub async fn server_update_status(state: &IPCServer, id: &str) -> Option<Value> {
    let supervisor = state.supervisor.read().await;
    let instance = supervisor.instance_store.get(id)?.clone();

    // 모듈에서 install config 가져오기 (install_subdir, app_id 등)
    let module = supervisor.module_loader.get_module(&instance.module_name).ok();
    let install_config = module.as_ref().and_then(|m| m.metadata.install.clone());

    // 다운로드·수동 설치 서버는 사바쨩이 업데이트를 확인하지 않는다 (적용 `begin_server_update`과 같은 조건).
    // 모듈을 읽지 못했으면 설치 방식을 모르므로 아래 hook에 맡긴다
    if module.is_some() && !install_config.as_ref().is_some_and(|cfg| installed_by_extension(&instance, &cfg.method)) {
        return Some(json!({
            "update_available": false,
            "reason": "update_unsupported",
        }));
    }

    // extension_data 가 비어 있으면 hook 이 동작하지 않으므로 조기 반환
    if instance.extension_data.is_empty() {
        return Some(json!({
            "update_available": false,
            "reason": "no_extension_data",
        }));
    }

    let instance_dir = supervisor.instance_store.instance_dir(id);
    let mut ctx = crate::extension::hook_context(&instance, &instance_dir, module.as_ref().map(|m| &*m.metadata));
    if let (Value::Object(ctx), Value::Object(extra)) = (&mut ctx, check_update_context(&instance, &instance_dir, install_config.as_ref())) {
        ctx.extend(extra);
    }
    let check = super::begin_check(id);
    // supervisor lock 해제 (hook 실행 중 필요 없음)
    drop(supervisor);

    let status = check
        .get_or_init(|| async {
            let results = crate::plugin::with_instance(
                Some(state.host_context(id)),
                crate::extension::run_hook(&state.extension_manager, "server.check_update", ctx),
            )
            .await;
            let status = update_status_from_hooks(results);
            // 목록이 확인 결과와 설치 빌드를 한꺼번에 읽도록 같은 잠금 안에서 반영한다.
            let mut supervisor = state.supervisor.write().await;
            supervisor.instance_store.get(id)?;
            if super::remember_check(id, &check, &status) {
                record_build(&mut supervisor, id, &status);
            }
            Some(status)
        })
        .await
        .as_ref()?;
    // 첫 호출이 결과를 남긴 직후 설치가 끝날 수도 있다. 함께 기다린 호출도 이전 빌드의 답으로 다시 업데이트하지 않는다.
    let current = super::checks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .is_some_and(|slot| slot.running.ptr_eq(&std::sync::Arc::downgrade(&check)));
    if !current {
        state.supervisor.read().await.instance_store.get(id)?;
        return Some(json!({"update_available": false, "reason": "check_failed", "error": "update check failed"}));
    }
    Some(status.clone())
}

/// 설치 전의 확인(진행 중인 것 포함)을 버리고, 받은 빌드는 뒤에서 확인한다.
pub(crate) fn refresh_installed_build(state: &IPCServer, id: &str) {
    super::forget_check(id);
    let (state, id) = (state.clone(), id.to_string());
    tokio::spawn(async move { server_update_status(&state, &id).await });
}

/// 업데이트 확인이 알려 준 설치 빌드(`local_buildid`, 받은 때 `local_build_time`)를 인스턴스에 적어 둔다.
/// 화면은 이 값을 보이고 게임 서버에 버전을 묻지 않는다. 확인이 설치 빌드를 읽지 못했으면 적어 둔 것을 그대로 둔다
fn record_build(supervisor: &mut crate::supervisor::Supervisor, id: &str, status: &Value) {
    let build_id = match status.get("local_buildid") {
        Some(Value::String(b)) if !b.is_empty() => b.clone(),
        Some(v @ Value::Number(_)) => v.to_string(),
        _ => return,
    };
    let build = crate::instance::ServerBuild { id: build_id, time: status.get("local_build_time").and_then(Value::as_i64) };
    let Some(mut instance) = supervisor.instance_store.get(id).cloned() else { return };
    if instance.server_build.as_ref() == Some(&build) {
        return;
    }
    instance.server_build = Some(build);
    if let Err(e) = supervisor.instance_store.update(id, instance) {
        tracing::warn!("Failed to record the installed build of '{}': {}", id, e);
    }
}

/// `server.check_update` hook 결과를 확인 답으로: 첫 성공 결과, 모두 실패했으면 확인 실패(`check_failed`),
/// hook이 없거나 모두 condition 불일치면 `no_hook_handled`
fn update_status_from_hooks(results: Vec<(String, anyhow::Result<Value>)>) -> Value {
    // 익스텐션의 정식 실패(`{success:false}`, 예외·격리 실행 실패도 이 모양으로 온다)는 답이 아니라 실패다
    let refused = |v: &Value| v.get("success").and_then(Value::as_bool) == Some(false);
    if let Some(val) = results.iter().find_map(|(_, result)| result.as_ref().ok().filter(|v| !refused(v))) {
        return val.clone();
    }
    if let Some(val) = results.iter().find_map(|(_, result)| result.as_ref().ok()) {
        let mut failure = val.clone();
        failure["update_available"] = json!(false);
        failure["reason"] = json!("check_failed");
        if failure.get("error").and_then(Value::as_str).is_none() {
            failure["error"] = json!("update check failed");
        }
        return failure;
    }
    // 모두 실패했으면 그 오류를 구조화해 돌려준다. 화면이 "업데이트 없음"과 구분하도록 이유를 붙인다
    if let Some(error) = results.iter().find_map(|(_, result)| result.as_ref().err()) {
        let mut failure = crate::plugin::error_response(error);
        failure["update_available"] = json!(false);
        failure["reason"] = json!("check_failed");
        return failure;
    }
    json!({
        "update_available": false,
        "reason": "no_hook_handled",
    })
}

/// 설치 방식 익스텐션(`install_method_<방식>`)으로 설치한 인스턴스인가. 이런 서버만 사바쨩이 업데이트를 확인·적용한다
fn installed_by_extension(instance: &crate::instance::ServerInstance, method: &str) -> bool {
    !crate::instance::BUILTIN_INSTALL_METHODS.contains(&method) && instance.ext_enabled(&crate::instance::install_method_key(method))
}

/// 게임 서버 업데이트가 실패했다 `instance.update_failed {instanceId, instance, error}` (어디서 시켰든: 앱·예약·디스코드·자동)
pub(crate) async fn emit_update_failed(state: &IPCServer, id: &str, error: &str) {
    let name = state.supervisor.read().await.instance_store.get(id).map(|i| i.name.clone()).unwrap_or_default();
    crate::events::emit("instance.update_failed", json!({ "instanceId": id, "instance": name, "error": error }));
}

/// 이 인스턴스를 `apply-update`로 업데이트할 수 있는가: 있고, 모듈에 설치 설정이 있고, 설치 방식 익스텐션이 설치했다.
/// 켜진 서버의 업데이트는 예고·정지 전에 이것부터 본다 (업데이트할 수 없는 서버를 끄지 않게)
pub(crate) async fn updatable(
    supervisor: &crate::supervisor::Supervisor,
    id: &str,
) -> Result<(crate::instance::ServerInstance, crate::module_loader::ModuleInstallConfig), Failure> {
    let instance = match supervisor.instance_store.get(id) {
        Some(inst) => inst.clone(),
        None => {
            return Err(Failure::instance_not_found(id));
        }
    };

    // 모듈에서 install config 가져오기
    let module_info = supervisor
        .module_loader
        .get_module(&instance.module_name)
        .ok()
        .map(|m| (m.metadata.install.clone(), m.path.clone()));

    let (install_config, _module_path) = match module_info {
        Some((Some(cfg), path)) => (cfg, path),
        _ => {
            return Err(Failure::coded(StatusCode::BAD_REQUEST, "no_install_config", "Module install configuration not found."));
        }
    };

    // 익스텐션이 설치한 인스턴스만 이 경로로 업데이트한다 (설치 방식 슬롯)
    let method = install_config.method.clone();
    if !installed_by_extension(&instance, &method) {
        return Err(Failure::coded(StatusCode::BAD_REQUEST, "update_unsupported", "Only instances installed by an install-method extension can be updated this way."));
    }

    crate::service::instance::check_dependencies(supervisor, &instance.module_name).await?;
    Ok((instance, install_config))
}

/// 같은 서버 폴더를 쓰는 다른 인스턴스가 켜져 있거나 작업 중이라 지금은 업데이트를 시작하지 못한다
/// (`begin_server_update`가 409 `instance_busy`·`server_running`으로 거절한다). 자동 업데이트가 끄기 전에 본다
pub(crate) async fn update_blocked_by_shared_folder(state: &IPCServer, id: &str) -> bool {
    let install_dir = {
        let supervisor = state.supervisor.read().await;
        let Ok((instance, install_config)) = updatable(&supervisor, id).await else {
            return false;
        };
        install_dir_of(&instance, &supervisor.instance_store.instance_dir(id), Some(&install_config))
    };
    crate::service::shared_folder::other_instances_busy(state, &install_dir.to_string_lossy(), Some(id)).await
}

/// 세이브와 설정을 복원해도 설치 도중 바뀐 서버 실행 파일까지 복구된 것은 아니다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallResult {
    NotStarted,
    Installed,
    Unverified,
}

/// 업데이트를 백그라운드로 시작한다. 예약 업데이트는 설치 결과를 기다린다.
pub(crate) async fn begin_server_update(state: &IPCServer, id: &str) -> Result<tokio::task::JoinHandle<InstallResult>, Failure> {
    begin_server_update_holding(state, id, None).await
}

/// `begin_server_update`. `held`: 부르는 쪽이 이미 잡은 작업 잠금 (자동 업데이트가 끄기부터 잡고 있다: 놓았다 다시 잡는 틈이 없게)
pub(crate) async fn begin_server_update_holding(
    state: &IPCServer,
    id: &str,
    held: Option<crate::instance::lock::InstanceLock>,
) -> Result<tokio::task::JoinHandle<InstallResult>, Failure> {
    // 업데이트가 끝날 때까지 시작·복원·삭제를 막는다 (작업 안으로 넘긴다)
    let held = match held {
        Some(lock) => Some(lock),
        None => crate::instance::lock::InstanceLock::take_for_writes(id).await,
    };
    let Some(guard) = held.map(|g| g.purpose(crate::instance::lock::Purpose::ServerUpdate)) else {
        return Err(Failure::busy());
    };
    let supervisor = state.supervisor.read().await;

    let (instance, install_config) = updatable(&supervisor, id).await?;
    let method = install_config.method.clone();

    // 실행 중이면 업데이트 불가
    if supervisor.is_running(id).await {
        return Err(Failure::running(json!({
            "success": false,
            "error": "Cannot update while server is running. Stop the server first.",
            "error_code": "server_running",
        })));
    }

    let instance_dir = supervisor.instance_store.instance_dir(id);
    let install_dir = install_dir_of(&instance, &instance_dir, Some(&install_config));
    let install_dir_str = install_dir.to_string_lossy().to_string();
    // 같은 서버 폴더를 쓰는 다른 인스턴스가 켜져 있거나 작업 중이면 덮어쓰지 않는다 (업데이트가 끝날 때까지 잡는다)
    drop(supervisor);
    let others = crate::service::shared_folder::hold_other_instances_using(state, &install_dir_str, Some(id)).await?;
    let supervisor = state.supervisor.read().await;

    let text = crate::chat::i18n::Catalog::for_language(&state.config_store.ui_language().await);
    let module = supervisor.module_loader.get_module(&instance.module_name).ok();
    // 처음 설치와 같은 인스턴스 설정·데이터 폴더·HOST 문맥
    let target = crate::supervisor::InstanceInstall::of(&instance, &instance_dir, module.as_ref().map(|m| &*m.metadata), state.host_context(id));
    let job = UpdateJob {
        state: state.clone(),
        id: id.to_string(),
        name: instance.name.clone(),
        module_name: instance.module_name.clone(),
        branch: instance.install_branch(&method).map(str::to_string),
        accepted_agreements: instance.accepted_agreements.keys().cloned().collect(),
        install_dir: install_dir_str,
        method,
        text,
    };

    // 프로비저닝 상태 등록 (기존 인스턴스 업데이트 — 실패해도 롤백 대상이 아니다)
    state.provision_tracker.take_creating(id);
    let started = crate::ipc::ProvisionProgress { label: job.method.clone(), done: false, percent: Some(0), ..crate::ipc::ProvisionProgress::finished(job.text.t("provision.updating", &[]), None) };
    state.provision_tracker.update(id, &job.name, started);

    // supervisor lock 해제 후 백그라운드 태스크 실행
    drop(supervisor);

    // 요청의 출처·언어를 지닌 채 돈다 (모듈 진행 문구가 요청한 화면 언어로)
    Ok(crate::audit::spawn(
        async move { job.run(target, &guard, &others).await },
    ))
}

/// 뒤에서 도는 서버 업데이트 하나
struct UpdateJob {
    state: IPCServer,
    id: String,
    name: String,
    module_name: String,
    method: String,
    install_dir: String,
    /// 고른 브랜치가 있으면 그 브랜치로 받는다
    branch: Option<String>,
    accepted_agreements: Vec<String>,
    text: crate::chat::i18n::Catalog,
}

impl UpdateJob {
    /// 업데이트 전 백업 → 모듈 호출 → 결과 기록
    async fn run(&self, target: crate::supervisor::InstanceInstall, guard: &crate::instance::lock::InstanceLock, others: &[crate::instance::lock::InstanceLock]) -> InstallResult {
        // ── Phase 0: 업데이트 전 백업. 백업할 것이 없으면 그냥 진행, 실패하면 업데이트하지 않는다 ──
        let before = match crate::service::backup::take_backup_held(&self.state, &self.id, crate::backup::BackupKind::PreUpdate, guard).await {
            Ok(made) => made.map(|b| b.name),
            Err(r) => {
                let reason = r.reason().unwrap_or("backup failed").to_string();
                tracing::error!("Pre-update backup failed for '{}': {}", self.name, reason);
                emit_update_failed(&self.state, &self.id, &reason).await;
                self.fail(self.text.t("provision.backup_failed", &[("reason", &reason)]), Some(r.body));
                return InstallResult::NotStarted;
            }
        };

        // ── Phase 1: supervisor lock을 최소 시간만 잡고 모듈 경로 복사 ──
        let lifecycle_path = self.state.supervisor.read().await.module_loader.get_module(&self.module_name).map(|m| m.entry_path());
        let lifecycle_path = match lifecycle_path {
            Ok(path) => path,
            Err(e) => {
                emit_update_failed(&self.state, &self.id, &e.to_string()).await;
                self.fail(self.text.t("provision.module_missing", &[("error", &e.to_string())]), None);
                return InstallResult::NotStarted;
            }
        };

        // ── Phase 2: 플러그인 호출 (lock 없이 실행) ──
        let call = crate::supervisor::InstallCall::new(&self.module_name, lifecycle_path, &self.install_dir, &self.accepted_agreements)
            .version(self.branch.as_deref())
            .instance(target);
        let progress = crate::supervisor::progress_to_tracker(self.state.provision_tracker.clone(), self.id.clone(), self.name.clone(), self.method.clone());
        // 업데이트가 끝날 때까지 모듈·익스텐션 자동 교체를 막는다
        let gate = self.state.supervisor.read().await.addon_gate();
        let result = {
            let _addons = gate.hold_addons().await;
            call.run(Some(progress)).await
        };

        let (error, mut body) = match result {
            Ok(val) if val.get("success").and_then(Value::as_bool).unwrap_or(false) => {
                self.succeeded().await;
                return InstallResult::Installed;
            }
            Ok(val) => {
                let err_msg = val
                    .get("message")
                    .or_else(|| val.get("error"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| self.text.t("provision.update_failed", &[]));
                tracing::error!("Server update failed for '{}': {}", self.name, err_msg);
                emit_update_failed(&self.state, &self.id, &err_msg).await;
                (err_msg, val)
            }
            Err(e) => {
                tracing::error!("Server update error for '{}': {}", self.name, e);
                emit_update_failed(&self.state, &self.id, &self.text.t("provision.script_failed", &[])).await;
                (self.text.t("provision.script_failed", &[]), crate::plugin::error_response(&e))
            }
        };
        // 버전 설치와 같이 업데이트 전 백업으로 되돌린다 (반쯤 바뀐 월드·설정을 남기지 않는다)
        if let Some(name) = before {
            crate::service::instance::install::put_back(&self.state, &self.id, &name, guard, others, &mut body).await;
        }
        self.fail(error, Some(body));
        InstallResult::Unverified
    }

    async fn succeeded(&self) {
        tracing::info!("Server update completed for '{}'", self.name);
        refresh_installed_build(&self.state, &self.id);
        // 켜짐·꺼짐 알림을 켠 길드의 알림 채널에 "업데이트 끝남" (릴레이)
        crate::events::emit("instance.updated", json!({ "instanceId": self.id, "instance": self.name }));
        self.state.provision_tracker.finish_briefly(&self.id, &self.name, crate::ipc::ProvisionProgress::finished(self.text.t("provision.updated", &[]), None));
    }

    /// 실패를 진행 표시에 적는다 (`failure`: 모듈·백업이 돌려준 본문)
    fn fail(&self, error: String, failure: Option<Value>) {
        let progress = crate::ipc::ProvisionProgress::finished(self.text.t("provision.update_failed", &[]), Some(error));
        let progress = match failure {
            Some(body) => progress.with_failure(body),
            None => progress,
        };
        self.state
            .provision_tracker
            .finish_briefly(&self.id, &self.name, progress);
    }
}

/// 업데이트가 덮어쓸 폴더: 서버가 실제로 도는 working_dir, 없으면 instance_dir / install_subdir (기본 "server")
fn install_dir_of(
    instance: &crate::instance::ServerInstance,
    instance_dir: &std::path::Path,
    install_config: Option<&crate::module_loader::ModuleInstallConfig>,
) -> std::path::PathBuf {
    if let Some(dir) = instance.working_dir.as_deref().filter(|d| !d.trim().is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    let subdir = install_config
        .and_then(|cfg| cfg.install_subdir.as_deref())
        .unwrap_or("server");
    instance_dir.join(subdir)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// 처음 설치(30분까지 걸린다)하는 동안 업데이트·삭제·복원이 같은 폴더에 끼어들지 못한다
    /// 가져온(마이그레이션) 서버는 working_dir이 실제 서버 폴더다. 업데이트 확인·적용이 빈 `instance_dir/server`를
    /// 보면 늘 "업데이트 있음"이 나오고, 적용하면 그 빈 폴더에 서버를 새로 받은 뒤 옛 서버를 다시 켠다
    #[test]
    fn updates_go_to_the_folder_the_server_runs_from() {
        let mut instance = crate::instance::ServerInstance::new("a", "palworld");
        let dir = std::path::Path::new("/data/instances/a");
        assert_eq!(super::install_dir_of(&instance, dir, None), dir.join("server"));
        instance.working_dir = Some("D:/Steam/steamapps/common/PalServer".into());
        assert_eq!(super::install_dir_of(&instance, dir, None), std::path::PathBuf::from("D:/Steam/steamapps/common/PalServer"));
    }

    // 업데이트는 서버가 도는 working_dir에 쓴다: 같은 폴더(그 안이나 바깥)를 쓰는 다른 인스턴스가 작업 중이면 덮어쓰지 않는다
    #[tokio::test]
    async fn an_update_waits_for_other_instances_sharing_the_server_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("game");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            "[module]\nschema_version = 1\nname = \"game\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n\n[install]\nmethod = \"steamcmd\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        for module in sup.module_loader.discover_modules().unwrap() { crate::sandbox::consent_test_component(std::path::Path::new(&module.entry_path())); }
        sup.initialize().await.unwrap();
        let shared = tmp.path().join("PalServer").to_string_lossy().to_string();
        // 예전에 만든 인스턴스는 다른 서버 폴더 안에 있을 수 있다: 같은 폴더처럼 잠근다
        let inside = tmp.path().join("PalServer").join("Pal").to_string_lossy().to_string();
        let mut ids = Vec::new();
        for (name, dir) in [("a", &shared), ("b", &inside)] {
            let mut inst = crate::instance::ServerInstance::new(name, "game");
            inst.working_dir = Some(dir.clone());
            inst.extension_data.insert(crate::instance::install_method_key("steamcmd"), json!(true));
            ids.push(inst.id.clone());
            sup.instance_store.add(inst).unwrap();
        }
        let state = crate::ipc::IPCServer::new(std::sync::Arc::new(tokio::sync::RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let other = crate::instance::lock::InstanceLock::take(&ids[1]).expect("free");
        let refused = super::begin_server_update(&state, &ids[0]).await.err().expect("the other instance is busy");
        // 자동 업데이트는 이 거절을 실패로 남기지 않고 미룬다: 본문의 코드를 읽지 않고 가려낸다
        assert!(refused.is_in_use(), "{}", refused.body);
        assert_eq!(refused.body["error_code"], "instance_busy");
        drop(other);
        assert!(crate::instance::lock::InstanceLock::take(&ids[0]).is_some(), "a refused update must not keep its own lock");
    }

    /// 업데이트의 `install_server`도 처음 설치와 같이 인스턴스의 데이터 폴더(`instance_data_dirs`)를 받는다.
    /// 빠지면 확인되지 않은 모듈이 서버 폴더 밖 데이터 폴더(좀보이드 `cache_dir` 등)에 쓰지 못한다
    #[tokio::test]
    async fn an_update_gets_the_instance_data_folders_like_the_first_install() {
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("game");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            "[module]\nschema_version = 1\nname = \"game\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n\n[install]\nmethod = \"steamcmd\"\n",
        )
        .unwrap();
        let server = tmp.path().join("server");
        let instances = tmp.path().join("instances");
        let mut inst = crate::instance::ServerInstance::new("srv", "game");
        let cache = instances.join(&inst.id).join("cache");
        // 받은 데이터 폴더 목록을 실패 이유로 돌려준다: 파일로 적으면 격리 실행(Windows, 확인되지 않은 시험 모듈)에서
        // 쓸 곳이 시험 폴더 밖이라 막힌다
        std::fs::write(
            dir.join("lifecycle.py"),
            format!(
                "import json, sys\ncfg = json.load(sys.stdin)\n\
                 print(json.dumps({{'success': False, 'error': json.dumps(cfg.get({key:?}))}}))\n",
                key = crate::sandbox::INSTANCE_DATA_DIRS
            ),
        )
        .unwrap();
        crate::sandbox::consent_test_component(&dir.join("lifecycle.py"));
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), instances.to_str().unwrap());
        sup.initialize().await.unwrap();
        assert_eq!(sup.instance_store.instance_dir(&inst.id), instances.join(&inst.id));
        inst.working_dir = Some(server.to_string_lossy().to_string());
        inst.extension_data.insert(crate::instance::install_method_key("steamcmd"), json!(true));
        inst.module_settings.insert("cache_dir".into(), json!(cache.to_string_lossy()));
        let id = inst.id.clone();
        sup.instance_store.add(inst).unwrap();
        let state = crate::ipc::IPCServer::new(std::sync::Arc::new(tokio::sync::RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());

        // 아래에서 확인하는 진행 문구의 언어를 시험 PC의 언어와 분리한다.
        state.config_store.set_gui_settings_from_json(json!({"language": "en"})).await.unwrap();
        let done = super::begin_server_update(&state, &id).await.ok().expect("the update starts");
        assert_eq!(done.await.unwrap(), super::InstallResult::Unverified);
        let error = state.provision_tracker.get(&id).and_then(|p| p.error).expect("the failure reason");
        let data_dirs: serde_json::Value = serde_json::from_str(&error).unwrap_or_else(|_| panic!("{error}"));
        assert_eq!(data_dirs, json!([cache.to_string_lossy()]), "{error}");
        // 실패 진행 표시의 나머지 칸 (고정: 본체를 나눠도 같다)
        let mut shown = serde_json::to_value(state.provision_tracker.get(&id).unwrap()).unwrap();
        shown.as_object_mut().unwrap().remove("error");
        assert_eq!(shown, json!({ "step": 0, "total": 1, "label": "done", "message": "Update failed", "done": true, "percent": 100, "success": false, "function": "install_server", "module": "game" }));
    }

    /// 업데이트가 실패하면 버전 설치와 같이 업데이트 전 백업으로 되돌린다 (반쯤 바뀐 월드·설정을 남기지 않는다)
    #[tokio::test]
    async fn a_failed_update_puts_back_the_pre_update_backup() {
        const MODULE: &str = "[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n\n[install]\nmethod = \"steamcmd\"\n\n[backup]\npaths = [\"world\"]\n";
        const HALF_UPDATE: &str = "import json, os, sys\ncfg = json.load(sys.stdin)\n\
            open(os.path.join(cfg['install_dir'], 'world', 'level.dat'), 'w').write('half')\n\
            print(json.dumps({'success': False, 'error': 'boom'}))\n";
        let (state, id, tmp) = crate::service::backup::tests::server_with(MODULE, Some(HALF_UPDATE)).await;
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), "before").unwrap();
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.extension_data.insert(crate::instance::install_method_key("steamcmd"), json!(true));
            sup.instance_store.update(&id, inst).unwrap();
        }

        let done = super::begin_server_update(&state, &id).await.ok().expect("the update starts");
        assert_eq!(done.await.unwrap(), super::InstallResult::Unverified);
        assert_eq!(std::fs::read_to_string(world.join("level.dat")).unwrap(), "before");
        let shown = serde_json::to_value(state.provision_tracker.get(&id).unwrap()).unwrap();
        assert!(shown["restored_backup"].as_str().is_some_and(|n| n.contains("pre-update")), "{shown}");
    }

    /// 업데이트 확인은 모듈 `[install]`을 그대로 받는다. 인스턴스에 남은 옛 사본(`steamcmd_app_id`)을 쓰지 않는다
    #[test]
    fn an_update_check_gets_the_install_values_from_the_module_not_from_instance_copies() {
        let install: crate::module_loader::ModuleInstallConfig =
            serde_json::from_value(json!({ "method": "steamcmd", "app_id": 2394010, "beta": "preview", "install_subdir": "server", "download_size": 5700000000u64 })).unwrap();
        let mut inst = crate::instance::ServerInstance::new("pal", "pal");
        inst.extension_data.insert("steamcmd_app_id".into(), json!(111));
        let dir = std::path::Path::new("/data/instances/pal");
        let ctx = super::check_update_context(&inst, dir, Some(&install));
        assert_eq!((ctx["app_id"].clone(), ctx["install"]["app_id"].clone(), ctx["install"]["download_size"].clone()), (json!(2394010), json!(2394010), json!(5700000000u64)));
        assert_eq!(ctx["branch"], "preview", "the module's branch when the user chose none");
        assert!(ctx["install_dir"].as_str().unwrap().ends_with("server"), "{ctx}");
        inst.record_installed_version("steamcmd", "unstable");
        assert_eq!(super::check_update_context(&inst, dir, Some(&install))["branch"], "unstable", "the branch the user installed");
        let unknown = super::check_update_context(&inst, dir, None);
        assert_eq!((unknown["app_id"].clone(), unknown["install"].clone(), unknown["branch"].clone()), (json!(null), json!(null), json!(null)));
    }

    /// 다운로드·수동 설치 서버는 사바쨩이 업데이트를 확인하지 않는다: "설치 방법 기록이 없다"가 아니라 그렇다고 답한다
    /// (테라리아 점검). 설치 방식 익스텐션으로 설치한 서버만 hook으로 확인한다
    #[tokio::test]
    async fn only_servers_installed_by_an_extension_check_for_updates() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        for (name, method) in [("dl", "download"), ("sc", "steamcmd")] {
            let dir = modules.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("module.toml"), format!("[module]\nschema_version = 1\nname = '{name}'\nversion = '1.0.0'\nentry = 'lifecycle.py'\n\n[install]\nmethod = '{method}'\n")).unwrap();
            std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        }
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let state = crate::ipc::IPCServer::new(Arc::new(tokio::sync::RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let add = |name: &str, module: &str, by_extension: bool| {
            let mut inst = crate::instance::ServerInstance::new(name, module);
            if by_extension {
                inst.apply_install_extension_data("steamcmd", &[]);
            }
            let id = inst.id.clone();
            state.supervisor.try_write().unwrap().instance_store.add(inst).unwrap();
            id
        };
        let (terra, imported, steam) = (add("terra", "dl", false), add("imported", "sc", false), add("pal", "sc", true));
        let gone = add("gone", "missing", false);
        let reason = |id: String| {
            let state = state.clone();
            async move { super::server_update_status(&state, &id).await.unwrap()["reason"].clone() }
        };
        assert_eq!(reason(terra).await, json!("update_unsupported"));
        assert_eq!(reason(imported).await, json!("update_unsupported"), "not installed through the extension");
        assert_eq!(reason(steam).await, json!("no_hook_handled"), "no steamcmd extension in this test");
        assert_eq!(reason(gone).await, json!("no_extension_data"), "a module that did not load is not called un-updatable");
    }

    /// 설치 방식 익스텐션으로 받은 서버는 업데이트 확인이 알려 준 설치 빌드를 적어 두고 서버 목록에 싣는다 (다시 묻지 않고 보인다)
    #[tokio::test]
    async fn an_update_check_records_the_installed_build_for_the_server_list() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(tmp.path().join("modules").to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let state = crate::ipc::IPCServer::new(Arc::new(tokio::sync::RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let inst = crate::instance::ServerInstance::new("pal", "sc");
        let (id, opened) = (inst.id.clone(), inst.settings_revision());
        state.supervisor.write().await.instance_store.add(inst).unwrap();
        let listed = || {
            let state = state.clone();
            async move { crate::ipc::internal::InternalResponse::from(crate::service::servers::list(&state, 0).await).body["servers"][0].clone() }
        };
        assert_eq!(listed().await.get("server_build"), None, "nothing is known before the first check");

        super::record_build(&mut *state.supervisor.write().await, &id, &json!({"update_available": true, "local_buildid": "19283746", "local_build_time": 1762128000, "remote_buildid": "19402210"}));
        assert_eq!(listed().await["server_build"], json!({"id": "19283746", "time": 1762128000}));
        assert_eq!(listed().await["revision"], json!(opened), "a settings form opened before the check can still save");

        // 설치 폴더를 읽지 못한 확인은 적어 둔 빌드를 지우지 않는다
        super::record_build(
            &mut *state.supervisor.write().await,
            &id,
            &json!({"update_available": false, "reason": "check_failed", "local_buildid": null}),
        );
        assert_eq!(listed().await["server_build"]["id"], json!("19283746"));

        // 업데이트한 뒤의 확인은 새 빌드로 바꾼다 (받은 때를 모르면 번호만)
        super::record_build(
            &mut *state.supervisor.write().await,
            &id,
            &json!({"update_available": false, "local_buildid": 19402210}),
        );
        assert_eq!(listed().await["server_build"], json!({"id": "19402210"}));
    }

    /// 얇은 클라이언트 점검 2번: 화면이 서버마다 확인을 돌리지 않게 데몬이 한 확인의 결과를 기억해 목록에 싣는다.
    /// 확인하지 않는 서버는 비워 둔다
    #[tokio::test]
    async fn the_server_list_carries_the_last_update_check() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        for (name, method) in [("dl", "download"), ("sc", "steamcmd")] {
            let dir = modules.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("module.toml"), format!("[module]\nschema_version = 1\nname = '{name}'\nversion = '1.0.0'\nentry = 'lifecycle.py'\n\n[install]\nmethod = '{method}'\n")).unwrap();
            std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        }
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let state = crate::ipc::IPCServer::new(Arc::new(tokio::sync::RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let mut steam = crate::instance::ServerInstance::new("pal-list", "sc");
        steam.apply_install_extension_data("steamcmd", &[]);
        let terra = crate::instance::ServerInstance::new("terra-list", "dl");
        let (steam_id, terra_id) = (steam.id.clone(), terra.id.clone());
        state.supervisor.try_write().unwrap().instance_store.add(steam).unwrap();
        state.supervisor.try_write().unwrap().instance_store.add(terra).unwrap();

        let listed = |state: crate::ipc::IPCServer| async move {
            crate::ipc::internal::InternalResponse::from(crate::service::servers::list(&state, 0).await).body
        };
        let check_of = |body: &serde_json::Value, id: &str| body["servers"].as_array().unwrap().iter().find(|s| s["id"] == json!(id)).unwrap()["update_check"].clone();
        let before = listed(state.clone()).await;
        assert_eq!(check_of(&before, &steam_id), serde_json::Value::Null, "not checked yet");

        super::server_update_status(&state, &steam_id).await.unwrap();
        super::server_update_status(&state, &terra_id).await.unwrap();
        let after = listed(state.clone()).await;
        let steam_check = check_of(&after, &steam_id);
        assert_eq!(steam_check["reason"], json!("no_hook_handled"));
        assert!(steam_check["checked_at"].as_u64().unwrap() > 0);
        assert_eq!(check_of(&after, &terra_id), serde_json::Value::Null, "a server sabachan does not update has nothing to show");

        super::super::forget_check(&steam_id);
        assert_eq!(check_of(&listed(state.clone()).await, &steam_id), serde_json::Value::Null, "an applied update clears the old result");
    }

    #[tokio::test]
    async fn a_waiter_cannot_apply_a_check_invalidated_after_the_first_reply() {
        use super::super::{begin_check, forget_check, last_check, remember_check};
        use crate::service::backup::tests::{server_with, NO_BACKUP};

        let toml = format!("{NO_BACKUP}\n[install]\nmethod = 'steamcmd'\n");
        let (state, id, _tmp) = server_with(&toml, None).await;
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).unwrap().clone();
            inst.apply_install_extension_data("steamcmd", &[]);
            sup.instance_store.update(&id, inst).unwrap();
        }
        let first = begin_check(&id);
        let waiter = super::server_update_status(&state, &id);
        tokio::pin!(waiter);
        first
            .get_or_init(|| async {
                tokio::select! {
                    biased;
                    _ = &mut waiter => panic!("the second caller should wait for the first"),
                    _ = tokio::task::yield_now() => {}
                }
                let status = json!({"update_available": true, "remote_buildid": "2"});
                assert!(remember_check(&id, &first, &status));
                Some(status)
            })
            .await;

        // 첫 응답 이후 설치와 새 빌드 확인까지 끝났지만, 함께 기다리던 자동 업데이트는 아직 깨어나지 않았다.
        forget_check(&id);
        assert!(remember_check(
            &id,
            &begin_check(&id),
            &json!({"update_available": false, "local_buildid": "2"})
        ));
        let late = waiter.await.unwrap();
        assert_eq!(late["update_available"], false);
        assert_eq!(late["reason"], "check_failed");
        assert_eq!(last_check(&id).unwrap()["local_buildid"], "2");
        forget_check(&id);
    }

    /// 확인 hook이 실패하면(시간 초과·예외) "업데이트 없음"이 아니라 확인 실패로 답한다. 성공한 답이 있으면 그것을 쓴다
    #[test]
    fn a_failed_update_check_is_not_reported_as_up_to_date() {
        let failed = super::update_status_from_hooks(vec![("steamcmd".into(), Err(anyhow::anyhow!("timed out")))]);
        assert_eq!(failed["update_available"], json!(false));
        assert_eq!(failed["reason"], json!("check_failed"));
        assert_eq!(failed["error"], json!("timed out"));
        let answered = super::update_status_from_hooks(vec![
            ("a".into(), Err(anyhow::anyhow!("boom"))),
            ("steamcmd".into(), Ok(json!({"update_available": true}))),
        ]);
        assert_eq!(answered, json!({"update_available": true}));
        assert_eq!(super::update_status_from_hooks(vec![])["reason"], json!("no_hook_handled"));
        // 익스텐션이 정식 실패 형식({success:false})으로 답해도 확인 실패다. 다른 hook의 성공한 답이 우선
        let refused = super::update_status_from_hooks(vec![("steamcmd".into(), Ok(json!({"success": false, "error": "sandbox blocked"})))]);
        assert_eq!(refused["reason"], json!("check_failed"));
        assert_eq!(refused["update_available"], json!(false));
        assert_eq!(refused["error"], json!("sandbox blocked"));
        let mixed = super::update_status_from_hooks(vec![
            ("a".into(), Ok(json!({"success": false, "error": "x"}))),
            ("steamcmd".into(), Ok(json!({"update_available": false, "local_buildid": "1"}))),
        ]);
        assert_eq!(mixed, json!({"update_available": false, "local_buildid": "1"}));
    }
}
