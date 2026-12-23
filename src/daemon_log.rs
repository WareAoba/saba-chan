//! 데몬 로그 버퍼: tracing 출력을 링버퍼에 담아 API(`GET /api/daemon/console`)로 보이고, 데몬만 켠 모드에서는 서버 콘솔을 터미널에 찍는다

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::Subscriber;
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

const DEFAULT_DAEMON_LOG_CAPACITY: usize = 10_000;

// ─── Types ───────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct DaemonLogEntry {
    /// 이어 읽기 번호 (`?since=<id>`)
    pub id: u64,
    /// 유닉스 밀리초
    pub timestamp: u64,
    pub level: String,
    /// tracing target (모듈 경로)
    pub target: String,
    pub message: String,
}

/// 데몬 로그에 줄이 생기면 울린다 (`GET /api/daemon/console?wait=`가 기다린다)
pub(crate) static DAEMON_LOG_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Clone)]
pub struct DaemonLogBuffer {
    inner: Arc<Mutex<VecDeque<DaemonLogEntry>>>,
    next_id: Arc<AtomicU64>,
    capacity: usize,
    /// 버퍼 세대. 번호는 데몬을 켤 때마다 1부터라, 클라이언트는 세대가 바뀌면 이어 읽던 번호를 버린다
    epoch: u64,
}

impl DaemonLogBuffer {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_DAEMON_LOG_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(capacity.min(DEFAULT_DAEMON_LOG_CAPACITY / 16)))),
            next_id: Arc::new(AtomicU64::new(1)),
            capacity,
            epoch: crate::supervisor::managed_process::next_epoch(),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn push(&self, level: String, target: String, message: String) {
        let timestamp = crate::utils::now_ms();

        // 번호는 잠금 안에서 매긴다: 버퍼 순서와 번호 순서가 같아야 since 폴링이 줄을 건너뛰지 않는다
        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = DaemonLogEntry {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            timestamp,
            level,
            target,
            message,
        };
        if buf.len() >= self.capacity {
            buf.pop_front();
        }
        buf.push_back(entry);
        drop(buf);
        DAEMON_LOG_CHANGED.notify_waiters();
    }

    /// `since`부터(포함) 최대 `count`개
    pub fn get_since(&self, since: Option<u64>, count: Option<usize>) -> Vec<DaemonLogEntry> {
        let buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = count.unwrap_or(200);

        let start = match since {
            Some(id) => buf.partition_point(|e| e.id < id),
            None => buf.len().saturating_sub(count),
        };
        buf.range(start..).take(count).cloned().collect()
    }

    /// `keep`을 만족하는 최근 항목을 최대 `count`개, 오래된 것부터
    pub fn recent_where(&self, count: usize, keep: impl Fn(&DaemonLogEntry) -> bool) -> Vec<DaemonLogEntry> {
        let buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut found: Vec<DaemonLogEntry> = buf.iter().rev().filter(|e| keep(e)).take(count).cloned().collect();
        found.reverse();
        found
    }
}

impl Default for DaemonLogBuffer {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Tracing Layer ───────────────────────────────────────────

pub struct DaemonLogLayer {
    buffer: DaemonLogBuffer,
}

impl DaemonLogLayer {
    pub fn new(buffer: DaemonLogBuffer) -> Self {
        Self { buffer }
    }
}

struct MessageVisitor {
    message: String,
    fields: Vec<(String, String)>,
}

impl MessageVisitor {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: Vec::new(),
        }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{:?}", value);
        } else {
            self.fields.push((field.name().to_string(), format!("{:?}", value)));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push((field.name().to_string(), value.to_string()));
        }
    }
}

impl<S: Subscriber> Layer<S> for DaemonLogLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let level = metadata.level().to_string().to_lowercase();
        let target = metadata.target().to_string();

        let mut visitor = MessageVisitor::new();
        event.record(&mut visitor);

        // "message field1=val1 field2=val2"
        let mut msg = visitor.message;
        for (k, v) in &visitor.fields {
            msg.push(' ');
            msg.push_str(k);
            msg.push('=');
            msg.push_str(v);
        }

        self.buffer.push(level, target, msg);
    }
}

// ─── Daemon-Only Terminal Loop ───────────────────────────────

/// 데몬 단독 실행에서는 현재 붙은 프로세스의 출력만 터미널로 보낸다.
pub async fn daemon_terminal_loop(
    supervisor: Arc<tokio::sync::RwLock<crate::supervisor::Supervisor>>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    use std::io::Write;

    let mut cursors = std::collections::HashMap::new();
    loop {
        // 읽는 동안 들어온 줄도 놓치지 않는다. 출력이 몰리면 0.5초마다 모아서 쓴다.
        let changed = crate::supervisor::managed_process::CONSOLE_CHANGED.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let lines = tokio::select! {
            _ = shutdown.cancelled() => break,
            lines = terminal_lines(&supervisor, &mut cursors) => lines,
        };
        if !lines.is_empty() {
            let stderr = std::io::stderr();
            let mut out = stderr.lock();
            for line in lines {
                let _ = writeln!(out, "{line}");
            }
        }
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = async {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                changed.await;
            } => {}
        }
    }
    eprintln!("\n[DaemonOnly] Terminal loop shutting down");
}

async fn terminal_lines(
    supervisor: &tokio::sync::RwLock<crate::supervisor::Supervisor>,
    cursors: &mut std::collections::HashMap<String, (u64, u64)>,
) -> Vec<String> {
    use crate::supervisor::managed_process::LogLevel;

    let sources = {
        let sup = supervisor.read().await;
        sup.managed_store.snapshot().await.into_iter().filter_map(|(id, proc)| {
            let instance = sup.instance_store.get(&id)?;
            Some((id, instance.name.clone(), proc))
        }).collect::<Vec<_>>()
    };
    let mut output = Vec::new();
    let previous = std::mem::take(cursors);
    for (id, name, proc) in sources {
        let epoch = proc.console_epoch().await;
        let since = previous.get(&id).filter(|(old, _)| *old == epoch).map(|(_, next)| *next);
        let (_, lines) = proc.console_snapshot(since, 200).await;
        if let Some(next) = lines.last().map(|line| line.id + 1).or(since) {
            cursors.insert(id, (epoch, next));
        }
        for line in lines {
            let tag = match line.level {
                LogLevel::Error => "\x1b[31mERROR\x1b[0m",
                LogLevel::Warn => "\x1b[33m WARN\x1b[0m",
                _ => " INFO",
            };
            output.push(format!(" {tag} \x1b[35m[{name}]\x1b[0m {}", line.content));
        }
    }
    output
}

// ─── Tests ───────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn terminal_shutdown_does_not_wait_for_a_busy_supervisor() {
        use tokio::time::{sleep, timeout, Duration};
        let tmp = tempfile::tempdir().unwrap();
        let sup = crate::supervisor::Supervisor::new_with_instances_dir(
            tmp.path().join("modules").to_str().unwrap(),
            tmp.path().join("instances").to_str().unwrap(),
        );
        let sup = Arc::new(tokio::sync::RwLock::new(sup));
        let _busy = sup.write().await;
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(daemon_terminal_loop(sup.clone(), stop.clone()));
        sleep(Duration::from_millis(600)).await;
        stop.cancel();
        timeout(Duration::from_secs(1), task).await.expect("shutdown stalled on a server operation").unwrap();
    }

    #[tokio::test]
    async fn terminal_skips_offline_history_and_follows_a_replaced_process() {
        use crate::supervisor::managed_process::{self, LogLevel, ManagedProcess};
        let tmp = tempfile::tempdir().unwrap();
        let mut sup = crate::supervisor::Supervisor::new_with_instances_dir(
            tmp.path().join("modules").to_str().unwrap(),
            tmp.path().join("instances").to_str().unwrap(),
        );
        let mut instance = crate::instance::ServerInstance::new("example", "game");
        instance.id = "srv".into();
        sup.instance_store.add(instance).unwrap();
        let log = managed_process::console_log_path(&sup.instance_store.instance_dir("srv"));
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(log, "yesterday\n").unwrap();
        let sup = tokio::sync::RwLock::new(sup);
        let mut cursors = std::collections::HashMap::new();
        assert!(terminal_lines(&sup, &mut cursors).await.is_empty());
        for message in ["first", "second"] {
            let proc = ManagedProcess::create_reattached_stub(std::process::id(), &tmp.path().join(message)).await;
            proc.push_system_line(message.into(), LogLevel::Info).await;
            sup.read().await.managed_store.insert("srv", proc).await;
            let lines = terminal_lines(&sup, &mut cursors).await;
            assert!(lines.last().is_some_and(|line| line.ends_with(message)));
            assert!(terminal_lines(&sup, &mut cursors).await.is_empty());
        }
    }

    #[test]
    fn test_buffer_push_and_get() {
        let buf = DaemonLogBuffer::new();
        buf.push("info".into(), "test::module".into(), "hello world".into());
        buf.push("warn".into(), "test::module".into(), "something wrong".into());

        let entries = buf.get_since(None, None);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[0].level, "info");
        assert_eq!(entries[0].message, "hello world");
        assert_eq!(entries[1].id, 2);
        assert_eq!(entries[1].level, "warn");
    }

    // 번호를 잠금 밖에서 매기면 늦은 번호가 먼저 들어가, since 폴링이 이른 번호 한 줄을 건너뛴다
    #[test]
    fn ids_follow_buffer_order_when_threads_log_at_once() {
        let buf = DaemonLogBuffer::new();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let buf = buf.clone();
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        buf.push("info".into(), "t".into(), "x".into());
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let ids: Vec<u64> = buf.get_since(Some(1), Some(10_000)).iter().map(|e| e.id).collect();
        assert_eq!(ids, (1..=8000).collect::<Vec<_>>(), "ids must rise in the order lines enter the buffer");
    }

    #[test]
    fn recent_where_keeps_the_latest_matches_oldest_first() {
        let buf = DaemonLogBuffer::new();
        for (level, msg) in [("warn", "a"), ("info", "b"), ("error", "c"), ("warn", "d")] {
            buf.push(level.into(), "t".into(), msg.into());
        }
        let got: Vec<_> = buf.recent_where(2, |e| e.level != "info").into_iter().map(|e| e.message).collect();
        assert_eq!(got, vec!["c", "d"]);
    }

    #[test]
    fn test_buffer_since_filter() {
        let buf = DaemonLogBuffer::new();
        for i in 0..10 {
            buf.push("info".into(), "test".into(), format!("line {}", i));
        }

        let entries = buf.get_since(Some(5), None);
        assert_eq!(entries.len(), 6); // ids 5,6,7,8,9,10
        assert_eq!(entries[0].id, 5);
    }

    #[test]
    fn test_buffer_capacity_eviction() {
        let buf = DaemonLogBuffer::with_capacity(5);
        for i in 0..10 {
            buf.push("info".into(), "test".into(), format!("line {}", i));
        }

        let entries = buf.get_since(None, None);
        assert_eq!(entries.len(), 5);
        // IDs 6-10 remain (oldest evicted)
        assert_eq!(entries[0].id, 6);
        assert_eq!(entries[4].id, 10);
        assert_eq!(buf.get_since(Some(1), Some(1))[0].id, 6);
        assert_eq!(buf.get_since(Some(9), Some(1))[0].id, 9);
        assert!(buf.get_since(Some(u64::MAX), None).is_empty());
    }

    #[test]
    fn test_buffer_count_limit() {
        let buf = DaemonLogBuffer::new();
        for i in 0..100 {
            buf.push("info".into(), "test".into(), format!("line {}", i));
        }

        let entries = buf.get_since(Some(1), Some(3));
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn test_buffer_empty() {
        let buf = DaemonLogBuffer::new();
        let entries = buf.get_since(None, None);
        assert!(entries.is_empty());
    }

    #[test]
    fn test_buffer_none_since_returns_latest() {
        let buf = DaemonLogBuffer::new();
        for i in 0..500 {
            buf.push("info".into(), "test".into(), format!("line {}", i));
        }

        // No `since` → returns last `count` entries
        let entries = buf.get_since(None, Some(10));
        assert_eq!(entries.len(), 10);
        assert_eq!(entries[9].id, 500); // latest
        assert_eq!(entries[0].id, 491);
    }

    #[test]
    fn test_entry_serialization() {
        let buf = DaemonLogBuffer::new();
        buf.push("error".into(), "saba_chan::ipc".into(), "test error".into());

        let entries = buf.get_since(None, None);
        let json = serde_json::to_value(&entries[0]).unwrap();
        assert_eq!(json["level"], "error");
        assert_eq!(json["target"], "saba_chan::ipc");
        assert_eq!(json["message"], "test error");
        assert!(json["id"].as_u64().is_some());
        assert!(json["timestamp"].as_u64().is_some());
    }

    #[test]
    fn test_layer_captures_event() {
        use tracing_subscriber::prelude::*;

        let buf = DaemonLogBuffer::new();
        let layer = DaemonLogLayer::new(buf.clone());

        let subscriber = tracing_subscriber::registry().with(layer);
        let _guard = tracing::subscriber::set_default(subscriber);

        tracing::info!(target: "test_target", "hello from tracing");
        tracing::warn!(target: "test_target", "a warning");

        let entries = buf.get_since(None, None);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, "info");
        assert!(entries[0].message.contains("hello from tracing"));
        assert_eq!(entries[1].level, "warn");
    }

    #[test]
    fn test_layer_captures_fields() {
        use tracing_subscriber::prelude::*;

        let buf = DaemonLogBuffer::new();
        let layer = DaemonLogLayer::new(buf.clone());

        let subscriber = tracing_subscriber::registry().with(layer);
        let _guard = tracing::subscriber::set_default(subscriber);

        tracing::info!(port = 8080, "server started");

        let entries = buf.get_since(None, None);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].message.contains("server started"));
        assert!(entries[0].message.contains("port=8080"));
    }
}
