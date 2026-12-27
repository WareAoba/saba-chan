//! 백업·복원 본체: 저장 뒤 백업, 게임 스냅샷 보관, 내보내기·가져오기, 복원.
//! HTTP 핸들러(`ipc/handlers/backup.rs`)·예약·서버 업데이트·액션이 같이 쓴다

use super::{Failure, Outcome};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::path::{Path as FsPath, PathBuf};

use crate::ipc::{CommandRequest, IPCServer};
use crate::backup::{self, BackupInfo, BackupKind};
use crate::module_paths::server_dir as server_base;
use crate::supervisor::managed_process::ManagedProcess;

mod autosave;
pub(crate) use autosave::resume_interrupted;

pub(crate) const DEFAULT_KEEP: usize = 10;
/// 원격(디스코드·챗봇)이 만드는 백업의 종류별 상한. 원격 백업은 정리하지 않으므로 끝없이 쌓이지 않게 막는다
const REMOTE_BACKUP_CAP: usize = 50;

pub(crate) use crate::instance::lock::{InstanceLock, Purpose};

pub(crate) async fn is_running(state: &IPCServer, id: &str) -> bool {
    state.supervisor.read().await.is_running(id).await
}

/// 이름 하나로 게임 명령 실행 (예약 저장·명령·공지, 자동 강퇴). 서버가 거절한 답(`rejected`)도 실패다.
/// 실패면 그 `error_code`(서버의 거절은 `command_failed`)
pub(crate) async fn run_command(state: &IPCServer, id: &str, name: &str, args: Value) -> Result<(), String> {
    let resp = command_response(state, id, name, args).await;
    if !answered(&resp) {
        return Err(crate::audit::failure_code(&resp.body).unwrap_or_else(|| "command_failed".into()));
    }
    if resp.body.get("rejected").is_some() {
        return Err("command_failed".into());
    }
    Ok(())
}

/// 백업이 안에서 보내는 저장 명령: 작업 기록에는 백업 한 줄만 남긴다.
/// `rcon_wait`는 RCON으로 갈 때 답을 기다리는 시간이다 (없으면 보통 명령과 같다)
async fn save_reply(state: &IPCServer, id: &str, name: &str, rcon_wait: Option<std::time::Duration>) -> Option<String> {
    let reply = crate::audit::quietly(command_reply(state, id, name));
    match rcon_wait {
        Some(wait) => crate::protocol::rcon::waiting_up_to(wait, reply).await,
        None => reply.await,
    }
}

/// 이름 하나로 게임 명령 실행. 성공하면 서버의 콘솔 답(없으면 빈 글자). 거절 여부는 부르는 쪽이 답으로 가린다
async fn command_reply(state: &IPCServer, id: &str, name: &str) -> Option<String> {
    let resp =
        crate::ipc::internal::InternalResponse::from(Box::pin(super::command::backup_reply(state, id, name)).await);
    answered(&resp).then(|| {
        resp.body
            .pointer("/data/response")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    })
}

async fn command_response(
    state: &IPCServer,
    id: &str,
    name: &str,
    args: Value,
) -> crate::ipc::internal::InternalResponse {
    let req = CommandRequest {
        command: name.to_string(),
        args,
        mode: None,
    };
    // 명령 실행 future는 크다: 백업 안에서 겹겹이 품지 않게 힙에 둔다 (디버그 빌드 스택 넘침)
    crate::ipc::internal::InternalResponse::from(Box::pin(super::command::execute(state, id, req)).await)
}

/// 명령이 서버에 닿아 답을 받았다 (서버가 거절했는지는 따로 본다)
fn answered(resp: &crate::ipc::internal::InternalResponse) -> bool {
    resp.status.is_success() && resp.body.get("success").and_then(Value::as_bool) != Some(false)
}

/// 켜진 서버에서 저장 완료 줄(`[backup] save_done_pattern`)을 기다리는 가장 긴 시간 (큰 월드의 save-all flush)
#[cfg(not(test))]
const SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
#[cfg(test)]
const SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// 켜진 서버의 저장을 믿을 수 없어 백업을 만들지 않았다: 서버가 명령을 거절했거나(`backup_save_rejected`, 모듈의 실패 모양)
/// 저장 완료 줄이 `SAVE_WAIT` 안에 나오지 않았다(`backup_save_unconfirmed`)
#[derive(Debug)]
enum SaveNotDone {
    Rejected { command: String, reason: String },
    Unconfirmed { command: String },
}

impl std::fmt::Display for SaveNotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveNotDone::Rejected { command, reason } => write!(f, "the server rejected '{}' ({}); no backup was made, stop the server and back up again", command, reason),
            SaveNotDone::Unconfirmed { command } => write!(f, "the server did not report that '{}' finished; no backup was made", command),
        }
    }
}

impl std::error::Error for SaveNotDone {}

/// 서버 답이 모듈의 실패 모양(`[commands] failure_patterns`)에 맞으면 그 까닭. 까닭이 없으면 "rejected"
fn rejected(reply: &str, failures: &[String]) -> Option<String> {
    crate::commands::rejected(reply, failures).map(|reason| reason.unwrap_or_else(|| "rejected".to_string()))
}

/// 응답을 선언한 자동 저장 제어는 성공 또는 이미 같은 상태인 경우에만 확인된 것으로 본다.
fn control_confirmed(meta: &crate::module_loader::ModuleMetadata, name: &str, reply: &str) -> bool {
    let Some(field) = crate::commands::find(meta, name) else {
        return false;
    };
    let Some(spec) = &meta.commands else { return false };
    if crate::commands::rejected(reply, &spec.unchanged_patterns).is_some() {
        return true;
    }
    if rejected(
        reply.lines().find(|s| !s.trim().is_empty()).unwrap_or_default(),
        &spec.failure_patterns,
    )
    .is_some()
    {
        return false;
    }
    field
        .reply_pattern
        .as_deref()
        .is_none_or(|p| crate::commands::compiled(p).is_some_and(|re| re.is_match(reply)))
}

/// 켜진 서버의 자동 저장을 멈추고 저장한다. 서버가 명령을 거절하면(명령 답이 실패 모양) 백업을 만들지 않는다.
/// 저장 완료 줄이 선언돼 있으면 저장 명령을 보낸 뒤의 콘솔에 그 줄이 나올 때까지 기다리고, 나오지 않으면 백업을 만들지 않는다.
/// 완료 문구를 확인할 수 없는 모듈은 실행 중에 백업하지 않는다.
async fn save_for_backup(
    state: &IPCServer,
    id: &str,
    spec: &crate::module_loader::ModuleBackup,
    meta: &crate::module_loader::ModuleMetadata,
    proc: Option<&ManagedProcess>,
    resume: &mut Option<String>,
) -> Result<(), SaveNotDone> {
    let done = spec.save_done_pattern.as_deref().and_then(crate::commands::compiled);
    let failures = meta
        .commands
        .as_ref()
        .map(|c| c.failure_patterns.as_slice())
        .unwrap_or_default();
    let mut confirmed = false;
    for cmd in [spec.pause_command.as_deref(), spec.save_command.as_deref()]
        .into_iter()
        .flatten()
    {
        let is_save = Some(cmd) == spec.save_command.as_deref();
        // 이전 요청의 마지막 줄이 버퍼에 들어온 뒤에만 관찰을 시작한다.
        // 느린 저장은 일반 명령의 짧은 수집 구간이 끝나도 완료 줄까지 순서를 지킨다.
        let console = if let Some(proc) = proc
            && let Some(field) = crate::commands::find(meta, cmd)
            && crate::commands::method(field) == "console"
            && state
                .supervisor
                .read()
                .await
                .stdin_process(id)
                .await
                .is_some_and(|now| std::ptr::eq(now.as_ref(), proc))
        {
            let Ok(crate::commands::Plan::Console { line }) =
                crate::commands::plan_field(field, &crate::commands::Args::Named(Default::default()))
            else {
                return Err(SaveNotDone::Unconfirmed {
                    command: cmd.to_string(),
                });
            };
            Some((super::command::ConsoleTurn::begin(proc).await, line))
        } else {
            None
        };
        let cursor = match proc {
            Some(p) => Some(p.console_cursor().await),
            None => None,
        };
        // 콘솔이 없는 서버는 RCON으로 보낸다. 서버는 저장을 마친 뒤에야 답하므로 콘솔의 저장 완료 줄만큼 기다린다
        let reply = match console.as_ref() {
            Some((turn, line)) => turn.send(line, line, None, None).await.ok().map(|body| {
                body.pointer("/data/response")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            }),
            None => save_reply(state, id, cmd, is_save.then_some(SAVE_WAIT)).await,
        };
        let Some(reply) = reply else {
            tracing::warn!("Command '{}' failed before backing up '{}'", cmd, id);
            // 자동 저장 중지나 저장을 보내지도 못했다: 저장 안 된(또는 쓰는 중인) 월드를 묶지 않는다
            return Err(SaveNotDone::Unconfirmed { command: cmd.to_string() });
        };
        let done_here = done.as_ref().filter(|_| is_save);
        if done_here.is_some_and(|d| reply.lines().any(|l| d.is_match(l))) {
            confirmed = true;
            continue;
        }
        // 답에는 보낸 뒤 잠깐 찍힌 줄이 다 섞인다(다른 명령의 답 포함). 서버가 바로 찍는 첫 줄로만 거절을 가린다
        let first = reply.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        if !is_save
            && meta
                .commands
                .as_ref()
                .is_some_and(|c| crate::commands::rejected(&reply, &c.unchanged_patterns).is_some())
        {
            *resume = None;
            continue;
        }
        if let Some(reason) = rejected(first, failures) {
            if !is_save {
                *resume = None;
            }
            return Err(SaveNotDone::Rejected {
                command: cmd.to_string(),
                reason,
            });
        }
        if !is_save && !control_confirmed(meta, cmd, &reply) {
            return Err(SaveNotDone::Unconfirmed {
                command: cmd.to_string(),
            });
        }
        let Some(done) = done_here else { continue };
        let (Some(p), Some(mut next)) = (proc, cursor) else {
            // 콘솔을 볼 수 없는 서버(RCON 등): 답에 없으면 확인할 길이 없다
            return Err(SaveNotDone::Unconfirmed {
                command: cmd.to_string(),
            });
        };
        // 거절은 명령 답(위)으로만 가린다. 기다리는 동안 다른 명령·플러그인이 찍는 줄로 저장을 버리지 않는다
        let deadline = tokio::time::Instant::now() + SAVE_WAIT;
        loop {
            for line in p.get_console_since(next).await {
                next = line.id + 1;
                if line.source.is_server_output() && done.is_match(&line.content) {
                    confirmed = true;
                }
            }
            if confirmed {
                break;
            }
            if tokio::time::Instant::now() >= deadline || !p.is_running() {
                return Err(SaveNotDone::Unconfirmed { command: cmd.to_string() });
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    if !confirmed {
        return Err(SaveNotDone::Unconfirmed {
            command: spec.save_command.clone().unwrap_or_default(),
        });
    }
    Ok(())
}

/// 백업은 만들었지만 `resume_command`가 실패해 서버의 자동 저장이 멈춘 채다 (`autosave_not_resumed`)
#[derive(Debug)]
struct AutosaveNotResumed {
    backup: String,
}

impl std::fmt::Display for AutosaveNotResumed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "backup {} was made but the server's autosave could not be turned back on; restart the server", self.backup)
    }
}

impl std::error::Error for AutosaveNotResumed {}

/// 켜진 서버를 묶는 사이 서버가 꺼지거나 다시 켜졌다: 종료 저장과 겹쳐 읽었을 수 있어 그 백업을 지웠다 (`backup_server_stopped`)
#[derive(Debug)]
struct ServerStopped;

impl std::fmt::Display for ServerStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server stopped while it was being backed up; the backup was discarded, back up again")
    }
}

impl std::error::Error for ServerStopped {}

/// 이 인스턴스의 백업 폴더와 백업할 경로
struct Plan {
    dir: PathBuf,
    paths: Vec<PathBuf>,
    /// 패턴이 가리키는 경로 전부 (지금 없는 것 포함). 복원이 되살려도 되는 범위
    targets: Vec<PathBuf>,
    /// 훅이 더 돌려준 복원 허용 범위 (`restore_roots`). 백업 대상은 아니다
    restore_roots: Vec<PathBuf>,
    /// 켜진 서버에서의 저장·자동 저장 멈춤 명령과 뺄 파일 (`[backup]`, 선언이 없으면 빈 값)
    spec: crate::module_loader::ModuleBackup,
    keep: usize,
    boundary: crate::module_paths::Boundary,
    module_name: String,
}

/// 모듈이 `[backup]`을 선언하지 않았으면 Ok(None)
async fn plan(state: &IPCServer, id: &str) -> Result<Option<Plan>, Failure> {
    plan_for(state, id, None).await
}

async fn plan_for(state: &IPCServer, id: &str, proposed: Option<&crate::instance::ServerInstance>) -> Result<Option<Plan>, Failure> {
    let (spec, base, dir, keep, hook_call, lookup, boundary, module_name) = {
        let supervisor = state.supervisor.read().await;
        let Some(instance) = proposed.or_else(|| supervisor.instance_store.get(id)).cloned() else {
            return Err(Failure::instance_not_found(id));
        };
        let module = supervisor.module_loader.get_module(&instance.module_name).ok();
        let Some(spec) = module.as_ref().and_then(|m| m.metadata.backup.clone()) else {
            return Ok(None);
        };
        let instance_dir = supervisor.instance_store.instance_dir(id);
        let base = server_base(&instance, &instance_dir, module.as_ref().map(|m| &*m.metadata));
        let boundary = crate::module_paths::Boundary::for_instance(&instance, &instance_dir, module.as_ref().map(|m| &*m.metadata));
        // 설정 변경 전후를 비교할 때와 실행 중인 월드를 확인할 때를 구분한다.
        let source = if proposed.is_some() {
            "settings"
        } else if spec.hook && supervisor.is_running(id).await {
            "running"
        } else {
            "files"
        };
        let hook_call = module.as_ref().filter(|_| spec.hook).map(|m| {
            let mut cfg = serde_json::Map::new();
            cfg.insert("working_dir".into(), json!(base.to_string_lossy()));
            cfg.insert("extension_data".into(), json!(&instance.extension_data));
            cfg.insert("backup_source".into(), json!(source));
            crate::supervisor::Supervisor::insert_instance_fields(&mut cfg, &instance, &instance_dir);
            crate::plugin::PluginCall::new(m.entry_path(), "backup_paths", Value::Object(cfg))
                .in_instance(Some(state.host_context(id)))
        });
        // `{설정}` 자리: 인스턴스 설정 값, 없으면 module.toml 기본값
        let defaults = module.as_ref().map(|m| m.metadata.clone());
        let settings = instance.module_settings.clone();
        let lookup = move |key: &str| -> Option<String> {
            let text = |v: &Value| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let value = settings.get(key).map(text).or_else(|| defaults.as_ref()?.get_setting_default::<String>(key))?;
            // 경로 형식이 아닌 설정(월드 이름 같은 글자, 원격에서도 바꿀 수 있다)은 서버 폴더 안 상대 경로만 받는다
            let field = defaults.as_ref().and_then(|m| m.settings.as_ref()).and_then(|s| s.fields.iter().find(|f| f.name == key));
            let path_field = field.is_none_or(|f| f.field_type == "file" || f.format.as_deref() == Some("path"));
            let inside = std::path::Path::new(&value).components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir));
            if !path_field && !inside {
                tracing::warn!("Backup path setting '{}' must stay inside the server folder; skipping it", key);
                return None;
            }
            Some(value)
        };
        let keep = instance.backup_keep.map(|k| k as usize).unwrap_or(DEFAULT_KEEP);
        (spec, base, backup::backups_dir(&instance_dir), keep, hook_call, lookup, boundary, instance.module_name)
    };
    let mut targets = backup::fill_paths(&spec.paths, &base, lookup);
    let mut restore_roots = Vec::new();
    if let Some(call) = hook_call {
        #[derive(serde::Deserialize)]
        struct BackupPaths {
            paths: Vec<String>,
            #[serde(default)]
            restore_roots: Vec<String>,
        }
        let value = match call.run().await {
            Ok(v) if v["success"] == true => v,
            Ok(v) if v["error_code"] == "server_running" => return Err(super::shared_folder::server_running()),
            Ok(v) => return Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, v)),
            Err(e) => return Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(&e))),
        };
        let hook: BackupPaths = serde_json::from_value(value).map_err(|_| invalid_paths("backup_paths"))?;
        if hook
            .paths
            .iter()
            .chain(&hook.restore_roots)
            .any(|p| p.trim().is_empty())
        {
            return Err(invalid_paths("backup_paths"));
        }
        // 훅은 실제 경로를 돌려준다. 폴더 이름의 중괄호는 설정 자리표시자가 아니다.
        targets.extend(hook.paths.into_iter().map(|p| base.join(p)));
        restore_roots.extend(hook.restore_roots.into_iter().map(|p| base.join(p)));
    }
    let checked = boundary.checked();
    let resolve = |paths: Vec<PathBuf>| -> Result<Vec<PathBuf>, Failure> {
        let mut seen = std::collections::HashSet::new();
        paths
            .into_iter()
            .filter(|p| seen.insert(p.clone()))
            .map(|path| {
                checked.as_ref().and_then(|b| b.resolve(&path)).ok_or_else(|| {
                    let e = crate::module_paths::outside(&module_name, "backup_paths", path.display());
                    Failure::new(StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(&e))
                })
            })
            .collect()
    };
    let restore_roots = resolve(restore_roots)?;
    let targets = resolve(targets)?;
    let paths = targets.iter().filter(|p| p.exists()).cloned().collect();
    Ok(Some(Plan { dir, paths, targets, restore_roots, spec, keep, boundary, module_name }))
}

/// 이 인스턴스의 백업이 담는 경로 (지금 없는 것 포함). 모듈이 `[backup]`을 선언하지 않았거나 경로를 알 수 없으면 빈 목록
pub(crate) async fn backup_targets(state: &IPCServer, id: &str) -> Vec<PathBuf> {
    checked_targets(state, id).await.unwrap_or_default()
}

/// 파일을 덮을 때는 경로를 조회하지 못한 경우를 빈 목록으로 간주하지 않는다.
pub(super) async fn checked_targets(state: &IPCServer, id: &str) -> Result<Vec<PathBuf>, Failure> {
    Ok(plan(state, id).await?.map(|plan| plan.targets).unwrap_or_default())
}

pub(super) async fn settings_targets(state: &IPCServer, instance: &crate::instance::ServerInstance) -> Result<Vec<PathBuf>, Failure> {
    Ok(plan_for(state, &instance.id, Some(instance)).await?.map(|plan| plan.targets).unwrap_or_default())
}

/// 백업 하나를 만들고 오래된 자동 백업을 정리한다. 백업할 것이 없으면 Ok(None).
/// 모듈이 백업을 지원하지 않으면 수동 백업만 오류이고, 자동 백업(업데이트 전·예약)은 건너뛴다
pub(crate) async fn take_backup(state: &IPCServer, id: &str, kind: BackupKind) -> Result<Option<BackupInfo>, Failure> {
    let Some(guard) = InstanceLock::take(id).map(|g| g.purpose(Purpose::Backup)) else {
        let busy = Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
        // 예약 백업은 겹친 작업이 같은 내용을 담으니 건너뛴다 (실패로 알리지 않는다)
        if kind != BackupKind::Scheduled {
            announce_done(state, id, kind, &busy).await;
        }
        return busy;
    };
    let (state, id) = (state.clone(), id.to_string());
    detached(async move {
        let _guard = guard;
        take_backup_locked(&state, &id, kind, None, &[]).await
    })
    .await
}

/// 잠금을 쥔 작업을 따로 돌린다: 요청이 끊겨 핸들러가 버려져도 파일 작업이 끝날 때까지 잠금이 남는다
async fn detached<T: Send + 'static>(work: impl std::future::Future<Output = Result<T, Failure>> + Send + 'static) -> Result<T, Failure> {
    crate::audit::spawn(work).await.unwrap_or_else(|e| Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", e.to_string())))
}

/// 이미 작업 잠금을 잡은 호출자(업데이트)용 `take_backup`
pub(crate) async fn take_backup_held(state: &IPCServer, id: &str, kind: BackupKind, _guard: &InstanceLock) -> Result<Option<BackupInfo>, Failure> {
    take_backup_locked(state, id, kind, None, &[]).await
}

/// 백업 한 번의 결과를 알린다 (`backup.done`). 백업할 것이 없었으면 알리지 않는다
async fn announce_done(state: &IPCServer, id: &str, kind: BackupKind, result: &Result<Option<BackupInfo>, Failure>) {
    let instance = state.supervisor.read().await.instance_store.get(id).map(|i| i.name.clone()).unwrap_or_default();
    crate::events::emit("backup.done", match result {
        Ok(None) => return,
        Ok(Some(made)) => json!({ "instanceId": id, "instance": instance, "kind": kind, "name": made.name, "ok": true }),
        Err(e) => json!({ "instanceId": id, "instance": instance, "kind": kind, "ok": false, "code": e.code(), "error": e.reason() }),
    });
}

/// `also`의 경로를 더한다. 이미 담는 경로 안에 있는 것은 빼고, 담는 경로를 품는 것은 그 경로들을 대신한다
fn add_paths(paths: &mut Vec<PathBuf>, also: &[PathBuf]) {
    for path in also {
        if !path.exists() || paths.iter().any(|p| path.starts_with(p)) {
            continue;
        }
        paths.retain(|p| !p.starts_with(path));
        paths.push(path.clone());
    }
}

/// `[backup]` 선언 없이 경로만 따로 담을 때의 계획: 이 인스턴스의 백업 폴더와 보관 개수
async fn bare_plan(state: &IPCServer, id: &str) -> Result<Plan, Failure> {
    let supervisor = state.supervisor.read().await;
    let Some(instance) = supervisor.instance_store.get(id) else {
        return Err(Failure::instance_not_found(id));
    };
    Ok(Plan {
        dir: backup::backups_dir(&supervisor.instance_store.instance_dir(id)),
        paths: Vec::new(),
        targets: Vec::new(),
        restore_roots: Vec::new(),
        spec: Default::default(),
        keep: instance.backup_keep.map(|k| k as usize).unwrap_or(DEFAULT_KEEP),
        boundary: crate::module_paths::Boundary::for_instance(instance, &supervisor.instance_store.instance_dir(id), supervisor.module_loader.get_module(&instance.module_name).ok().as_ref().map(|m| &*m.metadata)),
        module_name: instance.module_name.clone(),
    })
}

fn begin_backup(state: &IPCServer) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, Failure> {
    // 먼저 등록해야 종료 쪽이 확인과 등록 사이에 백업이 끝난 것으로 보지 않는다.
    state
        .update_state
        .backups
        .clone()
        .try_read_owned()
        .ok()
        .filter(|_| !state.stop_requested.is_cancelled() && !state.update_state.updater_launched())
        .ok_or_else(|| Failure::coded(StatusCode::CONFLICT, "backup_busy", "The daemon is shutting down"))
}

/// `protect`: 정리에서 빼 둘 백업 이름 (복원 중인 백업)
/// `also`: 지금 설정이 가리키지 않아도 함께 담을 경로 (복원이 덮을 경로). 없는 것과 이미 담는 경로와 겹치는 것은 뺀다.
/// 결과는 시작 전에 실패한 것(모듈 hook 등)까지 `backup.done`으로 알린다
async fn take_backup_locked(state: &IPCServer, id: &str, kind: BackupKind, protect: Option<String>, also: &[PathBuf]) -> Result<Option<BackupInfo>, Failure> {
    let _active = begin_backup(state)?;
    let result = make_backup(state, id, kind, protect, also).await;
    announce_done(state, id, kind, &result).await;
    result
}

async fn make_backup(state: &IPCServer, id: &str, kind: BackupKind, protect: Option<String>, also: &[PathBuf]) -> Result<Option<BackupInfo>, Failure> {
    let mut plan = match plan(state, id).await? {
        Some(plan) => plan,
        None if kind == BackupKind::Manual => {
            return Err(Failure::coded(StatusCode::BAD_REQUEST, "backup_unsupported", "This module does not declare [backup] paths"));
        }
        // 모듈이 `[backup]`을 더는 선언하지 않아도 복원이 덮을 경로는 남긴다
        None if !also.is_empty() => bare_plan(state, id).await?,
        None => return Ok(None),
    };
    // 실행 중인 월드를 빠뜨리고 다음 월드나 설정 파일만 담은 백업을 성공으로 남기지 않는다.
    super::shared_folder::check_running_backup(state, id, &plan.targets).await?;
    add_paths(&mut plan.paths, also);
    if plan.paths.is_empty() {
        return Ok(None);
    }
    let remote = crate::audit::current().is_relay();
    if remote && remote_cap_reached(&plan.dir, kind).await? {
        return Err(backup_limit());
    }
    // 켜진 서버: 자동 저장을 멈추고(pause) 저장한 뒤 묶고, 끝나면(실패해도) 자동 저장을 되돌린다(resume)
    let live = (plan.spec.offline_only || plan.spec.save_command.is_some() || plan.spec.pause_command.is_some())
        && is_running(state, id).await;
    let mut resume = if live { plan.spec.resume_command.clone() } else { None };
    let live_meta = if live {
        let offline = || {
            Failure::coded(
                StatusCode::CONFLICT,
                "backup_offline_required",
                "Stop the server before backing up",
            )
        };
        if plan.spec.offline_only
            || plan.spec.save_command.is_none()
            || plan
                .spec
                .save_done_pattern
                .as_deref()
                .and_then(crate::commands::compiled)
                .is_none()
        {
            return Err(offline());
        }
        let sup = state.supervisor.read().await;
        let meta = sup
            .module_loader
            .get_module(&plan.module_name)
            .map_err(|_| offline())?
            .metadata;
        let instance = sup.instance_store.get(id).ok_or_else(offline)?;
        let scope = crate::commands::Scope::new(instance, &meta);
        let console = sup.routes_commands_to_stdin(id).await;
        let rcon = !console && sup.rcon_route(id).is_some();
        let observes_log = sup.managed_store.get(id).await.is_some_and(|proc| proc.is_running());
        for name in [&plan.spec.pause_command, &plan.spec.save_command, &resume]
            .into_iter()
            .flatten()
        {
            let field = crate::commands::find(&meta, name).ok_or_else(offline)?;
            let method = crate::commands::method(field);
            if field.is_sensitive()
                || scope.unavailable(field).is_some()
                || !super::command::command_ready(Some(method), true, console, rcon)
                || !(observes_log || method == "console" && rcon)
                || crate::commands::plan_field(field, &crate::commands::Args::Named(Default::default())).is_err()
            {
                return Err(offline());
            }
        }
        Some(meta)
    } else {
        None
    };
    // 정지·재시작은 작업 잠금을 기다리지 않는다: 묶는 사이 꺼지거나 다시 켜졌는지 프로세스를 추적하기 시작한 시각으로 가린다.
    // 실행 세대는 정지를 요청하는 순간 오르므로(정지가 실패해도) 쓰지 않는다. PID는 런처가 끝나고 진짜 서버로 넘어갈 때
    // 같은 실행에서도 바뀐다(`replace_pid`, 시작 시각은 그대로)
    let (started, proc) = {
        let sup = state.supervisor.read().await;
        (
            sup.tracker.get_start_time(id),
            if live { sup.managed_store.get(id).await } else { None },
        )
    };
    let pending = if let (Some(proc), Some(cmd)) = (proc.as_deref(), resume.as_deref())
        && plan.spec.pause_command.is_some()
    {
        autosave::record(state, id, proc, &plan.module_name, cmd).await?
    } else {
        None
    };
    let saved = if let Some(meta) = &live_meta {
        save_for_backup(state, id, &plan.spec, meta, proc.as_deref(), &mut resume).await
    } else {
        Ok(())
    };
    let Plan { dir, paths, keep, boundary, module_name, spec, .. } = plan;
    // 원격(디스코드·챗봇)은 백업을 지우지 못한다: 원격 복원을 거듭해 앞서 남긴 안전 백업을 밀어내지 않게, 정리는 이 PC의 다음 백업에 맡긴다
    let result = if let Err(e) = saved {
        tracing::warn!("Not backing up '{}': {}", id, e);
        Err(e.into())
    } else {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || {
            let checked = boundary.checked();
            for path in &paths {
                if checked.as_ref().and_then(|b| b.resolve(path)).is_none() {
                    return Err(crate::module_paths::outside(&module_name, "backup_paths", path.display()));
                }
            }
            backup::create_excluding(&dir, kind, &paths, &spec.exclude)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
    };
    // 묶는 사이 서버가 꺼졌으면 종료 저장이 쓰는 중인 파일을 읽었을 수 있다: 백업을 남기지 않고, 오래된 백업도 정리하지 않는다
    let stopped = if live {
        let sup = state.supervisor.read().await;
        let running = match proc.as_ref() {
            Some(before) => autosave::current_run(&sup, id, before).await,
            None => sup.is_running(id).await,
        };
        !running || sup.tracker.get_start_time(id) != started
    } else {
        false
    };
    // 오래된 백업 정리는 자동 저장이 다시 켜진 뒤에 한다. 그사이 꺼지거나 바뀐 서버에는 재개를 보내지 않는다.
    let mut not_resumed = None;
    if let Some(cmd) = resume.as_deref().filter(|_| !stopped)
        && let Some(meta) = &live_meta
        && !autosave::resume(state, id, cmd, meta).await
    {
        not_resumed = Some(cmd);
    } else if let Some(path) = pending {
        autosave::clear(&path).await;
    }
    let result = match result {
        Ok(made) if stopped => {
            tracing::warn!("'{}' stopped while it was being backed up; discarding {}", id, made.name);
            let (dir, name) = (dir.clone(), made.name.clone());
            if let Err(e) = tokio::task::spawn_blocking(move || backup::delete(&dir, &name)).await.map_err(anyhow::Error::from).and_then(|r| r) {
                tracing::warn!("Could not discard backup {} of '{}': {}", made.name, id, e);
            }
            Err(ServerStopped.into())
        }
        Ok(made) => {
            // 방금 만든 백업은 보관 개수와 상관없이 남긴다
            let (dir, name, protect) = (dir.clone(), made.name.clone(), protect.clone());
            let pruned = if remote {
                Vec::new()
            } else {
                tokio::task::spawn_blocking(move || {
                    let mut keep_names = vec![name.as_str()];
                    keep_names.extend(protect.as_deref());
                    backup::prune(&dir, keep, &keep_names)
                })
                .await
                .unwrap_or_default()
            };
            tracing::info!("Backed up '{}' as {} ({} bytes, pruned {})", id, made.name, made.size, pruned.len());
            Ok(made)
        }
        Err(e) => Err(e),
    };
    // 백업은 남았어도 서버가 자동 저장을 하지 않는다: 성공으로 알리지 않는다
    if not_resumed.is_some()
        && let Ok(made) = &result
    {
        let (status, body) = backup_error(
            &AutosaveNotResumed {
                backup: made.name.clone(),
            }
            .into(),
        );
        return Err(Failure::new(status, body));
    }
    result.map(Some).map_err(|e| {
        let (status, mut body) = backup_error(&e);
        // 백업 실패 코드는 `cause`로 옮기고, 자동 저장이 꺼진 채라는 것을 앞세운다
        if let Some(command) = not_resumed {
            body["cause"] = body["error_code"].take();
            body["error_code"] = json!("backup_failed_autosave_off");
            body["error"] = json!(format!("{}; the server's autosave could not be turned back on", e));
            body["command"] = json!(command);
        }
        Failure::new(status, body)
    })
}

/// 백업 실패의 응답 (상태, 본문)
fn backup_error(e: &anyhow::Error) -> (StatusCode, Value) {
    if e.downcast_ref::<crate::plugin::ModuleCallError>().is_some() {
        (StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(e))
    } else if let Some(save) = e.downcast_ref::<SaveNotDone>() {
        // 서버 답 원문은 싣지 않는다: 거절 까닭(모듈 실패 모양의 reason)과 명령 이름만
        let body = match save {
            SaveNotDone::Rejected { command, reason } => json!({ "success": false, "error": e.to_string(), "error_code": "backup_save_rejected", "command": command, "reason": reason }),
            SaveNotDone::Unconfirmed { command } => json!({ "success": false, "error": e.to_string(), "error_code": "backup_save_unconfirmed", "command": command }),
        };
        (StatusCode::CONFLICT, body)
    } else if e.downcast_ref::<ServerStopped>().is_some() {
        (StatusCode::CONFLICT, json!({ "success": false, "error": e.to_string(), "error_code": "backup_server_stopped" }))
    } else if let Some(paused) = e.downcast_ref::<AutosaveNotResumed>() {
        (StatusCode::INTERNAL_SERVER_ERROR, json!({ "success": false, "error": e.to_string(), "error_code": "autosave_not_resumed", "backup": paused.backup }))
    } else if let Some(locked) = e.downcast_ref::<backup::LockedFile>() {
        // 켜진 서버가 쥐고 있는 파일: 어느 파일인지 이름만 (경로는 PC 밖으로 내지 않는다)
        let file = locked.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        (StatusCode::CONFLICT, json!({ "success": false, "error": e.to_string(), "error_code": "backup_file_locked", "file": file }))
    } else if disk_full(e) {
        let full = full_disk(e);
        (full.status, full.body)
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, json!({ "success": false, "error": e.to_string(), "error_code": "backup_failed" }))
    }
}

/// 디스크(또는 할당량)가 차서 쓰지 못했다: 맥락이 붙은 안쪽 오류까지 본다
fn disk_full(e: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    e.chain().filter_map(|c| c.downcast_ref::<std::io::Error>()).any(|io| matches!(io.kind(), StorageFull | QuotaExceeded))
}

/// 디스크가 차서 실패했다: 백업·복원·가져오기·내보내기가 같은 코드로 알린다
fn full_disk(e: &anyhow::Error) -> Failure {
    Failure::coded(StatusCode::INSUFFICIENT_STORAGE, "backup_disk_full", format!("{e:#}"))
}

pub(crate) async fn backups_dir(state: &IPCServer, id: &str) -> Result<PathBuf, Failure> {
    let supervisor = state.supervisor.read().await;
    if supervisor.instance_store.get(id).is_none() {
        return Err(Failure::instance_not_found(id));
    }
    Ok(backup::backups_dir(&supervisor.instance_store.instance_dir(id)))
}

/// 백업 목록: 사바쨩 백업과 게임이 만든 자동 백업
pub(crate) async fn list(state: &IPCServer, id: &str) -> Outcome {
    let dir = backups_dir(state, id).await?;
    // 게임이 만든 자동 백업도 함께 (새것부터 사바쨩 백업 뒤에)
    // 백업 파일마다 열어 읽는다: 느린 저장장치에서 Tokio 작업 스레드를 붙잡지 않게
    // 읽지 못한 것을 "백업 없음"으로 보이지 않는다
    let (listed, total) = match tokio::task::spawn_blocking(move || backup::list_checked(&dir).map(|l| (l, crate::utils::dir_size(&dir)))).await {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => return Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backups_unreadable", format!("Could not read the backup folder: {}", e))),
        Err(e) => return Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backups_unreadable", e.to_string())),
    };
    let mut items: Vec<Value> = listed.into_iter().map(|b| json!(b)).collect();
    let snapshots = snapshot_items(state, id).await;
    let snapshots_supported = has_snapshots(state, id).await;
    items.extend(snapshots);
    Ok(json!({ "success": true, "backups": items, "total_bytes": total, "snapshots_supported": snapshots_supported }))
}

/// 모듈이 게임 자동 백업을 알려 주는가 (`[backup] snapshots`)
async fn has_snapshots(state: &IPCServer, id: &str) -> bool {
    let supervisor = state.supervisor.read().await;
    let Some(instance) = supervisor.instance_store.get(id) else { return false };
    supervisor.module_loader.get_module(&instance.module_name).ok().is_some_and(|m| m.metadata.backup.as_ref().is_some_and(|b| b.snapshots))
}

// ── 게임 자동 백업 (스냅샷) ──

/// zip 스냅샷을 잠깐 푸는 자리 (백업 폴더 안, `.snapshot-<uuid>`)
const STAGING_PREFIX: &str = ".snapshot-";

/// 강제 종료로 남은 임시 자리를 지운다 (호출자가 작업 잠금을 쥐고 있다)
fn clear_stale_staging(dir: &FsPath) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(STAGING_PREFIX) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// 백업 목록·복원 이름에서 게임 스냅샷을 가리키는 앞붙임 (`game-snapshot:<id>`)
pub const SNAPSHOT_PREFIX: &str = "game-snapshot:";

/// 백업할 원본: 지금 상태(저장 뒤 복사) 또는 게임이 만든 스냅샷 (None이면 가장 새것)
pub enum Source {
    Current,
    Snapshot(Option<String>),
}

fn invalid_paths(function: &str) -> Failure {
    Failure::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "backup_failed",
        format!("Invalid paths returned by {function}"),
    )
}

/// 게임이 만든 스냅샷 하나. paths는 (스냅샷 안의 경로, 그것이 되돌아갈 월드 자리)
struct GameSnapshot {
    id: String,
    created: u64,
    /// 스냅샷이 zip 하나면 그 파일. 그때 `paths`의 앞쪽은 zip 안의 상대 경로다
    archive: Option<PathBuf>,
    paths: Vec<(PathBuf, PathBuf)>,
    /// 이 스냅샷을 지우면 없앨 자리: `archive` 파일, 아니면 모듈이 준 스냅샷 폴더(`folder`), 둘 다 없으면 `paths`의 앞쪽
    own: Vec<PathBuf>,
}

/// 모듈 `[backup] snapshots`의 lifecycle `backup_snapshots()`. 선언하지 않았으면 빈 목록.
/// 경로는 모두 이 인스턴스의 경계 안이어야 한다 (밖이면 `module_path_outside`)
async fn game_snapshots(state: &IPCServer, id: &str) -> Result<Vec<GameSnapshot>, Failure> {
    let (call, boundary, module_name) = {
        let supervisor = state.supervisor.read().await;
        let Some(instance) = supervisor.instance_store.get(id).cloned() else {
            return Err(Failure::instance_not_found(id));
        };
        let Some(module) = supervisor.module_loader.get_module(&instance.module_name).ok().filter(|m| m.metadata.backup.as_ref().is_some_and(|b| b.snapshots)) else {
            return Ok(Vec::new());
        };
        let instance_dir = supervisor.instance_store.instance_dir(id);
        let base = server_base(&instance, &instance_dir, Some(&module.metadata));
        let boundary = crate::module_paths::Boundary::for_instance(&instance, &instance_dir, Some(&module.metadata));
        let mut cfg = serde_json::Map::new();
        cfg.insert("working_dir".into(), json!(base.to_string_lossy()));
        cfg.insert("extension_data".into(), json!(&instance.extension_data));
        crate::supervisor::Supervisor::insert_instance_fields(&mut cfg, &instance, &instance_dir);
        let call = crate::plugin::PluginCall::new(module.entry_path(), "backup_snapshots", Value::Object(cfg)).in_instance(Some(state.host_context(id)));
        (call, boundary, instance.module_name)
    };
    let mut v = match call.run().await {
        Ok(v) if v.get("success").and_then(Value::as_bool) == Some(true) => v,
        Ok(v) => return Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, v)),
        Err(e) => return Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(&e))),
    };
    #[derive(serde::Deserialize)]
    struct Snapshot {
        id: String,
        #[serde(default)]
        created: u64,
        archive: Option<String>,
        folder: Option<String>,
        paths: Vec<Mapping>,
    }
    #[derive(serde::Deserialize)]
    struct Mapping {
        from: String,
        to: String,
    }
    let invalid = || invalid_paths("backup_snapshots");
    let snapshots: Vec<Snapshot> = serde_json::from_value(v["snapshots"].take()).map_err(|_| invalid())?;
    if snapshots.is_empty() {
        return Ok(Vec::new());
    }
    let checked = boundary.checked().ok_or_else(invalid)?;
    let outside = |path: &str| {
        Failure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            crate::plugin::error_response(&crate::module_paths::outside(&module_name, "backup_snapshots", path)),
        )
    };
    let resolve = |path: &str| {
        if path.trim().is_empty() {
            return Err(invalid());
        }
        checked.resolve(FsPath::new(path)).ok_or_else(|| outside(path))
    };
    let mut ids = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(snapshots.len());
    for s in snapshots {
        if s.id.trim().is_empty()
            || !ids.insert(s.id.clone())
            || (s.archive.is_some() && s.folder.is_some())
        {
            return Err(invalid());
        }
        if s.paths.is_empty() {
            // 이전 모듈이 보고한 빈 자동 저장 폴더는 복원하거나 삭제할 대상이 아니다.
            if s.folder.is_some() {
                continue;
            }
            return Err(invalid());
        }
        let archive = s.archive.as_deref().map(resolve).transpose()?;
        let folder = s.folder.as_deref().map(resolve).transpose()?;
        let mut paths = Vec::with_capacity(s.paths.len());
        for p in s.paths {
            let from = if archive.is_some() {
                let member = FsPath::new(&p.from);
                if p.from.trim().is_empty()
                    || !member
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    return Err(outside(&p.from));
                }
                member.to_path_buf()
            } else {
                let path = resolve(&p.from)?;
                if folder.as_ref().is_some_and(|root| !path.starts_with(root)) {
                    return Err(outside(&p.from));
                }
                path
            };
            paths.push((from, resolve(&p.to)?));
        }
        let own = match archive.as_ref().or(folder.as_ref()) {
            Some(source) => vec![source.clone()],
            None => paths.iter().map(|(from, _)| from.clone()).collect(),
        };
        // 지울 자리가 경계 자체이거나 되돌아갈 월드 자리를 품으면 받지 않는다.
        if let Some(bad) = own
            .iter()
            .find(|o| checked.is_root(o) || paths.iter().any(|(_, to)| to.starts_with(o)))
        {
            return Err(outside(&bad.to_string_lossy()));
        }
        out.push(GameSnapshot {
            id: s.id,
            created: s.created,
            archive,
            paths,
            own,
        });
    }
    Ok(out)
}

/// 백업 목록에 함께 보일 스냅샷 항목 (`kind: game-snapshot`). 읽지 못하면 빼고 로그만 남긴다
async fn snapshot_items(state: &IPCServer, id: &str) -> Vec<Value> {
    match game_snapshots(state, id).await {
        Ok(list) => list
            .into_iter()
            .map(|s| json!({ "name": format!("{}{}", SNAPSHOT_PREFIX, s.id), "kind": "game-snapshot", "created": s.created, "readable": true }))
            .collect(),
        Err(r) => {
            tracing::warn!("Listing game snapshots of '{}' failed: {:?}", id, r.body);
            Vec::new()
        }
    }
}

/// 고른 스냅샷 (None이면 가장 새것). 없으면 404 `snapshot_not_found`
async fn find_snapshot(state: &IPCServer, id: &str, which: Option<&str>) -> Result<GameSnapshot, Failure> {
    let list = game_snapshots(state, id).await?;
    let found = match which {
        Some(sid) => list.into_iter().find(|s| s.id == sid),
        None => list.into_iter().next(),
    };
    found.ok_or_else(|| Failure::coded(StatusCode::NOT_FOUND, "snapshot_not_found", "The game has no such automatic backup"))
}

/// 스냅샷을 사바쨩 백업으로 적는다 (작업 잠금을 쥔 채). 없는 경로는 뺀다
async fn keep_snapshot_locked(state: &IPCServer, id: &str, snapshot: GameSnapshot, kind: BackupKind) -> Result<BackupInfo, Failure> {
    let _active = begin_backup(state)?;
    let dir = backups_dir(state, id).await?;
    if kind == BackupKind::Snapshot && crate::audit::current().is_relay() && remote_cap_reached(&dir, kind).await? {
        return Err(backup_limit());
    }
    if snapshot.archive.as_ref().is_some_and(|a| !a.is_file()) || (snapshot.archive.is_none() && !snapshot.paths.iter().any(|(from, _)| from.exists())) {
        return Err(Failure::coded(StatusCode::NOT_FOUND, "snapshot_not_found", "The game's automatic backup has no files"));
    }
    let made = tokio::task::spawn_blocking(move || match &snapshot.archive {
        None => {
            let entries: Vec<(PathBuf, PathBuf)> = snapshot.paths.into_iter().filter(|(from, _)| from.exists()).collect();
            backup::create_from(&dir, kind, &entries, &[])
        }
        // zip 하나로 된 스냅샷: 고른 항목만 백업 폴더 안의 임시 자리에 풀어 적고, 그 자리는 지운다
        Some(archive) => {
            clear_stale_staging(&dir);
            let staging = dir.join(format!("{}{}", STAGING_PREFIX, uuid::Uuid::new_v4().simple()));
            let members: Vec<String> = snapshot.paths.iter().map(|(from, _)| from.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")).collect();
            let made = backup::stage_archive(archive, &members, &staging).and_then(|()| {
                let entries: Vec<(PathBuf, PathBuf)> = snapshot.paths.iter().map(|(from, to)| (staging.join(from), to.clone())).filter(|(from, _)| from.exists()).collect();
                if entries.is_empty() {
                    anyhow::bail!("the archive has none of the listed entries");
                }
                backup::create_from(&dir, kind, &entries, &[])
            });
            let _ = std::fs::remove_dir_all(&staging);
            made
        }
    })
    .await;
    match made {
        Ok(Ok(made)) => Ok(made),
        Ok(Err(e)) if e.downcast_ref::<backup::LockedFile>().is_some() => Err(Failure::coded(StatusCode::CONFLICT, "backup_file_locked", e.to_string())),
        Ok(Err(e)) if disk_full(&e) => Err(full_disk(&e)),
        Ok(Err(e)) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", e.to_string())),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", e.to_string())),
    }
}

pub(crate) fn require_manual_backup(backup: Option<BackupInfo>) -> Result<BackupInfo, Failure> {
    backup.ok_or_else(|| {
        Failure::coded(
            StatusCode::BAD_REQUEST,
            "nothing_to_back_up",
            "None of the module's backup paths exist yet",
        )
    })
}

/// 백업 하나를 만든다: 지금 상태(`Current`, 수동 백업) 또는 게임 스냅샷 보관(`Snapshot`)
pub(crate) async fn create_from(state: &IPCServer, id: &str, source: Source) -> Result<BackupInfo, Failure> {
    let which = match source {
        Source::Current => return require_manual_backup(take_backup(state, id, BackupKind::Manual).await?),
        Source::Snapshot(which) => which,
    };
    let Some(guard) = InstanceLock::take(id).map(|g| g.purpose(Purpose::Backup)) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    let (state, id) = (state.clone(), id.to_string());
    detached(async move {
        let _guard = guard;
        let snapshot = find_snapshot(&state, &id, which.as_deref()).await?;
        let made = keep_snapshot_locked(&state, &id, snapshot, BackupKind::Snapshot).await;
        let instance = state.supervisor.read().await.instance_store.get(&id).map(|i| i.name.clone()).unwrap_or_default();
        crate::events::emit("backup.done", match &made {
            Ok(b) => json!({ "instanceId": id, "instance": instance, "kind": b.kind, "name": b.name, "ok": true }),
            Err(e) => json!({ "instanceId": id, "instance": instance, "kind": BackupKind::Snapshot, "ok": false, "code": e.code(), "error": e.reason() }),
        });
        made
    })
    .await
}

/// 백업 하나(또는 게임 스냅샷 하나)를 지운다
pub(crate) async fn delete(state: &IPCServer, id: &str, name: String) -> Outcome {
    if let Some(sid) = name.strip_prefix(SNAPSHOT_PREFIX) {
        return match delete_snapshot(state, id, sid).await {
            Ok(()) => Ok(json!({ "success": true })),
            Err(r) => Err(r),
        };
    }
    let dir = backups_dir(state, id).await?;
    let Some(_guard) = InstanceLock::take(id) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    // 지운 뒤 쓰지 않는 내용을 치우느라 모든 백업을 읽는다: 비동기 작업자를 막지 않게
    match tokio::task::spawn_blocking(move || backup::delete(&dir, &name)).await {
        Ok(Ok(())) => Ok(json!({ "success": true })),
        Ok(Err(e)) => Err(delete_failed(e)),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", e.to_string())),
    }
}

/// 게임이 만든 스냅샷 하나를 지운다: 그 스냅샷 자리(zip 파일이나 폴더)만. 경계와 월드 자리는 `game_snapshots`가 걸렀다
async fn delete_snapshot(state: &IPCServer, id: &str, sid: &str) -> Result<(), Failure> {
    let Some(_guard) = InstanceLock::take(id) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    let snapshot = find_snapshot(state, id, Some(sid)).await?;
    let removed = tokio::task::spawn_blocking(move || {
        for path in &snapshot.own {
            let gone = match std::fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
                Ok(_) => std::fs::remove_file(path),
                Err(e) => Err(e),
            };
            match gone {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(anyhow::anyhow!("{}: {}", path.display(), e)),
                _ => {}
            }
        }
        Ok(())
    })
    .await;
    match removed {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_delete_failed", format!("{:#}", e))),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_delete_failed", e.to_string())),
    }
}

/// 백업 삭제 실패: 잘못된 이름은 400, 없는 백업은 404, 그 밖(권한·입출력)은 500
fn delete_failed(e: anyhow::Error) -> Failure {
    let gone = e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound);
    match e.downcast_ref::<backup::BadName>() {
        Some(backup::BadName::Invalid(_)) => Failure::coded(StatusCode::BAD_REQUEST, "invalid_backup_name", e.to_string()),
        Some(backup::BadName::Missing(_)) => Failure::coded(StatusCode::NOT_FOUND, "backup_not_found", e.to_string()),
        None if gone => Failure::coded(StatusCode::NOT_FOUND, "backup_not_found", e.to_string()),
        None => Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backup_delete_failed", format!("{:#}", e)),
    }
}

/// 내보내기·가져오기가 쓰는 이 인스턴스의 자리: 백업 폴더, 서버 폴더, 인스턴스 폴더, 서버 이름, 모듈 이름
struct Transfer {
    dir: PathBuf,
    server: PathBuf,
    instance: PathBuf,
    name: String,
    module: String,
}

async fn transfer(state: &IPCServer, id: &str) -> Result<Transfer, Failure> {
    let supervisor = state.supervisor.read().await;
    let Some(instance) = supervisor.instance_store.get(id) else {
        return Err(Failure::instance_not_found(id));
    };
    let instance_dir = supervisor.instance_store.instance_dir(id);
    let module = supervisor.module_loader.get_module(&instance.module_name).ok();
    Ok(Transfer {
        dir: backup::backups_dir(&instance_dir),
        server: server_base(instance, &instance_dir, module.as_ref().map(|m| &*m.metadata)),
        instance: instance_dir,
        name: instance.name.clone(),
        module: instance.module_name.clone(),
    })
}

/// 내보내기·가져오기 실패: 사바쨩 백업이 아니거나 망가진 파일은 400, 디스크가 차면 507, 그 밖(권한·입출력)은 500
fn transfer_failed(e: anyhow::Error, code: &str) -> Failure {
    match e.downcast_ref::<backup::BadExport>() {
        Some(backup::BadExport::NotBackup) => Failure::coded(StatusCode::BAD_REQUEST, "import_not_backup", e.to_string()),
        Some(backup::BadExport::Damaged) => Failure::coded(StatusCode::BAD_REQUEST, "import_damaged", e.to_string()),
        Some(backup::BadExport::OldFormat) => Failure::coded(StatusCode::BAD_REQUEST, "export_old_backup", e.to_string()),
        None if e.downcast_ref::<backup::BadName>().is_some() => delete_failed(e),
        None if disk_full(&e) => full_disk(&e),
        None => Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, code, format!("{:#}", e)),
    }
}

fn absolute(path: &str) -> Result<PathBuf, Failure> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_request", "path must be an absolute path"));
    }
    Ok(path)
}

/// 백업 하나를 내용까지 담은 zip 하나로 쓴다 (다른 PC로 옮기거나 따로 보관). 게임 자동 백업은 먼저 보관한 뒤 내보낸다
pub(crate) async fn export(state: &IPCServer, id: &str, name: String, path: &str) -> Outcome {
    if name.starts_with(SNAPSHOT_PREFIX) {
        return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_backup_name", "Keep the game's automatic backup first, then export it"));
    }
    let (at, dest) = (transfer(state, id).await?, absolute(path)?);
    let Some(_guard) = InstanceLock::take(id) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    let shown = dest.clone();
    let done = tokio::task::spawn_blocking(move || {
        let origin = backup::Origin { server: at.name, module: at.module };
        backup::export(&at.dir, &name, &dest, &origin, &backup::Bases { server: &at.server, instance: &at.instance })
    })
    .await;
    match done {
        Ok(Ok(size)) => Ok(json!({ "success": true, "path": shown, "size": size })),
        Ok(Err(e)) => Err(transfer_failed(e, "export_failed")),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "export_failed", e.to_string())),
    }
}

/// 내보낸 zip을 검사하고(`preview`) 이 서버의 백업 목록에 올린다. 사바쨩이 내보낸 백업이 아니거나, 내용이 목록과 다르거나,
/// 다른 모듈의 서버에서 만든 백업이면 올리지 않는다. 서버에 넣는 것은 복원이 한다
pub(crate) async fn import(state: &IPCServer, id: &str, path: &str, preview: bool) -> Outcome {
    let (at, source) = (transfer(state, id).await?, absolute(path)?);
    let seen = {
        let source = source.clone();
        match tokio::task::spawn_blocking(move || backup::inspect_export(&source)).await {
            Ok(Ok(seen)) => seen,
            Ok(Err(e)) => return Err(transfer_failed(e, "import_failed")),
            Err(e) => return Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "import_failed", e.to_string())),
        }
    };
    if seen.module != at.module {
        let mut refused = Failure::coded(StatusCode::BAD_REQUEST, "import_other_module", "This backup was made for a different kind of server");
        refused.body["module"] = json!(seen.module);
        return Err(refused);
    }
    if preview {
        return Ok(json!({ "success": true, "preview": seen }));
    }
    let Some(_guard) = InstanceLock::take(id) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    let done = tokio::task::spawn_blocking(move || backup::import(&at.dir, &source, &backup::Bases { server: &at.server, instance: &at.instance })).await;
    match done {
        Ok(Ok(made)) => Ok(json!({ "success": true, "backup": made })),
        Ok(Err(e)) => Err(transfer_failed(e, "import_failed")),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "import_failed", e.to_string())),
    }
}

/// 백업 하나를 되돌린다 (서버가 꺼져 있어야 한다). 작업 기록은 부르는 쪽이 남긴다
pub(crate) async fn restore(state: &IPCServer, id: &str, name: String) -> Outcome {
    let (state, id) = (state.clone(), id.to_string());
    backups_dir(&state, &id).await?;
    // 잠금을 먼저 잡고 실행 여부를 본다: 시작도 같은 잠금을 잡으니 확인 뒤에 켜지지 않는다.
    // 진행 중인 설정 저장이 게임 파일을 쓰는 중이면 기다리고, 복원과 다시 읽기를 마칠 때까지 저장이 끼어들지 않게 한다
    let Some(guard) = InstanceLock::take_for_writes(&id).await.map(|g| g.purpose(Purpose::Backup)) else {
        return Err(Failure::coded(StatusCode::CONFLICT, "backup_busy", "A backup or restore is already running for this instance"));
    };
    if is_running(&state, &id).await {
        return Err(Failure::coded(StatusCode::CONFLICT, "server_running", "Stop the server before restoring a backup"));
    }
    let work = async move {
        let others = super::shared_folder::hold_overlapping(&state, &id).await?;
        // 게임 스냅샷은 잠깐 사바쨩 백업으로 적어 같은 복원 길(안전 백업·되돌리기)로 되돌린 뒤 그 백업을 지운다
        let response = match name.strip_prefix(SNAPSHOT_PREFIX) {
            Some(sid) => {
                let snapshot = find_snapshot(&state, &id, Some(sid)).await?;
                let staged = keep_snapshot_locked(&state, &id, snapshot, BackupKind::Manual).await?;
                let restored = restore_held(&state, &id, &staged.name, &guard, &others, true).await;
                if let Ok(dir) = backups_dir(&state, &id).await {
                    let staged = staged.name.clone();
                    let _ = tokio::task::spawn_blocking(move || backup::delete(&dir, &staged)).await;
                }
                restored?
            }
            None => restore_held(&state, &id, &name, &guard, &others, true).await?,
        };
        drop(guard);
        Ok(response)
    };
    detached(work).await
}

/// 작업 잠금을 쥔 채 백업 하나를 되돌린다. `safety`면 덮기 전에 지금 상태를 안전 백업으로 남긴다
/// (설치 실패 뒤 자동 복원은 반쯤 바뀐 상태를 남길 까닭이 없어 남기지 않는다)
pub(crate) async fn restore_held(
    state: &IPCServer,
    id: &str,
    name: &str,
    _guard: &InstanceLock,
    others: &[InstanceLock],
    safety: bool,
) -> Result<Value, Failure> {
    let dir = backups_dir(state, id).await?;
    // 백업은 만들 때의 절대 경로로 돌아간다: 서버 폴더를 옮긴 뒤면 옛 폴더(이제 다른 인스턴스 것일 수 있다)에 쓰게 되니 거절한다
    let (mut roots, boundary, instance_dir, base, home) = {
        let supervisor = state.supervisor.read().await;
        let Some(instance) = supervisor.instance_store.get(id) else {
            return Err(Failure::instance_not_found(id));
        };
        let instance_dir = supervisor.instance_store.instance_dir(id);
        let module = supervisor.module_loader.get_module(&instance.module_name).ok();
        let metadata = module.as_ref().map(|m| &*m.metadata);
        let base = server_base(instance, &instance_dir, metadata);
        let home = crate::module_paths::default_server_dir(&instance_dir, metadata);
        (vec![base.clone(), instance_dir.clone()], crate::module_paths::Boundary::for_instance(instance, &instance_dir, metadata), instance_dir, base, home)
    };
    // 모듈이 지금 백업하는 경로(훅·설정이 가리키는 서버 폴더 밖 데이터)도 이 인스턴스의 것이다. 지워진 폴더도 되살린다
    match plan(state, id).await {
        Ok(Some(p)) => roots.extend(p.targets.into_iter().chain(p.restore_roots)),
        Ok(None) => {}
        Err(r) => return Err(r),
    }
    let outside = || Failure::coded(StatusCode::BAD_REQUEST, "restore_outside", "This backup was made for a different server folder; it can no longer be restored here");
    // 서버 폴더가 기본 자리(인스턴스 폴더 안)를 떠났으면, 그 자리를 가리키는 백업 경로는 지금 서버 폴더로 바꿔 되돌린다
    let left_home = !saba_chan_updater_lib::same_path(&home, &instance_dir) && !saba_chan_updater_lib::same_path(&home, &base);
    let moved = left_home.then(|| backup::Moved { from: home.clone(), to: base, instance: instance_dir });
    let targets = match backup::backed_up_paths(&dir, name) {
        Ok(t) => t,
        Err(e) => return Err(restore_failed(e)),
    };
    let targets = match &moved {
        Some(moved) => targets.iter().map(|t| moved.place(t)).collect::<anyhow::Result<Vec<_>>>().map_err(|_| outside())?,
        None => targets,
    };
    // 바꾸지 못하고 옛 자리에 남은 경로는 켜지는 서버가 읽지 않는다: 성공으로 답하지 않는다
    let stale = |t: &PathBuf| left_home && crate::module_paths::is_inside(t, std::slice::from_ref(&home));
    if targets.iter().any(|t| stale(t) || boundary.resolve(t).is_none() || !crate::module_paths::is_inside(t, &roots)) {
        return Err(outside());
    }
    let _shared = super::shared_folder::hold_data_users(state, Some(id), &targets, others).await?;
    // 지금 상태를 먼저 남긴다: 잘못 고른 백업도 되돌릴 수 있게. 지금 설정이 가리키지 않아도 복원이 덮을 경로는 함께 담는다
    // 복원할 백업은 이 안전 백업의 정리 대상에서 뺀다
    let safety = if safety { take_backup_locked(state, id, BackupKind::PreRestore, Some(name.to_string()), &targets).await?.map(|b| b.name) } else { None };
    let (dir, name) = (dir, name.to_string());
    match tokio::task::spawn_blocking(move || backup::restore(&dir, &name, moved.as_ref())).await {
        // 되살리지 못한 링크는 수만 알린다 (경로는 데몬 로그에 남는다)
        Ok(Ok(done)) => {
            // 되돌린 게임 설정 파일(포트 등)을 다시 읽어 인스턴스 값과 맞춘다. 실패해도 복원은 끝난 것이다
            let refreshed = match super::settings::refresh_from_files(state, id).await {
                Ok(r) => r.get("success").and_then(Value::as_bool) == Some(true),
                Err(e) => {
                    tracing::warn!("Settings refresh after restore failed for {}: {}", id, e.reason().unwrap_or("unknown error"));
                    false
                }
            };
            Ok(json!({
                "success": true,
                "restored": done.paths,
                "pre_restore_backup": safety,
                "links_not_restored": done.links_missed,
                "settings_refreshed": refreshed,
            }))
        }
        Ok(Err(e)) => Err(restore_failed(e)),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "restore_failed", e.to_string())),
    }
}

/// 복원 실패: 백업을 읽거나 되돌리지 못했다
fn restore_failed(e: anyhow::Error) -> Failure {
    if disk_full(&e) {
        return full_disk(&e);
    }
    Failure::coded(StatusCode::BAD_REQUEST, "restore_failed", format!("{:#}", e))
}

fn backup_limit() -> Failure {
    Failure::coded(StatusCode::CONFLICT, "backup_limit", format!("This instance already has {} backups of this kind; delete old ones on this PC first", REMOTE_BACKUP_CAP))
}

/// 원격 요청이 만들 수 있는 이 종류의 백업이 상한에 닿았는가. 목록을 읽지 못하면 세지 못한 채 통과시키지 않고 오류로 거절한다
async fn remote_cap_reached(dir: &FsPath, kind: BackupKind) -> Result<bool, Failure> {
    let dir = dir.to_path_buf();
    match tokio::task::spawn_blocking(move || backup::list_checked(&dir)).await {
        Ok(Ok(list)) => Ok(list.iter().filter(|b| b.kind == kind).count() >= REMOTE_BACKUP_CAP),
        Ok(Err(e)) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backups_unreadable", format!("Could not read the backup folder: {}", e))),
        Err(e) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "backups_unreadable", e.to_string())),
    }
}

/// 서버 안에 공지 한 줄. 실패면 그 코드 (`run_command`)
pub(crate) async fn announce(state: &IPCServer, id: &str, message: &str) -> Result<(), String> {
    let cmd = {
        let supervisor = state.supervisor.read().await;
        supervisor
            .instance_store
            .get(id)
            .and_then(|i| supervisor.module_loader.get_module(&i.module_name).ok())
            .and_then(|m| m.metadata.announce_command.clone())
    };
    let result = match cmd {
        Some(cmd) => run_command(state, id, &cmd, json!({ "message": message })).await,
        None => Err("command_failed".into()),
    };
    if let Err(code) = &result {
        tracing::warn!("Announcement on '{}' failed: {}", id, code);
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ipc::handlers::backup::{create_backup, delete_backup, export_backup, import_backup, list_backups, restore_backup, CreateBody, TransferBody};
    use crate::ipc::handlers::LooseJson;
    use axum::{
        extract::{Path, State},
        response::IntoResponse,
        Json,
    };
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[test]
    fn a_full_disk_has_its_own_backup_code() {
        // 이유 문장이 OS 원문(영어)이 아니라 "디스크 공간 부족"으로 보이게, 맥락이 붙은 안쪽 오류까지 본다
        let full = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull)).context("writing the backup");
        let (status, body) = backup_error(&full);
        assert_eq!((status, body["error_code"].as_str()), (StatusCode::INSUFFICIENT_STORAGE, Some("backup_disk_full")), "{body}");
        let other = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(backup_error(&other).1["error_code"], "backup_failed");
    }

    #[test]
    fn restore_import_and_export_report_a_full_disk_like_a_backup() {
        let full = || anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull)).context("writing files");
        for failed in [restore_failed(full()), transfer_failed(full(), "import_failed"), transfer_failed(full(), "export_failed")] {
            assert_eq!((failed.status, failed.body["error_code"].as_str()), (StatusCode::INSUFFICIENT_STORAGE, Some("backup_disk_full")), "{}", failed.body);
        }
        let other = || anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(restore_failed(other()).body["error_code"], "restore_failed");
        assert_eq!(transfer_failed(other(), "export_failed").body["error_code"], "export_failed");
    }

    pub(crate) const NO_BACKUP: &str = "[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n";

    pub(crate) async fn server_with(module_toml: &str, hook: Option<&str>) -> (IPCServer, String, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("plain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.toml"), module_toml).unwrap();
        std::fs::write(dir.join("lifecycle.py"), hook.unwrap_or("")).unwrap();
        crate::sandbox::consent_test_component(&dir.join("lifecycle.py"));
        let instances = tmp.path().join("instances");
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), instances.to_str().unwrap());
        sup.initialize().await.unwrap();
        let mut inst = crate::instance::ServerInstance::new("srv", "plain");
        inst.working_dir = Some(tmp.path().join("server").to_string_lossy().to_string());
        let id = inst.id.clone();
        sup.instance_store.add(inst).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        (state, id, tmp)
    }

    /// 모듈 호출이 끝나기를 기다리는 한도. 여기서 재는 것은 "끝나면 풀린다"이지 빠르기가 아니다: Windows 전체 실행에서는
    /// 첫 격리 호출(venv 만들기)과 병렬 시험 부하로 Python이 10초 넘게 걸리기도 한다
    pub(crate) const WORK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(180);

    /// 잠금이 풀릴 때까지 (WORK_DEADLINE까지) 기다린다. 풀려서 잡았으면 true
    async fn lock_freed(id: &str) -> bool {
        let deadline = std::time::Instant::now() + WORK_DEADLINE;
        while std::time::Instant::now() < deadline {
            if InstanceLock::take(id).is_some() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        false
    }

    async fn code(r: impl IntoResponse) -> String {
        crate::ipc::internal::into_internal(r).await.body["error_code"].as_str().unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn shutdown_refuses_a_new_scheduled_backup() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        std::fs::create_dir_all(tmp.path().join("server/world")).unwrap();
        std::fs::write(tmp.path().join("server/world/level.dat"), b"data").unwrap();
        state.request_shutdown();
        let err = take_backup(&state, &id, BackupKind::Scheduled)
            .await
            .expect_err("shutdown accepted");
        assert_eq!(err.code().as_deref(), Some("backup_busy"));
    }

    #[tokio::test]
    async fn deleting_a_backup_tells_a_missing_one_from_a_bad_name_and_a_failed_delete() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        let missing = delete_backup(Path((id.clone(), "20260101-000000-manual.zip".into())), State(state.clone())).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(code(missing).await, "backup_not_found");
        let bad = delete_backup(Path((id.clone(), "../x-manual.zip".into())), State(state.clone())).await;
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        assert_eq!(code(bad).await, "invalid_backup_name");
        // 권한·입출력 실패는 없는 백업이 아니다
        let denied = delete_failed(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
        assert_eq!(denied.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(code(denied).await, "backup_delete_failed");
        // 확인한 뒤 지우기 전에 사라졌으면 없는 백업이다
        let gone = delete_failed(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
    }

    /// 내보낸 zip을 다른 서버에 가져오면 목록에 "가져옴"으로 오르고, 사바쨩 백업이 아닌 파일과 다른 모듈의 백업은 거절된다
    #[tokio::test]
    async fn an_exported_backup_is_checked_and_listed_when_imported() {
        const WORLD: &str = "[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n\n[backup]\npaths = [\"world\"]\n";
        let (state, id, tmp) = server_with(WORLD, None).await;
        std::fs::create_dir_all(tmp.path().join("server/world")).unwrap();
        std::fs::write(tmp.path().join("server/world/level.dat"), b"level").unwrap();
        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap();
        let zip = tmp.path().join("out.zip").to_string_lossy().to_string();
        let body = |preview| Json(TransferBody { path: zip.clone(), preview });
        let out = crate::ipc::internal::into_internal(export_backup(Path((id.clone(), made.name.clone())), State(state.clone()), body(false)).await).await;
        assert_eq!(out.body["success"], true, "{}", out.body);
        assert_eq!(out.body["size"].as_u64(), Some(std::fs::metadata(&zip).unwrap().len()));

        let seen = crate::ipc::internal::into_internal(import_backup(Path(id.clone()), State(state.clone()), body(true)).await).await;
        assert_eq!((seen.body["preview"]["server"].as_str(), seen.body["preview"]["module"].as_str()), (Some("srv"), Some("plain")));
        let dir = backups_dir(&state, &id).await.unwrap();
        assert_eq!(backup::list(&dir).len(), 1, "a preview lists nothing");
        let got = crate::ipc::internal::into_internal(import_backup(Path(id.clone()), State(state.clone()), body(false)).await).await;
        assert_eq!((got.body["backup"]["kind"].as_str(), got.body["backup"]["imported_from"].as_str()), (Some("imported"), Some("srv")));
        assert_eq!(backup::list(&dir).len(), 2);

        let other = tmp.path().join("other.zip");
        let origin = backup::Origin { server: "x".into(), module: "another-game".into() };
        backup::export(&dir, &made.name, &other, &origin, &backup::Bases { server: tmp.path(), instance: tmp.path() }).unwrap();
        let refused = import_backup(Path(id.clone()), State(state.clone()), Json(TransferBody { path: other.to_string_lossy().to_string(), preview: true })).await;
        assert_eq!(code(refused).await, "import_other_module");
        let plain = dir.join(&made.name).to_string_lossy().to_string();
        let refused = import_backup(Path(id.clone()), State(state.clone()), Json(TransferBody { path: plain, preview: false })).await;
        assert_eq!(code(refused).await, "import_not_backup");
        assert_eq!(backup::list(&dir).len(), 2);
    }

    async fn data_roots_backfill_server(import_result: &str) -> (IPCServer, String, tempfile::TempDir, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let modules = crate::plugin::resolve_modules_dir();
        let module = tempfile::Builder::new().prefix("backfill-").tempdir_in(&modules).unwrap();
        let name = module.path().file_name().unwrap().to_string_lossy();
        let toml = format!("[module]\nschema_version = 1\nname = '{name}'\nversion = '1.0.0'\nentry = 'lifecycle.py'\n\n[backup]\npaths = []\nhook = true\n\n\
            [[settings.fields]]\nname = 'cache_dir'\ntype = 'file'\n\n\
            [[settings.fields]]\nname = 'data_home'\ntype = 'text'\nformat = 'path'\n\n\
            [[settings.fields]]\nname = 'missing_root'\ntype = 'file'\n\n\
            [extensions.saba-core]\ndata_roots = ['{{cache_dir}}', '{{data_home}}', '{{missing_root}}', '{{home}}/Zomboid']\n");
        let hook = format!(r#"import json, os, sys, time
c = json.load(sys.stdin)
if sys.argv[1] == 'functions':
    print(json.dumps({{'success': True, 'functions': ['import_settings', 'backup_paths']}}))
elif sys.argv[1] == 'import_settings':
    with open(os.path.join(c['working_dir'], 'imports'), 'ab') as f:
        f.write(b'called\n')
    {import_result}
else:
    print(json.dumps({{'success': True, 'paths': [os.path.join(os.path.dirname(c['config_dir']), 'Saves')]}}))
"#);
        std::fs::write(module.path().join("module.toml"), toml).unwrap();
        std::fs::write(module.path().join("lifecycle.py"), hook).unwrap();
        crate::sandbox::consent_test_component(&module.path().join("lifecycle.py"));
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let mut inst = crate::instance::ServerInstance::new("srv", &name);
        inst.working_dir = Some(tmp.path().join("server").to_string_lossy().into_owned());
        let id = inst.id.clone();
        sup.instance_store.add(inst).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let data = tmp.path().join("legacy-data");
        std::fs::create_dir_all(data.join("Server")).unwrap();
        std::fs::create_dir_all(data.join("Saves")).unwrap();
        std::fs::create_dir_all(tmp.path().join("server")).unwrap();
        std::fs::write(data.join("Saves").join("world.bin"), b"legacy world").unwrap();
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("config_dir".into(), json!(data.join("Server")));
            inst.module_settings.insert("cache_dir".into(), json!(tmp.path().join("cache")));
            inst.module_settings.insert("server_name".into(), json!("chosen"));
            inst.user_settings.insert("cache_dir".into());
            sup.instance_store.update(&id, inst).unwrap();
        }
        (state, id, tmp, module)
    }

    const ROOT_IMPORT: &str = "print(json.dumps({'success': True, 'settings': {'data_home': os.path.dirname(c['config_dir']), 'cache_dir': 'replace-cache', 'server_name': 'replace-name', 'unrelated': '/outside'}}))";

    #[tokio::test]
    async fn data_roots_backfill_restores_legacy_backups_on_init() {
        let (state, id, tmp, _module) = data_roots_backfill_server(ROOT_IMPORT).await;
        state.supervisor.write().await.initialize().await.unwrap();
        assert_eq!(code(plan(&state, &id).await.err().expect("legacy data has no allowed root")).await, "module_path_outside");

        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        {
            let sup = state.supervisor.read().await;
            let inst = sup.instance_store.get(&id).unwrap();
            assert_eq!(inst.module_settings.get("data_home"), Some(&json!(tmp.path().join("legacy-data"))));
            assert!(inst.imported_settings.contains("data_home"));
            assert!(!inst.user_settings.contains("data_home"));
            assert_eq!(inst.module_settings["cache_dir"], json!(tmp.path().join("cache")));
            assert_eq!(inst.module_settings["config_dir"], json!(tmp.path().join("legacy-data").join("Server")));
            assert_eq!(inst.module_settings["server_name"], "chosen");
            assert!(!inst.module_settings.contains_key("unrelated"));
        }
        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert_eq!(backup::backed_up_paths(&dir, &made).unwrap(), vec![tmp.path().join("legacy-data").join("Saves")]);

        state.supervisor.write().await.initialize().await.unwrap();
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        assert!(state.supervisor.read().await.instance_store.get(&id).unwrap().imported_settings.contains("data_home"));
        assert_eq!(std::fs::read_to_string(tmp.path().join("server").join("imports")).unwrap(), "called\n");
    }

    #[tokio::test]
    async fn data_roots_backfill_keeps_user_values() {
        let (state, id, tmp, _module) = data_roots_backfill_server(ROOT_IMPORT).await;
        let chosen = json!(tmp.path().join("chosen-data"));
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("data_home".into(), chosen.clone());
            inst.user_settings.insert("data_home".into());
            sup.instance_store.update(&id, inst).unwrap();
            sup.initialize().await.unwrap();
        }
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        let sup = state.supervisor.read().await;
        let inst = sup.instance_store.get(&id).unwrap();
        assert_eq!(inst.module_settings["data_home"], chosen);
        assert!(inst.user_settings.contains("data_home"));
        assert!(!inst.imported_settings.contains("data_home"));
        assert_eq!(std::fs::read_to_string(tmp.path().join("server").join("imports")).unwrap(), "called\n");
    }

    #[tokio::test]
    async fn data_roots_backfill_failure_does_not_block_init_or_repeat() {
        for result in ["print(json.dumps({'success': False, 'message': 'cannot import'}))", "raise RuntimeError('cannot import')"] {
            let (state, id, tmp, _module) = data_roots_backfill_server(result).await;
            for _ in 0..2 {
                state.supervisor.write().await.initialize().await.unwrap();
                crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
                assert!(!state.supervisor.read().await.instance_store.get(&id).unwrap().module_settings.contains_key("data_home"));
            }
            assert_eq!(std::fs::read_to_string(tmp.path().join("server").join("imports")).unwrap(), "called\n");
        }
    }

    #[tokio::test]
    async fn data_roots_backfill_keeps_a_value_saved_while_importing() {
        let result = format!("open(os.path.join(c['working_dir'], 'import-started'), 'w').close()\n    \
            while not os.path.exists(os.path.join(c['working_dir'], 'import-release')):\n        time.sleep(0.01)\n    {ROOT_IMPORT}");
        let (state, id, tmp, _module) = data_roots_backfill_server(&result).await;
        state.supervisor.write().await.initialize().await.unwrap();
        let importing = tokio::spawn(crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()));
        tokio::time::timeout(WORK_DEADLINE, async {
            while !tmp.path().join("server").join("import-started").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("import_settings did not start");
        let chosen = json!(tmp.path().join("chosen-during-import"));
        {
            let mut sup = tokio::time::timeout(std::time::Duration::from_secs(5), state.supervisor.write()).await.expect("import_settings holds the daemon lock");
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("data_home".into(), chosen.clone());
            inst.user_settings.insert("data_home".into());
            sup.instance_store.update(&id, inst).unwrap();
        }
        std::fs::write(tmp.path().join("server").join("import-release"), b"").unwrap();
        importing.await.unwrap();
        let sup = state.supervisor.read().await;
        let inst = sup.instance_store.get(&id).unwrap();
        assert_eq!(inst.module_settings["data_home"], chosen);
        assert!(inst.user_settings.contains("data_home"));
        assert!(!inst.imported_settings.contains("data_home"));
    }

    #[tokio::test]
    async fn data_roots_backfill_empty_import_is_not_repeated_after_reload() {
        let (state, id, tmp, _module) = data_roots_backfill_server("print(json.dumps({'success': True, 'settings': {}}))").await;
        for _ in 0..2 {
            state.supervisor.write().await.initialize().await.unwrap();
            crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
            assert!(!state.supervisor.read().await.instance_store.get(&id).unwrap().module_settings.contains_key("data_home"));
        }
        assert_eq!(std::fs::read_to_string(tmp.path().join("server").join("imports")).unwrap(), "called\n");
    }

    #[tokio::test]
    async fn data_roots_backfill_only_attempts_new_settings_after_module_update() {
        let result = "settings = {'new_root': os.path.join(c['working_dir'], 'new-data')}\n    if c['server_name'] == 'updated':\n        settings['missing_root'] = 'must-not-retry'\n    print(json.dumps({'success': True, 'settings': settings}))";
        let (state, id, tmp, module) = data_roots_backfill_server(result).await;
        assert!(serde_json::to_value(state.supervisor.read().await.instance_store.get(&id).unwrap()).unwrap().get("data_roots_backfill_attempted").is_none());
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        assert!(!state.supervisor.read().await.instance_store.get(&id).unwrap().module_settings.contains_key("new_root"));

        let manifest = module.path().join("module.toml");
        let updated = std::fs::read_to_string(&manifest).unwrap()
            .replace("[extensions.saba-core]", "[[settings.fields]]\nname = 'new_root'\ntype = 'file'\n\n[extensions.saba-core]")
            .replace("'{missing_root}',", "'{missing_root}', '{new_root}',");
        std::fs::write(manifest, updated).unwrap();
        crate::sandbox::consent_test_component(&module.path().join("lifecycle.py"));
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("server_name".into(), json!("updated"));
            sup.instance_store.update(&id, inst).unwrap();
            sup.module_loader.invalidate_cache();
            sup.initialize().await.unwrap();
        }
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        state.supervisor.write().await.initialize().await.unwrap();
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        let sup = state.supervisor.read().await;
        let inst = sup.instance_store.get(&id).unwrap();
        assert_eq!(inst.module_settings.get("new_root"), Some(&json!(tmp.path().join("server").join("new-data"))));
        assert!(inst.imported_settings.contains("new_root"));
        assert!(!inst.module_settings.contains_key("data_home"));
        assert!(!inst.module_settings.contains_key("missing_root"));
        assert_eq!(serde_json::to_value(inst).unwrap()["data_roots_backfill_attempted"], json!(["data_home", "missing_root", "new_root"]));
        assert_eq!(std::fs::read_to_string(tmp.path().join("server").join("imports")).unwrap(), "called\ncalled\n");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn data_roots_backfill_stores_an_isolated_import_result() {
        let _logs = tracing::subscriber::set_default(tracing_subscriber::fmt().with_test_writer().with_max_level(tracing::Level::WARN).finish());
        let result = format!("assert os.environ.get('SABA_LOOPBACK_DIR'), 'import_settings must run isolated'\n    {ROOT_IMPORT}");
        let (state, id, tmp, module) = data_roots_backfill_server(&result).await;
        let name = module.path().file_name().unwrap().to_string_lossy();
        crate::sandbox::set_consent(crate::sandbox::Consent::Unisolated, &format!("module-{name}"), false).unwrap();
        let entry = module.path().join("lifecycle.py");
        assert_eq!(crate::sandbox::trust_of_entry(&entry), saba_chan_updater_lib::integrity::Trust::Unverified);
        crate::supervisor::Supervisor::backfill_data_roots(state.supervisor.clone()).await;
        state.supervisor.write().await.initialize().await.unwrap();
        let sup = state.supervisor.read().await;
        let inst = sup.instance_store.get(&id).unwrap();
        assert_eq!(inst.module_settings.get("data_home"), Some(&json!(tmp.path().join("legacy-data"))));
        assert!(inst.imported_settings.contains("data_home"));
    }

    #[tokio::test]
    async fn contract_paths_backup_stops_if_any_hook_path_or_restore_root_is_outside() {
        for field in ["paths", "restore_roots"] {
            let tmp = tempfile::tempdir().unwrap();
            let modules = crate::plugin::resolve_modules_dir();
            let module = tempfile::Builder::new().prefix("paths-").tempdir_in(&modules).unwrap();
            let name = module.path().file_name().unwrap().to_string_lossy();
            let toml = format!("[module]\nschema_version = 1\nname = '{name}'\nversion = '1.0.0'\nentry = 'lifecycle.py'\n\n[backup]\npaths = []\nhook = true\n");
            std::fs::write(module.path().join("module.toml"), toml).unwrap();
            let outside = tmp.path().join("unrelated");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("private.txt"), "private").unwrap();
            let mut result = json!({"success": true, "paths": []});
            result[field] = json!([outside]);
            let entry = module.path().join("lifecycle.py");
            std::fs::write(&entry, format!("import sys\nprint('{{\"success\":true,\"functions\":[\"backup_paths\"]}}' if sys.argv[1] == 'functions' else {:?})\n", result.to_string())).unwrap();
            crate::sandbox::consent_test_component(&entry);
            let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
            sup.initialize().await.unwrap();
            let mut instance = crate::instance::ServerInstance::new("g", &name);
            instance.working_dir = Some(tmp.path().join("server").to_string_lossy().into_owned());
            let id = instance.id.clone();
            sup.instance_store.add(instance).unwrap();
            let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
            let response = plan(&state, &id).await.err().expect("outside path must fail the whole backup plan");
            let body = crate::ipc::internal::into_internal(response).await.body;
            assert_eq!(body["error_code"], "module_path_outside", "{}: {}", field, body);
        }
    }

    #[tokio::test]
    async fn modules_without_backup_skip_automatic_backups_but_reject_manual_ones() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        assert!(matches!(take_backup(&state, &id, BackupKind::PreUpdate).await, Ok(None)), "an update must not be blocked");
        assert!(matches!(take_backup(&state, &id, BackupKind::Scheduled).await, Ok(None)));
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("manual backup of an unsupported module");
        assert_eq!(code(err).await, "backup_unsupported");
    }

    /// 접속자 없을 때 자동 정지: 켜 둔 서버가 정한 시간 내내 0명이면 저장하고 정지하고, 사람이 있으면 그대로 둔다
    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_server_with_idle_stop_on_is_stopped_after_the_wait_and_says_why() {
        use crate::supervisor::players;
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("idle_stop".into(), json!(true));
            inst.module_settings.insert("idle_stop_minutes".into(), json!(10));
            inst.module_settings.insert("idle_stop_grace_minutes".into(), json!(0));
            sup.instance_store.update(&id, inst).unwrap();
        }
        run_fake_server(&state, &id, &tmp, "stop) exit 0;;").await;
        let mut events = crate::events::bus().subscribe(None);
        let rt = state.supervisor.read().await.runtime.clone();
        let generation = players::roster_start(&rt, &id);
        let now = saba_runner::now();
        let tick = |at| crate::service::lifecycle::stop_idle_servers_at(&state, at);

        tick(now).await;
        players::roster_change(&rt, &id, generation, "Bob", true);
        tick(now + 11 * 60).await;
        assert!(is_running(&state, &id).await, "a player is on");
        players::roster_change(&rt, &id, generation, "Bob", false);
        tick(now + 12 * 60).await;
        tick(now + 21 * 60).await;
        assert!(is_running(&state, &id).await, "empty for nine minutes only");
        tick(now + 22 * 60).await;
        assert!(!is_running(&state, &id).await, "empty for ten minutes");
        let stop = crate::audit::log().recent(10, Some(&id)).into_iter().find(|e| e["action"] == "stop").expect("the stop is on record");
        assert_eq!(stop["source"], "idle");
        assert_eq!(crate::supervisor::idle::stopped(&id).map(|s| s.minutes), Some(10));
        let stopped: Vec<Value> = std::iter::from_fn(|| events.rx.try_recv().ok()).filter(|e| e.kind == "instance.stopped" && e.data["instanceId"] == id.as_str()).map(|e| e.data.clone()).collect();
        assert_eq!(stopped.iter().map(|d| (d["source"].as_str(), d["idleMinutes"].as_u64())).collect::<Vec<_>>(), [(Some("idle"), Some(10))], "{stopped:?}");
        players::roster_end(&rt, &id, generation);
    }

    /// 자동 정지가 실패하면 서버 목록에 "접속자가 없어 정지했어요"를 남기지 않는다 (뒤에 사람이 끈 정지가 그 안내를 달지 않게)
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_idle_stop_leaves_no_idle_stop_record() {
        use crate::supervisor::players;
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "").await;
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("idle_stop".into(), json!(true));
            inst.module_settings.insert("idle_stop_minutes".into(), json!(10));
            inst.module_settings.insert("idle_stop_grace_minutes".into(), json!(0));
            // 모듈이 사라져 정지가 실패한다
            inst.module_name = "gone".into();
            sup.instance_store.update(&id, inst).unwrap();
        }
        let rt = state.supervisor.read().await.runtime.clone();
        let generation = players::roster_start(&rt, &id);
        let now = saba_runner::now();
        crate::service::lifecycle::stop_idle_servers_at(&state, now).await;
        crate::service::lifecycle::stop_idle_servers_at(&state, now + 10 * 60).await;
        assert!(is_running(&state, &id).await, "the stop failed");
        assert_eq!(crate::supervisor::idle::stopped(&id), None);
        players::roster_end(&rt, &id, generation);
    }

    /// 응답 없는 서버 감시: 켜진 서버가 설정한 시간 넘게 답하지 않으면 한 번 알리고, 서버 목록도 그때부터 알린다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_running_server_that_stays_silent_is_announced_once_after_the_configured_wait() {
        use crate::supervisor::players;
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "").await;
        let mut events = crate::events::bus().subscribe(None);
        let start = std::time::Instant::now();
        let minutes = |m: u64| start + std::time::Duration::from_secs(m * 60);
        let announced = |events: &mut crate::events::Subscription| -> Vec<Value> {
            std::iter::from_fn(|| events.rx.try_recv().ok()).filter(|e| e.kind == "instance.unresponsive" && e.data["instanceId"] == id.as_str()).map(|e| e.data.clone()).collect()
        };
        let rt = state.supervisor.read().await.runtime.clone();
        players::fail_for_test(&rt, &id, None, "connection refused", start);
        players::fail_for_test(&rt, &id, None, "connection refused", minutes(6));
        let tick = |at| crate::service::lifecycle::watch_unresponsive_at(&state, at);

        tick(minutes(6)).await;
        assert!(announced(&mut events).is_empty(), "the default wait is ten minutes");
        tick(minutes(10)).await;
        tick(minutes(11)).await;
        let seen = announced(&mut events);
        assert_eq!(seen.len(), 1, "one notice per silence: {seen:?}");
        assert_eq!((seen[0]["minutes"].as_u64(), seen[0]["restarting"].as_bool(), seen[0]["instance"].as_str()), (Some(10), Some(false), Some("srv")));
        assert!(is_running(&state, &id).await, "notify only does not touch the server");
    }

    #[tokio::test]
    async fn a_malformed_backup_paths_reply_must_not_silently_shrink_the_backup() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = ['server.ini']\nhook = true\n");
        for result in [
            json!({ "success": true }),
            json!({ "success": true, "paths": "world" }),
            json!({ "success": true, "paths": ["world", null] }),
            json!({ "success": true, "paths": [" "] }),
            json!({ "success": true, "paths": ["world"], "restore_roots": [false] }),
        ] {
            let hook = format!("print({:?})\n", result.to_string());
            let (state, id, _tmp) = server_with(&toml, Some(&hook)).await;
            let err = plan(&state, &id).await.err().expect("reject an incomplete plan");
            assert_eq!(code(err).await, "backup_failed", "{result}");
        }
    }

    #[tokio::test]
    async fn backup_paths_treats_hook_results_as_literal_paths_and_deduplicates_in_order() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = ['server.ini']\nhook = true\n");
        let hook = r#"print('{"success":true,"paths":["{save}/world","server.ini","{save}/world"],"restore_roots":["{save}"]}')"#;
        let (state, id, tmp) = server_with(&toml, Some(hook)).await;
        let base = tmp.path().join("server");
        std::fs::create_dir_all(base.join("{save}/world")).unwrap();
        std::fs::write(base.join("server.ini"), "test").unwrap();
        let plan = plan(&state, &id).await.unwrap().unwrap();
        assert_eq!(plan.paths, [base.join("server.ini"), base.join("{save}/world")]);
        assert_eq!(plan.restore_roots, [base.join("{save}")]);
    }

    #[tokio::test]
    async fn a_failing_backup_paths_hook_stops_the_backup() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = []\nhook = true\n");
        let hook = "import json\nprint(json.dumps({'success': False, 'error_code': 'backup_failed', 'message': 'no world'}))\n";
        let (state, id, _tmp) = server_with(&toml, Some(hook)).await;
        let mut events = crate::events::bus().subscribe(None);
        let err = take_backup(&state, &id, BackupKind::Scheduled).await.err().expect("hook failure must not mean 'nothing to back up'");
        assert_eq!(code(err).await, "backup_failed");
        // 백업을 시작하기 전에 실패해도 실패를 알린다 (알림함의 예약 백업 실패)
        let done: Vec<_> = std::iter::from_fn(|| events.rx.try_recv().ok()).filter(|e| e.kind == "backup.done" && e.data["instanceId"] == id.as_str()).collect();
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!((&done[0].data["ok"], &done[0].data["kind"], &done[0].data["code"]), (&json!(false), &json!("scheduled"), &json!("backup_failed")));
    }

    #[tokio::test]
    async fn start_update_and_delete_wait_for_a_running_restore() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        let guard = InstanceLock::take(&id).expect("free");
        let start = crate::ipc::handlers::server::start_instance_handler(Path(id.clone()), State(state.clone())).await;
        assert_eq!(code(start).await, "instance_busy");
        let managed = crate::service::lifecycle::launch(&state, &id, "plain", true).await.unwrap_err();
        assert!(managed.is_busy(), "a retrying start must tell the lock apart from other refusals");
        assert_eq!(code(managed).await, "instance_busy");
        let update = crate::service::server_update::apply::begin_server_update(&state, &id).await.err().expect("update must wait");
        assert_eq!(code(update).await, "instance_busy");
        let removed = crate::ipc::handlers::instance::delete_instance(Path(id.clone()), State(state.clone()), axum::extract::Query(Default::default())).await.into_response();
        assert_eq!(code(removed).await, "instance_busy");
        assert!(state.supervisor.read().await.instance_store.get(&id).is_some());
        drop(guard);
        assert!(InstanceLock::take(&id).is_some(), "refused calls must not keep the lock");
    }

    #[tokio::test]
    async fn a_crash_restart_waits_for_a_running_backup_instead_of_giving_up() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        let guard = InstanceLock::take(&id).expect("free");
        let restart = tokio::spawn(crate::service::lifecycle::auto_restart(state.clone(), id.clone(), std::time::Duration::ZERO, 0));
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(!restart.is_finished(), "the restart must wait for the backup, not fail with instance_busy");
        drop(guard);
        tokio::time::timeout(WORK_DEADLINE, restart).await.expect("starts once the lock is free").unwrap();
    }

    #[tokio::test]
    async fn a_dropped_restore_request_keeps_the_lock_until_the_work_ends() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = []\nhook = true\n");
        let hook = "import json, time\ntime.sleep(1.5)\nprint(json.dumps({'success': True, 'paths': []}))\n";
        let (state, id, tmp) = server_with(&toml, Some(hook)).await;
        // 복원은 백업이 돌아갈 경로부터 확인하니 실제 백업이 있어야 안전 백업 단계까지 간다
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let made = backup::create(&dir, BackupKind::Manual, &[world]).unwrap().name;
        let request = restore_backup(Path((id.clone(), made)), State(state.clone()));
        if let Ok(done) = tokio::time::timeout(std::time::Duration::from_millis(300), request).await {
            panic!("still in the safety backup: {:?}", crate::ipc::internal::into_internal(done).await.body);
        }
        assert!(InstanceLock::take(&id).is_none(), "a client that hangs up must not free the lock while files are still being written");
        assert!(lock_freed(&id).await, "the lock is released when the work ends");
    }

    #[tokio::test]
    async fn a_dropped_reset_request_keeps_the_lock_until_the_module_is_done() {
        let hook = "import json, time\ntime.sleep(1.5)\nprint(json.dumps({'success': True}))\n";
        let (state, id, _tmp) = server_with(NO_BACKUP, Some(hook)).await;
        let request = crate::ipc::handlers::managed::reset_server_handler(Path(id.clone()), State(state.clone()), Default::default());
        assert!(tokio::time::timeout(std::time::Duration::from_millis(300), request).await.is_err(), "the module is still running");
        assert!(InstanceLock::take(&id).is_none(), "a client that hangs up must not free the lock mid-reset");
        assert!(lock_freed(&id).await, "the lock is released when the reset ends");
    }

    /// 초기화 미리 보기는 모듈이 범위마다 밝힌 것 중 지금 있는 것만 크기와 함께 보이고,
    /// 초기화는 고른 범위만 지우며 먼저 백업을 하나 남긴다
    #[tokio::test]
    async fn a_reset_shows_what_each_scope_deletes_and_backs_up_first_when_asked() {
        // 데몬의 모듈 폴더 아래에 둔다: 그 밖의 모듈은 Windows 격리 실행에서 서버 폴더 쓰기를 받지 못해 지우지 못한다
        let tmp = tempfile::tempdir().unwrap();
        let modules = crate::plugin::resolve_modules_dir();
        let module = tempfile::Builder::new().prefix("reset-scopes-").tempdir_in(&modules).unwrap();
        let name = module.path().file_name().unwrap().to_string_lossy();
        let toml = format!("[module]\nschema_version = 1\nname = '{name}'\nversion = '1.0.0'\nentry = 'lifecycle.py'\n\n[backup]\npaths = [\"world\"]\n");
        let hook = "import json, os, shutil, sys\nc = json.load(sys.stdin)\nw = c['working_dir']\nfn = sys.argv[1]\n\
            world = {'label': 'World', 'paths': ['world', 'world_nether']}\n\
            if fn == 'reset_preview':\n    print(json.dumps({'success': True, 'scopes': [\n\
            \x20       {'id': 'world', 'label': 'World only', 'items': [world]},\n\
            \x20       {'id': 'all', 'label': 'Everything', 'note': 'Jars stay', 'items': [world, {'label': 'Settings', 'paths': ['server.properties', 'ops.json']}]}]}))\n\
            elif fn == 'reset_server':\n    shutil.rmtree(os.path.join(w, 'world'))\n\
            \x20   if c.get('scope') == 'all':\n        os.remove(os.path.join(w, 'server.properties'))\n\
            \x20   print(json.dumps({'success': True, 'deleted': ['world']}))\n";
        std::fs::write(module.path().join("module.toml"), toml).unwrap();
        std::fs::write(module.path().join("lifecycle.py"), hook).unwrap();
        crate::sandbox::consent_test_component(&module.path().join("lifecycle.py"));
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let mut inst = crate::instance::ServerInstance::new("srv", &name);
        let server = tmp.path().join("server");
        inst.working_dir = Some(server.to_string_lossy().into_owned());
        let id = inst.id.clone();
        sup.instance_store.add(inst).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        std::fs::create_dir_all(server.join("world")).unwrap();
        std::fs::write(server.join("world/level.dat"), b"level").unwrap();
        std::fs::write(server.join("server.properties"), b"a=1").unwrap();

        let seen = crate::ipc::internal::into_internal(crate::ipc::handlers::managed::reset_preview_handler(Path(id.clone()), State(state.clone())).await.into_response()).await.body;
        assert_eq!(seen["success"], true, "{seen}");
        assert_eq!(seen["scopes"][0]["items"], json!([{ "label": "World", "paths": ["world/"], "size": 5 }]), "only what exists now is listed");
        assert_eq!(seen["scopes"][0]["backup"], true, "this scope deletes what a backup holds");
        assert_eq!(seen["scopes"][1]["items"][1], json!({ "label": "Settings", "paths": ["server.properties"], "size": 3 }));
        assert_eq!((seen["scopes"][1]["id"].as_str(), seen["scopes"][1]["note"].as_str()), (Some("all"), Some("Jars stay")));

        let body = json!({ "scope": "world", "backup": true }).to_string().into();
        let done = crate::ipc::internal::into_internal(crate::ipc::handlers::managed::reset_server_handler(Path(id.clone()), State(state.clone()), body).await.into_response()).await.body;
        assert_eq!(done["success"], true, "{done}");
        assert!(!server.join("world").exists() && server.join("server.properties").exists(), "only the chosen scope is deleted");
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert_eq!(backup::list(&dir).iter().map(|b| b.kind).collect::<Vec<_>>(), [BackupKind::Manual], "the world was backed up before it was deleted");
    }

    /// 복원은 지금 서버 폴더·인스턴스 폴더 밖에 쓰지 않고, 복원 전 안전 백업은 백업이 덮을 경로까지 담는다
    #[tokio::test]
    async fn a_restore_keeps_what_it_overwrites_and_stays_inside_the_server_folders() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"{{level_name}}\"]\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        let set = |key: &'static str, value: String| {
            let state = state.clone();
            let id = id.clone();
            async move {
                let mut sup = state.supervisor.write().await;
                let mut inst = sup.instance_store.get(&id).cloned().unwrap();
                if key == "working_dir" {
                    inst.working_dir = Some(value);
                } else {
                    inst.module_settings.insert(key.into(), json!(value));
                }
                sup.instance_store.update(&id, inst).unwrap();
            }
        };
        let server = tmp.path().join("server");
        std::fs::create_dir_all(server.join("world")).unwrap();
        std::fs::write(server.join("world/level.dat"), b"old").unwrap();
        set("level_name", "world".into()).await;
        let old = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;

        // 월드 이름을 바꾼 뒤 옛 백업을 복원해도 옛 월드의 그사이 진행분은 안전 백업에 남는다
        std::fs::write(server.join("world/level.dat"), b"progress").unwrap();
        std::fs::create_dir_all(server.join("world2")).unwrap();
        set("level_name", "world2".into()).await;
        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), old.clone())), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        let safety = done.body["pre_restore_backup"].as_str().expect("a safety backup").to_string();
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(backup::backed_up_paths(&dir, &safety).unwrap().contains(&server.join("world")), "the overwritten world must be kept");

        // 서버 폴더를 옮긴 뒤에는 옛 폴더에 쓰지 않는다
        let moved = tmp.path().join("moved");
        std::fs::create_dir_all(moved.join("world")).unwrap();
        set("working_dir", moved.to_string_lossy().to_string()).await;
        std::fs::write(server.join("world/level.dat"), b"someone else").unwrap();
        let refused = restore_backup(Path((id.clone(), old)), State(state.clone())).await;
        assert_eq!(code(refused).await, "restore_outside");
        assert_eq!(std::fs::read(server.join("world/level.dat")).unwrap(), b"someone else");
    }

    /// 기본 자리(인스턴스 폴더 안)의 서버 폴더를 밖으로 옮긴 뒤에는, 옮기기 전 백업도 지금 서버 폴더로 되돌린다
    #[tokio::test]
    async fn a_backup_made_before_the_server_folder_left_the_instance_folder_restores_into_the_new_folder() {
        let toml = format!("{NO_BACKUP}\n[install]\nmethod = \"manual\"\n\n[backup]\npaths = [\"world\"]\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        let update = |change: fn(&mut crate::instance::ServerInstance, &FsPath, &FsPath), from: PathBuf, to: PathBuf| {
            let state = state.clone();
            let id = id.clone();
            async move {
                let mut sup = state.supervisor.write().await;
                let mut inst = sup.instance_store.get(&id).cloned().unwrap();
                change(&mut inst, &from, &to);
                sup.instance_store.update(&id, inst).unwrap();
            }
        };
        let instance_dir = state.supervisor.read().await.instance_store.instance_dir(&id);
        let (old, moved) = (instance_dir.join("server"), tmp.path().join("moved"));
        update(
            |inst, from, _| {
                inst.working_dir = None;
                inst.executable_path = Some(from.join("game.exe").to_string_lossy().into_owned());
            },
            old.clone(),
            moved.clone(),
        )
        .await;
        std::fs::create_dir_all(old.join("world")).unwrap();
        std::fs::write(old.join("world/level.dat"), b"old").unwrap();
        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;

        std::fs::rename(&old, &moved).unwrap();
        update(crate::storage::rebase_instance, old.clone(), moved.clone()).await;
        std::fs::write(moved.join("world/level.dat"), b"progress").unwrap();

        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), made)), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert_eq!(std::fs::read(moved.join("world/level.dat")).unwrap(), b"old", "the server that starts must get the backup");
        assert!(!old.exists(), "nothing is written to the folder the server left");
        assert_eq!(done.body["restored"], json!([moved.join("world")]));
        let safety = done.body["pre_restore_backup"].as_str().expect("a safety backup").to_string();
        assert!(backup::backed_up_paths(&instance_dir.join("backups"), &safety).unwrap().contains(&moved.join("world")), "the overwritten world must be kept");
    }

    /// 게임이 스스로 만든 자동 백업(스냅샷)을 `[backup] snapshots`의 `backup_snapshots()`가 알려 준다.
    /// 백업 목록에 함께 보이고, 사바쨩 백업으로 보관할 수 있고, 바로 복원할 수 있다
    const SNAPSHOT_HOOK: &str = r#"import json, os, sys
c = json.load(sys.stdin)
w = os.path.join(c['working_dir'], 'world')
snap = os.path.join(w, 'backup', 'S1')
print(json.dumps({'success': True, 'snapshots': [
    {'id': 'partial', 'folder': os.path.join(w, 'backup', 'partial'), 'paths': []},
    {'id': 'S1', 'created': 1792800000, 'folder': snap, 'paths': [
    {'from': os.path.join(snap, 'Level.sav'), 'to': os.path.join(w, 'Level.sav')},
    {'from': os.path.join(snap, 'Players'), 'to': os.path.join(w, 'Players')}]}]}))
"#;

    #[tokio::test]
    async fn game_snapshots_are_listed_kept_and_restored() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(SNAPSHOT_HOOK)).await;
        let world = tmp.path().join("server").join("world");
        std::fs::create_dir_all(world.join("backup/partial")).unwrap();
        std::fs::create_dir_all(world.join("backup/S1/Players")).unwrap();
        std::fs::create_dir_all(world.join("Players")).unwrap();
        std::fs::write(world.join("Level.sav"), b"live").unwrap();
        std::fs::write(world.join("Players/p.sav"), b"live player").unwrap();
        std::fs::write(world.join("backup/S1/Level.sav"), b"snap").unwrap();
        std::fs::write(world.join("backup/S1/Players/p.sav"), b"snap player").unwrap();

        // 목록: 사바쨩 백업과 함께 게임 자동 백업이 보인다
        let listed = crate::ipc::internal::into_internal(list_backups(Path(id.clone()), State(state.clone())).await).await.body;
        // 이전 모듈이 저장 도중 남은 빈 폴더를 알려도 완성된 스냅샷은 복원할 수 있다.
        let games: Vec<_> = listed["backups"].as_array().unwrap().iter().filter(|b| b["kind"] == "game-snapshot").collect();
        assert_eq!(games.len(), 1, "{listed}");
        let game = games[0];
        assert_eq!((game["name"].as_str(), game["created"].as_u64()), (Some("game-snapshot:S1"), Some(1792800000)));

        // 보관: 스냅샷 내용을 월드 자리 경로로 적은 사바쨩 백업
        let kept = create_from(&state, &id, Source::Snapshot(None)).await.unwrap();
        assert_eq!(kept.kind, BackupKind::Snapshot);
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(backup::backed_up_paths(&dir, &kept.name).unwrap().contains(&world.join("Level.sav")));
        // 원격 액션 backup.create 의 칸 from_snapshot 도 같은 길이다
        let body: CreateBody = serde_json::from_value(json!({ "from_snapshot": true })).unwrap();
        let via_action = crate::ipc::internal::into_internal(create_backup(Path(id.clone()), State(state.clone()), LooseJson(Some(Json(body)))).await).await.body;
        assert_eq!(via_action["backup"]["kind"], "snapshot", "{via_action}");

        // 바로 복원: 지금 월드는 안전 백업으로 남기고 스냅샷으로 바꾼다
        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), "game-snapshot:S1".into())), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert!(done.body["pre_restore_backup"].is_string());
        assert_eq!(std::fs::read(world.join("Level.sav")).unwrap(), b"snap");
        assert_eq!(std::fs::read(world.join("Players/p.sav")).unwrap(), b"snap player");
        assert_eq!(std::fs::read(world.join("backup/S1/Level.sav")).unwrap(), b"snap", "the game's own snapshot stays");

        // 보관한 백업도 스냅샷 내용으로 되돌린다
        std::fs::write(world.join("Level.sav"), b"later").unwrap();
        let again = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), kept.name.clone())), State(state.clone())).await).await;
        assert_eq!(again.body["success"], true, "{:?}", again.body);
        assert_eq!(std::fs::read(world.join("Level.sav")).unwrap(), b"snap");

        // 없는 스냅샷은 찾지 못한다
        assert_eq!(code(restore_backup(Path((id.clone(), "game-snapshot:nope".into())), State(state.clone())).await).await, "snapshot_not_found");
        assert!(matches!(create_from(&state, &id, Source::Snapshot(Some("nope".into()))).await, Err(_)));
    }

    /// 게임 자동 백업도 사바쨩에서 지운다: 스냅샷 폴더(`folder`)만 지우고 월드는 그대로 둔다
    #[tokio::test]
    async fn a_game_snapshot_folder_is_deleted_and_the_world_stays() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(SNAPSHOT_HOOK)).await;
        let world = tmp.path().join("server").join("world");
        std::fs::create_dir_all(world.join("backup/S1/Players")).unwrap();
        std::fs::write(world.join("Level.sav"), b"live").unwrap();
        std::fs::write(world.join("backup/S1/Level.sav"), b"snap").unwrap();
        std::fs::write(world.join("backup/S1/Players/p.sav"), b"snap player").unwrap();

        let done = crate::ipc::internal::into_internal(delete_backup(Path((id.clone(), "game-snapshot:S1".into())), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert!(!world.join("backup/S1").exists(), "the game's snapshot folder is gone");
        assert_eq!(std::fs::read(world.join("Level.sav")).unwrap(), b"live", "the live world stays");
        assert_eq!(code(delete_backup(Path((id.clone(), "game-snapshot:nope".into())), State(state.clone())).await).await, "snapshot_not_found");
    }

    /// 스냅샷 자리가 되돌아갈 월드 자리를 품으면(예: 월드 폴더 자체) 지우지 않는다
    #[tokio::test]
    async fn an_incomplete_or_ambiguous_snapshot_cannot_be_deleted() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = ['world']\nsnapshots = true\n");
        let item = json!({"id": "S", "folder": "backups/S", "paths": [{"from": "backups/S/save", "to": "world/save"}]});
        for snapshots in [
            json!([{"id":"S", "folder":"backups/S", "paths":[]}]),
            json!([{"id":"S", "folder":"backups/S", "paths":[{"from":"backups/S/save"}]}]),
            json!([{"id":"S", "folder":"backups/S", "paths":[{"from":"elsewhere", "to":"world/save"}]}]),
            json!([item, item]),
        ] {
            let result = json!({"success": true, "snapshots": snapshots});
            let hook = format!("print({:?})\n", result.to_string());
            let (state, id, tmp) = server_with(&toml, Some(&hook)).await;
            let source = tmp.path().join("server/backups/S");
            std::fs::create_dir_all(&source).unwrap();
            std::fs::write(source.join("save"), b"saved").unwrap();
            assert!(delete_snapshot(&state, &id, "S").await.is_err(), "{result}");
            assert_eq!(std::fs::read(source.join("save")).unwrap(), b"saved");
        }
    }

    #[tokio::test]
    async fn a_game_snapshot_that_holds_the_world_is_not_deleted() {
        let hook = SNAPSHOT_HOOK.replace("'folder': snap", "'folder': w");
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(&hook)).await;
        let world = tmp.path().join("server").join("world");
        std::fs::create_dir_all(world.join("backup/S1")).unwrap();
        std::fs::write(world.join("Level.sav"), b"live").unwrap();
        assert_eq!(code(delete_backup(Path((id.clone(), "game-snapshot:S1".into())), State(state.clone())).await).await, "module_path_outside");
        assert_eq!(std::fs::read(world.join("Level.sav")).unwrap(), b"live");
    }

    #[tokio::test]
    async fn a_game_snapshot_outside_the_server_folder_is_refused() {
        let hook = r#"import json, os, sys
c = json.load(sys.stdin)
print(json.dumps({'success': True, 'snapshots': [{'id': 'S1', 'created': 1, 'paths': [{'from': os.path.join(c['working_dir'], 'x'), 'to': os.path.abspath(os.path.join(c['working_dir'], '..', '..', 'elsewhere'))}]}]}))
"#;
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(hook)).await;
        std::fs::create_dir_all(tmp.path().join("server")).unwrap();
        std::fs::write(tmp.path().join("server/x"), b"x").unwrap();
        let err = create_from(&state, &id, Source::Snapshot(None)).await.err().expect("a snapshot that writes outside the server folder");
        assert_eq!(code(err).await, "module_path_outside");
    }

    /// zip 하나로 된 게임 자동 백업(좀보이드 등): `archive`와 zip 안의 경로(`from`)를 주면 데몬이 그 항목만 풀어 보관·복원한다
    const ZIP_SNAPSHOT_HOOK: &str = r#"import json, os, sys
c = json.load(sys.stdin)
w = c['working_dir']
print(json.dumps({'success': True, 'snapshots': [{'id': 'startup/backup_1', 'created': 1792800000,
    'archive': os.path.join(w, 'backups', 'startup', 'backup_1.zip'),
    'paths': [{'from': 'Saves/Multiplayer/srv', 'to': os.path.join(w, 'Saves', 'Multiplayer', 'srv')},
              {'from': 'db/srv.db', 'to': os.path.join(w, 'db', 'srv.db')}]}]}))
"#;

    fn write_zip(path: &FsPath, files: &[(&str, &[u8])]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, body) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, body).unwrap();
        }
        z.finish().unwrap();
    }

    #[tokio::test]
    async fn a_zipped_game_snapshot_is_kept_and_restored_from_inside_the_archive() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"Saves\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(ZIP_SNAPSHOT_HOOK)).await;
        let server = tmp.path().join("server");
        let world = server.join("Saves/Multiplayer/srv");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::create_dir_all(server.join("db")).unwrap();
        std::fs::write(world.join("map_0_0.bin"), b"live").unwrap();
        std::fs::write(server.join("db/srv.db"), b"live db").unwrap();
        write_zip(&server.join("backups/startup/backup_1.zip"), &[
            ("Saves/Multiplayer/srv/map_0_0.bin", b"zipped"),
            ("Saves/Multiplayer/srv/players.db", b"zipped players"),
            ("Saves/Multiplayer/other/map_9_9.bin", b"another server"),
            ("db/srv.db", b"zipped db"),
        ]);

        let kept = create_from(&state, &id, Source::Snapshot(None)).await.unwrap();
        assert_eq!(kept.kind, BackupKind::Snapshot);
        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), "game-snapshot:startup/backup_1".into())), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert_eq!(std::fs::read(world.join("map_0_0.bin")).unwrap(), b"zipped");
        assert_eq!(std::fs::read(world.join("players.db")).unwrap(), b"zipped players");
        assert_eq!(std::fs::read(server.join("db/srv.db")).unwrap(), b"zipped db");
        assert!(!server.join("Saves/Multiplayer/other").exists(), "only the listed entries come out of the archive");
        // 풀어 둔 자리는 남기지 않는다
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".snapshot-")));

        // 지우면 그 zip 하나만 지운다
        let gone = crate::ipc::internal::into_internal(delete_backup(Path((id.clone(), "game-snapshot:startup/backup_1".into())), State(state.clone())).await).await;
        assert_eq!(gone.body["success"], true, "{:?}", gone.body);
        assert!(!server.join("backups/startup/backup_1.zip").exists());
        assert_eq!(std::fs::read(server.join("db/srv.db")).unwrap(), b"zipped db");
    }

    /// zip 안의 경로가 위로 올라가면(`..`) 받지 않는다 (zip slip)
    #[tokio::test]
    async fn a_zipped_snapshot_path_that_climbs_out_is_refused() {
        let hook = ZIP_SNAPSHOT_HOOK.replace("'from': 'db/srv.db'", "'from': '../../evil'");
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"Saves\"]\nsnapshots = true\n");
        let (state, id, tmp) = server_with(&toml, Some(&hook)).await;
        write_zip(&tmp.path().join("server/backups/startup/backup_1.zip"), &[("Saves/Multiplayer/srv/a", b"a")]);
        let err = create_from(&state, &id, Source::Snapshot(None)).await.err().expect("a climbing path inside the archive");
        assert_eq!(code(err).await, "module_path_outside");
    }

    /// 훅이 `restore_roots`로 넓힌 폴더 안의 옛 백업은 복원된다. 그 폴더는 새 백업 대상이 되지 않는다
    #[tokio::test]
    async fn restore_roots_let_an_older_backup_of_the_whole_data_folder_come_back() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = []\nhook = true\n\n[[settings.fields]]\nname = 'data_home'\ntype = 'file'\n\n[extensions.saba-core]\ndata_roots = ['{{data_home}}']\n");
        let data = tempfile::tempdir().unwrap();
        let server = data.path().join("Server");
        std::fs::create_dir_all(&server).unwrap();
        std::fs::write(server.join("srv.ini"), b"old").unwrap();
        std::fs::write(server.join("srv_SandboxVars.lua"), b"old").unwrap();
        let hook = format!(
            "import json\nprint(json.dumps({{'success': True, 'paths': [{ini:?}], 'restore_roots': [{root:?}]}}))\n",
            ini = server.join("srv.ini").to_string_lossy(),
            root = server.to_string_lossy(),
        );
        let (state, id, _tmp) = server_with(&toml, Some(&hook)).await;
        {
            let mut sup = state.supervisor.write().await;
            let mut instance = sup.instance_store.get(&id).cloned().unwrap();
            instance.module_settings.insert("data_home".into(), json!(data.path()));
            instance.user_settings.insert("data_home".into());
            sup.instance_store.update(&id, instance).unwrap();
        }
        // 예전 모듈은 데이터 폴더를 통째로 담았다
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let old = backup::create(&dir, BackupKind::Manual, std::slice::from_ref(&server)).unwrap().name;
        std::fs::write(server.join("srv_SandboxVars.lua"), b"new").unwrap();

        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), old)), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert_eq!(std::fs::read(server.join("srv_SandboxVars.lua")).unwrap(), b"old");

        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        assert_eq!(backup::backed_up_paths(&dir, &made).unwrap(), vec![server.join("srv.ini")], "restore_roots are not backed up");
    }

    /// 경로 형식이 아닌 설정 값(월드 이름 같은 글자)은 백업 경로를 서버 폴더 밖으로 돌리지 못한다:
    /// 원격에서도 바꿀 수 있는 값이라 절대 경로나 `..`이면 그 경로는 백업·복원 범위에서 뺀다
    #[tokio::test]
    async fn a_text_setting_cannot_point_backups_outside_the_server_folder() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"{{level_name}}\"]\n\n[[settings.fields]]\nname = \"level_name\"\ntype = \"text\"\ndefault = \"world\"\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        let outside = tmp.path().join("user-data");
        for value in ["..".to_string(), "world/../..".to_string(), outside.to_string_lossy().to_string()] {
            {
                let mut sup = state.supervisor.write().await;
                let mut inst = sup.instance_store.get(&id).cloned().unwrap();
                inst.module_settings.insert("level_name".into(), json!(value));
                sup.instance_store.update(&id, inst).unwrap();
            }
            let p = plan(&state, &id).await.ok().flatten().expect("the module declares backups");
            assert!(p.targets.is_empty(), "{value} must not become a backup target: {:?}", p.targets);
        }
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("level_name".into(), json!("world2"));
            sup.instance_store.update(&id, inst).unwrap();
        }
        let p = plan(&state, &id).await.ok().flatten().unwrap();
        assert_eq!(p.targets, vec![tmp.path().join("server/world2")]);
    }

    /// 복원은 게임 설정 파일도 되돌린다: 복원 뒤 모듈 `import_settings`로 다시 읽어 인스턴스 값(포트 등)을 파일과 맞춘다
    #[tokio::test]
    async fn a_restore_reads_the_restored_game_settings_back() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"server.properties\"]\n");
        let hook = "import json, os, sys\n\
                    cfg = json.load(sys.stdin)\n\
                    if sys.argv[1] == 'import_settings':\n    \
                    line = open(os.path.join(cfg['working_dir'], 'server.properties')).read()\n    \
                    print(json.dumps({'success': True, 'settings': {'port': int(line.split('=')[1])}}))\n\
                    else:\n    print(json.dumps({'success': True}))\n";
        let (state, id, tmp) = server_with(&toml, Some(hook)).await;
        let server = tmp.path().join("server");
        std::fs::create_dir_all(&server).unwrap();
        let set_port = |port: u16| {
            let (state, id, server) = (state.clone(), id.clone(), server.clone());
            async move {
                std::fs::write(server.join("server.properties"), format!("server-port={port}")).unwrap();
                let mut sup = state.supervisor.write().await;
                let mut inst = sup.instance_store.get(&id).cloned().unwrap();
                inst.port = Some(port);
                sup.instance_store.update(&id, inst).unwrap();
            }
        };
        set_port(25565).await;
        let old = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        set_port(25570).await;

        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), old)), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert_eq!(std::fs::read_to_string(server.join("server.properties")).unwrap(), "server-port=25565");
        assert_eq!(done.body["settings_refreshed"], true, "{:?}", done.body);
        let inst = state.supervisor.read().await.instance_store.get(&id).cloned().unwrap();
        assert_eq!(inst.port, Some(25565), "the instance follows the restored file");
    }

    /// 모듈이 `[backup]`을 더는 선언하지 않아도(모듈 업데이트로 빠짐, 모듈을 못 읽음) 남은 백업을 복원하면
    /// 덮을 경로의 지금 상태는 안전 백업으로 남긴다
    #[tokio::test]
    async fn a_restore_keeps_a_safety_backup_when_the_module_no_longer_declares_backups() {
        let (state, id, tmp) = server_with(NO_BACKUP, None).await;
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"old").unwrap();
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let old = backup::create(&dir, BackupKind::Manual, std::slice::from_ref(&world)).unwrap().name;
        std::fs::write(world.join("level.dat"), b"progress").unwrap();

        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), old)), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        let safety = done.body["pre_restore_backup"].as_str().expect("the overwritten world needs a safety backup").to_string();
        assert!(backup::backed_up_paths(&dir, &safety).unwrap().contains(&world));
        assert_eq!(std::fs::read(world.join("level.dat")).unwrap(), b"old");
    }

    // 훅이나 설정이 서버 폴더 밖(예: 사용자 폴더의 게임 데이터)을 가리키면, 지금도 가리키는 동안은 복원할 수 있다
    #[tokio::test]
    async fn a_backup_of_a_folder_the_module_still_points_outside_can_be_restored() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"{{cache_dir}}\"]\n\n[[settings.fields]]\nname = 'cache_dir'\ntype = 'file'\n\n[extensions.saba-core]\ndata_roots = ['{{cache_dir}}']\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        let outside = tmp.path().join("user-data");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("save.bin"), b"old").unwrap();
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("cache_dir".into(), json!(outside.to_string_lossy()));
            inst.user_settings.insert("cache_dir".into());
            sup.instance_store.update(&id, inst).unwrap();
        }
        let name = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        std::fs::write(outside.join("save.bin"), b"new").unwrap();
        let done = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), name.clone())), State(state.clone())).await).await;
        assert_eq!(done.body["success"], true, "{:?}", done.body);
        assert_eq!(std::fs::read(outside.join("save.bin")).unwrap(), b"old");

        // 그 폴더가 통째로 지워진 뒤에도 그 백업으로 되살린다
        std::fs::remove_dir_all(&outside).unwrap();
        let revived = crate::ipc::internal::into_internal(restore_backup(Path((id.clone(), name)), State(state.clone())).await).await;
        assert_eq!(revived.body["success"], true, "{:?}", revived.body);
        assert_eq!(std::fs::read(outside.join("save.bin")).unwrap(), b"old");
    }

    #[test]
    fn a_restore_target_that_holds_a_planned_path_replaces_it() {
        let tmp = tempfile::tempdir().unwrap();
        let world = tmp.path().join("world");
        std::fs::create_dir_all(world.join("region")).unwrap();
        let mut paths = vec![world.join("region")];
        add_paths(&mut paths, &[world.clone(), world.join("region"), tmp.path().join("missing")]);
        assert_eq!(paths, vec![world]);
    }

    #[tokio::test]
    async fn running_world_changes_do_not_freeze_dynamic_backup_entries() {
        use crate::service::instance::settings::update;
        let module = NO_BACKUP.replace("schema_version = 1", "schema_version = 2");
        let toml = format!("{module}[backup]\nhook = true\n[[settings.fields]]\nname = 'slot'\ntype = 'text'\nrestart_required = true\n");
        let hook = r#"import json, os, sys
c = json.load(sys.stdin)
if sys.argv[1] == 'backup_paths':
    slot = c.get('slot', 'one')
    if slot == 'unknown':
        print(json.dumps({'success': False, 'error_code': 'backup_failed'}))
    else:
        plugins = [p for p in os.listdir(c['working_dir']) if p.endswith('.plugin')]
        print(json.dumps({'success': True, 'paths': [slot + '.dat', *plugins]}))
else:
    print(json.dumps({'success': True, 'functions': ['backup_paths']}))
"#;
        let (state, id, tmp) = server_with(&toml, Some(hook)).await;
        let dir = tmp.path().join("server");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.dat"), b"world").unwrap();
        std::fs::write(dir.join("old.plugin"), b"before").unwrap();
        state.supervisor.read().await.tracker.track(&id, std::process::id());
        let backup = || take_backup(&state, &id, BackupKind::Scheduled);
        let change = |slot: &'static str| update(&state, &id, json!({"slot": slot}));
        assert_eq!(change("unknown").await.unwrap_err().code().as_deref(), Some("backup_failed"));
        // 먼저 실행한 PATCH가 경로를 묻는 동안 별도 일정 API가 바꾼 보관 개수도 유지한다.
        let edit_schedule = async {
            assert!(InstanceLock::try_take_for_writes(&id).is_none(), "the settings save is in progress");
            let mut sup = tokio::time::timeout(std::time::Duration::from_secs(5), state.supervisor.write()).await.expect("backup_paths holds the daemon lock");
            let mut current = sup.instance_store.get(&id).unwrap().clone();
            current.backup_keep = Some(33);
            sup.instance_store.update(&id, current).unwrap();
        };
        let (changed, ()) = tokio::join!(biased; change("two"), edit_schedule);
        changed.unwrap();
        assert_eq!(state.supervisor.read().await.instance_store.get(&id).unwrap().backup_keep, Some(33));
        assert_eq!(backup().await.unwrap_err().code().as_deref(), Some("server_running"));
        std::fs::remove_file(dir.join("old.plugin")).unwrap();
        std::fs::write(dir.join("new.plugin"), b"after").unwrap();
        change("one").await.unwrap();
        let saved = backup().await.unwrap().unwrap();
        let paths = backup::backed_up_paths(&backups_dir(&state, &id).await.unwrap(), &saved.name).unwrap();
        assert!(paths.contains(&dir.join("one.dat")));
        assert!(paths.contains(&dir.join("new.plugin")));
    }

    #[tokio::test]
    async fn shared_external_world_blocks_only_writes_to_that_world() {
        let module = NO_BACKUP.replace("schema_version = 1", "schema_version = 2");
        let toml = format!(
            "{module}
[backup]
paths = ['{{storage}}/{{slot}}.dat', 'settings.ini']
[[settings.fields]]
name = 'storage'
type = 'file'
restart_required = true
[[settings.fields]]
name = 'slot'
type = 'text'
restart_required = true
[extensions.saba-core]
data_roots = ['{{storage}}']
"
        );
        let (state, id, tmp) = server_with(&toml, Some("print('{\"success\":true}')")).await;
        let outside = tmp.path().join("shared");
        let world = outside.join("one.dat");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(&world, b"old").unwrap();
        let other_id = {
            let mut sup = state.supervisor.write().await;
            let mut own = sup.instance_store.get(&id).unwrap().clone();
            own.module_settings.insert("storage".into(), json!(outside));
            own.module_settings.insert("slot".into(), json!("one"));
            own.user_settings.insert("storage".into());
            let mut other = crate::instance::ServerInstance::new("other", "plain");
            other.working_dir = Some(tmp.path().join("different").to_string_lossy().into_owned());
            other.module_settings = own.module_settings.clone();
            other.imported_settings.insert("storage".into());
            let other_id = other.id.clone();
            sup.instance_store.update(&id, own).unwrap();
            sup.instance_store.add(other).unwrap();
            other_id
        };
        let name = take_backup(&state, &id, BackupKind::Manual)
            .await
            .unwrap()
            .unwrap()
            .name;
        std::fs::write(&world, b"live").unwrap();
        let restore_world = || restore(&state, &id, name.clone());
        let busy = InstanceLock::take(&other_id).unwrap();
        assert_eq!(
            restore_world().await.unwrap_err().code().as_deref(),
            Some("instance_busy")
        );
        drop(busy);
        state
            .supervisor
            .read()
            .await
            .tracker
            .track(&other_id, std::process::id());
        assert_eq!(
            restore_world().await.unwrap_err().code().as_deref(),
            Some("server_running")
        );
        let reset = || crate::ipc::handlers::managed::reset_server_handler(
            Path(id.clone()),
            State(state.clone()),
            Default::default(),
        );
        assert_eq!(code(reset().await).await, "server_running");
        assert_eq!(std::fs::read(&world).unwrap(), b"live");

        // 재시작 전까지는 처음 켰던 파일에 계속 쓴다. 다음 실행의 이름과 폴더를 차례로 바꿔도 지킨다.
        use crate::service::instance::settings::update;
        update(&state, &other_id, json!({"slot": "two"})).await.unwrap();
        assert_eq!(restore_world().await.unwrap_err().code().as_deref(), Some("server_running"));
        // 같은 프로세스가 자동 감지로 다시 잡히면 추적을 시작한 시각만 달라진다.
        state.supervisor.read().await.tracker.track_since(&other_id, std::process::id(), crate::utils::now_secs() + 1);
        assert_eq!(code(reset().await).await, "server_running");
        std::fs::write(outside.join("two.dat"), b"unrelated").unwrap();
        let backup_other = || take_backup(&state, &other_id, BackupKind::Manual);
        assert_eq!(backup_other().await.unwrap_err().code().as_deref(), Some("server_running"));
        update(&state, &other_id, json!({"storage": tmp.path().join("moved")})).await.unwrap();
        assert_eq!(backup_other().await.unwrap_err().code().as_deref(), Some("server_running"));
        assert_eq!(code(reset().await).await, "server_running");
        assert_eq!(restore_world().await.unwrap_err().code().as_deref(), Some("server_running"));
        assert_eq!(std::fs::read(&world).unwrap(), b"live");

        // 새 서버가 처음부터 다른 월드로 떴으면 예전 서버의 파일은 막지 않는다.
        state.supervisor.read().await.tracker.untrack(&other_id);
        update(&state, &other_id, json!({"storage": outside})).await.unwrap();
        state.supervisor.read().await.tracker.track(&other_id, 4_000_001);
        restore_world().await.unwrap();
        assert_eq!(std::fs::read(&world).unwrap(), b"old");
        assert_eq!(std::fs::read(outside.join("two.dat")).unwrap(), b"unrelated");

        // 다음 실행의 경로도 설정을 저장하는 순간부터 보호한다.
        update(&state, &other_id, json!({"slot": "one"})).await.unwrap();
        assert_eq!(restore_world().await.unwrap_err().code().as_deref(), Some("server_running"));
        assert_eq!(backup_other().await.unwrap_err().code().as_deref(), Some("server_running"));
        update(&state, &other_id, json!({"slot": "two"})).await.unwrap();
        assert!(backup_other().await.unwrap().is_some());
        restore_world().await.unwrap();
    }

    #[tokio::test]
    async fn restore_and_reset_guard_legacy_overlapping_server_folders() {
        let (state, id, tmp) = server_with(NO_BACKUP, None).await;
        let mut other = crate::instance::ServerInstance::new("other", "plain");
        other.working_dir = Some(tmp.path().join("server").join("world").to_string_lossy().into_owned());
        let other_id = other.id.clone();
        state.supervisor.write().await.instance_store.add(other).unwrap();

        let reset = || {
            let (state, id) = (state.clone(), id.clone());
            async move {
                code(
                    crate::ipc::handlers::managed::reset_server_handler(
                        Path(id),
                        State(state),
                        Default::default(),
                    )
                    .await
                    .into_response(),
                )
                .await
            }
        };
        let restore_error = || async {
            restore(&state, &id, "missing.zip".into())
                .await
                .unwrap_err()
                .code()
                .unwrap()
        };
        let busy = InstanceLock::take(&other_id).unwrap();
        assert_eq!(restore_error().await, "instance_busy");
        assert_eq!(reset().await, "instance_busy");
        // 실행 파일만 지정한 두 서버도 그 파일의 부모 폴더를 함께 쓰는 동안 보호한다.
        {
            let mut sup = state.supervisor.write().await;
            for which in [&id, &other_id] {
                let mut instance = sup.instance_store.get(which).unwrap().clone();
                let dir = PathBuf::from(instance.working_dir.take().unwrap());
                instance.executable_path = Some(dir.join("launch.exe").to_string_lossy().into_owned());
                sup.instance_store.update(which, instance).unwrap();
            }
        }
        assert_eq!(restore_error().await, "instance_busy");
        assert_eq!(reset().await, "instance_busy");
        drop(busy);
        // 같은 서버 폴더를 다른 경로로 등록한 경우에도, 아직 없는 하위 폴더까지 보호한다.
        let server = tmp.path().join("server");
        std::fs::create_dir_all(&server).unwrap();
        let alias = tmp.path().join("alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&server, &alias).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&alias)
            .arg(&server)
            .output()
            .unwrap()
            .status
            .success());
        {
            let mut sup = state.supervisor.write().await;
            let mut other = sup.instance_store.get(&other_id).unwrap().clone();
            other.working_dir = Some(alias.join("world").to_string_lossy().into_owned());
            sup.instance_store.update(&other_id, other).unwrap();
        }
        state
            .supervisor
            .read()
            .await
            .tracker
            .track(&other_id, std::process::id());
        assert_eq!(restore_error().await, "server_running");
        assert_eq!(reset().await, "server_running");
        state.supervisor.read().await.tracker.untrack(&other_id);
        assert_eq!(
            restore_error().await,
            "restore_failed",
            "꺼진 뒤에는 백업 파일을 검사한다"
        );
        assert!(InstanceLock::take(&other_id).is_some());
    }

    #[tokio::test]
    async fn version_install_and_reset_wait_for_other_work_and_refuse_a_running_server() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        let dir = state.supervisor.read().await.instance_store.get(&id).unwrap().working_dir.clone().unwrap();
        let install = || {
            let state = state.clone();
            let dir = dir.clone();
            async move {
                let body = json!({ "version": "1.0", "install_dir": dir });
                code(crate::ipc::handlers::managed::install_server_handler(Path("plain".into()), State(state), Json(body)).await.into_response()).await
            }
        };
        let reset = || {
            let (state, id) = (state.clone(), id.clone());
            async move {
                code(
                    crate::ipc::handlers::managed::reset_server_handler(Path(id), State(state), Default::default())
                        .await
                        .into_response(),
                )
                .await
            }
        };

        let guard = InstanceLock::take(&id).expect("free");
        assert_eq!(install().await, "instance_busy");
        assert_eq!(reset().await, "instance_busy");
        drop(guard);

        state.supervisor.read().await.tracker.track(&id, std::process::id());
        assert_eq!(install().await, "server_running");
        assert_eq!(reset().await, "server_running");
        assert!(InstanceLock::take(&id).is_some(), "refused calls must not keep the lock");
    }

    /// 원격(디스코드·챗봇)은 백업을 지우지 못한다: 복원을 거듭해도 앞서 남긴 복원 전 안전 백업이 보관 수만큼 밀려 지워지지 않는다.
    /// 이 PC에서 한 작업은 그대로 보관 수만큼 정리한다
    #[tokio::test]
    async fn remote_restores_do_not_push_out_earlier_safety_backups() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).unwrap().clone();
            inst.backup_keep = Some(1);
            sup.instance_store.update(&id, inst).unwrap();
        }
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"old").unwrap();
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let old = backup::create(&dir, BackupKind::Manual, std::slice::from_ref(&world)).unwrap().name;
        let restore = |origin: crate::audit::Origin| {
            let (state, id, old) = (state.clone(), id.clone(), old.clone());
            crate::audit::with_origin(origin, async move {
                let done = crate::ipc::internal::into_internal(restore_backup(Path((id, old)), State(state)).await).await;
                assert_eq!(done.body["success"], true, "{:?}", done.body);
            })
        };
        let safety = || backup::list(&dir).into_iter().filter(|b| b.kind == BackupKind::PreRestore).count();
        for _ in 0..3 {
            restore(crate::audit::Origin::new("discord")).await;
        }
        assert_eq!(safety(), 3, "remote restores must keep every safety backup");
        restore(crate::audit::Origin::new("gui")).await;
        assert_eq!(safety(), 1, "a restore on this PC still keeps only backup_keep");
    }

    /// 원격은 백업을 지우지 못하므로 원격이 쌓는 백업에는 종류마다 상한이 있다: 넘으면 409 `backup_limit`로 거절하고
    /// 이 PC에서는 그대로 만든다
    #[tokio::test]
    async fn remote_backups_stop_at_a_cap_because_remote_cannot_delete_them() {
        let toml = format!("{NO_BACKUP}\n[backup]\npaths = [\"world\"]\n");
        let (state, id, tmp) = server_with(&toml, None).await;
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"x").unwrap();
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        for _ in 0..REMOTE_BACKUP_CAP {
            backup::create(&dir, BackupKind::Manual, std::slice::from_ref(&world)).unwrap();
        }
        let create = |origin: crate::audit::Origin| {
            let (state, id) = (state.clone(), id.clone());
            crate::audit::with_origin(origin, async move { create_backup(Path(id), State(state), LooseJson(None)).await })
        };
        let refused = create(crate::audit::Origin::new("discord")).await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(code(refused).await, "backup_limit");
        let local = create(crate::audit::Origin::new("gui")).await;
        assert_eq!(local.status(), StatusCode::OK, "this PC can still back up");
    }

    /// 켜진 서버로 백업하는 시험용 모듈: 콘솔 명령 세 개와 `[backup]`. `save_done`이 있으면 저장 완료 줄로 선언한다
    pub(crate) fn live_module(save_done: Option<&str>) -> String {
        let done = format!("save_done_pattern = '{}'\n", save_done.unwrap_or("^ok save-all$"));
        format!(
            "{NO_BACKUP}\n[protocols]\nsupported = [\"stdin\"]\n\n[commands]\nfailure_patterns = ['(?m)^Unknown command']\n\n\
             [[commands.fields]]\nname = \"save-all\"\nmethod = \"console\"\nconsole_template = \"save-all\"\n\n\
             [[commands.fields]]\nname = \"save-off\"\nmethod = \"console\"\nconsole_template = \"save-off\"\n\n\
             [[commands.fields]]\nname = \"save-on\"\nmethod = \"console\"\nconsole_template = \"save-on\"\n\n\
             [backup]\npaths = [\"world\"]\npause_command = \"save-off\"\nsave_command = \"save-all\"\nresume_command = \"save-on\"\n{done}"
        )
    }

    /// `script`(sh)를 서버로 띄워 managed로 둔다. 받은 줄은 `commands.log`에 남는다
    #[cfg(unix)]
    pub(crate) async fn run_fake_server(state: &IPCServer, id: &str, tmp: &tempfile::TempDir, script: &str) {
        let work = tmp.path().join("server");
        std::fs::create_dir_all(work.join("world")).unwrap();
        std::fs::write(work.join("world/level.dat"), b"old").unwrap();
        let body = format!("while read l; do echo \"$l\" >> commands.log; case \"$l\" in {script} *) echo \"ok $l\";; esac; done");
        let proc = crate::supervisor::managed_process::ManagedProcess::spawn("sh", &["-c".into(), body], work.to_str().unwrap(), Vec::new(), None, None)
            .await
            .unwrap();
        state.supervisor.read().await.managed_store.insert(id, proc).await;
    }

    #[cfg(unix)]
    fn backed_up_level(state_dir: &FsPath, name: &str, work: &FsPath) -> String {
        std::fs::write(work.join("world/level.dat"), b"after").unwrap();
        backup::restore(state_dir, name, None).unwrap();
        std::fs::read_to_string(work.join("world/level.dat")).unwrap()
    }

    /// 백업 한 번은 작업 기록에 한 줄이다: 안에서 보내는 저장 명령(save-off·save-all·save-on)은 따로 남기지 않는다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_is_one_audit_record() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "").await;
        let resp = create_backup(Path(id.clone()), State(state.clone()), LooseJson(None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let entries = crate::audit::log().recent(10, Some(&id));
        let actions: Vec<&str> = entries.iter().filter_map(|e| e["action"].as_str()).collect();
        assert_eq!(actions, ["backup"], "{entries:?}");
        assert_eq!(entries[0]["ok"], true);
    }

    /// 실패한 백업·복원은 이유 코드(`code`)와 함께 한 줄 남는다: 화면이 숫자 대신 이유를 번역해 보인다
    #[tokio::test]
    async fn failed_backups_and_restores_are_recorded_with_their_reason() {
        let (state, id, _tmp) = server_with(NO_BACKUP, None).await;
        let resp = create_backup(Path(id.clone()), State(state.clone()), LooseJson(None)).await;
        assert!(!resp.status().is_success());
        let resp = restore_backup(Path((id.clone(), "missing".into())), State(state.clone())).await;
        assert!(!resp.status().is_success());
        let entries = crate::audit::log().recent(10, Some(&id));
        let restore = &entries[0];
        assert_eq!(
            (restore["action"].as_str(), restore["ok"].as_bool()),
            (Some("restore"), Some(false)),
            "{entries:?}"
        );
        assert!(restore["code"].as_str().is_some_and(|c| !c.is_empty()), "{restore}");
        let backup = &entries[1];
        assert_eq!(
            (backup["action"].as_str(), backup["code"].as_str()),
            (Some("backup"), Some("backup_unsupported")),
            "{entries:?}"
        );
    }

    pub(crate) async fn rcon_backup_server(
        module: &str,
    ) -> (IPCServer, String, tempfile::TempDir, crate::protocol::rcon::Access) {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let toml = module.replace(
            "supported = [\"stdin\"]",
            &format!("supported = [\"stdin\", \"rcon\"]\nrcon_port = {port}"),
        );
        let (state, id, tmp) = server_with(&toml, None).await;
        let world = tmp.path().join("server/world");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"x").unwrap();
        let access = {
            let mut sup = state.supervisor.write().await;
            let mut inst = sup.instance_store.get(&id).cloned().unwrap();
            inst.module_settings.insert("managed_start".into(), json!(false));
            sup.instance_store.update(&id, inst.clone()).unwrap();
            sup.tracker.track(&id, std::process::id());
            sup.ensure_rcon_access(&inst).unwrap();
            crate::protocol::rcon::load(&sup.instance_store.instance_dir(&id)).unwrap()
        };
        (state, id, tmp, access)
    }

    #[tokio::test]
    async fn a_backup_does_not_accept_the_previous_commands_save_or_let_other_requests_interleave() {
        use crate::supervisor::managed_process::run_dir;
        use std::io::Write;
        use tokio::time::{timeout, Duration};
        let manifest = live_module(Some("^Saved$"));
        let (state, id, tmp) = server_with(&manifest, None).await;
        let run = run_dir(tmp.path());
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("token"), "test").unwrap();
        let log = tmp.path().join("session.log");
        // 러너와 데몬의 입력 기록이 같은 파일에 덧붙는다.
        let mut writer = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id();
        let info = saba_runner::RunnerInfo {
            runner_pid: pid,
            pid,
            port,
            log,
            started_at: saba_runner::now(),
            cwd: None,
            format: saba_runner::RUNNER_FORMAT,
        };
        saba_runner::write_json(&saba_runner::runner_file(&run), &info).unwrap();
        let proc = ManagedProcess::attach_runner(tmp.path(), None).await.unwrap();
        let (proc, meta) = {
            let sup = state.supervisor.read().await;
            sup.tracker.track(&id, pid);
            sup.managed_store.insert(&id, proc).await;
            (
                sup.managed_store.get(&id).await.unwrap(),
                sup.module_loader.get_module("plain").unwrap().metadata,
            )
        };
        let mut spec = meta.backup.clone().unwrap();
        spec.pause_command = None;
        spec.resume_command = None;
        let mut resume = None;
        let previous = proc.reply_gate.lock().await;
        let mut saving = Box::pin(save_for_backup(&state, &id, &spec, &meta, Some(&proc), &mut resume));
        assert!(timeout(Duration::from_millis(150), &mut saving).await.is_err());
        writeln!(writer, "Saved").unwrap();
        timeout(Duration::from_secs(5), async {
            while !proc.get_recent_console(3).await.iter().any(|l| l.content == "Saved") {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        drop(previous);
        // 앞선 명령의 완료 줄은 이미 버퍼에 있다. 이번 저장의 완료 줄이 나타나기 전에는 다음 명령도 대기한다.
        assert!(timeout(Duration::from_millis(2100), &mut saving).await.is_err());
        assert!(proc.reply_gate.try_lock().is_err());
        writeln!(writer, "Saved").unwrap();
        timeout(Duration::from_secs(5), saving).await.unwrap().unwrap();
        assert!(proc.reply_gate.try_lock().is_ok());
    }

    #[tokio::test]
    async fn contract_live_backup_preflights_before_pausing_or_copying() {
        let base = live_module(Some("^ran: save-all$"));
        for toml in [
            base.replace("[backup]", "[backup]\noffline_only = true"),
            base.replace(
                "[commands]",
                "[[settings.fields]]\nname = 'mode'\ntype = 'text'\ndefault = 'limited'\n[commands]",
            )
            .replace(
                "name = \"save-all\"",
                "name = 'save-all'\ndisabled_when = {field='mode',equals='limited'}",
            ),
        ] {
            let (state, id, _tmp, access) = rcon_backup_server(&toml).await;
            let seen = crate::protocol::rcon::fake_server_on(access.port, &access.password).await;
            let result = take_backup(&state, &id, BackupKind::Manual).await;
            assert!(
                seen.lock().unwrap().is_empty(),
                "an unsupported save must not toggle autosave"
            );
            assert_eq!(
                code(result.expect_err("expected a stopped-server requirement")).await,
                "backup_offline_required"
            );
        }
    }

    #[tokio::test]
    async fn contract_live_backup_leaves_an_already_paused_world_paused() {
        let toml = live_module(Some("^ran: save-all$"))
            .replace("[commands]", "[commands]\nunchanged_patterns = ['^ran: save-off$']");
        let (state, id, _tmp, access) = rcon_backup_server(&toml).await;
        let seen = crate::protocol::rcon::fake_server_on(access.port, &access.password).await;
        assert!(take_backup(&state, &id, BackupKind::Manual).await.unwrap().is_some());
        assert_eq!(seen.lock().unwrap().as_slice(), ["save-off", "save-all"]);
    }

    /// 콘솔이 없는(관리형 시작을 끈) 서버는 저장 명령이 RCON으로 간다. 서버는 저장을 마친 뒤에야 답하므로,
    /// 저장이 보통 명령의 RCON 대기(5초)보다 길어도 답을 받아 백업을 만든다
    #[tokio::test]
    async fn a_live_backup_over_rcon_outlasts_a_save_slower_than_a_plain_command() {
        let toml = format!(
            "{NO_BACKUP}\n[protocols]\nsupported = [\"stdin\"]\n\n\
             [[commands.fields]]\nname = \"save-all\"\nmethod = \"console\"\nconsole_template = \"save-all\"\n\n\
             [backup]\npaths = [\"world\"]\nsave_command = \"save-all\"\nsave_done_pattern = '^ran: save-all$'\n"
        );
        let (state, id, _tmp, access) = rcon_backup_server(&toml).await;
        let seen = crate::protocol::rcon::slow_server_on(
            access.port,
            &access.password,
            std::time::Duration::from_millis(5500),
        )
        .await;
        let made = take_backup(&state, &id, BackupKind::Manual).await;
        assert_eq!(seen.lock().unwrap().as_slice(), ["save-all"]);
        assert!(matches!(made, Ok(Some(_))), "{:?}", made.err());
    }

    #[tokio::test]
    async fn autosave_recovery_checks_the_same_run_and_module_command() {
        let (state, id, tmp, access) = rcon_backup_server(&live_module(None)).await;
        let seen =
            crate::protocol::rcon::slow_server_on(access.port, &access.password, std::time::Duration::ZERO).await;
        let mut proc = ManagedProcess::create_reattached_stub(std::process::id(), tmp.path()).await;
        proc.runner_pid = Some(proc.pid);
        let pending = autosave::record(&state, &id, &proc, "plain", "save-on")
            .await
            .unwrap()
            .unwrap();
        proc.started_at += 1; // 두 PID가 모두 재사용된 경우도 새 실행이다
        let proc = Arc::new(proc);
        state
            .supervisor
            .read()
            .await
            .managed_store
            .insert(&id, proc.clone())
            .await;
        resume_interrupted(&state).await;
        assert!(lock_freed(&id).await);
        assert!(!pending.exists());
        assert!(seen.lock().unwrap().is_empty());

        // 런처가 끝나 추적 PID가 바뀌었으면 백업 당시의 게임 PID로 비교한다.
        state.supervisor.read().await.tracker.replace_pid(&id, proc.pid + 1);
        autosave::record(&state, &id, &proc, "plain", "save-on").await.unwrap();
        state.supervisor.read().await.tracker.replace_pid(&id, proc.pid);
        resume_interrupted(&state).await;
        assert!(lock_freed(&id).await);
        assert!(seen.lock().unwrap().is_empty());

        // 기록만 바꿔서는 다른 명령을 실행할 수 없다.
        autosave::record(&state, &id, &proc, "plain", "save-off").await.unwrap();
        resume_interrupted(&state).await;
        assert!(lock_freed(&id).await);
        assert!(seen.lock().unwrap().is_empty());

        autosave::record(&state, &id, &proc, "plain", "save-on").await.unwrap();
        resume_interrupted(&state).await;
        assert!(lock_freed(&id).await);
        assert_eq!(seen.lock().unwrap().as_slice(), ["save-on"]);
        assert!(!pending.exists());
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_detached_scheduled_backup_to_resume_autosave() {
        use std::time::Duration;
        let (state, id, _tmp, access) = rcon_backup_server(&live_module(Some("^ran: save-all$"))).await;
        let seen =
            crate::protocol::rcon::slow_server_on(access.port, &access.password, Duration::from_millis(300)).await;
        let request = {
            let state = state.clone();
            tokio::spawn(async move { take_backup(&state, &id, BackupKind::Scheduled).await })
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            while seen.lock().unwrap().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        request.abort(); // 요청을 보낸 쪽이 끊겨도 자동 저장 재개까지 기다린다
        let reply = crate::ipc::handlers::client::daemon_shutdown(State(state.clone())).await;
        let response = crate::ipc::internal::into_internal(reply).await;
        assert_eq!(response.body["backup_in_progress"], true);
        state.wait_for_backups().await;
        assert_eq!(seen.lock().unwrap().as_slice(), ["save-off", "save-all", "save-on"]);
    }

    /// 저장 완료 줄(`save_done_pattern`)이 있으면 고정 대기 대신 그 줄이 나올 때까지 기다린 뒤 묶는다.
    /// 실측: Paper 1.20.4는 빈 월드에서도 save-all 답("Saving the game") 뒤 2초 지나서 "Saved the game"을 찍었다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_waits_for_the_declared_save_done_line() {
        let (state, id, tmp) = server_with(&live_module(Some("^Saved the game$")), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'Saving the game'; sleep 4; echo new > world/level.dat; echo 'Saved the game';;").await;
        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let work = tmp.path().join("server");
        assert_eq!(backed_up_level(&dir, &made, &work), "new\n", "the backup holds what the save wrote");
        assert_eq!(std::fs::read_to_string(work.join("commands.log")).unwrap(), "save-off\nsave-all\nsave-on\n");
    }

    /// 저장 명령 답 뒤에 섞인 줄이나 기다리는 동안 다른 명령이 찍은 실패 줄로 저장을 버리지 않는다: 거절은 답의 첫 줄로만 가린다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failure_line_while_waiting_for_the_save_does_not_abort_the_backup() {
        let (state, id, tmp) = server_with(&live_module(Some("^Saved the game$")), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'Saving the game'; echo 'Unknown command'; sleep 2; echo 'Unknown command'; echo new > world/level.dat; echo 'Saved the game';;").await;
        let made = take_backup(&state, &id, BackupKind::Manual).await.unwrap().unwrap().name;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert_eq!(backed_up_level(&dir, &made, &tmp.path().join("server")), "new\n");
    }

    /// 저장 명령을 서버가 거절하면(모듈의 실패 모양) 백업을 만들지 않고 실패로 알린다. 자동 저장은 되돌린다.
    /// 실측: Folia에는 save-all이 없어("Unknown or incomplete command") 저장 없이 백업이 성공으로 나왔다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_fails_when_the_server_rejects_the_save() {
        let (state, id, tmp) = server_with(&live_module(Some("^Saved the game$")), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'Unknown command';;").await;
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("rejected save");
        let body = crate::ipc::internal::into_internal(err).await.body;
        assert_eq!(body["error_code"], "backup_save_rejected");
        assert_eq!(body["command"], "save-all");
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(backup::list(&dir).is_empty(), "no backup of an unsaved world");
        let log = tmp.path().join("server/commands.log");
        assert_eq!(std::fs::read_to_string(log).unwrap(), "save-off\nsave-all\nsave-on\n", "autosave is turned back on");
    }

    /// 저장 완료 줄이 한도 안에 나오지 않으면 백업을 만들지 않는다 (`backup_save_unconfirmed`)
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_fails_when_the_save_never_finishes() {
        let (state, id, tmp) = server_with(&live_module(Some("^Saved the game$")), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'Saving the game';;").await;
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("unconfirmed save");
        assert_eq!(code(err).await, "backup_save_unconfirmed");
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(backup::list(&dir).is_empty());
        assert!(std::fs::read_to_string(tmp.path().join("server/commands.log")).unwrap().ends_with("save-on\n"));
    }

    /// 저장 완료 줄이 없는 모듈이라도 저장·자동 저장 중지 명령을 보내지 못하면 백업을 만들지 않는다 (오래된 백업도 정리하지 않는다)
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_fails_when_a_save_command_cannot_be_sent() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "save-off) exit 0;;").await;
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("a save that was not sent");
        let body = crate::ipc::internal::into_internal(err).await.body;
        assert_eq!(body["success"], false, "{body}");
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        assert!(backup::list(&dir).is_empty(), "no backup of an unsaved world");
    }

    /// 자동 저장 재개 명령을 서버가 거절하면(모듈의 실패 모양) 백업은 남아도 성공으로 알리지 않는다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_rejected_autosave_resume_is_reported() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "save-on) echo 'Unknown command';;").await;
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("autosave left off");
        let body = crate::ipc::internal::into_internal(err).await.body;
        assert_eq!(body["error_code"], "autosave_not_resumed", "{body}");
    }

    /// 켜진 서버를 묶는 사이 서버가 꺼지면(정지·재시작은 작업 잠금을 기다리지 않는다) 종료 저장과 겹쳐 읽었을 수 있다:
    /// 그 백업을 남기지 않고, 꺼진 서버에 자동 저장 되돌리기나 재시작 안내 대신 `backup_server_stopped`로 알린다.
    /// 오래된 자동 백업도 정리하지 않는다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_is_discarded_when_the_server_stops_during_it() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'ok save-all'; exit 0;;").await;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id).join("backups");
        let older = backup::create(&dir, BackupKind::Scheduled, &[tmp.path().join("server/world")]).unwrap().name;
        {
            let mut sup = state.supervisor.write().await;
            let mut instance = sup.instance_store.get(&id).unwrap().clone();
            instance.backup_keep = Some(1);
            sup.instance_store.update(&id, instance).unwrap();
        }
        let err = take_backup(&state, &id, BackupKind::Scheduled).await.err().expect("a backup of a server that stopped");
        let body = crate::ipc::internal::into_internal(err).await.body;
        assert_eq!(body["error_code"], "backup_server_stopped", "{body}");
        let names: Vec<_> = backup::list(&dir).into_iter().map(|b| b.name).collect();
        assert_eq!(names, vec![older], "only the earlier backup is left");
    }

    /// 감시 주기가 런처 PID를 진짜 서버 PID로 바꿔 달아도(같은 실행) 묶는 사이의 백업은 남긴다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_backup_is_kept_when_only_the_launcher_pid_is_replaced() {
        let (state, id, tmp) = server_with(&live_module(None), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) sleep 1; echo 'ok save-all';;").await;
        state.supervisor.read().await.tracker.track(&id, 4_000_100);
        let swap = {
            let (state, id) = (state.clone(), id.clone());
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                state.supervisor.read().await.tracker.replace_pid(&id, 4_000_101);
            })
        };
        let made = take_backup(&state, &id, BackupKind::Manual).await;
        swap.await.unwrap();
        assert!(made.is_ok(), "the same run of the server");
    }

    /// 백업이 실패하고 자동 저장 되돌리기도 실패하면 둘 다 알린다 (서버가 자동 저장이 꺼진 채 돈다).
    /// 시험 서버는 저장 명령도 되돌리기 명령도 거절한다 (꺼진 서버에는 되돌리기를 보내지 않는다)
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_backup_also_reports_autosave_left_off() {
        let (state, id, tmp) = server_with(&live_module(Some("^Saved the game$")), None).await;
        run_fake_server(&state, &id, &tmp, "save-all) echo 'Unknown command';; save-on) echo 'Unknown command';;").await;
        let err = take_backup(&state, &id, BackupKind::Manual).await.err().expect("rejected save");
        let body = crate::ipc::internal::into_internal(err).await.body;
        assert_eq!(body["error_code"], "backup_failed_autosave_off", "{body}");
        assert_eq!(body["cause"], "backup_save_rejected", "{body}");
        assert_eq!(body["command"], "save-on", "{body}");
    }

    /// 원격 백업 상한 검사는 목록을 읽지 못하면 세지 못한 채 통과시키지 않고 오류로 거절한다
    #[tokio::test]
    async fn the_remote_cap_check_fails_closed_when_the_backups_cannot_be_listed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!remote_cap_reached(&tmp.path().join("missing"), BackupKind::Manual).await.unwrap(), "no folder yet means no backups");
        let file = tmp.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        let refused = remote_cap_reached(&file, BackupKind::Manual).await.err().expect("an unreadable folder is an error");
        assert_eq!(refused.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
