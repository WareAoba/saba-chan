//! CLI 실패의 종류와 종료 코드
//!
//! 0 성공 · 1 실패 · 2 사용법 오류 · 3 데몬에 연결할 수 없음 · 4 대상 없음 · 130 사용자가 취소

use serde_json::{json, Value};
use std::fmt;

/// 종료 코드와 그때 `error.code`에 오는 값. 1에는 데몬이 준 `error_code`도 온다 (`help --json`에 싣는다)
pub const EXIT_CODES: &[(i32, &[&str])] = &[
    (0, &[]),
    (1, &["failed", "partial"]),
    (2, &["usage", "ambiguous", "needs_confirm"]),
    (3, &["daemon_unreachable"]),
    (4, &["not_found"]),
    (130, &["cancelled"]),
];

#[derive(Debug, Clone)]
pub enum CliError {
    /// 데몬이 꺼져 있거나 포트가 다르다
    DaemonDown {
        url: String,
    },
    /// 데몬이 실패로 답했다 (HTTP 오류, 또는 200인데 `ok`/`success`가 false)
    Api {
        status: u16,
        code: Option<String>,
        message: String,
        body: Value,
    },
    /// 이름으로 찾지 못했다. `suggestions`는 비슷한 이름
    NotFound {
        what: String,
        query: String,
        suggestions: Vec<String>,
    },
    /// 여러 개가 맞는데 고를 수 없는 상황 (비대화형)
    Ambiguous {
        what: String,
        query: String,
        candidates: Vec<String>,
    },
    /// 입력이 모자라거나 틀렸다
    Usage(String),
    /// 확인 질문을 물을 수 없다 (비대화형). 사람에게 물어 동의를 받았으면 같은 명령에 `--yes`를 붙인다.
    /// `question`은 묻던 말 (로컬 에이전트가 사람에게 그대로 묻는다, `mcp`)
    NeedsConfirm { message: String, question: String },
    Cancelled,
    Failed(String),
    /// 일부만 됐다. `data`는 JSON 출력에 그대로 싣는 결과 (`{updated, failed}` 등)
    Partial {
        message: String,
        data: Value,
    },
}

impl CliError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CliError::DaemonDown { .. } => 3,
            CliError::NotFound { .. } => 4,
            CliError::Usage(_) | CliError::Ambiguous { .. } | CliError::NeedsConfirm { .. } => 2,
            CliError::Cancelled => 130,
            CliError::Api { .. } | CliError::Failed(_) | CliError::Partial { .. } => 1,
        }
    }

    pub fn code(&self) -> String {
        match self {
            CliError::DaemonDown { .. } => "daemon_unreachable".into(),
            CliError::Api { code, status, .. } => code.clone().unwrap_or_else(|| format!("http_{}", status)),
            CliError::NotFound { .. } => "not_found".into(),
            CliError::Ambiguous { .. } => "ambiguous".into(),
            CliError::Usage(_) => "usage".into(),
            CliError::NeedsConfirm { .. } => "needs_confirm".into(),
            CliError::Cancelled => "cancelled".into(),
            CliError::Failed(_) => "failed".into(),
            CliError::Partial { .. } => "partial".into(),
        }
    }

    /// 사람에게 보여 줄 다음 행동 한 줄
    pub fn hint(&self) -> Option<String> {
        match self {
            CliError::DaemonDown { .. } => Some(t!("err.daemon_down_hint")),
            CliError::NotFound { suggestions, .. } if !suggestions.is_empty() => {
                Some(t!("err.did_you_mean", names = suggestions.join(", ")))
            }
            CliError::Ambiguous { candidates, .. } => Some(t!("err.ambiguous_hint", names = candidates.join(", "))),
            CliError::Api { code, body, .. } => {
                let code = code.as_deref().unwrap_or_default();
                // 머리 문구로 쓴 안내는 다시 적지 않는다
                let guidance = if localized_headline(code) { None } else { api_hint(code, body) };
                let hints: Vec<String> = guidance
                    .into_iter()
                    .chain(consent_hint(code, body))
                    .chain(kept_backups(body))
                    .collect();
                (!hints.is_empty()).then(|| hints.join("\n  "))
            }
            _ => None,
        }
    }

    /// 사람에게 보일 첫 줄. 데몬이 영어 고정 문구만 주는 오류는 그 코드의 현지화 안내로 바꾼다 (기계용 출력은 `to_string`)
    pub fn headline(&self) -> String {
        if let CliError::Api { code: Some(code), body, .. } = self
            && localized_headline(code)
            && let Some(text) = api_hint(code, body)
        {
            return text;
        }
        self.to_string()
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "ok": false, "error": self.to_string(), "error_code": self.code() });
        match self {
            CliError::Api { status, body, .. } => {
                v["status"] = json!(status);
                v["response"] = body.clone();
            }
            CliError::NotFound { suggestions, .. } => v["suggestions"] = json!(suggestions),
            CliError::Ambiguous { candidates, .. } => v["candidates"] = json!(candidates),
            CliError::NeedsConfirm { question, .. } => v["question"] = json!(question),
            CliError::Partial { data, .. } => {
                for (k, x) in data.as_object().into_iter().flatten() {
                    v[k] = x.clone();
                }
            }
            _ => {}
        }
        v
    }
}

/// 실패한 설치가 되돌리지 못한 파일과 남긴 사본 (`restore_failed`·`kept_backups`는 같은 순서, 오류 코드와 상관없이 온다)
fn kept_backups(body: &Value) -> Option<String> {
    let names = |key: &str| body.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let pairs: Vec<String> = names("restore_failed")
        .iter()
        .zip(names("kept_backups").iter())
        .filter_map(|(f, b)| Some(format!("{} → {}", f.as_str()?, b.as_str()?)))
        .collect();
    (!pairs.is_empty()).then(|| t!("err.hint.kept_backups", files = pairs.join(", ")))
}

/// 사바쨩 버전이 모자라 거절된 응답을 "업데이트가 필요해요" 문구로. 그런 거절이 아니면 None (GUI `utils/updateRequired.ts`와 같은 규칙).
/// 요구 버전은 데몬이 `required_core`로 싣는다.
/// 릴레이(`agent_too_old`·`AGENT_TOO_OLD` + minVersion), 모듈(saba-core 의존성·더 새 스키마), 익스텐션(min_app_version·saba-core 의존성).
/// `name`이 비면 응답의 `module`·`extension`을 쓴다
pub fn update_required(body: &Value, name: &str) -> Option<String> {
    let s = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or_default();
    let version = |requirement: &str| match requirement.trim().trim_start_matches(">=").trim() {
        "" => "?".to_string(),
        v => v.to_string(),
    };
    let required = || version(s("required_core"));
    let name = if name.is_empty() { [s("module"), s("extension")].into_iter().find(|n| !n.is_empty()).unwrap_or_default() } else { name };
    if s("lastErrorCode") == "agent_too_old" || s("error").eq_ignore_ascii_case("AGENT_TOO_OLD") {
        return Some(t!("update_required.relay", version = version(s("minVersion"))));
    }
    match s("error_code") {
        // 사바쨩이 모자란 거절에만 `required_core`가 있다 (다른 의존성이 모자란 거절은 아니다)
        "module_dependency_unsatisfied" if !s("required_core").is_empty() => Some(t!("update_required.module", name = name, version = required())),
        "module_schema_unsupported" => Some(t!("update_required.module_newer", name = name)),
        "app_version_unsatisfied" => Some(t!("update_required.extension", name = name, version = required())),
        "component_version_unsatisfied" if !s("required_core").is_empty() => {
            Some(t!("update_required.extension", name = name, version = required()))
        }
        _ => None,
    }
}

/// 데몬이 영어 고정 문구만 주는 오류 코드: 사람에게는 코드의 현지화 안내를 첫 줄로 보인다
fn localized_headline(code: &str) -> bool {
    matches!(
        code,
        "isolation_unsupported"
            | "memory_limit_unsupported"
            | "command_failed"
            | "backup_save_unconfirmed"
            | "backup_save_rejected"
            | "backup_offline_required"
            | "command_unavailable"
            | "invalid_argument"
    )
}

/// 격리 없이 돌리는 동의로 풀리는 오류면 그 명령 (`component`: `module-<id>`·`ext-<id>`)
fn consent_hint(code: &str, body: &Value) -> Option<String> {
    let component = body.get("component").and_then(Value::as_str).filter(|c| !c.is_empty())?;
    (code == "isolation_unsupported").then(|| t!("err.hint.sandbox_allow", component = component))
}

/// 데몬 오류 코드별 안내. 새 코드는 여기 한 줄.
pub fn api_hint(code: &str, body: &Value) -> Option<String> {
    if code == "isolation_unsupported" {
        return crate::i18n::try_t("sandbox.isolation_unsupported.message")
            .or_else(|| crate::i18n::try_t("module_errors.isolation_unsupported"));
    }
    if let Some(text) = crate::i18n::try_t(&format!("module_errors.{code}")) {
        return Some(text);
    }
    let list = |key: &str| {
        body.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    };
    // 최소 판(`MIN_REMOTE_DAEMON`)보다 낮은 원격 데몬: 이 PC의 데몬이 중계하지 않았다
    if code == "remote_too_old" {
        return Some(format!("{} ({})", t!("update_required.title"), body["min_version"].as_str().unwrap_or("?")));
    }
    // 원격 데몬이 PC 전용 칸을 거절했으면 막힌 칸 이름을 함께 보인다
    if code == "remote_field_blocked" {
        return Some(t!("remote.connect_error.remote_field_blocked", fields = list("fields")));
    }
    if let Some(text) = crate::i18n::try_t(&format!("remote.connect_error.{code}")) {
        return Some(text);
    }
    match code {
        "extension_required" => Some(t!("err.hint.extension_required", ids = list("missing_extensions"))),
        "extension_not_verified" => Some(t!("err.hint.extension_not_verified", ids = list("unverified_extensions"))),
        "module_dependency_unsatisfied" => {
            // 항목 꼴: "ext-steamcmd >=1.0.0 (not installed)"
            let deps: Vec<&str> = body
                .get("missing_dependencies")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let ext = |missing: bool| {
                deps.iter()
                    .filter(|d| d.ends_with("(not installed)") == missing)
                    .filter_map(|d| d.split_whitespace().next()?.strip_prefix("ext-"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let (install, old) = (ext(true), ext(false));
            let mut hints = Vec::new();
            if !install.is_empty() {
                hints.push(t!("err.hint.extension_required", ids = install));
            }
            if !old.is_empty() || deps.iter().any(|d| d.starts_with("saba-core")) {
                hints.push(t!("err.hint.dependency_outdated"));
            }
            (!hints.is_empty()).then(|| hints.join("\n  "))
        }
        "port_conflict" => {
            let mut lines: Vec<String> = body
                .get("conflicts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            lines.push(t!("err.hint.port_conflict"));
            Some(lines.join("\n  "))
        }
        // 가져오기 "옮기기"가 폴더를 옮기지 못했다 (아무것도 만들지 않았다)
        "move_cross_volume" => Some(t!("err.hint.move_cross_volume")),
        "move_in_use" => Some(t!("err.hint.move_in_use")),
        "move_failed" | "source_missing" | "destination_exists" => Some(t!("err.hint.move_failed")),
        "server_not_running" => Some(t!("err.hint.server_not_running")),
        "server_running" => Some(t!("err.hint.server_running")),
        "invalid_name" => Some(t!("err.hint.invalid_name")),
        "rcon_unreachable" => Some(t!("err.hint.rcon_unreachable")),
        "rcon_auth_failed" => Some(t!("err.hint.rcon_auth_failed")),
        "rcon_timeout" => Some(t!("err.hint.rcon_timeout")),
        "rcon_failed" => Some(t!("err.hint.rcon_failed")),
        "node_token_missing" | "not_paired" | "node_not_found" | "missing_token" | "invalid_token" | "invalid_token_format" => Some(t!("err.hint.node_token_missing")),
        // 모듈이 실행 파일을 못 찾음: executable_not_found, 옛 모듈은 server_jar_not_found
        "executable_missing" | "executable_not_found" | "server_jar_not_found" => Some(t!("err.hint.executable_missing")),
        "update_unsupported" => Some(t!("err.hint.update_unsupported")),
        // 모듈·익스텐션 판 고르기 (`update pin`·`unpin`)
        "relay_unreachable" | "download_failed" | "verify_failed" | "requires_unmet" => crate::i18n::try_t(&format!("err.hint.{code}")),
        "module_modified" | "extension_modified" => Some(t!("err.hint.addon_modified")),
        "module_unverified" | "extension_unverified" => Some(t!("err.hint.addon_unverified")),
        "backup_unsupported" => Some(t!("err.hint.backup_unsupported")),
        // 서버가 도는 PC의 OS가 메모리 상한을 걸 수 없다 (러너는 Windows Job으로만 건다)
        "memory_limit_unsupported" => Some(t!("err.hint.memory_limit_unsupported")),
        "nothing_to_back_up" => Some(t!("err.hint.nothing_to_back_up")),
        "backup_busy" => Some(t!("err.hint.backup_busy")),
        "import_not_backup" | "import_damaged" | "import_other_module" | "export_old_backup" => crate::i18n::try_t(&format!("err.hint.{code}")),
        // 켜진 서버가 쥐고 있는 파일 (`file`: 그 이름)
        "backup_file_locked" => Some(t!("err.hint.backup_file_locked", file = body.get("file").and_then(Value::as_str).unwrap_or("?"))),
        "backup_disk_full" => Some(t!("err.hint.backup_disk_full")),
        "autosave_not_resumed" => Some(t!("err.hint.autosave_not_resumed")),
        "backup_failed_autosave_off" => Some(t!("err.hint.backup_failed_autosave_off")),
        "command_unavailable" => body["reason"]
            .as_str()
            .and_then(|reason| crate::i18n::try_t(&format!("run.reason.{reason}")))
            .or_else(|| Some(t!("run.unavailable"))),
        "invalid_argument" if matches!(body["rule"].as_str(), Some("pattern" | "quote" | "one_word")) => body["field"]
            .as_str()
            .map(|label| t!("run.invalid_format", label = label)),
        "command_failed" => {
            let reason = body
                .pointer("/rejected/reason")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && body["sensitive"] != true);
            Some(match reason {
                Some(text) => format!(
                    "{} · {}",
                    t!("run.rejected"),
                    crate::cmd::console::strip_terminal_controls(text)
                ),
                None => t!("run.rejected"),
            })
        }
        "backup_offline_required" => Some(t!("err.hint.backup_offline_required")),
        "backup_save_rejected" => Some(t!("err.hint.backup_save_rejected")),
        "backup_save_unconfirmed" => Some(t!("err.hint.backup_save_unconfirmed")),
        // 켜진 서버를 묶는 사이 서버가 꺼져 그 백업을 지웠다
        "backup_server_stopped" => Some(t!("err.hint.backup_server_stopped")),
        "snapshot_not_found" => Some(t!("err.hint.snapshot_not_found")),
        // 설치 전 실행 파일 백업을 못 해 모듈을 부르지 않았다 (`file`: 그 파일 이름. 백업 만들기의 backup_failed에는 없다)
        "backup_failed" => body.get("file").and_then(Value::as_str).map(|f| t!("err.hint.install_backup_failed", file = f)),
        "no_command_path" => Some(t!("err.hint.no_command_path")),
        "invalid_relay_url" => Some(t!("err.hint.invalid_relay_url")),
        "agent_too_old" | "module_schema_unsupported" | "app_version_unsatisfied" => Some(t!("err.hint.agent_too_old")),
        "component_version_unsatisfied" => update_required(body, "").map(|_| t!("err.hint.agent_too_old")),
        "module_busy" => Some(t!("err.hint.module_busy")),
        "module_in_use" => Some(t!("err.hint.module_in_use")),
        // 켜진 서버가 쓰는 익스텐션은 바꾸거나 지우지 않는다 (`extension install`·`remove`)
        "in_use" => Some(t!("err.hint.extension_in_use")),
        "port_check_busy" => Some(t!("err.hint.port_check_busy")),
        // 폴더 옮기기 (`/api/system/paths/move`)
        c if c.starts_with("paths_") => crate::i18n::try_t(&format!("err.hint.{}", c)),
        // 로그인할 때 자동 실행 (`/api/system/autostart`)
        c if c.starts_with("autostart_") => crate::i18n::try_t(&format!("err.hint.{}", c)),
        // 포트·서버별 네트워크 권한 (`/api/system/net-trace/grant`·`/revoke`)
        c if c.starts_with("net_trace_") => crate::i18n::try_t(&format!("err.hint.{}", c)),
        "schedule_changed" => Some(t!("err.hint.schedule_changed")),
        "not_supported" => Some(t!("err.hint.not_supported")),
        "invalid_command" => Some(t!("err.hint.invalid_command")),
        // `details: [{field, reason, word?, conflictWith?}]` — 칸마다 한 줄
        "validation_failed" => {
            let lines: Vec<String> = body
                .get("details")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|d| {
                    let get = |k: &str| d.get(k).and_then(Value::as_str);
                    let field = get("field")?;
                    let reason = get("reason").unwrap_or_default();
                    let text = crate::i18n::try_t(&format!("err.hint.word.{}", reason)).unwrap_or_else(|| reason.to_string());
                    let mut line = match get("word") {
                        Some(w) => format!("{} \"{}\": {}", field, w, text),
                        None => format!("{}: {}", field, text),
                    };
                    if let Some(w) = get("conflictWith") {
                        line = format!("{} ({})", line, t!("err.hint.conflict_with", name = w));
                    }
                    Some(line)
                })
                .collect();
            (!lines.is_empty()).then(|| lines.join("\n  "))
        }
        _ => None,
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::DaemonDown { url } => write!(f, "{}", t!("err.daemon_down", url = url)),
            CliError::Api { message, .. } => write!(f, "{}", message),
            CliError::NotFound { what, query, .. } => write!(f, "{}", t!("err.not_found", what = what, query = query)),
            CliError::Ambiguous { what, query, .. } => write!(f, "{}", t!("err.ambiguous", what = what, query = query)),
            CliError::Usage(m) | CliError::Failed(m) | CliError::Partial { message: m, .. } | CliError::NeedsConfirm { message: m, .. } => {
                write!(f, "{}", m)
            }
            CliError::Cancelled => write!(f, "{}", t!("err.cancelled")),
        }
    }
}

impl std::error::Error for CliError {}

pub type Result<T> = std::result::Result<T, anyhow::Error>;

pub fn usage(msg: impl Into<String>) -> anyhow::Error {
    CliError::Usage(msg.into()).into()
}

pub fn failed(msg: impl Into<String>) -> anyhow::Error {
    CliError::Failed(msg.into()).into()
}

/// anyhow 오류에서 CliError를 꺼낸다 (없으면 일반 실패로 감싼다)
pub fn classify(err: &anyhow::Error) -> std::borrow::Cow<'_, CliError> {
    match err.downcast_ref::<CliError>() {
        Some(e) => std::borrow::Cow::Borrowed(e),
        None => std::borrow::Cow::Owned(CliError::Failed(format!("{:#}", err))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.1.14-beta.2~ 데몬은 요구 버전을 `required_core`로 싣는다. 문구 꼴과 상관없이 안내한다
    #[test]
    fn update_required_reads_the_required_core_version() {
        crate::i18n::init("en");
        let module = update_required(&json!({ "error_code": "module_dependency_unsatisfied", "required_core": "0.2.0", "missing_dependencies": ["core needs 0.2"] }), "mc").unwrap();
        assert!(module.contains("0.2.0"), "{module}");
        let ext = update_required(&json!({ "error_code": "component_version_unsatisfied", "related": ["saba-core"], "required_core": "0.3.0" }), "x").unwrap();
        assert!(ext.contains("0.3.0"), "{ext}");
    }

    #[test]
    fn isolation_unsupported_reads_in_the_users_language_with_the_consent_command() {
        crate::i18n::init("en");
        let body = json!({"error_code": "isolation_unsupported", "module": "palworld", "function": "get_launch_command", "component": "module-palworld"});
        let err = CliError::Api { status: 200, code: Some("isolation_unsupported".into()), message: "This operating system cannot isolate".into(), body };
        assert_eq!(err.headline(), crate::i18n::try_t("sandbox.isolation_unsupported.message").unwrap());
        let hint = err.hint().unwrap_or_default();
        assert!(hint.contains("sandbox allow module-palworld"), "{hint}");
        assert!(!hint.contains(&err.headline()), "{hint}");
        // 기계용 출력은 데몬 문구 그대로
        assert_eq!(err.to_json()["error"], "This operating system cannot isolate");
    }

    /// 서버가 도는 PC의 OS가 메모리 상한을 걸 수 없어 데몬이 저장하지 않은 것은 첫 줄부터 사용자 언어로 보인다
    #[test]
    fn an_unsupported_memory_limit_reads_in_the_users_language() {
        crate::i18n::init("en");
        let message = "memory_limit_mb is only enforced on Windows; this daemon's OS cannot apply it";
        let body = json!({"error_code": "memory_limit_unsupported", "error": message, "fields": [{"field": "memory_limit_mb"}]});
        let err = CliError::Api { status: 422, code: Some("memory_limit_unsupported".into()), message: message.into(), body };
        assert_eq!(err.headline(), crate::i18n::try_t("err.hint.memory_limit_unsupported").unwrap());
        assert_eq!(err.hint(), None, "the guidance is not repeated under the headline");
        for lang in ["en", "ko"] {
            assert!(crate::i18n::try_t_in(lang, "err.hint.memory_limit_unsupported").is_some(), "{lang}");
        }
    }

    #[test]
    fn isolation_unsupported_uses_the_sandbox_guidance() {
        crate::i18n::init("en");
        for lang in ["en", "ko"] {
            assert!(crate::i18n::try_t_in(lang, "sandbox.isolation_unsupported.message").is_some(), "{lang}");
        }
        assert_eq!(api_hint("isolation_unsupported", &json!({})), crate::i18n::try_t("sandbox.isolation_unsupported.message"));
    }

    #[test]
    fn module_call_failures_have_localized_guidance() {
        crate::i18n::init("en");
        for code in ["module_timeout", "module_execution_failed", "module_crashed", "module_bad_output", "module_output_too_large", "module_path_outside", "module_exception", "isolation_unsupported"] {
            let hint = api_hint(code, &json!({})).unwrap_or_default();
            assert!(!hint.is_empty() && !hint.contains("module_errors."), "{code}: {hint}");
            for lang in ["en", "ko"] {
                assert!(crate::i18n::try_t_in(lang, &format!("module_errors.{code}")).is_some(), "{lang}: {code}");
            }
        }
    }

    /// 원격 포트가 거절한 요청도 코드 대신 문구로 보인다 (GUI `remote_daemon.err_*`와 같은 코드)
    #[test]
    fn remote_port_refusals_have_localized_guidance() {
        crate::i18n::init("en");
        for code in ["remote_bad_path", "remote_unauthorized", "remote_local_only", "remote_field_blocked"] {
            assert!(api_hint(code, &json!({})).is_some(), "{code}");
            for lang in ["en", "ko"] {
                assert!(crate::i18n::try_t_in(lang, &format!("remote.connect_error.{code}")).is_some(), "{lang}: {code}");
            }
        }
    }

    /// 최소 판보다 낮은 원격 데몬은 업데이트가 필요하다고 그 판과 함께 보인다
    #[test]
    fn a_remote_daemon_below_the_minimum_needs_an_update() {
        crate::i18n::init("en");
        let hint = api_hint("remote_too_old", &json!({ "min_version": "0.1.14-beta.2" })).unwrap();
        assert!(hint.contains(&t!("update_required.title")) && hint.contains("0.1.14-beta.2"), "{hint}");
    }

    /// PC 전용 칸 거절은 막힌 칸 이름을 보인다
    #[test]
    fn a_pc_only_field_refusal_names_the_fields() {
        crate::i18n::init("en");
        let hint = api_hint("remote_field_blocked", &json!({ "fields": ["executable_path", "java_path"] })).unwrap();
        assert!(hint.contains("executable_path java_path") && !hint.contains("{{"), "{hint}");
    }

    /// 데몬이 거절한 릴레이 주소는 쓸 수 있는 주소를 알려 준다
    #[test]
    fn a_refused_relay_url_says_which_addresses_are_allowed() {
        crate::i18n::init("en");
        let hint = api_hint("invalid_relay_url", &json!({})).unwrap();
        assert!(hint.contains("https://") && hint.contains("localhost"), "{}", hint);
    }

    /// 모듈 설치·삭제가 겹치거나 권한 키 모양이 틀리면 원문 코드 대신 할 일을 알려 준다
    #[test]
    fn busy_modules_and_malformed_command_keys_get_a_hint() {
        crate::i18n::init("en");
        for code in ["module_busy", "module_in_use", "in_use", "invalid_command", "not_supported", "schedule_changed"] {
            let hint = api_hint(code, &json!({})).unwrap_or_default();
            assert!(!hint.is_empty() && !hint.contains("err.hint"), "{}: {}", code, hint);
        }
        // 언어는 다른 시험이 먼저 정할 수 있어 모양만 본다
        assert!(api_hint("invalid_command", &json!({})).unwrap().contains(">/<"));
    }

    /// 가져오기 "옮기기"가 폴더를 옮기지 못하면(다른 드라이브, 켜진 서버) 원문 코드 대신 할 일을 알려 준다
    #[test]
    fn a_refused_move_tells_what_to_do() {
        crate::i18n::init("en");
        for code in ["move_cross_volume", "move_in_use", "move_failed", "source_missing", "destination_exists"] {
            let hint = api_hint(code, &json!({})).unwrap_or_default();
            assert!(!hint.is_empty() && !hint.contains("err.hint"), "{}: {}", code, hint);
        }
    }

    /// RCON만 받는 서버의 명령 실패는 데몬 영어 문구만 남기지 않고 할 일을 알려 준다
    #[test]
    fn rcon_failures_say_what_to_do() {
        crate::i18n::init("en");
        for code in ["rcon_unreachable", "rcon_auth_failed", "rcon_timeout", "rcon_failed"] {
            let hint = api_hint(code, &json!({ "protocol": "rcon" })).unwrap_or_default();
            assert!(!hint.is_empty() && !hint.contains("err.hint"), "{}: {}", code, hint);
        }
        // 시간 초과는 서버가 이미 실행했을 수 있다: 다시 보내라고 하지 않고 콘솔에서 확인하게 한다 (지급·차단이 두 번 되지 않게)
        let hint = api_hint("rcon_timeout", &json!({ "protocol": "rcon" })).unwrap();
        assert!(hint.contains("saba-chan-cli console") && !hint.to_lowercase().contains("try again"), "{}", hint);
    }

    /// `help --json`의 종료 코드 표가 실제 종료 코드와 맞는다
    #[test]
    fn exit_code_table_matches_every_error() {
        let all = [
            CliError::DaemonDown { url: String::new() },
            CliError::NotFound { what: String::new(), query: String::new(), suggestions: vec![] },
            CliError::Ambiguous { what: String::new(), query: String::new(), candidates: vec![] },
            CliError::Usage(String::new()),
            CliError::NeedsConfirm { message: String::new(), question: String::new() },
            CliError::Cancelled,
            CliError::Failed(String::new()),
            CliError::Partial { message: String::new(), data: json!({}) },
        ];
        for e in all {
            let row = EXIT_CODES.iter().find(|(exit, _)| *exit == e.exit_code()).unwrap();
            assert!(row.1.contains(&e.code().as_str()), "{} not listed under {}", e.code(), row.0);
        }
        let api = CliError::Api { status: 409, code: Some("backup_busy".into()), message: String::new(), body: json!({}) };
        assert_eq!(api.exit_code(), 1);
    }

    /// 설치 전 백업을 못 해 설치하지 않았으면 어느 파일인지, 되돌리지 못한 파일은 남긴 사본 이름을 알린다
    #[test]
    fn a_failed_install_names_the_file_it_could_not_back_up_or_put_back() {
        crate::i18n::init("en");
        let hint = api_hint("backup_failed", &json!({ "file": "PalServer" })).unwrap();
        assert!(hint.contains("PalServer") && !hint.contains("err.hint"), "{}", hint);
        assert_eq!(api_hint("backup_failed", &json!({})), None, "a backup that failed for other reasons has no file");

        let body = json!({ "success": false, "restore_failed": ["PalServer", "java"], "kept_backups": ["PalServer.1.bak", "java.bak"] });
        let api = |code: Option<&str>| CliError::Api { status: 422, code: code.map(str::to_string), message: String::new(), body: body.clone() };
        for e in [api(None), api(Some("download_failed"))] {
            let hint = e.hint().unwrap_or_default();
            assert!(hint.contains("PalServer → PalServer.1.bak") && hint.contains("java → java.bak"), "{}", hint);
        }
    }

    #[test]
    fn validation_details_become_one_line_per_field() {
        crate::i18n::init("en");
        let body = json!({ "details": [
            { "field": "words[0]", "reason": "conflict", "word": "크리", "conflictWith": "survival" },
            { "field": "commands.kick", "reason": "too_many" },
            { "field": "input", "reason": "something_new" }
        ] });
        let hint = api_hint("validation_failed", &body).unwrap();
        let lines: Vec<&str> = hint.split("\n  ").collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("words[0] \"크리\": ") && lines[0].contains("survival"), "{}", lines[0]);
        assert!(lines[1].starts_with("commands.kick: ") && !lines[1].ends_with("too_many"), "reason is localized: {}", lines[1]);
        assert_eq!(lines[2], "input: something_new");
        assert_eq!(api_hint("validation_failed", &json!({})), None);
    }
    #[test]
    fn instance_contract_localizes_save_and_command_rejections_once() {
        crate::i18n::init("ko");
        for code in [
            "backup_save_unconfirmed",
            "backup_save_rejected",
            "backup_offline_required",
            "command_failed",
        ] {
            let e = CliError::Api {
                status: 422,
                code: Some(code.to_string()),
                message: "untranslated".into(),
                body: serde_json::json!({"outcome":"rejected","rejected":{"reason":"not available"}}),
            };
            assert_ne!(e.headline(), "untranslated");
            assert!(e.hint().is_none());
            assert_eq!(e.to_json()["status"], 422);
        }
    }

    #[test]
    fn instance_contract_localizes_remote_pattern_and_availability_errors() {
        crate::i18n::init("ko");
        for (code, body) in [
            (
                "command_unavailable",
                serde_json::json!({"reason":"unsupported_settings"}),
            ),
            (
                "invalid_argument",
                serde_json::json!({"field":"target","rule":"pattern"}),
            ),
        ] {
            let e = CliError::Api {
                status: 400,
                code: Some(code.into()),
                body,
                message: "untranslated".into(),
            };
            assert_ne!(e.headline(), "untranslated");
        }
    }
}
