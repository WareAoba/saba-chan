//! `console` — 서버 콘솔 보기·입력, 데몬 로그 따라가기
//!
//! 데몬은 줄마다 순번(`id`)을 주고 `?since=<id>`(그 번호 포함)로 이어 받게 한다.
//! 서버가 다시 뜨면 순번이 0부터 다시 시작하고, 꺼져 있을 때는 디스크 로그(`source: "disk"`)를 주며
//! 이때는 `since`가 무시된다. 그래서 실행 여부·출처가 바뀌면 처음부터 다시 읽는다.
//! 데몬이 다시 뜨며 살아 있는 서버에 다시 붙으면 버퍼 세대(`epoch`)가 바뀌고 순번도 새로 매겨진다.
//!
//! 입력 모드에서는 친 줄을 게임 명령으로 보낸다 (정의된 명령이면 인자를 묶고, 아니면 콘솔 한 줄).
//! `:`로 시작하는 줄은 CLI가 처리한다 (`:help`).

use crate::cli::ConsoleArgs;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::s;
use crate::resolve::{self, Server};
use console::style;
use rustyline::error::ReadlineError;
use rustyline::ExternalPrinter;
use serde_json::Value;
use std::time::Duration;

const POLL: Duration = Duration::from_millis(500);
/// 다시 붙은 버퍼는 디스크 기록을 다시 담는다: 이미 본 줄을 모두 다시 찍지 않고 최근 줄만 보인다
const REATTACH_LINES: usize = 20;

pub async fn run(ctx: &Ctx, a: ConsoleArgs) -> Result<()> {
    let sv = resolve::server(ctx, a.server.as_deref()).await?;
    load_stamp(ctx).await;
    // 한 번도 켠 적 없는 서버는 데몬이 404를 준다 → 빈 콘솔로 본다
    let first = match ctx.api.console(&sv.id, None, Some(a.lines)).await {
        Err(e)
            if matches!(
                e.downcast_ref::<crate::error::CliError>(),
                Some(crate::error::CliError::Api { status: 404, .. })
            ) =>
        {
            serde_json::json!({ "lines": [], "running": false })
        }
        r => r?,
    };
    // `--json`은 지금까지의 줄을 한 문서로. 따라가면 줄마다 JSON 한 줄 (`events`·`monitor --watch`처럼)
    if ctx.out.json && !a.follow {
        ctx.out.data(&first, |_| {});
        return Ok(());
    }
    let show = |x: Seen| match x {
        Seen::Line(l) if ctx.out.json => say!("{}", crate::output::event_line(l.clone())),
        Seen::Note(_) if ctx.out.json => {}
        x => say!("{}", x.text()),
    };
    let lines = first
        .get("lines")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for l in &lines {
        show(Seen::Line(l));
    }
    let mut cursor = Cursor::from(&first);
    // `--lines 0`이면 보인 줄이 없어도 지금까지의 줄은 건너뛴다: 마지막 순번만 알아 둔다
    if a.lines == 0 && cursor.running && !cursor.disk {
        let last = Cursor::from(&ctx.api.console(&sv.id, None, Some(1)).await?);
        cursor.next = last.next.or(Some(0));
    }

    let mode = mode_of(&a, ctx.ask.enabled, crate::output::redirected());
    if mode == Mode::Print {
        if lines.is_empty() {
            say!("{}", crate::output::dim(&t!("console.empty")));
        }
        return Ok(());
    }
    if first.get("running").and_then(Value::as_bool) != Some(true) {
        ctx.out.note(&t!("console.not_running", name = sv.name));
    }
    if mode == Mode::Input {
        attach(ctx, &sv, cursor).await
    } else {
        ctx.out.note(&t!("console.following", name = sv.name));
        follow_printing(ctx, &sv, cursor, show).await
    }
}

/// 따라가며 받은 것: 콘솔 한 줄이거나 실행 상태 알림 (시작·멈춤·다시 붙음)
enum Seen<'a> {
    Line(&'a Value),
    Note(String),
}

impl Seen<'_> {
    /// 사람이 읽는 한 줄
    fn text(&self) -> String {
        match self {
            Seen::Line(l) => format_line(l),
            Seen::Note(n) => style(n).cyan().dim().to_string(),
        }
    }
}

/// 다음에 어디서부터 읽을지
#[derive(Clone, Debug, Default)]
struct Cursor {
    next: Option<u64>,
    /// 받은 가장 새 줄의 내용 (디스크 기록으로 바뀔 때 어디까지 찍었는지 찾는다)
    last: Option<String>,
    running: bool,
    disk: bool,
    /// 콘솔 버퍼 세대. 모르는 응답(디스크 기록)이면 None
    epoch: Option<u64>,
}

impl Cursor {
    fn from(resp: &Value) -> Self {
        let newest = resp
            .get("lines")
            .and_then(Value::as_array)
            .and_then(|l| l.iter().filter(|x| x.get("id").and_then(Value::as_u64).is_some()).max_by_key(|x| x.get("id").and_then(Value::as_u64)));
        Self {
            next: newest.and_then(|x| x.get("id")?.as_u64()).map(|id| id + 1),
            last: newest.map(|x| s(x, "content").to_string()),
            running: resp.get("running").and_then(Value::as_bool).unwrap_or(false),
            disk: s(resp, "source") == "disk",
            epoch: resp.get("epoch").and_then(Value::as_u64),
        }
    }
}

/// 실행 중인 채로 버퍼 세대가 바뀌었다: 데몬이 다시 붙었다 (같음 비교만, 크기는 보지 않는다)
fn reattached(cur: &Cursor, fresh: &Cursor) -> bool {
    cur.running && !cur.disk && fresh.running && matches!((cur.epoch, fresh.epoch), (Some(a), Some(b)) if a != b)
}

/// 새 줄을 받아 `emit`으로 넘긴다. Ctrl+C로 끝.
async fn follow_printing(ctx: &Ctx, sv: &Server, mut cur: Cursor, emit: impl Fn(Seen)) -> Result<()> {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
        cur = poll_once(ctx, sv, cur, &emit).await;
    }
}

async fn poll_once(ctx: &Ctx, sv: &Server, cur: Cursor, emit: &impl Fn(Seen)) -> Cursor {
    // 디스크 로그는 since를 무시하므로, 꺼져 있는 동안은 실행 여부만 본다.
    // 실행 중인데 아직 받은 줄이 없으면(빈 콘솔) 처음부터 받는다: 첫 줄을 놓치지 않게
    let since = if cur.disk {
        None
    } else if cur.running {
        Some(cur.next.unwrap_or(0))
    } else {
        cur.next
    };
    let Ok(resp) = ctx
        .api
        .console(&sv.id, since, if since.is_none() { Some(1) } else { None })
        .await
    else {
        return cur;
    };
    let fresh = Cursor::from(&resp);
    if reattached(&cur, &fresh) {
        // 옛 순번으로 받은 줄은 버리고, 새 버퍼의 최근 줄부터 이어 읽는다
        if let Ok(recent) = ctx.api.console(&sv.id, None, Some(REATTACH_LINES)).await {
            emit(Seen::Note(t!("console.reattached")));
            for l in recent.get("lines").and_then(Value::as_array).into_iter().flatten() {
                emit(Seen::Line(l));
            }
            let next = Cursor::from(&recent);
            return Cursor {
                next: next.next.or(Some(0)),
                ..next
            };
        }
        return cur;
    }
    let restarted = fresh.running && (!cur.running || cur.disk);
    if restarted {
        // 새 프로세스: 순번이 새로 시작한다 → 최근 줄부터 다시
        if let Ok(recent) = ctx.api.console(&sv.id, Some(0), None).await {
            emit(Seen::Note(t!("console.started")));
            for l in recent.get("lines").and_then(Value::as_array).into_iter().flatten() {
                emit(Seen::Line(l));
            }
            return Cursor::from(&recent);
        }
        return cur;
    }
    if cur.running && !fresh.running {
        emit(Seen::Note(t!("console.stopped")));
    }
    let lines = resp.get("lines").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    for l in new_lines(since, &cur, &fresh, lines) {
        emit(Seen::Line(l));
    }
    Cursor {
        next: fresh.next.or(cur.next),
        last: fresh.last.or(cur.last),
        running: fresh.running,
        disk: fresh.disk,
        epoch: fresh.epoch.or(cur.epoch),
    }
}

/// 받은 줄 중 아직 찍지 않은 것. 디스크 기록은 since를 무시하고 최근 줄을 주므로(멈춘 직후), 마지막으로 본 줄
/// 뒤의 것(멈추기 직전 출력)만 찍는다. 그 줄을 찾지 못하면 어디까지 찍었는지 모르니 찍지 않는다
fn new_lines<'a>(since: Option<u64>, cur: &Cursor, fresh: &Cursor, lines: &'a [Value]) -> &'a [Value] {
    if since.is_none() || cur.disk {
        return &[];
    }
    if !fresh.disk {
        return lines;
    }
    let seen = cur.last.as_deref().and_then(|last| lines.iter().rposition(|l| s(l, "content") == last));
    seen.map_or(&[], |i| &lines[i + 1..])
}

/// 줄 앞 시각 표시. 앱 설정(`consoleTimestamps` `24h`·`12h`, `consoleTimestampDate`)을 GUI와 같이 따른다
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    h12: bool,
    date: bool,
}

impl Stamp {
    /// `GET /api/config/gui` 문서에서. 끔이거나 모르는 값이면 None
    pub fn from_app(cfg: &Value) -> Option<Self> {
        let h12 = match s(cfg, "consoleTimestamps") {
            "24h" => false,
            "12h" => true,
            _ => return None,
        };
        Some(Self {
            h12,
            date: cfg.get("consoleTimestampDate").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// 유닉스 초 → 이 PC 시계
    pub fn at(&self, secs: i64) -> String {
        let fmt = match (self.date, self.h12) {
            (false, false) => "%H:%M:%S",
            (false, true) => "%I:%M:%S %p",
            (true, false) => "%m-%d %H:%M:%S",
            (true, true) => "%m-%d %I:%M:%S %p",
        };
        saba_chan_updater_lib::timestamp::local_time(secs, fmt)
    }

    /// 줄의 `timestamp`(유닉스 초)가 있으면 그 시각
    pub fn of_line(&self, l: &Value) -> Option<String> {
        l.get("timestamp").and_then(Value::as_i64).map(|t| self.at(t))
    }
}

/// 이번 `console`이 쓰는 시각 표시. 셸에서 다시 열 때마다 설정을 다시 읽는다 (`run`)
static STAMP: std::sync::RwLock<Option<Stamp>> = std::sync::RwLock::new(None);

/// 앱 설정을 읽어 시각 표시를 정한다. 읽지 못하면 붙이지 않는다
pub async fn load_stamp(ctx: &Ctx) {
    let stamp = ctx.api.app_config().await.ok().and_then(|c| Stamp::from_app(&c));
    if let Ok(mut g) = STAMP.write() {
        *g = stamp;
    }
}

pub fn current_stamp() -> Option<Stamp> {
    STAMP.read().ok().and_then(|g| *g)
}

pub fn format_line(l: &Value) -> String {
    format_line_with(l, current_stamp().as_ref())
}

fn format_line_with(l: &Value, stamp: Option<&Stamp>) -> String {
    let time = stamp.and_then(|st| st.of_line(l)).map(|t| format!("{} ", style(t).dim()));
    let body = format_body(l);
    match time {
        Some(t) => t + &body,
        None => body,
    }
}

/// 사바쨩이 보낸 명령 줄(`source: input`)을 시킨 쪽: "discord (jace)" (작업 기록 줄과 같은 모양)
pub fn input_by(l: &Value) -> String {
    let by = l.get("by").unwrap_or(&Value::Null);
    match (s(by, "source"), s(by, "userName")) {
        ("", _) => String::new(),
        (source, "") => source.to_string(),
        (source, user) => format!("{} ({})", source, user),
    }
}

fn format_body(l: &Value) -> String {
    let text = strip_terminal_controls(s(l, "content"));
    if s(l, "source") == "input" {
        let by = input_by(l);
        let tail = if by.is_empty() { String::new() } else { style(format!(" · {by}")).dim().to_string() };
        return format!("{}{}", style(format!("› {text}")).bold(), tail);
    }
    let base = |t: &str| match (s(l, "source"), s(l, "level")) {
        ("system", _) => style(t).cyan().to_string(),
        (_, "error") => style(t).red().to_string(),
        (_, "warn") => style(t).yellow().to_string(),
        (_, "debug") => style(t).dim().to_string(),
        _ => t.to_string(),
    };
    let prefix = if s(l, "source") == "system" {
        base("» ")
    } else {
        String::new()
    };
    let spans = span_ranges(&text, l.get("spans"));
    if spans.is_empty() {
        return format!("{}{}", prefix, base(&text));
    }
    // 토큰 구간은 토큰 색, 나머지는 줄 레벨 색
    let mut out = prefix;
    let mut at = 0;
    for (start, end, token) in spans {
        out.push_str(&base(&text[at..start]));
        out.push_str(&token_style(token, &text[start..end]));
        at = end;
    }
    out.push_str(&base(&text[at..]));
    out
}

pub(crate) fn strip_terminal_controls(input: &str) -> String {
    let mut chars = input.chars().peekable();
    let mut out = String::with_capacity(input.len());
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) { break; }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) { break; }
                    }
                }
                Some(_) | None => {}
            }
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// 데몬 `spans`(UTF-16 오프셋) → 바이트 구간. 어긋난 구간은 버린다
pub(crate) fn span_ranges<'a>(text: &str, spans: Option<&'a Value>) -> Vec<(usize, usize, &'a str)> {
    let Some(spans) = spans.and_then(Value::as_array) else {
        return Vec::new();
    };
    // UTF-16 오프셋 → 바이트 오프셋 표 (마지막 원소는 끝)
    let mut bytes = Vec::with_capacity(text.len() + 1);
    for (b, ch) in text.char_indices() {
        for _ in 0..ch.len_utf16() {
            bytes.push(b);
        }
    }
    bytes.push(text.len());
    let byte_at = |u: u64| bytes.get(usize::try_from(u).ok()?).copied();
    let mut out: Vec<(usize, usize, &str)> = Vec::new();
    for sp in spans {
        let (Some(st), Some(en), Some(tok)) = (
            sp.get(0).and_then(Value::as_u64).and_then(byte_at),
            sp.get(1).and_then(Value::as_u64).and_then(byte_at),
            sp.get(2).and_then(Value::as_str),
        ) else {
            continue;
        };
        if st < en && out.last().is_none_or(|last| last.1 <= st) {
            out.push((st, en, tok));
        }
    }
    out
}

/// 토큰 → 터미널 스타일 (GUI 테마와 같은 이름)
fn token_style(token: &str, t: &str) -> String {
    let st = style(t);
    match token {
        "error" => st.red().bold(),
        "warn" => st.yellow().bold(),
        "info" => st.blue(),
        "debug" | "dim" | "timestamp" => st.dim(),
        "success" => st.green().bold(),
        "string" => st.green(),
        "number" => st.color256(215),
        "keyword" | "command" => st.magenta(),
        "player" => st.cyan().bold(),
        "selector" => st.yellow(),
        "ip" | "uuid" => st.cyan(),
        "path" => st.color256(116),
        _ => st,
    }
    .to_string()
}

/// 보면서 입력하기. 새 줄은 입력 줄을 건드리지 않고 위에 찍힌다.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// 지금까지의 줄만 찍고 끝낸다
    Print,
    /// 새 줄을 따라 찍는다
    Follow,
    /// 입력 줄을 열고 붙는다
    Input,
}

/// 콘솔을 어떻게 열지. 출력 창구를 바꿔 끼웠으면(TUI) 입력 줄이 화면과 키를 가로채므로 입력 줄 대신 따라 읽는다
fn mode_of(a: &ConsoleArgs, can_ask: bool, redirected: bool) -> Mode {
    if a.print {
        Mode::Print
    } else if a.follow || redirected {
        Mode::Follow
    } else if can_ask {
        Mode::Input
    } else {
        Mode::Print
    }
}

async fn attach(ctx: &Ctx, sv: &Server, cur: Cursor) -> Result<()> {
    let ctx = &Ctx {
        attached: true,
        ..ctx.clone()
    };
    let mut cat = crate::cmd::server::catalog_for_server(ctx, sv).await?;
    let mut rl = crate::shell::editor(cat.names())?;
    let printer = rl.create_external_printer()?;

    // 프린터는 일반 스레드에 두고, 비동기 폴링은 채널로 줄만 넘긴다
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let printer_thread = std::thread::spawn(move || {
        let mut printer = printer;
        while let Ok(line) = rx.recv() {
            if printer.print(line).is_err() {
                break;
            }
        }
    });
    // 친 명령을 보내는 동안은 뒤 폴링을 멈추고, 끝나면 그 답을 직접 찍는다.
    // 입력 줄이 닫혔다 다시 열리는 사이에 외부 프린터로 보낸 줄은 화면에 나오지 않는다 (rustyline)
    let cursor = std::sync::Arc::new(tokio::sync::Mutex::new(cur));
    let poll_ctx = ctx.clone();
    let poll_sv = sv.clone();
    let poll_cursor = cursor.clone();
    let poller = tokio::spawn(async move {
        let emit = |x: Seen| {
            let _ = tx.send(x.text());
        };
        loop {
            tokio::time::sleep(POLL).await;
            let mut cur = poll_cursor.lock().await;
            *cur = poll_once(&poll_ctx, &poll_sv, cur.clone(), &emit).await;
        }
    });

    tell!("{}", style(t!("console.attach_help", name = sv.name)).dim());
    let prompt = format!("{}> ", sv.name);
    loop {
        let line = tokio::task::block_in_place(|| rl.readline(&prompt));
        let line = match line {
            Ok(l) => l,
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => break,
            Err(e) => {
                ctx.out.warn(&e.to_string());
                break;
            }
        };
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let text = match text {
            ":c" => ":commands",
            line => line,
        };
        if let Some(meta) = text
            .strip_prefix(':')
            .filter(|_| !text.starts_with(":raw ") && text != ":commands" && !text.starts_with(":commands "))
        {
            let _ = rl.add_history_entry(text);
            match meta.trim() {
                "q" | "quit" | "exit" => break,
                "help" | "h" | "?" => tell!("{}", t!("console.meta_help")),
                "stop" => report(
                    ctx,
                    crate::cmd::server::stop(
                        ctx,
                        crate::cli::StopArgs {
                            server: Some(sv.id.clone()),
                            no_wait: true,
                            ..Default::default()
                        },
                    )
                    .await,
                ),
                "start" => report(
                    ctx,
                    crate::cmd::server::start(
                        ctx,
                        crate::cli::StartArgs {
                            server: Some(sv.id.clone()),
                            no_wait: true,
                            ..Default::default()
                        },
                    )
                    .await,
                ),
                other => ctx.out.warn(&t!("console.unknown_meta", cmd = other)),
            }
            continue;
        }
        let mut cur = cursor.lock().await;
        let result = crate::cmd::server::exec_line(ctx, sv, &mut cat, text).await;
        if let Some(helper) = rl.helper_mut() {
            helper.words = cat.names();
        }
        if result.is_ok() && cat.masked(text).is_none() && !text.starts_with(":raw ") {
            let _ = rl.add_history_entry(text);
        }
        report(ctx, result);
        // 답이 버퍼에 들어올 틈을 조금 주고, 입력 줄을 다시 열기 전에 직접 찍는다
        tokio::time::sleep(POLL).await;
        *cur = poll_once(ctx, sv, cur.clone(), &|x: Seen| say!("{}", x.text())).await;
    }
    poller.abort();
    drop(rl);
    let _ = printer_thread.join();
    Ok(())
}

fn report(ctx: &Ctx, r: Result<()>) {
    if let Err(e) = r {
        ctx.out.error(&crate::error::classify(&e));
    }
}

/// `daemon logs`
pub async fn daemon_logs(ctx: &Ctx, lines: usize, follow: bool) -> Result<()> {
    let first = ctx.api.daemon_console(None, Some(lines)).await?;
    // `--json`은 지금까지의 줄을 한 문서로. 따라가면 줄마다 JSON 한 줄 (`events`·`monitor --watch`처럼)
    if ctx.out.json && !follow {
        ctx.out.data(&first, |_| {});
        return Ok(());
    }
    let print = |l: &Value| {
        if ctx.out.json {
            say!("{}", crate::output::event_line(l.clone()));
            return;
        }
        let lvl = s(l, "level");
        let lvl_s = match lvl {
            "error" => style(format!("{:5}", lvl.to_uppercase())).red().to_string(),
            "warn" => style(format!("{:5}", lvl.to_uppercase())).yellow().to_string(),
            _ => style(format!("{:5}", lvl.to_uppercase())).dim().to_string(),
        };
        say!("{} {}", lvl_s, s(l, "message"));
    };
    let mut next = None;
    for l in first.get("lines").and_then(Value::as_array).into_iter().flatten() {
        print(l);
        next = l.get("id").and_then(Value::as_u64).map(|id| id + 1);
    }
    if !follow {
        return Ok(());
    }
    let mut epoch = log_epoch(&first);
    loop {
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
        let Ok(r) = ctx.api.daemon_console(Some(next.unwrap_or(0)), Some(500)).await else {
            continue;
        };
        // 데몬이 다시 켜지면 번호가 1부터 다시 매겨진다: 옛 번호로 받은 답은 버리고 처음부터 다시 읽는다
        if restarted(epoch, log_epoch(&r)) {
            epoch = log_epoch(&r);
            next = None;
            continue;
        }
        for l in r.get("lines").and_then(Value::as_array).into_iter().flatten() {
            print(l);
            next = l.get("id").and_then(Value::as_u64).map(|id| id + 1);
        }
    }
}

/// 데몬 로그 버퍼의 세대 (옛 데몬은 주지 않는다)
fn log_epoch(r: &Value) -> Option<u64> {
    r.get("epoch").and_then(Value::as_u64)
}

/// 이어 읽는 사이 데몬이 다시 켜졌는가. 세대가 바뀌거나 생기거나 없어지면 다른 데몬이다(옛 데몬은 세대를 주지 않는다)
fn restarted(seen: Option<u64>, now: Option<u64>) -> bool {
    seen != now
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `--json`으로 따라가면 받은 줄을 한 줄에 하나씩 JSON으로 계속 낸다 (`events`·`monitor --watch`처럼).
    /// 첫 묶음만 내고 끝나지 않는다
    #[tokio::test(flavor = "multi_thread")]
    async fn following_with_json_streams_one_line_per_entry() {
        crate::i18n::init("en");
        fn daemon(line: &str, _: &Value) -> (u16, Value) {
            let console = |lines: Value| json!({ "lines": lines, "running": true, "epoch": 1 });
            let reply = if line.starts_with("GET /api/instances") {
                json!([{ "id": "1", "name": "mc", "module_name": "minecraft" }])
            } else if line.starts_with("GET /api/instance/1/console") {
                match line {
                    l if l.contains("since=1") => console(json!([{ "id": 1, "content": "second-console-line" }])),
                    l if l.contains("since=") => console(json!([])),
                    _ => console(json!([{ "id": 0, "content": "first-console-line" }])),
                }
            } else if line.starts_with("GET /api/daemon/console") {
                match line {
                    l if l.contains("since=2") => json!({ "lines": [{ "id": 2, "level": "info", "message": "second-log-line" }], "epoch": 1 }),
                    l if l.contains("since=") => json!({ "lines": [], "epoch": 1 }),
                    _ => json!({ "lines": [{ "id": 1, "level": "info", "message": "first-log-line" }], "epoch": 1 }),
                }
            } else {
                json!({})
            };
            (200, reply)
        }
        let (port, _) = crate::cmd::server::tests::fake_daemon(daemon).await;
        let ctx = crate::cmd::server::tests::quiet_ctx(port);
        let _lock = crate::output::SINK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let rec = seen.clone();
        let _guard = crate::output::SinkGuard::install(Box::new(move |_, text| rec.lock().unwrap().push(text.to_string())));

        let args = ConsoleArgs { server: Some("mc".into()), lines: 50, follow: true, print: false };
        let _ = tokio::time::timeout(Duration::from_secs(2), run(&ctx, args)).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), daemon_logs(&ctx, 10, true)).await;

        let got = seen.lock().unwrap().clone();
        let entry = |text: &str| got.iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v.to_string().contains(text));
        for text in ["first-console-line", "second-console-line", "first-log-line", "second-log-line"] {
            assert!(entry(text).is_some(), "{text} not streamed: {got:?}");
        }
    }

    /// 서버가 멈추면 데몬은 디스크 로그로 바꿔 since를 무시하고 최근 줄을 준다: 이미 찍은 줄은 다시 찍지 않고,
    /// 마지막으로 본 줄 뒤에 남은 줄(멈추기 직전 출력)만 찍는다
    #[test]
    fn a_stop_prints_only_the_disk_lines_after_the_last_one_seen() {
        let memory = Cursor::from(&json!({ "lines": [{ "id": 900, "content": "a" }, { "id": 901, "content": "b" }], "running": true }));
        let disk_resp = json!({ "lines": [{ "id": 0, "content": "a" }, { "id": 1, "content": "b" }, { "id": 2, "content": "Stopping" }], "running": false, "source": "disk" });
        let disk = Cursor::from(&disk_resp);
        let lines = disk_resp["lines"].as_array().unwrap();
        let contents = |v: &[Value]| v.iter().map(|l| s(l, "content").to_string()).collect::<Vec<_>>();
        assert_eq!(contents(new_lines(Some(902), &memory, &disk, lines)), vec!["Stopping"]);
        // 마지막으로 본 줄이 디스크 기록에 없으면 어디까지 찍었는지 모른다: 다시 찍지 않는다
        let unknown = Cursor::from(&json!({ "lines": [{ "id": 901, "content": "zzz" }], "running": true }));
        assert!(new_lines(Some(902), &unknown, &disk, lines).is_empty());
        // 메모리 버퍼에서 받은 줄은 그대로, 디스크에 머무는 동안은 찍지 않는다
        let mem_resp = json!({ "lines": [{ "id": 902, "content": "c" }], "running": true });
        let mem_lines = mem_resp["lines"].as_array().unwrap();
        assert_eq!(contents(new_lines(Some(902), &memory, &Cursor::from(&mem_resp), mem_lines)), vec!["c"]);
        assert!(new_lines(None, &disk, &disk, lines).is_empty());
    }

    /// `daemon logs -f`는 데몬이 다시 켜져 번호가 1부터 다시 시작하면 처음부터 다시 읽는다
    #[test]
    fn a_new_daemon_log_epoch_means_the_daemon_restarted() {
        let seen = log_epoch(&json!({ "lines": [{ "id": 900 }], "epoch": 3 }));
        assert!(restarted(seen, log_epoch(&json!({ "lines": [], "epoch": 4 }))));
        assert!(!restarted(seen, log_epoch(&json!({ "lines": [{ "id": 901 }], "epoch": 3 }))));
        // 세대가 생기거나 없어지면 다른 데몬이다 (옛 데몬에서 붙어 있다가 업데이트로 새 데몬이 뜬 경우)
        assert!(restarted(None, Some(4)));
        assert!(restarted(seen, log_epoch(&json!({ "lines": [] }))));
        // 옛 데몬끼리는 세대로 알 수 없다
        assert!(!restarted(None, None));
    }

    /// 데몬이 다시 뜨며 살아 있는 서버에 다시 붙으면 버퍼 세대가 바뀌고 순번도 새로 매겨진다.
    /// 실행 여부만 보면 이어 읽던 순번을 그대로 써서 콘솔이 멈춘다
    #[test]
    fn a_new_console_epoch_while_running_means_reattached() {
        let before = Cursor::from(&json!({"lines": [{"id": 900}], "running": true, "epoch": 1}));
        let after = Cursor::from(&json!({"lines": [], "running": true, "epoch": 2}));
        assert!(reattached(&before, &after));
        let same = Cursor::from(&json!({"lines": [{"id": 901}], "running": true, "epoch": 1}));
        assert!(!reattached(&before, &same));
        // 세대를 모르는 응답(디스크 기록)은 다시 붙은 것으로 보지 않는다
        let old = Cursor::from(&json!({"lines": [], "running": true}));
        assert!(!reattached(&before, &old));
        assert!(!reattached(&old, &after));
    }

    #[test]
    fn spans_convert_utf16_offsets_to_byte_ranges() {
        let text = "안녕 😀 <철수>";
        let spans = json!([[7, 9, "player"], [100, 101, "error"], [8, 9, "warn"]]);
        let got = span_ranges(text, Some(&spans));
        assert_eq!(got.len(), 1, "out-of-range and overlapping spans are dropped");
        let (st, en, tok) = got[0];
        assert_eq!((&text[st..en], tok), ("철수", "player"));
    }

    #[test]
    fn format_line_keeps_text_and_colors_spans() {
        console::set_colors_enabled(true);
        let line = json!({"content": "Steve joined", "source": "stdout", "level": "info", "spans": [[0, 5, "player"]]});
        let out = format_line(&line);
        assert!(out.starts_with("\u{1b}["), "the player token is styled: {:?}", out);
        assert_eq!(console::strip_ansi_codes(&out), "Steve joined");
        let plain = json!({"content": "x", "source": "system", "level": "info"});
        assert_eq!(console::strip_ansi_codes(&format_line(&plain)), "» x");
        let controlled = json!({"content": "safe\u{1b}]8;;https://example.invalid\u{7}label\u{1b}]8;;\u{7}", "source": "stdout", "level": "info"});
        assert_eq!(format_line(&controlled), "safelabel");
        // 사바쨩이 보낸 명령 (#18): "› 명령 · 보낸 곳"
        let input = json!({"content": "say hi", "source": "input", "level": "info", "by": {"source": "discord", "userName": "jace"}});
        assert_eq!(console::strip_ansi_codes(&format_line(&input)), "› say hi · discord (jace)");
        let mine = json!({"content": "list", "source": "input", "level": "info", "by": {"source": "cli"}});
        assert_eq!(console::strip_ansi_codes(&format_line(&mine)), "› list · cli");
    }

    /// 콘솔 시각은 GUI와 같은 앱 설정(`consoleTimestamps`·`consoleTimestampDate`)을 따른다. 끔이면 붙이지 않는다
    #[test]
    fn console_stamps_follow_the_app_setting() {
        let wall = jiff::civil::date(2026, 10, 27).at(15, 4, 5, 0);
        let at = saba_chan_updater_lib::timestamp::local_zone()
            .to_timestamp(wall)
            .unwrap()
            .as_second();
        assert!(Stamp::from_app(&json!({})).is_none());
        assert!(Stamp::from_app(&json!({ "consoleTimestamps": "off" })).is_none());
        let h24 = Stamp::from_app(&json!({ "consoleTimestamps": "24h" })).unwrap();
        assert_eq!(h24.at(at), "15:04:05");
        let h12 = Stamp::from_app(&json!({ "consoleTimestamps": "12h", "consoleTimestampDate": true })).unwrap();
        assert_eq!(h12.at(at), "10-27 03:04:05 PM");
        let line = json!({ "content": "Done", "source": "stdout", "level": "info", "timestamp": at });
        assert_eq!(console::strip_ansi_codes(&format_line_with(&line, Some(&h24))), "15:04:05 Done");
        // 시각이 없는 줄은 그대로
        assert_eq!(console::strip_ansi_codes(&format_line_with(&json!({ "content": "x" }), Some(&h24))), "x");
    }

    /// TUI처럼 출력 창구를 바꿔 끼웠으면 입력 줄을 열지 않고 따라 읽는다: 입력 줄이 화면과 키를 가로챈다 (`start --console`)
    #[test]
    fn a_redirected_output_follows_instead_of_opening_the_input_line() {
        let a = ConsoleArgs::default();
        assert_eq!(mode_of(&a, true, false), Mode::Input);
        assert_eq!(mode_of(&a, true, true), Mode::Follow, "start --console in the TUI follows");
        assert_eq!(mode_of(&a, false, true), Mode::Follow);
        assert_eq!(mode_of(&a, false, false), Mode::Print);
        let follow = ConsoleArgs { follow: true, ..Default::default() };
        assert_eq!(mode_of(&follow, true, false), Mode::Follow);
        let print = ConsoleArgs { print: true, ..Default::default() };
        assert_eq!(mode_of(&print, true, true), Mode::Print);
    }
}
