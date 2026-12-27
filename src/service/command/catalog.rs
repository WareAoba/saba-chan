//! 인스턴스의 명령 목록. 정적 이름을 고를 때에는 구성요소를 검색하지 않는다.
use super::{command_ready, Failure, IPCServer, Outcome};
use crate::commands::{method, risk_of, InstanceCommands, Scope};
use crate::instance::ServerInstance;
use crate::module_loader::{CommandField, LoadedModule, ModuleMetadata};
use serde_json::{json, Value};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const INSTANCE_COMMANDS_TTL: Duration = Duration::from_secs(60);

pub(crate) struct CachedCommands {
    at: Instant,
    generation: u64,
    revision: String,
    module: Weak<ModuleMetadata>,
    watched: u64,
    commands: Arc<InstanceCommands>,
}

/// 내용은 읽지 않는다. 모듈이 고른 파일이나 폴더 바로 아래 항목의 교체만 구별한다.
fn stamp(root: &Path, paths: &[String]) -> std::io::Result<u64> {
    let root = root.canonicalize()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut paths_to_check = Vec::new();
    for path in paths {
        let p = root.join(path);
        if !p.try_exists()? {
            continue;
        }
        let p = p.canonicalize()?;
        if !p.starts_with(&root) {
            continue;
        }
        if p.is_dir() {
            for entry in p.read_dir()? {
                paths_to_check.push(entry?.path());
            }
        }
        paths_to_check.push(p);
    }
    paths_to_check.sort_unstable();
    for p in paths_to_check {
        let info = p.symlink_metadata()?;
        p.hash(&mut hasher);
        info.len().hash(&mut hasher);
        info.modified()?.hash(&mut hasher);
    }
    Ok(hasher.finish())
}

pub(super) async fn instance_commands(
    state: &IPCServer,
    instance: &ServerInstance,
    module: &LoadedModule,
    fresh: bool,
) -> Arc<InstanceCommands> {
    let Some(spec) = module.metadata.commands.as_ref().filter(|c| c.hook) else {
        return Arc::default();
    };
    let requested = Instant::now();
    let (cache, generation, instance_dir) = {
        let supervisor = state.supervisor.read().await;
        let (cache, generation) = supervisor
            .runtime
            .with(&instance.id, |r| (r.commands.clone(), r.run_generation));
        (cache, generation, supervisor.instance_store.instance_dir(&instance.id))
    };
    let mut guard = cache.lock().await;
    let revision = instance.settings_revision();
    let watched = match (&instance.working_dir, spec.watch_paths.is_empty()) {
        (Some(dir), false) => {
            let (dir, paths) = (dir.clone(), spec.watch_paths.clone());
            tokio::task::spawn_blocking(move || stamp(Path::new(&dir), &paths))
                .await
                .ok()
                .and_then(Result::ok)
        }
        _ => Some(0),
    };
    if let Some(c) = guard.as_ref()
        && (!fresh || c.at >= requested)
        && c.at.elapsed() < INSTANCE_COMMANDS_TTL
        && c.generation == generation
        && c.revision == revision
        && Some(c.watched) == watched
        && c.module.ptr_eq(&Arc::downgrade(&module.metadata))
    {
        return c.commands.clone();
    }
    let mut config = serde_json::Map::new();
    if let Some(dir) = &instance.working_dir {
        config.insert("working_dir".into(), json!(dir));
    }
    crate::supervisor::Supervisor::insert_instance_fields(&mut config, instance, &instance_dir);
    let result = crate::plugin::PluginCall::new(module.entry_path(), "instance_commands", Value::Object(config))
        .in_instance(Some(state.host_context(&instance.id)))
        .run()
        .await;
    let loaded = match result {
        Ok(value) if value["success"] != false => Arc::new(InstanceCommands::parse(&value)),
        other => {
            *guard = None;
            tracing::warn!(
                "instance_commands failed for '{}': {}",
                instance.name,
                other
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "hook rejected".into())
            );
            return Arc::default();
        }
    };
    *guard = watched.map(|watched| CachedCommands {
        at: Instant::now(),
        generation,
        revision,
        watched,
        module: Arc::downgrade(&module.metadata),
        commands: loaded.clone(),
    });
    loaded
}

pub(super) fn aliases(
    module: &LoadedModule,
    lang: &str,
    extra: &[CommandField],
) -> std::collections::HashMap<String, crate::module_loader::CommandAliasInfo> {
    let localized = crate::chat::api::locale_aliases(Path::new(&module.path), lang).unwrap_or_default();
    crate::commands::aliases(&module.metadata, localized.commands, extra)
}

#[cfg(test)]
pub(crate) async fn list(state: &IPCServer, id: &str) -> Outcome {
    catalog(state, id, None, false).await
}

pub(crate) async fn catalog(state: &IPCServer, id: &str, name: Option<&str>, refresh: bool) -> Outcome {
    let (instance, module, running, stdin_route, rcon_route) = {
        let sup = state.supervisor.read().await;
        let instance = sup
            .instance_store
            .get(id)
            .cloned()
            .ok_or_else(|| Failure::instance_not_found(id))?;
        let module = sup.module_loader.get_module(&instance.module_name).ok();
        let running = sup.is_running(id).await;
        let stdin_route = sup.routes_commands_to_stdin(id).await;
        let rcon_route = !stdin_route && sup.rcon_route(id).is_some();
        (instance, module, running, stdin_route, rcon_route)
    };
    let mut commands = Vec::new();
    let mut components = Value::Null;
    let mut reserved = std::collections::HashSet::new();
    let wanted = |s: &str| name.is_none_or(|n| n == s);
    if let Some(module) = &module {
        let meta = &module.metadata;
        let fields = meta.commands.as_ref().map(|c| c.fields.as_slice()).unwrap_or_default();
        let extra = if name.is_some() && fields.iter().any(|f| wanted(&f.name)) {
            Arc::default()
        } else {
            instance_commands(state, &instance, module, refresh).await
        };
        let aliases = aliases(module, &state.config_store.ui_language().await, &extra.fields);
        let scope = Scope::new(&instance, meta);
        for (index, field) in fields.iter().chain(&extra.fields).enumerate() {
            if !reserved.insert(field.name.to_ascii_lowercase()) {
                continue;
            }
            let words = aliases
                .get(&field.name)
                .map(|a| a.aliases.as_slice())
                .unwrap_or_default();
            reserved.extend(words.iter().map(|s| s.to_ascii_lowercase()));
            if !wanted(&field.name) {
                continue;
            }
            let method = method(field);
            let route = if field.console_heads.is_empty() {
                method
            } else {
                "console"
            };
            let transport = match route {
                "console" if stdin_route => "stdin",
                "console" if rcon_route => "rcon",
                _ => route,
            };
            let reason = scope.unavailable(field).or_else(|| {
                (!command_ready(Some(route), running, stdin_route, rcon_route)).then_some(if running {
                    "no_command_path"
                } else {
                    "server_not_running"
                })
            });
            let mut item = json!({
                "name": field.name, "label": field.label, "description": field.description, "method": method, "transport": transport,
                "source": "module", "risk": risk_of(field.risk.as_deref()), "inputs": field.inputs,
                "ready": reason.is_none(), "reason": reason, "aliases": words, "remote": field.remote,
                "versions": field.versions, "sensitive": field.is_sensitive(),
                "console_template": field.console_template, "console_heads": field.console_heads,
            });
            if index >= fields.len() {
                item["group"] = json!(extra.groups.get(&field.name));
            }
            commands.push(item);
        }
        if name.is_none() {
            components = extra.components.clone();
        }
    }
    if name.is_none() || commands.is_empty() {
        let mgr = state.extension_manager.read().await;
        for (ext_id, cmd) in mgr.commands_for(&instance.extension_data) {
            if !wanted(&cmd.name) || !reserved.insert(cmd.name.to_ascii_lowercase()) {
                continue;
            }
            commands.push(json!({
                "name": cmd.name, "label": cmd.label.as_deref().unwrap_or(&cmd.name), "description": cmd.description,
                "risk": risk_of(cmd.risk.as_deref()), "inputs": cmd.inputs, "method": "extension", "transport": "extension",
                "source": "extension", "extension": ext_id, "ready": true, "remote": true,
                "sensitive": cmd.inputs.iter().any(|i| i.is_password()), "aliases": [],
            }));
        }
    }
    let mut body = json!({ "commands": commands, "console": stdin_route || rcon_route });
    if !components.is_null() {
        body["components"] = components;
    }
    Ok(body)
}
