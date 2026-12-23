//! 인스턴스 설정: 게임 설정 파일과 저장된 설정을 맞춘다

use super::{Failure, Outcome};
use crate::ipc::IPCServer;
use crate::supervisor::Supervisor;
use axum::http::StatusCode;

/// 게임 설정 파일을 모듈 `import_settings`로 읽어 `module_settings`와 인스턴스 포트를 맞춘다.
/// 호출자가 설정 파일 잠금(`InstanceLock::files`나 `take_for_writes`)을 쥐고 있어야 한다. 모듈의 답을 그대로 돌려준다. `success`가 아니거나 설정이 비어 있으면 아무것도 바꾸지 않는다
pub(crate) async fn refresh_from_files(state: &IPCServer, id: &str) -> Outcome {
    let result = Supervisor::manage_properties(&state.supervisor, id, "import", None)
        .await
        .map_err(|e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(&e)))?;
    let ok = result.get("success").and_then(|v| v.as_bool()) == Some(true);
    let settings = result
        .get("settings")
        .and_then(|v| v.as_object())
        .filter(|s| !s.is_empty());
    let (true, Some(settings)) = (ok, settings) else {
        return Ok(result);
    };
    let mut supervisor = state.supervisor.write().await;
    let current = supervisor
        .instance_store
        .get(id)
        .ok_or_else(|| Failure::instance_not_found(id))?;
    let module = supervisor.module_loader.get_module(&current.module_name).ok();
    let types = module.as_ref().map(|m| m.metadata.setting_types()).unwrap_or_default();
    let mut updated = current.clone();
    updated.apply_imported_settings(settings, &types);
    if updated.module_settings == current.module_settings && updated.port == current.port {
        return Ok(result);
    }
    if module.is_some_and(|m| m.metadata.backup.is_some()) && supervisor.is_running(id).await {
        // 게임 파일의 새 경로는 다음 시작에 적용된다. 지금 쓰는 경로를 기록할 때는 설정 파일 잠금만 잡는다.
        let seen = current.settings_revision();
        drop(supervisor);
        super::shared_folder::remember_running_paths(state, &updated).await?;
        supervisor = state.supervisor.write().await;
        let latest = supervisor
            .instance_store
            .get(id)
            .ok_or_else(|| Failure::instance_not_found(id))?;
        super::instance::settings::checked_revision(latest, Some(&seen))?;
        // 경로를 확인하는 동안 별도로 저장한 일정과 보관 개수는 유지한다.
        updated = latest.clone();
        updated.apply_imported_settings(settings, &types);
    }
    supervisor.instance_store.update(id, updated).map_err(|e| {
        tracing::warn!("Settings refresh from game files failed for {id}: {e}");
        Failure::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
            "Cannot save imported settings",
        )
    })?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use crate::backup::BackupKind;
    use crate::instance::lock::InstanceLock;
    use crate::service::backup::take_backup;
    use crate::service::backup::tests::{server_with, NO_BACKUP};

    #[tokio::test]
    async fn reading_an_edited_file_keeps_the_running_world_in_scheduled_backups() {
        let module = format!(
            "{NO_BACKUP}[backup]\npaths = ['{{slot}}.dat', 'settings.ini']\n[[settings.fields]]\nname = 'slot'\ntype = 'text'\n"
        );
        let import = r#"import json, os, sys
cfg = json.load(sys.stdin)
with open(os.path.join(cfg['working_dir'], 'settings.ini')) as settings:
    print(json.dumps({'success': True, 'settings': {'slot': settings.read()}}))
"#;
        let (state, id, tmp) = server_with(&module, Some(import)).await;
        let dir = tmp.path().join("server");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.dat"), "live").unwrap();
        std::fs::write(dir.join("two.dat"), "next").unwrap();
        let read = async |slot: &str| {
            let _lock = InstanceLock::files(&id).await.unwrap();
            std::fs::write(dir.join("settings.ini"), slot).unwrap();
            super::refresh_from_files(&state, &id).await.unwrap();
            assert_eq!(
                state
                    .supervisor
                    .read()
                    .await
                    .instance_store
                    .get(&id)
                    .unwrap()
                    .module_settings["slot"],
                slot
            );
        };
        read("one").await;
        state.supervisor.read().await.tracker.track(&id, std::process::id());
        read("two").await;
        let backup = || take_backup(&state, &id, BackupKind::Scheduled);
        assert_eq!(backup().await.unwrap_err().code().as_deref(), Some("server_running"));
        read("one").await;
        assert!(backup().await.unwrap().is_some());
    }
}
