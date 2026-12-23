//! 러너가 서버를 살려 둔 채 데몬만 종료된 경우 자동 저장 재개.

use super::{Failure, IPCServer, InstanceLock, ManagedProcess, Purpose};
use crate::supervisor::Supervisor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PENDING: &str = "backup-autosave.json";

fn recovery_path(sup: &Supervisor, id: &str) -> PathBuf {
    sup.instance_store.state_dir(id).join(PENDING)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PausedRun {
    runner_pid: u32,
    server_pid: u32,
    started_at: u64,
    module: String,
    resume_command: String,
}

/// 자동 저장을 끄기 전에 기록한다. 같은 실행을 확인할 수 있는 러너에만 기록을 남긴다.
pub(super) async fn record(
    state: &IPCServer,
    id: &str,
    proc: &ManagedProcess,
    module: &str,
    command: &str,
) -> Result<Option<PathBuf>, Failure> {
    let Some(runner_pid) = proc.runner_pid else {
        return Ok(None);
    };
    let (path, server_pid) = {
        let sup = state.supervisor.read().await;
        // 런처가 먼저 끝나면 ManagedProcess에는 런처 PID가 남고 추적 PID만 실제 서버로 바뀐다.
        (recovery_path(&sup, id), sup.tracker.get_pid(id).unwrap_or(proc.pid))
    };
    let pending = PausedRun {
        runner_pid,
        server_pid,
        started_at: proc.started_at,
        module: module.to_string(),
        resume_command: command.to_string(),
    };
    tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        saba_atomic_file::write(&path, &serde_json::to_vec(&pending)?, saba_atomic_file::Mode::Plain)?;
        Ok(Some(path))
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r)
    .map_err(|e| {
        let (status, body) = super::backup_error(&e);
        Failure::new(status, body)
    })
}

pub(super) async fn clear(path: &Path) {
    if let Err(e) = tokio::fs::remove_file(path).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("Could not clear autosave recovery record '{}': {}", path.display(), e);
    }
}

pub(super) async fn current_run(sup: &Supervisor, id: &str, proc: &Arc<ManagedProcess>) -> bool {
    proc.is_running()
        && sup
            .managed_store
            .get(id)
            .await
            .is_some_and(|now| Arc::ptr_eq(&now, proc))
}

pub(super) async fn resume(state: &IPCServer, id: &str, cmd: &str, failures: &[String]) -> bool {
    let resumed = super::save_reply(state, id, cmd, None).await.is_some_and(|reply| {
        let first = reply.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        super::rejected(first, failures).is_none()
    });
    if !resumed {
        tracing::warn!(
            "Command '{}' failed after backing up '{}'; the server may not save automatically until it restarts",
            cmd,
            id
        );
    }
    resumed
}

/// 러너에 다시 연결한 뒤 저장된 명령은 비교에만 쓰고 현재 모듈이 선언한 명령만 보낸다.
pub(crate) async fn resume_interrupted(state: &IPCServer) {
    let processes = state.supervisor.read().await.managed_store.snapshot().await;
    for (id, proc) in processes {
        if proc.runner_pid.is_none() || !proc.is_running() {
            continue;
        }
        let path = recovery_path(&*state.supervisor.read().await, &id);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                tracing::warn!("Cannot read autosave recovery record for '{}': {}", id, e);
                continue;
            }
        };
        let Ok(pending) = serde_json::from_slice::<PausedRun>(&bytes) else {
            tracing::warn!("Invalid autosave recovery record for '{}'", id);
            continue;
        };
        let Some(guard) = InstanceLock::take(&id).map(|g| g.purpose(Purpose::Backup)) else {
            continue;
        };
        if Some(pending.runner_pid) != proc.runner_pid
            || pending.server_pid != proc.pid
            || pending.started_at != proc.started_at
        {
            clear(&path).await;
            continue;
        }
        let sup = state.supervisor.read().await;
        let Some(instance) = sup.instance_store.get(&id) else {
            continue;
        };
        let Ok(module) = sup.module_loader.get_module(&instance.module_name) else {
            continue;
        };
        let Some(cmd) = module
            .metadata
            .backup
            .as_ref()
            .and_then(|b| b.resume_command.clone())
            .filter(|cmd| instance.module_name == pending.module && *cmd == pending.resume_command)
        else {
            tracing::warn!("Autosave recovery command for '{}' has changed", id);
            continue;
        };
        drop(sup);
        let Ok(active) = super::begin_backup(state) else { return };
        let state = state.clone();
        tokio::spawn(async move {
            let (_guard, _active) = (guard, active);
            if !current_run(&*state.supervisor.read().await, &id, &proc).await {
                return;
            }
            let failures = module
                .metadata
                .commands
                .as_ref()
                .map(|c| c.failure_patterns.as_slice())
                .unwrap_or_default();
            if resume(&state, &id, &cmd, failures).await {
                clear(&path).await;
            }
        });
    }
}
