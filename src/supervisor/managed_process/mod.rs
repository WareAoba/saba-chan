//! managed 서버 프로세스: stdout·stderr를 읽어 콘솔 버퍼에 쌓고, stdin으로 명령을 보내고, 실행 상태를 알린다.
//! 줄의 로그 수준은 모듈 `log_pattern`으로 가른다

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::{mpsc, Mutex, OwnedSemaphorePermit, Semaphore, watch};
use serde::{Serialize, Deserialize};
use anyhow::Result;
use regex::Regex;

mod log_file;
mod runner;
use log_file::read_log_tail;
pub(crate) use log_file::lines_before;
pub use runner::{clear_run_dir, run_dir, runner_server_pid};
pub use runner::{MemoryLimitAtStart, RunnerLaunch, RunnerMissing};
pub use runner::{latest_session_log, runner_binary, sessions_dir, DEFAULT_LOG_SESSIONS};
#[allow(unused_imports)] // 바이너리에서는 아직 코어 교체 판정을 부르는 곳이 없다
pub use runner::READS_RUNNER_FORMATS;

/// 서버 출력이 밀려도 명령과 시스템 안내를 기록할 자리는 따로 남긴다.
const STDIN_QUEUE_LINES: usize = 256;
const DISK_OUTPUT_LINES: usize = 256;
const DISK_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const CONSOLE_LOG_FILENAME: &str = "console.log";
/// 이만큼 쌓이면 콘솔 로그 파일을 돌린다
const CONSOLE_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// 돌려 둔 콘솔 로그 파일을 몇 개 남길지
pub(crate) const CONSOLE_LOG_ROTATIONS: usize = 2;

/// 콘솔 버퍼가 들고 있는 줄 수
pub(crate) const DEFAULT_LOG_BUFFER: usize = 10_000;
/// 디스크 로그에서 콘솔 기록을 되살릴 때 끝에서 읽는 최대 크기 (버퍼 한 벌에 넉넉한 양)
const LOG_TAIL_MAX_BYTES: u64 = 4 * 1024 * 1024;

// ─── Log Types ───────────────────────────────────────────────

/// 콘솔 한 줄
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    /// 이어 읽기 번호 (`GET /console?since=<id>`)
    pub id: u64,
    /// 유닉스 초
    pub timestamp: u64,
    pub source: LogSource,
    pub content: String,
    pub level: LogLevel,
    /// 입력 줄(`Input`)을 시킨 쪽: 감사 출처와 그 이름 (`audit::Origin`). 디스크에는 남기지 않는다
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<InputBy>,
}

impl LogLine {
    fn new(source: LogSource, content: String, level: LogLevel) -> Self {
        Self { id: 0, timestamp: crate::utils::now_secs(), source, content, level, by: None }
    }
}

/// 콘솔에 보낸 명령을 시킨 쪽 (`source`는 감사 출처: gui·cli·discord·web·schedule…)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InputBy {
    pub source: String,
    #[serde(rename = "userName", default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    Stdout,
    Stderr,
    /// 사바쨩이 넣은 안내 줄
    System,
    /// 사바쨩이 서버에 보낸 명령 한 줄 (`send_command`, 화면이 `› 명령`으로 보인다)
    Input,
}

impl LogSource {
    /// 서버가 찍은 줄인가. 준비·채팅·접속 패턴과 명령 답은 이 줄만 본다
    pub fn is_server_output(self) -> bool {
        matches!(self, Self::Stdout | Self::Stderr)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

// ─── Log Buffer ──────────────────────────────────────────────

/// 최근 콘솔 줄을 번호와 함께 들고 있는 링버퍼. 디스크 기록을 붙이면 줄마다 파일에도 쓴다
struct LogBuffer {
    lines: VecDeque<LogLine>,
    next_id: u64,
    max_size: usize,
    /// 디스크 기록 채널 (None이면 파일에 쓰지 않는다)
    writer: Option<DiskWriter>,
    /// 이 버퍼의 세대. 줄 번호는 버퍼마다 0부터라, 클라이언트는 세대가 바뀌면 이어 읽던 번호를 버린다
    epoch: u64,
    /// 방금 stdin으로 보낸 명령과 보낸 시각: 서버가 그 줄을 되풀이해 찍으면 한 번만 버린다 (`take_echo`)
    echo: Option<(String, std::time::Instant)>,
    /// 러너가 쓰는 세션 로그 (러너 기반 버퍼). 데몬이 넣는 줄(안내, 보낸 명령)을 여기에도 덧붙인다:
    /// 러너는 서버 출력만 쓰므로, 덧붙이지 않으면 서버가 꺼지거나 데몬이 다시 붙은 뒤 그 줄이 사라진다
    session_log: Option<PathBuf>,
    /// 세션 로그에 덧붙인 줄. 따라 읽기가 되읽으면 한 번씩 버린다 (`take_own`)
    own: VecDeque<String>,
}

/// 콘솔 줄이 생기거나 관리 프로세스가 붙고 떨어질 때 울린다 (콘솔 조회 `?wait=`가 기다린다)
pub(crate) static CONSOLE_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// 되읽기를 기다리는 덧붙인 줄의 상한 (러너가 끝난 뒤 덧붙인 줄은 되읽지 않는다)
const OWN_LINES_KEPT: usize = 64;

/// 보낸 명령의 되풀이 줄을 기다리는 시간
const ECHO_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// 버퍼 세대: 만든 시각(밀리초). 데몬을 다시 켜도 앞 세대보다 크고, 한 프로세스 안에서도 겹치지 않는다
pub(crate) fn next_epoch() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::utils::now_ms();
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange_weak(last, next, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

impl LogBuffer {
    fn new() -> Self {
        Self::with_capacity(DEFAULT_LOG_BUFFER)
    }

    fn with_capacity(max_size: usize) -> Self {
        Self {
            lines: VecDeque::with_capacity(max_size.min(DEFAULT_LOG_BUFFER / 16)),
            next_id: 0,
            max_size,
            writer: None,
            epoch: next_epoch(),
            echo: None,
            session_log: None,
            own: VecDeque::new(),
        }
    }

    /// 데몬이 넣은 줄을 러너의 세션 로그에 덧붙인다. 러너의 줄과 섞이지 않게 한 줄을 한 번에 쓴다
    fn append_own(&mut self, line: &LogLine) {
        use std::io::Write;
        let Some(path) = &self.session_log else { return };
        let mut disk_line = format_log_line_for_disk(line);
        disk_line.push('\n');
        let written = std::fs::OpenOptions::new().append(true).open(path).and_then(|mut f| f.write_all(disk_line.as_bytes()));
        match written {
            Ok(()) => {
                if self.own.len() >= OWN_LINES_KEPT {
                    self.own.pop_front();
                }
                disk_line.pop();
                self.own.push_back(disk_line);
            }
            Err(e) => tracing::debug!("Could not add a console line to {}: {}", path.display(), e),
        }
    }

    /// 세션 로그에서 읽은 줄이 데몬이 덧붙인 것인가. 맞으면 한 번만 참이다 (버퍼에는 이미 있다)
    fn take_own(&mut self, raw: &str) -> bool {
        let found = self.own.iter().position(|l| l == raw);
        found.is_some_and(|i| self.own.remove(i).is_some())
    }

    /// stdin으로 보낸 명령을 적어 둔다
    fn expect_echo(&mut self, command: &str) {
        self.echo = Some((command.trim().to_string(), std::time::Instant::now()));
    }

    /// stdout 줄이 방금 보낸 명령을 되풀이한 것인가. 맞으면 한 번만 참이다 (클라이언트가 보낸 명령을 이미 보인다)
    fn take_echo(&mut self, line: &str) -> bool {
        let Some((command, at)) = &self.echo else { return false };
        if at.elapsed() > ECHO_WINDOW {
            self.echo = None;
            return false;
        }
        let echoed = !command.is_empty() && line.trim() == command;
        if echoed {
            self.echo = None;
        }
        echoed
    }

    /// 서버 출력만 슬롯을 쓴다. 사용자 입력은 stdin에 넣은 뒤 기다리지 않고 같은 잠금에서 남긴다.
    fn record(&mut self, line: LogLine, slot: Option<OwnedSemaphorePermit>) {
        let failed = if let Some(writer) = &self.writer {
            (line.source.is_server_output() && slot.is_none())
                || writer.tx.try_send((format_log_line_for_disk(&line), slot)).is_err()
        } else {
            self.append_own(&line);
            false
        };
        self.push(line);
        if failed {
            self.writer = None;
            tracing::warn!("Log disk writer stopped or stalled — disk logging disabled");
            self.push(LogLine::new(
                LogSource::System,
                "⚠ Log file writer stopped — disk logs may be incomplete. Check disk space.".to_string(),
                LogLevel::Warn,
            ));
        }
    }

    /// 새 줄과 러너에서 읽은 줄 모두 이 버퍼의 번호를 받는다.
    fn push(&mut self, mut line: LogLine) {
        line.id = self.next_id;
        self.next_id += 1;
        if self.lines.len() >= self.max_size {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
        CONSOLE_CHANGED.notify_waiters();
    }

    /// 다음 줄이 받을 id. `get_since(cursor())`는 지금 이후에 나온 줄만 준다
    fn cursor(&self) -> u64 {
        self.next_id
    }

    /// `since_id`부터(포함) 모든 줄
    fn get_since(&self, since_id: u64) -> Vec<LogLine> {
        let start = self.lines.partition_point(|line| line.id < since_id);
        self.lines.range(start..).cloned().collect()
    }

    fn get_recent(&self, count: usize) -> Vec<LogLine> {
        self.lines.range(self.lines.len().saturating_sub(count)..).cloned().collect()
    }
}

// ─── Managed Process ─────────────────────────────────────────

/// 데몬이 콘솔을 쥔 서버 프로세스
pub struct ManagedProcess {
    stdin_tx: mpsc::Sender<StdinLine>,
    pub(crate) reply_gate: Mutex<()>,
    log_buffer: Arc<Mutex<LogBuffer>>,
    pub pid: u32,
    running_rx: watch::Receiver<bool>,
    /// 살아 있는지 보는 뒤 작업 (다시 붙은 stub만)
    poller_handle: Option<tokio::task::AbortHandle>,
    /// stdin을 쓸 수 있는가 (다시 붙은 stub은 false)
    stdin_available: bool,
    /// 끝난 방식. 끝나기 전엔 None, 알 수 없게 끝나도 None (크래시 판정)
    exit: Arc<std::sync::Mutex<Option<ProcessExit>>>,
    /// 시작 시각 (unix 초). 이보다 새 크래시 파일만 이번 실행의 것으로 본다
    pub started_at: u64,
    /// 데몬 재시작 뒤 다시 붙은 프로세스. 실제 시작 시각을 모르므로(`started_at`은 다시 붙은 시각) 시작 직후 실패로 보지 않는다
    pub reattached: bool,
    /// 서버 작업 폴더. 모르면 None
    pub working_dir: Option<PathBuf>,
    /// 로그만 따라 읽는 프로세스(서버 자체가 아님). 이것이 끝나도 서버 종료로 보지 않는다
    pub log_follower: bool,
    /// saba-runner가 띄웠으면 러너 PID. 러너를 죽이면 러너의 Job Object가 서버 트리 전체를 끝낸다
    pub runner_pid: Option<u32>,
    /// saba-runner가 runner.json에 적은 형식 번호 (`saba_runner::RUNNER_FORMAT`). 러너가 없으면 None
    pub runner_format: Option<u32>,
    /// saba-runner의 stdin 포트와 토큰. 인터럽트(Ctrl+C)를 부탁할 때 쓴다 (`interrupt`)
    runner_control: Option<(u16, String)>,
}

/// 서버 프로세스가 끝난 방식
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessExit {
    pub code: Option<i32>,
    /// unix 시그널 번호
    pub signal: Option<i32>,
    /// 메모리 상한(MiB)을 넘어 러너가 끝냈으면 그 상한
    pub memory_limit_mb: Option<u64>,
}

impl From<&saba_runner::ExitInfo> for ProcessExit {
    fn from(e: &saba_runner::ExitInfo) -> Self {
        Self { code: e.code, signal: e.signal, memory_limit_mb: e.memory_limit_mb }
    }
}

impl From<&std::process::ExitStatus> for ProcessExit {
    fn from(status: &std::process::ExitStatus) -> Self {
        (&saba_runner::ExitInfo::from_status(status)).into()
    }
}

async fn futures_join(handles: Vec<tokio::task::JoinHandle<()>>) {
    for h in handles {
        let _ = h.await;
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        if let Some(handle) = self.poller_handle.take() {
            handle.abort();
        }
    }
}

/// 서버가 콘솔 입력을 읽지 않아 보낼 대기열이 찼다
#[derive(Debug)]
pub struct StdinFull;

/// stdin 대기열의 한 줄과, 실제로 썼는지(또는 왜 못 썼는지) 알릴 곳
pub(crate) type StdinLine = (String, tokio::sync::oneshot::Sender<std::result::Result<(), String>>);

/// 대기열에 넣은 명령을 서버(또는 러너)에 다 쓰기까지 기다리는 가장 긴 시간
const STDIN_DELIVERY_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

impl std::fmt::Display for StdinFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server is not reading its console input")
    }
}

impl std::error::Error for StdinFull {}

impl ManagedProcess {
    /// 강제 종료. 러너가 있으면 러너도 죽여, 런처가 띄운 손자 프로세스까지 끝낸다 (Windows는 Job Object, Unix는 프로세스 그룹).
    /// 종료 요청이 거부되면 오류 (끝났는지는 `is_running`으로 확인한다).
    /// Windows는 taskkill을 띄워 끝나기를 기다리므로 async 작업자 밖에서 한다
    pub async fn force_kill(&self) -> Result<()> {
        let (pid, runner_pid) = (self.pid, self.runner_pid);
        tokio::task::spawn_blocking(move || {
            // Unix: 러너는 자기 그룹의 리더이고 서버와 그 자식이 그 그룹에 든다 (의사 콘솔이면 서버가 제 그룹의 리더다).
            // PID만 죽이면 런처 스크립트가 띄운 실제 서버가 남으므로 둘 다 그룹째 끝낸다
            let server = super::process::force_kill_tree(pid);
            let runner = runner_pid.map_or(Ok(()), super::process::force_kill_tree);
            server.and(runner)
        })
        .await?
    }

    /// 서버에 Ctrl+C(unix는 SIGINT)를 한 번 보낸다. 저장하고 끝내는 처리기가 Ctrl+C에만 붙은 서버를 위한 정지 길이다
    /// (`[config] stop_signal = "interrupt"`). saba-runner가 서버 콘솔에 보낸다(`saba_runner::INTERRUPT`).
    /// 러너 없이 띄운 서버는 unix에서만 직접 보내고, Windows에서는 보낼 길이 없어 오류다
    pub async fn interrupt(&self) -> Result<()> {
        if let Some((port, token)) = &self.runner_control {
            return runner::ask_interrupt(*port, token).await;
        }
        #[cfg(unix)]
        {
            let pid = i32::try_from(self.pid).map_err(|_| anyhow::anyhow!("bad server PID {}", self.pid))?;
            if unsafe { nix::libc::kill(pid, nix::libc::SIGINT) } != 0 {
                anyhow::bail!("could not send SIGINT: {}", std::io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(unix))]
        anyhow::bail!("the server was not started through saba-runner; Ctrl+C cannot be sent")
    }

    /// 서버를 띄운다. `log_pattern`은 `level` 이름 그룹으로 INFO·WARN·ERROR·DEBUG 등을 잡는 정규식이다(없으면 모두 Info).
    /// `instance_dir`을 주면 콘솔 줄을 `{instance_dir}/logs/console.log`에도 쓴다
    pub async fn spawn(
        program: &str,
        args: &[String],
        working_dir: &str,
        env_vars: Vec<(String, String)>,
        log_pattern: Option<&str>,
        instance_dir: Option<&Path>,
    ) -> Result<Self> {
        let exit: Arc<std::sync::Mutex<Option<ProcessExit>>> = Default::default();
        let started_at = crate::utils::now_secs();
        let mut cmd = TokioCommand::new(program);
        cmd.args(args)
            .current_dir(working_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(false);

        for (key, value) in &env_vars {
            cmd.env(key, value);
        }

        crate::utils::apply_creation_flags(&mut cmd);

        let mut child = cmd.spawn()
            .map_err(|e| anyhow::anyhow!("Failed to spawn process '{}': {}", program, e))?;

        let pid = child.id()
            .ok_or_else(|| anyhow::anyhow!("Failed to get PID of spawned process"))?;

        let (stdin_tx, stdin_rx) = mpsc::channel::<StdinLine>(STDIN_QUEUE_LINES);
        let (running_tx, running_rx) = watch::channel(true);

        let log_buffer = console_buffer(instance_dir);
        let running_tx = Arc::new(running_tx);

        // stdout·stderr 읽기가 함께 쓴다
        let log_regex = log_level_regex(log_pattern).map(Arc::new);

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();

        // ── stdout·stderr reader ─────────────────────────────
        let mut readers = Vec::new();
        if let Some(stdout) = stdout {
            readers.push(spawn_console_reader(stdout, LogSource::Stdout, log_buffer.clone(), log_regex.clone(), None, true));
        }
        if let Some(stderr) = stderr {
            readers.push(spawn_console_reader(stderr, LogSource::Stderr, log_buffer.clone(), log_regex.clone(), None, true));
        }

        // ── stdin writer ─────────────────────────────────────
        if let Some(mut stdin_handle) = stdin {
            let mut rx = stdin_rx;
            tokio::spawn(async move {
                while let Some((cmd, delivered)) = rx.recv().await {
                    let data = if cmd.ends_with('\n') { cmd } else { format!("{}\n", cmd) };
                    let written = match stdin_handle.write_all(data.as_bytes()).await {
                        Ok(()) => stdin_handle.flush().await,
                        Err(e) => Err(e),
                    };
                    let failed = written.is_err();
                    let _ = delivered.send(written.map_err(|e| e.to_string()));
                    if failed {
                        break;
                    }
                }
            });
        }

        // ── process waiter ───────────────────────────────────
        {
            let running = running_tx.clone();
            let buf = log_buffer.clone();
            let exit = exit.clone();
            tokio::spawn(async move {
                let exit_msg = match child.wait().await {
                    Ok(status) => {
                        *exit.lock().unwrap_or_else(|e| e.into_inner()) = Some((&status).into());
                        format!("Process exited with {}", status)
                    }
                    Err(e) => format!("Failed to wait for process: {}", e),
                };
                // 마지막 출력까지 버퍼에 넣은 뒤 끝났다고 알린다 (종료 판정이 콘솔 끝을 읽는다).
                // 손자 프로세스가 파이프를 쥐고 있으면 오래 기다리지 않는다.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), futures_join(readers)).await;
                tracing::info!("{}", exit_msg);
                record_line(&buf, LogLine::new(LogSource::System, exit_msg, LogLevel::Info), false).await;
                let _ = running.send(false);
            });
        }

        {
            let msg = format!("Process started with PID {}", pid);
            record_line(&log_buffer, LogLine::new(LogSource::System, msg, LogLevel::Info), false).await;
        }

        Ok(Self {
            stdin_tx,
            reply_gate: Mutex::new(()),
            log_buffer,
            pid,
            running_rx,
            poller_handle: None,
            stdin_available: true,
            exit,
            started_at,
            reattached: false,
            working_dir: Some(PathBuf::from(working_dir)),
            log_follower: false,
            runner_pid: None,
            runner_format: None,
            runner_control: None,
        })
    }

    /// Send a command string to the process's stdin.
    ///
    /// 한 번에 한 줄만 보낸다. 끝의 줄바꿈은 떼고, 안에 줄바꿈이 있으면 거부한다
    /// (그대로 보내면 서버가 두 번째 명령으로 읽는다).
    /// 서버가 입력을 읽지 않아 대기열이 차면 기다리지 않고 실패한다: 호출하는 쪽이 데몬 락을 쥐고 있을 수 있다
    pub async fn send_command(&self, command: &str) -> Result<()> {
        self.send_command_as(command, command.trim_end_matches(['\r', '\n']))
            .await
    }

    pub(crate) async fn send_command_as(&self, command: &str, display: &str) -> Result<()> {
        let command = command.trim_end_matches(['\r', '\n']);
        if crate::commands::has_line_break(command) {
            anyhow::bail!("command must be a single line");
        }
        let (delivered_tx, delivered) = tokio::sync::oneshot::channel();
        {
            let mut log = self.log_buffer.lock().await;
            self.stdin_tx.try_send((command.to_string(), delivered_tx)).map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => anyhow::Error::new(StdinFull),
                mpsc::error::TrySendError::Closed(_) => anyhow::anyhow!("stdin channel closed"),
            })?;
            // 이 뒤에 요청이 취소돼도 명령 기록은 남는다. 거절된 명령은 되풀이로 등록하지 않는다.
            log.expect_echo(command);
            let origin = crate::audit::current();
            let mut line = LogLine::new(LogSource::Input, display.to_string(), LogLevel::Info);
            line.by = Some(InputBy { source: origin.source, user_name: origin.user_name });
            log.record(line, None);
        }
        // 대기열에 넣은 것으로 끝내지 않는다: 서버(또는 러너)에 실제로 썼는지까지 본다.
        // 서버가 입력을 읽지 않아 쓰기가 막히면 오래 기다리지 않고 실패로 알린다
        match tokio::time::timeout(STDIN_DELIVERY_WAIT, delivered).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => anyhow::bail!("command was not delivered: {}", e),
            Ok(Err(_)) => anyhow::bail!("command was not delivered: stdin closed"),
            Err(_) => anyhow::bail!("command was not delivered within {}s", STDIN_DELIVERY_WAIT.as_secs()),
        }
    }

    /// 익스텐션이 준 명령의 출력을 콘솔 버퍼로 따라 읽는다. 익스텐션이 돌리는 서버(컨테이너 등)도
    /// managed 서버와 같은 콘솔 API(`GET /api/instance/:id/console?since=N`)로 본다
    ///
    /// # Arguments
    /// * `program`       - The executable to run (e.g. container runtime, "wsl")
    /// * `args`          - Arguments for the command
    /// * `working_dir`   - Working directory for the command
    /// * `description`   - Human-readable label for log messages
    /// * `log_pattern`   - Optional regex for log level parsing
    /// * `strip_prefix`  - Optional separator to strip from each line (e.g. " | " for compose logs)
    /// * `instance_dir`  - Optional instance directory for console log persistence
    pub async fn spawn_log_follower(
        program: &str,
        args: &[String],
        working_dir: &Path,
        description: &str,
        log_pattern: Option<&str>,
        strip_prefix: Option<&str>,
        instance_dir: Option<&Path>,
    ) -> Result<Self> {
        let mut cmd = TokioCommand::new(program);
        cmd.args(args);

        cmd.current_dir(working_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        crate::utils::apply_creation_flags(&mut cmd);

        let description_owned = description.to_string();
        let mut child = cmd.spawn()
            .map_err(|e| anyhow::anyhow!(
                "Failed to spawn log follower '{}': {}",
                description_owned, e
            ))?;

        let pid = child.id().unwrap_or(0);

        // 따라 읽기는 stdin을 쓰지 않지만 ManagedProcess 모양을 맞춘다
        let (stdin_tx, _stdin_rx) = mpsc::channel::<StdinLine>(1);
        let (running_tx, running_rx) = watch::channel(true);

        let log_buffer = console_buffer(instance_dir);
        let running_tx = Arc::new(running_tx);

        let log_regex = log_level_regex(log_pattern).map(Arc::new);

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        // ── stdout·stderr reader ──
        if let Some(stdout) = stdout {
            spawn_console_reader(stdout, LogSource::Stdout, log_buffer.clone(), log_regex.clone(), strip_prefix.map(String::from), false);
        }
        if let Some(stderr) = stderr {
            spawn_console_reader(stderr, LogSource::Stderr, log_buffer.clone(), log_regex, strip_prefix.map(String::from), false);
        }

        // ── process waiter ──
        {
            let running = running_tx.clone();
            let buf = log_buffer.clone();
            let desc = description_owned.clone();
            tokio::spawn(async move {
                let exit_msg = match child.wait().await {
                    Ok(status) => format!("Log follower '{}' exited with {}", desc, status),
                    Err(e) => format!("Log follower '{}' error: {}", desc, e),
                };
                tracing::info!("{}", exit_msg);
                record_line(&buf, LogLine::new(LogSource::System, exit_msg, LogLevel::Info), false).await;
                let _ = running.send(false);
            });
        }

        {
            let msg = format!("Log streaming started: '{}'", description_owned);
            tracing::info!("{}", msg);
            record_line(&log_buffer, LogLine::new(LogSource::System, msg, LogLevel::Info), false).await;
        }

        Ok(Self {
            stdin_tx,
            reply_gate: Mutex::new(()),
            log_buffer,
            pid,
            running_rx,
            poller_handle: None,
            stdin_available: false, // log follower has no stdin
            exit: Default::default(),
            started_at: crate::utils::now_secs(),
            reattached: false,
            working_dir: Some(working_dir.to_path_buf()),
            log_follower: true,
            runner_pid: None,
            runner_format: None,
            runner_control: None,
        })
    }

    /// `since_id`부터(포함) 모든 줄
    pub async fn get_console_since(&self, since_id: u64) -> Vec<LogLine> {
        self.log_buffer.lock().await.get_since(since_id)
    }

    /// 같은 잠금에서 버퍼 세대와 그 세대의 줄을 함께 읽는다.
    pub(crate) async fn console_snapshot(&self, since: Option<u64>, count: usize) -> (u64, Vec<LogLine>) {
        let buf = self.log_buffer.lock().await;
        let lines = match since {
            Some(id) => buf.get_since(id),
            None => buf.get_recent(count),
        };
        (buf.epoch, lines)
    }

    /// 콘솔 버퍼의 세대 (`LogBuffer::epoch`)
    pub async fn console_epoch(&self) -> u64 {
        self.log_buffer.lock().await.epoch
    }

    /// 지금 이후의 콘솔 줄만 보려면 이 값으로 `get_console_since`를 부른다
    pub async fn console_cursor(&self) -> u64 {
        self.log_buffer.lock().await.cursor()
    }

    pub async fn get_recent_console(&self, count: usize) -> Vec<LogLine> {
        self.log_buffer.lock().await.get_recent(count)
    }

    pub fn is_running(&self) -> bool {
        *self.running_rx.borrow()
    }

    /// 데몬이 남기는 안내 한 줄 (콘솔과 디스크 로그에 같이 남는다)
    pub async fn push_system_line(&self, content: String, level: LogLevel) {
        record_line(&self.log_buffer, LogLine::new(LogSource::System, content, level), false).await;
    }

    /// 끝난 방식. 아직 돌고 있거나 알 수 없게 끝났으면 None.
    pub fn exit(&self) -> Option<ProcessExit> {
        *self.exit.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_stdin_available(&self) -> bool {
        self.stdin_available
    }

    /// 러너 없이 띄웠던 서버가 데몬을 다시 켠 뒤에도 돌고 있을 때의 stub. 디스크의 콘솔 기록을 읽어 오고,
    /// PID로 살아 있는지 주기적으로 본다. stdio 파이프를 잃었으므로 stdin 명령은 보내지 못한다
    pub async fn create_reattached_stub(
        pid: u32,
        instance_dir: &Path,
    ) -> Self {
        let (stdin_tx, _stdin_rx) = mpsc::channel::<StdinLine>(1);
        let (running_tx, running_rx) = watch::channel(true);
        let running_tx = Arc::new(running_tx);

        // Load history from disk (blocking I/O → spawn_blocking)
        let dir_owned = instance_dir.to_path_buf();
        let history = tokio::task::spawn_blocking(move || {
            read_console_log_from_disk(&dir_owned, DEFAULT_LOG_BUFFER)
        }).await.unwrap_or_default();
        let next_id = history.last().map(|l| l.id + 1).unwrap_or(0);

        let mut log_buf = LogBuffer::new();
        log_buf.next_id = next_id;
        log_buf.lines.extend(history);

        let log_path = console_log_path(instance_dir);
        log_buf.writer = Some(spawn_disk_writer(log_path));

        let sys_msg = format!(
            "── Daemon restarted. Reattached to running process (PID {}). \
             stdin is unavailable until next restart. ──",
            pid
        );
        let log_buffer = Arc::new(Mutex::new(log_buf));
        record_line(&log_buffer, LogLine::new(LogSource::System, sys_msg, LogLevel::Warn), false).await;

        let poller_handle = {
            let running = running_tx.clone();
            let buf = log_buffer.clone();
            let handle = tokio::spawn(async move {
                loop {
                    tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
                    if !super::process::is_process_alive(pid) {
                        let exit_msg = format!("Process (PID {}) exited", pid);
                        tracing::info!("{}", exit_msg);
                        record_line(&buf, LogLine::new(LogSource::System, exit_msg, LogLevel::Info), false).await;
                        let _ = running.send(false);
                        break;
                    }
                }
            });
            handle.abort_handle()
        };

        Self {
            stdin_tx,
            reply_gate: Mutex::new(()),
            log_buffer,
            pid,
            running_rx,
            poller_handle: Some(poller_handle),
            stdin_available: false, // reattached stub — stdio pipes lost
            exit: Default::default(),
            started_at: crate::utils::now_secs(),
            reattached: true,
            working_dir: None,
            log_follower: false,
            runner_pid: None,
            runner_format: None,
            runner_control: None,
        }
    }
}

// ─── Managed Process Store ───────────────────────────────────

/// 인스턴스 id별 managed 프로세스
pub struct ManagedProcessStore {
    processes: Mutex<HashMap<String, Arc<ManagedProcess>>>,
}

impl ManagedProcessStore {
    pub fn new() -> Self {
        Self {
            processes: Mutex::new(HashMap::new()),
        }
    }

    pub async fn insert(&self, instance_id: &str, process: impl Into<Arc<ManagedProcess>>) {
        let mut map = self.processes.lock().await;
        map.insert(instance_id.to_string(), process.into());
        CONSOLE_CHANGED.notify_waiters();
    }

    pub async fn get(&self, instance_id: &str) -> Option<Arc<ManagedProcess>> {
        let map = self.processes.lock().await;
        map.get(instance_id).cloned()
    }

    pub async fn remove(&self, instance_id: &str) -> Option<Arc<ManagedProcess>> {
        let mut map = self.processes.lock().await;
        let removed = map.remove(instance_id);
        CONSOLE_CHANGED.notify_waiters();
        removed
    }

    /// 현재 실행 중인 인스턴스 ID 목록 반환
    pub async fn running_instance_ids(&self) -> Vec<String> {
        let map = self.processes.lock().await;
        map.iter()
            .filter(|(_, proc)| proc.is_running())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 등록된 프로세스 전부 (인스턴스 ID와 함께). 락은 복사하는 동안만 쥔다
    pub async fn snapshot(&self) -> Vec<(String, Arc<ManagedProcess>)> {
        let map = self.processes.lock().await;
        map.iter().map(|(id, proc)| (id.clone(), proc.clone())).collect()
    }

    /// 끝난 프로세스를 빼고 돌려준다 (어떻게 끝났는지는 부른 쪽이 판정한다)
    pub async fn cleanup_dead(&self) -> Vec<(String, Arc<ManagedProcess>)> {
        let mut map = self.processes.lock().await;
        let dead: Vec<String> = map.iter().filter(|(_, p)| !p.is_running()).map(|(id, _)| id.clone()).collect();
        if !dead.is_empty() {
            CONSOLE_CHANGED.notify_waiters();
        }
        dead.into_iter()
            .filter_map(|id| {
                tracing::info!("Cleaning up dead managed process for instance '{}'", id);
                map.remove(&id).map(|p| (id, p))
            })
            .collect()
    }
}

impl Default for ManagedProcessStore {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Helpers ─────────────────────────────────────────────────

/// 서버 줄의 로그 수준. 패턴의 `level` 이름 그룹(INFO·WARN·ERROR·DEBUG 등)으로 가르고, 패턴이 없거나 맞지 않으면 Info
///
/// 패턴 예:
///   Minecraft: `/(?P<level>INFO|WARN|ERROR|DEBUG|FATAL)\]`
///   Generic:   `(?P<level>INFO|WARN|ERROR|DEBUG|TRACE|FATAL)`
fn parse_log_level(line: &str, pattern: Option<&Regex>) -> LogLevel {
    if let Some(re) = pattern {
        if let Some(caps) = re.captures(line) {
            if let Some(level_match) = caps.name("level") {
                return match level_match.as_str().to_uppercase().as_str() {
                    "ERROR" | "FATAL" => LogLevel::Error,
                    "WARN" | "WARNING" => LogLevel::Warn,
                    "DEBUG" | "TRACE" => LogLevel::Debug,
                    _ => LogLevel::Info,
                };
            }
        }
    }
    LogLevel::Info
}

// ─── Disk Persistence Helpers ────────────────────────────────

/// 디스크에 쓰는 줄 모양:
/// `[2026-03-05 12:34:56] [STDOUT/INFO] actual content`
fn format_log_line_for_disk(line: &LogLine) -> String {
    let dt = format_unix_timestamp(line.timestamp);
    let source = match line.source {
        LogSource::Stdout => "STDOUT",
        LogSource::Stderr => "STDERR",
        LogSource::System => "SYSTEM",
        LogSource::Input => "INPUT",
    };
    let level = match line.level {
        LogLevel::Info => "INFO",
        LogLevel::Warn => "WARN",
        LogLevel::Error => "ERROR",
        LogLevel::Debug => "DEBUG",
    };
    format!("[{}] [{}/{}] {}", dt, source, level, line.content)
}

/// 유닉스 초 → `YYYY-MM-DD HH:MM:SS` (UTC)
fn format_unix_timestamp(ts: u64) -> String {
    let secs = ts;
    let days = secs / 86400;
    let time_of_day = secs % 86400;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;

    // 1970-01-01부터의 날 수 → 연월일 (Rata Die)
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, hours, minutes, seconds)
}

/// `YYYY-MM-DD HH:MM:SS` → 유닉스 초
fn parse_datetime_to_unix(s: &str) -> Option<u64> {
    // Expected: "2026-03-05 12:34:56" — 정확히 ASCII 19자 (바이트로 자르므로 비 ASCII면 패닉할 수 있었다)
    let b = s.as_bytes();
    if b.len() != 19 || !s.is_ascii() || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u64 = s[5..7].parse().ok()?;
    let d: u64 = s[8..10].parse().ok()?;
    let hh: u64 = s[11..13].parse().ok()?;
    let mm: u64 = s[14..16].parse().ok()?;
    let ss: u64 = s[17..19].parse().ok()?;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || d == 0 || d > month_days[(m - 1) as usize] || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }

    // Inverse of civil date → days since epoch
    let y_adj = if m <= 2 { y - 1 } else { y };
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era as u64 * 146097 + doe - 719468;

    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

/// `{instance_dir}/logs/console.log`
pub fn console_log_path(instance_dir: &Path) -> PathBuf {
    instance_dir.join("logs").join(CONSOLE_LOG_FILENAME)
}

/// 가장 최근 콘솔 기록 파일: saba-runner 세션 로그와 직접 실행 때의 `console.log` 중 더 최근 것.
pub fn latest_console_log(instance_dir: &Path) -> PathBuf {
    let direct = console_log_path(instance_dir);
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    match latest_session_log(instance_dir) {
        Some(session) if modified(&session) >= modified(&direct) => session,
        _ => direct,
    }
}

/// 콘솔 버퍼. 인스턴스 폴더가 있으면 모든 줄을 디스크(`console_log_path`)에도 쓴다
fn console_buffer(instance_dir: Option<&Path>) -> Arc<Mutex<LogBuffer>> {
    let mut buf = LogBuffer::new();
    if let Some(dir) = instance_dir {
        buf.writer = Some(spawn_disk_writer(console_log_path(dir)));
    }
    Arc::new(Mutex::new(buf))
}

/// 모듈 `log_pattern`(줄의 로그 수준을 읽는 정규식). 잘못된 패턴이면 기본 수준을 쓴다
fn log_level_regex(pattern: Option<&str>) -> Option<Regex> {
    let pattern = pattern?;
    match Regex::new(pattern) {
        Ok(re) => Some(re),
        Err(e) => {
            tracing::warn!("Invalid log_pattern '{}': {}, falling back to default", pattern, e);
            None
        }
    }
}

/// 파일 대기열이 가득 차면 콘솔 잠금을 놓고 기다린다. 조회와 종료 처리를 막지 않는다.
async fn record_line(buffer: &Mutex<LogBuffer>, line: LogLine, echo: bool) {
    let mut buf = buffer.lock().await;
    if echo && line.source == LogSource::Stdout && buf.take_echo(&line.content) {
        return;
    }

    let slot = if line.source.is_server_output() && let Some(writer) = &buf.writer {
        let output = writer.output.clone();
        match output.clone().try_acquire_owned() {
            Ok(slot) => Some(slot),
            Err(_) => {
                drop(buf);
                let slot = tokio::time::timeout(DISK_QUEUE_WAIT, output.acquire_owned()).await;
                buf = buffer.lock().await;
                slot.ok().and_then(Result::ok)
            }
        }
    } else {
        None
    };
    buf.record(line, slot);
}

fn output_level(source: LogSource, content: &str, re: Option<&Regex>) -> LogLevel {
    let level = parse_log_level(content, re);
    if source == LogSource::Stderr && level == LogLevel::Info { LogLevel::Warn } else { level }
}

/// 프로세스 출력을 한 줄씩 콘솔 버퍼로 옮긴다. stderr는 Info를 Warn으로 올린다.
/// `echo`면 stdout에서 방금 보낸 명령의 되풀이를 거른다 (stdin이 없는 로그 follower는 거르지 않는다).
/// `strip_prefix`가 있으면 줄에서 그 구분자까지를 뗀다 (예: compose 로그의 " | ")
fn spawn_console_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    stream: R,
    source: LogSource,
    buf: Arc<Mutex<LogBuffer>>,
    re: Option<Arc<Regex>>,
    strip_prefix: Option<String>,
    echo: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stream);
        let mut lines = saba_runner::Lines::default();
        while let Some(line) = next_line(&mut reader, &mut lines).await {
            let content = match strip_prefix.as_deref().and_then(|sep| line.find(sep).map(|pos| pos + sep.len())) {
                Some(start) => line[start..].to_string(),
                None => line,
            };
            let level = output_level(source, &content, re.as_deref());
            record_line(&buf, LogLine::new(source, content, level), echo).await;
        }
    })
}

type DiskLine = (String, Option<OwnedSemaphorePermit>);

struct DiskWriter {
    tx: mpsc::Sender<DiskLine>,
    output: Arc<Semaphore>,
}

impl DiskWriter {
    fn channel(output_limit: usize) -> (Self, mpsc::Receiver<DiskLine>) {
        let (tx, rx) = mpsc::channel(output_limit + STDIN_QUEUE_LINES);
        (Self { tx, output: Arc::new(Semaphore::new(output_limit)) }, rx)
    }
}

/// 줄을 파일에 쓰는 뒤 작업. 돌려준 채널을 놓으면 끝난다
fn spawn_disk_writer(log_path: PathBuf) -> DiskWriter {
    let (writer, mut rx) = DiskWriter::channel(DISK_OUTPUT_LINES);

    tokio::spawn(async move {
        use tokio::fs::{self, OpenOptions};
        use tokio::io::{AsyncWriteExt as _, BufWriter};

        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent).await;
        }

        let file = match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .await
        {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("Failed to open console log '{}': {}", log_path.display(), e);
                return;
            }
        };

        let mut bytes_written: u64 = file.metadata().await.map(|m| m.len()).unwrap_or(0);
        // 줄마다 쓰기 호출을 하지 않게 모았다가, 큐가 비면 내려 쓴다 (출력이 몰려도 파일에는 곧 남는다)
        let mut file = BufWriter::new(file);

        while let Some((mut data, _slot)) = rx.recv().await {
            data.push('\n');
            let data_len = data.len() as u64;
            let written = match file.write_all(data.as_bytes()).await {
                Ok(()) if rx.is_empty() => file.flush().await,
                other => other,
            };
            if let Err(e) = written {
                tracing::warn!("Disk writer for '{}' I/O error: {} — stopping log persistence", log_path.display(), e);
                break;
            }
            bytes_written += data_len;

            if bytes_written >= CONSOLE_LOG_MAX_BYTES {
                let _ = file.flush().await;
                rotate_log_files(&log_path).await;
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                    .await
                {
                    Ok(f) => {
                        file = BufWriter::new(f);
                        bytes_written = 0;
                    }
                    Err(e) => {
                        tracing::warn!("Disk writer for '{}' rotation failed: {} — stopping log persistence", log_path.display(), e);
                        break;
                    }
                }
            }
        }

        let _ = file.flush().await;
    });

    writer
}

/// Rotate `console.log` → `console.log.1`, `console.log.1` → `console.log.2`, etc.
async fn rotate_log_files(log_path: &Path) {
    use tokio::fs;
    let base = log_path.to_string_lossy().to_string();
    // 가장 오래된 파일부터 지운다 (Windows는 대상이 있으면 이름 바꾸기가 실패한다)
    let oldest = format!("{}.{}", base, CONSOLE_LOG_ROTATIONS);
    let _ = fs::remove_file(&oldest).await;
    // Shift older files: .1 → .2, current → .1
    for i in (1..=CONSOLE_LOG_ROTATIONS).rev() {
        let src = if i == 1 {
            base.clone()
        } else {
            format!("{}.{}", base, i - 1)
        };
        let dst = format!("{}.{}", base, i);
        let _ = fs::rename(&src, &dst).await;
    }
}

/// 디스크 콘솔 로그의 마지막 `count`줄. 데몬을 다시 켰을 때 콘솔 기록을 되살린다
pub fn read_console_log_from_disk(instance_dir: &Path, count: usize) -> Vec<LogLine> {
    read_console_file(&latest_console_log(instance_dir), count)
}

pub(super) fn read_console_file(log_path: &Path, count: usize) -> Vec<LogLine> {
    let Some((lines, _)) = read_log_tail(log_path, count, LOG_TAIL_MAX_BYTES) else {
        return Vec::new();
    };
    lines.iter().enumerate().map(|(i, raw)| parse_disk_log_line(i as u64, raw)).collect()
}

/// 디스크 줄 → `LogLine` (`[2026-03-05 12:34:56] [STDOUT/INFO] 내용`, 모양이 다르면 그대로 stdout 줄로)
fn parse_disk_log_line(id: u64, raw: &str) -> LogLine {
    let (timestamp, source, level, content) =
        if raw.starts_with('[') {
            parse_structured_disk_line(raw)
        } else {
            (crate::utils::now_secs(), LogSource::Stdout, LogLevel::Info, raw.to_string())
        };

    LogLine { id, timestamp, source, content, level, by: None }
}

fn parse_structured_disk_line(raw: &str) -> (u64, LogSource, LogLevel, String) {
    let dt_end = raw.find(']').unwrap_or(0);
    let after_dt = &raw[dt_end + 1..];

    let trimmed = after_dt.trim_start();
    if let Some(bracket_start) = trimmed.find('[') {
        if let Some(bracket_end) = trimmed[bracket_start..].find(']') {
            let tag = &trimmed[bracket_start + 1..bracket_start + bracket_end];
            let content = trimmed[bracket_start + bracket_end + 1..].trim_start().to_string();

            let (source, level) = if let Some(slash) = tag.find('/') {
                let src = match &tag[..slash] {
                    "STDERR" => LogSource::Stderr,
                    "SYSTEM" => LogSource::System,
                    "INPUT" => LogSource::Input,
                    _ => LogSource::Stdout,
                };
                let lvl = match &tag[slash + 1..] {
                    "WARN" => LogLevel::Warn,
                    "ERROR" => LogLevel::Error,
                    "DEBUG" => LogLevel::Debug,
                    _ => LogLevel::Info,
                };
                (src, lvl)
            } else {
                (LogSource::Stdout, LogLevel::Info)
            };

            let dt_str = raw.get(1..dt_end).unwrap_or("");
            let timestamp = parse_datetime_to_unix(dt_str)
                .unwrap_or_else(crate::utils::now_secs);

            return (timestamp, source, level, content);
        }
    }

    (crate::utils::now_secs(), LogSource::Stdout, LogLevel::Info, raw.to_string())
}

// ─── Tests ───────────────────────────────────────────────────

/// 자식 출력 한 줄. UTF-8이 아닌 줄도 끊지 않고 러너와 같은 방식으로 글자로 바꾼다.
/// UTF-16LE 출력은 글자 안의 0A 바이트에서 자르지 않는다. 끝(EOF)이나 읽기 오류면 None
pub(crate) async fn next_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R, lines: &mut saba_runner::Lines) -> Option<String> {
    loop {
        if let Some(line) = lines.next_line() {
            return Some(lines.decode(&line));
        }
        let n = match reader.fill_buf().await {
            Ok(chunk) if !chunk.is_empty() => {
                lines.push(chunk);
                chunk.len()
            }
            _ => return lines.finish().map(|rest| lines.decode(&rest)),
        };
        reader.consume(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 서버가 입력을 닫아 쓰지 못한 명령은 성공으로 알리지 않는다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_could_not_be_written_is_reported_as_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let proc = ManagedProcess::spawn("sh", &["-c".into(), "exec 0<&-; sleep 5".into()], tmp.path().to_str().unwrap(), Vec::new(), None, None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(proc.send_command("stop").await.is_err());
    }

    #[tokio::test]
    async fn an_accepted_command_is_logged_even_if_output_is_full_and_the_caller_leaves() {
        let tmp = tempfile::tempdir().unwrap();
        let mut proc = ManagedProcess::create_reattached_stub(std::process::id(), tmp.path()).await;
        let (stdin, mut input) = mpsc::channel(1);
        proc.stdin_tx = stdin;
        let (tx, mut disk) = DiskWriter::channel(1);
        proc.log_buffer.lock().await.writer = Some(tx);
        record_line(&proc.log_buffer, LogLine::new(LogSource::Stdout, "busy".into(), LogLevel::Info), false).await;
        {
            let send = proc.send_command("status");
            tokio::pin!(send);
            tokio::select! {
                line = input.recv() => assert_eq!(line.unwrap().0, "status"),
                _ = &mut send => panic!("no delivery acknowledgement yet"),
            }
        }
        let last = proc.get_recent_console(1).await;
        assert_eq!(last[0].source, LogSource::Input);
        assert!(disk.try_recv().unwrap().0.ends_with("busy"));
        assert!(disk.try_recv().unwrap().0.ends_with("status"));
    }

    #[tokio::test]
    async fn a_stopped_disk_writer_warns_once_and_keeps_the_console_live() {
        let (tx, rx) = DiskWriter::channel(1);
        drop(rx);
        let buf = Mutex::new(LogBuffer { writer: Some(tx), ..LogBuffer::new() });
        for text in ["before", "after"] {
            record_line(&buf, LogLine::new(LogSource::Stdout, text.into(), LogLevel::Info), false).await;
        }
        let lines = buf.lock().await.get_since(0);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].content, "before");
        assert_eq!((lines[1].source, lines[1].level), (LogSource::System, LogLevel::Warn));
        assert_eq!(lines[2].content, "after");
    }

    /// 디스크가 밀려도 메모리에서 콘솔을 볼 수 있고, 기록기는 줄을 순서대로 받는다.
    #[tokio::test]
    async fn a_slow_disk_bounds_pending_output_without_locking_the_console() {
        let (tx, mut rx) = DiskWriter::channel(1);
        let buf = Arc::new(Mutex::new(LogBuffer { writer: Some(tx), ..LogBuffer::new() }));
        let reader = spawn_console_reader(b"first\nsecond\nthird\n".as_slice(), LogSource::Stdout, buf.clone(), None, None, false);
        tokio::task::yield_now().await;
        assert_eq!(rx.len(), 1);
        assert_eq!(buf.try_lock().unwrap().get_recent(1)[0].content, "first");
        for text in ["first", "second", "third"] {
            assert!(rx.recv().await.unwrap().0.ends_with(text));
        }
        reader.await.unwrap();
        assert_eq!(buf.lock().await.cursor(), 3);
    }

    /// 기록기는 몰려온 줄을 모아 쓰되, 큐가 비면 바로 내려 써서 서버가 도는 동안에도 파일에 다 남는다
    #[tokio::test]
    async fn the_disk_writer_flushes_a_burst_while_the_server_still_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("console.log");
        let writer = spawn_disk_writer(path.clone());
        for i in 0..2000 {
            writer.tx.send((format!("line {i}"), None)).await.unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let lines = std::fs::read_to_string(&path).map(|t| t.lines().count()).unwrap_or(0);
            if lines == 2000 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "only {lines} lines reached the disk");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(writer);
    }

    /// UTF-8이 아닌 줄 하나로 콘솔 읽기가 끝나지 않는다: 끝나면 파이프가 차서 서버가 멈춘다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_line_that_is_not_utf8_does_not_stop_the_console() {
        let script = r"printf 'bad \377\376 line\n'; printf 'err \377\n' >&2; echo after; echo err-after >&2; sleep 5";
        let proc = ManagedProcess::spawn("/bin/sh", &["-c".into(), script.into()], ".", Vec::new(), None, None).await.unwrap();
        let mut seen = Vec::new();
        for _ in 0..50 {
            seen = proc.get_recent_console(10).await.into_iter().map(|l| l.content).collect();
            if seen.iter().any(|l| l == "after") && seen.iter().any(|l| l == "err-after") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(seen.iter().any(|l| l == "after") && seen.iter().any(|l| l == "err-after"), "{seen:?}");
        assert!(seen.iter().any(|l| l.starts_with("bad ") && l.contains('\u{fffd}')), "{seen:?}");
        let _ = proc.force_kill().await;
    }

    /// 입력을 되풀이해 찍는 서버(리눅스 테라리아 등)의 그 줄은 콘솔에 남기지 않는다: 클라이언트가 보낸 명령을 이미 보인다.
    /// 같은 글자라도 명령에 대한 답(두 번째 줄)은 남긴다
    #[cfg(unix)]
    #[tokio::test]
    async fn the_server_echo_of_a_sent_command_is_not_shown_twice() {
        let script = r"read l; echo booted; echo $l; echo $l; echo reply; sleep 5";
        let proc = ManagedProcess::spawn("/bin/sh", &["-c".into(), script.into()], ".", Vec::new(), None, None).await.unwrap();
        proc.send_command("help").await.unwrap();
        let mut seen = Vec::new();
        for _ in 0..50 {
            seen = proc.get_recent_console(10).await.into_iter().filter(|l| l.source == LogSource::Stdout).map(|l| l.content).collect();
            if seen.iter().any(|l| l == "reply") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(seen, ["booted", "help", "reply"]);
        let _ = proc.force_kill().await;
    }

    /// 보낸 명령은 콘솔에 입력 줄(`source: input`)로 남고 시킨 쪽(감사 출처)을 싣는다 (#18).
    /// 서버 출력만 보는 쪽(준비·채팅·접속 패턴, 명령 답)은 입력 줄을 보지 않는다
    #[cfg(unix)]
    #[tokio::test]
    async fn a_sent_command_is_shown_as_an_input_line_with_who_sent_it() {
        let script = r"read l; echo booted; echo $l; echo reply; sleep 5";
        let proc = ManagedProcess::spawn("/bin/sh", &["-c".into(), script.into()], ".", Vec::new(), None, None).await.unwrap();
        let origin = crate::audit::Origin { user_name: Some("jace".into()), ..crate::audit::Origin::new("discord") };
        crate::audit::with_origin(origin, proc.send_command("help")).await.unwrap();
        let mut lines = Vec::new();
        for _ in 0..50 {
            lines = proc.get_recent_console(10).await;
            if lines.iter().any(|l| l.content == "reply") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let input: Vec<&LogLine> = lines.iter().filter(|l| l.source == LogSource::Input).collect();
        assert_eq!(input.len(), 1, "{lines:?}");
        assert_eq!(input[0].content, "help");
        let by = input[0].by.as_ref().expect("who sent it");
        assert_eq!((by.source.as_str(), by.user_name.as_deref()), ("discord", Some("jace")));
        let json = serde_json::to_value(input[0]).unwrap();
        assert_eq!((json["source"].as_str(), json["by"]["userName"].as_str()), (Some("input"), Some("jace")));
        let server_lines: Vec<&str> = lines.iter().filter(|l| l.source.is_server_output()).map(|l| l.content.as_str()).collect();
        assert_eq!(server_lines, ["booted", "reply"]);
        // 디스크에서 다시 읽어도 입력 줄이다
        assert_eq!(parse_disk_log_line(0, &format_log_line_for_disk(input[0])).source, LogSource::Input);
        let _ = proc.force_kill().await;
    }

    /// UTF-16LE로 쓰는 서버의 줄은 0A·00이 낀 글자(上 = 0A 4E, 一 = 00 4E)에서 끊기지 않는다. 읽기가 조각나도 같다
    #[tokio::test]
    async fn utf16_output_keeps_lines_whole() {
        let bytes: Vec<u8> = "\u{feff}Ready 上\r\n一番 上\r\nend\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let mut reader = BufReader::with_capacity(3, bytes.as_slice());
        let mut buf = saba_runner::Lines::default();
        let mut seen = Vec::new();
        while let Some(line) = next_line(&mut reader, &mut buf).await {
            seen.push(line);
        }
        assert_eq!(seen, ["Ready 上", "一番 上", "end"]);
    }

    /// 서버가 콘솔 입력을 읽지 않으면 보내기가 기다리지 않고 바로 실패한다.
    /// 기다리면 그 사이 데몬 락을 쥔 호출(콘솔 명령 API)이 데몬 전체를 멈춘다
    #[cfg(unix)]
    #[tokio::test]
    async fn sending_to_a_server_that_never_reads_stdin_fails_instead_of_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let proc = ManagedProcess::spawn("/bin/sh", &["-c".into(), "sleep 30".into()], ".", Vec::new(), None, Some(tmp.path()))
            .await
            .unwrap();
        let line = "x".repeat(4096);
        let sent = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            for _ in 0..1000 {
                if proc.send_command(&line).await.is_err() {
                    return true;
                }
            }
            false
        })
        .await;
        let _ = proc.force_kill().await;
        assert_eq!(sent, Ok(true), "a full console input must be reported, not waited on");
    }

    #[test]
    fn log_timestamp_parser_rejects_bad_input_without_panicking() {
        assert_eq!(parse_datetime_to_unix("1970-01-01 00:00:10"), Some(10));
        assert!(parse_datetime_to_unix("2024-02-29 12:00:00").is_some());
        for bad in ["2023-02-29 12:00:00", "2026-13-01 00:00:00", "2026-01-01T00:00:00", "가나다라마바사아자차카타파하가나다라마", "short", ""] {
            assert_eq!(parse_datetime_to_unix(bad), None, "{}", bad);
        }
        // ']'가 맨 앞이거나 날짜 자리에 다국어가 와도 패닉하지 않는다
        let _ = parse_disk_log_line(0, "]x [STDOUT/INFO] hi");
        let line = parse_disk_log_line(0, "[가나다] [STDERR/WARN] 경고");
        assert_eq!(line.content, "경고");
    }

    /// 러너 파일의 줄은 머리를 떼고 게임 stdout 한 줄 처음부터 콘솔에 들어간다: 모듈 패턴(`^`로 게임 로그 머리부터)이 그대로 맞는다
    #[test]
    fn a_runner_line_reaches_the_console_as_the_game_wrote_it() {
        let line = parse_disk_log_line(0, "[2026-10-20 20:07:01] [STDOUT/INFO] [20:07:01] [Server thread/INFO]: Steve joined the game");
        assert_eq!((line.source, line.content.as_str()), (LogSource::Stdout, "[20:07:01] [Server thread/INFO]: Steve joined the game"));
    }

    // ── LogBuffer 단위 테스트 ──

    /// 명령 직전 커서로 읽으면 명령 뒤의 줄만 온다 (직전 줄이 답에 섞이지 않는다)
    #[test]
    fn cursor_reads_only_lines_after_it() {
        let mut buffer = LogBuffer::new();
        assert!(buffer.get_since(buffer.cursor()).is_empty());
        buffer.push(LogLine::new(LogSource::Stdout, "Done (0.512s)!".into(), LogLevel::Info));
        let before = buffer.cursor();
        buffer.push(LogLine::new(LogSource::Stdout, "There are 0 of 20 players online".into(), LogLevel::Info));
        let after: Vec<_> = buffer.get_since(before).into_iter().map(|l| l.content).collect();
        assert_eq!(after, vec!["There are 0 of 20 players online"]);
    }

    /// 가득 차면 가장 오래된 줄부터 밀어내고, 줄 번호는 계속 늘어난다
    #[test]
    fn test_log_buffer_ring() {
        let mut buffer = LogBuffer::with_capacity(5);
        for i in 0..10 {
            buffer.push(LogLine::new(LogSource::Stdout, format!("line {}", i), LogLevel::Info));
        }
        let kept: Vec<_> = buffer.get_recent(100).into_iter().map(|l| (l.id, l.content)).collect();
        assert_eq!(kept, (5..10).map(|i| (i, format!("line {i}"))).collect::<Vec<_>>());
        assert_eq!(buffer.get_since(0).len(), 5);
        assert_eq!(buffer.get_since(8)[0].content, "line 8");
        assert!(buffer.get_since(u64::MAX).is_empty());
    }

    /// `get_since(id)`는 그 번호부터(포함) 돌려준다. 아직 없는 번호면 빈 목록
    #[test]
    fn test_log_buffer_get_since_returns_from_id_inclusive() {
        let mut buffer = LogBuffer::new();
        for content in ["first", "second", "third"] {
            buffer.push(LogLine::new(LogSource::Stdout, content.into(), LogLevel::Info));
        }
        let contents = |since| buffer.get_since(since).into_iter().map(|l| l.content).collect::<Vec<_>>();
        assert_eq!(contents(0), ["first", "second", "third"]);
        assert_eq!(contents(1), ["second", "third"]);
        assert!(contents(999_999).is_empty());
    }

    /// GUI 폴링: 받은 마지막 번호 + 1로 다시 물으면 새 줄만 빠짐없이 온다
    #[test]
    fn test_log_buffer_polling_sequence_no_missing_lines() {
        let mut buffer = LogBuffer::new();
        for i in 0..3 {
            buffer.push(LogLine::new(LogSource::Stdout, format!("line{i}"), LogLevel::Info));
        }
        let since_id = buffer.get_since(0).last().unwrap().id + 1;
        buffer.push(LogLine::new(LogSource::Stdout, "line3".into(), LogLevel::Info));
        buffer.push(LogLine::new(LogSource::Stdout, "line4".into(), LogLevel::Info));
        let poll2: Vec<_> = buffer.get_since(since_id).into_iter().map(|l| l.content).collect();
        assert_eq!(poll2, ["line3", "line4"]);
    }

    // ── LogLevel 파싱 테스트 ──

    #[test]
    fn test_parse_log_level_with_pattern() {
        let mc_pattern = Regex::new(r"/(?P<level>INFO|WARN|ERROR|DEBUG|FATAL)\]").unwrap();
        assert_eq!(
            parse_log_level("[12:00:00] [Server thread/INFO]: Done (5.123s)!", Some(&mc_pattern)),
            LogLevel::Info
        );
        assert_eq!(
            parse_log_level("[12:00:00] [Server thread/WARN]: Can't keep up!", Some(&mc_pattern)),
            LogLevel::Warn
        );
        assert_eq!(
            parse_log_level("[12:00:00] [Server thread/ERROR]: Encountered an unexpected exception", Some(&mc_pattern)),
            LogLevel::Error
        );
        assert_eq!(
            parse_log_level("[12:00:00] [Server thread/DEBUG]: Reloading ResourceManager", Some(&mc_pattern)),
            LogLevel::Debug
        );
        assert_eq!(
            parse_log_level("Some random output", Some(&mc_pattern)),
            LogLevel::Info
        );
    }

    #[test]
    fn test_parse_log_level_fatal_maps_to_error() {
        let pattern = Regex::new(r"(?P<level>INFO|WARN|ERROR|DEBUG|FATAL)").unwrap();
        assert_eq!(
            parse_log_level("FATAL: out of memory", Some(&pattern)),
            LogLevel::Error
        );
    }

    #[test]
    fn test_parse_log_level_warning_variant() {
        let pattern = Regex::new(r"(?P<level>INFO|WARNING|ERROR|DEBUG)").unwrap();
        assert_eq!(
            parse_log_level("WARNING: disk nearly full", Some(&pattern)),
            LogLevel::Warn
        );
    }

    #[test]
    fn test_parse_log_level_trace_maps_to_debug() {
        let pattern = Regex::new(r"(?P<level>INFO|WARN|ERROR|DEBUG|TRACE)").unwrap();
        assert_eq!(
            parse_log_level("TRACE: entering function", Some(&pattern)),
            LogLevel::Debug
        );
    }

    #[test]
    fn test_parse_log_level_without_pattern() {
        assert_eq!(parse_log_level("[12:00:00] [Server thread/ERROR]: err", None), LogLevel::Info);
        assert_eq!(parse_log_level("Some random output", None), LogLevel::Info);
    }
}
