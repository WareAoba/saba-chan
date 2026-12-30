use std::process::Command;
use unicode_width::UnicodeWidthStr;

fn help(args: &[&str]) -> String {
    let data = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_saba-chan-cli"))
        .env("SABA_DATA_DIR", data.path())
        .env_remove("SABA_DAEMON")
        .args(["--lang", "ko", "--no-color"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn korean_help_groups_commands_and_keeps_aliases_in_80_columns() {
    let text = help(&["--help"]);
    for label in [
        "사용법",
        "도움말",
        "서버 관리",
        "설치와 연결",
        "백업과 예약",
        "옵션",
        "--version",
    ] {
        assert!(text.contains(label), "{label}");
    }
    for label in [
        "Usage:",
        "Commands:",
        "Options:",
        "Print help",
        "Print version",
        "[alias:",
    ] {
        assert!(!text.contains(label), "{label}");
    }
    for line in text.lines() {
        assert!(line.width() <= 80, "{line}");
    }
    let tree: serde_json::Value = serde_json::from_str(&help(&["help", "--json"])).unwrap();
    for arg in tree["globalArgs"].as_array().unwrap() {
        let flag = format!("--{}", arg["long"].as_str().unwrap());
        let line = text
            .lines()
            .find(|line| line.split_whitespace().any(|part| part == flag))
            .unwrap();
        let next = line.split_once(&flag).unwrap().1.trim_start();
        if let Some(value) = arg["valueName"].as_str() {
            assert!(next.starts_with(&format!("<{value}>")), "{line}");
        } else {
            assert!(!next.starts_with('<'), "{line}");
        }
    }
    for cmd in tree["command"]["subcommands"].as_array().unwrap() {
        let name = cmd["name"].as_str().unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.split_whitespace().next() == Some(name))
                .count(),
            1,
            "{name}"
        );
        for alias in cmd["aliases"].as_array().unwrap() {
            assert!(text.contains(&format!("별칭  {}]", alias.as_str().unwrap())), "{name}");
        }
    }
    assert!(help(&["help"]).contains("백업과 예약"));
}
