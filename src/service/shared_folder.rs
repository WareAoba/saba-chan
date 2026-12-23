//! 같은 서버 폴더를 쓰는 인스턴스들: 한쪽이 파일을 바꾸는 동안 다른 쪽의 작업·실행을 가른다

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::Failure;
use crate::instance::lock::InstanceLock;
use crate::ipc::IPCServer;
use crate::module_paths::Boundary;
use crate::supervisor::Supervisor;

mod running;
pub(super) use running::{check_running_backup, remember_running_paths};

/// 켜져 있는 서버의 파일을 바꾸는 작업을 거절하는 409
pub(crate) fn server_running() -> Failure {
    Failure::running(json!({ "success": false, "error": "Stop the server first", "error_code": "server_running" }))
}

/// `dir`과 겹치는 폴더(working_dir 또는 인스턴스 폴더, 그 안이나 바깥)를 쓰는 인스턴스 (`except`는 뺀다)
async fn other_instances_using(state: &IPCServer, dir: &str, except: Option<&str>) -> Vec<String> {
    let supervisor = state.supervisor.read().await;
    let store = &supervisor.instance_store;
    store
        .folder_users(&[Path::new(dir)], except)
        .map(|i| i.id.clone())
        .collect()
}

/// `hold_other_instances_using`이 지금 거절할지를 잠금을 잡지 않고 본다: 그 인스턴스 중 작업 중이거나 켜진 것이 있다
pub(crate) async fn other_instances_busy(state: &IPCServer, dir: &str, except: Option<&str>) -> bool {
    for id in other_instances_using(state, dir, except).await {
        if InstanceLock::held(&id) || crate::service::backup::is_running(state, &id).await {
            return true;
        }
    }
    false
}

/// `dir`과 겹치는 폴더(working_dir 또는 인스턴스 폴더, 그 안이나 바깥)를 쓰는 인스턴스의 작업 잠금을 모두 잡는다.
/// `except`(이미 잠금을 쥔 인스턴스)는 건너뛴다. 다른 작업 중이면 409 `instance_busy`, 켜져 있으면 409 `server_running`
pub(crate) async fn hold_other_instances_using(
    state: &IPCServer,
    dir: &str,
    except: Option<&str>,
) -> Result<Vec<InstanceLock>, Failure> {
    hold_stopped(state, other_instances_using(state, dir, except).await).await
}

/// 이전에 등록한 서버는 작업 폴더나 인스턴스 폴더가 겹칠 수 있다. 복원·초기화가 끝날 때까지 양쪽을 보호한다.
pub(crate) async fn hold_overlapping(state: &IPCServer, id: &str) -> Result<Vec<InstanceLock>, Failure> {
    let others = {
        let supervisor = state.supervisor.read().await;
        let store = &supervisor.instance_store;
        let instance = store.get(id).ok_or_else(|| Failure::instance_not_found(id))?;
        let home = store.instance_dir(id);
        let mut folders = vec![home.as_path()];
        if let Some(work) = instance.working_dir.as_deref().filter(|s| !s.is_empty()) {
            folders.push(Path::new(work));
        }
        store.folder_users(&folders, Some(id)).map(|i| i.id.clone()).collect()
    };
    hold_stopped(state, others).await
}

async fn hold_stopped(state: &IPCServer, others: Vec<String>) -> Result<Vec<InstanceLock>, Failure> {
    let mut guards = Vec::new();
    for id in others {
        let Some(guard) = InstanceLock::take_for_writes(&id).await else {
            return Err(Failure::busy());
        };
        guards.push(guard);
        if crate::service::backup::is_running(state, &id).await {
            return Err(server_running());
        }
    }
    Ok(guards)
}

fn data_peers<'a>(
    sup: &'a Supervisor,
    except: Option<&'a str>,
    held: &'a [InstanceLock],
) -> impl Iterator<Item = (&'a str, Boundary, bool)> {
    let store = &sup.instance_store;
    store
        .list()
        .iter()
        .filter(move |other| Some(other.id.as_str()) != except && !held.iter().any(|guard| guard.is_for(&other.id)))
        .map(move |other| {
            let module = sup.module_loader.get_module(&other.module_name).ok();
            let meta = module.as_ref().map(|m| m.metadata.as_ref());
            let boundary = Boundary::for_instance(other, &store.instance_dir(&other.id), meta);
            (other.id.as_str(), boundary, meta.is_some_and(|m| m.backup.is_some()))
        })
}

/// 데이터 폴더까지 같은 서버라도 실제로 쓰는 파일은 다를 수 있다. 경계가 겹치는 서버만
/// 모듈에 경로를 묻고, 백업에 담는 파일·폴더가 이번 작업에 닿는 서버만 잠근다.
pub(crate) async fn hold_data_users(
    state: &IPCServer,
    except: Option<&str>,
    targets: &[PathBuf],
    held: &[InstanceLock],
) -> Result<Vec<InstanceLock>, Failure> {
    let candidates = {
        let sup = state.supervisor.read().await;
        data_peers(&sup, except, held)
            .filter(|(_, boundary, _)| boundary.overlaps(targets))
            .map(|(other, _, has_backup)| (other.to_owned(), has_backup))
            .collect::<Vec<_>>()
    };
    let overlaps = |path: &PathBuf| targets.iter().any(|target| saba_chan_updater_lib::paths_overlap(path, target));
    let mut users = Vec::new();
    for (other, has_backup) in candidates {
        if !has_backup || super::backup::checked_targets(state, &other).await?.iter().any(overlaps) {
            users.push(other);
        }
    }
    if running::targets(state, except).await?.iter().any(overlaps) {
        return Err(server_running());
    }
    hold_stopped(state, users).await
}

/// 초기화 범위를 골랐으면 모듈의 미리 보기에서 그 범위만 본다. 미리 보기가 없는 모듈은
/// 백업 대상에 월드 경로를 선언한다. 다른 서버와 경계가 겹치지 않으면 추가 호출하지 않는다.
pub(crate) async fn hold_reset_users(
    state: &IPCServer,
    id: &str,
    scope: Option<&Value>,
) -> Result<Vec<InstanceLock>, Failure> {
    let mut guards = hold_overlapping(state, id).await?;
    let (boundary, shared) = {
        let sup = state.supervisor.read().await;
        let store = &sup.instance_store;
        let instance = store.get(id).ok_or_else(|| Failure::instance_not_found(id))?;
        let module = sup.module_loader.get_module(&instance.module_name).ok();
        let own = Boundary::for_instance(
            instance,
            &store.instance_dir(id),
            module.as_ref().map(|m| m.metadata.as_ref()),
        );
        let shared = data_peers(&sup, Some(id), &guards).any(|(_, peer, _)| own.may_share_files(&peer));
        (own, shared)
    };
    if !shared && !boundary.overlaps(&running::targets(state, Some(id)).await?) {
        return Ok(guards);
    }
    let selected = if let Some(scope) = scope
        && let Ok(preview) = Supervisor::manage_properties(&state.supervisor, id, "reset_preview", None).await
        && let Some(scopes) = preview["scopes"].as_array()
        && let Some(items) = scopes
            .iter()
            .find(|s| s["id"] == *scope)
            .and_then(|s| s["items"].as_array())
    {
        items
            .iter()
            .flat_map(|item| item["paths"].as_array().into_iter().flatten())
            .map(|p| p.as_str().and_then(|s| boundary.resolve(Path::new(s))))
            .collect::<Option<Vec<_>>>()
    } else {
        None
    };
    let targets = match selected {
        Some(paths) => paths,
        None => super::backup::checked_targets(state, id).await?,
    };
    guards.extend(hold_data_users(state, Some(id), &targets, &guards).await?);
    Ok(guards)
}
