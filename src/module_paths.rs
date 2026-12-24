use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::instance::ServerInstance;
use crate::module_loader::ModuleMetadata;

/// 없는 대상은 가장 가까운 기존 조상까지 검사한다. 허용 루트 안을 가리키는 링크도 거부한다
pub(crate) fn checked_path(path: &Path) -> Option<PathBuf> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let path = std::path::absolute(path).ok()?;
    if !crate::sandbox::plain_local_path(&path) {
        return None;
    }
    let mut current = PathBuf::new();
    let mut missing = Vec::new();
    let mut ancestor = None;
    for component in path.components() {
        current.push(component.as_os_str());
        if !current.has_root() {
            continue;
        }
        if !missing.is_empty() {
            missing.push(component.as_os_str().to_os_string());
            continue;
        }
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() && !system_link(&current, &meta) {
                    return None;
                }
                #[cfg(windows)]
                crate::sandbox::appcontainer::check_existing_path(&current).ok()?;
                ancestor = Some(current.clone());
            }
            // 파일 아래 경로(`level.dat/inside`)도 없는 경로다: 맥·리눅스는 NotFound 대신 NotADirectory를 준다
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                missing.push(component.as_os_str().to_os_string())
            }
            Err(_) => return None,
        }
    }
    let mut real = std::fs::canonicalize(ancestor?).ok()?;
    for component in missing {
        real.push(component);
    }
    Some(real)
}

/// 루트 바로 아래에 OS가 둔 링크(맥의 /var·/tmp → /private/…, 리눅스의 /bin → usr/bin).
/// 루트 폴더에는 관리자만 쓸 수 있으므로 모듈이 만든 링크가 아니다
#[cfg(unix)]
fn system_link(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let root = Path::new("/");
    path.parent() == Some(root)
        && meta.uid() == 0
        && std::fs::metadata(root).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
}

#[cfg(not(unix))]
fn system_link(_path: &Path, _meta: &std::fs::Metadata) -> bool {
    false
}

fn relative_to(path: &Path, root: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for expected in root.components() {
        let actual = parts.next()?;
        if actual != expected {
            return None;
        }
    }
    Some(parts.collect())
}

fn is_daemon_data_path(path: &Path, data_dir: &Path) -> bool {
    let Some(relative) = relative_to(path, data_dir) else { return false };
    if relative.as_os_str().is_empty() { return true; }
    relative.components().next().is_some_and(|part| {
        ["config.json", "settings.json", ".ipc_token"].iter().any(|name| part.as_os_str().to_string_lossy().eq_ignore_ascii_case(name))
    })
}

pub fn is_inside(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(path) = checked_path(path) else { return false };
    roots
        .iter()
        .filter_map(|root| checked_path(root))
        .any(|root| relative_to(&path, &root).is_some())
}

pub(crate) fn data_root_parts(pattern: &str) -> Option<(&str, PathBuf)> {
    let rest = pattern.strip_prefix('{')?;
    let (key, suffix) = rest.split_once('}')?;
    if key.is_empty() || key.contains(['{', '/', '\\', ':']) || suffix.contains(['{', '}', ':']) {
        return None;
    }
    if !suffix.is_empty() && !suffix.starts_with(['/', '\\']) {
        return None;
    }
    let suffix = suffix.trim_start_matches(['/', '\\']);
    if suffix.split(['/', '\\']).any(|part| part == "..") {
        return None;
    }
    let suffix = PathBuf::from(suffix);
    suffix
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        .then_some((key, suffix))
}

pub(crate) fn server_dir(instance: &ServerInstance, instance_dir: &Path, metadata: Option<&ModuleMetadata>) -> PathBuf {
    instance
        .configured_server_dir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_server_dir(instance_dir, metadata))
}

pub(crate) fn default_server_dir(instance_dir: &Path, metadata: Option<&ModuleMetadata>) -> PathBuf {
    let subdir = metadata
        .and_then(|m| m.install.as_ref())
        .map(|i| i.install_subdir.as_deref().unwrap_or("server"))
        .unwrap_or("");
    instance_dir.join(subdir)
}

#[derive(Clone, Debug)]
pub struct Boundary {
    base: PathBuf,
    roots: Vec<PathBuf>,
    instance_dir: Option<PathBuf>,
}

impl Boundary {
    pub(crate) fn for_instance(
        instance: &ServerInstance,
        instance_dir: &Path,
        metadata: Option<&ModuleMetadata>,
    ) -> Self {
        let base = server_dir(instance, instance_dir, metadata);
        let mut roots = vec![base.clone(), instance_dir.to_path_buf()];
        roots.extend(
            crate::supervisor::Supervisor::instance_data_dirs(instance, instance_dir)
                .into_iter()
                .map(PathBuf::from),
        );
        for pattern in metadata.into_iter().flat_map(|m| &m.data_roots) {
            let Some((key, suffix)) = data_root_parts(pattern) else {
                continue;
            };
            let verified = key == "home" && metadata.is_some_and(|m| {
                let entry = crate::plugin::resolve_modules_dir().join(&instance.module_name).join(&m.entry);
                crate::sandbox::trust_of_entry(&entry) == saba_chan_updater_lib::integrity::Trust::Verified
            });
            let root = if key == "home" && verified {
                std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
            } else if key == "home" {
                None
            } else if instance.user_settings.contains(key) || instance.imported_settings.contains(key) {
                instance
                    .module_settings
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                    .map(PathBuf::from)
            } else {
                None
            };
            if let Some(root) = root.filter(|r| r.is_absolute()) {
                roots.push(root.join(suffix));
            }
        }
        Self {
            base,
            roots,
            instance_dir: Some(instance_dir.to_path_buf()),
        }
    }

    pub(crate) fn for_install(base: &Path, instance: Option<Self>) -> Self {
        let mut boundary = instance.unwrap_or_else(|| Self {
            base: base.to_path_buf(),
            roots: vec![],
            instance_dir: None,
        });
        boundary.base = base.to_path_buf();
        boundary.roots.push(base.to_path_buf());
        boundary
    }

    /// 한 응답에 든 여러 경로가 기준 폴더 검사를 공유한다. 파일을 실제로 다룰 때는 다시 검사한다.
    pub(crate) fn checked(&self) -> Option<CheckedBoundary<'_>> {
        let data_dir = checked_path(&saba_chan_updater_lib::constants::resolve_data_dir())?;
        let instance = match &self.instance_dir {
            Some(dir) => Some(checked_path(dir)?),
            None => None,
        };
        let roots = self.roots.iter().filter_map(|root| {
            if Some(root) == self.instance_dir.as_ref() {
                instance.clone()
            } else {
                checked_path(root)
            }
        }).collect();
        Some(CheckedBoundary { base: &self.base, data_dir, instance, roots })
    }

    pub(crate) fn resolve(&self, path: &Path) -> Option<PathBuf> {
        self.checked()?.resolve(path)
    }

    /// 파일을 공유할 수 있는 서버만 골라 모듈에 실제 월드 경로를 묻는다.
    pub(crate) fn overlaps(&self, targets: &[PathBuf]) -> bool {
        self.roots
            .iter()
            .any(|root| targets.iter().any(|p| saba_chan_updater_lib::paths_overlap(root, p)))
    }

    pub(crate) fn may_share_files(&self, other: &Self) -> bool {
        self.overlaps(&other.roots)
    }

    pub(crate) fn returned_paths(&self, result: &mut Value, module: &str, function: &str) -> anyhow::Result<()> {
        for field in ["install_path", "executable_path"] {
            let Some(path) = result.get(field).and_then(Value::as_str) else {
                continue;
            };
            if path.trim().is_empty() {
                result[field] = Value::Null;
                continue;
            }
            let resolved = self
                .resolve(Path::new(path))
                .ok_or_else(|| outside(module, function, path))?;
            result[field] = serde_json::json!(resolved);
        }
        Ok(())
    }
}

/// 경계의 기준 폴더만 확인한 결과다. 대상 경로는 호출마다 링크와 실제 위치를 확인한다.
pub(crate) struct CheckedBoundary<'a> {
    base: &'a Path,
    data_dir: PathBuf,
    instance: Option<PathBuf>,
    roots: Vec<PathBuf>,
}

impl CheckedBoundary<'_> {
    pub(crate) fn resolve(&self, path: &Path) -> Option<PathBuf> {
        let path = std::path::absolute(self.base.join(path)).ok()?;
        let real = checked_path(&path)?;
        if is_daemon_data_path(&real, &self.data_dir) {
            return None;
        }
        if let Some(relative) = self.instance.as_ref().and_then(|dir| relative_to(&real, dir)) {
            let first = relative.components().next()?;
            if crate::supervisor::is_daemon_entry(&first.as_os_str().to_string_lossy()) {
                return None;
            }
        }
        self.roots
            .iter()
            .any(|root| relative_to(&real, root).is_some())
            .then_some(path)
    }

    pub(crate) fn is_root(&self, path: &Path) -> bool {
        checked_path(path).is_none_or(|real| self.roots.contains(&real))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn relative_module_paths_use_the_same_base_as_the_game() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("instance");
        let game = tmp.path().join("game");
        let mut inst = ServerInstance::new("g", "g");
        inst.executable_path = Some("bin/game".into());
        assert_eq!(server_dir(&inst, &dir, None), dir);
        inst.executable_path = Some(game.join("run.exe").to_string_lossy().into_owned());
        let paths = Boundary::for_instance(&inst, &dir, None);
        assert_eq!(paths.resolve(Path::new("world")).unwrap(), game.join("world"));
        inst.working_dir = Some(dir.to_string_lossy().into_owned());
        assert_eq!(server_dir(&inst, &dir, None), dir);
    }

    /// 맥의 /var·/tmp(→ /private/…)처럼 OS가 둔 링크는 따라간다. 사용자가 만든 링크는 지금처럼 막는다
    #[cfg(unix)]
    #[test]
    fn links_the_system_owns_are_followed_and_user_links_are_not() {
        let system = ["/bin", "/lib", "/var", "/tmp"].into_iter().map(Path::new).find(|p| {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink() && std::os::unix::fs::MetadataExt::uid(&m) == 0)
        });
        let Some(system) = system else {
            eprintln!("no root-owned top-level link here; nothing to check");
            return;
        };
        let real = std::fs::canonicalize(system).unwrap();
        assert_eq!(checked_path(&system.join("x")), Some(real.join("x")));
        assert!(is_inside(&system.join("x"), &[real.clone()]));

        let tmp = tempfile::tempdir().unwrap();
        let mine = tmp.path().join("mine");
        std::os::unix::fs::symlink(&real, &mine).unwrap();
        assert_eq!(checked_path(&mine.join("x")), None);
    }

    #[test]
    fn daemon_data_files_are_never_in_a_component_boundary() {
        let data = Path::new("C:/Users/test/AppData/Roaming/saba-chan");
        assert!(is_daemon_data_path(data, data));
        for name in ["config.json", "settings.json", ".ipc_token"] {
            assert!(is_daemon_data_path(&data.join(name), data));
        }
        assert!(!is_daemon_data_path(&data.join("instances/id/server/world"), data));
    }

    #[cfg(windows)]
    #[test]
    fn contract_paths_windows_does_not_merge_unicode_sibling_names() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("straße");
        let sibling = tmp.path().join("strasse");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let secret = sibling.join("secret.txt");
        std::fs::write(&secret, "outside").unwrap();
        assert!(!is_inside(&secret, std::slice::from_ref(&allowed)));
        std::fs::create_dir_all(tmp.path().join("AsciiRoot/world")).unwrap();
        assert!(is_inside(&tmp.path().join("ASCIIROOT/WORLD"), &[tmp.path().join("asciiroot")]));
    }

    #[test]
    fn contract_paths_external_roots_need_a_user_choice_or_migration_import() {
        let tmp = tempfile::tempdir().unwrap();
        let instance_dir = tmp.path().join("instance");
        let outside = tmp.path().join("chosen");
        std::fs::create_dir_all(&instance_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let meta = crate::module_loader::parse_module_toml("[module]\nschema_version = 1\nname = 'g'\nversion = '1'\nentry = 'lifecycle.py'\n\n[[settings.fields]]\nname = 'data'\ntype = 'file'\n\n[install]\nmethod = 'manual'\n\n[extensions.saba-core]\ndata_roots = ['{data}', '{home}/Worlds']\n").unwrap();
        let mut instance = ServerInstance::new("g", "g");
        instance.module_settings.insert("data".into(), json!(&outside));
        let target = outside.join("deleted/world");
        assert!(Boundary::for_instance(&instance, &instance_dir, Some(&meta))
            .resolve(&target)
            .is_none());
        instance.user_settings.insert("data".into());
        assert!(Boundary::for_instance(&instance, &instance_dir, Some(&meta))
            .resolve(&target)
            .is_some());
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap();
        assert!(Boundary::for_instance(&instance, &instance_dir, Some(&meta))
            .resolve(&home.join("Worlds/secret"))
            .is_none());
        instance.user_settings.clear();
        instance.imported_settings.insert("data".into());
        let boundary = Boundary::for_instance(&instance, &instance_dir, Some(&meta));
        assert!(boundary.resolve(&target).is_some());
        assert_eq!(
            boundary.resolve(Path::new("world")).unwrap(),
            instance_dir.join("server/world")
        );
        for daemon in [
            "instance.json",
            "run/x",
            "RUN/x",
            "settings.json.",
            "SETTIN~1.JSO",
            "run:x",
        ] {
            assert!(boundary.resolve(&instance_dir.join(daemon)).is_none(), "{daemon}");
        }
        assert!(boundary.resolve(&instance_dir).is_none());
        let encoded = serde_json::to_value(&instance).unwrap();
        let restored: ServerInstance = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.imported_settings, instance.imported_settings);
    }
}

pub(crate) fn outside(module: &str, function: &str, path: impl std::fmt::Display) -> anyhow::Error {
    crate::plugin::ModuleCallError::from_response(serde_json::json!({
        "success": false, "error_code": "module_path_outside", "module": module,
        "function": function, "phase": "path", "stderr_tail": [],
        "error": format!("{} returned a path outside this instance's allowed roots: {}", function, path),
    }))
    .into()
}
