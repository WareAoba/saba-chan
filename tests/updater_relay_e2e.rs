//! 업데이터 릴레이 경로 E2E — mock 릴레이 + mock R2로 확인 → 서명 검증 → 다운로드
//! → 해시 검증 → 적용 → 설치 버전 기록까지 한 번에 돌린다. 변조된 에셋과 신뢰하지 않는 서명도 확인한다.

use axum::{extract::State, http::{HeaderMap, StatusCode}, response::IntoResponse, routing::get, Json, Router};
use saba_chan_updater_lib::signature;
use saba_chan_updater_lib::{relay, Component, UpdateConfig, UpdateManager};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[path = "common/isolated.rs"]
mod isolated;

/// R2에 올라간 module-good 9.0.0 zip (module.toml 하나)
fn good_asset() -> &'static [u8] {
    static ZIP: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    ZIP.get_or_init(|| {
        use std::io::Write;
        let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        out.start_file("module.toml", zip::write::SimpleFileOptions::default()).unwrap();
        out.write_all(b"[module]\nname = \"good\"\nversion = \"9.0.0\"\n").unwrap();
        out.finish().unwrap().into_inner()
    })
}

struct Mock {
    base: String,
    signed: Value,
}

/// 운영 릴레이처럼 `X-Saba-Client: 1`이 없으면 거절한다
fn has_client_header(headers: &HeaderMap) -> bool {
    headers.get(relay::CLIENT_HEADER.0).and_then(|v| v.to_str().ok()) == Some(relay::CLIENT_HEADER.1)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

async fn start_mock(sign_with: &str, key_id: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());

    let manifest = json!({
        "version": "9.0.0",
        "channel": "stable",
        "platform": relay::current_platform(),
        "components": {
            "module-good": {
                "version": "9.0.0",
                "asset": "module-good-9.0.0.zip",
                "sha256": sha256_hex(good_asset()),
                "url": format!("{}/r2/module-good-9.0.0.zip", base),
            },
            "module-bad": {
                "version": "9.0.0",
                "asset": "module-bad-9.0.0.zip",
                // R2가 다른 바이트를 준다 (변조·손상 흉내)
                "sha256": sha256_hex(b"what the manifest promised"),
                "url": format!("{}/r2/module-bad-9.0.0.zip", base),
            }
        }
    });
    let signed = serde_json::to_value(signature::sign(manifest, key_id, sign_with).unwrap()).unwrap();
    let state = Arc::new(Mock { base: base.clone(), signed });
    let older = signature::sign(json!({
        "key": "module-good", "version": "8.0.0", "asset": "module-good-8.0.0.zip",
        "sha256": "a".repeat(64), "url": format!("{base}/r2/module-good-8.0.0.zip")
    }), key_id, sign_with).unwrap();
    let recalled = signature::sign(json!({
        "key": "module-recalled", "version": "9.0.0", "yanked": true
    }), key_id, sign_with).unwrap();
    let versions = json!({ "versions": [older], "yanked": [recalled] });
    let catalog = json!({ "addons": [older], "yanked": [recalled] });

    let app = Router::new()
        .route("/v1/addons/versions", get(move || async move { Json(versions) }))
        .route("/v1/addons/catalog", get(move || async move { Json(catalog) }))
        .route(
            "/v1/updates/check",
            get(|State(m): State<Arc<Mock>>, headers: HeaderMap| async move {
                if !has_client_header(&headers) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                Json(json!({
                    "upToDate": false,
                    "latest": {
                        "version": "9.0.0",
                        "channel": "stable",
                        "manifestUrl": format!("{}/v1/updates/manifest/9.0.0", m.base),
                        "notes": { "ko": "테스트 릴리즈" }
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/updates/manifest/9.0.0",
            get(|State(m): State<Arc<Mock>>, headers: HeaderMap| async move {
                if !has_client_header(&headers) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                Json(m.signed.clone()).into_response()
            }),
        )
        .route("/r2/module-good-9.0.0.zip", get(|| async { good_asset().to_vec() }))
        .route("/r2/module-bad-9.0.0.zip", get(|| async { b"tampered".to_vec() }))
        .with_state(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn manager(relay_url: &str, modules_dir: &std::path::Path) -> UpdateManager {
    let cfg = UpdateConfig {
        relay_url: Some(relay_url.to_string()),
        ..Default::default()
    };
    UpdateManager::new(cfg, &modules_dir.to_string_lossy())
}

/// 이 파일의 시험이 함께 믿는 시험 키 (`TEST_PUBKEY_ENV`는 프로세스에 하나라 시험마다 다른 키를 쓰면 서로 덮는다)
fn test_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let (private, public) = signature::generate_key_pair().unwrap();
        // edition 2024: 환경 변수 쓰기는 unsafe다. 테스트 준비에서만 쓴다
        unsafe { std::env::set_var(signature::TEST_PUBKEY_ENV, &public) };
        private
    })
}

#[tokio::test]
async fn addon_choices_and_reinstall_include_the_newer_signed_app_version() {
    let Some(_) = isolated::data_dir() else { return };
    let base = start_mock(test_key(), signature::TEST_KEY_ID).await;
    let modules = tempfile::tempdir().unwrap();
    let mgr = manager(&base, modules.path());
    let list = mgr.addon_versions("module-good").await.unwrap();
    assert_eq!(
        list.versions.iter().map(|v| v.version.as_str()).collect::<Vec<_>>(),
        ["9.0.0", "8.0.0"]
    );
    let catalog = relay::latest_catalog(Some(&base), "beta").await.unwrap().unwrap();
    assert_eq!(catalog.components["module-good"].sha256, list.versions[0].sha256);
    assert_eq!(catalog.components["module-good"].version, "9.0.0");
}

#[tokio::test]
async fn a_signed_yank_cancels_a_pending_pin_even_without_a_replacement() {
    let Some(_) = isolated::data_dir() else { return };
    use saba_chan_updater_lib::addon_pins::{self, AddonChoice, AddonPin};
    let base = start_mock(test_key(), signature::TEST_KEY_ID).await;
    let modules = tempfile::tempdir().unwrap();
    let mut mgr = manager(&base, modules.path());
    let pin = AddonChoice {
        pinned: Some(AddonPin {
            version: "9.0.0".into(),
            until_newer_than: "9.0.1".into(),
        }),
        pending_version: Some("9.0.0".into()),
    };
    for key in ["module-recalled", "module-unknown"] {
        addon_pins::update(key, |choice| *choice = pin.clone()).unwrap();
    }
    mgr.check_for_updates().await.unwrap();
    assert_eq!(addon_pins::get("module-unknown"), pin);
    assert_eq!(addon_pins::get("module-recalled"), AddonChoice::default());
}

/// 출시 준비 중에는 이 빌드의 행이 아직 없다. 목록이 빈 것과 이전 판밖에 없는 것을 구분한다.
#[tokio::test]
async fn a_catalog_before_publication_keeps_the_installer_downgrade_check() {
    use axum::extract::Query;
    use std::collections::HashMap;

    let Some(_) = isolated::data_dir() else { return };
    let previous = "0.0.1";
    let manifest = signature::sign(
        json!({"version": previous, "channel": "stable", "platform": relay::current_platform(), "components": {}}),
        signature::TEST_KEY_ID,
        test_key(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let latest = move |Query(query): Query<HashMap<String, String>>| async move {
        let releases = if query["current"] == "0.0.0" {
            json!([{"version": previous, "channel": "stable", "manifestUrl": "/previous"}])
        } else {
            json!([])
        };
        Json(json!({"releases": releases}))
    };
    let router = Router::new()
        .route("/v1/updates/latest", get(latest))
        .route("/previous", get(move || async move { Json(manifest) }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let result = relay::latest_catalog(Some(&base), "beta").await;
    assert!(matches!(result, Err(relay::RelayError::Downgrade { offered, .. }) if offered == previous));
}

const NEXT_RC: &str = "9.0.0-rc.3";

/// 설치한 앱에만 0.1.17이 있고 단독 배포는 0.1.15다. 새 앱의 0.1.18이 요구하는 코어만 달리한다.
async fn start_rc_relay(core: &str, next_min: &str) -> (String, Arc<std::sync::atomic::AtomicBool>) {
    let platform = relay::current_platform();
    let key = "module-example";
    let sign = |body| signature::sign(body, signature::TEST_KEY_ID, test_key()).unwrap();
    let component = |version: &str, min: &str| {
        json!({
            "key": key, "version": version, "asset": format!("{key}-{version}.zip"), "sha256": "a".repeat(64),
            "url": format!("https://cdn.example/{key}-{version}.zip"), "requires": { "saba-core": format!(">={min}") }
        })
    };
    let app = |v: &str, addon: &str, min: &str| {
        sign(json!({
            "version": v, "channel": "rc", "platform": platform, "components": { (key): component(addon, min) }
        }))
    };
    let installed = app(core, "0.1.17", core);
    let future = app(NEXT_RC, "0.1.18", next_min);
    let missing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let unavailable = missing.clone();
    let older = sign(component("0.1.15", "0.1.0"));
    let catalog = json!({ "addons": [older] });
    let versions = json!({ "versions": [older] });
    let latest = json!({
        "releases": [{"version": NEXT_RC, "channel": "rc", "manifestUrl": "/next"}],
        "installed": {"version": core, "channel": "rc", "manifestUrl": "/current"}
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/updates/latest", get(move || async move { Json(latest) }))
        .route(
            "/current",
            get(move || async move {
                if unavailable.load(std::sync::atomic::Ordering::Relaxed) {
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    Json(installed).into_response()
                }
            }),
        )
        .route("/next", get(move || async move { Json(future) }))
        .route("/v1/addons/versions", get(move || async move { Json(versions) }))
        .route("/v1/addons/catalog", get(move || async move { Json(catalog) }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, missing)
}

#[tokio::test]
async fn a_beta_client_can_reinstall_its_rc_addon_during_a_core_upgrade() {
    let Some(_) = isolated::data_dir() else { return };
    let core = relay::core_version();
    let platform = relay::current_platform();
    let key = "module-example";
    let (base, missing) = start_rc_relay(&core, NEXT_RC).await;

    let client = relay::RelayClient::new(&base);
    let list = client.fetch_addon_versions(key, &core, "beta").await.unwrap();
    assert_eq!(
        list.versions.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(),
        ["0.1.17", "0.1.15"]
    );
    assert_eq!(list.excluded, ["0.1.18"]);
    let store = relay::latest_catalog(Some(&base), "beta").await.unwrap().unwrap();
    assert_eq!(store.components[key].version, "0.1.17");

    // 과거 릴리즈의 manifest가 없어져도 검증한 새 본체까지 막지 않는다.
    missing.store(true, std::sync::atomic::Ordering::Relaxed);
    let offered = client
        .fetch_verified_release("beta", &platform, &core, "test")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offered.manifest.version, NEXT_RC);
    assert!(
        client.fetch_addon_versions(key, &core, "beta").await.is_err(),
        "do not unpin to a stale fallback"
    );
}

#[tokio::test]
async fn a_deferred_switch_can_still_find_the_version_only_in_the_installed_app() {
    let Some(_) = isolated::data_dir() else { return };
    use saba_chan_updater_lib::addon_pins::{self, AddonChoice, AddonPin};
    let core = relay::core_version();
    let (base, missing) = start_rc_relay(&core, &core).await;
    let modules = tempfile::tempdir().unwrap();
    let dir = modules.path().join("example");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("module.toml"),
        "[module]\nname = \"example\"\nversion = \"0.1.18\"\n",
    )
    .unwrap();
    let config = UpdateConfig {
        relay_url: Some(base),
        channel: "beta".into(),
        ..Default::default()
    };
    let mut mgr = UpdateManager::new(config, &modules.path().to_string_lossy());
    let key = "module-example";
    let list = mgr.addon_versions(key).await.unwrap();
    assert_eq!(
        list.versions.iter().map(|c| c.version.as_str()).collect::<Vec<_>>(),
        ["0.1.18", "0.1.17", "0.1.15"]
    );
    let pending = AddonChoice {
        pinned: Some(AddonPin {
            version: "0.1.17".into(),
            until_newer_than: "0.1.18".into(),
        }),
        pending_version: Some("0.1.17".into()),
    };
    addon_pins::update(key, |choice| *choice = pending.clone()).unwrap();
    let status = mgr.check_for_updates().await.unwrap();
    assert_eq!(addon_pins::get(key), pending);
    let offered = status
        .components
        .iter()
        .find(|c| c.component.manifest_key() == key)
        .unwrap();
    assert!(offered.update_available);
    assert_eq!(offered.latest_version.as_deref(), Some("0.1.17"));

    missing.store(true, std::sync::atomic::Ordering::Relaxed);
    mgr.check_for_updates().await.unwrap();
    assert_eq!(
        addon_pins::get(key),
        pending,
        "a temporary lookup failure must not cancel the choice"
    );
}

#[tokio::test]
async fn relay_update_cycle_verifies_signature_and_hashes() {
    let Some(_) = isolated::data_dir() else { return };
    let base = start_mock(test_key(), signature::TEST_KEY_ID).await;
    let modules = tempfile::tempdir().unwrap();
    // 업데이트 대상은 설치된 모듈뿐이다
    for name in ["good", "bad"] {
        let dir = modules.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.toml"), format!("[module]\nname = \"{}\"\nversion = \"1.0.0\"\n", name)).unwrap();
    }
    let mut mgr = manager(&base, modules.path());

    // 1. 확인: 서명된 manifest에서 두 모듈이 나온다
    let status = mgr.check_for_updates().await.expect("relay check");
    let good = status
        .components
        .iter()
        .find(|c| c.component == Component::Module("good".into()))
        .expect("module-good listed");
    assert!(good.update_available);
    assert_eq!(good.latest_version.as_deref(), Some("9.0.0"));
    assert_eq!(good.release_notes.as_deref(), Some("테스트 릴리즈"));

    // 2. 정상 에셋은 받아지고 해시가 맞는다
    let name = mgr.download_component(&Component::Module("good".into())).await.expect("good download");
    let staged = saba_chan_updater_lib::constants::resolve_staging_dir().join(&name);
    assert_eq!(std::fs::read(&staged).unwrap(), good_asset());

    // 3. 해시가 다른 에셋은 거부되고 스테이징에 남지 않는다
    let err = mgr
        .download_component(&Component::Module("bad".into()))
        .await
        .expect_err("tampered asset must be rejected");
    assert!(err.to_string().contains("SHA-256 mismatch"), "{}", err);
    assert!(!saba_chan_updater_lib::constants::resolve_staging_dir().join("module-bad-9.0.0.zip").exists());

    // 4. 적용: 모듈 폴더가 새 버전으로 바뀌고, 설치 버전이 기록되고, 받은 파일은 남지 않는다
    let (applied, failed) = mgr.apply_target_keys(&["module-good".to_string()], |_, _, _| {}).await;
    assert!(failed.is_empty(), "{:?}", failed);
    assert_eq!(applied.len(), 1, "{:?}", applied);
    let toml = std::fs::read_to_string(modules.path().join("good").join("module.toml")).unwrap();
    assert!(toml.contains("9.0.0"), "{}", toml);
    assert_eq!(UpdateManager::load_installed_manifest().get("module-good").map(String::as_str), Some("9.0.0"));
    let bad = std::fs::read_to_string(modules.path().join("bad").join("module.toml")).unwrap();
    assert!(bad.contains("1.0.0"), "the rejected module stays as it was");
    let good = mgr.get_status().components.into_iter().find(|c| c.component == Component::Module("good".into())).unwrap();
    assert!(!good.update_available && good.current_version == "9.0.0");

    let _ = std::fs::remove_file(staged);
}

#[tokio::test]
async fn manifest_signed_by_unknown_key_is_rejected() {
    let Some(_) = isolated::data_dir() else { return };
    let (private, _) = signature::generate_key_pair().unwrap();
    // 번들 키 ID를 사칭하지만 다른 개인키로 서명
    let base = start_mock(&private, signature::TRUSTED_KEYS[0].0).await;
    let modules = tempfile::tempdir().unwrap();
    // 업데이트 대상은 설치된 모듈뿐이다
    for name in ["good", "bad"] {
        let dir = modules.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.toml"), format!("[module]\nname = \"{}\"\nversion = \"1.0.0\"\n", name)).unwrap();
    }
    let mut mgr = manager(&base, modules.path());

    let err = mgr.check_for_updates().await.expect_err("forged manifest must fail");
    assert!(err.to_string().contains("signature"), "{}", err);
    assert!(mgr.get_status().components.is_empty());
}

/// 판 고르기 시험용 릴레이: `/v1/addons/catalog`는 `offered` 판 하나, `/v1/addons/versions`는 `all` 판 전부를 낸다 (앱 릴리즈는 없다)
struct AddonMock {
    key: String,
    private: String,
    offered: std::sync::Mutex<String>,
    all: Vec<&'static str>,
}

impl AddonMock {
    fn entry(&self, version: &str) -> Value {
        let manifest = json!({ "key": self.key, "version": version, "asset": format!("{}-{version}.zip", self.key),
                               "sha256": "a".repeat(64), "url": format!("https://cdn.example/{}-{version}.zip", self.key) });
        serde_json::to_value(signature::sign(manifest, signature::TEST_KEY_ID, &self.private).unwrap()).unwrap()
    }
}

async fn start_addon_mock(mock: Arc<AddonMock>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/updates/check", get(|| async { Json(json!({ "upToDate": true })) }))
        .route(
            "/v1/addons/catalog",
            get(|State(m): State<Arc<AddonMock>>| async move {
                let offered = m.offered.lock().unwrap().clone();
                Json(json!({ "addons": [m.entry(&offered)], "yanked": [] }))
            }),
        )
        .route(
            "/v1/addons/versions",
            get(|State(m): State<Arc<AddonMock>>| async move {
                Json(json!({ "key": m.key, "versions": m.all.iter().map(|v| m.entry(v)).collect::<Vec<_>>(), "yanked": [], "excluded": [] }))
            }),
        )
        .with_state(mock);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// 고른 판(고정)은 카탈로그가 바꾸기 전 판보다 새 판을 낼 때까지 업데이트로 내지 않는다. 그런 판이 나오면 고정을 풀고 다시 낸다.
/// 켜진 서버를 기다리는 바꾸기는 확인을 다시 해도 고른 판을 받을 것으로 남는다
#[tokio::test]
async fn a_pinned_addon_is_left_alone_until_a_newer_version_than_the_replaced_one() {
    let Some(_) = isolated::data_dir() else { return };
    use saba_chan_updater_lib::addon_pins::{self, AddonPin};
    let private = test_key().to_string();
    let name = format!("pinned{}", std::process::id());
    let key = format!("module-{name}");
    let mock = Arc::new(AddonMock { key: key.clone(), private, offered: std::sync::Mutex::new("0.1.13".into()), all: vec!["0.1.13", "0.1.12"] });
    let base = start_addon_mock(mock.clone()).await;
    let modules = tempfile::tempdir().unwrap();
    let dir = modules.path().join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    let installed = |v: &str| std::fs::write(dir.join("module.toml"), format!("[module]\nname = \"{name}\"\nversion = \"{v}\"\n")).unwrap();
    let mut mgr = manager(&base, modules.path());
    let offered = |status: &saba_chan_updater_lib::UpdateStatus| {
        let c = status.components.iter().find(|c| c.component.manifest_key() == key).expect("listed");
        (c.update_available, c.latest_version.clone().unwrap_or_default())
    };
    let pin = AddonPin { version: "0.1.12".into(), until_newer_than: "0.1.13".into() };

    // 바꾸기를 기다리는 동안(0.1.13이 깔려 있다) 확인은 고른 0.1.12를 받을 것으로 둔다
    installed("0.1.13");
    addon_pins::update(&key, |c| {
        c.pinned = Some(pin.clone());
        c.pending_version = Some("0.1.12".into());
    })
    .unwrap();
    assert_eq!(offered(&mgr.check_for_updates().await.unwrap()), (true, "0.1.12".to_string()));

    // 고른 판이 깔리면 0.1.13은 업데이트로 나오지 않는다
    installed("0.1.12");
    addon_pins::update(&key, |c| c.pending_version = None).unwrap();
    assert!(!offered(&mgr.check_for_updates().await.unwrap()).0);
    assert_eq!(addon_pins::get(&key).pinned, Some(pin));

    // 0.1.13보다 새 판이 나오면 고정을 풀고 자동 업데이트로 돌아간다
    *mock.offered.lock().unwrap() = "0.1.14".into();
    assert_eq!(offered(&mgr.check_for_updates().await.unwrap()), (true, "0.1.14".to_string()));
    assert_eq!(addon_pins::get(&key).pinned, None);
}
