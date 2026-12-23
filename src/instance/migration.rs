//! 가져온(마이그레이션) 서버의 원래 게임 설정 파일
//!
//! 가져올 때 모듈이 `config_files`로 밝힌 파일(사바쨩이 고칠 수 있는 게임 설정)을 인스턴스 폴더의
//! `migration/`에 그대로 복사해 둔다. 가져오기를 해제(인스턴스 삭제)할 때 이 사본으로 되돌려,
//! 사바쨩이 바꾼 설정(RCON 끄기, REST 켜기, 포트 등)을 남기지 않는다. 서버 폴더 자체는 지우지 않는다.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 인스턴스 폴더 안의 보관 폴더 (`DAEMON_ENTRIES`: 격리된 모듈이 쓰지 못한다)
pub const DIR: &str = "migration";
pub(crate) const MANIFEST: &str = "originals.json";

#[derive(Debug, Serialize, Deserialize)]
struct Original {
    /// 원래 자리 (가져올 때의 절대 경로)
    path: PathBuf,
    /// `migration/` 안의 사본 이름
    copy: String,
}

/// 되돌리기 결과
#[derive(Debug, Default, PartialEq)]
pub struct Restored {
    pub restored: usize,
    /// 되돌리지 못한 원래 자리 (경로는 데몬 로그에만)
    pub failed: Vec<PathBuf>,
}

/// 원래 파일을 보관한다. 없는 파일은 건너뛴다(가져오기 전에 없던 파일은 되돌릴 내용이 없다).
/// 인스턴스 폴더 안의 파일(옮겨 온 서버)은 인스턴스와 함께 지워지므로 건너뛴다. 보관한 수
pub fn save(instance_dir: &Path, files: &[PathBuf]) -> std::io::Result<usize> {
    let dir = instance_dir.join(DIR);
    let kept = keep_originals(&dir, instance_dir, files);
    // 목록 없는 복사본을 남기지 않는다 (되돌릴 수도 없고 지울 때까지 자리만 차지한다)
    if kept.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    kept
}

fn keep_originals(dir: &Path, instance_dir: &Path, files: &[PathBuf]) -> std::io::Result<usize> {
    // 되돌리기는 데몬이 이번에 쓴 목록만 믿는다: 전에 있던 목록은 보관할 원본이 없어도 남기지 않는다
    match std::fs::remove_file(dir.join(MANIFEST)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut originals = Vec::new();
    for (n, path) in files.iter().filter(|p| p.is_file() && !inside_instance(p, instance_dir)).enumerate() {
        if originals.iter().any(|o: &Original| o.path == *path) {
            continue;
        }
        std::fs::create_dir_all(dir)?;
        // 한 파일을 못 보관해도(잠긴 파일 등) 나머지는 되돌릴 수 있게 남긴다
        let copy = n.to_string();
        // 그 자리에 있던 것(링크 등)을 거치지 않고 새 파일로 쓴다
        let _ = std::fs::remove_file(dir.join(&copy));
        if let Err(e) = std::fs::copy(path, dir.join(&copy)) {
            tracing::warn!("Could not keep the original of {}: {}", path.display(), e);
            let _ = std::fs::remove_file(dir.join(&copy));
            continue;
        }
        originals.push(Original { path: path.clone(), copy });
    }
    if !originals.is_empty() {
        let body = serde_json::to_vec_pretty(&originals).map_err(std::io::Error::other)?;
        saba_atomic_file::write(&dir.join(MANIFEST), &body, saba_atomic_file::Mode::Plain)?;
    }
    Ok(originals.len())
}

/// 보관한 원래 파일이 있는가 (해제할 때 되돌리기를 물을지)
pub fn saved(instance_dir: &Path) -> bool {
    instance_dir.join(DIR).join(MANIFEST).is_file()
}

fn plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn originals(dir: &Path) -> Vec<Original> {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) || !plain_file(&dir.join(MANIFEST)) {
        return Vec::new();
    }
    let Ok(body) = std::fs::read(dir.join(MANIFEST)) else { return Vec::new() };
    let Ok(originals) = serde_json::from_slice::<Vec<Original>>(&body) else {
        tracing::warn!("Migration originals list is unreadable: {}", dir.display());
        return Vec::new();
    };
    originals
}

fn can_restore(dir: &Path, original: &Original) -> bool {
    crate::utils::is_single_path_component(&original.copy)
        && plain_file(&dir.join(&original.copy))
        && original.path.parent().is_some_and(Path::is_dir)
}

/// 연결 해제 전에 다른 서버와 겹치는지 확인할 원래 설정 파일들.
pub(crate) fn restore_targets(instance_dir: &Path) -> Vec<PathBuf> {
    let dir = instance_dir.join(DIR);
    originals(&dir).into_iter().filter(|o| can_restore(&dir, o)).map(|o| o.path).collect()
}

/// 보관한 내용으로 원래 자리를 되돌린다. `allowed`가 거절한 자리(지금 그 서버의 폴더 밖)와
/// 상위 폴더가 사라진 자리, 보통 파일이 아닌 사본(링크 등)은 건드리지 않고 실패로 센다
pub fn restore(instance_dir: &Path, allowed: impl Fn(&Path) -> bool) -> Restored {
    let dir = instance_dir.join(DIR);
    let mut out = Restored::default();
    for original in originals(&dir) {
        let ok = can_restore(&dir, &original)
            && allowed(&original.path)
            // 그 자리에 바로 덮어쓰지 않고 통째로 바꾼다 (쓰다 실패해도 지금 파일이 잘리지 않는다)
            && std::fs::read(dir.join(&original.copy)).and_then(|body| saba_atomic_file::write(&original.path, &body, saba_atomic_file::Mode::Plain)).is_ok();
        if ok {
            out.restored += 1;
        } else {
            tracing::warn!("Could not restore {} to its state before the import", original.path.display());
            out.failed.push(original.path);
        }
    }
    out
}

/// 인스턴스 기록 루트(`STATE_DIR`) 아래: 되돌리지 못한 원래 설정의 보관 폴더를 옮겨 남기는 곳 (`keep_unrestored`)
pub const UNRESTORED: &str = "unrestored-settings";

/// 되돌리지 못한 원래 설정이 있을 때, 인스턴스 폴더와 함께 지워지지 않게 보관 폴더를 통째로 `to`로 옮긴다
pub fn keep_unrestored(instance_dir: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(instance_dir.join(DIR), to)
}

/// 인스턴스 폴더 밖에 있는 서버 폴더 (가져온 서버 등). 인스턴스를 지워도 남는다.
/// 사바쨩이 인스턴스 폴더에서 다른 드라이브로 옮긴 서버 폴더(표시 `OWNED_MARKER`)는 사바쨩 것이라 넣지 않는다 ([`moved_out_folder`])
pub fn linked_folder(working_dir: Option<&str>, instance_dir: &Path) -> Option<String> {
    let dir = working_dir.map(str::trim).filter(|d| !d.is_empty())?;
    (!inside_instance(Path::new(dir), instance_dir) && !saba_chan_updater_lib::component_dirs::is_owned(Path::new(dir))).then(|| dir.to_string())
}

/// 사바쨩이 인스턴스 폴더 밖으로 옮긴 서버 폴더. 인스턴스를 지울 때 함께 지운다
pub fn moved_out_folder(working_dir: Option<&str>, instance_dir: &Path) -> Option<PathBuf> {
    let dir = working_dir.map(str::trim).filter(|d| !d.is_empty())?;
    let dir = Path::new(dir);
    (!inside_instance(dir, instance_dir) && saba_chan_updater_lib::component_dirs::is_owned(dir)).then(|| dir.to_path_buf())
}

/// 인스턴스 폴더 안인가. 링크(정션 등) 아래 데이터 폴더처럼 `is_inside`가 판정하지 못하는 경로는 실제 경로로 보고,
/// 실제 경로를 못 구하면 `..` 없는 글자 그대로로 본다 (밖으로 잘못 보면 인스턴스와 함께 지울 서버 폴더를 "남는다"고 안내한다)
fn inside_instance(path: &Path, instance_dir: &Path) -> bool {
    if crate::module_paths::is_inside(path, &[instance_dir.to_path_buf()]) {
        return true;
    }
    if let (Ok(p), Ok(i)) = (std::fs::canonicalize(path), std::fs::canonicalize(instance_dir)) {
        return p.starts_with(i);
    }
    let plain = !path.components().any(|c| matches!(c, std::path::Component::ParentDir));
    plain && std::path::absolute(path).ok().zip(std::path::absolute(instance_dir).ok()).is_some_and(|(p, i)| p.starts_with(i))
}

/// 옮겨 온 서버 폴더가 놓일 자리: 인스턴스 폴더 안의 `subdir`(모듈 `install_subdir`). 상대 경로의 보통 이름만 받고,
/// 첫 이름이 데몬 항목(`logs`·`migration` 등)이면 거절한다 (모듈이 정한 값으로 서버 폴더를 밖이나 데몬 자리로 옮기지 않게)
pub fn move_target(instance_dir: &Path, subdir: &str) -> Option<PathBuf> {
    let rel = Path::new(subdir);
    let mut parts = rel.components().peekable();
    let first = match parts.peek() {
        Some(std::path::Component::Normal(name)) => name.to_str()?,
        _ => return None,
    };
    let plain = rel.components().all(|c| matches!(c, std::path::Component::Normal(n) if n.to_str().is_some_and(|n| !n.contains(':') && !n.contains('\\'))));
    (plain && !crate::supervisor::is_daemon_entry(first)).then(|| instance_dir.join(rel))
}

/// 가져오기 "옮기기": 서버 폴더(`src`)를 인스턴스 폴더 안(`dest`)으로 옮겨 이 인스턴스에 전속시킨다.
/// 같은 드라이브 안의 이름 바꾸기만 한다(바로 끝나고, 실패하면 아무것도 바뀌지 않는다). 다른 드라이브로 복사하지 않는다.
/// 실패하면 까닭 코드: `source_missing`, `destination_exists`, `move_cross_volume`(다른 드라이브),
/// `move_in_use`(켜진 서버·열린 파일, 권한), `move_failed`
pub fn move_into(src: &Path, dest: &Path) -> Result<(), &'static str> {
    if !src.is_dir() {
        return Err("source_missing");
    }
    if dest.exists() {
        return Err("destination_exists");
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "move_failed")?;
    }
    std::fs::rename(src, dest).map_err(|e| {
        tracing::warn!("Migration: could not move {} to {}: {}", src.display(), dest.display(), e);
        match e.kind() {
            std::io::ErrorKind::CrossesDevices => "move_cross_volume",
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ResourceBusy => "move_in_use",
            // Windows: 다른 프로세스가 쓰는 중(ERROR_SHARING_VIOLATION 32), 다른 드라이브(ERROR_NOT_SAME_DEVICE 17)
            _ if cfg!(windows) && e.raw_os_error() == Some(32) => "move_in_use",
            _ if cfg!(windows) && e.raw_os_error() == Some(17) => "move_cross_volume",
            _ => "move_failed",
        }
    })
}

/// 가져온 폴더에서 사용자에게 미리 알릴 것 (만들기 응답 `notices`):
/// `folder_not_writable` 쓸 수 없는 폴더(Program Files 등, 설정 저장·서버 실행이 실패한다),
/// `server_running` 그 폴더에서 이미 도는 프로그램(사바쨩 밖에서 켠 서버)
pub fn notices(folder: &Path) -> Vec<&'static str> {
    let mut out = Vec::new();
    if folder.is_dir() && !writable(folder) {
        out.push("folder_not_writable");
    }
    let me = std::process::id();
    // 프로세스 경로는 실제 경로로 온다 (macOS의 /var → /private/var 같은 링크): 고른 경로와 실제 경로를 둘 다 본다
    let real = folder.canonicalize().ok();
    let roots: Vec<&Path> = std::iter::once(folder).chain(real.as_deref()).collect();
    if crate::process_monitor::get_running_processes().iter().any(|p| p.pid != me && roots.iter().any(|r| crate::process_monitor::runs_from(p, r))) {
        out.push("server_running");
    }
    out
}

/// 그 폴더에 파일을 만들 수 있는가 (만든 시험 파일은 바로 지운다)
fn writable(folder: &Path) -> bool {
    let probe = folder.join(format!(".saba-write-check-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        // 지난 시험 파일이 남았으면 그것도 치운다
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::remove_file(&probe).is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlinking_puts_back_the_files_as_they_were_before_the_import() {
        let tmp = tempfile::tempdir().unwrap();
        let server = tmp.path().join("기존 서버");
        let instance = tmp.path().join("instance");
        std::fs::create_dir_all(&server).unwrap();
        std::fs::create_dir_all(&instance).unwrap();
        let props = server.join("server.properties");
        std::fs::write(&props, "enable-rcon=true\nmotd=mine\n").unwrap();
        let absent = server.join("eula.txt");

        assert_eq!(save(&instance, &[props.clone(), absent.clone(), props.clone()]).unwrap(), 1);
        assert!(saved(&instance));
        std::fs::write(&props, "enable-rcon=false\nmotd=mine\n").unwrap();
        std::fs::write(&absent, "eula=true\n").unwrap();

        assert_eq!(restore(&instance, |_| true), Restored { restored: 1, failed: vec![] });
        assert_eq!(std::fs::read_to_string(&props).unwrap(), "enable-rcon=true\nmotd=mine\n");
        // 가져오기 전에 없던 파일은 보관하지 않았다: 서버가 쓰는 파일일 수 있어 지우지 않는다
        assert!(absent.exists());
    }

    /// 한 파일을 보관하지 못해도 나머지는 보관하고 목록에 남긴다. 목록을 쓰지 못하면 보관 폴더를 남기지 않는다
    #[test]
    fn a_file_that_cannot_be_kept_does_not_lose_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let server = tmp.path().join("server");
        let instance = tmp.path().join("instance");
        std::fs::create_dir_all(&server).unwrap();
        let (a, b) = (server.join("a.ini"), server.join("b.ini"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        // 첫 파일의 보관 자리를 막는다
        std::fs::create_dir_all(instance.join(DIR).join("0")).unwrap();
        assert_eq!(save(&instance, &[a.clone(), b.clone()]).unwrap(), 1);
        std::fs::write(&b, "changed").unwrap();
        assert_eq!(restore(&instance, |_| true).restored, 1);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");

        let other = tmp.path().join("other");
        std::fs::create_dir_all(other.join(DIR).join(MANIFEST)).unwrap();
        assert!(save(&other, &[a]).is_err());
        assert!(!other.join(DIR).exists(), "copies without a list are not left behind");
    }

    /// 되돌리기는 데몬이 보관한 것만 믿는다: 보관 폴더에 미리 놓여 있던 목록·사본은 보관할 원본이 없어도 남지 않는다
    #[test]
    fn a_list_the_daemon_did_not_write_is_not_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, instance) = (tmp.path().join("server"), tmp.path().join("instance"));
        std::fs::create_dir_all(&server).unwrap();
        std::fs::create_dir_all(instance.join(DIR)).unwrap();
        let target = server.join("server.properties");
        std::fs::write(&target, "motd=mine\n").unwrap();
        std::fs::write(instance.join(DIR).join("9"), "motd=other\n").unwrap();
        let listed = serde_json::to_vec(&[Original { path: target.clone(), copy: "9".into() }]).unwrap();
        std::fs::write(instance.join(DIR).join(MANIFEST), listed).unwrap();

        assert_eq!(save(&instance, &[server.join("missing.ini")]).unwrap(), 0);

        assert!(!saved(&instance));
        assert_eq!(restore(&instance, |_| true), Restored::default());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "motd=mine\n");
    }

    /// 사본 자리가 링크면 되돌리지 않는다 (링크가 가리키는 다른 파일의 내용을 서버 폴더에 옮기지 않게)
    #[cfg(unix)]
    #[test]
    fn a_copy_replaced_by_a_link_is_not_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, instance) = (tmp.path().join("server"), tmp.path().join("instance"));
        std::fs::create_dir_all(&server).unwrap();
        let props = server.join("server.properties");
        std::fs::write(&props, "motd=mine\n").unwrap();
        assert_eq!(save(&instance, std::slice::from_ref(&props)).unwrap(), 1);
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::write(&elsewhere, "not a copy\n").unwrap();
        std::fs::remove_file(instance.join(DIR).join("0")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, instance.join(DIR).join("0")).unwrap();
        std::fs::write(&props, "motd=changed\n").unwrap();

        assert_eq!(restore(&instance, |_| true), Restored { restored: 0, failed: vec![props.clone()] });
        assert_eq!(std::fs::read_to_string(&props).unwrap(), "motd=changed\n");
    }

    /// 인스턴스 폴더 안의 파일(옮겨 온 서버)은 인스턴스와 함께 지워지므로 보관하지 않고, 밖의 파일만 보관한다
    #[test]
    fn only_files_outside_the_instance_folder_are_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let instance = tmp.path().join("instance");
        std::fs::create_dir_all(instance.join("server")).unwrap();
        let inside = instance.join("server").join("server.properties");
        std::fs::write(&inside, "motd=mine\n").unwrap();
        let data = tmp.path().join("Zomboid");
        std::fs::create_dir_all(&data).unwrap();
        let outside = data.join("pvp.ini");
        std::fs::write(&outside, "PVP=true\n").unwrap();

        assert_eq!(save(&instance, &[inside, outside.clone()]).unwrap(), 1);
        std::fs::write(&outside, "PVP=false\n").unwrap();
        assert_eq!(restore(&instance, |_| true), Restored { restored: 1, failed: vec![] });
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "PVP=true\n");
    }

    /// 되돌리기는 원래 자리를 통째로 바꾼다 (그 자리에 그대로 덮어쓰면 쓰다 실패할 때 잘린 파일이 남는다):
    /// 그 자리와 내용을 함께 쓰던 다른 이름(하드 링크)은 바뀌지 않는다
    #[test]
    fn restoring_replaces_the_file_instead_of_writing_into_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, instance) = (tmp.path().join("server"), tmp.path().join("instance"));
        std::fs::create_dir_all(&server).unwrap();
        let props = server.join("server.properties");
        std::fs::write(&props, "motd=mine\n").unwrap();
        assert_eq!(save(&instance, std::slice::from_ref(&props)).unwrap(), 1);
        std::fs::write(&props, "motd=changed\n").unwrap();
        let shared = tmp.path().join("shared.properties");
        std::fs::hard_link(&props, &shared).unwrap();

        assert_eq!(restore(&instance, |_| true), Restored { restored: 1, failed: vec![] });
        assert_eq!(std::fs::read_to_string(&props).unwrap(), "motd=mine\n");
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), "motd=changed\n");
    }

    /// 되돌리지 못한 사본은 인스턴스 폴더와 함께 지우지 않고 다른 자리로 옮겨 남긴다 (원래 설정의 유일한 사본이다)
    #[test]
    fn copies_that_could_not_be_restored_are_moved_out_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.ini");
        std::fs::write(&file, "old").unwrap();
        let instance = tmp.path().join("i");
        save(&instance, std::slice::from_ref(&file)).unwrap();
        assert_eq!(restore(&instance, |_| false).failed, vec![file.clone()]);

        let kept = tmp.path().join("state").join(UNRESTORED).join("i-1");
        keep_unrestored(&instance, &kept).unwrap();

        assert!(!instance.join(DIR).exists());
        assert!(kept.join(MANIFEST).is_file());
        assert_eq!(std::fs::read_to_string(kept.join("0")).unwrap(), "old");
    }

    #[test]
    fn nothing_is_saved_when_no_file_existed() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(save(tmp.path(), &[tmp.path().join("missing.ini")]).unwrap(), 0);
        assert!(!saved(tmp.path()));
        assert_eq!(restore(tmp.path(), |_| true), Restored::default());
    }

    #[test]
    fn a_place_outside_the_server_now_is_not_written() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.ini");
        std::fs::write(&file, "old").unwrap();
        save(&tmp.path().join("i"), std::slice::from_ref(&file)).unwrap();
        std::fs::write(&file, "new").unwrap();

        let out = restore(&tmp.path().join("i"), |_| false);

        assert_eq!(out, Restored { restored: 0, failed: vec![file.clone()] });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
    }

    #[test]
    fn moving_takes_the_whole_folder_into_the_instance_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("기존 서버");
        std::fs::create_dir_all(src.join("world")).unwrap();
        std::fs::write(src.join("server.properties"), "motd=mine\n").unwrap();
        let dest = tmp.path().join("instances").join("id").join("server");

        move_into(&src, &dest).unwrap();

        assert!(!src.exists());
        assert!(dest.join("world").is_dir());
        assert_eq!(std::fs::read_to_string(dest.join("server.properties")).unwrap(), "motd=mine\n");
        assert_eq!(move_into(&src, &tmp.path().join("other")), Err("source_missing"));
        std::fs::create_dir_all(&src).unwrap();
        assert_eq!(move_into(&src, &dest), Err("destination_exists"));
        assert!(src.is_dir(), "a refused move changes nothing");
    }

    /// 옮길 자리는 인스턴스 폴더 안의 하위 폴더만 (모듈의 install_subdir가 절대 경로·`..`이면 거절)
    #[test]
    fn a_move_target_stays_inside_the_instance_folder() {
        let instance = Path::new("/data/instances/id");
        assert_eq!(move_target(instance, "server"), Some(instance.join("server")));
        assert_eq!(move_target(instance, "game/server"), Some(instance.join("game/server")));
        for bad in ["", ".", "..", "../outside", "a/../../b", "/abs", "C:\\x", "C:x", "\\\\host\\share", "logs", "migration"] {
            assert_eq!(move_target(instance, bad), None, "{bad}");
        }
    }

    #[test]
    fn a_writable_folder_raises_no_notice_and_keeps_no_probe_file() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(notices(tmp.path()).is_empty());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_noticed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        // root는 권한과 관계없이 쓸 수 있다
        let root = std::fs::write(tmp.path().join("x"), "").is_ok();
        let got = notices(tmp.path());
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if !root {
            assert_eq!(got, vec!["folder_not_writable"]);
        }
    }

    #[test]
    fn only_a_server_folder_outside_the_instance_folder_is_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let instance = tmp.path().join("instance");
        std::fs::create_dir_all(instance.join("server")).unwrap();
        let outside = tmp.path().join("server");
        std::fs::create_dir_all(&outside).unwrap();
        let outside = outside.to_string_lossy().into_owned();
        assert_eq!(linked_folder(Some(&outside), &instance), Some(outside.clone()));
        assert_eq!(linked_folder(Some(&instance.join("server").to_string_lossy()), &instance), None);
        assert_eq!(linked_folder(None, &instance), None);
        assert_eq!(linked_folder(Some(" "), &instance), None);
    }

    /// 데이터 폴더가 링크(정션·심볼릭 링크) 아래 있어도 인스턴스 폴더 안의 서버는 연결된 폴더가 아니다
    /// (연결로 잘못 보면 "서버 파일은 남는다"고 안내하고 인스턴스와 함께 지운다)
    #[cfg(unix)]
    #[test]
    fn a_server_folder_inside_an_instance_under_a_link_is_not_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(real.join("instance").join("server")).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let instance = link.join("instance");
        assert_eq!(linked_folder(Some(&instance.join("server").to_string_lossy()), &instance), None);
        let through_real = real.join("instance").join("server");
        assert_eq!(linked_folder(Some(&through_real.to_string_lossy()), &instance), None);
        // 글자로는 안이어도 실제로 밖이면 연결된 폴더다 (`..`, 인스턴스 안의 링크가 밖을 가리킴)
        std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
        let up = instance.join("..").join("..").join("outside");
        assert!(linked_folder(Some(&up.to_string_lossy()), &instance).is_some());
        std::os::unix::fs::symlink(tmp.path().join("outside"), real.join("instance").join("away")).unwrap();
        assert!(linked_folder(Some(&instance.join("away").to_string_lossy()), &instance).is_some());
    }
}
