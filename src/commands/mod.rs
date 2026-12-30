//! 게임 명령 해석 — 모든 인터페이스(GUI·CLI·디스코드)가 쓰는 한 곳
//!
//! `POST /api/instance/:id/command`가 받은 요청을 module.toml의 `[[commands.fields]]`
//! 정의로 해석해 "무엇을 어디로 보낼지"(`Plan`)를 만든다. 실행은 IPC 핸들러가 맡는다.
//!
//! 요청 형태 (셋 다 같은 경로):
//! - `{ "command": "give", "args": { "player": "Steve", "item": "diamond" } }` — 이름으로
//! - `{ "command": "give", "args": ["Steve", "diamond", "3"] }` — 순서대로, 마지막 칸이 남은 단어를 모두 받는다
//! - `{ "command": "give Steve diamond 3" }` — 한 줄 그대로 (데몬이 나눈다)
//!
//! 명령 찾기: 이름(대소문자 무시) → `[aliases.commands]`의 별명.
//! 정의된 명령의 `method`:
//! - `console`: `console_template`의 `{입력}` 자리를 채워 서버 콘솔(stdin)로. 예전 이름 `rcon`도 받는다 (RCON은 쓰지 않는다)
//! - `rest`: `endpoint_template` + `http_method`, 입력을 본문으로
//! - `module`(예전 이름 `dual`/`both`) 또는 생략: 모듈 `lifecycle.py`의 `command()`가 처리
//!
//! 정의에 없는 명령은 한 줄 그대로 `Plan::Raw`가 된다(콘솔 입력).
//!
//! `[commands] hook = true`인 모듈은 lifecycle `instance_commands()`로 인스턴스마다 명령을 더 준다
//! (서버에 설치된 플러그인 명령 등, `InstanceCommands`). 같은 이름이면 module.toml 쪽이 먼저다.
//! 새 실행 방식은 `Plan`에 갈래 하나와 `plan()`의 match 한 줄을 더하면 된다(슬롯).

use crate::module_loader::{CommandField, CommandInput, ModuleMetadata};
pub use rules::{has_line_break, risk_of};
use saba_chan_updater_lib::command_rules as rules;
use serde_json::{json, Map, Value};
use std::sync::{Arc, LazyLock, Mutex};

mod catalog;
pub(crate) use catalog::{aliases, by_alias, canonical_method, method, Scope};

/// 선언에서 온 정규식만 캐시한다. 동적 명령을 교체해도 이전 패턴이 계속 쌓이지 않는다.
pub(crate) fn compiled(pattern: &str) -> Option<Arc<regex::Regex>> {
    type Cache = std::collections::HashMap<String, Arc<regex::Regex>>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(re) = cache.get(pattern) {
        return Some(Arc::clone(re));
    }
    let re = Arc::new(regex::Regex::new(pattern).ok()?);
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.insert(pattern.into(), Arc::clone(&re));
    Some(re)
}

fn input_regex(pattern: &str) -> Option<Arc<regex::Regex>> {
    compiled(&format!(r"\A(?:{})\z", pattern))
}

pub(crate) fn input_problem(syntax: Option<&str>, pattern: Option<&str>, last: bool) -> Option<&'static str> {
    if syntax.is_some_and(|s| !crate::module_loader::COMMAND_SYNTAXES.contains(&s)) {
        Some("unknown syntax")
    } else if syntax == Some("rest") && !last {
        Some("rest must be the last input")
    } else if pattern.is_some_and(|p| input_regex(p).is_none()) {
        Some("invalid pattern")
    } else {
        None
    }
}

/// lifecycle `instance_commands()`가 준 인스턴스별 명령
#[derive(Debug, Clone, Default)]
pub struct InstanceCommands {
    pub fields: Vec<CommandField>,
    /// 명령 이름 → 묶음 이름 (예: 그 명령을 주는 플러그인)
    pub groups: std::collections::HashMap<String, String>,
    /// 모듈이 판정한 이 인스턴스의 구성요소 (설치된 플러그인·모드 등). 데몬은 내용을 보지 않고 넘긴다
    pub components: Value,
}

#[derive(serde::Deserialize)]
struct InstanceCommandItem {
    #[serde(flatten)]
    field: CommandField,
    #[serde(default)]
    group: Option<String>,
}

impl InstanceCommands {
    /// `{commands: [명령 필드 + group], components}`를 읽는다. 모양이 틀린 항목은 건너뛴다.
    pub fn parse(value: &Value) -> Self {
        let mut out = Self { components: value.get("components").cloned().unwrap_or(Value::Null), ..Self::default() };
        for item in value.get("commands").and_then(Value::as_array).into_iter().flatten() {
            let Ok(InstanceCommandItem { mut field, group }) = serde_json::from_value::<InstanceCommandItem>(item.clone())
            else {
                continue;
            };
            // 이름·템플릿이 콘솔 한 줄을 넘으면 뺀다 (NUL은 공백이 아니라 따로 본다)
            if field.name.trim().is_empty()
                || !matches!(method(&field), "console" | "module" | "rest" | "in_game")
                || !field.console_heads.is_empty()
                || field.name.contains(char::is_whitespace)
                || has_line_break(&field.name)
                || field.console_template.as_deref().is_some_and(has_line_break)
                || field
                    .versions
                    .as_deref()
                    .and_then(crate::validator::version_range_problem)
                    .is_some()
                || field.reply_pattern.as_deref().is_some_and(|p| compiled(p).is_none())
                || field.inputs.iter().enumerate().any(|(index, i)| {
                    i.input_type
                        .as_deref()
                        .is_some_and(|t| !crate::module_loader::COMMAND_INPUT_TYPES.contains(&t))
                        || input_problem(
                            i.syntax.as_deref(),
                            i.pattern.as_deref(),
                            index + 1 == field.inputs.len(),
                        )
                        .is_some()
                })
            {
                continue;
            }
            field.method = Some(method(&field).to_owned());
            field.risk = Some(risk_of(field.risk.as_deref()).to_string());
            if let Some(group) = group {
                out.groups.insert(field.name.clone(), group);
            }
            out.fields.push(field);
        }
        out
    }
}

/// 외부 계획 검사에서 쓰는 병합본. 인스턴스별 정식 이름은 별명보다 먼저다.
pub fn with_instance_commands(module: &ModuleMetadata, extra: &InstanceCommands) -> ModuleMetadata {
    let mut merged = module.clone();
    let commands = merged.commands.get_or_insert_with(Default::default);
    let mut seen: std::collections::HashSet<_> = commands.fields.iter().map(|f| f.name.to_ascii_lowercase()).collect();
    for field in &extra.fields {
        if seen.insert(field.name.to_ascii_lowercase()) {
            commands.fields.push(field.clone());
        }
    }
    merged
}

/// 요청 인자
#[derive(Debug, Clone, PartialEq)]
pub enum Args {
    Named(Map<String, Value>),
    Positional(Vec<String>),
    Inline(String),
}

/// 요청 하나를 이름·인자·원문으로 나눈 것
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub name: String,
    pub args: Args,
    /// 사용자가 입력한 한 줄 (정의에 없는 명령을 그대로 보낼 때 쓴다)
    pub line: String,
}

impl Request {
    pub fn parse(command: &str, args: &Value) -> Self {
        let line = if has_line_break(command) {
            command
        } else {
            command.trim()
        }
        .to_string();
        let (head, rest) = split_word(&line);
        let name = head.to_string();

        let args = match args {
            Value::Array(items) => Args::Positional(
                items
                    .iter()
                    .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                    .collect(),
            ),
            Value::Object(map) if !map.is_empty() => Args::Named(map.clone()),
            _ if !rest.is_empty() => Args::Inline(rest.into()),
            _ => Args::Named(Map::new()),
        };
        // 인자를 따로 받은 한 단어 명령이면 원문에도 인자를 붙여 둔다
        let line = match (&args, line.contains(char::is_whitespace)) {
            (Args::Positional(items), false) if !items.is_empty() => format!("{} {}", line, items.join(" ")),
            _ => line,
        };
        Self { name, args, line }
    }
}

fn split_word(s: &str) -> (&str, &str) {
    s.split_once(char::is_whitespace)
        .map(|(head, tail)| (head, tail.trim_start()))
        .unwrap_or((s, ""))
}

/// 콘솔 양식에서 고정 낱말과 인자 자리를 구별한다. 고정 낱말이 모두 맞는 가장 구체적인 양식을 고른다.
pub fn resolve<'m>(module: &'m ModuleMetadata, req: &Request) -> Option<(&'m CommandField, Args)> {
    direct(&module.commands.as_ref()?.fields, req).or_else(|| by_alias(module, Vec::new(), req).ok().flatten())
}

pub(crate) fn direct<'m>(fields: &'m [CommandField], req: &Request) -> Option<(&'m CommandField, Args)> {
    if let Args::Inline(tail) = &req.args {
        let mut best = None;
        let mut longest = 0;
        for field in fields {
            let Some(template) = field.console_template.as_deref() else {
                continue;
            };
            let (head, rest) = split_word(template);
            if !head.eq_ignore_ascii_case(&req.name) || rest.is_empty() {
                continue;
            }
            if let Some((depth, args)) = native_arguments(field, rest, tail)
                && depth > longest
            {
                best = Some((field, args));
                longest = depth;
            }
        }
        if best.is_some() {
            return best;
        }
    }
    fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(&req.name))
        .map(|field| (field, req.args.clone()))
}

fn native_arguments(field: &CommandField, template: &str, mut tail: &str) -> Option<(usize, Args)> {
    let mut fixed = 0;
    let mut given = Map::new();
    let mut tokens = template.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let slot = token.trim_matches('"');
        if let Some(key) = slot.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            // 뒤에 고정 낱말이 없으면 일반 한 줄 입력과 같은 검사(인자 누락·초과 포함)를 한다.
            if given.is_empty() && tokens.clone().all(|s| s.trim_matches('"').starts_with('{')) {
                return (fixed > 0).then(|| (fixed, Args::Inline(tail.to_string())));
            }
            let input = field.inputs.iter().find(|i| i.name == key)?;
            if tail.is_empty() {
                continue;
            }
            let (value, rest) =
                if tokens.peek().is_none() && !matches!(input.syntax.as_deref(), Some("quoted" | "word")) {
                    (tail, "")
                } else {
                    take_word(tail)?
                };
            given.insert(key.to_owned(), json!(value));
            tail = rest;
        } else {
            let (word, rest) = split_word(tail);
            if !word.eq_ignore_ascii_case(token) {
                return None;
            }
            fixed += 1;
            tail = rest;
        }
    }
    if !tail.is_empty() {
        return (given.is_empty() && fixed > 0).then(|| (fixed, Args::Inline(tail.to_string())));
    }
    (fixed > 0).then_some((fixed, Args::Named(given)))
}

fn take_word(tail: &str) -> Option<(&str, &str)> {
    if let Some(after) = tail.strip_prefix('"') {
        let (inner, rest) = after.split_once('"')?;
        (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| (inner, rest.trim_start()))
    } else {
        Some(split_word(tail))
    }
}

/// 실행 계획
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// 서버 콘솔(stdin)에 보낼 한 줄
    Console { line: String },
    Rest { endpoint: String, http_method: String, body: Map<String, Value> },
    /// lifecycle.py `command()`에 위임
    Module { command: String, args: Map<String, Value> },
    /// 정의에 없는 명령 — 콘솔 한 줄
    Raw { line: String },
}

/// 요청을 계획으로 바꾸지 못한 이유. `code`는 응답의 `error_code`가 된다.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanError {
    pub code: &'static str,
    pub field: Option<String>,
    pub message: String,
    /// 틀린 인자의 이유: `missing` | `not_number` | `out_of_range` | `not_option` | `not_boolean` | `line_break` |
    /// `one_word` | `quote` | `too_many`. 받는 쪽(채팅·GUI)이 `params`와 함께 자기 언어로 쓴다
    pub rule: Option<&'static str>,
    /// 이유의 기준: `value`(받은 값), `min`·`max`, `options`
    pub params: Value,
}

impl PlanError {
    fn new(code: &'static str, field: Option<&str>, message: String) -> Self {
        Self { code, field: field.map(str::to_string), message, rule: None, params: Value::Null }
    }

    fn because(mut self, rule: &'static str, params: Value) -> Self {
        self.rule = Some(rule);
        self.params = params;
        self
    }

    /// API 응답 본문 (`error`·`error_code`·`field`·`rule`·`params`)
    pub fn body(&self) -> Value {
        let mut body = json!({ "error": self.message, "error_code": self.code, "field": self.field });
        if let Some(rule) = self.rule {
            body["rule"] = json!(rule);
            body["params"] = self.params.clone();
        }
        body
    }
}

/// 이름이나 별명으로 명령 정의를 찾는다.
pub fn find<'m>(module: &'m ModuleMetadata, name: &str) -> Option<&'m CommandField> {
    let fields = module.commands.as_ref().map(|c| c.fields.as_slice()).unwrap_or(&[]);
    if let Some(field) = fields.iter().find(|f| f.name.eq_ignore_ascii_case(name)) {
        return Some(field);
    }
    let mut hits = module
        .command_aliases
        .iter()
        .filter_map(|(cmd, info)| info.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)).then_some(cmd));
    let canonical = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    fields.iter().find(|f| f.name.eq_ignore_ascii_case(canonical))
}

/// 요청을 계획으로. 정의된 명령이면 인자를 검사하고, 아니면 원문 그대로.
pub fn plan(module: &ModuleMetadata, req: &Request) -> Result<Plan, PlanError> {
    if has_line_break(&req.line) {
        return Err(
            PlanError::new("invalid_argument", None, "Expected one command line".into())
                .because("line_break", json!({})),
        );
    }
    let selected = match module.commands.as_ref().and_then(|c| direct(&c.fields, req)) {
        Some(matched) => Some(matched),
        None => by_alias(module, Vec::new(), req)?,
    };
    let Some((field, args)) = selected else {
        return Ok(Plan::Raw { line: req.line.clone() });
    };
    plan_field(field, &args)
}

pub(crate) fn plan_field(field: &CommandField, args: &Args) -> Result<Plan, PlanError> {
    if method(field) == "in_game" {
        return Err(PlanError::new(
            "command_unavailable",
            None,
            "This command needs an in-game player".into(),
        ));
    }
    let mut inputs = bind(&field.inputs, args).map_err(|mut e| {
        if field.is_sensitive() {
            e.params = json!({});
        }
        e
    })?;
    match method(field) {
        "console" => {
            let template = field.console_template.as_deref().unwrap_or(&field.name);
            for input in &field.inputs {
                let Some(Value::String(value)) = inputs.get_mut(&input.name) else {
                    continue;
                };
                let quoted = template.contains(&format!("\"{{{}}}\"", input.name));
                let auto = matches!(input.syntax.as_deref(), Some("quoted" | "word"));
                if quoted || auto {
                    *value = unquote(value).to_owned();
                }
                let problem = if (quoted || auto) && value.contains('"') {
                    Some(("quote", "must not contain embedded quotes"))
                } else if auto && !quoted {
                    if input.syntax.as_deref() == Some("quoted") || value.contains(char::is_whitespace) {
                        *value = format!("\"{}\"", value);
                    }
                    None
                } else {
                    console_place_problem(template, &input.name, value)
                };
                if let Some((rule, text)) = problem {
                    let label = input.label.as_deref().unwrap_or(&input.name);
                    return Err(
                        PlanError::new("invalid_argument", Some(&input.name), format!("'{}' {}", label, text))
                            .because(rule, json!({})),
                    );
                }
            }
            Ok(Plan::Console {
                line: render_template(template, &inputs),
            })
        }
        "rest" => Ok(Plan::Rest {
            endpoint: field
                .endpoint_template
                .as_deref()
                .map(|t| render_template(t, &inputs))
                .unwrap_or_else(|| format!("/{}", field.name)),
            http_method: field.http_method.as_deref().unwrap_or("GET").to_uppercase(),
            body: inputs,
        }),
        "module" => Ok(Plan::Module {
            command: field.name.clone(),
            args: inputs,
        }),
        other => Err(PlanError::new(
            "unsupported_method",
            None,
            format!("Command '{}' uses unsupported method '{}'", field.name, other),
        )),
    }
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value)
}

fn too_many() -> PlanError {
    PlanError::new("invalid_argument", None, "Too many command arguments".into()).because("too_many", json!({}))
}

pub(crate) fn inline_values(inputs: &[CommandInput], mut tail: &str) -> Result<Map<String, Value>, PlanError> {
    let mut given = Map::new();
    for (index, input) in inputs.iter().enumerate() {
        if tail.is_empty() {
            break;
        }
        let syntax = input.syntax.as_deref();
        let last = index + 1 == inputs.len();
        let (value, rest) = if syntax == Some("rest") {
            (tail.to_owned(), "")
        } else if last && syntax.is_none() {
            // 기존 양식은 마지막 칸이 나머지 말을 받는다. JSON 안쪽 따옴표는 그대로 둔다.
            let inner = unquote(tail);
            if inner.len() < tail.len() && !inner.contains('"') {
                (inner.to_owned(), "")
            } else {
                (tail.split_whitespace().collect::<Vec<_>>().join(" "), "")
            }
        } else {
            let (word, rest) = take_word(tail).ok_or_else(|| {
                PlanError::new("invalid_argument", Some(&input.name), "Invalid quoted argument".into())
                    .because("quote", json!({}))
            })?;
            (word.to_owned(), rest)
        };
        given.insert(input.name.clone(), Value::String(value));
        tail = rest;
    }
    if !tail.is_empty() {
        return Err(too_many());
    }
    Ok(given)
}

/// 입력 칸에 값을 넣고 검사한다. 빈 칸은 기본값으로 채우고, 필수인데 없으면 오류.
/// 익스텐션 명령도 같은 검사를 쓴다.
pub fn bind(inputs: &[CommandInput], args: &Args) -> Result<Map<String, Value>, PlanError> {
    let mut given: Map<String, Value> = match args {
        Args::Named(map) => {
            if let Some(key) = map.keys().find(|k| !inputs.iter().any(|i| i.name == **k)) {
                return Err(
                    PlanError::new("invalid_argument", Some(key), "Unknown command argument".into())
                        .because("unknown_argument", json!({})),
                );
            }
            map.clone()
        }
        Args::Inline(tail) => inline_values(inputs, tail)?,
        Args::Positional(words)
            if words.len() > inputs.len()
                && inputs
                    .last()
                    .is_none_or(|i| matches!(i.syntax.as_deref(), Some("word" | "quoted"))) =>
        {
            return Err(too_many())
        }
        Args::Positional(words) => inputs
            .iter()
            .zip(rules::spread(inputs.len(), words))
            .filter_map(|(input, v)| Some((input.name.clone(), Value::String(v?))))
            .collect(),
    };

    let mut out = Map::new();
    for input in inputs {
        let label = input.label.as_deref().unwrap_or(&input.name);
        let value = given
            .remove(&input.name)
            .filter(|v| !rules::is_blank(v) || v.as_str().is_some_and(has_line_break));
        let value = match value {
            Some(v) => check(input, label, v)?,
            None => match input.default.as_ref().and_then(toml_to_json) {
                Some(d) => check(input, label, d)?,
                None if input.required == Some(true) => {
                    return Err(PlanError::new(
                        "missing_argument",
                        Some(&input.name),
                        format!("'{}' is required", label),
                    )
                    .because("missing", json!({})))
                }
                None => continue,
            },
        };
        out.insert(input.name.clone(), value);
    }
    Ok(out)
}

fn check(input: &CommandInput, label: &str, value: Value) -> Result<Value, PlanError> {
    let value = match value {
        Value::String(s) if matches!(input.syntax.as_deref(), Some("quoted" | "word")) => {
            let inner = unquote(&s);
            if inner.contains('"') {
                return Err(
                    PlanError::new("invalid_argument", Some(&input.name), "Invalid quoted argument".into())
                        .because("quote", json!({})),
                );
            }
            Value::String(inner.to_owned())
        }
        v => v,
    };
    let rule = rules::Rule { kind: input.input_type.as_deref(), min: input.min, max: input.max, options: input.options.as_deref() };
    let value = rules::check(&rule, label, value).map_err(|e| {
        let params = if input.is_password() { json!({}) } else { e.params };
        PlanError::new("invalid_argument", Some(&input.name), e.message).because(e.rule, params)
    })?;
    if let Some(pattern) = &input.pattern {
        let shown = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
        if !input_regex(pattern).is_some_and(|re| re.is_match(&shown)) {
            return Err(PlanError::new(
                "invalid_argument",
                Some(&input.name),
                format!("'{}' has an invalid format", label),
            )
            .because("pattern", json!({})));
        }
    }
    Ok(value)
}

fn toml_to_json(v: &toml::Value) -> Option<Value> {
    serde_json::to_value(v).ok()
}

/// 값이 콘솔 템플릿에서 자기 자리를 넘는가. 따옴표로 감싼 자리(`"{key}"`)는 따옴표를, 뒤에 템플릿 글자가 더 있는
/// 자리는 공백을 받지 않는다 (값이 다음 인자가 되어 명령의 뜻을 바꾸지 않게). 마지막 자리는 남은 말을 모두 받는다
fn console_place_problem(template: &str, key: &str, value: &str) -> Option<(&'static str, &'static str)> {
    let place = format!("{{{}}}", key);
    for (start, _) in template.match_indices(&place) {
        let end = start + place.len();
        let quoted = template[..start].ends_with('"') && template[end..].starts_with('"');
        if quoted {
            if value.contains('"') {
                return Some(("quote", "must not contain quotes"));
            }
        } else if !template[end..].trim().is_empty() && value.contains(char::is_whitespace) {
            return Some(("one_word", "must be one word"));
        }
    }
    None
}

/// `{key}` 자리를 값으로 채우고, 남은 `{key}` 자리는 앞 공백과 함께 지운다.
/// 템플릿을 한 번만 훑는다: 넣은 값 안의 `{key}`는 다시 채우지 않는다 (값이 다른 자리를 불러오지 못하게)
pub fn render_template(template: &str, inputs: &Map<String, Value>) -> String {
    static PLACE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = PLACE.get_or_init(|| regex::Regex::new(r"(\s*)\{([^{}]+)\}").expect("valid regex"));
    let line = re.replace_all(template, |caps: &regex::Captures| {
        let key = &caps[2];
        match inputs.get(key) {
            Some(value) => {
                let v = value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
                format!("{}{}", &caps[1], v)
            }
            None if key.chars().all(|c| c.is_alphanumeric() || c == '_') => String::new(),
            None => caps[0].to_string(),
        }
    });
    line.trim().to_string()
}

/// 서버가 명령을 거절했는지 (콘솔 답이 모듈의 `[commands] failure_patterns` 하나와 맞음).
/// 거절이면 `Some(까닭)`: 실패 모양의 `reason` 이름 묶음, 없으면 `None`. 콘솔 원문은 밖으로 내지 않는다
pub fn rejected(reply: &str, patterns: &[String]) -> Option<Option<String>> {
    patterns.iter().filter_map(|p| compiled(p)).find_map(|re| {
        re.captures(reply)
            .map(|c| c.name("reason").map(|m| m.as_str().trim().to_string()))
    })
}

/// 실패 응답의 오류 코드. 본문에 있으면 그것, 없으면 상태 코드로 정한다.
pub fn error_code(status: u16, body: &Value) -> String {
    if let Some(code) = body.get("error_code").and_then(|v| v.as_str()) {
        return code.to_string();
    }
    match status {
        401 | 403 => "auth_failed",
        404 => "not_found",
        409 | 503 => "server_not_running",
        _ => "internal_server_error",
    }
    .to_string()
}

#[cfg(test)]
mod tests;
pub mod output;
