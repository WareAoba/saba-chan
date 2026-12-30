//! 서버별 명령은 데몬이 정한 이름·실행 조건·인자를 따른다. 모듈 정보는 번역과 구버전 호환에만 쓴다.
//! CLI는 누락된 값을 묻기 위해 인자를 미리 묶는다. 최종 검증과 전송은 데몬이 담당한다.

use saba_chan_updater_lib::command_rules;
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    Safe,
    Caution,
    Danger,
}

impl Risk {
    /// 데몬과 같은 규칙(`command_rules::risk_of`): 없으면 caution, 모르는 값은 danger
    fn parse(s: Option<&str>) -> Self {
        match command_rules::risk_of(s) {
            "safe" => Risk::Safe,
            "caution" => Risk::Caution,
            _ => Risk::Danger,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Risk::Safe => "safe",
            Risk::Caution => "caution",
            Risk::Danger => "danger",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Input {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub syntax: Option<String>,
    pub pattern: Option<String>,
    pub required: bool,
    pub placeholder: Option<String>,
    pub default: Option<Value>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub options: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub label: String,
    pub description: String,
    pub risk: Risk,
    pub method: String,
    pub transport: String,
    pub ready: bool,
    pub reason: Option<String>,
    pub sensitive: bool,
    pub group: Option<String>,
    pub console_heads: Vec<String>,
    pub console_template: Option<String>,
    pub aliases: Vec<String>,
    pub inputs: Vec<Input>,
    /// 익스텐션이 더한 명령이면 그 익스텐션 id
    pub extension: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub commands: Vec<Command>,
    /// "console"이면 정의에 없는 한 줄도 콘솔로 보낼 수 있다
    pub interaction_mode: Option<String>,
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// 명령의 `inputs` 칸. `tr(입력 이름, "label"|"placeholder")`는 번역 문구
fn parse_inputs(cmd: &Value, tr: impl Fn(&str, &str) -> Option<String>) -> Vec<Input> {
    cmd.get("inputs")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|i| {
                    let iname = str_of(i, "name")?;
                    Some(Input {
                        label: tr(&iname, "label")
                            .or_else(|| str_of(i, "label"))
                            .unwrap_or_else(|| iname.clone()),
                        placeholder: tr(&iname, "placeholder").or_else(|| str_of(i, "placeholder")),
                        syntax: str_of(i, "syntax"),
                        pattern: str_of(i, "pattern"),
                        kind: str_of(i, "type").unwrap_or_else(|| "text".into()),
                        required: i.get("required").and_then(Value::as_bool).unwrap_or(false),
                        default: i.get("default").filter(|d| !d.is_null()).cloned(),
                        min: i.get("min").and_then(Value::as_f64),
                        max: i.get("max").and_then(Value::as_f64),
                        options: strings(i, "options"),
                        name: iname,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Catalog {
    /// `module`: `/api/modules`의 항목 하나. `locales`: 그 모듈의 현재 언어 문구 (`locales/<lang>.json`)
    pub fn from_module(module: &Value, locales: Option<&Value>) -> Self {
        let aliases = module.get("command_aliases");
        let mut out = Self {
            commands: Vec::new(),
            interaction_mode: str_of(module, "interaction_mode"),
        };
        for field in module
            .pointer("/commands/fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = str_of(field, "name") else { continue };
            let tr = locales.map(|l| &l["commands"][&name]);
            let aliases = aliases.map(|v| &v[&name]);
            let mut cmd = Command::parse(field, name, tr, aliases);
            if let Some(info) = aliases {
                cmd.aliases = strings(info, "aliases");
            }
            out.commands.push(cmd);
        }
        out
    }

    /// 이 인스턴스에 등록된 명령과 기존 번역을 합친다. 목록에 없는 정적 명령은 제외한다.
    pub fn add_instance_commands(&mut self, list: &[Value]) {
        let previous = std::mem::take(&mut self.commands);
        let mut names = std::collections::HashSet::new();
        for field in list {
            let Some(name) = str_of(field, "name") else { continue };
            if !names.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let old = previous
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(&name) && c.extension.is_none());
            let mut command = Command::parse(field, name, None, None);
            if let Some(old) = old.filter(|_| command.extension.is_none() && command.group.is_none()) {
                command.label = old.label.clone();
                command.description = old.description.clone();
                if field.get("aliases").is_none() {
                    command.aliases.clone_from(&old.aliases);
                }
                if field.get("method").is_none() {
                    command.method.clone_from(&old.method);
                    command.transport.clone_from(&old.transport);
                }
                if field.get("inputs").is_none() {
                    command.inputs.clone_from(&old.inputs);
                    command.sensitive |= old.sensitive;
                }
                for input in &mut command.inputs {
                    if let Some(previous) = old.inputs.iter().find(|i| i.name == input.name) {
                        input.label.clone_from(&previous.label);
                        input.placeholder.clone_from(&previous.placeholder);
                    }
                }
            }
            self.commands.push(command);
        }
    }

    /// 데몬과 같이 등록 이름을 먼저 찾고, 별명이 여러 명령에 매이면 실행하지 않는다.
    pub fn resolve(&self, name: &str) -> Result<Option<&Command>, crate::error::CliError> {
        if let Some(cmd) = self.commands.iter().find(|c| c.name.eq_ignore_ascii_case(name)) {
            return Ok(Some(cmd));
        }
        let mut hits = self
            .commands
            .iter()
            .filter(|c| c.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
            .peekable();
        let first = hits.next();
        if hits.peek().is_some() {
            return Err(crate::error::CliError::Ambiguous {
                what: t!("noun.command"),
                query: name.to_string(),
                candidates: first.into_iter().chain(hits).map(|cmd| cmd.name.clone()).collect(),
            });
        }
        Ok(first)
    }

    pub fn find(&self, name: &str) -> Option<&Command> {
        self.resolve(name).ok().flatten()
    }

    /// 정의에 없는 줄을 콘솔로 보낼 수 있는 서버인가
    pub fn accepts_raw(&self) -> bool {
        self.interaction_mode.as_deref() != Some("commands")
    }

    /// 하위 명령의 고정 단어만 맞춰 위험도와 입력 경로를 정한다. 인자 해석은 데몬에 맡긴다.
    pub fn subcommand(&self, line: &str) -> Option<&Command> {
        self.commands
            .iter()
            .filter_map(|c| {
                let words = c
                    .console_template
                    .as_deref()?
                    .split_whitespace()
                    .take_while(|w| !w.contains('{'));
                let mut actual = line.split_whitespace();
                let mut count = 0;
                for word in words {
                    if !actual.next()?.eq_ignore_ascii_case(word) {
                        return None;
                    }
                    count += 1;
                }
                (count > 1).then_some((count, c))
            })
            .max_by_key(|(n, c)| (*n, c.risk))
            .map(|(_, c)| c)
    }

    /// 콘솔 원문에는 같은 첫 단어를 쓰는 양식이 여러 개일 수 있다.
    pub fn raw_matches<'a>(&'a self, line: &'a str) -> impl Iterator<Item = &'a Command> {
        let head = line
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_start_matches('/');
        self.commands.iter().filter(move |cmd| {
            cmd.name.eq_ignore_ascii_case(head)
                || cmd
                    .aliases
                    .iter()
                    .chain(&cmd.console_heads)
                    .any(|h| h.trim_start_matches('/').eq_ignore_ascii_case(head))
                || cmd
                    .console_template
                    .as_deref()
                    .and_then(|x| x.split_whitespace().next())
                    .is_some_and(|h| h.trim_start_matches('/').eq_ignore_ascii_case(head))
        })
    }

    pub fn masked(&self, text: &str) -> Option<String> {
        let text = text.trim_start();
        let line = text.strip_prefix(":raw ").unwrap_or(text);
        let mut matches = self.raw_matches(line).filter(|cmd| cmd.sensitive);
        let cmd = matches.next()?;
        let mut words = line.split_whitespace();
        let head = words.next()?;
        let first = words.next()?;
        // 비밀번호가 둘째 칸일 때만 앞의 평범한 사용자명 한 개를 남긴다.
        let user = matches.next().is_none()
            && self.find(head).is_some_and(|c| c.name == cmd.name)
            && cmd.inputs.iter().position(|i| i.kind == "password") == Some(1)
            && cmd.inputs[0].required
            && !first.contains(['"', '\'', '=']);
        Some(if user {
            format!("{head} {first} ••••")
        } else {
            format!("{head} ••••")
        })
    }

    pub fn names(&self) -> Vec<String> {
        self.commands
            .iter()
            .filter(|c| c.ready)
            .flat_map(|c| std::iter::once(c.name.clone()).chain(c.aliases.iter().cloned()))
            .collect()
    }
}

impl Command {
    fn parse(field: &Value, name: String, tr: Option<&Value>, aliases: Option<&Value>) -> Self {
        let text = |key| tr.and_then(|x| str_of(x, key)).or_else(|| str_of(field, key));
        let method = str_of(field, "method").unwrap_or_else(|| {
            if field["source"] == "extension" {
                "extension"
            } else {
                "module"
            }
            .into()
        });
        let inputs = parse_inputs(field, |arg, key| str_of(&tr?["inputs"][arg], key));
        Self {
            label: text("label").unwrap_or_else(|| name.clone()),
            description: text("description")
                .or_else(|| aliases.and_then(|x| str_of(x, "description")))
                .unwrap_or_default(),
            risk: Risk::parse(field["risk"].as_str()),
            transport: str_of(field, "transport").unwrap_or_else(|| method.clone()),
            ready: field["ready"].as_bool().unwrap_or(method != "in_game"),
            reason: str_of(field, "reason").or_else(|| (method == "in_game").then(|| "in_game_only".into())),
            sensitive: field["sensitive"] == true || inputs.iter().any(|i| i.kind == "password"),
            aliases: strings(field, "aliases"),
            group: str_of(field, "group"),
            console_heads: strings(field, "console_heads"),
            console_template: str_of(field, "console_template"),
            extension: str_of(field, "extension"),
            method,
            inputs,
            name,
        }
    }

    pub fn hides(&self, input: &Input) -> bool {
        input.kind == "password" || self.sensitive && !self.inputs.iter().any(|i| i.kind == "password")
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        [&self.name, &self.label]
            .into_iter()
            .chain(&self.aliases)
            .chain(&self.group)
            .any(|word| word.to_lowercase().contains(&query))
    }

    pub fn unavailable(&self) -> Option<String> {
        (!self.ready).then(|| {
            self.reason
                .as_deref()
                .and_then(|reason| crate::i18n::try_t(&format!("run.reason.{reason}")))
                .unwrap_or_else(|| t!("run.unavailable"))
        })
    }

    pub fn section(&self) -> String {
        match self.group.as_ref().or(self.extension.as_ref()) {
            Some(group) => format!("{} · {group}", t!("run.plugins")),
            None => t!("run.server_commands"),
        }
    }

    /// `give <player> <item> [amount]`
    pub fn usage(&self) -> String {
        let mut s = self.name.clone();
        for i in &self.inputs {
            let shown = if !i.options.is_empty() {
                i.options.join("|")
            } else {
                match i.syntax.as_deref() {
                    Some("quoted") => format!("\"{}\"", i.name),
                    Some("rest") => format!("{}…", i.name),
                    _ => i.name.clone(),
                }
            };
            if i.required && i.default.is_none() {
                s.push_str(&format!(" <{}>", shown));
            } else {
                s.push_str(&format!(" [{}]", shown));
            }
        }
        s
    }

    /// 입력을 칸에 묶는다. `이름=값`은 그 칸으로, 나머지는 빈 칸에 순서대로, 마지막 칸은 남은 단어를 모두 받는다.
    /// 돌려주는 것: (묶인 값, 아직 비어 있는 필수 칸)
    pub fn bind(&self, words: &[String]) -> Result<(Map<String, Value>, Vec<Input>), String> {
        let mut named = Map::new();
        let mut rest: Vec<String> = Vec::new();
        for w in words {
            match w.split_once('=') {
                Some((k, v)) if self.inputs.iter().any(|i| i.name.eq_ignore_ascii_case(k)) => {
                    let input = self.inputs.iter().find(|i| i.name.eq_ignore_ascii_case(k)).unwrap();
                    named.insert(input.name.clone(), Value::String(v.to_string()));
                }
                _ => rest.push(w.clone()),
            }
        }
        let open: Vec<&Input> = self.inputs.iter().filter(|i| !named.contains_key(&i.name)).collect();
        if rest.len() > open.len()
            && open
                .last()
                .is_none_or(|i| matches!(i.syntax.as_deref(), Some("word" | "quoted")))
        {
            return Err(t!("run.too_many_args", usage = self.usage()));
        }
        for (input, value) in open.iter().zip(command_rules::spread(open.len(), &rest)) {
            if let Some(value) = value {
                named.insert(input.name.clone(), Value::String(value));
            }
        }

        let mut out = Map::new();
        let mut missing = Vec::new();
        for input in &self.inputs {
            match named.remove(&input.name) {
                Some(v) if !v.as_str().is_some_and(|s| s.trim().is_empty()) => {
                    out.insert(input.name.clone(), input.coerce(v)?);
                }
                _ if input.required && input.default.is_none() => missing.push(input.clone()),
                _ => {}
            }
        }
        Ok((out, missing))
    }
}

impl Input {
    /// 칸 검사 (데몬과 같은 `command_rules::check`). 선택지는 먼저 대소문자를 무시해 원래 표기로 맞춘다.
    pub fn coerce(&self, v: Value) -> Result<Value, String> {
        let v = match v {
            Value::String(s) if matches!(self.syntax.as_deref(), Some("word" | "quoted")) => {
                let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&s);
                if inner.contains('"') {
                    return Err(t!("run.invalid_format", label = self.label));
                }
                Value::String(inner.to_owned())
            }
            other => other,
        };
        let v = match v.as_str().and_then(|text| self.options.iter().find(|o| o.eq_ignore_ascii_case(text))) {
            Some(option) => Value::String(option.clone()),
            None => v,
        };
        let rule = command_rules::Rule {
            kind: Some(self.kind.as_str()),
            min: self.min,
            max: self.max,
            options: (!self.options.is_empty()).then_some(self.options.as_slice()),
        };
        command_rules::check(&rule, &self.label, v).map_err(|e| {
            let fmt = |v: Option<f64>, inf: &str| v.map(|x| x.to_string()).unwrap_or_else(|| inf.into());
            match e.rule {
                "not_integer" => t!("run.must_be_integer", label = self.label),
                "not_number" => t!("run.must_be_number", label = self.label),
                "out_of_range" => t!("run.out_of_range", label = self.label, min = fmt(self.min, "-∞"), max = fmt(self.max, "∞")),
                "not_option" => t!("run.must_be_one_of", label = self.label, options = self.options.join(", ")),
                "not_boolean" => t!("run.must_be_boolean", label = self.label),
                _ => e.message,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn module() -> Value {
        json!({
            "name": "minecraft",
            "interaction_mode": "console",
            "commands": { "fields": [
                { "name": "give", "label": "Give", "method": "console", "risk": "caution",
                  "inputs": [
                    { "name": "player", "required": true },
                    { "name": "item", "required": true },
                    { "name": "amount", "type": "number", "min": 1, "max": 64, "default": 1 }
                  ] },
                { "name": "say", "label": "Say", "method": "console", "risk": "safe",
                  "inputs": [ { "name": "message", "required": true } ] },
                { "name": "difficulty", "label": "Difficulty", "risk": "danger",
                  "inputs": [ { "name": "level", "options": ["peaceful", "easy", "hard"], "required": true } ] },
                { "name": "save-all", "label": "Save" },
                { "name": "pvp", "label": "PvP", "method": "console", "risk": "Danger",
                  "inputs": [ { "name": "enabled", "type": "boolean", "required": true } ] }
            ] },
            "command_aliases": { "give": { "aliases": ["지급", "줘"], "description": "Give an item" } }
        })
    }

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn finds_by_name_and_korean_alias() {
        let cat = Catalog::from_module(&module(), None);
        assert_eq!(cat.find("GIVE").unwrap().name, "give");
        assert_eq!(cat.find("지급").unwrap().name, "give");
        assert!(cat.find("nope").is_none());
        assert!(cat.accepts_raw());
    }

    #[test]
    fn positional_binding_last_takes_rest() {
        let cat = Catalog::from_module(&module(), None);
        let (args, missing) = cat.find("say").unwrap().bind(&words("hello there world")).unwrap();
        assert_eq!(args["message"], "hello there world");
        assert!(missing.is_empty());
    }

    #[test]
    fn named_and_positional_mix_and_numbers_coerce() {
        let cat = Catalog::from_module(&module(), None);
        let (args, _) = cat
            .find("give")
            .unwrap()
            .bind(&words("amount=5 Steve diamond"))
            .unwrap();
        assert_eq!(args["player"], "Steve");
        assert_eq!(args["item"], "diamond");
        assert_eq!(args["amount"], 5);
    }

    #[test]
    fn reports_missing_required_inputs() {
        let cat = Catalog::from_module(&module(), None);
        let (_, missing) = cat.find("give").unwrap().bind(&words("Steve")).unwrap();
        assert_eq!(
            missing.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["item"]
        );
    }

    #[test]
    fn validates_range_and_options() {
        let cat = Catalog::from_module(&module(), None);
        assert!(cat.find("give").unwrap().bind(&words("Steve dirt 99")).is_err());
        let (args, _) = cat.find("difficulty").unwrap().bind(&words("HARD")).unwrap();
        assert_eq!(args["level"], "hard");
        assert!(cat.find("difficulty").unwrap().bind(&words("insane")).is_err());
        assert!(cat.find("save-all").unwrap().bind(&words("extra")).is_err());
    }

    /// 칸 검사·위험도는 데몬과 같은 규칙(`command_rules`)이다: 켜고 끄는 칸은 정해진 낱말만, 모르는 위험도는 danger
    #[test]
    fn checks_like_the_daemon() {
        let cat = Catalog::from_module(&module(), None);
        let pvp = cat.find("pvp").unwrap();
        assert_eq!(pvp.bind(&words("on")).unwrap().0["enabled"], true);
        assert_eq!(pvp.bind(&words("NO")).unwrap().0["enabled"], false);
        assert!(pvp.bind(&words("maybe")).is_err());
        assert_eq!(pvp.risk, Risk::Danger, "an unknown risk value counts as danger");
    }

    #[test]
    fn usage_marks_optional_inputs() {
        let cat = Catalog::from_module(&module(), None);
        assert_eq!(cat.find("give").unwrap().usage(), "give <player> <item> [amount]");
        assert_eq!(
            cat.find("difficulty").unwrap().usage(),
            "difficulty <peaceful|easy|hard>"
        );
        assert_eq!(cat.find("give").unwrap().risk, Risk::Caution);
        assert_eq!(cat.find("save-all").unwrap().risk, Risk::Caution);
    }

    #[test]
    fn module_locales_override_labels() {
        let locales = json!({ "commands": { "give": { "label": "아이템 지급", "inputs": { "player": { "label": "플레이어" } } } } });
        let cat = Catalog::from_module(&module(), Some(&locales));
        let give = cat.find("give").unwrap();
        assert_eq!(give.label, "아이템 지급");
        assert_eq!(give.inputs[0].label, "플레이어");
        assert_eq!(give.description, "Give an item");
    }

    #[test]
    fn instance_hook_and_extension_commands_are_added_once() {
        let mut cat = Catalog::from_module(&module(), None);
        cat.add_instance_commands(&[
            json!({ "name": "give", "source": "module" }),
            json!({ "name": "lp", "label": "LuckPerms", "source": "module", "group": "LuckPerms" }),
            json!({ "name": "backup-now", "source": "extension", "extension": "backup" }),
            json!({ "name": "Backup-Now", "source": "extension", "extension": "other" }),
        ]);
        assert_eq!(cat.find("lp").unwrap().label, "LuckPerms");
        assert_eq!(cat.find("backup-now").unwrap().extension.as_deref(), Some("backup"));
        assert_eq!(cat.commands.iter().filter(|c| c.name.eq_ignore_ascii_case("give")).count(), 1);
        assert_eq!(cat.commands.iter().filter(|c| c.name.eq_ignore_ascii_case("backup-now")).count(), 1);
    }

    #[test]
    fn instance_contract_keeps_translations_and_replaces_static_arguments() {
        let mut cat = Catalog::from_module(
            &json!({"commands":{"fields":[{"name":"old"},{"name":"give","label":"Give","method":"module"}]}}),
            Some(&json!({"commands":{"give":{"label":"지급"}}})),
        );
        cat.add_instance_commands(&[
            json!({"name":"give","method":"console","source":"module","aliases":["gift"],"risk":"danger",
                   "inputs":[{"name":"count","type":"integer","required":true,"min":1}]}),
            json!({"name":"reload-extra","method":"rest","source":"module","group":"Extra"}),
        ]);
        assert!(cat.find("old").is_none());
        let give = cat.find("gift").unwrap();
        assert_eq!(
            (&*give.label, &*give.method, give.risk),
            ("지급", "console", Risk::Danger)
        );
        assert!(give.bind(&words("2.5")).is_err());
        assert_eq!(cat.find("reload-extra").unwrap().method, "rest");
    }

    #[test]
    fn declared_argument_boundaries_do_not_consume_an_extra_word() {
        let cat = Catalog::from_module(
            &json!({"commands":{"fields":[
                {"name":"move","inputs":[{"name":"target","syntax":"quoted"},{"name":"zone","syntax":"word"}]},
                {"name":"notice","inputs":[{"name":"message","syntax":"rest"}]}
            ]}}),
            None,
        );
        let cmd = cat.find("move").unwrap();
        assert!(cmd.bind(&words("alice zone more")).is_err());
        assert_eq!(
            cmd.bind(&[r#""Alice Lee""#.into(), "area".into()]).unwrap().0["target"],
            "Alice Lee"
        );
        assert!(cmd.bind(&[r#"A"lice"#.into(), "area".into()]).is_err());
        assert_eq!(
            cat.find("notice").unwrap().bind(&words("new message")).unwrap().0["message"],
            "new message"
        );
    }

    #[test]
    fn instance_contract_recognizes_sensitive_templates_and_named_passwords() {
        let mut cat = Catalog::default();
        cat.add_instance_commands(&[json!({"name":"create","aliases":["invite"],"sensitive":true,
            "console_template":"create-user {login} {password}",
            "inputs":[{"name":"login","type":"text","required":true},{"name":"password","type":"password"}]})]);
        assert_eq!(cat.masked("invite Alex example").as_deref(), Some("invite Alex ••••"));
        for text in [
            "create password=example login=Alex",
            "create-user Alex example",
            ":raw /create-user Alex example",
            "  :raw /create-user Alex example",
        ] {
            assert!(cat.masked(text).is_some_and(|s| !s.contains("example")), "{text}");
        }
        assert!(cat.masked("players").is_none());
    }
}
