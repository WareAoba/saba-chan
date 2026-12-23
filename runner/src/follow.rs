//! 서버가 파일로 쓰는 로그를 세션 로그에 합친다.

use super::{write_log, Log};
use saba_runner::{matching_files, Lines, Stream, MAX_LINE};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// 오래된 로그의 꼬리를 읽느라 서버를 띄울 시간을 다 쓰지 않는다.
const PREPARE_WAIT: Duration = Duration::from_millis(500);

/// 서버를 띄우기 전에 기존 파일의 끝을 기억한다. 송신기를 놓으면 마지막으로 한 번 읽고 끝낸다.
pub(super) fn follow_files(patterns: Vec<PathBuf>, log: Log) -> (Sender<()>, JoinHandle<()>) {
    let mut followed = HashMap::new();
    for path in patterns.iter().flat_map(|p| matching_files(p)) {
        followed.entry(path).or_insert_with_key(|f| Followed::at_end(f));
    }
    let (stop, rx) = mpsc::channel();
    let (ready, prepared) = mpsc::channel();
    let deadline = Instant::now() + PREPARE_WAIT;
    let reader = thread::spawn(move || {
        // 시작 전의 길이는 모두 확보했다. 최근에 쓴 파일부터 덮어쓰기 판별용 바이트를 읽는다.
        let mut files: Vec<_> = followed.iter_mut().collect();
        files.sort_unstable_by_key(|(_, at)| std::cmp::Reverse(at.modified));
        for (path, at) in files {
            if Instant::now() >= deadline {
                break;
            }
            if at.pos > 0
                && let Ok(mut file) = File::open(path)
            {
                let _ = at.remember(&mut file);
                if Instant::now() >= deadline {
                    // 읽는 사이 게임이 시작했을 수 있다. 새 내용을 시작 전의 표시로 쓰지 않는다.
                    at.mark.clear();
                    break;
                }
            }
        }
        let _ = ready.send(());
        let mut buf = [0; MAX_LINE];
        loop {
            let stopping = rx.recv_timeout(Duration::from_millis(500)) != Err(mpsc::RecvTimeoutError::Timeout);
            for file in patterns.iter().flat_map(|p| matching_files(p)) {
                let at = followed.entry(file.clone()).or_default();
                // 겹치는 패턴에 든 파일은 처음 만난 순서로 한 번만 읽는다.
                if !at.seen {
                    read_new(&file, at, &mut buf, |line| write_log(&log, Stream::Stdout, &line));
                    at.seen = true;
                }
            }
            if stopping {
                break;
            }
            followed.retain(|_, at| std::mem::take(&mut at.seen));
        }
    });
    let _ = prepared.recv_timeout(PREPARE_WAIT);
    (stop, reader)
}

/// 이미 읽은 끝부분을 이만큼 기억해 파일을 새로 썼는지 본다
const MARK: usize = 64;

#[derive(Default)]
struct Followed {
    /// 이번 순회에 본 파일인가
    seen: bool,
    /// 다음에 읽을 자리
    pos: u64,
    /// 시작 전에 꼬리를 못 읽었을 때 같은 길이로 덮어쓴 파일을 가린다
    modified: Option<SystemTime>,
    /// `pos` 바로 앞의 바이트들(최대 `MARK`)
    mark: Vec<u8>,
    /// 끝나지 않은 줄
    lines: Lines,
}

impl Followed {
    fn at_end(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::default();
        };
        Self {
            pos: meta.len(),
            modified: meta.modified().ok(),
            ..Self::default()
        }
    }

    fn remember(&mut self, file: &mut File) -> std::io::Result<()> {
        let mut mark = vec![0; self.pos.min(MARK as u64) as usize];
        file.seek(SeekFrom::Start(self.pos - mark.len() as u64))?;
        file.read_exact(&mut mark)?;
        self.mark = mark;
        Ok(())
    }
}

/// 파일이 줄어들거나 읽은 끝부분이 바뀌면 미완성 줄도 버리고 처음부터 다시 읽는다.
/// 미완성 줄이 표시보다 길면 그 줄 전체를 견준다. 끝 64바이트만 같은 새 내용에 옛 조각을 붙이지 않는다.
fn read_new(path: &Path, at: &mut Followed, buf: &mut [u8; MAX_LINE], mut emit: impl FnMut(String)) {
    let Ok(mut file) = File::open(path) else { return };
    let Ok(meta) = file.metadata() else { return };
    let len = meta.len();
    if at.pos > 0 && at.mark.is_empty() && len >= at.pos {
        // 시작 전의 표시가 없으면 기존 줄은 건너뛴다. 같은 길이인데 수정 시각이 달라졌으면 처음부터 읽는다.
        if len == at.pos
            && at
                .modified
                .zip(meta.modified().ok())
                .is_some_and(|(old, new)| old != new)
        {
            *at = Followed::default();
        } else if at.remember(&mut file).is_err() || len == at.pos {
            return;
        }
    }
    let pending = at.lines.pending();
    let seen = if pending.len() > at.mark.len() {
        pending
    } else {
        &at.mark
    };
    let rewritten = if len < at.pos {
        true
    } else {
        let from = at.pos - seen.len() as u64;
        if file
            .seek(SeekFrom::Start(from))
            .and_then(|_| file.read_exact(&mut buf[..seen.len()]))
            .is_err()
        {
            return;
        }
        &buf[..seen.len()] != seen
    };
    if rewritten {
        if file.rewind().is_err() {
            return;
        }
        *at = Followed::default();
    }
    if len == at.pos {
        return;
    }
    // 계속 쓰는 파일도 이번 순회를 시작할 때의 끝까지만 읽는다. 줄은 모아 두지 않고 바로 넘긴다.
    let mut chunk = file.take(len - at.pos);
    while let Ok(n) = chunk.read(buf) {
        if n == 0 {
            break;
        }
        at.pos += n as u64;
        at.mark.extend_from_slice(&buf[n.saturating_sub(MARK)..n]);
        at.mark.drain(..at.mark.len().saturating_sub(MARK));
        at.lines.push(&buf[..n]);
        while let Some(line) = at.lines.next_line() {
            emit(at.lines.decode(&line));
        }
    }
    at.lines.shrink();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(path: &Path, at: &mut Followed) -> Vec<String> {
        let mut lines = Vec::new();
        read_new(path, at, &mut [0; MAX_LINE], |line| lines.push(line));
        lines
    }

    #[test]
    fn a_late_first_read_preserves_appends_and_same_size_rewrites() {
        use std::io::Write;

        let path = std::env::temp_dir().join(format!("saba-runner-late-{}.log", std::process::id()));
        let baseline = || {
            std::fs::write(&path, "old\n").unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000))
                .unwrap();
            Followed::at_end(&path)
        };
        let mut append = baseline();
        File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"add\n")
            .unwrap();
        let appended = collect(&path, &mut append);
        let mut rewrite = baseline();
        std::fs::write(&path, "new\n").unwrap();
        let rewritten = collect(&path, &mut rewrite);
        let _ = std::fs::remove_file(path);
        assert_eq!(appended, ["add"]);
        assert_eq!(rewritten, ["new"]);
    }

    #[test]
    fn a_followed_file_keeps_the_last_complete_lines_on_shutdown() {
        use std::io::Write;

        let dir = std::env::temp_dir();
        let path = dir.join(format!("saba-runner-last-{}.log", std::process::id()));
        let session = path.with_extension("session");
        std::fs::write(&path, "previous server\n").unwrap();
        let log = crate::open_log(&session, u64::MAX).unwrap();
        let (stop, reader) = follow_files(vec![path.clone(), path.clone()], log.clone());
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all("ready\n끝\nunfinished".as_bytes()).unwrap();
        drop(file);
        drop(stop);
        reader.join().unwrap();
        crate::flush_log(&log);
        let output = std::fs::read_to_string(&session).unwrap();
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(session);
        let lines: Vec<_> = output
            .lines()
            .map(|l| l.split_once("[STDOUT/INFO] ").unwrap().1)
            .collect();
        assert_eq!(lines, ["ready", "끝"]);
    }

    #[test]
    fn a_busy_file_leaves_later_writes_for_the_next_pass() {
        use std::io::Write;

        let path = std::env::temp_dir().join(format!("saba-runner-continuous-{}.log", std::process::id()));
        std::fs::write(&path, "first\n").unwrap();
        let mut at = Followed::default();
        let mut read = Vec::new();
        read_new(&path, &mut at, &mut [0; MAX_LINE], |line| {
            if read.is_empty() {
                let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
                file.write_all(b"second\n").unwrap();
            }
            read.push(line);
        });
        let next = collect(&path, &mut at);
        let _ = std::fs::remove_file(path);
        assert_eq!(read, ["first"]);
        assert_eq!(next, ["second"]);
    }

    #[test]
    fn a_followed_file_cuts_endless_lines_and_forgets_them_when_it_starts_over() {
        let path = std::env::temp_dir().join(format!("saba-runner-follow-{}.log", std::process::id()));
        std::fs::write(&path, "x".repeat(MAX_LINE * 3)).unwrap();
        let mut at = Followed::default();
        let read = collect(&path, &mut at);
        assert_eq!(read.len(), 3, "cut at MAX_LINE");
        assert!(read.iter().all(|l| l.len() <= MAX_LINE));
        std::fs::write(&path, "y".repeat(100)).unwrap();
        let _ = collect(&path, &mut at);
        // 짧아졌다: 처음부터, 앞의 조각 없이
        std::fs::write(&path, "new\n").unwrap();
        let read = collect(&path, &mut at);
        let _ = std::fs::remove_file(&path);
        assert_eq!(read, vec!["new".to_string()]);
    }

    // 외부 감사: 끝나지 않은 줄을 읽은 뒤 파일을 같거나 더 긴 내용으로 새로 쓰면 옛 조각과 옛 자리에서 이어 읽었다
    #[test]
    fn a_followed_file_rewritten_to_the_same_or_a_longer_length_starts_over() {
        let path = std::env::temp_dir().join(format!("saba-runner-rewrite-{}.log", std::process::id()));
        let mut at = Followed::default();
        std::fs::write(&path, "old").unwrap();
        assert!(collect(&path, &mut at).is_empty());
        std::fs::write(&path, "NEW-LINE\n").unwrap();
        let longer = collect(&path, &mut at);
        std::fs::write(&path, "abcdefgh\n").unwrap();
        let same = collect(&path, &mut at);
        std::fs::write(&path, "abcdefgh\nmore\n").unwrap();
        let appended = collect(&path, &mut at);
        let _ = std::fs::remove_file(&path);
        assert_eq!(longer, vec!["NEW-LINE".to_string()]);
        assert_eq!(same, vec!["abcdefgh".to_string()]);
        assert_eq!(appended, vec!["more".to_string()]);
    }

    // 외부 감사: 끝나지 않은 조각이 기억한 끝부분(64바이트)보다 길면, 끝만 같은 새 내용으로 새로 써도 옛 조각을 붙였다
    #[test]
    fn a_rewrite_that_only_shares_the_remembered_tail_starts_over() {
        let path = std::env::temp_dir().join(format!("saba-runner-tail-{}.log", std::process::id()));
        let mut at = Followed::default();
        std::fs::write(&path, format!("old{}", "x".repeat(64))).unwrap();
        assert!(collect(&path, &mut at).is_empty());
        std::fs::write(&path, format!("NEW{}\n", "x".repeat(64))).unwrap();
        let read = collect(&path, &mut at);
        let _ = std::fs::remove_file(&path);
        assert_eq!(read, vec![format!("NEW{}", "x".repeat(64))]);
    }

    /// 한 번 읽은 양 안에서 긴 줄이 끝나도 `MAX_LINE`에서 끊고, 많이 쌓인 파일도 조각씩 읽어 남은 조각이 상한을 넘지 않는다
    #[test]
    fn a_long_line_that_ends_within_one_read_is_still_cut() {
        let path = std::env::temp_dir().join(format!("saba-runner-long-{}.log", std::process::id()));
        let mut text = "x".repeat(MAX_LINE * 4);
        text.push_str("\nnext\n");
        std::fs::write(&path, &text).unwrap();
        let mut at = Followed::default();
        let read = collect(&path, &mut at);
        let _ = std::fs::remove_file(&path);
        assert!(
            read.iter().all(|l| l.len() <= MAX_LINE),
            "{:?}",
            read.iter().map(String::len).collect::<Vec<_>>()
        );
        assert_eq!(read.iter().map(String::len).sum::<usize>(), MAX_LINE * 4 + 4);
        assert_eq!(read.last().map(String::as_str), Some("next"));
        assert!(at.lines.pending().is_empty());
    }
}
