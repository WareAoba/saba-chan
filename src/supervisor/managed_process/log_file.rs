//! 콘솔 복원과 지난 로그 페이지가 파일 끝에서 필요한 줄만 읽는 공용 경로.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK: u64 = 64 * 1024;

/// `end` 앞에서 마지막 `count`줄을 찾는다. 끝의 줄바꿈은 빈 줄을 추가하지 않는다.
/// 바이트 상한에 걸리면 한 바이트 앞의 줄바꿈까지 확인해 잘린 첫 줄을 제외한다.
fn suffix(
    file: &mut (impl Read + Seek),
    end: u64,
    count: usize,
    max_bytes: u64,
    chunk_size: u64,
) -> io::Result<Vec<u8>> {
    if count == 0 || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let floor = end.saturating_sub(max_bytes);
    let mut pos = end;
    let mut chunks = Vec::new();
    let mut remaining = count;
    while pos > floor.saturating_sub(1) {
        let start = pos.saturating_sub(chunk_size).max(floor.saturating_sub(1));
        let mut chunk = vec![0; (pos - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk)?;
        let scan = chunk.len() - usize::from(pos == end && chunk.last() == Some(&b'\n'));
        let mut cut = None;
        for i in (0..scan).rev() {
            if chunk[i] == b'\n' {
                remaining -= 1;
                if remaining == 0 {
                    cut = Some(i + 1);
                    break;
                }
            }
        }
        if let Some(offset) = cut {
            chunk.drain(..offset);
            chunks.push(chunk);
            break;
        }
        chunks.push(chunk);
        pos = start;
    }
    chunks.reverse();
    let mut bytes = if chunks.len() == 1 {
        chunks.pop().unwrap()
    } else {
        chunks.concat()
    };
    if remaining > 0 && floor > 0 {
        let skip = bytes.iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| i + 1);
        bytes.drain(..skip);
    }
    Ok(bytes)
}

/// 콘솔에서 이어 읽을 수 있도록 읽기 시작 시점의 파일 길이도 돌려준다.
pub(super) fn read_log_tail(path: &Path, count: usize, max_bytes: u64) -> Option<(Vec<String>, u64)> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let bytes = suffix(&mut file, len, count, max_bytes, CHUNK).ok()?;
    let lines = String::from_utf8_lossy(&bytes).lines().map(str::to_owned).collect();
    Some((lines, len))
}

pub(crate) fn lines_before(path: &Path, end: Option<u64>, n: usize) -> io::Result<(Vec<String>, Option<u64>)> {
    lines_before_in(path, end, n, CHUNK)
}

fn lines_before_in(path: &Path, end: Option<u64>, n: usize, chunk: u64) -> io::Result<(Vec<String>, Option<u64>)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let end = end.unwrap_or(len).min(len);
    let bytes = suffix(&mut file, end, n, end, chunk)?;
    let start = end - bytes.len() as u64;
    let text = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    if text.is_empty() && start == 0 {
        return Ok((Vec::new(), None));
    }
    let lines = text
        .split(|&b| b == b'\n')
        .map(|p| String::from_utf8_lossy(p).trim_end_matches('\r').to_string())
        .collect();
    Ok((lines, (start > 0).then_some(start)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_page_does_not_read_the_whole_log() {
        struct Tracked {
            file: std::io::Cursor<&'static [u8]>,
            read: usize,
        }
        impl Read for Tracked {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.file.read(buf)?;
                self.read += n;
                Ok(n)
            }
        }
        impl Seek for Tracked {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.file.seek(pos)
            }
        }
        let mut file = Tracked {
            file: std::io::Cursor::new(b"first\nsecond\nthird\nlast\n"),
            read: 0,
        };
        let end = file.file.get_ref().len() as u64;
        assert_eq!(suffix(&mut file, end, 1, end, 8).unwrap(), b"last\n");
        assert_eq!(file.read, 8);
    }

    #[test]
    fn log_tail_reads_only_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, "first line\nsecond\nthird\nfourth\n").unwrap();
        let tail = |count, max| read_log_tail(&path, count, max).unwrap();
        // 끝 14바이트 안에서 잘린 줄은 버린다
        assert_eq!(tail(10, 14), (vec!["third".to_string(), "fourth".to_string()], 31));
        // 시작점이 줄 머리면 그 줄은 남긴다
        assert_eq!(tail(10, 13).0, vec!["third", "fourth"]);
        assert_eq!(tail(10, 12).0, vec!["fourth"]);
        assert_eq!(tail(1, 1000).0, vec!["fourth"]);
        assert_eq!(tail(10, 1000).0.len(), 4);
        // 상한을 한 바이트만 넘어도 잘린 첫 줄을 온전한 줄로 취급하지 않는다.
        assert_eq!(tail(10, 30).0, vec!["second", "third", "fourth"]);
        assert_eq!(tail(0, 1000), (Vec::new(), 31));
        assert!(read_log_tail(&dir.path().join("missing"), 10, 1000).is_none());
    }

    /// 파일 전체를 한 번에 나눠 본 기준: `end` 앞의 마지막 `n`줄과 그 첫 줄의 시작 바이트
    fn whole_file_lines(content: &[u8], end: usize, n: usize) -> (Vec<String>, Option<u64>) {
        let mut text = &content[..end];
        if text.last() == Some(&b'\n') {
            text = &text[..text.len() - 1];
        }
        if text.is_empty() {
            return (Vec::new(), None);
        }
        let mut starts = vec![0usize];
        starts.extend(
            text.iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(i, _)| i + 1),
        );
        let first = starts.len().saturating_sub(n);
        let lines = text
            .split(|&b| b == b'\n')
            .skip(first)
            .map(|p| String::from_utf8_lossy(p).trim_end_matches('\r').to_string())
            .collect();
        (lines, (starts[first] > 0).then_some(starts[first] as u64))
    }

    proptest::proptest! {
        // 거꾸로 조각 단위로 읽어도 파일 전체를 나눈 것과 같은 줄·커서를 준다 (조각 경계에 걸친 긴 줄 포함)
        #[test]
        fn reading_backwards_in_chunks_matches_splitting_the_whole_file(
            lines in proptest::collection::vec("[a-z\r]{0,40}", 0..30),
            trailing in proptest::bool::ANY,
            n in 1usize..8,
            chunk in 1u64..50,
            cut in 0usize..2000,
        ) {
            let mut content = lines.join("\n").into_bytes();
            if trailing && !content.is_empty() {
                content.push(b'\n');
            }
            let tmp = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(tmp.path(), &content).unwrap();
            let end = cut.min(content.len());
            let got = lines_before_in(tmp.path(), Some(end as u64), n, chunk).unwrap();
            proptest::prop_assert_eq!(got, whole_file_lines(&content, end, n));
        }
    }
}
