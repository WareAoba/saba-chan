//! 최상위 도움말에만 쓰는 작업별 색인. 하위 명령 도움말과 JSON은 원래 설명을 그대로 쓴다.

use crate::i18n::{fill, t, try_t};
use clap::Command;
use unicode_width::UnicodeWidthStr;

pub(super) fn with_help(cmd: Command) -> Command {
    // 새 항목이 없는 번역 파일을 설치한 경우에도 clap의 도움말은 볼 수 있다.
    let Some(usage) = try_t("help.usage") else {
        return cmd;
    };
    let exe = std::env::args_os().next().unwrap_or_default();
    let bin = std::path::Path::new(&exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd.get_name());
    let width = console::Term::stdout()
        .size_checked()
        .map_or(80, |(_, w)| usize::from(w).clamp(24, 80));
    let mut out = Vec::new();
    if let Some(about) = cmd.get_about() {
        row(&mut out, "", &about.to_string(), "", width);
        out.push(String::new());
    }
    for line in [usage, t("help.lookup")] {
        let text = fill(&line, &[("binary", bin.to_owned())]);
        if text.width() <= width {
            out.push(text);
        } else {
            row(&mut out, "", &text, "", width);
        }
    }

    let groups = ["server", "setup", "schedule", "activity", "settings", "tools"];
    let mut grouped = groups.map(|_| Vec::new());
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        let group = match sub.get_name() {
            "status" | "server" | "start" | "stop" | "restart" | "console" | "run" => 0,
            "daemon" | "module" | "extension" | "bot" | "install" | "uninstall" | "remote" => 1,
            "backup" | "schedule" => 2,
            "monitor" | "audit" | "events" | "notice" => 3,
            "chatbot" | "update" | "config" | "perm" | "sandbox" => 4,
            _ => 5,
        };
        grouped[group].push(sub);
    }
    let alias = t("help.alias");
    for (key, group) in groups.into_iter().zip(grouped) {
        out.push(String::new());
        out.push(t(&format!("help.group_{key}")));
        for sub in group {
            let name = sub.get_name();
            let about = try_t(&format!("help.brief.{name}"))
                .or_else(|| sub.get_about().map(ToString::to_string))
                .unwrap_or_default();
            let names = sub.get_visible_aliases().collect::<Vec<_>>().join(", ");
            let note = if !names.is_empty() {
                format!("[{alias}  {names}]")
            } else if name == "run" {
                t("help.run_example")
            } else {
                String::new()
            };
            row(&mut out, &format!("  {name:<13}"), &about, &note, width);
        }
    }
    out.push(String::new());
    out.push(t("help.options"));
    let mut args: Vec<_> = cmd.get_arguments().filter(|a| !a.is_hide_set()).collect();
    args.sort_by_key(|a| a.get_long());
    for arg in args {
        let short = arg.get_short().map_or_else(|| "    ".to_owned(), |s| format!("-{s}, "));
        let mut label = format!("{short}--{}", arg.get_long().unwrap_or(arg.get_id().as_str()));
        if arg.get_action().takes_values() {
            for value in arg.get_value_names().unwrap_or_default() {
                label.push_str(&format!(" <{value}>"));
            }
        }
        let text = if arg.get_id() == "daemon" {
            t("help.daemon_option")
        } else {
            arg.get_help().map(ToString::to_string).unwrap_or_default()
        };
        row(&mut out, &format!("  {label:<21}"), &text, "", width);
    }
    row(&mut out, "  -h, --help           ", &t("help.print_help"), "", width);
    row(&mut out, "  -V, --version        ", &t("help.print_version"), "", width);
    if let Some(footer) = cmd.get_after_help() {
        out.push(String::new());
        for text in footer.to_string().lines() {
            row(&mut out, "", text, "", width);
        }
    }
    cmd.override_help(out.join("\n"))
}

/// 한글은 두 칸이다. 설명이 길면 같은 열에서 이어 쓰고 좁은 창에서는 이름 아래에 쓴다.
fn row(out: &mut Vec<String>, label: &str, text: &str, note: &str, width: usize) {
    let mut line = label.to_owned();
    if !label.is_empty() && width < 56 {
        out.push(label.trim_end().to_owned());
        line = if width < 32 { "  " } else { "    " }.into();
    }
    let indent = " ".repeat(line.width());
    for word in text.split_whitespace() {
        let space = usize::from(line != indent && !line.ends_with(' '));
        if line.width() + space + word.width() > width {
            out.push(line.trim_end().to_owned());
            line.clone_from(&indent);
        } else if space != 0 {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !note.is_empty() {
        if line.width() + 2 + note.width() > width {
            out.push(line);
            line = indent;
        } else {
            let column = (width - 21).max(line.width() + 2);
            line.push_str(&" ".repeat(column - line.width()));
        }
        line.push_str(note);
    }
    out.push(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_help_keeps_aliases_and_indents_wrapped_descriptions() {
        let mut lines = Vec::new();
        row(
            &mut lines,
            "  schedule     ",
            "서버 시작과 정지, 업데이트, 백업 작업 예약",
            "[별칭  schedules]",
            32,
        );
        assert_eq!(lines[0], "  schedule");
        assert!(lines[1..].iter().all(|l| l.starts_with("    ") && l.width() <= 32));
        assert!(lines.last().unwrap().ends_with("[별칭  schedules]"));
    }
}
