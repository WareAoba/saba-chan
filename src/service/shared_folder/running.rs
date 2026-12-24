//! 켜 둔 채 설정을 바꾸면 다음에 쓸 경로와 지금 쓰는 경로가 달라진다.
//! 설정 변경으로 빠지는 경로만 보호한다. 데몬 재시작 후에도 같은 실행에서만 읽는다.

use super::{Failure, IPCServer, Supervisor};
use crate::service::backup;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const RECORD: &str = "running-paths.json";

#[derive(Serialize, Deserialize)]
struct Run {
    pid: u32,
    runner_pid: Option<u32>,
    started_at: u64,
}

impl Run {
    async fn current(sup: &Supervisor, id: &str) -> Option<Self> {
        let managed = sup.managed_store.get(id).await.filter(|p| p.is_running());
        let pid = sup.tracker.get_pid(id).or_else(|| managed.as_ref().map(|p| p.pid))?;
        let runner_pid = managed.as_ref().and_then(|p| p.runner_pid);
        let started_at = managed
            .as_ref()
            .map(|p| p.started_at)
            .or_else(|| sup.tracker.get_start_time(id))?;
        Some(Self {
            pid,
            runner_pid,
            started_at,
        })
    }

    fn matches(&self, now: &Self) -> bool {
        // 런처에서 게임으로 추적 PID가 바뀌어도 러너의 실행은 같다.
        if let (Some(before), Some(after)) = (self.runner_pid, now.runner_pid) {
            return before == after && self.started_at == now.started_at;
        }
        // 외부 서버는 다시 감지하면 추적을 시작한 시각만 달라진다.
        self.pid == now.pid
            && (self.started_at == now.started_at
                || crate::supervisor::process::is_same_process(self.pid, self.started_at))
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    run: Run,
    targets: BTreeSet<PathBuf>,
    // 다음 실행에만 추가한 경로를 다시 바꿔도 현재 실행의 경로로 잘못 넣지 않는다.
    pending: BTreeSet<PathBuf>,
}

fn read(path: &Path, run: &Run) -> anyhow::Result<Option<Record>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let record: Record = serde_json::from_slice(&bytes)?;
    Ok(record.run.matches(run).then_some(record))
}

async fn disk<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
        .map_err(|e| {
            tracing::warn!("Cannot verify the running server's data paths: {e}");
            Failure::coded(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "save_failed",
                "Cannot verify the running server's data paths",
            )
        })
}

/// 설정 파일 잠금을 잡고, 새 설정이 보이기 전에 기록을 끝낸다. 설정값 자체는 보관하지 않는다.
pub(in crate::service) async fn remember_running_paths(
    state: &IPCServer,
    updated: &crate::instance::ServerInstance,
) -> Result<(), Failure> {
    let id = &updated.id;
    let (path, run, current) = {
        let sup = state.supervisor.read().await;
        let Some(run) = Run::current(&sup, id).await else {
            return Ok(());
        };
        let current = sup
            .instance_store
            .get(id)
            .cloned()
            .ok_or_else(|| Failure::instance_not_found(id))?;
        (sup.instance_store.state_dir(id).join(RECORD), run, current)
    };
    // 같은 시점의 변경 전·후를 비교한다. 모듈이 그때그때 열거하는 플러그인 목록은 고정하지 않는다.
    let before: BTreeSet<_> = backup::settings_targets(state, &current).await?.into_iter().collect();
    let after: BTreeSet<_> = backup::settings_targets(state, updated).await?.into_iter().collect();
    if before == after {
        return Ok(());
    }
    disk(move || {
        let mut record = read(&path, &run)?.unwrap_or_else(|| Record {
            run,
            targets: BTreeSet::new(),
            pending: BTreeSet::new(),
        });
        for old in before.difference(&after) {
            if !record.pending.contains(old) {
                record.targets.insert(old.clone());
            }
        }
        record.pending.retain(|p| after.contains(p) || before.contains(p));
        for new in after.difference(&before) {
            if !record.targets.contains(new) {
                record.pending.insert(new.clone());
            }
        }
        let bytes = serde_json::to_vec(&record)?;
        saba_atomic_file::write(&path, &bytes, saba_atomic_file::Mode::Plain)?;
        Ok(())
    })
    .await
}

/// 기록은 누락을 판정할 때만 쓴다. 읽을 파일은 지금 모듈이 허용한 경로에서만 고른다.
pub(in crate::service) async fn check_running_backup(
    state: &IPCServer,
    id: &str,
    targets: &[PathBuf],
) -> Result<(), Failure> {
    let (path, run) = {
        let sup = state.supervisor.read().await;
        let Some(run) = Run::current(&sup, id).await else {
            return Ok(());
        };
        (sup.instance_store.state_dir(id).join(RECORD), run)
    };
    if let Some(record) = disk(move || read(&path, &run)).await?
        && record
            .targets
            .iter()
            .any(|old| !targets.iter().any(|p| saba_chan_updater_lib::same_path(p, old)))
    {
        return Err(super::server_running());
    }
    Ok(())
}

/// 새 설정 경로를 먼저 확인한 뒤 호출한다. 그사이 설정이 바뀌었어도 앞선 기록을 놓치지 않는다.
pub(super) async fn targets(state: &IPCServer, except: Option<&str>) -> Result<Vec<PathBuf>, Failure> {
    let mut running = Vec::new();
    {
        let sup = state.supervisor.read().await;
        for other in sup.instance_store.list() {
            if Some(other.id.as_str()) != except
                && let Some(run) = Run::current(&sup, &other.id).await
            {
                running.push((sup.instance_store.state_dir(&other.id).join(RECORD), run));
            }
        }
    }
    if running.is_empty() {
        return Ok(Vec::new());
    }
    disk(move || {
        let mut paths = Vec::new();
        for (path, run) in running {
            if let Some(record) = read(&path, &run)? {
                paths.extend(record.targets);
            }
        }
        Ok(paths)
    })
    .await
}
