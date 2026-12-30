use super::*;
use crate::module_loader::{CommandAliasInfo, ModuleCommands};
use serde_json::json;

fn input(name: &str, ty: &str, required: bool) -> CommandInput {
    CommandInput {
        name: name.into(),
        label: None,
        input_type: Some(ty.into()),
        required: Some(required),
        placeholder: None,
        default: None,
        min: None,
        max: None,
        ..Default::default()
    }
}

fn field(name: &str, method: &str, inputs: Vec<CommandInput>) -> CommandField {
    CommandField {
        name: name.into(),
        label: name.into(),
        description: None,
        method: Some(method.into()),
        http_method: None,
        endpoint_template: None,
        console_template: None,
        risk: None,
        inputs,
        remote: true,
        ..Default::default()
    }
}

fn module() -> ModuleMetadata {
    let mut give = field("give", "rcon", vec![input("player", "text", true), input("item", "text", true), {
        let mut amount = input("amount", "number", true);
        amount.default = Some(toml::Value::Integer(1));
        amount.min = Some(1.0);
        amount.max = Some(64.0);
        amount
    }]);
    give.console_template = Some("give {player} {item} {amount}".into());

    let mut say = field("say", "console", vec![input("message", "text", true)]);
    say.console_template = Some("say {message}".into());

    let mut announce = field("announce", "rest", vec![input("message", "text", true)]);
    announce.http_method = Some("post".into());
    announce.endpoint_template = Some("/v1/api/announce".into());

    let mut weather = field("weather", "console", vec![{
        let mut kind = input("type", "text", true);
        kind.options = Some(vec!["clear".into(), "rain".into()]);
        kind
    }]);
    weather.console_template = Some("weather {type}".into());

    let mut meta = crate::module_loader::parse_module_toml(
        "[module]\nname = \"game\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n",
    )
    .expect("minimal module.toml");
    meta.commands = Some(ModuleCommands {
        fields: vec![give, say, announce, weather, field("kickall", "dual", vec![]), field("odd", "ftp", vec![])],
        ..Default::default()
    });
    meta.command_aliases.insert(
        "say".into(),
        CommandAliasInfo { aliases: vec!["말".into()], description: None },
    );
    meta
}

fn plan_of(command: &str, args: Value) -> Result<Plan, PlanError> {
    plan(&module(), &Request::parse(command, &args))
}

#[test]
fn one_line_input_fills_inputs_in_order_and_defaults_the_rest() {
    assert_eq!(
        plan_of("give Steve diamond", Value::Null),
        Ok(Plan::Console { line: "give Steve diamond 1".into() })
    );
}

#[test]
fn last_input_takes_the_remaining_words() {
    assert_eq!(
        plan_of("say hello there world", Value::Null),
        Ok(Plan::Console { line: "say hello there world".into() })
    );
}

#[test]
fn named_and_positional_args_give_the_same_plan() {
    let named = plan_of("give", json!({ "player": "Steve", "item": "stone", "amount": "3" }));
    let positional = plan_of("give", json!(["Steve", "stone", "3"]));
    assert_eq!(named, positional);
    assert_eq!(named, Ok(Plan::Console { line: "give Steve stone 3".into() }));
}

#[test]
fn aliases_and_case_find_the_command() {
    assert_eq!(plan_of("말 안녕", Value::Null), Ok(Plan::Console { line: "say 안녕".into() }));
    assert_eq!(plan_of("SAY hi", Value::Null), Ok(Plan::Console { line: "say hi".into() }));
}

#[test]
fn rest_commands_build_endpoint_method_and_body() {
    let Ok(Plan::Rest { endpoint, http_method, body }) = plan_of("announce", json!({ "message": "hi" })) else {
        panic!("expected REST plan");
    };
    assert_eq!(endpoint, "/v1/api/announce");
    assert_eq!(http_method, "POST");
    assert_eq!(Value::Object(body), json!({ "message": "hi" }));
}

#[test]
fn module_method_and_its_old_names_go_to_lifecycle() {
    assert_eq!(
        plan_of("kickall", Value::Null),
        Ok(Plan::Module { command: "kickall".into(), args: Map::new() })
    );
}

#[test]
fn unknown_commands_pass_through_as_one_line() {
    assert_eq!(plan_of("tp Steve 0 64 0", Value::Null), Ok(Plan::Raw { line: "tp Steve 0 64 0".into() }));
    assert_eq!(plan_of("tp", json!(["Steve", "Alex"])), Ok(Plan::Raw { line: "tp Steve Alex".into() }));
}

#[test]
fn invalid_input_is_rejected_with_the_field() {
    let missing = plan_of("give", Value::Null).unwrap_err();
    assert_eq!((missing.code, missing.field.as_deref()), ("missing_argument", Some("player")));

    let not_number = plan_of("give Steve stone lots", Value::Null).unwrap_err();
    assert_eq!((not_number.code, not_number.field.as_deref()), ("invalid_argument", Some("amount")));

    let out_of_range = plan_of("give Steve stone 65", Value::Null).unwrap_err();
    assert_eq!(out_of_range.code, "invalid_argument");

    let not_an_option = plan_of("weather snow", Value::Null).unwrap_err();
    assert_eq!((not_an_option.code, not_an_option.field.as_deref()), ("invalid_argument", Some("type")));
    assert_eq!(plan_of("weather rain", Value::Null), Ok(Plan::Console { line: "weather rain".into() }));

    assert_eq!(plan_of("odd", Value::Null).unwrap_err().code, "unsupported_method");
}

#[test]
fn error_codes_come_from_the_body_or_the_status() {
    assert_eq!(error_code(500, &json!({ "error_code": "player_offline" })), "player_offline");
    assert_eq!(error_code(401, &json!({})), "auth_failed");
    assert_eq!(error_code(503, &json!({})), "server_not_running");
    assert_eq!(error_code(500, &Value::Null), "internal_server_error");
}

/// 콘솔 한 줄에서 값은 자기 자리만 채운다 (입력 검증). 뒤에 다른 자리가 오는 값은 한 단어여야 하고,
/// 템플릿이 따옴표로 감싼 자리는 공백을 받되 따옴표는 받지 않는다. 마지막 자리는 남은 말을 모두 받는다
#[test]
fn a_console_value_fills_only_its_own_place() {
    let err = plan_of("give", json!({ "player": "Steve extra", "item": "diamond" })).unwrap_err();
    assert_eq!((err.code, err.field.as_deref()), ("invalid_argument", Some("player")));
    let err = plan_of("give", json!({ "player": "Steve", "item": "diamond\tx" })).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("item"));
    assert_eq!(plan_of("say", json!({ "message": "hello there" })), Ok(Plan::Console { line: "say hello there".into() }));

    let mut meta = module();
    let mut xp = field("addxp", "console", vec![input("player", "text", true), input("amount", "text", true)]);
    xp.console_template = Some("addxp \"{player}\" fitness={amount}".into());
    meta.commands.as_mut().unwrap().fields.push(xp);
    let named = |args: Value| plan(&meta, &Request::parse("addxp", &args));
    assert_eq!(named(json!({ "player": "Mr Smith", "amount": "5" })), Ok(Plan::Console { line: "addxp \"Mr Smith\" fitness=5".into() }));
    let err = named(json!({ "player": "Mr\" x \"", "amount": "5" })).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("player"));
}

/// 값 안의 `{자리}`는 다시 채우지 않는다: 앞 값이 뒤 자리를 불러와 여러 낱말 값을 중간에 넣으면 안 된다
#[test]
fn a_value_cannot_pull_another_input_into_its_place() {
    let mut meta = module();
    let mut check = field("check", "console", vec![input("group", "text", true), input("node", "text", true)]);
    check.console_template = Some("lp group {group} permission check {node}".into());
    meta.commands.as_mut().unwrap().fields.push(check);
    let line = plan(&meta, &Request::parse("check", &json!({ "group": "{node}", "node": "a b c" })));
    assert_eq!(line, Ok(Plan::Console { line: "lp group {node} permission check a b c".into() }));
}

#[test]
fn a_line_break_inside_an_argument_cannot_add_a_second_console_command() {
    for value in ["hi\nop attacker", "hi\rop attacker", "hi\0op attacker"] {
        let err = plan_of("say", json!({ "message": value })).unwrap_err();
        assert_eq!((err.code, err.field.as_deref()), ("invalid_argument", Some("message")), "{value:?}");
    }
}

#[test]
fn instance_commands_come_after_module_commands_and_bind_like_them() {
    let extra = InstanceCommands::parse(&json!({
        "commands": [
            { "name": "lp-user-info", "label": "User info", "method": "console", "console_template": "lp user {user} info",
              "risk": "safe", "group": "LuckPerms",
              "inputs": [{ "name": "user", "type": "text", "required": true }] },
            // 인스턴스의 정식 이름이 정적 양식의 별명보다 먼저다. 같은 정식 이름이면 정적 양식을 쓴다.
            { "name": "말", "label": "native", "method": "console", "console_template": "native {text}", "inputs":[{"name":"text"}] },
            { "name": "SAY", "label": "shadow", "method": "console", "console_template": "nope" },
            { "name": "home", "label": "/home", "method": "rcon", "console_template": "home {args}",
              "inputs": [{ "name": "args", "type": "text", "required": false }] },
            // 모양이 틀린 항목은 건너뛴다
            { "name": "two words", "label": "x" },
            { "label": "no name" },
            { "name": "nul\u{0}x", "label": "x", "method": "console", "console_template": "x" },
            { "name": "split", "label": "x", "method": "console", "console_template": "say a\nstop" },
        ],
        "components": [{ "id": "LuckPerms", "kind": "paper" }],
    }));
    assert_eq!(extra.fields.len(), 4);
    assert_eq!(extra.groups.get("lp-user-info").map(String::as_str), Some("LuckPerms"));
    assert_eq!(extra.components[0]["id"], "LuckPerms");

    let merged = with_instance_commands(&module(), &extra);
    let plan_with = |line: &str| plan(&merged, &Request::parse(line, &Value::Null));
    assert_eq!(
        plan_with("lp-user-info Steve"),
        Ok(Plan::Console {
            line: "lp user Steve info".into()
        })
    );
    assert_eq!(plan_with("home"), Ok(Plan::Console { line: "home".into() }));
    assert_eq!(
        plan_with("home bed 2"),
        Ok(Plan::Console {
            line: "home bed 2".into()
        })
    );
    assert_eq!(
        plan_with("말 hi"),
        Ok(Plan::Console {
            line: "native hi".into()
        })
    );
    assert_eq!(plan_with("SAY hi"), Ok(Plan::Console { line: "say hi".into() }));
    assert_eq!(plan_with("lp-user-info").unwrap_err().code, "missing_argument");
}

/// 위험도는 safe·caution·danger만 그대로 둔다. 없으면 caution, 모르는 값(오타·대소문자 다름)은 danger로 다룬다
#[test]
fn unknown_risk_values_count_as_danger() {
    assert_eq!(risk_of(None), "caution");
    for (given, want) in [("safe", "safe"), ("caution", "caution"), ("danger", "danger"), ("Safe", "danger"), ("dangerous", "danger"), ("", "danger")] {
        assert_eq!(risk_of(Some(given)), want, "{given}");
    }
    let hooked = InstanceCommands::parse(&json!({ "commands": [{ "name": "wipe", "label": "Wipe", "method": "console", "console_template": "wipe", "risk": "DANGER" }] }));
    assert_eq!(hooked.fields[0].risk.as_deref(), Some("danger"));
}

/// 틀린 인자는 무엇이 틀렸는지(`rule`)와 그 기준(`params`)을 함께 준다. 문구는 받는 쪽이 자기 언어로 쓴다
#[test]
fn invalid_input_names_the_rule_and_its_bounds() {
    let not_number = plan_of("give Steve stone lots", Value::Null).unwrap_err();
    assert_eq!(not_number.rule, Some("not_number"));
    assert_eq!(not_number.params["value"], "lots");
    let out_of_range = plan_of("give Steve stone 65", Value::Null).unwrap_err();
    assert_eq!(out_of_range.rule, Some("out_of_range"));
    assert_eq!((out_of_range.params["min"].clone(), out_of_range.params["max"].clone()), (json!(1.0), json!(64.0)));
    let not_option = plan_of("weather snow", Value::Null).unwrap_err();
    assert_eq!(not_option.rule, Some("not_option"));
    assert_eq!(not_option.params["options"], json!(["clear", "rain"]));
    let missing = plan_of("give", Value::Null).unwrap_err();
    assert_eq!(missing.rule, Some("missing"));
}

#[test]
fn boolean_inputs_take_only_yes_or_no_words() {
    let mut meta = module();
    meta.commands.as_mut().unwrap().fields.push(field("pvp", "module", vec![input("on", "boolean", true)]));
    let bind = |v: &str| plan(&meta, &Request::parse(&format!("pvp {}", v), &Value::Null));
    for (word, value) in [("true", true), ("on", true), ("yes", true), ("false", false), ("off", false), ("no", false)] {
        let args = match bind(word) {
            Ok(Plan::Module { args, .. }) => args,
            other => panic!("{word}: {other:?}"),
        };
        assert_eq!(args["on"], json!(value), "{word}");
    }
    assert_eq!(bind("maybe").unwrap_err().rule, Some("not_boolean"));
}

/// 인자를 받지 않는 명령에 붙인 말은 버리지 않고 알린다 (`save-all now`가 조용히 `save-all`이 되지 않게)
#[test]
fn words_after_a_command_without_inputs_are_rejected() {
    let mut meta = module();
    meta.commands.as_mut().unwrap().fields.push(field("save-all", "console", vec![]));
    let err = plan(&meta, &Request::parse("save-all now", &Value::Null)).unwrap_err();
    assert_eq!((err.code, err.rule), ("invalid_argument", Some("too_many")));
    assert!(plan(&meta, &Request::parse("save-all", &Value::Null)).is_ok());
}

fn command_contract() -> ModuleMetadata {
    let mut meta = module();
    let extra = InstanceCommands::parse(&json!({"commands": [
        {"name":"move", "method":"console", "label":"Move", "console_template":"move {from} {to}",
         "inputs":[{"name":"from","syntax":"quoted","required":true},{"name":"to","syntax":"quoted"}]},
        {"name":"block","method":"module","label":"Block","inputs":[{"name":"user","required":true},{"name":"reason","syntax":"rest"}]},
        {"name":"mode","method":"console","label":"Mode","console_template":"mode","inputs":[]},
        {"name":"mode-set","method":"console","label":"Set","console_template":"mode set {value}",
         "inputs":[{"name":"value","type":"integer","min":0,"max":20,"required":true}]},
        {"name":"tag","method":"console","label":"Tag","console_template":"tag {id} {value} {scope}",
         "inputs":[{"name":"id","pattern":"[A-Z]{2}","required":true},{"name":"value","syntax":"quoted","required":true},{"name":"scope"}]},
        {"name":"message","method":"console","label":"Message","console_template":"message \"{text}\"","inputs":[{"name":"text"}]}
    ]}));
    meta.commands.as_mut().unwrap().fields.extend(extra.fields);
    meta
}

#[test]
fn contract_binds_quoted_arguments_without_rewriting_the_trailing_text() {
    let meta = command_contract();
    let line = |s| plan(&meta, &Request::parse(s, &Value::Null));
    assert_eq!(
        line(r#"block "A B" two   words"#),
        Ok(Plan::Module {
            command: "block".into(),
            args: json!({"user":"A B","reason":"two   words"})
                .as_object()
                .unwrap()
                .clone(),
        })
    );
    assert_eq!(
        line(r#"move "A B" C"#),
        Ok(Plan::Console {
            line: r#"move "A B" "C""#.into()
        })
    );
    assert_eq!(
        line(r#"message "two words""#),
        Ok(Plan::Console {
            line: r#"message "two words""#.into()
        })
    );
    assert_eq!(
        line(r#"move "A B""#),
        Ok(Plan::Console {
            line: r#"move "A B""#.into()
        })
    );
    assert!(line(r#"move "A B"#).is_err());
    assert!(line("move A B C").is_err());
    for value in ["two words", r#""two words""#] {
        let req = Request::parse("tag", &json!({"id":"AA","value":value}));
        assert_eq!(
            plan(&meta, &req),
            Ok(Plan::Console {
                line: r#"tag AA "two words""#.into()
            })
        );
    }
}

#[test]
fn contract_rejects_unknown_keys_invalid_patterns_and_lossy_numbers() {
    let meta = command_contract();
    let bad = |name, args| plan(&meta, &Request::parse(name, &args)).unwrap_err();
    assert_eq!(
        bad("give", json!({"player":"A","item":"stone","amout":12}))
            .field
            .as_deref(),
        Some("amout")
    );
    assert!(bad("mode", json!({"value":1})).field.is_some());
    assert!(bad("tag", json!({"id":"XAA","value":"test"})).field.is_some());
    for n in [json!(1.5), json!("1.5"), json!(-1), json!(21), json!(true)] {
        assert_eq!(bad("mode-set", json!({"value":n})).field.as_deref(), Some("value"));
    }
    assert_eq!(bad("say hello\nanother", Value::Null).rule, Some("line_break"));
}

#[test]
fn contract_uses_declared_subcommands_and_never_retries_invalid_values_as_raw() {
    let meta = command_contract();
    let line = |s| plan(&meta, &Request::parse(s, &Value::Null));
    assert_eq!(
        line("mode set 4"),
        Ok(Plan::Console {
            line: "mode set 4".into()
        })
    );
    assert_eq!(line("mode set 4"), line("mode-set 4"));
    assert!(line("mode set 90").is_err());
    assert!(line("mode setUnknown 4").is_err());
    assert_eq!(
        line("custom nested  a  b"),
        Ok(Plan::Raw {
            line: "custom nested  a  b".into()
        })
    );
}

#[test]
fn contract_loads_typed_inputs_and_visibility_without_losing_metadata() {
    let manifest = r#"
[module]
schema_version = 2
name = "game"
version = "1.0.0"
entry = "lifecycle.py"
[[settings.fields]]
name = "flavor"
label = "Flavor"
type = "text"
default = "basic"
[commands]
hook = true
watch_paths = ["addons"]
unchanged_patterns = ['^unchanged$']
[[commands.fields]]
name = "place"
label = "Place"
method = "console"
versions = ">=2"
disabled_when = { field = "flavor", equals = "basic" }
console_template = "place {tile} {count}"
sensitive = true
inputs = [{name="tile", syntax="word", pattern="[A-Za-z ]+"}, {name="count", type="integer"}]
"#;
    let parse = crate::module_loader::parse_module_toml;
    let data = serde_json::to_value(parse(manifest).unwrap().commands.unwrap()).unwrap();
    assert_eq!(data["watch_paths"], json!(["addons"]));
    assert_eq!(data["fields"][0]["disabled_when"]["field"], "flavor");
    assert_eq!(data["fields"][0]["inputs"][0]["syntax"], "word");
    for (before, after) in [
        ("addons", "../outside"),
        (">=2", "invalid"),
        ("[A-Za-z ]+", "("),
        ("word", "rest"),
        ("word", "typo"),
        ("field = \"flavor\"", "field = \"missing\""),
    ] {
        assert!(parse(&manifest.replace(before, after)).is_err(), "{after}");
    }
}

#[test]
fn contract_colliding_aliases_never_choose_a_random_command() {
    let mut meta = module();
    meta.command_aliases
        .entry("give".into())
        .or_default()
        .aliases
        .push("말".into());
    assert!(find(&meta, "말").is_none());
    assert!(plan(&meta, &Request::parse("말 Alex stone", &Value::Null)).is_err());
}

#[test]
fn contract_native_forms_match_all_fixed_words_before_sending() {
    let mut meta = command_contract();
    let mut f = field("group-info", "console", vec![input("name", "text", true)]);
    f.console_template = Some("group user {name} info".into());
    meta.commands.as_mut().unwrap().fields.push(f);
    let line = |s| plan(&meta, &Request::parse(s, &Value::Null));
    assert_eq!(line("group user Alex info"), line("group-info Alex"));
    assert_eq!(
        line("group user Alex delete"),
        Ok(Plan::Raw {
            line: "group user Alex delete".into()
        })
    );
}

#[test]
fn contract_hides_the_values_of_invalid_sensitive_arguments() {
    let mut meta = module();
    let mut login = field("login", "console", vec![input("code", "password", true)]);
    login.console_template = Some(r#"login "{code}""#.into());
    meta.commands.as_mut().unwrap().fields.push(login);
    let e = plan(&meta, &Request::parse("login", &json!({"code":"SYNTHETIC\"VALUE"}))).unwrap_err();
    assert!(!e.body().to_string().contains("SYNTHETIC"));
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn amount_plan(raw: &str) -> Result<Plan, PlanError> {
        plan(&module(), &Request::parse("give", &json!({ "player": "Steve", "item": "stone", "amount": raw })))
    }

    fn weather_plan(raw: &str) -> Result<Plan, PlanError> {
        plan(&module(), &Request::parse("weather", &json!({ "type": raw })))
    }

    proptest! {
        /// 숫자 칸: 범위 안의 숫자만 통과하고(빈 칸은 기본값), 거절하면 늘 숫자 아님·범위 밖·줄바꿈 중 하나다
        #[test]
        fn number_inputs_pass_only_in_range_numbers(raw in r"\PC{0,12}|[-+]?[0-9]{1,3}(\.[0-9]{1,2})?|[-+]?(nan|NaN|inf|infinity)") {
            let parsed = raw.trim().parse::<f64>().ok().filter(|n| n.is_finite());
            match amount_plan(&raw) {
                Ok(Plan::Console { line }) if raw.trim().is_empty() => prop_assert_eq!(line, "give Steve stone 1"),
                Ok(Plan::Console { line }) => {
                    let n = parsed.expect("accepted a non-number");
                    prop_assert!((1.0..=64.0).contains(&n), "{:?} -> {}", raw, line);
                }
                Ok(other) => prop_assert!(false, "{:?}", other),
                Err(e) => {
                    prop_assert_eq!(e.code, "invalid_argument");
                    let expected = match parsed {
                        None => "not_number",
                        Some(_) => "out_of_range",
                    };
                    prop_assert_eq!(e.rule, Some(expected), "{:?}", raw);
                }
            }
        }

        /// 고르는 칸: 목록에 있는 값만 통과한다
        #[test]
        fn select_inputs_pass_only_listed_values(raw in "[a-z]{1,6}") {
            let listed = raw == "clear" || raw == "rain";
            match weather_plan(&raw) {
                Ok(_) => prop_assert!(listed, "{:?}", raw),
                Err(e) => {
                    prop_assert!(!listed);
                    prop_assert_eq!(e.rule, Some("not_option"));
                }
            }
        }

        /// 통과한 콘솔 한 줄에는 줄바꿈이 없다 (두 번째 명령이 끼어들지 못한다)
        #[test]
        fn an_accepted_console_line_is_one_line(player in "[A-Za-z0-9_]{1,8}", item in "(?s).{1,10}") {
            if let Ok(Plan::Console { line }) = plan(&module(), &Request::parse("give", &json!({ "player": player, "item": item }))) {
                prop_assert!(!line.contains(['\n', '\r']), "{:?}", line);
            }
        }
    }
}

/// 명령 줄 표본(`tests/fixtures/command-lines.json`): GUI 명령 줄 표시(`commandSyntax.ts`)도 같은 표본을 같게 읽는다
#[test]
fn command_lines_read_like_the_shared_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/command-lines.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut meta = crate::module_loader::parse_module_toml(
        "[module]\nname = \"game\"\nversion = \"1.0.0\"\nentry = \"lifecycle.py\"\n",
    )
    .expect("minimal module.toml");
    let fields: Vec<CommandField> = serde_json::from_value(fixture["commands"].clone()).unwrap();
    for c in fixture["commands"].as_array().unwrap() {
        if let Some(aliases) = c["aliases"].as_array() {
            let aliases = aliases.iter().filter_map(Value::as_str).map(str::to_string).collect();
            meta.command_aliases.insert(
                c["name"].as_str().unwrap().into(),
                CommandAliasInfo {
                    aliases,
                    description: None,
                },
            );
        }
    }
    meta.commands = Some(ModuleCommands {
        fields,
        ..Default::default()
    });

    for case in fixture["lines"].as_array().unwrap() {
        let line = case["line"].as_str().unwrap();
        let req = Request::parse(line, &Value::Null);
        let found = find(&meta, &req.name).map(|f| f.name.clone());
        assert_eq!(json!(found), case["command"], "{line}");
        let planned = plan(&meta, &req);
        match (&case["error"], found) {
            (Value::Object(want), _) => {
                let err = planned.expect_err(line);
                assert_eq!((json!(err.rule), json!(err.field)), (want["rule"].clone(), want["field"].clone()), "{line}");
            }
            (_, Some(name)) => {
                assert!(planned.is_ok(), "{line}: {planned:?}");
                let bound = bind(&find(&meta, &name).unwrap().inputs, &req.args).unwrap();
                assert_eq!(Value::Object(bound), case["args"], "{line}");
            }
            (_, None) => assert_eq!(planned, Ok(Plan::Raw { line: line.to_string() }), "{line}"),
        }
    }
}

/// 서버가 명령을 거절한 답(모듈의 `[commands] failure_patterns`)이면 그 까닭을, 아니면 None
#[test]
fn a_console_answer_matching_a_failure_pattern_is_a_rejection() {
    let patterns = vec![r"(?m)^\[\d\d:\d\d:\d\d\] .*: (?:System chat: )?(?P<reason>Incorrect argument for command)".to_string(), "(?m)^denied".to_string()];
    let reply = "[02:33:25] [Server thread/INFO]: System chat: Incorrect argument for command\n[02:33:25] [Server thread/INFO]: System chat: gamerule keepInventory<--[HERE]";
    assert_eq!(rejected(reply, &patterns), Some(Some("Incorrect argument for command".to_string())));
    // reason 묶음이 없는 모양은 까닭 없이 거절
    assert_eq!(rejected("denied", &patterns), Some(None));
    assert_eq!(rejected("[02:33:25] [Server thread/INFO]: Gamerule keep_inventory is currently set to: false", &patterns), None);
    // 틀린 정규식은 건너뛴다 (로드 때 이미 걸러진다)
    assert_eq!(rejected("denied", &["(".to_string()]), None);
}
