//! 모듈 폴더·ZIP을 읽어 들이는 로더

use super::*;
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::collections::BTreeMap;
use anyhow::Result;
use zip::ZipArchive;

const MODULE_ARCHIVE_DOWNLOAD_LIMIT: u64 = 128 * 1024 * 1024;
const MODULE_ARCHIVE_LIMITS: crate::archive::Limits = crate::archive::Limits {
    what: "Module archive",
    entries: 20_000,
    expanded: 1024 * 1024 * 1024,
};

/// 모듈 폴더 하나를 데몬과 같은 규칙으로 읽는다 (`saba-core module validate`)
pub fn load_module_dir(module_path: &Path) -> Result<LoadedModule> {
    let toml_path = module_path.join("module.toml");
    let content = fs::read_to_string(&toml_path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", toml_path.display(), e))?;
    let module = LoadedModule {
        metadata: Arc::new(parse_module_toml(&content)?),
        path: module_path.to_string_lossy().to_string(),
        source: module_path.to_string_lossy().to_string(),
    };
    module.check_loadable()?;
    Ok(module)
}

/// module.toml 스키마 v1의 JSON Schema (편집기 자동완성·모듈 저장소 CI 검증용)
pub fn module_json_schema() -> serde_json::Value {
    // 모듈 저장소가 받는 draft-07(`definitions`)로 낸다. schemars 1.x의 기본은 2020-12(`$defs`)다
    let schema = schemars::generate::SchemaSettings::draft07().into_generator().into_root_schema_for::<ModuleToml>();
    serde_json::to_value(schema).unwrap_or_default()
}

#[derive(Default)]
struct Discovery {
    modules: Arc<Vec<LoadedModule>>,
    errors: Vec<ModuleLoadError>,
}

pub struct ModuleLoader {
    pub(crate) modules_dir: String,
    /// 자주 부르는 곳이 목록을 함께 본다. 목록과 오류는 항상 같은 탐색 결과다.
    cache: RwLock<Option<Discovery>>,
}

impl ModuleLoader {
    pub fn new(modules_dir: &str) -> Self {
        Self {
            modules_dir: modules_dir.to_string(),
            cache: RwLock::new(None),
        }
    }

    /// 마지막 탐색에서 로드하지 못한 모듈과 이유
    pub fn load_errors(&self) -> Vec<ModuleLoadError> {
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|d| d.errors.clone())
            .unwrap_or_default()
    }

    /// 모듈 디렉토리 경로 반환
    pub fn modules_dir(&self) -> &str {
        &self.modules_dir
    }

    /// 모듈 폴더를 옮긴 뒤 새 폴더를 보게 한다 (`/api/system/paths/move`). 캐시는 비운다
    pub fn set_modules_dir(&mut self, modules_dir: &str) {
        self.modules_dir = modules_dir.to_string();
        self.invalidate_cache();
    }

    /// 캐시를 무효화합니다 (새로운 모듈이 추가되었을 때 호출)
    pub fn invalidate_cache(&self) {
        *self.cache.write().unwrap_or_else(|e| e.into_inner()) = None;
        tracing::info!("Module cache invalidated");
    }

    /// 모듈 디렉터리에서 모든 사용 가능한 모듈 발견 (ZIP 및 폴더 모두 지원)
    pub fn discover_modules(&self) -> Result<Vec<LoadedModule>> {
        Ok(self.modules()?.as_ref().clone())
    }

    /// 캐시한 모듈 목록을 복제 없이 돌려준다. 캐시가 비었으면 모듈 폴더를 다시 읽는다
    pub fn modules(&self) -> Result<Arc<Vec<LoadedModule>>> {
        if let Some(discovery) = self.cache.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(discovery.modules.clone());
        }
        // 동시에 들어온 요청이 같은 ZIP을 풀거나, 경로 변경 뒤 옛 목록을 게시하지 않게 한다.
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(discovery) = cache.as_ref() {
            return Ok(discovery.modules.clone());
        }
        let discovery = self.scan()?;
        let modules = discovery.modules.clone();
        *cache = Some(discovery);
        Ok(modules)
    }

    fn scan(&self) -> Result<Discovery> {
        let entries = match fs::read_dir(&self.modules_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Discovery::default()),
            Err(e) => return Err(e.into()),
        };
        let mut folders = Vec::new();
        let mut archives = Vec::new();
        let mut errors = Vec::new();
        let mut failed = |path: &Path, error: anyhow::Error| {
            tracing::warn!("Failed to load module from {}: {}", path.display(), error);
            errors.push(ModuleLoadError::new(path, &error));
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.is_dir() && path.join("module.toml").is_file() {
                match load_module_dir(&path) {
                    Ok(module) => folders.push((entry.file_name() != module.metadata.name.as_str(), path, module)),
                    Err(e) => failed(&path, e),
                }
            } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) && path.is_file() {
                archives.push(path);
            }
        }

        // 같은 ID는 정식 이름의 폴더, 다른 이름의 폴더, ZIP 순으로 고르고 동순위는 경로 순으로 고른다.
        folders.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        archives.sort();
        let mut modules = BTreeMap::new();
        for (_, path, module) in folders {
            match unique_id(&module, &modules) {
                Ok(id) => {
                    modules.insert(id, module);
                }
                Err(e) => failed(&path, e),
            }
        }
        for path in archives {
            match self.load_module_from_zip(&path, &modules) {
                Ok(module) => {
                    modules.insert(module.metadata.name.to_ascii_lowercase(), module);
                }
                Err(e) => failed(&path, e),
            }
        }
        Ok(Discovery {
            modules: Arc::new(modules.into_values().collect()),
            errors,
        })
    }

    fn load_module_from_zip(&self, zip_path: &Path, loaded: &BTreeMap<String, LoadedModule>) -> Result<LoadedModule> {
        let file = fs::File::open(zip_path)?;
        if file.metadata()?.len() > MODULE_ARCHIVE_DOWNLOAD_LIMIT {
            anyhow::bail!("Module archive exceeds the download size limit");
        }
        let mut archive = ZipArchive::new(file)?;
        crate::archive::check(&mut archive, &MODULE_ARCHIVE_LIMITS)?;
        // 가장 얕은 module.toml이 든 폴더가 모듈이다. 같은 깊이에서 두 개를 찾으면 구분할 수 없다.
        let mut roots = Vec::new();
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let path = saba_chan_updater_lib::zip_entry_path(&entry, &MODULE_ARCHIVE_LIMITS)?;
            if !entry.is_dir() && path.file_name().is_some_and(|name| name == "module.toml") {
                roots.push((path.components().count(), path));
            }
        }
        roots.sort();
        let Some((depth, manifest)) = roots.first() else {
            anyhow::bail!("No module.toml found in ZIP")
        };
        if roots.get(1).is_some_and(|other| other.0 == *depth) {
            anyhow::bail!("Multiple module roots in ZIP");
        }
        let base = Path::new(&self.modules_dir).join(".extracted");
        fs::create_dir_all(&base)?;
        if !fs::symlink_metadata(&base)?.is_dir() {
            anyhow::bail!("Module extraction folder must be a directory");
        }
        // 같은 볼륨에서 준비해 폴더 모듈과 같은 검사를 통과한 뒤에만 교체한다.
        let staging = tempfile::tempdir_in(&base)?;
        crate::archive::extract(archive, staging.path(), &MODULE_ARCHIVE_LIMITS)?;
        let root = staging.path().join(manifest.parent().unwrap_or(Path::new("")));
        let mut module = load_module_dir(&root)?;
        unique_id(&module, loaded)?;
        let dest = base.join(&module.metadata.name);
        if !same_files(&root, &dest).unwrap_or(false) {
            crate::utils::swap_dir(&root, &dest)?;
        }
        module.path = dest.to_string_lossy().into_owned();
        module.source = zip_path.to_string_lossy().into_owned();
        Ok(module)
    }
    /// 모듈 이름으로 모듈 조회
    pub fn get_module(&self, name: &str) -> Result<LoadedModule> {
        let modules = self.modules()?;
        modules
            .iter()
            .find(|m| m.metadata.name == name)
            .cloned()
            .ok_or_else(|| match self.load_failure(name) {
                // 있지만 이 데몬으로는 못 쓰는 모듈: "없음" 대신 이유를 준다
                Some(failed) => anyhow::anyhow!(failed.error),
                None => anyhow::anyhow!("Module '{}' not found", name),
            })
    }

    /// 이름이 `name`인 모듈을 읽었지만 쓸 수 없었다면 그 기록
    pub fn load_failure(&self, name: &str) -> Option<ModuleLoadError> {
        // module.toml을 끝까지 읽지 못한 실패(더 새 스키마 등)는 이름이 없어 모듈 폴더 이름으로 찾는다
        let folder = |e: &ModuleLoadError| Path::new(&e.path).file_name().is_some_and(|f| f == name);
        self.cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .errors
            .iter()
            .find(|e| e.module.as_deref().map_or_else(|| folder(e), |m| m == name))
            .cloned()
    }
}

fn unique_id(module: &LoadedModule, loaded: &BTreeMap<String, LoadedModule>) -> Result<String> {
    let id = module.metadata.name.to_ascii_lowercase();
    if let Some(other) = loaded.get(&id) {
        anyhow::bail!("Duplicate module ID '{}' already loaded from {}", id, other.source);
    }
    Ok(id)
}

/// 내용이 같은 ZIP을 새로 읽을 때 실행 중인 모듈의 파일과 워커를 그대로 둔다.
/// 파일 수와 내용까지 비교한다. 링크나 추가된 파일이 있으면 다시 설치한다.
fn same_files(staged: &Path, current: &Path) -> std::io::Result<bool> {
    use saba_chan_updater_lib::integrity::compute_sha256;
    let mut dirs = vec![(staged.to_owned(), current.to_owned())];
    while let Some((src, dst)) = dirs.pop() {
        if !dst.symlink_metadata()?.is_dir() {
            return Ok(false);
        }
        let mut existing = fs::read_dir(&dst)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<std::collections::HashSet<_>>>()?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            if !existing.remove(&entry.file_name()) {
                return Ok(false);
            }
            let other = dst.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                dirs.push((entry.path(), other));
            } else {
                let meta = other.symlink_metadata()?;
                if !meta.is_file()
                    || entry.metadata()?.len() != meta.len()
                    || compute_sha256(&entry.path()).map_err(std::io::Error::other)?
                        != compute_sha256(&other).map_err(std::io::Error::other)?
                {
                    return Ok(false);
                }
            }
        }
        if !existing.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}
