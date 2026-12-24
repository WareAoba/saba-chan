//! 월드·세이브 백업
//!
//! 모듈 `[backup] paths`가 가리키는 폴더·파일을 `<인스턴스 폴더>/backups/<시각>-<종류>.zip` 하나로 적는다.
//! 판 2(0.1.9~)는 증분이다: 파일 내용은 `backups/objects/<해시 앞 두 글자>/<sha256>`에 한 번만 두고(deflate),
//! zip에는 `saba-backup-v2.json`(항목 번호 → 원래 절대 경로, 파일마다 상대 경로·해시·크기·수정 시각)만 담는다.
//! 지난 백업과 크기·수정 시각이 같은 파일은 다시 읽지 않는다. 백업을 지우면 어느 백업도 쓰지 않는 내용을 치운다.
//! 판 1(0.1.8까지)은 zip 안에 `saba-backup.json`과 `<번호>/...` 파일을 담는다. 읽기·복원은 두 판 모두 한다.
//! 0.1.8 데몬은 판 2의 매니페스트 이름을 몰라 복원을 거절한다(빈 폴더로 바꿔 넣지 않는다).
//! 폴더 안의 심볼릭 링크는 가리키는 곳을 담지 않고 `links`에 링크로만 적는다.
//! 이 파일의 함수는 모두 블로킹이다 (호출자가 spawn_blocking).

use anyhow::{bail, Context, Result};
use saba_chan_updater_lib::timestamp;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "saba-backup.json";
/// 판 2 매니페스트와 목록용 요약 (요약은 큰 파일 목록을 읽지 않고 크기를 보이려고 따로 둔다)
const MANIFEST_V2: &str = "saba-backup-v2.json";
const SUMMARY_V2: &str = "saba-backup-v2-summary.json";
/// 판 2의 내용 저장소 (백업 폴더 안)
const OBJECTS: &str = "objects";
/// 이보다 최근에 바뀐 파일은 크기·수정 시각이 같아도 다시 읽는다 (같은 시각 안에 또 바뀌었을 수 있다)
const MTIME_SLACK_NS: u64 = 2_000_000_000;

/// 백업 종류. `Manual`만 정리(prune)에서 빠진다
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackupKind {
    Manual,
    Scheduled,
    PreUpdate,
    PreRestore,
    /// 게임이 스스로 만든 자동 백업(스냅샷)을 보관한 것. 수동처럼 정리하지 않는다
    Snapshot,
    /// 내보낸 zip에서 가져온 것. 수동처럼 정리하지 않는다
    Imported,
}

impl BackupKind {
    fn as_str(self) -> &'static str {
        match self {
            BackupKind::Manual => "manual",
            BackupKind::Scheduled => "scheduled",
            BackupKind::PreUpdate => "pre-update",
            BackupKind::PreRestore => "pre-restore",
            BackupKind::Snapshot => "snapshot",
            BackupKind::Imported => "imported",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".zip")?;
        [Self::Manual, Self::Scheduled, Self::PreUpdate, Self::PreRestore, Self::Snapshot, Self::Imported]
            .into_iter()
            .find(|k| stem.ends_with(&format!("-{}", k.as_str())))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupInfo {
    pub name: String,
    pub kind: BackupKind,
    /// 유닉스 시각 (초)
    pub created: u64,
    /// 담은 내용의 크기 (복원하면 쓰는 바이트. 판 1은 zip 파일 크기)
    pub size: u64,
    /// 이 백업이 만들어질 때 디스크에 새로 쓴 바이트 (앞 백업과 같은 내용은 다시 쓰지 않는다. 판 1은 zip 파일 크기)
    pub stored: u64,
    /// zip으로 열리는가. 열리지 않는 백업은 복원할 수 없고, 지울 때까지 쓰지 않는 내용의 정리(GC)를 멈춘다
    pub readable: bool,
    /// 가져온 백업이면 그 백업을 만든 서버의 이름
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
    /// 만든 시각 (유닉스 나노초, 판 2는 요약의 시작 시각, 판 1은 파일 수정 시각). 이름은 지역 시각이라 서머타임 끝에 뒤바뀔 수 있어 순서는 이것으로 정한다
    #[serde(skip)]
    made: u64,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    paths: Vec<ManifestEntry>,
    /// 백업한 폴더 안의 심볼릭 링크. 가리키는 곳은 담지 않고 링크만 되살린다
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<LinkEntry>,
}

/// 판 2 매니페스트
#[derive(Serialize, Deserialize)]
struct ManifestV2 {
    version: u32,
    paths: Vec<ManifestEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<LinkEntry>,
    files: Vec<StoredFile>,
    /// 폴더 항목 안의 하위 폴더 (빈 폴더도 되살린다)
    #[serde(default)]
    dirs: Vec<StoredDir>,
    /// 백업을 시작한 시각 (유닉스 나노초). 이보다 조금 앞서 바뀐 파일은 다음 백업이 다시 읽는다
    started: u64,
}

#[derive(Serialize, Deserialize, Clone)]
struct StoredFile {
    /// `paths`의 항목 번호
    entry: String,
    /// 그 항목 폴더 안의 상대 경로(`/`로 잇는다). 파일 항목이면 빈 문자열
    rel: String,
    hash: String,
    size: u64,
    /// 수정 시각 (유닉스 나노초)
    mtime: u64,
    /// 내용 파일(압축)의 크기. 다음 백업이 이어 쓰기 전에 그 파일이 그대로인지 본다
    #[serde(default)]
    stored_size: u64,
    /// 유닉스 권한 비트 (실행 권한을 되살린다). Windows에서 만든 백업에는 없다
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone)]
struct StoredDir {
    entry: String,
    rel: String,
}

/// 목록에 보이는 크기 (`BackupInfo`)
#[derive(Serialize, Deserialize, Default)]
struct SummaryV2 {
    size: u64,
    stored: u64,
    #[serde(default)]
    started: u64,
    /// 가져온 백업이면 그 백업을 만든 서버의 이름
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from_server: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct LinkEntry {
    path: PathBuf,
    target: PathBuf,
    /// 폴더를 가리키는 링크 (Windows는 폴더·파일 링크를 따로 만든다)
    dir: bool,
}

/// 이보다 오래된 `*.partial`은 강제 종료가 남긴 것으로 본다 (쓰는 중이면 수정 시각이 계속 새로워진다)
const STALE_PARTIAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

#[derive(Serialize, Deserialize, Clone)]
struct ManifestEntry {
    entry: String,
    path: PathBuf,
    is_file: bool,
    /// 다른 자리에서 읽어 `path`로 되돌리는 항목(게임 스냅샷)이면 읽은 곳. 그 크기·시각은 `path` 파일의 재사용 기록이 아니다
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<PathBuf>,
}

/// 백업 폴더
pub fn backups_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join("backups")
}

/// `[backup] paths` 패턴을 실제 경로로. `{설정 이름}`은 `lookup`으로 바꾸고(값이 비면 그 경로는 뺀다),
/// 상대 경로는 `base`(서버 작업 폴더) 기준이다. 지금 없는 경로도 남긴다(복원이 되살릴 수 있는 범위). 백업은 있는 것만 담는다
pub fn fill_paths(patterns: &[String], base: &Path, lookup: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    static PLACEHOLDER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\{([A-Za-z0-9_]+)\}").expect("valid regex"));
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<PathBuf> = Vec::new();
    for pattern in patterns {
        let mut missing = false;
        let filled = PLACEHOLDER.replace_all(pattern, |c: &regex::Captures| {
            match lookup(&c[1]).filter(|v| !v.is_empty()) {
                Some(v) => v,
                None => {
                    missing = true;
                    String::new()
                }
            }
        });
        if missing {
            continue;
        }
        let path = base.join(filled.as_ref());
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// 백업 폴더마다 하나: 만들기·지우기·정리·복원이 내용 저장소를 함께 쓰므로 한 번에 하나만 한다
/// (정리가 만드는 중인 백업의 새 내용을 지우거나 복원이 읽는 내용을 지우지 않게)
fn dir_lock(dir: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    type Locks = std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>;
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<Locks>> = std::sync::LazyLock::new(Default::default);
    LOCKS.lock().unwrap_or_else(|e| e.into_inner()).entry(dir.to_path_buf()).or_default().clone()
}

/// 새 백업을 만든다. 같은 초에 두 번 만들면 이름 뒤에 번호를 붙인다 (제품 코드는 `create_excluding`을 쓴다)
#[cfg(test)]
pub fn create(dir: &Path, kind: BackupKind, paths: &[PathBuf]) -> Result<BackupInfo> {
    create_excluding(dir, kind, paths, &[])
}

/// 서버가 쓰는 중이라 읽지 못한 파일 (Windows 공유·잠금 위반). 호출자는 `backup_file_locked`로 알린다
#[derive(Debug)]
pub struct LockedFile {
    pub path: PathBuf,
}

impl std::fmt::Display for LockedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is in use by another process", self.path.display())
    }
}

impl std::error::Error for LockedFile {}

/// 읽기 오류. 다른 프로세스가 잠근 파일이면 `LockedFile` (ERROR_SHARING_VIOLATION 32, ERROR_LOCK_VIOLATION 33)
fn read_error(e: io::Error, path: &Path) -> anyhow::Error {
    if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        return LockedFile { path: path.to_path_buf() }.into();
    }
    anyhow::Error::new(e).context(format!("read {}", path.display()))
}

/// zip `archive`에서 `members`(zip 안의 경로, `/`로 잇는다. 파일이나 폴더) 아래 항목만 `into`에 푼다.
/// 위로 올라가거나 절대 경로인 이름(zip slip)은 풀지 않는다. zip 하나로 된 게임 자동 백업을 보관·복원할 때 쓴다
pub fn stage_archive(archive: &Path, members: &[String], into: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive).with_context(|| format!("read {}", archive.display()))?)?;
    let wanted = |name: &str| members.iter().any(|m| name == m || name.starts_with(&format!("{}/", m.trim_end_matches('/'))));
    for i in 0..zip.len() {
        let mut file = zip.by_index(i)?;
        // 이름 조각이 모두 보통 이름일 때만 (드라이브·루트·`..`가 섞이면 `into.join`이 임시 자리 밖을 가리킬 수 있다)
        let Some(rel) = file.enclosed_name().filter(|r| r.components().all(|c| matches!(c, std::path::Component::Normal(_)))) else { continue };
        let name = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
        if file.is_dir() || !wanted(&name) {
            continue;
        }
        let out = into.join(&rel);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        io::copy(&mut file, &mut File::create(&out)?)?;
    }
    Ok(())
}

/// `exclude`: 폴더 안에서 담지 않을 파일 이름 패턴 (`*` 가능. 예: 서버가 쥐고 있는 `session.lock`)
pub fn create_excluding(dir: &Path, kind: BackupKind, paths: &[PathBuf], exclude: &[String]) -> Result<BackupInfo> {
    let entries: Vec<(PathBuf, PathBuf)> = paths.iter().map(|p| (p.clone(), p.clone())).collect();
    create_from(dir, kind, &entries, exclude)
}

/// `entries`: (읽을 곳, 복원할 곳). 게임 스냅샷처럼 다른 자리의 내용을 원래 자리로 되돌릴 백업을 만든다
pub fn create_from(dir: &Path, kind: BackupKind, entries: &[(PathBuf, PathBuf)], exclude: &[String]) -> Result<BackupInfo> {
    if entries.is_empty() {
        bail!("nothing to back up: none of the module's backup paths exist");
    }
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // 백업에는 모듈 밖 파일도 담긴다: 인스턴스 폴더에 준 격리 실행 권한이 이 폴더로 내려오지 않게 한다
    saba_atomic_file::restrict_to_user(dir).with_context(|| format!("restrict {}", dir.display()))?;
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    clear_stale_partials(dir);
    // 밀리초까지 넣어 이름순이 곧 만든 순서가 되게 한다 (같은 초에 만든 복원 전 백업이 더 오래돼 보이지 않게)
    let stamp = timestamp::local_now().strftime("%Y%m%d-%H%M%S-%3f").to_string();
    let name = unique_name(dir, &stamp, kind);
    let final_path = dir.join(&name);
    let partial = dir.join(format!("{}.partial", name));
    let exclude: Vec<glob::Pattern> = exclude.iter().filter_map(|p| glob::Pattern::new(p).ok()).collect();
    let written = write_v2(dir, &partial, entries, &exclude);
    if let Err(e) = written {
        let _ = fs::remove_file(&partial);
        // 이번에 넣은 내용은 어느 백업도 쓰지 않는다
        collect_garbage(dir);
        return Err(e);
    }
    fs::rename(&partial, &final_path)?;
    LAST_RESTORED.lock().unwrap_or_else(|e| e.into_inner()).remove(dir);
    info(&final_path).context("read new backup")
}

/// 강제 종료로 남은 반쪽 백업 파일을 지운다
fn clear_stale_partials(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let stale = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_PARTIAL);
        if stale && path.extension().is_some_and(|e| e == "partial") {
            if let Err(e) = fs::remove_file(&path) {
                tracing::warn!("Could not remove leftover partial backup {}: {}", path.display(), e);
            }
        }
    }
}

/// `stamp`로 시작하는 백업이 이미 있으면(종류가 달라도) 번호를 붙인다: 이름순이 만든 순서가 되게
fn unique_name(dir: &Path, stamp: &str, kind: BackupKind) -> String {
    let taken: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    let used = |s: &str| taken.iter().any(|name| name.starts_with(&format!("{}-", s)));
    let mut candidate = stamp.to_string();
    let mut n = 2;
    while used(&candidate) {
        // 두 자리로 채워 10번째도 9번째 뒤에 온다
        candidate = format!("{}{:02}", stamp, n);
        n += 1;
    }
    format!("{}-{}.zip", candidate, kind.as_str())
}

fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

fn mtime_ns(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

fn unix_mode(meta: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o7777);
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn object_path(dir: &Path, hash: &str) -> Result<PathBuf> {
    if !is_hash(hash) {
        bail!("backup content id is not valid");
    }
    Ok(dir.join(OBJECTS).join(&hash[..2]).join(hash))
}

/// 매니페스트의 상대 경로를 그 항목 폴더 안의 경로로 (`..`·절대 경로·드라이브는 받지 않는다)
fn inner_path(base: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path: PathBuf = rel.split('/').collect();
    if rel.is_empty() || !rel_path.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        bail!("backup entry path is not valid: {}", rel);
    }
    Ok(base.join(rel_path))
}

/// 이 데몬이 마지막으로 복원한 백업 (백업 폴더 → 이름). 다음 백업을 만들면 지운다.
/// 복원한 파일은 그 백업이 적은 크기·수정 시각 그대로인데 가장 새 백업은 복원 전 안전 백업이라,
/// 이것이 없으면 복원 뒤 첫 백업이 그 사이 바뀌었던 파일을 모두 다시 읽어 압축한다 (내용은 이미 저장소에 있다)
static LAST_RESTORED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, String>>> = std::sync::LazyLock::new(Default::default);

/// 가장 새 판 2 백업이 적은 파일 (원래 절대 경로 → 크기, 수정 시각, 해시). 그 백업 직전에 바뀐 파일은 뺀다.
/// 방금 복원한 백업이 있으면 그 기록이 앞선다 (`LAST_RESTORED`)
fn known_files(dir: &Path) -> std::collections::HashMap<PathBuf, (u64, u64, String, u64)> {
    let newest = list(dir).into_iter().find_map(|b| read_v2(&dir.join(&b.name)).ok().flatten());
    let restored = LAST_RESTORED.lock().unwrap_or_else(|e| e.into_inner()).get(dir).cloned();
    let restored = restored.and_then(|name| read_v2(&dir.join(name)).ok().flatten());
    let mut out = std::collections::HashMap::new();
    for m in newest.iter().chain(&restored) {
        for f in m.files.iter().filter(|f| f.mtime.saturating_add(MTIME_SLACK_NS) < m.started) {
            let Some(entry) = m.paths.iter().find(|p| p.entry == f.entry && p.from.is_none()) else { continue };
            let path = if f.rel.is_empty() { entry.path.clone() } else if let Ok(p) = inner_path(&entry.path, &f.rel) { p } else { continue };
            out.insert(path, (f.size, f.mtime, f.hash.clone(), f.stored_size));
        }
    }
    out
}

/// 파일 내용을 저장소에 넣는다: (해시, 읽은 바이트, 내용 파일 크기, 새로 쓴 파일). 같은 내용이 이미 있으면 새로 쓰지 않는다.
/// 이미 있는 파일이 크기가 다르거나 풀어 본 내용의 해시가 맞지 않으면 망가진 것으로 보고 바꿔 넣는다 (망가진 내용을 다음 백업이 물려받지 않게).
/// 디스크에 내리는 일(fsync)은 부른 쪽이 백업을 마치기 전에 한꺼번에 한다
fn put_object(dir: &Path, path: &Path) -> Result<(String, u64, u64, Option<PathBuf>)> {
    #[cfg(test)]
    PUT_THREADS.lock().unwrap().entry(dir.to_path_buf()).or_default().insert(std::thread::current().id());
    // 서버가 쓰는 중이라 잠긴 파일(Windows)은 건너뛰지 않고 실패로 알린다: 반쪽 백업을 믿지 않게
    let src = File::open(path).map_err(|e| read_error(e, path))?;
    put_stream(dir, src, |e| read_error(e, path))
}

/// `put_object`와 같고 내용을 `src`에서 읽는다. 읽다 난 오류는 `unreadable`이 바꾼다 (저장소에 쓰다 난 오류는 그대로 나간다)
fn put_stream(
    dir: &Path,
    src: impl io::Read,
    unreadable: impl FnOnce(io::Error) -> anyhow::Error,
) -> Result<(String, u64, u64, Option<PathBuf>)> {
    let objects = dir.join(OBJECTS);
    fs::create_dir_all(&objects)?;
    let tmp = objects.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    let written = (|| -> Result<(String, u64)> {
        let mut out = flate2::write::DeflateEncoder::new(File::create(&tmp)?, flate2::Compression::default());
        let mut src = Hashing::new(src);
        if let Err(e) = src.copy_to(&mut out) {
            return Err(if src.read_failed { unreadable(e) } else { e.into() });
        }
        out.finish()?;
        Ok(src.finish())
    })();
    let (hash, read) = match written {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    let target = object_path(dir, &hash)?;
    #[cfg(test)]
    {
        let together = PUT_TOGETHER.lock().unwrap().get(dir).cloned();
        if let Some(together) = together {
            together.wait();
        }
    }
    let added = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    // 본 때의 것 하나로 판정한다: 다시 보면 그새 다른 스레드가 넣은 같은 내용을 망가진 것으로 읽는다
    let existing = fs::metadata(&target).ok().filter(|m| m.is_file());
    if existing.as_ref().is_some_and(|m| m.len() == added) && object_intact(&target, &hash, read) {
        let _ = fs::remove_file(&tmp);
        return Ok((hash, read, added, None));
    }
    if existing.is_some() {
        tracing::warn!("Backup content {} was damaged; replacing it", &hash[..12]);
    }
    let moved = target.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::rename(&tmp, &target));
    if let Err(e) = moved {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    // 방금 원본에서 해시를 내며 쓴 파일이다
    remember_intact(&target);
    Ok((hash, read, added, Some(target)))
}

/// 이 데몬이 켜진 뒤 풀어 보아 맞았던(또는 새로 쓴) 내용 파일: 경로 → (파일 크기, 수정 시각, 이 시각까지 믿음).
/// 백업마다 바뀌지 않은 파일의 내용 파일을 다시 풀지 않는다 (월드가 크면 백업마다 수 초). 내용 파일은 rename으로만
/// 바뀌므로 크기·수정 시각이 같으면 같은 파일이다. 수정 시각을 바꾸지 않는 손상(디스크 비트 손상)이 백업마다 이어지지
/// 않게 `INTACT_FOR`가 지나면 다시 풀어 본다. 복원은 이 기록과 상관없이 늘 풀어 본다
#[allow(clippy::type_complexity)]
static INTACT_OBJECTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, (u64, std::time::SystemTime, std::time::Instant)>>,
> = std::sync::LazyLock::new(Default::default);
/// 풀어 본 기록을 믿는 시간
const INTACT_FOR: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// 기록이 이보다 커지면 비운다 (다음 백업이 한 번 더 풀어 볼 뿐이다)
const INTACT_OBJECTS_MAX: usize = 200_000;

fn object_stamp(object: &Path) -> Option<(u64, std::time::SystemTime)> {
    let meta = fs::metadata(object).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

fn remember_intact(object: &Path) {
    let Some(stamp) = object_stamp(object) else { return };
    let mut seen = INTACT_OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() >= INTACT_OBJECTS_MAX {
        seen.clear();
    }
    seen.insert(object.to_path_buf(), (stamp.0, stamp.1, std::time::Instant::now() + INTACT_FOR));
}

/// 저장소의 내용 파일을 풀어 본 크기·해시가 맞는가 (복원이 하는 검사와 같다).
/// 이 데몬이 `INTACT_FOR` 안에 풀어 보아 맞았고 그 뒤 바뀌지 않은 내용 파일은 다시 풀지 않는다 (`INTACT_OBJECTS`)
fn object_intact(object: &Path, hash: &str, size: u64) -> bool {
    if let Some((len, modified)) = object_stamp(object) {
        let seen = INTACT_OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        if seen.get(object).is_some_and(|&(l, m, until)| l == len && m == modified && std::time::Instant::now() < until) {
            return true;
        }
    }
    let intact = object_unpacks_to(object, hash, size);
    if intact {
        remember_intact(object);
    }
    intact
}

fn object_unpacks_to(object: &Path, hash: &str, size: u64) -> bool {
    let Ok(file) = File::open(object) else { return false };
    let mut src = Hashing::new(flate2::read::DeflateDecoder::new(file));
    if src.copy_to(&mut io::sink()).is_err() {
        return false;
    }
    src.finish() == (hash.to_string(), size)
}

/// 읽는 내용의 SHA-256과 바이트 수를 함께 센다. 실패가 읽기에서 났는지(`read_failed`)도 적는다 (쓰기 실패와 가르려고)
struct Hashing<R> {
    inner: R,
    hasher: sha2::Sha256,
    read: u64,
    read_failed: bool,
}

impl<R: io::Read> Hashing<R> {
    fn new(inner: R) -> Self {
        use sha2::Digest;
        Self { inner, hasher: sha2::Sha256::new(), read: 0, read_failed: false }
    }

    /// 끝까지 읽어 `out`에 쓴다 (64 KiB씩)
    fn copy_to(&mut self, out: &mut impl io::Write) -> io::Result<u64> {
        io::copy(&mut io::BufReader::with_capacity(64 * 1024, self), out)
    }

    /// (해시 hex, 읽은 바이트)
    fn finish(self) -> (String, u64) {
        use sha2::Digest;
        (hex::encode(self.hasher.finalize()), self.read)
    }
}

impl<R: io::Read> io::Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use sha2::Digest;
        let n = self.inner.read(buf).inspect_err(|e| self.read_failed = e.kind() != io::ErrorKind::Interrupted)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

/// 판 2 백업 쓰기 중의 상태
struct V2Writer<'a> {
    dir: &'a Path,
    /// 백업 폴더의 실제 경로. 백업할 폴더 안에 있으면 담지 않는다 (지난 백업을 다시 담아 백업마다 커지지 않게)
    own_dir: Option<PathBuf>,
    known: std::collections::HashMap<PathBuf, (u64, u64, String, u64)>,
    exclude: &'a [glob::Pattern],
    /// 이번에 새로 쓴 내용 파일 (매니페스트를 쓰기 전에 한꺼번에 디스크에 내린다)
    written: Vec<PathBuf>,
    /// 걷는 동안 목록에 올린, 저장소에 새로 넣을 파일 (`put_pending`이 여러 스레드로 넣는다)
    pending: Vec<Pending>,
    manifest: ManifestV2,
    summary: SummaryV2,
}

/// 저장소에 넣을 파일과 그 매니페스트 항목 번호
struct Pending {
    path: PathBuf,
    file: usize,
}

/// 파일 하나를 저장소에 넣은 결과
enum Put {
    Stored((String, u64, u64, Option<PathBuf>)),
    /// 목록에 올린 뒤 읽기 전에 사라졌다 (켜진 서버가 지운 임시 파일)
    Gone(anyhow::Error),
    Failed(anyhow::Error),
}

/// 걷거나 읽는 사이 원본이 정말 사라졌는가 (오류 종류만 보면 저장소 쪽의 NotFound와 구분하지 못한다)
fn vanished(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(gone) if gone.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
thread_local! {
    /// 시험용: 폴더를 걷다가 이 이름의 항목에 닿으면 읽기 직전에 지운다 (걷는 사이 서버가 지운 파일·폴더)
    static VANISH_WHEN_REACHED: std::cell::RefCell<Vec<std::ffi::OsString>> = const { std::cell::RefCell::new(Vec::new()) };
    /// 시험용: 이 이름의 파일은 목록에 올린 뒤 내용을 읽기 전에 지운다
    static VANISH_BEFORE_READ: std::cell::RefCell<Vec<std::ffi::OsString>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 시험용: 이 백업 폴더에 내용을 넣는 스레드는 모두 여기 모인 뒤에 저장소에 이미 있는지 본다 (같은 내용을 동시에 넣는 것)
#[cfg(test)]
static PUT_TOGETHER: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Barrier>>>> =
    std::sync::LazyLock::new(Default::default);

/// 시험용: 백업 폴더마다 내용을 저장소에 넣은 스레드
#[cfg(test)]
static PUT_THREADS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, std::collections::HashSet<std::thread::ThreadId>>>> =
    std::sync::LazyLock::new(Default::default);

impl V2Writer<'_> {
    fn add_file(&mut self, path: &Path, entry: &str, rel: &str) -> Result<()> {
        let meta = fs::metadata(path).with_context(|| format!("read {}", path.display()))?;
        let mtime = mtime_ns(&meta);
        // 이어 쓰는 내용 파일은 크기가 적어 둔 그대로이고 풀어 본 내용이 맞을 때만 (망가졌으면 다시 읽어 바꿔 넣는다)
        let reuse = match self.known.get(path) {
            Some((size, known_mtime, hash, stored_size)) if *size == meta.len() && *known_mtime == mtime => {
                let object = object_path(self.dir, hash)?;
                let intact = fs::metadata(&object).is_ok_and(|m| m.is_file() && m.len() == *stored_size) && object_intact(&object, hash, *size);
                intact.then(|| (hash.clone(), *size, *stored_size))
            }
            _ => None,
        };
        let (hash, size, stored_size) = match reuse {
            Some(v) => v,
            None => {
                // 내용은 다 걸은 뒤 여러 스레드로 넣는다. 해시·크기는 그때 채운다
                self.pending.push(Pending { path: path.to_path_buf(), file: self.manifest.files.len() });
                #[cfg(test)]
                if VANISH_BEFORE_READ.with_borrow(|names| path.file_name().is_some_and(|n| names.iter().any(|v| v == n))) {
                    fs::remove_file(path)?;
                }
                (String::new(), 0, 0)
            }
        };
        self.summary.size += size;
        self.manifest.files.push(StoredFile { entry: entry.to_string(), rel: rel.to_string(), hash, size, mtime, stored_size, mode: unix_mode(&meta) });
        Ok(())
    }

    /// 목록에 올린 파일의 내용을 `put_lanes`개 스레드로 저장소에 넣고 매니페스트 항목을 채운다.
    /// 폴더 안에서 읽기 전에 사라진 파일은 뺀다. 다른 실패가 나면 남은 파일은 넣지 않고 걷는 순서로 첫 실패를 낸다
    fn put_pending(&mut self) -> Result<()> {
        let pending = std::mem::take(&mut self.pending);
        let dir = self.dir;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let failed = std::sync::atomic::AtomicBool::new(false);
        let mut puts: Vec<Option<Put>> = std::iter::repeat_with(|| None).take(pending.len()).collect();
        std::thread::scope(|scope| {
            let lanes: Vec<_> = (0..put_lanes().min(pending.len()))
                .map(|_| {
                    scope.spawn(|| {
                        let mut done = Vec::new();
                        // 파일 크기가 제각각이라 미리 나누지 않고 끝난 스레드가 다음 파일을 가져간다
                        while !failed.load(std::sync::atomic::Ordering::Relaxed) {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(p) = pending.get(i) else { break };
                            let put = match put_object(dir, &p.path) {
                                Ok(stored) => Put::Stored(stored),
                                Err(e) if vanished(&p.path) => Put::Gone(e),
                                Err(e) => {
                                    failed.store(true, std::sync::atomic::Ordering::Relaxed);
                                    Put::Failed(e)
                                }
                            };
                            done.push((i, put));
                        }
                        done
                    })
                })
                .collect();
            for lane in lanes {
                for (i, put) in lane.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)) {
                    puts[i] = Some(put);
                }
            }
        });
        let mut gone = std::collections::HashSet::new();
        // 내용이 같은 파일을 두 스레드가 동시에 넣으면 둘 다 새로 썼다고 한다: 한 번만 센다
        let mut fresh = std::collections::HashSet::new();
        // 가져간 파일은 앞에서부터 이어지므로, 넣지 않은 파일보다 앞에 그 까닭인 실패가 있다
        for (p, put) in pending.iter().zip(puts) {
            match put {
                Some(Put::Stored((hash, read, stored_size, written))) => {
                    if let Some(written) = written.filter(|w| fresh.insert(w.clone())) {
                        self.summary.stored += stored_size;
                        self.written.push(written);
                    }
                    self.summary.size += read;
                    let file = &mut self.manifest.files[p.file];
                    (file.hash, file.size, file.stored_size) = (hash, read, stored_size);
                }
                // 백업할 항목이 파일 하나면 그 파일 없이 만들지 않는다 (폴더를 걸을 때와 같다)
                Some(Put::Gone(e)) if self.manifest.files[p.file].rel.is_empty() => return Err(e),
                Some(Put::Gone(_)) => {
                    tracing::warn!("Leaving {} out of the backup: it was removed while the folder was being read", p.path.display());
                    gone.insert(p.file);
                }
                Some(Put::Failed(e)) => return Err(e),
                None => bail!("backup stopped before {} was read", p.path.display()),
            }
        }
        let mut i = 0;
        self.manifest.files.retain(|_| {
            i += 1;
            !gone.contains(&(i - 1))
        });
        Ok(())
    }

    fn add_dir(&mut self, dir: &Path, entry: &str, rel: &str) -> Result<()> {
        for item in fs::read_dir(dir)? {
            let item = item?;
            #[cfg(test)]
            if VANISH_WHEN_REACHED.with_borrow(|names| names.contains(&item.file_name())) {
                let path = item.path();
                if path.is_dir() { fs::remove_dir_all(&path)? } else { fs::remove_file(&path)? }
            }
            let name = item.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() { name } else { format!("{}/{}", rel, name) };
            let before = (self.manifest.files.len(), self.manifest.dirs.len(), self.manifest.links.len(), self.summary.size, self.pending.len());
            let Err(e) = self.add_child(&item, entry, &child) else { continue };
            // 켜진 서버는 걷는 사이에도 임시 파일을 지운다. 원본이 정말 사라졌을 때만 없던 것으로 본다
            if !vanished(&item.path()) {
                return Err(e);
            }
            tracing::warn!("Leaving {} out of the backup: it was removed while the folder was being read", item.path().display());
            // 사라진 폴더에서 이미 담은 것도 뺀다 (복원 때 빈 폴더·반쪽 폴더가 생기지 않게)
            self.manifest.files.truncate(before.0);
            self.manifest.dirs.truncate(before.1);
            self.manifest.links.truncate(before.2);
            self.summary.size = before.3;
            self.pending.truncate(before.4);
        }
        Ok(())
    }

    fn add_child(&mut self, item: &fs::DirEntry, entry: &str, child: &str) -> Result<()> {
        let kind = item.file_type()?;
        if kind.is_dir() {
            if self.own_dir.is_some() && fs::canonicalize(item.path()).ok() == self.own_dir {
                return Ok(());
            }
            self.manifest.dirs.push(StoredDir { entry: entry.to_string(), rel: child.to_string() });
            self.add_dir(&item.path(), entry, child)?;
        } else if kind.is_symlink() {
            let path = item.path();
            self.manifest.links.push(LinkEntry { target: fs::read_link(&path)?, dir: path.is_dir(), path });
        } else if kind.is_file() {
            if self.exclude.iter().any(|p| p.matches(&item.file_name().to_string_lossy())) {
                return Ok(());
            }
            self.add_file(&item.path(), entry, child)?;
        }
        Ok(())
    }
}

fn write_v2(dir: &Path, target: &Path, entries: &[(PathBuf, PathBuf)], exclude: &[glob::Pattern]) -> Result<()> {
    let started = now_ns();
    let mut w = V2Writer {
        dir,
        own_dir: fs::canonicalize(dir).ok(),
        known: known_files(dir),
        exclude,
        written: Vec::new(),
        pending: Vec::new(),
        manifest: ManifestV2 { version: 2, paths: Vec::new(), links: Vec::new(), files: Vec::new(), dirs: Vec::new(), started },
        summary: SummaryV2 { started, ..Default::default() },
    };
    for (i, (source, path)) in entries.iter().enumerate() {
        let entry = i.to_string();
        let is_file = source.is_file();
        let links_before = w.manifest.links.len();
        if is_file {
            w.add_file(source, &entry, "")?;
        } else {
            w.add_dir(source, &entry, "")?;
        }
        // 다른 자리에서 읽은 폴더 안의 링크는 복원 자리 아래로 옮겨 적는다
        if source != path {
            for link in &mut w.manifest.links[links_before..] {
                if let Ok(rel) = link.path.strip_prefix(source) {
                    link.path = path.join(rel);
                }
            }
        }
        let from = (source != path).then(|| source.clone());
        w.manifest.paths.push(ManifestEntry { entry, path: path.clone(), is_file, from });
    }
    w.put_pending()?;
    // 링크 대상이 다른 자리에서 읽은 어느 항목 안이면 그 항목의 복원 자리로 (스냅샷을 지워도 끊기지 않게)
    for link in &mut w.manifest.links {
        if let Some(t) = entries.iter().filter(|(s, p)| s != p).find_map(|(s, p)| link.target.strip_prefix(s).ok().map(|rel| p.join(rel))) {
            link.target = t;
        }
    }
    sync_all(&w.written)?;
    let mut zip = zip::ZipWriter::new(File::create(target)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
    zip.start_file(SUMMARY_V2, opts)?;
    serde_json::to_writer(&mut zip, &w.summary)?;
    zip.start_file(MANIFEST_V2, opts)?;
    serde_json::to_writer(&mut zip, &w.manifest)?;
    zip.finish()?.sync_all()?;
    Ok(())
}

/// 파일 내용의 해시·압축을 나눠 하는 스레드 수: 코어의 절반, 8개까지 (켜진 게임 서버의 CPU를 다 뺏지 않게)
fn put_lanes() -> usize {
    (std::thread::available_parallelism().map_or(2, |n| n.get()) / 2).clamp(1, 8)
}

/// 새로 쓴 내용 파일을 디스크에 내린다. Windows는 쓰기 권한 핸들이어야 내릴 수 있다. 파일마다 차례로 기다리면 작은 파일이 많은 서버의 첫 백업이 아주 느려서 몇 갈래로 나눠 한다
fn sync_all(files: &[PathBuf]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let lanes = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16);
    let chunk = files.len().div_ceil(lanes);
    std::thread::scope(|scope| {
        let handles: Vec<_> = files.chunks(chunk).map(|part| scope.spawn(move || part.iter().try_for_each(|f| fs::OpenOptions::new().write(true).open(f).and_then(|f| f.sync_all())))).collect();
        handles.into_iter().try_for_each(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("sync thread panicked"))))
    })?;
    Ok(())
}

/// 판 2 매니페스트. 판 1이면 `None`
fn read_v2(path: &Path) -> Result<Option<ManifestV2>> {
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let found = zip.by_name(MANIFEST_V2);
    match found {
        Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 폴더에 있는 백업 이름 꼴의 파일 (목록이나 항목을 하나라도 읽지 못하면 오류). 그 이름의 폴더는 백업이 아니다
fn backup_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Ok(name) = entry.file_name().into_string() {
            if BackupKind::from_name(&name).is_some() && !entry.path().is_dir() {
                names.push(name);
            }
        }
    }
    names.sort();
    Ok(names)
}

/// 어느 백업도 쓰지 않는 내용과 끝나지 않은 임시 파일을 치운다. 호출자가 `dir_lock`을 쥐고 있어야 한다.
/// 백업 하나라도 읽지 못하면 무엇을 쓰는지 모르니 아무것도 지우지 않는다
fn collect_garbage(dir: &Path) {
    let objects = dir.join(OBJECTS);
    if !objects.is_dir() {
        return;
    }
    // 목록이 아니라 폴더의 백업 이름을 모두 본다: 목록에서 빠진(열지 못한) 백업의 내용도 지우지 않게
    let names = match backup_names(dir) {
        Ok(names) => names,
        Err(e) => {
            tracing::warn!("Not clearing unused backup content: could not list {}: {}", dir.display(), e);
            return;
        }
    };
    // 폴더마다 하나씩 도므로(`dir_lock`) 기록을 꺼내 쓰고 되돌려 둔다: 다른 폴더의 정리를 기다리게 하지 않는다
    let mut content = USED_CONTENT.lock().unwrap_or_else(|e| e.into_inner()).remove(dir).unwrap_or_default();
    let used = content.used_by(dir, &names);
    if let Some(used) = &used {
        sweep_objects(&objects, &mut content, used);
    }
    USED_CONTENT.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_path_buf(), content);
}

/// 백업 zip이 쓰는 내용 (백업 폴더마다). zip의 크기·수정 시각이 그대로면 매니페스트를 다시 읽지 않는다:
/// 정리할 때마다 모든 백업의 매니페스트(파일 수만큼의 JSON)를 읽으면 파일이 많은 서버는 백업마다 그만큼 느려진다.
/// 해시는 폴더마다 한 번만 두고 백업은 그 번호만 든다 (백업 수십 개가 같은 파일 십만 개를 가리켜도 수십 MB를 넘지 않게)
#[derive(Default)]
struct UsedContent {
    ids: std::collections::HashMap<[u8; 32], u32>,
    next: u32,
    /// 백업 이름 → (zip 크기, 수정 시각, 쓰는 내용의 번호)
    backups: std::collections::HashMap<String, (u64, std::time::SystemTime, Vec<u32>)>,
}

static USED_CONTENT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, UsedContent>>> = std::sync::LazyLock::new(Default::default);

fn hash_bytes(hash: &str) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    (is_hash(hash) && hex::decode_to_slice(hash, &mut out).is_ok()).then_some(out)
}

impl UsedContent {
    /// `names`의 백업이 쓰는 내용 번호마다 true. 백업 하나라도 읽지 못하면 `None`
    fn used_by(&mut self, dir: &Path, names: &[String]) -> Option<Vec<bool>> {
        self.backups.retain(|name, _| names.contains(name));
        for name in names {
            let path = dir.join(name);
            // 읽기 전의 크기·시각을 적는다: 읽는 사이 바뀐 파일은 다음에 다시 읽게
            let stamp = object_stamp(&path);
            if stamp.is_some_and(|(len, modified)| self.backups.get(name).is_some_and(|(l, m, _)| (*l, *m) == (len, modified))) {
                continue;
            }
            self.backups.remove(name);
            let ids = match read_v2(&path) {
                Ok(Some(m)) => m.files.iter().filter_map(|f| hash_bytes(&f.hash)).map(|hash| self.id(hash)).collect(),
                Ok(None) => Vec::new(),
                Err(e) => {
                    tracing::warn!("Not clearing unused backup content: could not read {}: {}", name, e);
                    return None;
                }
            };
            if let Some((len, modified)) = stamp {
                self.backups.insert(name.clone(), (len, modified, ids));
            } else {
                // 크기·시각을 모르면 다음에도 읽는다. 이번 정리에는 넣는다
                self.backups.insert(name.clone(), (u64::MAX, std::time::UNIX_EPOCH, ids));
            }
        }
        let mut used = vec![false; self.next as usize];
        for id in self.backups.values().flat_map(|(_, _, ids)| ids) {
            used[*id as usize] = true;
        }
        Some(used)
    }

    fn id(&mut self, hash: [u8; 32]) -> u32 {
        *self.ids.entry(hash).or_insert_with(|| {
            self.next += 1;
            self.next - 1
        })
    }
}

fn sweep_objects(objects: &Path, content: &mut UsedContent, used: &[bool]) {
    for shard in fs::read_dir(objects).into_iter().flatten().flatten() {
        let path = shard.path();
        let name = shard.file_name().to_string_lossy().into_owned();
        if name.starts_with(".tmp-") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        for object in fs::read_dir(&path).into_iter().flatten().flatten() {
            let hash = object.file_name().to_string_lossy().into_owned();
            let known = hash_bytes(&hash);
            if !known.and_then(|h| content.ids.get(&h)).is_some_and(|id| used[*id as usize]) {
                if let Err(e) = fs::remove_file(object.path()) {
                    tracing::warn!("Could not remove unused backup content {}: {}", object.path().display(), e);
                }
                if let Some(h) = known {
                    content.ids.remove(&h);
                }
            }
        }
        let _ = fs::remove_dir(&path); // 비었을 때만 지워진다
    }
}

/// 판 1 백업 쓰기 (0.1.8까지의 모양. 시험이 옛 백업을 만드는 데 쓴다)
#[cfg(test)]
fn write_zip(target: &Path, paths: &[PathBuf]) -> Result<()> {
    let mut zip = zip::ZipWriter::new(File::create(target)?);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let mut manifest = Manifest { version: 1, paths: Vec::new(), links: Vec::new() };
    for (i, path) in paths.iter().enumerate() {
        let entry = i.to_string();
        let is_file = path.is_file();
        if is_file {
            zip.start_file(&entry, opts)?;
            io::copy(&mut File::open(path)?, &mut zip)?;
        } else {
            zip.add_directory(format!("{}/", entry), opts)?;
            add_dir(&mut zip, path, &entry, opts, &mut manifest.links)?;
        }
        manifest.paths.push(ManifestEntry { entry, path: path.clone(), is_file, from: None });
    }
    zip.start_file(MANIFEST, opts)?;
    serde_json::to_writer_pretty(&mut zip, &manifest)?;
    zip.finish()?.sync_all()?;
    Ok(())
}

#[cfg(test)]
fn add_dir(zip: &mut zip::ZipWriter<File>, dir: &Path, prefix: &str, opts: zip::write::SimpleFileOptions, links: &mut Vec<LinkEntry>) -> Result<()> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = format!("{}/{}", prefix, item.file_name().to_string_lossy());
        let kind = item.file_type()?;
        if kind.is_dir() {
            zip.add_directory(format!("{}/", name), opts)?;
            add_dir(zip, &item.path(), &name, opts, links)?;
        } else if kind.is_symlink() {
            let path = item.path();
            links.push(LinkEntry { target: fs::read_link(&path)?, dir: path.is_dir(), path });
        } else if kind.is_file() {
            zip.start_file(&name, opts)?;
            // 서버가 쓰는 중이라 잠긴 파일(Windows)은 건너뛰지 않고 실패로 알린다: 반쪽 백업을 믿지 않게
            io::copy(&mut File::open(item.path()).with_context(|| format!("read {}", item.path().display()))?, zip)?;
        }
    }
    Ok(())
}

fn info(path: &Path) -> Option<BackupInfo> {
    info_checked(path).ok().flatten()
}

/// `info`와 같지만 파일의 메타데이터를 읽지 못한 것(권한·입출력 오류)을 오류로 돌려준다. 이름이 맞지 않거나 그사이 지워진 항목은 `Ok(None)`
fn info_checked(path: &Path) -> io::Result<Option<BackupInfo>> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { return Ok(None) };
    let Some(kind) = BackupKind::from_name(&name) else { return Ok(None) };
    let meta = match fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(None),
        // 대상이 없는 링크: 정리를 멈추니 열 수 없는 백업으로 보인다
        Err(first) => match fs::symlink_metadata(path) {
            Ok(_) => {
                let made = name_time_ns(&name).unwrap_or(0);
                return Ok(Some(BackupInfo { name, kind, created: made / 1_000_000_000, size: 0, stored: 0, readable: false, imported_from: None, made }));
            }
            // 그사이 지워졌다
            Err(e) if e.kind() == io::ErrorKind::NotFound && first.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        },
    };
    let modified = mtime_ns(&meta);
    // 판 2는 요약을 읽는다. 판 1(요약 없음)이나 읽지 못하면 zip 크기.
    // 열리고 매니페스트가 있어야 읽을 수 있다 (매니페스트 내용까지 읽지는 않는다: 목록마다 모두 풀면 느리다)
    let zip = File::open(path).ok().and_then(|f| zip::ZipArchive::new(f).ok());
    let readable = zip.as_ref().is_some_and(|z| z.file_names().flatten().any(|n| n == MANIFEST_V2 || n == MANIFEST));
    let summary = zip.and_then(|mut zip| zip.by_name(SUMMARY_V2).ok().and_then(|f| serde_json::from_reader::<_, SummaryV2>(f).ok()));
    // 판 1은 0.1.8까지 만든 것이다: 수정 시각이 새로 찍힌 사본(옮겼다 되돌린 것)도 이름의 시각보다 새것으로 보지 않는다
    let v1_made = name_time_ns(&name).map_or(modified, |named| named.min(modified));
    let imported_from = summary.as_ref().and_then(|s| s.from_server.clone());
    let (size, stored, made) = summary.map_or((meta.len(), meta.len(), v1_made), |s| (s.size, s.stored, if s.started > 0 { s.started } else { modified }));
    Ok(Some(BackupInfo { name, kind, created: made / 1_000_000_000, size, stored, readable, imported_from, made }))
}

/// 이름 앞의 지역 시각(`YYYYMMDD-HHMMSS`)을 유닉스 나노초로
fn name_time_ns(name: &str) -> Option<u64> {
    let wall = jiff::civil::DateTime::strptime("%Y%m%d-%H%M%S", name.get(..15)?).ok()?;
    let at = timestamp::first_instant(&timestamp::local_zone(), wall)?;
    let nanos = i64::try_from(at.as_nanosecond()).ok()?;
    u64::try_from(nanos).ok()
}

/// 복원 전 안전 백업을 서버를 켠 뒤 이만큼 지나면 치운다 (복원 뒤 접속해 확인할 시간)
pub const RESTORE_SAFETY_GRACE_SECS: u64 = 15 * 60;

/// 지금 돌고 있는 서버(`started_at`에 켬, 유닉스 초)가 `RESTORE_SAFETY_GRACE_SECS` 넘게 돌았으면,
/// 그 전에 만든 복원 전 백업의 이름. 아직 켜지 않은 서버의 복원 전 백업은 대상이 아니다 (호출자가 돌고 있을 때만 부른다)
pub fn expired_restore_safeties(list: &[BackupInfo], started_at: u64, now: u64) -> Vec<String> {
    if now < started_at.saturating_add(RESTORE_SAFETY_GRACE_SECS) {
        return Vec::new();
    }
    list.iter()
        // 켠 시각은 초 단위라 그 초가 끝나기 전에 만든 백업까지 켜기 전의 것으로 본다 (복원은 서버가 꺼진 동안만 한다)
        .filter(|b| b.kind == BackupKind::PreRestore && b.made < started_at.saturating_add(1).saturating_mul(1_000_000_000))
        .map(|b| b.name.clone())
        .collect()
}

/// 새것부터
pub fn list(dir: &Path) -> Vec<BackupInfo> {
    list_checked(dir).unwrap_or_default()
}

/// `list`와 같지만 폴더를 읽지 못한 것(권한·입출력 오류)을 빈 목록과 구별한다. 폴더가 아직 없으면 빈 목록이다
pub fn list_checked(dir: &Path) -> io::Result<Vec<BackupInfo>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    // 항목 하나를 읽지 못한 것도 오류다: 일부만 담은 목록을 전체로 보면 빠진 백업을 다시 살피지 않는다
    let mut out: Vec<BackupInfo> = Vec::new();
    for entry in entries {
        out.extend(info_checked(&entry?.path())?);
    }
    out.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| b.name.cmp(&a.name)));
    Ok(out)
}

/// API로 받은 백업 이름이 잘못됐거나(`Invalid`) 그 백업이 없다(`Missing`). 호출자는 400·404로 알린다
#[derive(Debug)]
pub enum BadName {
    Invalid(String),
    Missing(String),
}

impl std::fmt::Display for BadName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BadName::Invalid(name) => write!(f, "invalid backup name: {}", name),
            BadName::Missing(name) => write!(f, "backup not found: {}", name),
        }
    }
}

impl std::error::Error for BadName {}

/// API로 받은 이름이 백업 폴더 안의 백업 파일만 가리키게
fn checked(dir: &Path, name: &str) -> Result<PathBuf> {
    if name.contains(['/', '\\']) || name.starts_with('.') || BackupKind::from_name(name).is_none() {
        return Err(BadName::Invalid(name.to_string()).into());
    }
    let path = dir.join(name);
    // 대상이 없는 링크도 목록에 보이므로 받는다 (지우면 링크만 지운다)
    if !path.is_file() && !path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(BadName::Missing(name.to_string()).into());
    }
    Ok(path)
}

pub fn delete(dir: &Path, name: &str) -> Result<()> {
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    fs::remove_file(checked(dir, name)?)?;
    collect_garbage(dir);
    Ok(())
}

/// 자동 백업(수동 제외)을 새것 `keep`개만 남긴다. `protect`는 넘쳐도 지우지 않는다 (방금 만든 백업, 복원 중인 백업). 지운 이름을 돌려준다
pub fn prune(dir: &Path, keep: usize, protect: &[&str]) -> Vec<String> {
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    // 종류마다 따로 센다: 업데이트 전·복원 전 안전 백업이 예약 백업을 밀어내지 않게
    let mut seen: std::collections::HashMap<BackupKind, usize> = std::collections::HashMap::new();
    // 목록을 읽지 못하면 아무것도 지우지 않고 알린다 (일부만 본 목록으로 정리하면 보호할 것을 잘못 셀 수 있다)
    let listed = match list_checked(dir) {
        Ok(listed) => listed,
        Err(e) => {
            tracing::warn!("Not pruning backups: could not list {}: {}", dir.display(), e);
            return Vec::new();
        }
    };
    let removed: Vec<String> = listed
        .into_iter()
        .filter(|b| !matches!(b.kind, BackupKind::Manual | BackupKind::Snapshot | BackupKind::Imported))
        .filter(|b| {
            let n = seen.entry(b.kind).or_default();
            *n += 1;
            *n > keep
        })
        .filter(|b| !protect.contains(&b.name.as_str()))
        .filter(|b| match fs::remove_file(dir.join(&b.name)) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("Could not remove old backup {}: {}", b.name, e);
                false
            }
        })
        .map(|b| b.name)
        .collect();
    if !removed.is_empty() {
        collect_garbage(dir);
    }
    removed
}

/// 백업이 돌려놓을 경로 (백업할 때의 절대 경로)
pub fn backed_up_paths(dir: &Path, name: &str) -> Result<Vec<PathBuf>> {
    Ok(open(dir, name)?.paths().iter().map(|e| e.path.clone()).collect())
}

/// 읽은 백업 (두 판)
enum Opened {
    V1(zip::ZipArchive<File>, Manifest),
    V2(ManifestV2),
}

impl Opened {
    fn paths(&self) -> &[ManifestEntry] {
        match self {
            Opened::V1(_, m) => &m.paths,
            Opened::V2(m) => &m.paths,
        }
    }

    fn links(&self) -> &[LinkEntry] {
        match self {
            Opened::V1(_, m) => &m.links,
            Opened::V2(m) => &m.links,
        }
    }
}

fn open(dir: &Path, name: &str) -> Result<Opened> {
    let path = checked(dir, name)?;
    if let Some(m) = read_v2(&path)? {
        return Ok(Opened::V2(m));
    }
    let mut zip = zip::ZipArchive::new(File::open(&path)?)?;
    let manifest: Manifest = serde_json::from_reader(zip.by_name(MANIFEST).context("not a saba-chan backup")?)?;
    Ok(Opened::V1(zip, manifest))
}

/// 복원 결과
#[derive(Debug)]
pub struct Restored {
    /// 돌려놓은 경로
    pub paths: Vec<PathBuf>,
    /// 되살리지 못한 링크 수 (Windows 권한 등). 나머지 복원은 끝났다
    pub links_missed: usize,
}

/// 백업을 원래 자리로 돌려놓는다. 서버는 꺼져 있어야 한다 (호출자가 확인).
/// 경로마다 기존 것을 옆으로 치워 두고 풀어 넣는다. 치워 둔 것은 모두 성공한 뒤에 지우고,
/// 도중에 실패하면 이미 풀어 넣은 경로까지 거꾸로 모두 되돌린다
/// `moved`: 백업 뒤에 서버 폴더를 옮겼으면 옛 폴더 안의 경로를 지금 폴더로 바꿔 돌려놓는다
pub fn restore(dir: &Path, name: &str, moved: Option<&Moved>) -> Result<Restored> {
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut opened = open(dir, name)?;
    let mut entries: Vec<ManifestEntry> = opened.paths().to_vec();
    let mut links: Vec<LinkEntry> = opened.links().to_vec();
    if let Some(moved) = moved {
        for entry in &mut entries {
            entry.path = moved.place(&entry.path)?;
        }
        for link in &mut links {
            (link.path, link.target) = (moved.place(&link.path)?, moved.place(&link.target)?);
        }
    }
    // (경로, 기존 것을 치워 둔 곳). 실패하면 이 목록을 거꾸로 되돌린다
    let mut touched: Vec<(&Path, Option<PathBuf>)> = Vec::new();
    let mut failed = None;
    let mut links_missed = 0;
    for entry in &entries {
        let aside = entry.path.exists().then(|| free_aside_path(&entry.path));
        if let Some(aside) = &aside {
            if let Err(e) = fs::rename(&entry.path, aside) {
                failed = Some(anyhow::Error::from(e).context(format!("move aside {}", entry.path.display())));
                break;
            }
        }
        touched.push((&entry.path, aside));
        let extracted = match &mut opened {
            Opened::V1(zip, _) => extract_entry(zip, entry),
            Opened::V2(m) => extract_v2(dir, m, entry),
        };
        if let Err(e) = extracted {
            failed = Some(e.context(format!("restore {}", entry.path.display())));
            break;
        }
    }
    if let Some(e) = failed {
        // 되돌리지 못한 경로는 오류에 붙인다 (원래 내용은 `.saba-restore-old`와 복원 전 안전 백업에 남아 있다)
        let mut stuck = Vec::new();
        for (path, aside) in touched.into_iter().rev() {
            remove_any(path);
            if let Some(aside) = aside {
                if let Err(r) = fs::rename(&aside, path) {
                    tracing::warn!("Could not put {} back after a failed restore: {}", path.display(), r);
                    stuck.push(aside.display().to_string());
                }
            }
        }
        if !stuck.is_empty() {
            return Err(e.context(format!("could not undo the restore; the original files are kept at {}", stuck.join(", "))));
        }
        return Err(e);
    }
    // 아카이브의 파일을 모두 쓴 뒤 링크를 만든다. 앞선 링크가 다음 파일의 출력 경로를 바꾸지 못한다.
    for link in links.iter().filter(|l| touched.iter().any(|(path, _)| {
        let root = PathBuf::from(path);
        !root.is_file() && crate::module_paths::is_inside(&l.path, std::slice::from_ref(&root))
    })) {
        if let Err(e) = make_link(link) {
            tracing::warn!("Could not restore link {} -> {}: {}", link.path.display(), link.target.display(), e);
            links_missed += 1;
        }
    }
    for (_, aside) in &touched {
        if let Some(aside) = aside {
            remove_any(aside);
        }
    }
    LAST_RESTORED.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_path_buf(), name.to_string());
    Ok(Restored { paths: touched.into_iter().map(|(p, _)| p.to_path_buf()).collect(), links_missed })
}

fn aside_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".saba-restore-old");
    path.with_file_name(name)
}

/// 치워 둘 자리. 지난 복원이 남긴 것(지우지 못했거나 되돌리지 못한 원본)은 건드리지 않고 다음 번호를 쓴다
fn free_aside_path(path: &Path) -> PathBuf {
    let base = aside_path(path);
    (1..)
        .map(|n| if n == 1 { base.clone() } else { PathBuf::from(format!("{}.{}", base.display(), n)) })
        .find(|p| !p.exists() && p.symlink_metadata().is_err())
        .expect("a free name")
}

fn make_link(link: &LinkEntry) -> io::Result<()> {
    if link.path.symlink_metadata().is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "something is already there"));
    }
    if let Some(parent) = link.path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    return std::os::unix::fs::symlink(&link.target, &link.path);
    #[cfg(windows)]
    return if link.dir {
        std::os::windows::fs::symlink_dir(&link.target, &link.path)
    } else {
        std::os::windows::fs::symlink_file(&link.target, &link.path)
    };
    #[cfg(not(any(unix, windows)))]
    Err(io::Error::new(io::ErrorKind::Unsupported, "links are not supported here"))
}

fn remove_any(path: &Path) {
    let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
}

/// 저장소의 내용 하나를 `out`에 쓴다. 해시·크기가 맞지 않으면(망가진 내용) 실패한다
fn write_object(dir: &Path, file: &StoredFile, out: &Path) -> Result<()> {
    let mut dst = File::create(out)?;
    copy_object(dir, file, &mut dst)?;
    // 백업할 때의 수정 시각·권한으로 (되돌리지 못해도 내용은 복원된 것이다)
    #[cfg(unix)]
    if let Some(mode) = file.mode {
        let _ = dst.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode));
    }
    let _ = dst.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(file.mtime));
    Ok(())
}

/// 저장소의 내용 하나를 풀어 `dst`에 쓴다. 해시·크기가 맞지 않으면(망가진 내용) 실패한다
fn copy_object(dir: &Path, file: &StoredFile, dst: &mut impl io::Write) -> Result<()> {
    let object = object_path(dir, &file.hash)?;
    let mut src = Hashing::new(flate2::read::DeflateDecoder::new(File::open(&object).context("backup content is missing")?));
    if let Err(e) = src.copy_to(dst) {
        return Err(if src.read_failed { anyhow::Error::new(e).context("backup content is damaged") } else { e.into() });
    }
    if src.finish() != (file.hash.clone(), file.size) {
        bail!("backup content is damaged");
    }
    Ok(())
}

fn extract_v2(dir: &Path, m: &ManifestV2, entry: &ManifestEntry) -> Result<()> {
    let files = m.files.iter().filter(|f| f.entry == entry.entry);
    if entry.is_file {
        let file = m.files.iter().find(|f| f.entry == entry.entry && f.rel.is_empty()).context("backup content is missing")?;
        if let Some(parent) = entry.path.parent() {
            fs::create_dir_all(parent)?;
        }
        return write_object(dir, file, &entry.path);
    }
    fs::create_dir_all(&entry.path)?;
    for d in m.dirs.iter().filter(|d| d.entry == entry.entry) {
        fs::create_dir_all(inner_path(&entry.path, &d.rel)?)?;
    }
    for file in files {
        let out = inner_path(&entry.path, &file.rel)?;
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        write_object(dir, file, &out)?;
    }
    Ok(())
}

fn extract_entry(zip: &mut zip::ZipArchive<File>, entry: &ManifestEntry) -> Result<()> {
    if entry.is_file {
        if let Some(parent) = entry.path.parent() {
            fs::create_dir_all(parent)?;
        }
        io::copy(&mut zip.by_name(&entry.entry)?, &mut File::create(&entry.path)?)?;
        return Ok(());
    }
    fs::create_dir_all(&entry.path)?;
    let prefix = PathBuf::from(&entry.entry);
    for i in 0..zip.len() {
        let mut file = zip.by_index(i)?;
        // enclosed_name: `..`나 절대 경로로 폴더 밖에 쓰는 항목을 막는다
        let Some(rel) = file.enclosed_name().and_then(|p| p.strip_prefix(&prefix).ok().map(Path::to_path_buf)) else {
            continue;
        };
        let out = entry.path.join(rel);
        if file.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            io::copy(&mut file, &mut File::create(&out)?)?;
        }
    }
    Ok(())
}

// ── 내보내기·가져오기 ──────────────────────────────────────

/// 내보낸 zip 안의 목록 파일과 그 판 번호. 파일 내용은 `files/<항목 번호>/<상대 경로>`에 그대로 담는다
const EXPORTED: &str = "saba-backup-export.json";
const EXPORT_FORMAT: u32 = 1;

/// 백업을 만든 서버 (내보낸 zip에 적는다)
pub struct Origin {
    pub server: String,
    pub module: String,
}

/// 경로를 옮겨 적는 기준: 서버 폴더와 인스턴스 폴더. 내보낼 때는 그 안의 경로를 상대 경로로 적고, 가져올 때는 받는 서버의 폴더에 맞춘다
pub struct Bases<'a> {
    pub server: &'a Path,
    pub instance: &'a Path,
}

/// 백업 뒤에 옮긴 서버 폴더: 백업에 적힌 옛 서버 폴더(`from`) 안의 경로를 지금 서버 폴더(`to`) 안으로 바꾼다
#[derive(Clone)]
pub struct Moved {
    pub from: PathBuf,
    pub to: PathBuf,
    pub instance: PathBuf,
}

impl Moved {
    pub fn place(&self, path: &Path) -> Result<PathBuf> {
        Portable::of(path, &Bases { server: &self.from, instance: &self.instance }).at(&Bases { server: &self.to, instance: &self.instance })
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Base {
    Server,
    Instance,
    /// 두 폴더 밖 (또는 상대 링크 대상). 적힌 그대로 쓴다
    Elsewhere,
}

#[derive(Serialize, Deserialize, Clone)]
struct Portable {
    base: Base,
    /// `/`로 이은 상대 경로. `Elsewhere`면 원래 경로 그대로
    rel: String,
}

impl Portable {
    fn of(path: &Path, bases: &Bases) -> Self {
        for (base, root) in [(Base::Server, bases.server), (Base::Instance, bases.instance)] {
            if let Ok(rel) = path.strip_prefix(root) {
                let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                return Self { base, rel: parts.join("/") };
            }
        }
        Self { base: Base::Elsewhere, rel: path.to_string_lossy().into_owned() }
    }

    fn at(&self, bases: &Bases) -> Result<PathBuf> {
        let root = match self.base {
            Base::Server => bases.server,
            Base::Instance => bases.instance,
            Base::Elsewhere => return Ok(PathBuf::from(&self.rel)),
        };
        if self.rel.is_empty() { Ok(root.to_path_buf()) } else { inner_path(root, &self.rel) }
    }
}

#[derive(Serialize, Deserialize)]
struct ExportedEntry {
    entry: String,
    at: Portable,
    is_file: bool,
}

#[derive(Serialize, Deserialize)]
struct ExportedLink {
    path: Portable,
    target: Portable,
    dir: bool,
}

#[derive(Serialize, Deserialize)]
struct Exported {
    format: u32,
    server: String,
    module: String,
    started: u64,
    size: u64,
    paths: Vec<ExportedEntry>,
    #[serde(default)]
    links: Vec<ExportedLink>,
    files: Vec<StoredFile>,
    #[serde(default)]
    dirs: Vec<StoredDir>,
}

impl Exported {
    /// 파일 하나가 zip 안에 놓인 이름
    fn member(&self, file: &StoredFile) -> Result<String, BadExport> {
        let entry = self.paths.iter().find(|p| p.entry == file.entry).ok_or(BadExport::Damaged)?;
        if !entry.entry.bytes().all(|b| b.is_ascii_digit()) || entry.is_file != file.rel.is_empty() {
            return Err(BadExport::Damaged);
        }
        if entry.is_file {
            // 파일 항목은 그 파일 이름으로 (zip을 열어 봤을 때 알아볼 수 있게)
            let name = entry.at.rel.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or("file");
            return Ok(format!("files/{}/{}", entry.entry, name));
        }
        inner_path(Path::new(""), &file.rel).map_err(|_| BadExport::Damaged)?;
        Ok(format!("files/{}/{}", entry.entry, file.rel))
    }
}

/// 가져오려는 파일이 내보낸 사바쨩 백업이 아니거나(`NotBackup`), 내용이 목록과 다르다(`Damaged`).
/// 판 1 백업은 내보낼 수 없다(`OldFormat`)
#[derive(Debug)]
pub enum BadExport {
    NotBackup,
    Damaged,
    OldFormat,
}

impl std::fmt::Display for BadExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BadExport::NotBackup => "this file is not an exported saba-chan backup",
            BadExport::Damaged => "this exported backup is damaged: its content does not match its file list",
            BadExport::OldFormat => "this backup was made by an old version and cannot be exported",
        })
    }
}

impl std::error::Error for BadExport {}

/// 내보낸 zip이 말하는 것 (가져오기 전에 보인다)
#[derive(Debug, Serialize)]
pub struct ExportInfo {
    pub server: String,
    pub module: String,
    /// 유닉스 시각 (초)
    pub created: u64,
    pub size: u64,
}

/// 백업 하나를 `dest`의 zip 하나로 쓴다 (목록과 파일 내용 전부). 쓴 zip의 크기를 돌려준다
pub fn export(dir: &Path, name: &str, dest: &Path, origin: &Origin, bases: &Bases) -> Result<u64> {
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let m = read_v2(&checked(dir, name)?)?.ok_or(BadExport::OldFormat)?;
    let listed = Exported {
        format: EXPORT_FORMAT,
        server: origin.server.clone(),
        module: origin.module.clone(),
        started: m.started,
        size: m.files.iter().map(|f| f.size).sum(),
        paths: m.paths.iter().map(|p| ExportedEntry { entry: p.entry.clone(), at: Portable::of(&p.path, bases), is_file: p.is_file }).collect(),
        links: m.links.iter().map(|l| ExportedLink { path: Portable::of(&l.path, bases), target: Portable::of(&l.target, bases), dir: l.dir }).collect(),
        files: m.files,
        dirs: m.dirs,
    };
    let mut partial = dest.as_os_str().to_os_string();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let written = (|| -> Result<()> {
        let mut zip = zip::ZipWriter::new(File::create(&partial).with_context(|| format!("write {}", dest.display()))?);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
        zip.start_file(EXPORTED, opts)?;
        serde_json::to_writer(&mut zip, &listed)?;
        for file in &listed.files {
            zip.start_file(listed.member(file)?, opts)?;
            copy_object(dir, file, &mut zip)?;
        }
        zip.finish()?.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written.and_then(|_| Ok(fs::rename(&partial, dest)?)) {
        let _ = fs::remove_file(&partial);
        return Err(e);
    }
    Ok(fs::metadata(dest)?.len())
}

/// 내보낸 zip을 열어 목록을 읽고, 목록의 파일이 모두 적힌 크기로 들어 있는지 본다
fn open_export(source: &Path) -> Result<(zip::ZipArchive<File>, Exported)> {
    let file = File::open(source).with_context(|| format!("read {}", source.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| BadExport::NotBackup)?;
    let listed: Exported = match zip.by_name(EXPORTED) {
        Ok(f) => serde_json::from_reader(f).map_err(|_| BadExport::NotBackup)?,
        Err(_) => return Err(BadExport::NotBackup.into()),
    };
    if listed.format != EXPORT_FORMAT {
        return Err(BadExport::NotBackup.into());
    }
    for file in &listed.files {
        let member = listed.member(file)?;
        if !is_hash(&file.hash) || zip.by_name(&member).map(|f| f.size()).ok() != Some(file.size) {
            return Err(BadExport::Damaged.into());
        }
    }
    Ok((zip, listed))
}

/// 가져오기 전에: 내보낸 사바쨩 백업인지 보고 누가 언제 만들었는지 돌려준다 (내용의 해시까지는 읽지 않는다)
pub fn inspect_export(source: &Path) -> Result<ExportInfo> {
    let (_, listed) = open_export(source)?;
    Ok(ExportInfo { server: listed.server, module: listed.module, created: listed.started / 1_000_000_000, size: listed.size })
}

/// 내보낸 zip을 이 백업 폴더에 넣어 목록에 올린다. 경로는 `bases`(받는 서버의 폴더)에 맞춰 적는다.
/// 파일마다 풀어 본 해시가 목록과 같아야 한다. 하나라도 다르면 아무것도 남기지 않는다
pub fn import(dir: &Path, source: &Path, bases: &Bases) -> Result<BackupInfo> {
    let (mut zip, listed) = open_export(source)?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    saba_atomic_file::restrict_to_user(dir).with_context(|| format!("restrict {}", dir.display()))?;
    let lock = dir_lock(dir);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    clear_stale_partials(dir);
    let stamp = timestamp::local_now().strftime("%Y%m%d-%H%M%S-%3f").to_string();
    let name = unique_name(dir, &stamp, BackupKind::Imported);
    let partial = dir.join(format!("{}.partial", name));
    let written = (|| -> Result<()> {
        let mut summary = SummaryV2 { size: listed.size, stored: 0, started: listed.started, from_server: Some(listed.server.clone()) };
        let mut fresh = Vec::new();
        let mut files = Vec::with_capacity(listed.files.len());
        for file in &listed.files {
            let member = zip.by_name(&listed.member(file)?).map_err(|_| BadExport::Damaged)?;
            // zip을 풀다 난 오류(CRC가 다르다, 압축이 깨졌다)도 내용이 목록과 다른 것이다
            let (hash, read, stored_size, written) = put_stream(dir, member, |_| BadExport::Damaged.into())?;
            if let Some(written) = written {
                summary.stored += stored_size;
                fresh.push(written);
            }
            if (hash.as_str(), read) != (file.hash.as_str(), file.size) {
                return Err(BadExport::Damaged.into());
            }
            files.push(StoredFile { stored_size, ..file.clone() });
        }
        sync_all(&fresh)?;
        let paths = listed.paths.iter().map(|p| {
            // 내용은 zip에서 읽었다: 그 크기·시각은 받는 자리 파일의 재사용 기록이 아니다
            Ok(ManifestEntry { entry: p.entry.clone(), path: p.at.at(bases)?, is_file: p.is_file, from: Some(source.to_path_buf()) })
        });
        let links = listed.links.iter().map(|l| Ok(LinkEntry { path: l.path.at(bases)?, target: l.target.at(bases)?, dir: l.dir }));
        let manifest = ManifestV2 {
            version: 2,
            paths: paths.collect::<Result<_>>().map_err(|_| BadExport::Damaged)?,
            links: links.collect::<Result<_>>().map_err(|_| BadExport::Damaged)?,
            files,
            dirs: listed.dirs.clone(),
            started: listed.started,
        };
        let mut out = zip::ZipWriter::new(File::create(&partial)?);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).large_file(true);
        out.start_file(SUMMARY_V2, opts)?;
        serde_json::to_writer(&mut out, &summary)?;
        out.start_file(MANIFEST_V2, opts)?;
        serde_json::to_writer(&mut out, &manifest)?;
        out.finish()?.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&partial);
        // 이번에 넣은 내용은 어느 백업도 쓰지 않는다
        collect_garbage(dir);
        return Err(e);
    }
    let final_path = dir.join(&name);
    fs::rename(&partial, &final_path)?;
    info(&final_path).context("read imported backup")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_paths_restore_rejects_an_intermediate_link_even_to_an_allowed_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("server");
        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        let link = root.join("linked");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&real).output().unwrap().status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(crate::module_paths::is_inside(&root.join("new/deleted/world"), std::slice::from_ref(&root)));
        assert!(!crate::module_paths::is_inside(&link.join("deleted/world"), &[root]));
    }

    /// 0.1.8까지 만든 모양(판 1)의 백업
    fn v1_backup(dir: &Path, paths: &[PathBuf]) -> BackupInfo {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("20100101-000000-000-manual.zip");
        write_zip(&path, paths).unwrap();
        info(&path).unwrap()
    }

    fn objects(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = fs::read_dir(dir.join(OBJECTS)).into_iter().flatten().flatten().flat_map(|s| fs::read_dir(s.path()).into_iter().flatten().flatten()).map(|o| o.file_name().to_string_lossy().into_owned()).collect();
        out.sort();
        out
    }

    fn backed_up_files(dir: &Path, name: &str) -> Vec<String> {
        read_v2(&dir.join(name)).unwrap().unwrap().files.into_iter().map(|f| f.rel).collect()
    }

    fn world(root: &Path) -> PathBuf {
        let w = root.join("world");
        fs::create_dir_all(w.join("region")).unwrap();
        fs::write(w.join("level.dat"), b"level").unwrap();
        fs::write(w.join("region/r.0.0.mca"), b"chunks").unwrap();
        w
    }

    /// 켜진 서버는 백업이 폴더를 걷는 동안에도 임시 파일(SQLite journal 등)을 지운다.
    /// 목록에는 있었지만 읽기 전에 사라진 파일·폴더는 건너뛰고, 남은 것으로 백업을 만든다
    #[test]
    fn files_that_vanish_while_the_folder_is_walked_are_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        fs::write(w.join("players.db-journal"), b"journal").unwrap();
        fs::create_dir_all(w.join("tmp-chunks")).unwrap();
        fs::write(w.join("tmp-chunks/c.tmp"), b"chunk").unwrap();
        fs::write(w.join("region/r.0.0.tmp"), b"half a chunk").unwrap();
        VANISH_WHEN_REACHED.with_borrow_mut(|names| *names = vec!["players.db-journal".into(), "tmp-chunks".into()]);
        VANISH_BEFORE_READ.with_borrow_mut(|names| *names = vec!["r.0.0.tmp".into()]);
        let dir = tmp.path().join("backups");
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        let mut files = backed_up_files(&dir, &made.name);
        files.sort();
        assert_eq!(files, ["level.dat", "region/r.0.0.mca"]);
        fs::remove_dir_all(&w).unwrap();
        restore(&dir, &made.name, None).unwrap();
        assert!(w.join("region/r.0.0.mca").exists());
        assert!(!w.join("tmp-chunks").exists(), "a folder that was gone is not brought back empty");
    }

    /// 큰 월드의 첫 백업은 파일 내용의 해시·압축을 여러 코어에 나눠 한다 (한 코어에 묶여 오래 걸리지 않게).
    /// 매니페스트는 걷는 순서 그대로다
    #[test]
    fn a_first_backup_compresses_files_on_several_cores() {
        if put_lanes() < 2 {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let w = tmp.path().join("world");
        fs::create_dir_all(&w).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for i in 0..64 {
            let bytes: Vec<u8> = (0..256 * 1024)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            fs::write(w.join(format!("r.{i}.mca")), bytes).unwrap();
        }
        let dir = tmp.path().join("backups");
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        let threads = PUT_THREADS.lock().unwrap().get(&dir).map_or(0, |t| t.len());
        assert!(threads > 1, "compressed on {threads} thread(s)");
        let walked: Vec<String> = fs::read_dir(&w).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(backed_up_files(&dir, &made.name), walked);
        fs::remove_dir_all(&w).unwrap();
        restore(&dir, &made.name, None).unwrap();
        assert_eq!(fs::read_dir(&w).unwrap().count(), 64);
    }

    /// 내용이 같은 파일 둘을 두 스레드가 동시에 넣어도 새로 쓴 용량은 한 번만 센다
    #[test]
    fn the_same_content_put_at_once_is_counted_once() {
        if put_lanes() < 2 {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let w = tmp.path().join("world");
        fs::create_dir_all(&w).unwrap();
        for name in ["a.json", "b.json"] {
            fs::write(w.join(name), b"[]").unwrap();
        }
        let dir = tmp.path().join("backups");
        PUT_TOGETHER.lock().unwrap().insert(dir.clone(), std::sync::Arc::new(std::sync::Barrier::new(2)));
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        PUT_TOGETHER.lock().unwrap().remove(&dir);
        let objects: Vec<_> = fs::read_dir(dir.join(OBJECTS)).unwrap().flatten().flat_map(|s| fs::read_dir(s.path()).unwrap().flatten()).collect();
        assert_eq!(objects.len(), 1);
        assert_eq!(made.stored, objects[0].metadata().unwrap().len());
    }

    #[test]
    fn fill_replaces_settings_and_drops_unset_ones() {
        let tmp = tempfile::tempdir().unwrap();
        world(tmp.path());
        let patterns = vec!["{level_name}".to_string(), "{level_name}_nether".to_string(), "{unset}/x".to_string()];
        let got = fill_paths(&patterns, tmp.path(), |k| (k == "level_name").then(|| "world".to_string()));
        assert_eq!(got, vec![tmp.path().join("world"), tmp.path().join("world_nether")]);
    }

    // 강제 종료로 남은 반쪽 파일(`*.zip.partial`)은 다음 백업 때 지운다. 지금 쓰는 중일 수 있는 새 것은 둔다
    #[test]
    fn a_new_backup_clears_partial_files_left_by_a_crash() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join("20200101-000000-000-scheduled.zip.partial");
        fs::write(&stale, b"half").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
        File::options().write(true).open(&stale).unwrap().set_modified(old).unwrap();
        let fresh = dir.join("20990101-000000-000-manual.zip.partial");
        fs::write(&fresh, b"being written").unwrap();
        create(&dir, BackupKind::Manual, &[w]).unwrap();
        assert!(!stale.exists(), "a partial file left by a crash must not pile up");
        assert!(fresh.exists(), "a partial file that may still be written stays");
    }

    // 백업할 폴더 안의 심볼릭 링크를 말없이 빼면, 복원이 폴더를 바꿔 넣은 뒤 링크가 사라졌다
    #[cfg(unix)]
    #[test]
    fn links_inside_a_backed_up_folder_come_back_on_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let outside = tmp.path().join("shared");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, w.join("shared")).unwrap();
        std::os::unix::fs::symlink("level.dat", w.join("region/latest")).unwrap();
        let dir = tmp.path().join("backups");
        let b = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        restore(&dir, &b.name, None).unwrap();
        assert_eq!(fs::read_link(w.join("shared")).unwrap(), outside);
        assert_eq!(fs::read_link(w.join("region/latest")).unwrap(), Path::new("level.dat"));
        assert!(outside.is_dir(), "restoring a link never touches where it points");
    }

    #[cfg(unix)]
    #[test]
    fn a_restored_link_cannot_redirect_a_later_entry() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let dir = tmp.path().join("backups");
        let backup = v1_backup(&dir, std::slice::from_ref(&w));
        let crafted = dir.join("20000101-000001-000-manual.zip");
        {
            let mut source = zip::ZipArchive::new(File::open(dir.join(&backup.name)).unwrap()).unwrap();
            let mut manifest: Manifest = serde_json::from_reader(source.by_name(MANIFEST).unwrap()).unwrap();
            manifest.links.push(LinkEntry { path: w.join("jump"), target: outside.clone(), dir: true });
            manifest.paths.push(ManifestEntry { entry: "1".into(), path: w.join("jump/payload"), is_file: true, from: None });
            let mut output = zip::ZipWriter::new(File::create(&crafted).unwrap());
            for index in 0..source.len() {
                let file = source.by_index(index).unwrap();
                if file.name().unwrap() != MANIFEST { output.raw_copy_file(file).unwrap(); }
            }
            output.start_file("1", zip::write::SimpleFileOptions::default()).unwrap();
            output.write_all(b"content").unwrap();
            output.start_file(MANIFEST, zip::write::SimpleFileOptions::default()).unwrap();
            output.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
            output.finish().unwrap();
        }
        let restored = restore(&dir, "20000101-000001-000-manual.zip", None).unwrap();
        assert!(!outside.join("payload").exists());
        assert_eq!(fs::read(w.join("jump/payload")).unwrap(), b"content");
        assert_eq!(restored.links_missed, 1);
    }

    /// 되살리지 못한 링크는 경고만 남기고 끝나지 않는다: 복원 결과에 그 수를 실어 사용자가 안다
    #[cfg(unix)]
    #[test]
    fn a_link_that_cannot_come_back_is_counted_in_the_result() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        std::os::unix::fs::symlink("level.dat", w.join("latest")).unwrap();
        let dir = tmp.path().join("backups");
        let b = v1_backup(&dir, std::slice::from_ref(&w));
        // 파일 아래를 가리키는 링크 자리: 만들 수 없다
        let crafted = dir.join("20000101-000000-000-manual.zip");
        {
            let mut src = zip::ZipArchive::new(File::open(dir.join(&b.name)).unwrap()).unwrap();
            let mut manifest: Manifest = serde_json::from_reader(src.by_name(MANIFEST).unwrap()).unwrap();
            manifest.links.push(LinkEntry { path: w.join("level.dat/inside"), target: "x".into(), dir: false });
            let mut out = zip::ZipWriter::new(File::create(&crafted).unwrap());
            for i in 0..src.len() {
                let f = src.by_index(i).unwrap();
                if f.name().unwrap() != MANIFEST {
                    out.raw_copy_file(f).unwrap();
                }
            }
            out.start_file(MANIFEST, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut out, &serde_json::to_vec(&manifest).unwrap()).unwrap();
            out.finish().unwrap();
        }
        let done = restore(&dir, "20000101-000000-000-manual.zip", None).unwrap();
        assert_eq!(done.paths, vec![w.clone()]);
        assert_eq!(done.links_missed, 1);
        assert_eq!(fs::read_link(w.join("latest")).unwrap(), Path::new("level.dat"), "the other link still comes back");
    }

    #[test]
    fn excluded_file_names_are_left_out_of_the_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        fs::write(w.join("session.lock"), b"held by the server").unwrap();
        fs::write(w.join("region/r.0.0.mca.tmp"), b"x").unwrap();
        let dir = tmp.path().join("backups");
        let b = create_excluding(&dir, BackupKind::Manual, std::slice::from_ref(&w), &["session.lock".into(), "*.tmp".into()]).unwrap();
        let files = backed_up_files(&dir, &b.name);
        assert!(files.iter().any(|f| f == "level.dat"), "{files:?}");
        assert!(!files.iter().any(|f| f.ends_with("session.lock") || f.ends_with(".tmp")), "{files:?}");
    }

    /// 다른 자리에서 읽은 백업(게임 스냅샷)의 크기·시각은 복원 자리 파일의 재사용 기록이 아니다:
    /// 다음 백업이 지금 파일 대신 스냅샷 내용을 적으면 안전 백업으로도 되돌릴 수 없다
    #[test]
    fn a_backup_read_from_elsewhere_is_not_reused_for_the_live_file() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let snap = tmp.path().join("snap");
        fs::create_dir_all(&snap).unwrap();
        fs::write(snap.join("level.dat"), b"SNAP!").unwrap();
        fs::write(w.join("level.dat"), b"LIVE!").unwrap();
        // 같은 크기·같은 수정 시각 (오래전)
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for p in [snap.join("level.dat"), w.join("level.dat")] {
            File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        }
        let dir = tmp.path().join("backups");
        create_from(&dir, BackupKind::Snapshot, &[(snap.join("level.dat"), w.join("level.dat"))], &[]).unwrap();
        let live = create(&dir, BackupKind::PreRestore, std::slice::from_ref(&w)).unwrap();
        fs::write(w.join("level.dat"), b"other").unwrap();
        restore(&dir, &live.name, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"LIVE!");
    }

    /// 다른 자리에서 읽은 폴더 안의 링크도 복원 자리에 되살린다
    #[cfg(windows)]
    #[test]
    fn links_inside_a_folder_read_from_elsewhere_come_back_at_the_restore_place() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap").join("Players");
        fs::create_dir_all(snap.join("real")).unwrap();
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(snap.join("latest")).arg(snap.join("real")).output().unwrap().status.success());
        let live = tmp.path().join("world").join("Players");
        fs::create_dir_all(&live).unwrap();
        let dir = tmp.path().join("backups");
        let b = create_from(&dir, BackupKind::Snapshot, &[(snap.clone(), live.clone())], &[]).unwrap();
        let done = restore(&dir, &b.name, None).unwrap();
        assert_eq!(done.links_missed, 0);
        assert!(fs::symlink_metadata(live.join("latest")).is_ok(), "the link comes back under the restore place");
    }

    /// 링크가 같은 스냅샷의 다른 항목을 가리키면 그 대상도 그 항목의 복원 자리로 옮긴다 (스냅샷을 지워도 끊기지 않게)
    #[cfg(windows)]
    #[test]
    fn a_link_to_another_entry_of_the_same_snapshot_points_to_its_restore_place() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        fs::create_dir_all(snap.join("Players")).unwrap();
        fs::create_dir_all(snap.join("Shared")).unwrap();
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(snap.join("Players").join("latest")).arg(snap.join("Shared")).output().unwrap().status.success());
        let world = tmp.path().join("world");
        fs::create_dir_all(&world).unwrap();
        let dir = tmp.path().join("backups");
        let entries = [(snap.join("Players"), world.join("Players")), (snap.join("Shared"), world.join("Shared"))];
        let b = create_from(&dir, BackupKind::Snapshot, &entries, &[]).unwrap();
        let m = read_v2(&dir.join(&b.name)).unwrap().unwrap();
        assert_eq!(m.links.len(), 1);
        assert_eq!((m.links[0].path.clone(), m.links[0].target.clone()), (world.join("Players").join("latest"), world.join("Shared")));
    }

    #[cfg(windows)]
    #[test]
    fn a_file_the_server_holds_open_fails_with_the_locked_error() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let lock = w.join("session.lock");
        // 다른 프로세스가 읽지도 못하게 연 파일 (게임 서버가 잠근 것과 같다)
        let _held = fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(&lock).unwrap();
        let err = create(&tmp.path().join("backups"), BackupKind::Manual, std::slice::from_ref(&w)).unwrap_err();
        let locked = err.downcast_ref::<LockedFile>().expect("locked error");
        assert_eq!(locked.path, lock);
    }

    #[test]
    fn create_restore_roundtrip_and_rollback_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let props = tmp.path().join("server.properties");
        fs::write(&props, b"a=1").unwrap();
        let dir = tmp.path().join("backups");
        let b = create(&dir, BackupKind::Manual, &[w.clone(), props.clone()]).unwrap();
        assert!(b.name.ends_with("-manual.zip"));

        fs::write(w.join("level.dat"), b"broken").unwrap();
        fs::write(w.join("new.dat"), b"x").unwrap();
        fs::write(&props, b"a=2").unwrap();
        let restored = restore(&dir, &b.name, None).unwrap();
        assert_eq!(restored.paths.len(), 2);
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
        assert_eq!(fs::read(w.join("region/r.0.0.mca")).unwrap(), b"chunks");
        assert!(!w.join("new.dat").exists(), "restore replaces the folder, not merges");
        assert_eq!(fs::read(&props).unwrap(), b"a=1");
        assert!(!aside_path(&w).exists());
    }

    /// 복원한 파일은 백업할 때의 수정 시각과 실행 권한을 되찾는다 (수정 시각으로 세이브를 고르는 게임, 백업 경로 안의 실행 스크립트)
    #[test]
    fn a_restored_file_gets_its_modified_time_and_permissions_back() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let level = w.join("level.dat");
        let saved = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        File::options().write(true).open(&level).unwrap().set_modified(saved).unwrap();
        let script = w.join("start.sh");
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
        }
        let dir = tmp.path().join("backups");
        let b = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();

        fs::write(&level, b"broken").unwrap();
        restore(&dir, &b.name, None).unwrap();
        assert_eq!(fs::read(&level).unwrap(), b"level");
        assert_eq!(fs::metadata(&level).unwrap().modified().unwrap(), saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&script).unwrap().permissions().mode() & 0o7777, 0o750);
        }
    }

    /// 복원한 파일은 복원한 백업이 적은 크기·수정 시각 그대로다. 가장 새 백업(복원 전 안전 백업)의 기록과
    /// 달라도 다음 백업이 다시 읽지 않는다 (크기·수정 시각만 보는 것은 빠른 검사와 같다: 같은 크기로 바꾼 내용도 그대로 잇는다)
    #[test]
    fn the_backup_after_a_restore_reuses_what_the_restored_backup_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let level = w.join("level.dat");
        let saved = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let stamp = |at| File::options().write(true).open(&level).unwrap().set_modified(at).unwrap();
        stamp(saved);
        let dir = tmp.path().join("backups");
        let a = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        let hash_in = |name: &str| read_v2(&dir.join(name)).unwrap().unwrap().files.into_iter().find(|f| f.rel == "level.dat").unwrap().hash;

        fs::write(&level, b"played on").unwrap();
        create(&dir, BackupKind::PreRestore, std::slice::from_ref(&w)).unwrap();
        restore(&dir, &a.name, None).unwrap();
        fs::write(&level, b"LEVEL").unwrap();
        stamp(saved);
        let after = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        assert_eq!(hash_in(&after.name), hash_in(&a.name), "the restored file must not be read again");

        // 그 다음 백업부터는 다시 가장 새 백업만 본다
        fs::write(&level, b"again").unwrap();
        stamp(saved + std::time::Duration::from_secs(60));
        let next = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        fs::write(&level, b"LEVEL").unwrap();
        stamp(saved);
        let last = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        assert_ne!(hash_in(&next.name), hash_in(&a.name));
        assert_ne!(hash_in(&last.name), hash_in(&a.name), "a file changed after the restore is read again");
    }

    #[test]
    fn a_failed_restore_puts_every_path_back() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let props = tmp.path().join("server.properties");
        fs::write(&props, b"a=1").unwrap();
        let dir = tmp.path().join("backups");
        let b = v1_backup(&dir, &[w.clone(), props.clone()]);
        // 두 번째 항목의 파일이 빠진 백업: 첫 경로는 풀리고 두 번째에서 실패한다
        let broken = dir.join("20000101-000000-000-manual.zip");
        {
            let mut src = zip::ZipArchive::new(File::open(dir.join(&b.name)).unwrap()).unwrap();
            let mut out = zip::ZipWriter::new(File::create(&broken).unwrap());
            for i in 0..src.len() {
                let f = src.by_index(i).unwrap();
                if f.name().unwrap() != "1" {
                    out.raw_copy_file(f).unwrap();
                }
            }
            out.finish().unwrap();
        }
        fs::write(w.join("level.dat"), b"current").unwrap();
        fs::write(&props, b"a=2").unwrap();
        assert!(restore(&dir, "20000101-000000-000-manual.zip", None).is_err());
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"current", "the first path must be rolled back too");
        assert_eq!(fs::read(&props).unwrap(), b"a=2");
        assert!(!aside_path(&w).exists() && !aside_path(&props).exists());
    }

    /// 내보낸 zip 하나만 다른 PC(다른 서버 폴더)로 옮겨 가져오면 그 서버 폴더로 복원된다
    #[test]
    fn an_exported_backup_restores_on_another_server_folder_from_the_one_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old-pc/server");
        let w = world(&old);
        let dir = tmp.path().join("old-pc/backups");
        let made = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap();
        let zip_path = tmp.path().join("usb.zip");
        let origin = Origin { server: "친구들 서버".into(), module: "minecraft".into() };
        let bytes = export(&dir, &made.name, &zip_path, &origin, &Bases { server: &old, instance: &tmp.path().join("old-pc") }).unwrap();
        assert_eq!(bytes, fs::metadata(&zip_path).unwrap().len());
        // 옛 PC의 것은 아무것도 남지 않았다
        fs::remove_dir_all(tmp.path().join("old-pc")).unwrap();

        let seen = inspect_export(&zip_path).unwrap();
        assert_eq!((seen.server.as_str(), seen.module.as_str(), seen.size, seen.created), ("친구들 서버", "minecraft", made.size, made.created));

        let new = tmp.path().join("new-pc/server");
        let new_dir = tmp.path().join("new-pc/backups");
        let got = import(&new_dir, &zip_path, &Bases { server: &new, instance: &tmp.path().join("new-pc") }).unwrap();
        assert_eq!(got.kind, BackupKind::Imported);
        assert_eq!(got.imported_from.as_deref(), Some("친구들 서버"));
        assert_eq!((got.size, got.created), (made.size, made.created));
        assert_eq!(list(&new_dir).len(), 1);
        assert_eq!(backed_up_paths(&new_dir, &got.name).unwrap(), [new.join("world")]);
        restore(&new_dir, &got.name, None).unwrap();
        assert_eq!(fs::read(new.join("world/level.dat")).unwrap(), b"level");
        assert_eq!(fs::read(new.join("world/region/r.0.0.mca")).unwrap(), b"chunks");
    }

    /// 가져오기는 사바쨩이 내보낸 백업만 받는다: 다른 zip, 사바쨩 백업 목록 파일(내용 없는 zip), 내용이 바뀐 zip은 목록에 올리지 않는다
    #[test]
    fn import_refuses_a_zip_that_is_not_an_intact_exported_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let server = tmp.path().join("server");
        let w = world(&server);
        let dir = tmp.path().join("backups");
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        let bases = Bases { server: &server, instance: tmp.path() };
        let into = tmp.path().join("other/backups");
        let refused = |source: &Path| {
            let e = import(&into, source, &bases).unwrap_err();
            assert!(list(&into).is_empty(), "nothing is listed after a refused import");
            assert!(objects(&into).is_empty(), "no content is left behind");
            e.downcast::<BadExport>().unwrap()
        };

        let plain = tmp.path().join("plain.zip");
        let mut z = zip::ZipWriter::new(File::create(&plain).unwrap());
        z.start_file("world/level.dat", zip::write::SimpleFileOptions::default()).unwrap();
        io::Write::write_all(&mut z, b"level").unwrap();
        z.finish().unwrap();
        assert!(matches!(refused(&plain), BadExport::NotBackup));
        assert!(matches!(inspect_export(&plain).unwrap_err().downcast::<BadExport>().unwrap(), BadExport::NotBackup));
        // 백업 폴더의 zip만 복사한 것 (내용은 objects에 있다)
        assert!(matches!(refused(&dir.join(&made.name)), BadExport::NotBackup));
        let text = tmp.path().join("notes.zip");
        fs::write(&text, b"not a zip").unwrap();
        assert!(matches!(refused(&text), BadExport::NotBackup));

        // 파일 하나의 내용이 바뀐 내보내기
        let good = tmp.path().join("good.zip");
        export(&dir, &made.name, &good, &Origin { server: "s".into(), module: "m".into() }, &bases).unwrap();
        let bad = tmp.path().join("bad.zip");
        let mut src = zip::ZipArchive::new(File::open(&good).unwrap()).unwrap();
        let mut out = zip::ZipWriter::new(File::create(&bad).unwrap());
        for i in 0..src.len() {
            let mut f = src.by_index(i).unwrap();
            let name = f.name().unwrap().into_owned();
            out.start_file(name.clone(), zip::write::SimpleFileOptions::default()).unwrap();
            if name.ends_with("level.dat") {
                io::Write::write_all(&mut out, b"LEVEL").unwrap();
            } else {
                io::copy(&mut f, &mut out).unwrap();
            }
        }
        out.finish().unwrap();
        assert!(matches!(refused(&bad), BadExport::Damaged));

        // 옮기다 비트가 깨진 내보내기 (zip을 풀다 오류가 난다)
        let data = {
            let mut z = zip::ZipArchive::new(File::open(&good).unwrap()).unwrap();
            let members = 0..z.len();
            let at = |i| z.by_index(i).ok().filter(|f| f.name().unwrap().ends_with("level.dat"))?.data_start();
            members.into_iter().find_map(at).unwrap() as usize
        };
        let mut bytes = fs::read(&good).unwrap();
        bytes[data + 2] ^= 0xff;
        let flipped = tmp.path().join("flipped.zip");
        fs::write(&flipped, bytes).unwrap();
        assert!(inspect_export(&flipped).is_ok(), "the preview does not read the content");
        assert!(matches!(refused(&flipped), BadExport::Damaged));
    }

    /// 가져온 백업은 직접 만든 백업처럼 자동 정리에서 빠진다
    #[test]
    fn an_imported_backup_is_kept_out_of_pruning() {
        let tmp = tempfile::tempdir().unwrap();
        let server = tmp.path().join("server");
        let w = world(&server);
        let dir = tmp.path().join("backups");
        let bases = Bases { server: &server, instance: tmp.path() };
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        let out = tmp.path().join("out.zip");
        export(&dir, &made.name, &out, &Origin { server: "s".into(), module: "m".into() }, &bases).unwrap();
        let got = import(&dir, &out, &bases).unwrap();
        assert!(prune(&dir, 0, &[]).is_empty());
        assert!(list(&dir).iter().any(|b| b.name == got.name));
    }

    #[test]
    fn prune_keeps_manual_and_newest_auto() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let manual = create(&dir, BackupKind::Manual, &[w.clone()]).unwrap();
        let autos: Vec<_> = (0..3).map(|_| create(&dir, BackupKind::Scheduled, &[w.clone()]).unwrap().name).collect();
        let removed = prune(&dir, 1, &[]);
        assert_eq!(removed.len(), 2);
        let left: Vec<_> = list(&dir).into_iter().map(|b| b.name).collect();
        assert!(left.contains(&manual.name));
        assert!(left.contains(autos.iter().max().unwrap()));
    }

    /// 같은 밀리초에 종류가 다른 백업을 만들어도 나중 것이 이름순으로 뒤에 온다
    #[test]
    fn a_backup_made_in_the_same_millisecond_still_sorts_as_newer() {
        let tmp = tempfile::tempdir().unwrap();
        let stamp = "20260101-000000-000";
        let first = unique_name(tmp.path(), stamp, BackupKind::Scheduled);
        fs::write(tmp.path().join(&first), b"").unwrap();
        let second = unique_name(tmp.path(), stamp, BackupKind::PreRestore);
        assert!(second > first, "{second} should sort after {first}");
        fs::write(tmp.path().join(&second), b"").unwrap();
        let third = unique_name(tmp.path(), stamp, BackupKind::Scheduled);
        assert!(third > second, "{third} should sort after {second}");
    }

    /// 안전 백업(업데이트 전·복원 전)은 예약 백업과 따로 센다: 업데이트를 몇 번 하면 예약 백업이 밀려 지워지지 않게
    #[test]
    fn safety_backups_do_not_push_out_scheduled_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let scheduled = create(&dir, BackupKind::Scheduled, &[w.clone()]).unwrap().name;
        let updates: Vec<_> = (0..3).map(|_| create(&dir, BackupKind::PreUpdate, &[w.clone()]).unwrap().name).collect();
        let removed = prune(&dir, 2, &[]);
        assert_eq!(removed, vec![updates[0].clone()], "only the oldest pre-update backup goes");
        assert!(dir.join(&scheduled).exists());
    }

    /// 지난 복원이 치워 둔 것(`.saba-restore-old`)이 남아 있어도 복원된다. 남은 것은 지우지 않는다: 되돌리지 못한 원본일 수 있다
    #[test]
    fn a_leftover_from_an_earlier_restore_does_not_block_the_next() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let made = create(&dir, BackupKind::Manual, &[w.clone()]).unwrap().name;
        let leftover = aside_path(&w);
        fs::create_dir_all(&leftover).unwrap();
        fs::write(leftover.join("kept.txt"), b"original").unwrap();
        fs::write(w.join("level.dat"), b"changed").unwrap();
        restore(&dir, &made, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
        assert_eq!(fs::read(leftover.join("kept.txt")).unwrap(), b"original");
    }

    /// 복원 전 백업은 그 뒤에 켠 서버가 15분을 버텼을 때만 치운다: 아직 안 켰거나 켠 지 얼마 안 됐으면 그대로 둔다
    #[test]
    fn restore_safety_backups_expire_after_the_server_has_run_a_while() {
        let info = |name: &str, kind, made_ns: u64| BackupInfo { name: name.into(), kind, created: made_ns / 1_000_000_000, size: 0, stored: 0, readable: true, made: made_ns, imported_from: None };
        let all = vec![
            info("before-start-pre-restore.zip", BackupKind::PreRestore, 100 * 1_000_000_000),
            // 켠 시각은 초 단위로 내려 적히므로, 같은 초 안에 만든 백업도 켜기 전의 것이다 (복원과 시작이 같은 초에 끝난 경우)
            info("same-second-pre-restore.zip", BackupKind::PreRestore, 1000 * 1_000_000_000 + 900_000_000),
            info("after-start-pre-restore.zip", BackupKind::PreRestore, 1001 * 1_000_000_000),
            info("old-manual.zip", BackupKind::Manual, 100 * 1_000_000_000),
            info("old-update.zip", BackupKind::PreUpdate, 100 * 1_000_000_000),
        ];
        let start = 1000;
        assert!(expired_restore_safeties(&all, start, start + RESTORE_SAFETY_GRACE_SECS - 1).is_empty(), "not yet 15 minutes");
        assert_eq!(
            expired_restore_safeties(&all, start, start + RESTORE_SAFETY_GRACE_SECS),
            vec!["before-start-pre-restore.zip".to_string(), "same-second-pre-restore.zip".to_string()]
        );
    }

    /// 백업 전체 용량은 디스크에 실제로 있는 크기다: 같은 내용을 가진 두 백업이 내용 저장소를 나눠 쓰므로 줄 크기의 합보다 작다
    #[test]
    fn the_backup_folder_counts_shared_content_once() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        assert_eq!(crate::utils::dir_size(&dir), 0);
        let first = create(&dir, BackupKind::Manual, &[w.clone()]).unwrap();
        let one = crate::utils::dir_size(&dir);
        assert!(one > 0);
        let second = create(&dir, BackupKind::Manual, &[w.clone()]).unwrap();
        assert_eq!(second.stored, 0);
        let two = crate::utils::dir_size(&dir);
        assert!(two > one && two < one * 2, "{one} -> {two}: only the small manifest is added");
        delete(&dir, &first.name).unwrap();
        delete(&dir, &second.name).unwrap();
        assert_eq!(crate::utils::dir_size(&dir), 0, "unused content is cleared with the last backup");
    }

    /// 폴더를 읽지 못한 것은 빈 목록이 아니다: 없는 폴더만 빈 목록이다
    #[test]
    fn list_checked_tells_an_unreadable_folder_from_an_empty_one() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(list_checked(&tmp.path().join("missing")).unwrap().is_empty());
        let file = tmp.path().join("not-a-folder");
        fs::write(&file, b"x").unwrap();
        assert!(list_checked(&file).is_err());
        assert!(list(&file).is_empty());
    }

    /// 백업 파일의 메타데이터를 읽지 못한 것은 목록에서 빠지는 것이 아니라 오류다 (루트로 돌면 권한이 막지 못해 건너뛴다)
    #[cfg(unix)]
    #[test]
    fn list_checked_reports_an_entry_it_cannot_stat() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("20000101-000001-000-manual.zip"), b"x").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o444)).unwrap();
        let blocked = fs::metadata(dir.join("20000101-000001-000-manual.zip")).is_err();
        let listed = list_checked(&dir);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        if blocked {
            assert!(listed.is_err(), "an entry that cannot be stat'ed must fail the whole listing");
        }
    }

    #[test]
    fn prune_never_removes_the_backup_being_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let oldest = create(&dir, BackupKind::Scheduled, &[w.clone()]).unwrap().name;
        let safety = create(&dir, BackupKind::PreRestore, &[w.clone()]).unwrap().name;
        let removed = prune(&dir, 1, &[&oldest]);
        assert!(removed.is_empty(), "keep=1 would drop the oldest auto backup, but it is the restore target");
        let left: Vec<_> = list(&dir).into_iter().map(|b| b.name).collect();
        assert!(left.contains(&oldest) && left.contains(&safety));
        assert!(restore(&dir, &oldest, None).is_ok());
    }

    #[test]
    fn prune_with_keep_zero_still_keeps_the_new_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let old = create(&dir, BackupKind::Scheduled, &[w.clone()]).unwrap().name;
        let safety = create(&dir, BackupKind::PreRestore, &[w.clone()]).unwrap().name;
        assert_eq!(prune(&dir, 0, &[&safety]), vec![old]);
        assert!(dir.join(&safety).exists());
    }

    #[test]
    fn names_from_the_api_stay_inside_the_backup_folder() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in ["../x-manual.zip", "..\\x-manual.zip", "x.zip", ".hidden-manual.zip"] {
            assert!(delete(tmp.path(), bad).is_err(), "{}", bad);
        }
        assert!(create(tmp.path(), BackupKind::Manual, &[]).is_err());
    }

    /// 바뀌지 않은 파일은 다시 쓰지 않고, 어느 백업이든 그때 내용으로 돌아온다. 0.1.8은 판 2를 백업으로 보지 않는다
    #[test]
    fn unchanged_files_are_stored_once_and_every_backup_restores_its_own_content() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        fs::create_dir_all(w.join("empty")).unwrap();
        let props = tmp.path().join("server.properties");
        fs::write(&props, b"a=1").unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60);
        for f in [w.join("level.dat"), w.join("region/r.0.0.mca"), props.clone()] {
            File::options().write(true).open(f).unwrap().set_modified(hour_ago).unwrap();
        }
        let dir = tmp.path().join("backups");
        let paths = [w.clone(), props.clone()];
        let first = create(&dir, BackupKind::Manual, &paths).unwrap();
        assert_eq!(first.size, 5 + 6 + 3);
        assert!(first.stored > 0);
        let mut zip = zip::ZipArchive::new(File::open(dir.join(&first.name)).unwrap()).unwrap();
        assert!(zip.by_name(MANIFEST).is_err(), "a 0.1.8 daemon must refuse it instead of restoring empty folders");

        let second = create(&dir, BackupKind::Scheduled, &paths).unwrap();
        assert_eq!((second.size, second.stored), (first.size, 0));
        fs::write(w.join("level.dat"), b"level 2").unwrap();
        let third = create(&dir, BackupKind::Scheduled, &paths).unwrap();
        assert!(third.stored > 0 && third.stored < first.stored, "only the changed file is written: {third:?}");
        assert_eq!(objects(&dir).len(), 4);

        fs::remove_dir_all(w.join("empty")).unwrap();
        restore(&dir, &first.name, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
        assert_eq!(fs::read(w.join("region/r.0.0.mca")).unwrap(), b"chunks");
        assert!(w.join("empty").is_dir(), "empty folders come back too");
        restore(&dir, &third.name, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level 2");
        assert_eq!(fs::read(&props).unwrap(), b"a=1");
    }

    /// 지우거나 정리하면 남은 백업이 쓰지 않는 내용만 치운다. 읽지 못하는 백업이 있으면 아무것도 치우지 않는다
    #[test]
    fn deleting_backups_clears_only_content_no_backup_uses() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let old = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        let before = objects(&dir);
        fs::write(w.join("level.dat"), b"level 2").unwrap();
        let new = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        assert_eq!(objects(&dir).len(), 3);
        fs::write(dir.join(OBJECTS).join(".tmp-left"), b"half").unwrap();

        assert_eq!(prune(&dir, 1, &[]), vec![old]);
        let after = objects(&dir);
        assert_eq!(after.len(), 2, "the old level.dat goes, the shared chunk file stays");
        assert!(before.iter().filter(|h| after.contains(h)).count() == 1);
        assert!(!dir.join(OBJECTS).join(".tmp-left").exists());
        fs::write(w.join("level.dat"), b"broken").unwrap();
        restore(&dir, &new, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level 2");

        fs::write(dir.join("20000101-000000-000-manual.zip"), b"not a zip").unwrap();
        delete(&dir, &new).unwrap();
        assert_eq!(objects(&dir).len(), 2, "an unreadable backup might use any content");
        delete(&dir, "20000101-000000-000-manual.zip").unwrap();
        assert!(objects(&dir).is_empty());
    }

    /// 정리는 읽어 둔 백업을 다시 읽지 않지만, 그 뒤 바뀐 zip(다른 PC에서 옮겨 덮어쓴 백업)이 쓰는 내용은 지우지 않는다
    #[test]
    fn clearing_unused_content_reads_a_backup_file_that_was_replaced_again() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        fs::write(w.join("level.dat"), b"level 2").unwrap();
        let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        let extra = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        delete(&dir, &extra).unwrap();

        fs::copy(dir.join(&second), dir.join(&first)).unwrap();
        delete(&dir, &second).unwrap();
        fs::write(w.join("level.dat"), b"broken").unwrap();
        restore(&dir, &first, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level 2");
    }

    /// 망가진 내용이 있으면 복원이 실패하고 이미 풀어 넣은 경로도 되돌린다
    #[test]
    fn damaged_content_fails_the_restore_and_rolls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let props = tmp.path().join("server.properties");
        fs::write(&props, b"a=1").unwrap();
        let dir = tmp.path().join("backups");
        let b = create(&dir, BackupKind::Manual, &[w.clone(), props.clone()]).unwrap();
        let m = read_v2(&dir.join(&b.name)).unwrap().unwrap();
        let props_hash = &m.files.iter().find(|f| f.entry == "1").unwrap().hash;
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut enc, b"a=9").unwrap();
        fs::write(object_path(&dir, props_hash).unwrap(), enc.finish().unwrap()).unwrap();
        fs::write(w.join("level.dat"), b"current").unwrap();
        fs::write(&props, b"a=2").unwrap();
        assert!(restore(&dir, &b.name, None).is_err());
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"current");
        assert_eq!(fs::read(&props).unwrap(), b"a=2");
    }

    /// 0.1.8까지 만든 백업도 그대로 목록에 보이고 복원된다
    #[test]
    fn backups_from_before_still_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let b = v1_backup(&dir, std::slice::from_ref(&w));
        assert_eq!(b.size, b.stored);
        create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap();
        fs::write(w.join("level.dat"), b"broken").unwrap();
        restore(&dir, &b.name, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
        assert_eq!(backed_up_paths(&dir, &b.name).unwrap(), vec![w]);
    }

    /// 이름은 지역 시각이라 서머타임이 끝나는 시간에는 나중 백업의 이름이 앞설 수 있다. 순서는 만든 시각으로 정한다
    #[test]
    fn backups_are_ordered_by_when_they_were_made_not_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let earlier = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        let later = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        // 시계가 한 시간 뒤로 간 뒤 만든 것처럼 이름만 앞으로
        let renamed = "20000101-000000-000-scheduled.zip";
        fs::rename(dir.join(&later), dir.join(renamed)).unwrap();
        assert_eq!(list(&dir).into_iter().map(|b| b.name).collect::<Vec<_>>(), vec![renamed.to_string(), earlier.clone()]);
        assert_eq!(prune(&dir, 1, &[]), vec![earlier]);
    }

    /// 열지 못하는 백업이 있으면 그 백업이 쓰는 내용을 지우지 않는다
    #[cfg(unix)]
    #[test]
    fn a_backup_that_cannot_be_opened_keeps_its_content() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        fs::write(w.join("level.dat"), b"changed").unwrap();
        let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        // 다른 프로그램이 잡고 있어 열리지 않는 것처럼: 그 자리를 갈 곳 없는 링크로
        let aside = tmp.path().join("aside.zip");
        fs::rename(dir.join(&first), &aside).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("gone.zip"), dir.join(&first)).unwrap();
        delete(&dir, &second).unwrap();
        fs::remove_file(dir.join(&first)).unwrap();
        fs::rename(&aside, dir.join(&first)).unwrap();
        fs::write(w.join("level.dat"), b"broken").unwrap();
        restore(&dir, &first, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
    }

    /// 망가진 내용 파일은 같은 내용을 다시 읽는 다음 백업이 바꿔 넣는다 (그대로 물려받지 않는다)
    #[test]
    fn a_damaged_content_file_is_replaced_by_the_next_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        // 바뀌지 않은 파일로 다시 읽지 않고 이어 쓰는 경로도 지나게
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        File::options().write(true).open(w.join("level.dat")).unwrap().set_modified(old).unwrap();
        let dir = tmp.path().join("backups");
        let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        let m = read_v2(&dir.join(&first)).unwrap().unwrap();
        let level = &m.files.iter().find(|f| f.rel == "level.dat").unwrap().hash;
        fs::write(object_path(&dir, level).unwrap(), b"damaged content").unwrap();
        let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        for name in [&first, &second] {
            fs::write(w.join("level.dat"), b"broken").unwrap();
            restore(&dir, name, None).unwrap();
            assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level", "{name}");
        }
    }

    /// 크기는 같고 내용만 망가진 내용 파일도 다음 백업이 이어 쓰지 않고 원본에서 다시 쓴다
    #[test]
    fn a_same_size_damaged_content_file_is_replaced_by_the_next_backup() {
        for unchanged in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let w = world(tmp.path());
            if unchanged {
                // 바뀌지 않은 파일로 다시 읽지 않고 이어 쓰는 경로
                let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
                File::options().write(true).open(w.join("level.dat")).unwrap().set_modified(old).unwrap();
            }
            let dir = tmp.path().join("backups");
            let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
            let m = read_v2(&dir.join(&first)).unwrap().unwrap();
            let object = object_path(&dir, &m.files.iter().find(|f| f.rel == "level.dat").unwrap().hash).unwrap();
            let damaged: Vec<u8> = fs::read(&object).unwrap().iter().map(|b| b ^ 0xFF).collect();
            fs::write(&object, damaged).unwrap();
            // 덮어쓰면 수정 시각이 바뀐다. 파일 시스템 시각이 거칠어 같은 값이 찍혀도 바뀐 것으로 보이게
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
            File::options().write(true).open(&object).unwrap().set_modified(later).unwrap();
            let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
            fs::write(w.join("level.dat"), b"broken").unwrap();
            restore(&dir, &second, None).unwrap();
            assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level", "unchanged={unchanged}");
        }
    }

    /// 이 데몬이 한 번 풀어 본(또는 새로 쓴) 내용 파일은 그 뒤 바뀌지 않았으면 다음 백업이 다시 풀지 않는다.
    /// 크기·수정 시각을 그대로 둔 채 망가지면 백업은 이어 쓰지만, 복원이 늘 풀어 보아 막고 되돌린다
    #[test]
    fn an_unchanged_verified_content_file_is_not_unpacked_again() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        File::options().write(true).open(w.join("level.dat")).unwrap().set_modified(old).unwrap();
        let dir = tmp.path().join("backups");
        let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        let m = read_v2(&dir.join(&first)).unwrap().unwrap();
        let object = object_path(&dir, &m.files.iter().find(|f| f.rel == "level.dat").unwrap().hash).unwrap();
        let written_at = fs::metadata(&object).unwrap().modified().unwrap();
        let damaged: Vec<u8> = fs::read(&object).unwrap().iter().map(|b| b ^ 0xFF).collect();
        fs::write(&object, &damaged).unwrap();
        File::options().write(true).open(&object).unwrap().set_modified(written_at).unwrap();
        let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        assert_eq!(fs::read(&object).unwrap(), damaged, "the second backup took the content file as it was, without unpacking it");
        fs::write(w.join("level.dat"), b"current").unwrap();
        assert!(restore(&dir, &second, None).is_err(), "restore still unpacks and refuses damaged content");
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"current");
    }

    /// 풀어 본 기록에는 유효 시간이 있다. 지나면 크기·수정 시각이 같아도 다시 풀어 보고, 망가졌으면 원본에서 다시 쓴다
    #[test]
    fn an_expired_verification_unpacks_the_content_file_again() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        File::options().write(true).open(w.join("level.dat")).unwrap().set_modified(old).unwrap();
        let dir = tmp.path().join("backups");
        let first = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        let m = read_v2(&dir.join(&first)).unwrap().unwrap();
        let object = object_path(&dir, &m.files.iter().find(|f| f.rel == "level.dat").unwrap().hash).unwrap();
        let written_at = fs::metadata(&object).unwrap().modified().unwrap();
        let damaged: Vec<u8> = fs::read(&object).unwrap().iter().map(|b| b ^ 0xFF).collect();
        fs::write(&object, &damaged).unwrap();
        File::options().write(true).open(&object).unwrap().set_modified(written_at).unwrap();
        // 유효 시간이 지난 것처럼
        if let Some(entry) = INTACT_OBJECTS.lock().unwrap().get_mut(&object) {
            entry.2 = std::time::Instant::now();
        }
        let second = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        assert_ne!(fs::read(&object).unwrap(), damaged, "the expired record made the backup unpack and replace the content file");
        fs::write(w.join("level.dat"), b"current").unwrap();
        restore(&dir, &second, None).unwrap();
        assert_eq!(fs::read(w.join("level.dat")).unwrap(), b"level");
    }

    #[test]
    fn old_backup_names_use_local_seconds_within_the_signed_nanosecond_range() {
        let first = name_time_ns("20240229-120000-001-scheduled.zip").unwrap();
        let later = name_time_ns("20240229-120001-999-manual.zip").unwrap();
        assert_eq!(later - first, 1_000_000_000);
        for invalid in ["20260229-120000", "19691230-120000", "23000101-120000", "short"] {
            assert_eq!(name_time_ns(invalid), None, "{invalid}");
        }
    }

    /// 판 1은 모두 0.1.8까지 만든 것이다. 수정 시각이 새로 찍힌 사본도 이름의 시각보다 새것으로 보지 않는다
    #[test]
    fn a_copied_back_old_backup_does_not_push_out_newer_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let a = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        let copied = "20100101-000000-000-scheduled.zip";
        write_zip(&dir.join(copied), std::slice::from_ref(&w)).unwrap();
        let c = create(&dir, BackupKind::Scheduled, std::slice::from_ref(&w)).unwrap().name;
        assert_eq!(list(&dir).into_iter().map(|b| b.name).collect::<Vec<_>>(), vec![c.clone(), a, copied.to_string()]);
        assert_eq!(prune(&dir, 2, &[&c]), vec![copied.to_string()]);
    }

    #[test]
    fn new_content_is_flushed_on_every_platform() {
        // Windows는 쓰기 권한이 있는 핸들이어야 디스크에 내릴 수 있다
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("object");
        fs::write(&file, b"x").unwrap();
        sync_all(&[file]).unwrap();
    }

    #[test]
    fn content_is_kept_when_the_backup_folder_cannot_be_listed() {
        let tmp = tempfile::tempdir().unwrap();
        // 폴더가 아니라 파일이면 목록을 읽지 못한다
        let not_a_folder = tmp.path().join("backups");
        fs::write(&not_a_folder, b"").unwrap();
        assert!(backup_names(&not_a_folder).is_err());
        let dir = tmp.path().join("ok");
        let w = world(tmp.path());
        let made = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        assert_eq!(backup_names(&dir).unwrap(), vec![made]);
    }

    /// 백업 폴더가 백업할 폴더 안에 있으면 지난 백업(내용 파일·zip)을 다시 담아 백업마다 커졌다
    #[test]
    fn the_backup_folder_inside_a_backed_up_folder_is_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        world(tmp.path());
        let dir = backups_dir(tmp.path());
        let paths = [tmp.path().to_path_buf()];
        let first = create(&dir, BackupKind::Manual, &paths).unwrap();
        let second = create(&dir, BackupKind::Manual, &paths).unwrap();
        assert_eq!(second.size, first.size, "the second backup holds the same server files only");
        assert_eq!(second.stored, 0);
    }

    /// 열지 못하는 백업은 쓰지 않는 내용의 정리를 멈춘다. 목록에 표시해 사용자가 알고 지울 수 있게 한다.
    /// 백업 이름을 단 폴더는 백업이 아니다: 목록에도 없고 정리를 막지도 않는다
    #[test]
    fn backups_that_cannot_be_opened_are_marked_and_folders_are_not_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let w = world(tmp.path());
        let dir = tmp.path().join("backups");
        let good = create(&dir, BackupKind::Manual, std::slice::from_ref(&w)).unwrap().name;
        fs::write(dir.join("notes-manual.zip"), b"not a zip").unwrap();
        fs::create_dir_all(dir.join("20200101-000000-000-scheduled.zip")).unwrap();
        let listed: Vec<(String, bool)> = list(&dir).into_iter().map(|b| (b.name, b.readable)).collect();
        assert!(listed.contains(&(good.clone(), true)), "{listed:?}");
        assert!(listed.contains(&("notes-manual.zip".to_string(), false)), "{listed:?}");
        assert_eq!(listed.len(), 2, "{listed:?}");

        delete(&dir, "notes-manual.zip").unwrap();
        delete(&dir, &good).unwrap();
        assert!(objects(&dir).is_empty(), "a folder named like a backup must not keep unused content");
    }

    /// 매니페스트가 없는 zip과 대상이 없는 링크도 정리를 멈추거나 복원할 수 없으니 열 수 없다고 표시한다
    #[test]
    fn a_zip_without_a_manifest_and_a_dangling_link_are_marked_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        fs::create_dir_all(&dir).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(dir.join("20200101-000000-000-manual.zip")).unwrap());
        zip.start_file("other.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.finish().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path().join("gone.zip"), dir.join("20200102-000000-000-manual.zip")).unwrap();
        let listed: Vec<(String, bool)> = list(&dir).into_iter().map(|b| (b.name, b.readable)).collect();
        assert!(listed.contains(&("20200101-000000-000-manual.zip".to_string(), false)), "{listed:?}");
        #[cfg(unix)]
        {
            assert!(listed.contains(&("20200102-000000-000-manual.zip".to_string(), false)), "{listed:?}");
            // 목록에 보인 것은 지울 수 있다 (링크만 지운다)
            delete(&dir, "20200102-000000-000-manual.zip").unwrap();
            assert!(fs::symlink_metadata(dir.join("20200102-000000-000-manual.zip")).is_err());
        }
    }
}
