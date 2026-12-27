//! 전체 화면 TUI — 인자 없이 터미널에서 실행하면 열린다 (`saba-chan-cli tui`도 같다)
//!
//! 서버·모듈·디스코드 같은 쪽과 버튼, 서버 콘솔, 아래 명령 줄로 이뤄진다. 버튼은 같은 뜻의 명령 한 줄로 실행하므로
//! 버튼으로 되는 일은 명령 줄(`:`)에 쳐서도 되고, 출력 창 제목에 그 명령이 남는다.
//! 출력·진행·묻기 창구를 바꿔 끼워 명령의 출력은 출력 창(한 줄이면 맨 아래 줄)에, 진행은 작업 줄에, 확인 질문은 화면 안 창에 그린다.
//! 상태는 데몬 이벤트가 오면 곧바로, 아니면 몇 초마다, 보고 있는 콘솔은 1초마다 다시 읽는다.
//! GUI로 전환하면 데몬이 GUI를 띄우고 이 화면은 닫힌다.

mod app;
mod data;
mod form;
mod highlight;
mod palette;
mod search;
mod view;
mod wizard;

use crate::ctx::Ctx;
use crate::error::{classify, Result};
use app::{Action, Answer, App, AskKind, Dialog, Job};
use clap::FromArgMatches;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

/// 보고 있는 콘솔을 다시 읽는 간격
const VIEW_REFRESH: Duration = Duration::from_secs(1);
/// 이벤트가 없어도 상태를 다시 읽는 간격 (콘솔 간격의 몇 배)
const REFRESH_EVERY: u32 = 3;
/// 이벤트 스트림이 끊겼을 때 다시 붙기 전 기다림
const RETRY: Duration = Duration::from_secs(3);

enum Msg {
    Term(Event),
    Line(String),
    Progress(u64, crate::progress::Update),
    Ask(Dialog),
    Refreshed(Box<data::Fetched>),
    ViewRefreshed(Option<data::View>),
    /// 상세 탭 내용 (탭 키, 읽은 것)
    PaneLoaded(String, data::PaneData),
    /// 데몬 이벤트 (종류)
    Event(String),
    /// 몇 번째로 시작한 명령이 끝났는지 (취소 뒤 늦게 온 끝 소식이 새 명령을 끝내지 않게)
    Done(u64),
    /// 명령 작업이 패닉함. 기본 훅이 대체 화면 위에 직접 쓴 글자를 지우도록 화면을 통째로 다시 그린다
    Panicked,
    Tick,
}

/// 확인 질문을 화면 안 대화상자로
struct TuiAsker(UnboundedSender<Msg>);

impl TuiAsker {
    fn ask(&self, question: &str, kind: AskKind, cursor: usize) -> Option<Answer> {
        let (reply, rx) = std::sync::mpsc::channel();
        let dialog = Dialog { question: question.to_string(), kind, cursor, input: String::new(), reply };
        self.0.send(Msg::Ask(dialog)).ok()?;
        // 명령은 여러 스레드 런타임의 작업 하나에서 돈다: 답을 기다리는 동안 그 일꾼만 비켜 둔다
        tokio::task::block_in_place(|| rx.recv()).ok().flatten()
    }
}

impl crate::prompt::Asker for TuiAsker {
    fn confirm(&self, question: &str, default: bool) -> Option<bool> {
        match self.ask(question, AskKind::Confirm { default }, if default { 0 } else { 1 })? {
            Answer::Yes(y) => Some(y),
            _ => None,
        }
    }
    fn select(&self, question: &str, items: &[String], default: usize) -> Option<usize> {
        match self.ask(question, AskKind::Select { items: items.to_vec() }, default)? {
            Answer::Index(i) => Some(i),
            _ => None,
        }
    }
    fn text(&self, question: &str, default: Option<&str>, allow_empty: bool) -> Option<String> {
        let q = match default {
            Some(d) if !d.is_empty() => format!("{question} [{d}]"),
            _ => question.to_string(),
        };
        match self.ask(&q, AskKind::Text { allow_empty: allow_empty || default.is_some(), secret: false }, 0)? {
            Answer::Text(t) if t.is_empty() => default.map(str::to_string).or(Some(t)),
            Answer::Text(t) => Some(t),
            _ => None,
        }
    }
    fn secret(&self, question: &str) -> Option<String> {
        match self.ask(question, AskKind::Text { allow_empty: false, secret: true }, 0)? {
            Answer::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// 터미널을 원래대로 (끝날 때, 그리고 패닉 때)
fn restore() {
    let _ = disable_raw_mode();
    let _ = execute!(std::io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        restore();
    }
}

pub async fn run(ctx: &Ctx, server: Option<&str>) -> Result<()> {
    use std::io::IsTerminal;
    // `saba-chan-cli tui`로 불러도 인자 없을 때와 같은 조건에서만 연다
    if !ctx.ask.enabled || !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        return Err(crate::error::CliError::Usage(t!("tui.needs_terminal")).into());
    }
    let mut ctx = ctx.clone();
    ctx.in_shell = true;
    crate::cmd::console::load_stamp(&ctx).await;
    let mut app = App::new();
    app.port = ctx.api.port;
    app.open_server = server.map(str::to_string);

    let (tx, mut rx) = unbounded_channel::<Msg>();
    // 명령 출력에는 색 코드를 넣지 않는다 (화면은 ratatui가 칠한다)
    let colors = (console::colors_enabled(), console::colors_enabled_stderr());
    console::set_colors_enabled(false);
    console::set_colors_enabled_stderr(false);
    let out_tx = tx.clone();
    let _out = crate::output::SinkGuard::install(Box::new(move |_, line| {
        let _ = out_tx.send(Msg::Line(line.to_string()));
    }));
    let progress_tx = tx.clone();
    let _progress = crate::progress::SinkGuard::install(Box::new(move |id, update| {
        let _ = progress_tx.send(Msg::Progress(id, update));
    }));
    let _asker = crate::prompt::AskerGuard::install(Box::new(TuiAsker(tx.clone())));

    // 화면을 그리는 이 스레드가 패닉할 때만 터미널을 되돌린다 (명령 작업의 패닉은 결과 창에 알린다)
    let prev_hook: Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync> = std::panic::take_hook().into();
    let ui_thread = std::thread::current().id();
    {
        let prev_hook = prev_hook.clone();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == ui_thread {
                restore();
            }
            prev_hook(info);
        }));
    }
    enable_raw_mode()?;
    let _restore = Restore;
    execute!(std::io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    let mut term = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(std::io::stdout()))?;

    // 키·마우스·창 크기는 따로 읽어 넘긴다. 끝나면 멈춘다
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (tx, stop) = (tx.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if event::poll(Duration::from_millis(100)).unwrap_or(false) {
                    match event::read() {
                        Ok(e) => {
                            if tx.send(Msg::Term(e)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        })
    };
    let ticker = {
        let tx = tx.clone();
        tokio::spawn(async move {
            loop {
                if tx.send(Msg::Tick).is_err() {
                    break;
                }
                tokio::time::sleep(VIEW_REFRESH).await;
            }
        })
    };

    // 데몬 이벤트: 오면 최근 일에 적고 곧바로 다시 읽는다. 데몬이 꺼졌다 켜지면 다시 붙는다
    let events = {
        let (tx, mut ctx) = (tx.clone(), ctx.clone());
        tokio::spawn(async move {
            loop {
                // 다시 붙을 때마다 포트를 다시 본다 (TUI 안에서 포트를 바꾸고 데몬을 다시 켠 경우)
                ctx.follow_daemon_port();
                if let Ok(mut stream) = ctx.api.events(None).await {
                    while let Ok(Some(e)) = stream.next().await {
                        if tx.send(Msg::Event(e.kind)).is_err() {
                            return;
                        }
                    }
                }
                tokio::time::sleep(RETRY).await;
            }
        })
    };

    let mut task: Option<tokio::task::AbortHandle> = None;
    let mut seq = 0u64;
    let mut refreshing = false;
    let mut viewing = false;
    // 읽고 있는 상세 탭 (같은 것을 겹쳐 읽지 않게)
    let mut pane_loading: Option<String> = None;
    let mut ticks = 0u32;
    // 끝날 때 터미널에 남길 말 (GUI로 전환)
    let mut farewell: Option<String> = None;
    term.draw(|f| view::draw(f, &mut app))?;
    while let Some(msg) = rx.recv().await {
        match msg {
            Msg::Term(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                let action = app.on_key(k);
                match act(&mut ctx, &mut app, action, &mut seq, &mut task, &tx).await {
                    Flow::Quit(bye) => {
                        farewell = bye;
                        break;
                    }
                    Flow::Refresh => {
                        refreshing = refresh(&ctx, &app, tx.clone(), false);
                        viewing = refresh_view(&ctx, &app, tx.clone(), false);
                        refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, false);
                    }
                    Flow::Reload => refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, true),
                    Flow::Stay => {}
                }
            }
            Msg::Term(Event::Mouse(m)) => {
                let action = app.on_mouse(m);
                match act(&mut ctx, &mut app, action, &mut seq, &mut task, &tx).await {
                    Flow::Quit(bye) => {
                        farewell = bye;
                        break;
                    }
                    Flow::Refresh => {
                        refreshing = refresh(&ctx, &app, tx.clone(), false);
                        viewing = refresh_view(&ctx, &app, tx.clone(), false);
                        refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, false);
                    }
                    Flow::Reload => refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, true),
                    Flow::Stay => {}
                }
            }
            Msg::Term(_) => {}
            Msg::Line(l) => app.command_output(&l),
            Msg::Progress(id, u) => {
                use crate::progress::Update;
                match u {
                    Update::Start { message, .. } => {
                        app.jobs.insert(id, Job { message, ..Job::default() });
                    }
                    Update::Message(m) => {
                        if let Some(j) = app.jobs.get_mut(&id) {
                            j.message = m;
                        }
                    }
                    Update::Position(p) => {
                        if let Some(j) = app.jobs.get_mut(&id) {
                            j.position = p;
                        }
                    }
                    Update::Length(l) => {
                        if let Some(j) = app.jobs.get_mut(&id) {
                            j.length = Some(l);
                        }
                    }
                    Update::Done => {
                        app.jobs.remove(&id);
                    }
                }
            }
            Msg::Ask(d) => app.dialog = Some(d),
            Msg::Done(id) => {
                if id != seq {
                    continue;
                }
                task = None;
                app.running = false;
                // 페어링·연결 해제 같은 명령이 디스코드 서버 목록을 바꿨을 수 있다
                app.guilds_at = None;
                // 상세 탭으로 받던 명령이면 그것으로 끝. 아니면 명령이 바꿨을 수 있는 상세 탭도 다시 읽는다
                let captured = app.capture.take().is_some() | std::mem::take(&mut app.cancelled);
                // 명령이 상태를 바꿨을 수 있으니(데몬 포트까지) 곧바로 다시 읽는다
                ctx.follow_daemon_port();
                app.port = ctx.api.port;
                refreshing = refresh(&ctx, &app, tx.clone(), refreshing);
                if !captured {
                    refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, true);
                }
            }
            Msg::Panicked => {
                app.command_output(&t!("tui.command_panicked"));
                term.clear()?;
            }
            Msg::Tick => {
                ticks = ticks.wrapping_add(1);
                if ticks % REFRESH_EVERY == 1 {
                    refreshing = refresh(&ctx, &app, tx.clone(), refreshing);
                }
                viewing = refresh_view(&ctx, &app, tx.clone(), viewing);
                // 상세 탭은 아직 못 읽었을 때만. 접속자도 열 때와 F5를 누를 때만 읽는다
                // (모듈이 게임 콘솔에 사람 수를 물으므로 주기적으로 묻지 않는다)
                refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, false);
            }
            Msg::Event(kind) => {
                if refreshes_on(&kind) {
                    refreshing = refresh(&ctx, &app, tx.clone(), refreshing);
                }
            }
            Msg::Refreshed(f) => {
                refreshing = false;
                if f.guilds.is_some() {
                    app.guilds_at = Some(std::time::Instant::now());
                }
                let listed = app.snap.servers_error.is_none();
                // 업데이터가 번역을 바꿨으면 cli.json을 다시 읽는다 (다음 그리기부터 새 문구)
                if app.snap.apply(*f) {
                    crate::i18n::reload();
                }
                // 서버 목록을 읽지 못하게 된 때 한 번 알린다 (목록은 있던 것을 둔다)
                if let Some(e) = app.snap.servers_error.clone().filter(|_| listed) {
                    app.notify(&t!("tui.servers_failed", error = e));
                }
                app.apply_open_server();
                refresh_pane(&ctx, &mut app, &tx, &mut pane_loading, &mut seq, &mut task, false);
            }
            Msg::PaneLoaded(key, data) => {
                if pane_loading.as_deref() == Some(key.as_str()) {
                    pane_loading = None;
                }
                app.apply_pane(key, data);
            }
            Msg::ViewRefreshed(v) => {
                viewing = false;
                if let Some(v) = v {
                    app.apply_view(v);
                }
            }
        }
        term.draw(|f| view::draw(f, &mut app))?;
    }

    stop.store(true, Ordering::Relaxed);
    ticker.abort();
    events.abort();
    if let Some(t) = task {
        t.abort();
    }
    let _ = reader.join();
    drop(term);
    drop(_restore);
    console::set_colors_enabled(colors.0);
    console::set_colors_enabled_stderr(colors.1);
    std::panic::set_hook(Box::new(move |info| prev_hook(info)));
    if let Some(bye) = farewell {
        ctx.out.done(&bye, &serde_json::json!({ "ok": true }));
    }
    Ok(())
}

/// 키·마우스를 처리한 뒤 화면 밖에서 할 일
enum Flow {
    Stay,
    Refresh,
    /// 지금 상세 탭만 다시 읽는다
    Reload,
    /// 끝낸다 (터미널에 남길 말)
    Quit(Option<String>),
}

async fn act(
    ctx: &mut Ctx,
    app: &mut App,
    action: Option<Action>,
    seq: &mut u64,
    task: &mut Option<tokio::task::AbortHandle>,
    tx: &UnboundedSender<Msg>,
) -> Flow {
    match action {
        None => Flow::Stay,
        Some(Action::Quit) => Flow::Quit(None),
        Some(Action::Cancel) => {
            if let Some(t) = task.take() {
                t.abort();
            }
            app.running = false;
            app.capture = None;
            app.cancelled = true;
            app.jobs.clear();
            app.notify(&t!("tui.cancelled"));
            Flow::Stay
        }
        Some(Action::Refresh) => Flow::Refresh,
        Some(Action::Reload) => Flow::Reload,
        Some(Action::RunAll(lines)) => {
            ctx.follow_daemon_port();
            app.port = ctx.api.port;
            *seq += 1;
            *task = start_all(ctx, app, lines, *seq, tx.clone()).or(task.take());
            Flow::Stay
        }
        Some(Action::Run(line)) => {
            // 셸처럼 줄마다 포트를 다시 찾는다: 설정 포트를 바꾸거나 데몬을 다시 켰을 수 있다
            ctx.follow_daemon_port();
            app.port = ctx.api.port;
            *seq += 1;
            *task = start(ctx, app, &line, *seq, tx.clone()).or(task.take());
            Flow::Stay
        }
        Some(Action::Send { server, text }) => {
            *seq += 1;
            *task = send(ctx, app, server, text, *seq, tx.clone()).or(task.take());
            Flow::Stay
        }
        Some(Action::SwitchToGui) => {
            // 데몬이 GUI를 띄우면(이미 떠 있으면 그 창을 앞으로) 이 화면은 닫는다
            match ctx.api.launch("gui", app.current_server_id().as_deref()).await {
                Ok(_) => Flow::Quit(Some(t!("gui.opened"))),
                Err(e) => {
                    app.notify(&format!("✗ {}", classify(&e)));
                    Flow::Stay
                }
            }
        }
    }
}

/// 데몬 상태와 지금 쪽에 필요한 것을 다시 읽는다 (이미 읽는 중이면 건너뛴다)
fn refresh(ctx: &Ctx, app: &App, tx: UnboundedSender<Msg>, busy: bool) -> bool {
    if busy {
        return true;
    }
    let addons = app.page == app::Page::Addons;
    let want = data::Want {
        // 새 서버 마법사는 게임 목록이 필요하다
        modules: (addons && app.tab_index() == 0) || app.wizard.is_some(),
        extensions: addons && app.tab_index() == 1,
        launchable: app.snap.launchable.is_none(),
        // 릴레이에 묻는 것이라 30초에 한 번 (명령이 끝나면 곧바로)
        guilds: app.page == app::Page::Discord && app.guilds_at.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(30)),
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let fetched = data::fetch(&ctx, &want).await;
        let _ = tx.send(Msg::Refreshed(Box::new(fetched)));
    });
    true
}

/// 보고 있는 콘솔(고른 서버의 콘솔, 데몬 로그)의 끝을 다시 읽는다. 볼 것이 없으면 읽지 않는다
fn refresh_view(ctx: &Ctx, app: &App, tx: UnboundedSender<Msg>, busy: bool) -> bool {
    if busy {
        return true;
    }
    let want = match app.page {
        app::Page::Servers if app.tab_key() == "console" && app.wizard.is_none() => match app.selected_server() {
            Some(v) => data::ViewWant::Console(data::s(v, "id").to_string()),
            None => return false,
        },
        app::Page::Settings if app.tab_key() == "daemon_log" && app.snap.health.is_some() => data::ViewWant::DaemonLog,
        _ => return false,
    };
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let view = data::fetch_view(&ctx, &want).await;
        let _ = tx.send(Msg::ViewRefreshed(view));
    });
    true
}

/// 지금 상세 탭의 내용을 읽는다: 아직 없거나 다른 탭 것이면, `force`면 같은 탭도 다시.
/// 명령 출력으로 보이는 탭은 다른 명령이 돌지 않을 때 그 명령을 실행해 받는다
fn refresh_pane(
    ctx: &Ctx,
    app: &mut App,
    tx: &UnboundedSender<Msg>,
    loading: &mut Option<String>,
    seq: &mut u64,
    task: &mut Option<tokio::task::AbortHandle>,
    force: bool,
) {
    if app.snap.health.is_none() || app.wizard.is_some() {
        return;
    }
    let Some((key, load)) = app.pane_want() else { return };
    let fresh = app.pane.key != key;
    if !fresh && !force {
        return;
    }
    match load {
        app::Load::Nothing => {
            if fresh {
                app.pane = app::Pane { key, state: app::PaneState::Text(Vec::new()), ..app::Pane::default() };
            }
        }
        app::Load::Fetch(want) => {
            if loading.as_deref() == Some(key.as_str()) {
                return;
            }
            if fresh {
                app.pane = app::Pane { key: key.clone(), ..app::Pane::default() };
            }
            *loading = Some(key.clone());
            let (ctx, tx) = (ctx.clone(), tx.clone());
            tokio::spawn(async move {
                let data = data::fetch_pane(&ctx, &want).await;
                let _ = tx.send(Msg::PaneLoaded(key, data));
            });
        }
        app::Load::Capture(lines) => {
            if app.running {
                // 지금 명령이 끝나면 다시 읽는다
                if fresh {
                    app.pane = app::Pane { key: String::new(), ..app::Pane::default() };
                }
                return;
            }
            *seq += 1;
            app.begin_capture(key);
            let (ctx, id) = (ctx.clone(), *seq);
            *task = Some(spawn_job(id, tx.clone(), async move {
                for line in lines {
                    let Some(words) = crate::shell::split(&line) else { continue };
                    if let Err(e) = one(&ctx, &words).await {
                        ctx.out.error(&classify(&e));
                    }
                }
                crate::output::flush();
            }));
        }
    }
}

/// 여러 줄을 차례로 실행한다 (폼 저장). 하나가 실패해도 나머지는 계속하고, 출력 창 제목은 첫 줄
fn start_all(ctx: &Ctx, app: &mut App, lines: Vec<String>, id: u64, tx: UnboundedSender<Msg>) -> Option<tokio::task::AbortHandle> {
    if app.running {
        app.notify(&t!("tui.busy"));
        return None;
    }
    let shown = match lines.len() {
        0 => return None,
        1 => app.masked(&lines[0]),
        n => format!("{} (+{})", app.masked(&lines[0]), n - 1),
    };
    app.begin_command(&shown);
    let ctx = ctx.clone();
    Some(spawn_job(id, tx, async move {
        for line in lines {
            let Some(words) = crate::shell::split(&line) else { continue };
            if let Err(e) = one(&ctx, &words).await {
                ctx.out.error(&classify(&e));
            }
        }
        crate::output::flush();
    }))
}

/// 명령 작업 하나를 띄운다. 패닉해도 결과 창에 알리고 "실행 중"을 푼다
fn spawn_job(id: u64, tx: UnboundedSender<Msg>, work: impl std::future::Future<Output = ()> + Send + 'static) -> tokio::task::AbortHandle {
    let work = tokio::spawn(work);
    let abort = work.abort_handle();
    tokio::spawn(async move {
        if work.await.is_err_and(|e| e.is_panic()) {
            let _ = tx.send(Msg::Panicked);
        }
        let _ = tx.send(Msg::Done(id));
    });
    abort
}

/// 서버 콘솔에 친 한 줄을 보낸다 (`console`의 입력 줄과 같게: 정의된 게임 명령이면 인자를 묶고, 아니면 그대로)
fn send(ctx: &Ctx, app: &mut App, server: String, text: String, id: u64, tx: UnboundedSender<Msg>) -> Option<tokio::task::AbortHandle> {
    if app.running {
        app.notify(&t!("tui.busy"));
        return None;
    }
    let name = app.selected_server().map(|v| data::s(v, "name").to_string()).unwrap_or_default();
    let shown = app.console_mask(&text).unwrap_or_else(|| text.clone());
    app.begin_command(&format!("{name}› {shown}"));
    let ctx = ctx.clone();
    Some(spawn_job(id, tx, async move {
        let r = async {
            let sv = crate::resolve::server(&ctx, Some(&server)).await?;
            let mut cat = crate::cmd::server::catalog_for_server(&ctx, &sv).await?;
            crate::cmd::server::exec_line(&ctx, &sv, &mut cat, &text).await
        };
        if let Err(e) = r.await {
            ctx.out.error(&classify(&e));
        }
        crate::output::flush();
    }))
}

/// 명령 한 줄을 실행한다. 결과 창 제목에 그 명령을 남긴다
fn start(ctx: &Ctx, app: &mut App, line: &str, id: u64, tx: UnboundedSender<Msg>) -> Option<tokio::task::AbortHandle> {
    if app.running {
        app.notify(&t!("tui.busy"));
        return None;
    }
    let Some(words) = crate::shell::split(line) else {
        app.notify(&t!("shell.bad_quotes"));
        return None;
    };
    if words.is_empty() {
        return None;
    }
    if let Some(why) = app::refuse(&words) {
        app.notify(&why);
        return None;
    }
    let words = app::adapt(words);
    let shown = app.masked(&words.iter().map(|w| crate::shell::quote(w)).collect::<Vec<_>>().join(" "));
    app.begin_command(&shown);
    let ctx = ctx.clone();
    Some(spawn_job(id, tx, async move {
        if let Err(e) = one(&ctx, &words).await {
            ctx.out.error(&classify(&e));
        }
        crate::output::flush();
    }))
}

/// 셸과 같은 규칙으로 한 줄을 실행
async fn one(ctx: &Ctx, words: &[String]) -> Result<()> {
    let argv = std::iter::once("saba-chan-cli".to_string()).chain(words.iter().cloned());
    let matches = match crate::cli::parse(argv.map(Into::into).collect()) {
        Ok(m) => m,
        Err(e) => {
            // 사용법 오류·도움말도 결과 창에 (터미널에 직접 찍으면 화면이 깨진다)
            say!("{}", e.render());
            return Ok(());
        }
    };
    let cli = crate::cli::Cli::from_arg_matches(&matches)?;
    let mut ctx = ctx.clone();
    if let Some(port) = cli.global.port {
        ctx = ctx.on_port(port);
    }
    if let Some(daemon) = crate::cli::line_daemon(&matches) {
        ctx.api.target = Some(daemon).filter(|d| !d.trim().is_empty());
    }
    if cli.global.json || cli.global.json_stream {
        ctx.out = crate::output::Out { json: true };
        ctx.ask.enabled = false;
    }
    if cli.global.yes {
        ctx.ask.yes = true;
    }
    match cli.cmd {
        Some(cmd) => crate::cmd::dispatch(&ctx, cmd).await,
        None => Ok(()),
    }
}

/// 이 이벤트가 오면 화면을 다시 읽는가. 자주 오는 진행 알림(설치·업데이트 받기)에는 다시 읽지 않는다
fn refreshes_on(kind: &str) -> bool {
    !matches!(kind, "provision.progress" | "update.progress")
}

#[cfg(test)]
mod tests {
    /// 업데이트를 받는 동안 0.2초마다 오는 진행 알림마다 데몬 상태를 다시 읽지 않는다. 상태가 바뀐 알림에는 다시 읽는다
    #[test]
    fn progress_events_do_not_refetch_the_screen() {
        assert!(!super::refreshes_on("update.progress"));
        assert!(!super::refreshes_on("provision.progress"));
        assert!(super::refreshes_on("update.status"));
        assert!(super::refreshes_on("instance.started"));
    }
}
