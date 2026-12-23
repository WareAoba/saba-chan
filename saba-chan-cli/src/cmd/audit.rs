//! `audit` — 누가 어디서 서버를 켜고 끄고 명령을 보냈는지 (데몬 감사 로그)
//!
//! `-f`는 이어서 데몬 이벤트 스트림의 `action.run`을 한 줄씩 따라간다.
//! `--since`·`--until`은 기간, `--export`는 그 기간의 기록을 모두 데몬이 CSV로 쓴다

use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::{self, s};
use serde_json::Value;

/// 스트림이 끊겼을 때 다시 붙기 전 기다림
const RETRY: std::time::Duration = std::time::Duration::from_secs(2);

pub struct Opts<'a> {
    pub server: Option<&'a str>,
    pub limit: usize,
    pub follow: bool,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub export: Option<&'a std::path::Path>,
}

pub async fn run(ctx: &Ctx, o: Opts<'_>) -> Result<()> {
    let id = match o.server {
        Some(q) => Some(crate::resolve::server(ctx, Some(q)).await?.id),
        None => None,
    };
    let since = o.since.map(|v| day(v, false)).transpose()?;
    let until = o.until.map(|v| day(v, true)).transpose()?;
    if let Some(file) = o.export {
        let path = crate::cmd::config::daemon_path(ctx, file)?;
        let r = ctx.api.export_audit(&path, id.as_deref(), since, until).await.map_err(export_error)?;
        let count = r.get("count").and_then(Value::as_u64).unwrap_or(0);
        ctx.out.done(&t!("audit.exported", path = path, count = count), &r);
        return Ok(());
    }
    // 목록을 읽기 전에 붙어야 그 사이에 일어난 일을 놓치지 않는다
    let mut events = if o.follow { Some(ctx.api.events(None).await?) } else { None };
    let r = ctx.api.audit(id.as_deref(), o.limit, since, until).await?;
    ctx.out.data(&r, |r| {
        let entries = r.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
        if entries.is_empty() {
            say!("{}", output::dim(&t!("audit.empty")));
            return;
        }
        let mut t = output::table(&[t!("audit.when"), t!("audit.from"), t!("noun.server"), t!("audit.what"), t!("audit.result")]);
        for e in &entries {
            t.add_row(row(e));
        }
        output::print_table(t);
    });
    let Some(mut stream) = events.take() else { return Ok(()) };

    let mut last = None;
    loop {
        match stream.next().await {
            Ok(Some(event)) => {
                last = event.id.or(last);
                if event.kind != "action.run"
                    || id.as_deref().is_some_and(|id| s(&event.data, "instanceId") != id)
                    || !in_period(&event.data, since, until)
                {
                    continue;
                }
                if ctx.out.json {
                    say!("{}", output::event_line(serde_json::json!({ "event": event.kind, "data": event.data })));
                } else {
                    say!("{}", row(&event.data).join("  "));
                }
            }
            // 데몬이 다시 켜지는 중일 수 있다: 마지막 번호로 다시 붙는다
            Ok(None) | Err(_) => loop {
                tokio::time::sleep(RETRY).await;
                if let Ok(fresh) = ctx.api.events(last).await {
                    stream = fresh;
                    break;
                }
            },
        }
    }
}

/// 데몬의 내보내기 오류 문구는 영문이다: 아는 코드는 이 언어 문구로 바꾼다
fn export_error(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<crate::error::CliError>() {
        Some(crate::error::CliError::Api { code: Some(code), .. }) if matches!(code.as_str(), "write_failed" | "invalid_path") => {
            crate::error::failed(t!(&format!("audit.export_{code}")))
        }
        _ => e,
    }
}

/// 기록·이벤트의 시각(`ts`·`at`)이 `since` 이상 `until` 미만인가
fn in_period(e: &Value, since: Option<u64>, until: Option<u64>) -> bool {
    let at = e.get("ts").or_else(|| e.get("at")).and_then(Value::as_u64).unwrap_or(0);
    since.is_none_or(|s| at >= s) && until.is_none_or(|u| at < u)
}

/// `2026-10-01`·`today`·`7d`(오늘 포함 7일) → 그날 0시(이 PC 시간대, unix 초). `end`면 그날 끝(다음 날 0시)
fn day(value: &str, end: bool) -> Result<u64> {
    use jiff::{civil::Date, Span};
    let bad = || crate::error::usage(t!("audit.bad_date", value = value));
    let now = saba_chan_updater_lib::timestamp::local_now();
    let today = now.date();
    let date = if value == "today" {
        today
    } else if let Some(n) = value
        .strip_suffix('d')
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n >= 1)
    {
        let days = Span::new()
            .try_days(i64::try_from(n - 1).map_err(|_| bad())?)
            .map_err(|_| bad())?;
        today.checked_sub(days).map_err(|_| bad())?
    } else {
        let parts: Vec<&str> = value.split('-').collect();
        match parts[..] {
            [y, m, d] if y.len() == 4 && m.len() == 2 && d.len() == 2 => Date::new(
                y.parse().map_err(|_| bad())?,
                m.parse().map_err(|_| bad())?,
                d.parse().map_err(|_| bad())?,
            )
            .map_err(|_| bad())?,
            _ => return Err(bad()),
        }
    };
    let date = if end { date.tomorrow().map_err(|_| bad())? } else { date };
    saba_chan_updater_lib::timestamp::first_instant(now.time_zone(), date.at(0, 0, 0, 0))
        .map(|t| t.as_second().max(0) as u64)
        .ok_or_else(bad)
}

/// 기록 한 줄 (`/api/audit`의 `ts`, 이벤트의 `at`)
fn row(e: &Value) -> Vec<String> {
    let from = match s(e, "user") {
        "" => s(e, "source").to_string(),
        user => format!("{} ({})", s(e, "source"), user),
    };
    // 원격 데몬에 중계한 조작(`remote`)은 서버 대신 그 데몬
    let server = [s(e, "instance"), s(e, "instanceId"), s(e, "daemon")].into_iter().find(|v| !v.is_empty()).unwrap_or("");
    // 인자가 없는 명령(백업 안의 저장 명령 등)은 빈 `{}`·`[]`를 붙이지 않는다
    let args = match s(e, "args") {
        "{}" | "[]" | "null" => "",
        args => args,
    };
    let what = match (s(e, "action"), s(e, "command")) {
        (action, "") => action.to_string(),
        (action, cmd) => format!("{} {} {}", action, cmd, args).trim_end().to_string(),
    };
    let ok = if e.get("ok").and_then(Value::as_bool) == Some(true) {
        console::style("✓").green().to_string()
    } else {
        let status = e.get("status").and_then(Value::as_u64).unwrap_or(0);
        console::style(format!("✗ {} {}", status, s(e, "code")).trim_end().to_string()).red().to_string()
    };
    let when = e.get("ts").or_else(|| e.get("at")).and_then(Value::as_u64).map(output::ago).unwrap_or_default();
    vec![when, from, server.to_string(), what, ok]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_range_covers_whole_days_and_the_end_day_too() {
        let since = day("2026-10-01", false).unwrap();
        let until = day("2026-10-03", true).unwrap();
        // 1일 0시부터 3일 끝까지 (서머타임이 끼면 한 시간 차이)
        assert!((until - since).abs_diff(3 * 86_400) <= 3_600, "{since}..{until}");
    }

    #[test]
    fn today_and_n_days_count_back_from_the_start_of_today() {
        let now = jiff::Timestamp::now().as_second() as u64;
        let today = day("today", false).unwrap();
        assert!(today <= now && now - today < 86_400);
        assert!((today - day("7d", false).unwrap()).abs_diff(6 * 86_400) <= 3_600);
    }

    #[test]
    fn followed_events_keep_to_the_period() {
        let e = |at: u64| serde_json::json!({ "at": at });
        assert!(in_period(&e(150), Some(100), Some(200)));
        assert!(!in_period(&e(250), Some(100), Some(200)));
        assert!(!in_period(&e(50), Some(100), None));
        assert!(in_period(&e(50), None, None));
    }

    #[test]
    fn a_failed_export_is_told_in_the_users_language() {
        crate::i18n::init("ko");
        let api = |code: &str| {
            anyhow::Error::from(crate::error::CliError::Api {
                status: 500,
                code: Some(code.into()),
                message: "Could not write the audit export: denied".into(),
                body: serde_json::json!({}),
            })
        };
        for code in ["write_failed", "invalid_path"] {
            let msg = export_error(api(code)).to_string();
            assert!(!msg.contains("Could not write"), "{code}: {msg}");
            assert_eq!(msg, t!(&format!("audit.export_{code}")));
        }
        assert!(export_error(api("other")).to_string().contains("Could not write"));
    }

    #[test]
    fn a_wrong_date_is_refused() {
        for bad in [
            "",
            "2026-13-01",
            "yesterday",
            "0d",
            "26-10-01",
            "2026-2-01",
            "18446744073709551615d",
        ] {
            assert!(day(bad, false).is_err(), "{bad}");
        }
    }

    /// 백업 안의 저장 명령처럼 인자가 없는 명령은 `{}`를 붙이지 않고, 실패는 이유 코드를 함께 적는다 (#14)
    #[test]
    fn empty_args_are_hidden_and_failures_name_their_reason() {
        let line = row(&serde_json::json!({ "ts": 1, "source": "discord", "action": "command", "command": "save-on", "args": "{}", "ok": true }));
        assert_eq!(line[3], "command save-on");
        let failed = row(&serde_json::json!({ "ts": 1, "source": "gui", "action": "backup", "ok": false, "status": 409, "code": "backup_busy" }));
        assert!(console::strip_ansi_codes(&failed[4]).ends_with("409 backup_busy"), "{}", failed[4]);
    }

    #[test]
    fn a_relayed_change_names_the_remote_daemon() {
        let e = serde_json::json!({ "source": "gui", "action": "remote", "instanceId": "", "daemon": "게임 PC", "command": "POST /api/instance/x/start", "ok": true });
        let row = super::row(&e);
        assert_eq!(row[2], "게임 PC");
        assert_eq!(row[3], "remote POST /api/instance/x/start");
    }
}
