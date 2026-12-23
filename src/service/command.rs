//! 게임 명령 실행: 요청 해석 결과(`crate::commands`)를 RCON·REST·stdin·모듈 경로로 보낸다.
//! HTTP 라우트·채팅·백업·모듈 HOST 통로가 같은 함수를 부른다

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::{Failure, Outcome};
use crate::ipc::{CommandRequest, IPCServer};
use crate::supervisor::managed_process::{ManagedProcess, StdinFull, DEFAULT_LOG_BUFFER};

/// 게임 명령 하나를 실행하고 작업 기록에 `command` 한 줄로 남긴다 (`POST /api/instance/:id/command`와 채팅·백업이 같이 쓴다)
pub(crate) async fn execute(state: &IPCServer, id: &str, req: CommandRequest) -> Outcome {
    let (command, args) = (req.command.clone(), req.args.clone());
    let result = run_command(id, state, req).await;
    super::audited_result(state, "command", id, Some(&command), Some(&args), result).await
}

async fn run_command(id: &str, state: &IPCServer, req: CommandRequest) -> Outcome {
    let id = id.to_string();
    let state = state.clone();
    use crate::commands::{Args, Plan, Request};
    use crate::ipc::internal::InternalResponse;

    let request = Request::parse(&req.command, &req.args);
    if request.name.is_empty() {
        return command_reply(
            Failure::coded(StatusCode::BAD_REQUEST, "invalid_request", "Missing 'command' field").into(),
            "",
            &Default::default(),
        );
    }

    let (instance, module, running, stdin_route, rcon_route) = {
        let supervisor = state.supervisor.read().await;
        let Some(instance) = supervisor.instance_store.get(&id).cloned() else {
            return command_reply(
                Failure::instance_not_found(&id).into(),
                &request.name,
                &Default::default(),
            );
        };
        let module = supervisor.module_loader.get_module(&instance.module_name).ok();
        let running = supervisor.is_running(&instance.id).await;
        let stdin_route = supervisor.routes_commands_to_stdin(&instance.id).await;
        let rcon_route = !stdin_route && supervisor.rcon_route(&instance.id).is_some();
        (instance, module, running, stdin_route, rcon_route)
    };
    let lang = state.config_store.ui_language().await;
    let errors = match &module {
        Some(module) => module_errors(module, &lang),
        None => Default::default(),
    };
    // 값으로 답한 결과에 칸 이름을 붙일 때 쓴다 (설정 스키마, 모듈 locales)
    let output_module = module.clone();
    let metadata = module.map(|m| m.metadata);
    // module.toml에 없는 이름이면 인스턴스별 명령(설치된 플러그인 명령 등)에서도 찾는다
    let metadata = match metadata {
        Some(meta)
            if meta.commands.as_ref().is_some_and(|c| c.hook) && crate::commands::find(&meta, &request.name).is_none() =>
        {
            let extra = instance_commands(&state, &instance, false).await;
            Some(std::sync::Arc::new(crate::commands::with_instance_commands(&meta, &extra)))
        }
        other => other,
    };
    // 응답의 command는 별명이 아니라 정의된 이름 (정의에 없으면 입력 그대로)
    let name = metadata
        .as_ref()
        .and_then(|m| crate::commands::find(m, &request.name))
        .map(|f| f.name.clone())
        .unwrap_or_else(|| request.name.clone());

    // 모듈에 없는 이름이면 익스텐션 명령인지 본다 (서버가 꺼져 있어도 부를 수 있다)
    let module_has_it = metadata.as_ref().is_some_and(|m| crate::commands::find(m, &request.name).is_some());
    if !module_has_it {
        let instance_dir = state.supervisor.read().await.instance_store.instance_dir(&instance.id);
        let mut context = crate::extension::hook_context(&instance, &instance_dir, metadata.as_deref());
        context["running"] = json!(running);
        // 계획(익스텐션 경로)부터 실행이 끝날 때까지 익스텐션 폴더를 옮기지 못하게 한다
        let _in_use = crate::component_lock::in_use().await;
        let planned = state.extension_manager.read().await.plan_command(&request.name, &request.args, context);
        if let Some(Err(e)) = &planned {
            return command_reply(
                InternalResponse {
                    status: StatusCode::BAD_REQUEST,
                    body: e.body(),
                },
                &request.name,
                &errors,
            );
        }
        if let Some(Ok(plan)) = planned {
            // 다른 인스턴스 hook처럼 이 인스턴스를 문맥으로 준다 (익스텐션이 daemon_stdin_command·daemon_rest를 쓴다)
            let ran = crate::plugin::with_instance(Some(state.host_context(&instance.id)), plan.run(crate::plugin::DEFAULT_PLUGIN_TIMEOUT_SECS)).await;
            let resp = match ran.into_iter().next() {
                Some((ext_id, Ok(value))) => {
                    let failed = value.get("success").and_then(Value::as_bool) == Some(false);
                    let mut body = match value {
                        Value::Object(map) => map,
                        other => serde_json::Map::from_iter([("data".to_string(), other)]),
                    };
                    body.insert("protocol".into(), json!("extension"));
                    body.insert("extension".into(), json!(ext_id));
                    InternalResponse {
                        status: if failed { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::OK },
                        body: Value::Object(body),
                    }
                }
                Some((ext_id, Err(e))) => InternalResponse {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    body: {
                        let mut body = crate::plugin::error_response(&e);
                        body["extension"] = json!(ext_id);
                        body
                    },
                },
                None => Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error", "no handler").into(),
            };
            return command_reply(resp, &request.name, &errors);
        }
    }

    let plan = match &metadata {
        Some(meta) => crate::commands::plan(meta, &request),
        None => Ok(Plan::Raw { line: request.line.clone() }),
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(e) => {
            return command_reply(
                InternalResponse {
                    status: StatusCode::BAD_REQUEST,
                    body: e.body(),
                },
                &name,
                &errors,
            )
        }
    };

    if !running && !stdin_route {
        return command_reply(
            Failure::coded(StatusCode::CONFLICT, "server_not_running", format!("Server '{}' is not running", instance.name)).into(),
            &name,
            &errors,
        );
    }

    let resp = match plan {
        Plan::Console { line } => {
            rcon_for(&state.supervisor, &id, &json!({ "command": line })).await.into()
        }
        Plan::Rest { endpoint, http_method, body } => {
            let payload = json!({ "endpoint": endpoint, "method": http_method, "body": body });
            rest_for(&state.supervisor, &state.credentials, &id, payload, None).await.into()
        }
        Plan::Module { command, args } => run_module_command(&state, &instance, &command, Value::Object(args)).await,
        Plan::Raw { line } if stdin_route => {
            stdin(&state, &id, &json!({ "command": line })).await.into()
        }
        // RCON만 받는 서버: 정의에 없는 한 줄도 콘솔 입력처럼 RCON으로 보낸다
        Plan::Raw { line } if rcon_route => {
            rcon_for(&state.supervisor, &id, &json!({ "command": line })).await.into()
        }
        Plan::Raw { line } => match &request.args {
            Args::Named(args) if !args.is_empty() => {
                run_module_command(&state, &instance, &request.name, Value::Object(args.clone())).await
            }
            _ => run_module_command(&state, &instance, &line, json!({})).await,
        },
    };
    let mut resp = resp;
    // 콘솔 답이 모듈의 실패 모양이면 서버가 거절한 것이다: 앱·웹·CLI·채팅이 이 표시로 실패를 알린다.
    // 콘솔·RCON 경로는 `data.response`, 모듈 명령(`method = "module"`)은 모듈이 돌려준 서버 답 `message`
    let failures = metadata.as_ref().and_then(|m| m.commands.as_ref()).map(|c| c.failure_patterns.as_slice()).unwrap_or_default();
    let console = match resp.str_field("protocol") {
        Some("module") => resp.str_field("message"),
        _ => resp.body.pointer("/data/response").and_then(Value::as_str),
    }
    .filter(|_| resp.status.is_success());
    if let Some(reason) = console.and_then(|reply| crate::commands::rejected(reply, failures)) {
        resp.body["rejected"] = json!({ "reason": reason });
    }
    let rest_answer = resp.status.is_success() && resp.str_field("protocol") == Some("rest");
    if let Some(m) = output_module.filter(|_| rest_answer) {
        let settings = m.metadata.settings.as_ref().map(|s| s.fields.as_slice()).unwrap_or_default();
        let labels = crate::commands::output::labels(
            &name,
            settings,
            &crate::actions::module_locale(&m, &lang),
            &crate::actions::module_locale(&m, "en"),
        );
        if let Some(output) = crate::commands::output::build(&resp.body, &labels) {
            resp.body["output"] = output;
        }
    }
    command_reply(resp, &name, &errors)
}

/// 인스턴스별 명령을 기억하는 시간 (`InstanceRuntime::commands`). 판정에 Python을 띄우므로 명령 실행 때는
/// 잠깐 기억한 것을 쓰고, 목록 API는 매번 새로 읽는다 (플러그인을 넣고 빼면 바로 보이게).
const INSTANCE_COMMANDS_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// 모듈 lifecycle `instance_commands()` (`[commands] hook = true`인 모듈만). 실패하면 빈 목록.
async fn instance_commands(
    state: &IPCServer,
    instance: &crate::instance::ServerInstance,
    fresh: bool,
) -> crate::commands::InstanceCommands {
    let (runtime, entry, instance_dir) = {
        let supervisor = state.supervisor.read().await;
        if !fresh {
            let cached = supervisor.runtime.existing(&instance.id, |r| r.commands.clone()).flatten();
            if let Some((_, cached)) = cached.filter(|(at, _)| at.elapsed() < INSTANCE_COMMANDS_TTL) {
                return cached;
            }
        }
        match supervisor.module_loader.get_module(&instance.module_name) {
            Ok(m) if m.metadata.commands.as_ref().is_some_and(|c| c.hook) => (supervisor.runtime.clone(), m.entry_path(), supervisor.instance_store.instance_dir(&instance.id)),
            _ => return Default::default(),
        }
    };
    let mut config = serde_json::Map::new();
    if let Some(dir) = &instance.working_dir {
        config.insert("working_dir".into(), json!(dir));
    }
    crate::supervisor::Supervisor::insert_instance_fields(&mut config, instance, &instance_dir);
    let loaded = match crate::plugin::PluginCall::new(entry, "instance_commands", Value::Object(config))
        .in_instance(Some(state.host_context(&instance.id))).run().await {
        Ok(value) if value.get("success").and_then(Value::as_bool) != Some(false) => {
            crate::commands::InstanceCommands::parse(&value)
        }
        Ok(value) => {
            tracing::warn!("instance_commands failed for '{}': {}", instance.name, value["message"]);
            Default::default()
        }
        Err(e) => {
            tracing::warn!("instance_commands failed for '{}': {}", instance.name, e);
            Default::default()
        }
    };
    runtime.with(&instance.id, |r| r.commands = Some((std::time::Instant::now(), loaded.clone())));
    loaded
}

/// 이 인스턴스에서 쓸 수 있는 명령 전체 (모듈 + 인스턴스별 + 활성 익스텐션). 모양은 `GET /api/instance/:id/commands` 설명을 본다
pub(crate) async fn list(state: &IPCServer, id: &str) -> Outcome {
    let (instance, metadata, route) = {
        let supervisor = state.supervisor.read().await;
        let Some(instance) = supervisor.instance_store.get(id).cloned() else {
            return Err(Failure::instance_not_found(id));
        };
        let metadata = supervisor.module_loader.get_module(&instance.module_name).ok().map(|m| m.metadata);
        let running = supervisor.is_running(&instance.id).await;
        let stdin_route = supervisor.routes_commands_to_stdin(&instance.id).await;
        let rcon_route = !stdin_route && supervisor.rcon_route(&instance.id).is_some();
        (instance, metadata, (running, stdin_route, rcon_route))
    };
    let (running, stdin_route, rcon_route) = route;
    let ready = |method: Option<&str>| command_ready(method, running, stdin_route, rcon_route);
    let mut commands = Vec::new();
    if let Some(meta) = &metadata {
        for field in meta.commands.as_ref().map(|c| c.fields.as_slice()).unwrap_or(&[]) {
            let aliases = meta.command_aliases.get(&field.name).map(|a| a.aliases.clone()).unwrap_or_default();
            commands.push(json!({
                "name": field.name,
                "label": field.label,
                "description": field.description,
                "risk": crate::commands::risk_of(field.risk.as_deref()),
                "inputs": field.inputs,
                "source": "module",
                "aliases": aliases,
                "ready": ready(field.method.as_deref()),
                // false면 디스코드·챗봇 액션으로 부를 수 없다 (`actions::command_view`)
                "remote": field.remote,
            }));
        }
    }
    let extra = match &metadata {
        Some(meta) if meta.commands.as_ref().is_some_and(|c| c.hook) => Some(instance_commands(state, &instance, true).await),
        _ => None,
    };
    if let (Some(meta), Some(extra)) = (&metadata, &extra) {
        for field in &extra.fields {
            if crate::commands::find(meta, &field.name).is_some() {
                continue; // module.toml이 먼저다
            }
            commands.push(json!({
                "name": field.name,
                "label": field.label,
                "description": field.description,
                "risk": crate::commands::risk_of(field.risk.as_deref()),
                "inputs": field.inputs,
                "source": "module",
                "group": extra.groups.get(&field.name),
                "ready": ready(field.method.as_deref()),
                "remote": field.remote,
            }));
        }
    }
    let mgr = state.extension_manager.read().await;
    for (ext_id, cmd) in mgr.commands_for(&instance.extension_data) {
        if commands.iter().any(|c| c["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&cmd.name))) {
            continue; // 모듈 명령이 먼저다
        }
        commands.push(json!({
            "name": cmd.name,
            "label": cmd.label.as_deref().unwrap_or(&cmd.name),
            "description": cmd.description,
            "risk": crate::commands::risk_of(cmd.risk.as_deref()),
            "inputs": cmd.inputs,
            "source": "extension",
            "extension": ext_id,
            // 익스텐션 명령은 서버가 꺼져 있어도 부를 수 있다 (`run_command`)
            "ready": true,
        }));
    }
    let mut body = json!({ "commands": commands });
    if let Some(extra) = extra.filter(|e| !e.components.is_null()) {
        body["components"] = extra.components;
    }
    Ok(body)
}

/// 지금 이 명령을 보낼 수 있는가: `run_command`의 경로 판정과 같다. 콘솔이 붙어 있으면(stdin) 무엇이든,
/// 아니면 서버가 켜져 있어야 하고 콘솔·RCON 명령은 RCON 경로도 있어야 한다
pub(crate) fn command_ready(method: Option<&str>, running: bool, stdin_route: bool, rcon_route: bool) -> bool {
    if stdin_route {
        return true;
    }
    if !running {
        return false;
    }
    !matches!(method, Some("console" | "rcon")) || rcon_route
}

/// 모듈 lifecycle.py `command()` 실행
async fn run_module_command(
    state: &IPCServer,
    instance: &crate::instance::ServerInstance,
    command: &str,
    args: Value,
) -> crate::ipc::internal::InternalResponse {
    use crate::ipc::internal::InternalResponse;
    match crate::supervisor::Supervisor::execute_command(&state.supervisor, &instance.id, &instance.module_name, command, args).await {
        Ok(message) => InternalResponse {
            status: StatusCode::OK,
            body: json!({ "success": true, "message": message, "protocol": "module" }),
        },
        Err(e) => InternalResponse { status: StatusCode::INTERNAL_SERVER_ERROR, body: crate::plugin::error_response(&e) },
    }
}

/// 모듈 `[errors]` 문구: 코드마다 모듈 locales `errors.<code>`(GUI 언어)가 있으면 그 문구, 없으면 module.toml 값
fn module_errors(module: &crate::module_loader::LoadedModule, lang: &str) -> std::collections::HashMap<String, String> {
    let locale = crate::actions::module_locale(module, lang);
    module
        .metadata
        .errors
        .iter()
        .map(|(code, declared)| {
            let text = locale.pointer(&format!("/errors/{}", code)).and_then(Value::as_str).unwrap_or(declared);
            (code.clone(), text.to_string())
        })
        .collect()
}

/// 실행 결과에 명령 이름과(실패 시) 오류 코드·모듈 문구를 붙인다
fn command_reply(
    resp: crate::ipc::internal::InternalResponse,
    command: &str,
    errors: &std::collections::HashMap<String, String>,
) -> Outcome {
    let mut body = match resp.body {
        Value::Object(map) => map,
        Value::Null => serde_json::Map::new(),
        other => {
            let mut map = serde_json::Map::new();
            map.insert("data".into(), other);
            map
        }
    };
    body.insert("command".into(), json!(command));
    if !resp.status.is_success() {
        let code = crate::commands::error_code(resp.status.as_u16(), &Value::Object(body.clone()));
        // 모듈이 코드 없이 사유(`message`)만 주고 실패했으면 그 사유가 먼저다: 상태로 정한 코드의 문구("서버 내부 오류")로 덮지 않는다
        let coded = body.get("error_code").and_then(Value::as_str).is_some();
        let reason = body
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty() && !coded && body.contains_key("module"))
            .map(str::to_string);
        if let Some(message) = reason.or_else(|| errors.get(&code).cloned()) {
            body.insert("error_message".into(), json!(message));
        }
        body.insert("error_code".into(), json!(code));
        body.entry("success").or_insert(json!(false));
        return Err(Failure::new(resp.status, Value::Object(body)));
    }
    Ok(Value::Object(body))
}

/// 인스턴스 하나에 RCON 한 줄 (HTTP 라우트와 모듈 HOST `instance.rcon`이 같이 쓴다)
pub(crate) async fn rcon_for(supervisor: &tokio::sync::RwLock<crate::supervisor::Supervisor>, id: &str, payload: &Value) -> Outcome {
    let supervisor_guard = supervisor.read().await;

    let Some(instance) = supervisor_guard.instance_store.get(id) else {
        return Err(Failure::instance_not_found(id));
    };

    // 선택한 프로세스에 보내고 같은 콘솔에서 답을 읽는다. 전달과 응답 대기 중에는 데몬 잠금을 놓는다.
    if let Some(proc) = supervisor_guard.stdin_process(id).await {
        drop(supervisor_guard);
        return via_stdin_for(&proc, payload).await;
    }
    if let Some(access) = supervisor_guard.rcon_route(id) {
        if !supervisor_guard.is_running(id).await {
            return Err(Failure::coded(StatusCode::CONFLICT, "server_not_running", format!("Server '{}' is not running", instance.name)));
        }
        drop(supervisor_guard);
        return via_rcon(&access, payload).await;
    }
    Err(Failure::coded(
        StatusCode::CONFLICT,
        "no_command_path",
        format!("'{}' has no saba-chan console attached, so it can't take commands: restart it in managed mode from saba-chan", instance.name),
    ))
}

/// RCON으로 한 줄을 실행한다. 답은 `data.response`. 실패 응답에 비밀번호·서버 답을 싣지 않는다
async fn via_rcon(access: &crate::protocol::rcon::Access, payload: &serde_json::Value) -> Outcome {
    use crate::protocol::rcon::RconError;
    let Some(command) = payload.get("command").and_then(|v| v.as_str()) else {
        return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_request", "Missing 'command' field"));
    };
    match crate::protocol::rcon::exec(access.port, &access.password, command).await {
        Ok(response) => Ok(json!({
            "success": true,
            "message": format!("Sent over RCON: {}", command),
            "protocol": "rcon",
            "data": { "response": response },
        })),
        Err(e) => {
            let status = match e {
                RconError::InvalidCommand => StatusCode::BAD_REQUEST,
                _ => StatusCode::BAD_GATEWAY,
            };
            Err(Failure::new(status, json!({ "success": false, "error": e.to_string(), "error_code": e.code(), "protocol": "rcon" })))
        }
    }
}

/// 콘솔 한 줄을 보내고 작업 기록에 `stdin` 한 줄로 남긴다 (`POST /api/instance/:id/stdin`과 명령 실행이 같이 쓴다)
pub(crate) async fn stdin(state: &IPCServer, id: &str, payload: &Value) -> Outcome {
    // 콘솔 입력을 받지 않는 모듈(예: REST 전용)은 보낸 척하지 않는다: 클라이언트가 명령 API로 넘어가게
    let result = stdin_for(&state.supervisor, id, payload).await;
    let line = payload.get("command").or_else(|| payload.get("line")).and_then(|v| v.as_str()).map(str::to_string);
    super::audited_result(state, "stdin", id, line.as_deref(), None, result).await
}

pub(crate) async fn stdin_for(supervisor: &tokio::sync::RwLock<crate::supervisor::Supervisor>, id: &str, payload: &Value) -> Outcome {
    if !supervisor.read().await.module_accepts_stdin(id) {
        return Err(Failure::coded(StatusCode::CONFLICT, "stdin_not_supported", "This server does not take console input; use its commands instead"));
    }
    // 관리형 시작을 꺼 콘솔이 없으면 RCON으로 보낸다 (`rcon_for`가 stdin → RCON → `no_command_path` 순으로 고른다)
    rcon_for(supervisor, id, payload).await
}

/// 관리 프로세스의 stdin으로 보낸다. 서버의 답은 콘솔로만 나오므로, 보낸 뒤 잠깐 새로 찍힌 줄을
/// 모아 `data.response`로 돌려준다 (채팅·CLI가 결과를 보여 줄 수 있게)
async fn via_stdin_for(proc: &ManagedProcess, payload: &Value) -> Outcome {
    let Some(command) = payload.get("command").and_then(|v| v.as_str()) else {
        return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_request", "Missing 'command' field"));
    };
    // 보내기 직전의 커서: 그 뒤에 나온 줄만 답으로 모은다
    let mut next = proc.console_cursor().await;
    if !proc.is_running() {
        return Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error", "stdin command failed: Process is no longer running"));
    }
    if let Err(e) = proc.send_command(command).await {
        if e.is::<StdinFull>() {
            return Err(Failure::coded(StatusCode::SERVICE_UNAVAILABLE, "console_input_full", format!("stdin command failed: {}", e)));
        }
        return Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error", format!("stdin command failed: {}", e)));
    }
    // 최대 1.5초. 답이 오기 시작한 뒤 0.4초 동안 더 없으면 끝
    let mut lines = Vec::new();
    let mut quiet = 0;
    let echo = command.trim();
    'reply: for _ in 0..15 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let previous = lines.len();
        for line in proc.get_console_since(next).await {
            next = line.id + 1;
            if line.source.is_server_output() && line.content.trim() != echo {
                lines.push(line.content);
                // 콘솔 한 버퍼 분량을 다 모으면 더 읽어도 답에 붙일 수 없다.
                if lines.len() == DEFAULT_LOG_BUFFER {
                    break 'reply;
                }
            }
        }
        if lines.len() > previous {
            quiet = 0;
        } else if !lines.is_empty() {
            quiet += 1;
            if quiet >= 4 {
                break;
            }
        }
    }
    let data = if lines.is_empty() { Value::Null } else { json!({ "response": lines.join("\n"), "executed": command }) };
    Ok(json!({ "success": true, "message": format!("Sent to stdin: {}", command), "data": data, "protocol": "stdin" }))
}

pub(crate) async fn rest_for(
    sup: &tokio::sync::RwLock<crate::supervisor::Supervisor>,
    credentials: &crate::ipc::CredentialsCache,
    id: &str,
    payload: Value,
    response_limit: Option<usize>,
) -> Outcome {
    let supervisor = sup.read().await;

    // 인스턴스 확인 (lock 해제 전에 clone)
    let instance = match supervisor.instance_store.get(id).cloned() {
        Some(instance) => instance,
        None => {
            return Err(Failure::instance_not_found(id));
        }
    };

    // 모듈이 선언한 REST 접속값 (`[protocols.rest]`: 인스턴스 설정, 없으면 그 설정의 기본값)
    let module = supervisor.module_loader.get_module(&instance.module_name).ok();
    let module_path = module.as_ref().map(|m| m.entry_path());
    let saved_host = module.as_ref().and_then(|m| m.metadata.rest_host(&instance));
    let saved_port = module.as_ref().and_then(|m| m.metadata.rest_port(&instance));
    let declared_username = module.as_ref().and_then(|m| m.metadata.rest()?.username.clone());

    // 게임 설정 파일에서 실제 credential을 읽어옴 (메모리 동기화 문제 방지)
    let instance_dir = supervisor.instance_store.instance_dir(id);
    let working_dir = instance.working_dir.clone()
        .unwrap_or_else(|| instance_dir.join("server").to_string_lossy().to_string());

    // supervisor lock 해제 — run_plugin 전에 release
    drop(supervisor);

    let file_credentials = match instance_credentials(sup, credentials, id, &instance.module_name, module_path.as_deref(), &working_dir).await {
        Ok(credentials) => credentials,
        Err(error) => return Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, crate::plugin::error_response(&error))),
    };

    // REST 엔드포인트 추출
    let endpoint = match payload.get("endpoint").and_then(|v| v.as_str()) {
        Some(ep) => ep,
        None => {
            return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_request", "Missing 'endpoint' field"));
        }
    };

    // REST 정보 확인 - payload에서 먼저 찾고, 없으면 모듈이 선언한 설정 값
    let rest_host = payload
        .get("rest_host")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(saved_host)
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let rest_port = match payload_rest_port(&payload).map(|port| port.or(saved_port)) {
        Ok(Some(port)) => port,
        Ok(None) => {
            return Err(Failure::coded(StatusCode::BAD_REQUEST, "rest_not_supported", "This server's module declares no REST port"));
        }
        Err(given) => {
            return Err(Failure::coded(StatusCode::BAD_REQUEST, "invalid_port", format!("rest_port out of range: {}", given)));
        }
    };

    let use_https = payload
        .get("use_https")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    tracing::info!(
        "REST command for instance {}: host={}:{} endpoint={}",
        id,
        rest_host,
        rest_port,
        endpoint
    );

    // REST 클라이언트 생성
    let mut client = crate::protocol::rest::RestClient::new(rest_host.to_string(), rest_port, use_https);
    if let Some(limit) = response_limit { client.set_response_limit(limit); }

    // Basic Auth — 게임 설정 파일에서만 읽음
    if let Some(ref creds) = file_credentials {
        // 사용자 이름: 모듈이 파일에서 읽어 준 값, 없으면 모듈이 선언한 값 (`[protocols.rest] username`)
        let username = creds.get("rest_username").and_then(|v| v.as_str()).map(str::to_string).or(declared_username);
        if let (Some(username), Some(pass)) = (username, creds.get("rest_password").and_then(|v| v.as_str())) {
            client.set_basic_auth(username, pass.to_string());
        }
    }

    // 메서드 결정
    let method = payload
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("GET");

    // 모르는 메서드는 GET으로 보낸다. 본문은 POST·PUT에만 싣는다
    let (http_method, body) = match method.to_uppercase().as_str() {
        "POST" => (reqwest::Method::POST, payload.get("body").cloned()),
        "PUT" => (reqwest::Method::PUT, payload.get("body").cloned()),
        "DELETE" => (reqwest::Method::DELETE, None),
        _ => (reqwest::Method::GET, None),
    };
    // endpoint는 모듈에서 완전한 형식으로 전달됨
    let endpoint_path = endpoint.to_string();

    // 연결 확인과 요청은 블로킹 I/O라 async 런타임 밖에서 실행한다
    enum RestFailure {
        Connect(String),
        Execute(crate::protocol::ProtocolError),
    }
    let outcome = tokio::task::spawn_blocking(move || {
        client
            .verify_connection()
            .map_err(|e| RestFailure::Connect(e.to_string()))?;
        client.request(http_method, &endpoint_path, body).map_err(RestFailure::Execute)
    })
    .await
    .unwrap_or_else(|e| Err(RestFailure::Execute(crate::protocol::ProtocolError::Protocol(format!("task failed: {}", e)))));

    // 인증 실패 등으로 접속 정보가 바뀌었을 수 있다 — 다음 명령은 설정 파일을 다시 읽는다
    if !matches!(&outcome, Ok(response) if response.success) {
        credentials.invalidate(id);
    }

    match outcome {
        Err(RestFailure::Connect(e)) => Err(Failure::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error", format!("REST connection failed: {}", e))),
        // 서버가 답 없이 끊으면(종료 명령 등) `success: false`·`data.outcome: "unknown"`인 200이다
        Ok(response) => super::settled(json!({
            "success": response.success,
            "data": response.data,
            "error": response.error,
            "endpoint": endpoint,
            "method": method,
            "host": rest_host,
            "port": rest_port,
            "protocol": "rest"
        })),
        Err(RestFailure::Execute(e)) => Err(Failure::new(StatusCode::INTERNAL_SERVER_ERROR, rest_execute_failure(&e))),
    }
}

/// 요청이 준 `rest_port`. 숫자가 아니면 없는 것으로 보고, 1~65535 밖의 숫자는 `Err`(받은 값)로 돌려준다
fn payload_rest_port(payload: &Value) -> Result<Option<u16>, String> {
    match payload.get("rest_port") {
        Some(v) if v.is_number() => v
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .map(Some)
            .ok_or_else(|| v.to_string()),
        _ => Ok(None),
    }
}

/// REST 요청 실패의 응답 본문. 게임 서버가 401·403으로 거절하면(관리자 비밀번호가 다름) `auth_failed`로 나눠
/// `/command`가 모듈의 `errors.auth_failed` 문구를 붙이게 한다 (데몬 토큰 실패와 섞이지 않게 HTTP 상태는 500 그대로)
fn rest_execute_failure(e: &crate::protocol::ProtocolError) -> Value {
    let mut body = json!({ "success": false, "error": format!("REST execution failed: {}", e), "error_code": "internal_server_error" });
    if matches!(e, crate::protocol::ProtocolError::HttpStatus(401 | 403, _)) {
        body["error_code"] = json!("auth_failed");
    }
    if matches!(e, crate::protocol::ProtocolError::ResponseTooLarge) {
        body["error_code"] = json!("response_too_large");
    }
    body
}

/// 게임 설정 파일의 접속 정보 (lifecycle.py `get_credentials`). 캐시가 있으면 Python을 띄우지 않는다.
async fn instance_credentials(
    supervisor: &tokio::sync::RwLock<crate::supervisor::Supervisor>,
    credentials: &crate::ipc::CredentialsCache,
    instance_id: &str,
    module: &str,
    module_path: Option<&str>,
    working_dir: &str,
) -> anyhow::Result<Option<Value>> {
    if let Some(creds) = credentials.get(instance_id) {
        return Ok(Some(creds));
    }
    let Some(module_path) = module_path else {
        tracing::warn!("get_credentials: no module_path for {}, skipping", instance_id);
        return Ok(None);
    };
    let config = json!({ "working_dir": working_dir });
    // HTTP 역호출은 바깥 호출의 task-local을 물려받지 않는다. 자리를 기다리면 서로를 기다리게 된다
    let host_context = supervisor.read().await.host_context(instance_id);
    match crate::plugin::PluginCall::new(module_path, "get_credentials", config).in_instance(host_context).try_run().await? {
        Some(creds) if creds.get("success").and_then(|v| v.as_bool()).unwrap_or(false) => {
            credentials.put(instance_id, creds.clone());
            Ok(Some(creds))
        }
        Some(creds) if creds.get("error_code").and_then(Value::as_str) == Some("not_supported") => Ok(None),
        Some(creds) => {
            tracing::warn!("get_credentials returned non-success for {}: {:?}", instance_id, creds.get("message"));
            Err(crate::plugin::ModuleCallError::from_response(creds).into())
        }
        None => Err(crate::plugin::ModuleCallError::from_response(json!({
            "success": false, "error_code": "module_execution_failed", "module": module, "function": "get_credentials",
            "phase": "queue", "error": "Credentials are not cached and all module slots are occupied", "stderr_tail": [],
        })).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 요청이 준 REST 포트는 자르지 않는다: 범위 밖이면 다른 포트로 보내지 않고 거절한다
    #[test]
    fn a_rest_port_out_of_range_is_rejected_not_truncated() {
        assert_eq!(payload_rest_port(&json!({})), Ok(None));
        assert_eq!(payload_rest_port(&json!({ "rest_port": 8212 })), Ok(Some(8212)));
        assert_eq!(payload_rest_port(&json!({ "rest_port": 65535 })), Ok(Some(65535)));
        assert!(payload_rest_port(&json!({ "rest_port": 70000 })).is_err());
        assert!(payload_rest_port(&json!({ "rest_port": 0 })).is_err());
        assert!(payload_rest_port(&json!({ "rest_port": -1 })).is_err());
    }

    /// 팰월드 관리자 비밀번호가 틀려 REST가 401로 거절되면 일반 "내부 오류" 대신 모듈의 인증 실패 문구가 붙는다
    #[tokio::test]
    async fn a_rest_command_the_game_rejects_gets_the_modules_auth_text() {
        use crate::protocol::ProtocolError;
        let errors: std::collections::HashMap<String, String> = [
            ("auth_failed".to_string(), "비밀번호를 확인하세요".to_string()),
            ("internal_server_error".to_string(), "내부 오류".to_string()),
        ]
        .into();
        let reply = |e: ProtocolError| {
            command_reply(
                crate::ipc::internal::InternalResponse { status: StatusCode::INTERNAL_SERVER_ERROR, body: rest_execute_failure(&e) },
                "info",
                &errors,
            )
        };
        let body = |r: Outcome| r.unwrap_err().body;
        let rejected = body(reply(ProtocolError::HttpStatus(401, "HTTP GET x failed with status 401: ".into())));
        assert_eq!(rejected["error_code"], "auth_failed");
        assert_eq!(rejected["error_message"], "비밀번호를 확인하세요");
        let other = body(reply(ProtocolError::HttpStatus(500, "boom".into())));
        assert_eq!(other["error_code"], "internal_server_error");
    }

    /// 모듈 명령이 사유(`message`)만 주고 실패하면 그 사유를 보인다. "서버 내부 오류"나 HTTP 상태로 덮지 않는다.
    /// 모듈이 오류 코드를 주면 지금처럼 그 코드의 `[errors]` 문구가 먼저다
    #[test]
    fn a_failed_module_command_shows_the_modules_own_reason() {
        let errors: std::collections::HashMap<String, String> = [
            ("auth_failed".to_string(), "비밀번호를 확인하세요".to_string()),
            ("internal_server_error".to_string(), "서버 내부 오류".to_string()),
        ]
        .into();
        let reply = |body: Value| {
            command_reply(crate::ipc::internal::InternalResponse { status: StatusCode::INTERNAL_SERVER_ERROR, body }, "kick", &errors)
                .unwrap_err()
                .body
        };
        let module = |extra: Value| {
            let mut body = json!({ "success": false, "message": "플레이어 없음", "module": "palworld", "function": "command" });
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            body
        };
        let reason = reply(module(json!({})));
        assert_eq!(reason["error_message"], "플레이어 없음");
        assert_eq!(reason["error_code"], "internal_server_error");
        // minecraft처럼 코드 칸이 null이어도 사유를 쓴다
        assert_eq!(reply(module(json!({ "error_code": null })))["error_message"], "플레이어 없음");
        assert_eq!(reply(module(json!({ "error_code": "auth_failed" })))["error_message"], "비밀번호를 확인하세요");
        // 모듈 사유가 없는 데몬 실패는 지금처럼 코드 문구
        assert_eq!(reply(json!({ "success": false, "error": "boom", "error_code": "internal_server_error" }))["error_message"], "서버 내부 오류");
    }

    /// 콘솔 답이 모듈의 실패 모양이면 명령 라우트가 `rejected`로 표시한다 (앱·웹·CLI·채팅이 실패로 알린다)
    #[tokio::test]
    async fn a_command_the_server_rejects_is_marked_rejected() {
        use std::sync::Arc;
        use tokio::sync::RwLock;
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("plain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            format!("[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n[protocols]\nsupported = [\"rcon\"]\nrcon_port = {port}\n[commands]\nfailure_patterns = ['^ran: (?P<reason>bad)', '^ran: worse']\n"),
        )
        .unwrap();
        std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), tmp.path().join("instances").to_str().unwrap());
        sup.initialize().await.unwrap();
        let inst = crate::instance::ServerInstance::new("srv", "plain");
        let id = inst.id.clone();
        sup.instance_store.add(inst.clone()).unwrap();
        sup.tracker.track(&id, std::process::id());
        sup.ensure_rcon_access(&inst).unwrap();
        let access = crate::protocol::rcon::load(&sup.instance_store.instance_dir(&id)).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let _seen = crate::protocol::rcon::fake_server_on(port, &access.password).await;
        let run = |line: &str| {
            let (state, id) = (state.clone(), id.clone());
            let req = CommandRequest { command: line.into(), args: Value::Null };
            async move { crate::ipc::internal::InternalResponse::from(run_command(&id, &state, req).await).body }
        };
        assert_eq!(run("bad").await["rejected"], json!({ "reason": "bad" }));
        assert_eq!(run("worse").await["rejected"], json!({ "reason": null }));
        assert!(run("fine").await.get("rejected").is_none());
        // 예약 실행기·공지·자동 강퇴가 쓰는 길도 거절을 실패로 본다
        assert_eq!(crate::service::backup::run_command(&state, &id, "bad", Value::Null).await, Err("command_failed".to_string()));
        assert_eq!(crate::service::backup::run_command(&state, &id, "fine", Value::Null).await, Ok(()));
    }

    /// 팔레트는 지금 보낼 수 있는 명령만 보여준다: 목록의 `ready`가 실제 실행 경로(`run_command`)와 같은 판정이어야 한다
    #[test]
    fn a_command_is_ready_only_when_its_route_can_take_it_now() {
        // 콘솔이 붙어 있으면(stdin) 어떤 방식이든 보낼 수 있다
        assert!(command_ready(Some("console"), true, true, false));
        // 꺼진 서버: 모듈·REST·콘솔 명령 모두 못 보낸다
        for method in [None, Some("module"), Some("rest"), Some("console"), Some("rcon")] {
            assert!(!command_ready(method, false, false, true), "{method:?}");
        }
        // 켜져 있어도 콘솔 명령은 RCON 경로가 있어야 한다 (없으면 no_command_path)
        assert!(command_ready(Some("console"), true, false, true));
        assert!(!command_ready(Some("console"), true, false, false));
        assert!(!command_ready(Some("rcon"), true, false, false));
        // REST·모듈 명령은 켜져 있으면 된다
        assert!(command_ready(Some("rest"), true, false, false));
        assert!(command_ready(None, true, false, false));
    }

    #[test]
    fn module_error_text_follows_the_gui_language() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("locales")).unwrap();
        std::fs::write(dir.path().join("locales/ko.json"), r#"{"errors": {"server_not_running": "서버가 꺼져 있어요", "timeout": {"detail": "x"}}}"#).unwrap();
        let metadata = crate::module_loader::parse_module_toml(
            "[module]\nname = \"m\"\nversion = \"1\"\nentry = \"lifecycle.py\"\n[errors]\nserver_not_running = \"Server is off\"\ntimeout = \"Timed out\"\n",
        )
        .unwrap();
        let module = crate::module_loader::LoadedModule { metadata: std::sync::Arc::new(metadata), path: dir.path().to_string_lossy().into(), source: dir.path().to_string_lossy().into() };

        let ko = module_errors(&module, "ko");
        assert_eq!(ko["server_not_running"], "서버가 꺼져 있어요");
        // 번역이 없거나 문자열이 아니면 module.toml 문구
        assert_eq!(ko["timeout"], "Timed out");
        assert_eq!(module_errors(&module, "ja")["server_not_running"], "Server is off");
    }

    async fn server_for(protocols: &str, port: u16, managed: bool) -> (IPCServer, String, tempfile::TempDir) {
        use std::sync::Arc;
        use tokio::sync::RwLock;
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("plain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            format!("[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n[protocols]\nsupported = {protocols}\nrcon_port = {port}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        let instances = tmp.path().join("instances");
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), instances.to_str().unwrap());
        sup.initialize().await.unwrap();
        let mut inst = crate::instance::ServerInstance::new("srv", "plain");
        if !managed {
            inst.module_settings.insert("managed_start".into(), json!(false));
        }
        let id = inst.id.clone();
        sup.instance_store.add(inst.clone()).unwrap();
        sup.tracker.track(&id, std::process::id());
        // 시작이 하는 준비: 접속 정보를 만들고 모듈 config에 싣는다
        sup.ensure_rcon_access(&inst).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        (state, id, tmp)
    }

    #[tokio::test]
    async fn stdin_waits_for_the_same_process_without_holding_the_supervisor() {
        use crate::supervisor::managed_process::run_dir;
        use futures_util::FutureExt;
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (state, id, tmp) = server_for(r#"["stdin"]"#, port, true).await;
        let run = run_dir(tmp.path());
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("token"), "test").unwrap();
        let log = tmp.path().join("session.log");
        std::fs::write(&log, "old\n").unwrap();
        let pid = std::process::id();
        let info = saba_runner::RunnerInfo { runner_pid: pid, pid, port, log: log.clone(), started_at: saba_runner::now(), cwd: None, format: saba_runner::RUNNER_FORMAT };
        saba_runner::write_json(&saba_runner::runner_file(&run), &info).unwrap();
        let proc = ManagedProcess::attach_runner(tmp.path(), None).await.unwrap();
        state.supervisor.read().await.managed_store.insert(&id, proc).await;

        // 한 번만 진행하면 입력은 대기열에 있고, 같은 런타임의 전달 작업은 아직 실행 전이다.
        let payload = json!({ "command": "status" });
        let request = rcon_for(&state.supervisor, &id, &payload);
        tokio::pin!(request);
        assert!(request.as_mut().now_or_never().is_none());
        let sup = state.supervisor.try_write().expect("stdin delivery blocked the supervisor");
        let proc = sup.managed_store.remove(&id).await.unwrap();
        drop(sup);
        assert_eq!(proc.get_recent_console(1).await[0].content, "status");
        std::fs::OpenOptions::new().append(true).open(log).unwrap().write_all(b"status\nanswer\nanswer\n").unwrap();
        let result = request.await.unwrap();
        assert_eq!(result["message"], "Sent to stdin: status");
        assert_eq!(result["data"], json!({ "executed": "status", "response": "answer\nanswer" }));
    }

    /// RCON만 받는 모듈: 시작 때 만든 접속 정보로 127.0.0.1 RCON에 명령을 보낸다. stdin도 받는 모듈은 관리형 시작이면 RCON을 쓰지 않고,
    /// 관리형 시작을 끄면(콘솔 stdin 없음) RCON으로 보낸다
    #[tokio::test]
    async fn commands_reach_a_server_that_only_speaks_rcon() {
        let body = |r: Outcome| async move {
            let r = crate::ipc::internal::InternalResponse::from(r);
            (r.status, r.body)
        };
        let request = |line: &str| CommandRequest { command: line.into(), args: Value::Null };

        // 포트를 먼저 정해야 module.toml에 쓸 수 있다: 비밀번호는 데몬이 만든 것을 읽어 같은 포트에 서버를 띄운다
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let (state, id, _tmp) = server_for("[\"rcon\"]", port, true).await;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id);
        let access = crate::protocol::rcon::load(&dir).expect("access is prepared for an rcon-only module");
        assert_eq!(access.port, port);
        let mut cfg = serde_json::Map::new();
        cfg.insert("rcon_password".into(), json!("from-settings"));
        let inst = state.supervisor.read().await.instance_store.get(&id).cloned().unwrap();
        crate::supervisor::Supervisor::insert_instance_fields(&mut cfg, &inst, &dir);
        assert_eq!(cfg["rcon_password"], json!(access.password), "the module writes the daemon's password into the game config");

        let seen = crate::protocol::rcon::fake_server_on(port, &access.password).await;
        let (status, reply) = body(run_command(&id, &state, request("say hi")).await).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["protocol"], "rcon");
        assert_eq!(reply["data"]["response"], "ran: say hi");
        assert_eq!(seen.lock().unwrap().as_slice(), ["say hi"]);
        assert!(!reply.to_string().contains(&access.password));

        // 꺼진 서버에 직접 부른 /rcon: 접속을 시도하지 않고 409
        state.supervisor.read().await.tracker.untrack(&id);
        let (status, reply) = body(rcon_for(&state.supervisor, &id, &json!({ "command": "say hi" })).await).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(reply["error_code"], "server_not_running");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // stdin도 받는 모듈: RCON 접속 정보를 만들지 않고, 콘솔이 없으면 예전처럼 409
        let (state, id, _tmp2) = server_for("[\"stdin\", \"rcon\"]", port, true).await;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id);
        assert!(crate::protocol::rcon::load(&dir).is_none());
        let (status, reply) = body(rcon_for(&state.supervisor, &id, &json!({ "command": "say hi" })).await).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(reply["error_code"], "no_command_path");
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing more went over RCON");

        // 관리형 시작을 끈 stdin 모듈: 콘솔이 없으니 접속 정보를 만들고, 명령·모듈 HOST 콘솔 한 줄이 RCON으로 간다
        // 앞 시험 서버가 아직 그 포트를 쥐고 있다: 새 포트를 쓴다
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let (state, id, _tmp3) = server_for("[\"stdin\", \"rcon\"]", port, false).await;
        let dir = state.supervisor.read().await.instance_store.instance_dir(&id);
        let access = crate::protocol::rcon::load(&dir).expect("access is prepared when managed start is off");
        let seen = crate::protocol::rcon::fake_server_on(port, &access.password).await;
        let (status, reply) = body(run_command(&id, &state, request("list")).await).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["protocol"], "rcon");
        let (status, reply) = body(stdin_for(&state.supervisor, &id, &json!({ "command": "save-all" })).await).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["protocol"], "rcon");
        assert_eq!(seen.lock().unwrap().as_slice(), ["list", "save-all"]);

        // 켜진 동안 관리형 시작을 다시 켜도(재시작 필요) 지금 서버는 RCON으로 받는다
        let mut inst = state.supervisor.read().await.instance_store.get(&id).cloned().unwrap();
        inst.module_settings.insert("managed_start".into(), json!(true));
        state.supervisor.write().await.instance_store.update(&id, inst.clone()).unwrap();
        let (status, reply) = body(run_command(&id, &state, request("list")).await).await;
        assert_eq!((status, reply["protocol"].as_str()), (StatusCode::OK, Some("rcon")), "{reply}");
        // 다음 시작 준비에서 접속 정보를 지운다
        state.supervisor.read().await.ensure_rcon_access(&inst).unwrap();
        assert!(crate::protocol::rcon::load(&dir).is_none());
    }

    /// 꺼진 서버의 명령 목록: 모듈 명령은 ready=false
    #[tokio::test]
    async fn the_command_list_marks_module_commands_of_a_stopped_server_not_ready() {
        use std::sync::Arc;
        use tokio::sync::RwLock;
        let tmp = tempfile::tempdir().unwrap();
        let modules = tmp.path().join("modules");
        let dir = modules.join("plain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            "[module]\nschema_version = 1\nname = \"plain\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n[[commands.fields]]\nname = \"say\"\nlabel = \"Say\"\nmethod = \"rest\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("lifecycle.py"), "").unwrap();
        let instances = tmp.path().join("instances");
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(modules.to_str().unwrap(), instances.to_str().unwrap());
        sup.initialize().await.unwrap();
        let inst = crate::instance::ServerInstance::new("srv", "plain");
        let id = inst.id.clone();
        sup.instance_store.add(inst).unwrap();
        let state = IPCServer::new(Arc::new(RwLock::new(sup)), "127.0.0.1:0", crate::daemon_log::DaemonLogBuffer::new());
        let body = list(&state, &id).await.unwrap();
        let say = body["commands"].as_array().unwrap().iter().find(|c| c["name"] == "say").expect("say listed").clone();
        assert_eq!(say["ready"], json!(false), "{body}");
    }
}
