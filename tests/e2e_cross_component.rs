//! 컴포넌트 간 E2E 테스트: `tests/fixtures/e2e-mock-module`(Python lifecycle)과 시험 모듈을 임시 폴더에 두고
//! 데몬을 띄워 API로 모듈 호출·설정·이벤트까지 본다. Python 3이 있어야 한다

mod common;

use saba_core::supervisor::Supervisor;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{sleep, Duration};
use std::fs;
use serde_json::{json, Value};

// ── 테스트 인프라 ──

/// 작업자만 시험할 때도 동의·설치 기록과 익스텐션을 실제 사용자 폴더에 쓰지 않는다.
/// 환경 변수는 프로세스 전체가 공유하므로 모듈을 만들기 전에 한 번만 바꾼다.
fn setup_e2e_dirs() -> (std::path::PathBuf, std::path::PathBuf) {
    static DIRS: std::sync::OnceLock<(std::path::PathBuf, std::path::PathBuf)> = std::sync::OnceLock::new();
    DIRS.get_or_init(|| {
        let root = tempfile::Builder::new().prefix("saba-e2e-").tempdir().unwrap().keep();
        let data = root.join("data");
        let modules = root.join("modules");
        let extensions = data.join("extensions");
        fs::create_dir_all(&extensions).unwrap();
        // edition 2024: 환경 변수 쓰기는 unsafe다. 시험 준비에서만 쓴다.
        unsafe {
            std::env::set_var("SABA_DATA_DIR", &data);
            std::env::set_var("SABA_MODULES_PATH", &modules);
            std::env::set_var("SABA_EXTENSIONS_DIR", extensions);
        }
        create_e2e_modules_dir(&modules);
        (data, modules)
    })
    .clone()
}

/// `needs-ext-module`이 요구하는 익스텐션 id
const REQUIRED_EXTENSION: &str = "e2e_required_ext";

fn create_e2e_modules_dir(tmp: &std::path::Path) {
    fs::create_dir_all(tmp).expect("create e2e modules dir");

    // e2e-mock-module fixture 복사
    let fixture_src = std::path::Path::new("./tests/fixtures/e2e-mock-module");
    let dest = tmp.join("e2e-mock");
    fs::create_dir_all(&dest).expect("create mock module dest");

    for entry in fs::read_dir(fixture_src).expect("read fixture dir") {
        let entry = entry.expect("read entry");
        let target = dest.join(entry.file_name());
        fs::copy(entry.path(), &target).expect("copy fixture file");
    }

    // 기본 test-module도 생성 (모듈이 2개 이상이어야 멀티모듈 시나리오 검증 가능)
    let test_mod = tmp.join("test-module");
    fs::create_dir_all(&test_mod).expect("create test-module dir");
    fs::write(
        test_mod.join("module.toml"),
        r#"[module]
name = "test-module"
version = "0.0.1"
description = "Basic test fixture"
author = "ci"
game_name = "TestGame"
display_name = "Test Module"
entry = "lifecycle.py"

[protocols]
supported = ["stdin"]

[commands]

[[commands.fields]]
name = "say"
label = "Say"
method = "console"
console_template = "say {message}"
inputs = [{ name = "message", type = "text", label = "Message", required = true }]

[[commands.fields]]
name = "delay"
method = "console"
console_template = "after {seconds}"
reply_pattern = '(?m)^finished [0-9]+$'
inputs = [{name="seconds", type="integer", required=true, min=0, syntax="word"}]

[[commands.fields]]
name = "local-only"
method = "in_game"

[aliases.commands.say]
aliases = ["말"]

[errors]
server_not_running = "The test server is off"

[patterns]
stamp = '\[\d{2}:\d{2}\]'

[[syntax_highlight.rules]]
name = "time"
pattern = '{stamp} '
color = 'info'
"#,
    )
    .expect("write test module.toml");
    fs::write(test_mod.join("lifecycle.py"), "# minimal\n")
        .expect("write test lifecycle.py");

    // REST 접속값이 든 설정을 `[protocols.rest]`로 밝히는 모듈
    let rest_mod = tmp.join("rest-module");
    fs::create_dir_all(&rest_mod).expect("create rest-module dir");
    fs::write(
        rest_mod.join("module.toml"),
        r#"[module]
name = "rest-module"
version = "0.0.1"
description = "REST settings fixture"
author = "ci"
game_name = "RestGame"
display_name = "Rest Module"
entry = "lifecycle.py"

[protocols]
supported = ["rest"]
primary = "rest"

[protocols.rest]
port_setting = "api_port"
password_setting = "admin_pw"
username = "operator"

[[settings.fields]]
name = "api_port"
label = "API Port"
type = "number"
port = true
default = 8300

[[settings.fields]]
name = "admin_pw"
label = "Admin Password"
type = "password"
"#,
    )
    .expect("write rest module.toml");
    fs::write(rest_mod.join("lifecycle.py"), "# minimal\n").expect("write rest lifecycle.py");

    // 익스텐션을 `[install] requires_extensions`로 요구하는 모듈
    let needs_ext = tmp.join("needs-ext-module");
    fs::create_dir_all(&needs_ext).expect("create needs-ext-module dir");
    fs::write(
        needs_ext.join("module.toml"),
        format!("[module]\nschema_version = 1\nname = \"needs-ext-module\"\nversion = \"0.0.1\"\nentry = \"lifecycle.py\"\n\n[module.dependencies]\next-{REQUIRED_EXTENSION} = \">=0.0.2\"\n\n[install]\nrequires_extensions = [\"{REQUIRED_EXTENSION}\"]\n"),
    )
    .expect("write needs-ext module.toml");
    fs::write(needs_ext.join("lifecycle.py"), "# minimal\n").expect("write needs-ext lifecycle.py");

    // 각 서버가 같은 외부 폴더에서 고른 월드만 백업한다.
    let worlds = tmp.join("external-world");
    fs::create_dir_all(&worlds).unwrap();
    fs::write(
        worlds.join("module.toml"),
        r#"[module]
schema_version = 1
name = "external-world"
version = "1.0.0"
entry = "lifecycle.py"
[backup]
hook = true
[[settings.fields]]
name = "storage"
type = "file"
[[settings.fields]]
name = "slot"
type = "text"
[extensions.saba-core]
data_roots = ["{storage}"]
"#,
    )
    .unwrap();
    fs::write(
        worlds.join("lifecycle.py"),
        r#"import json, os, sys
action = sys.argv[1]
if action == "functions":
    print(json.dumps({"success": True, "functions":["backup_paths", "reset_preview", "reset_server", "configure", "import_settings"]}))
    sys.exit()
cfg = json.load(sys.stdin)
if action in ("configure", "import_settings"):
    path = os.path.join(cfg["working_dir"], "settings.ini")
    if action == "configure":
        with open(path, "w") as f:
            f.write(cfg["settings"]["slot"])
    with open(path) as f:
        print(json.dumps({"success": True, "settings": {"slot": f.read()}}))
    sys.exit()
world = os.path.join(cfg["storage"], cfg["slot"] + ".dat")
result = {"success": True}
if action == "backup_paths":
    result["success"] = cfg["slot"] != "unavailable"
    result["paths"] = [world]
elif action == "reset_preview":
    result["scopes"] = [
        {"id":"world", "items":[{"paths":[world]}]},
        {"id":"settings", "items":[{"paths":["settings.ini"]}]},
    ]
elif action == "reset_server":
    result["selected"] = cfg.get("scope", "default")
print(json.dumps(result))
"#,
    )
    .unwrap();

    for name in [
        "e2e-mock",
        "test-module",
        "rest-module",
        "needs-ext-module",
        "external-world",
    ] {
        saba_core::sandbox::set_consent(saba_core::sandbox::Consent::Unisolated, &format!("module-{name}"), true)
            .expect("consent to the copied test module");
    }
}

/// IPC 서버를 부팅합니다. 모듈 디렉토리는 E2E fixture를 사용합니다.
async fn boot_e2e_ipc() -> (
    String,
    Arc<RwLock<Supervisor>>,
    tokio::task::JoinHandle<()>,
    std::path::PathBuf, // modules_dir (cleanup용)
    std::path::PathBuf, // instances_dir (cleanup용)
    std::path::PathBuf, // data_dir (cleanup용 — SABA_DATA_DIR 격리)
) {
    let (data_dir, modules_dir) = setup_e2e_dirs();
    let instances_dir = tempfile::Builder::new()
        .prefix("saba-e2e-instances-")
        .tempdir()
        .unwrap()
        .keep();

    let supervisor = Arc::new(RwLock::new(
        Supervisor::new_with_instances_dir(
            modules_dir.to_str().unwrap(),
            &instances_dir.to_string_lossy(),
        ),
    ));
    {
        let mut sup = supervisor.write().await;
        sup.initialize().await.expect("supervisor init failed");
    }

    let (base_url, server_task) = common::serve_ipc(supervisor.clone(), Arc::new(())).await;

    (base_url, supervisor, server_task, modules_dir, instances_dir, data_dir)
}

fn cleanup_dirs(modules_dir: &std::path::Path, instances_dir: &std::path::Path, data_dir: &std::path::Path) {
    let _ = fs::remove_dir_all(instances_dir);
    // modules_dir·data_dir는 프로세스 내 모든 테스트가 공유하므로 지우지 않는다 (boot_e2e_ipc 참고)
    let _ = (modules_dir, data_dir);
}

/// 인스턴스 생성 시 비동기 프로비저닝(mock 모듈은 최신 2.0.0 설치)이 같은
/// working_dir에 version.txt를 쓴다. 테스트가 직접 파일을 쓰기 전에 끝날 때까지 기다린다.
/// Windows 러너에서 다른 테스트와 함께 돌면 Python 기동이 느려 30초를 넘길 때가 있다: 넉넉히 2분
async fn wait_for_provision(base_url: &str, client: &reqwest::Client, name: &str) {
    let mut last = Value::Null;
    for _ in 0..1200 {
        last = client
            .get(format!("{}/api/provision-progress/{}", base_url, name))
            .send().await.unwrap()
            .json().await.unwrap();
        if !last["active"].as_bool().unwrap_or(false) || last["done"].as_bool().unwrap_or(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("provisioning of {} did not finish: {}", name, last);
}

/// Python 실행 파일 경로를 찾습니다 (시스템 Python 또는 saba-chan venv)
fn find_python() -> Option<String> {
    // Windows: python.exe, Unix: python3
    let candidates = if cfg!(windows) {
        vec!["python", "python3", "py"]
    } else {
        vec!["python3", "python"]
    };

    for candidate in candidates {
        let result = std::process::Command::new(candidate)
            .arg("--version")
            .output();
        if let Ok(output) = result {
            if output.status.success() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

// ── 데몬 → 모듈 발견 → 메타데이터 스키마 계약 (E2E) ──

#[tokio::test]
async fn e2e_module_discovery_and_metadata_schema() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // 모듈 목록 조회
    let resp = client
        .get(format!("{}/api/modules", base_url))
        .send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let json: Value = resp.json().await.unwrap();
    let modules = json["modules"].as_array().expect("modules array");

    // e2e-mock + test-module = 최소 2개
    assert!(
        modules.len() >= 2,
        "Expected at least 2 modules, got {}",
        modules.len()
    );

    for module in modules {
        let name = module["name"].as_str().expect("module must have a string 'name'");
        assert!(module["version"].as_str().is_some(), "module '{name}' must have a string 'version'");
        for cmd in module["commands"]["fields"].as_array().into_iter().flatten() {
            assert!(cmd["name"].as_str().is_some() && cmd["label"].as_str().is_some(), "command in '{name}' must have 'name' and 'label': {cmd}");
        }
    }

    // e2e-mock 모듈 존재 및 스키마 검증
    let mock_module = modules
        .iter()
        .find(|m| m["name"].as_str() == Some("e2e-mock"))
        .expect("e2e-mock module must be discovered");

    assert_eq!(mock_module["version"].as_str(), Some("1.0.0"));
    assert!(
        mock_module.get("settings").is_some(),
        "Module must expose settings schema"
    );

    // settings 필드 검증
    if let Some(settings) = mock_module.get("settings") {
        if let Some(fields) = settings.get("fields").and_then(|v| v.as_array()) {
            let field_names: Vec<&str> = fields
                .iter()
                .filter_map(|f| f["name"].as_str())
                .collect();
            assert!(
                field_names.contains(&"server_name"),
                "settings must contain 'server_name', got: {:?}",
                field_names
            );
            assert!(
                field_names.contains(&"max_players"),
                "settings must contain 'max_players', got: {:?}",
                field_names
            );
        }
    }

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// module.toml `[patterns]` 조각은 데몬이 로드할 때 푼다: API에는 풀린 정규식만 실린다
#[tokio::test]
async fn e2e_module_patterns_reach_the_api_expanded() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let json: Value = client.get(format!("{}/api/modules", base_url)).send().await.unwrap().json().await.unwrap();
    let module = json["modules"].as_array().unwrap().iter().find(|m| m["name"] == "test-module").expect("test-module");
    assert_eq!(module["syntax_highlight"]["rules"][0]["pattern"], r"(?:\[\d{2}:\d{2}\]) ", "{}", module["syntax_highlight"]);

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 인스턴스 CRUD → Python lifecycle 호출 검증 ──

#[tokio::test]
async fn e2e_instance_lifecycle_with_python_module() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // ── 1) 인스턴스 생성
    let instance_name = format!("test-e2e-{}", common::free_port());
    let create_resp = client
        .post(format!("{}/api/instances", base_url))
        .json(&json!({
            "name": instance_name,
            "module_name": "e2e-mock",
        }))
        .send().await.unwrap();
    assert_eq!(
        create_resp.status(),
        reqwest::StatusCode::CREATED,
        "Instance creation should return 201"
    );
    let create_json: Value = create_resp.json().await.unwrap();
    let instance_id = create_json["id"].as_str().expect("must have instance id");
    assert!(!instance_id.is_empty());

    // 설치가 서버 파일을 쓰는 동안 설정 저장은 instance_busy로 거절되므로 (GUI도 설치 중엔 설정을 열지 않는다) 끝나기를 기다린다
    for _ in 0..600 {
        let progress: Value = client
            .get(format!("{}/api/provision-progress/{}", base_url, instance_name))
            .send().await.unwrap()
            .json().await.unwrap();
        if progress["active"] == json!(false) || progress["done"] == json!(true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // ── 2) 인스턴스 조회 — 필드 정합성
    let get_resp = client
        .get(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await.unwrap();
    assert_eq!(get_resp.status(), reqwest::StatusCode::OK);
    let get_json: Value = get_resp.json().await.unwrap();
    assert_eq!(get_json["name"].as_str(), Some(instance_name.as_str()));
    assert_eq!(get_json["module_name"].as_str(), Some("e2e-mock"));

    // ── 3) 서버 목록에 인스턴스 반영 검증
    let servers_resp = client
        .get(format!("{}/api/servers", base_url))
        .send().await.unwrap();
    let servers_json: Value = servers_resp.json().await.unwrap();
    let server_ids: Vec<&str> = servers_json["servers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s.get("id").or_else(|| s.get("instance_id")).and_then(|v| v.as_str()))
        .collect();
    assert!(
        server_ids.contains(&instance_id),
        "Instance must appear in server list"
    );

    // ── 4) 인스턴스 설정 업데이트 (common fields: port, rcon_port 등)
    let update_resp = client
        .patch(format!("{}/api/instance/{}", base_url, instance_id))
        .json(&json!({
            "port": 27016,
            "server_name": "E2E Updated Server",
            "max_players": 50
        }))
        .send().await.unwrap();
    assert!(
        update_resp.status().is_success(),
        "Instance update should succeed, got: {} — {}",
        update_resp.status(),
        update_resp.text().await.unwrap_or_default()
    );

    // ── 5) 업데이트 후 조회 — 변경 반영 확인
    let get_updated = client
        .get(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await.unwrap();
    let updated_json: Value = get_updated.json().await.unwrap();
    // port는 공통 필드
    if let Some(port) = updated_json.get("port").and_then(|v| v.as_u64()) {
        assert_eq!(port, 27016, "Updated port should be 27016");
    }
    // module_settings에 server_name이 반영되었는지 확인
    let settings = updated_json.get("module_settings")
        .or_else(|| updated_json.get("settings"));
    if let Some(s) = settings {
        if let Some(name) = s.get("server_name").and_then(|v| v.as_str()) {
            assert_eq!(name, "E2E Updated Server");
        }
    }

    // ── 6) 삭제 (설치 중에는 삭제를 받지 않는다: 프로비저닝이 끝나기를 기다린다)
    wait_for_provision(&base_url, &client, &instance_name).await;
    let delete_resp = client
        .delete(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await.unwrap();
    assert_eq!(delete_resp.status(), reqwest::StatusCode::OK);

    // ── 7) 삭제 후 404
    let gone_resp = client
        .get(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await.unwrap();
    assert_eq!(gone_resp.status(), reqwest::StatusCode::NOT_FOUND);

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 설정 API 라운드트립 (GUI config + Bot config) ──

#[tokio::test]
async fn e2e_config_roundtrip() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // ── GUI 설정 저장
    let gui_config = json!({
        "autoRefresh": false,
        "refreshInterval": 5000,
        "ipcPort": 57474,
        "consoleBufferSize": 1000,
        "autoGeneratePasswords": true,
        "portConflictCheck": false,
        "discordToken": "test-token-e2e",
        "discordAutoStart": true,
    });
    let save_resp = client
        .put(format!("{}/api/config/gui", base_url))
        .json(&gui_config)
        .send().await.unwrap();
    // 저장은 성공 or 아직 미구현이었으면 404
    if save_resp.status().is_success() {
        // 로드하여 라운드트립 검증
        let load_resp = client
            .get(format!("{}/api/config/gui", base_url))
            .send().await.unwrap();
        if load_resp.status().is_success() {
            let loaded: Value = load_resp.json().await.unwrap();
            assert_eq!(loaded["autoRefresh"], json!(false));
            assert_eq!(loaded["refreshInterval"], json!(5000));
        }
    }

    // ── Bot 설정 저장
    let bot_config = json!({
        "prefixes": ["!test"],
        "mode": "local",
        "moduleAliases": {"e2e-mock": "mock"},
        "commandAliases": {},
        "musicEnabled": false,
    });
    let save_bot = client
        .put(format!("{}/api/config/bot", base_url))
        .json(&bot_config)
        .send().await.unwrap();
    if save_bot.status().is_success() {
        let load_bot = client
            .get(format!("{}/api/config/bot", base_url))
            .send().await.unwrap();
        if load_bot.status().is_success() {
            let loaded_bot: Value = load_bot.json().await.unwrap();
            assert_eq!(loaded_bot["prefixes"], json!(["!test"]));
        }
    }

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 클라이언트 등록/하트비트 프로토콜 ──

#[tokio::test]
async fn e2e_launch_preview_binds_typed_args_and_saves_extra_args() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();
    let name = format!("preview-{}", common::free_port());
    let created: Value = client
        .post(format!("{}/api/instances", base_url))
        .json(&json!({ "name": name, "module_name": "e2e-mock" }))
        .send().await.unwrap()
        .json().await.unwrap();
    let id = created["id"].as_str().expect("instance id").to_string();
    // 설치 중에는 설정 저장이 409 instance_busy다 (작업 잠금)
    wait_for_provision(&base_url, &client, &name).await;
    let preview = |body: Value| {
        let (client, url) = (client.clone(), format!("{}/api/instance/{}/launch-preview", base_url, id));
        async move { client.post(url).json(&body).send().await.unwrap().json::<Value>().await.unwrap() }
    };

    // 친 인자가 필드로 읽히고, 나머지는 추가 인자로 남아 끝에 붙는다. 비밀번호는 가린다
    let v = preview(json!({
        "settings": { "admin_password": "hunter22" },
        "extra_args": "-Xmx4G -maxplayers 20 --motd \"My Server\"",
    })).await;
    assert_eq!(v["success"], true, "{}", v);
    assert_eq!(v["has_launch_args"], true);
    assert_eq!(v["settings_from_args"], json!({ "memory": "4G", "max_players": 20 }));
    assert_eq!(v["extra_args"], json!(["--motd", "My Server"]));
    assert_eq!(v["extra_args_text"], "--motd \"My Server\"");
    assert_eq!(v["errors"], json!([]));
    let args: Vec<&str> = v["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert!(args.ends_with(&["-Xmx4G", "-Xms4G", "-maxplayers", "20", "-adminpassword", "***", "--motd", "My Server"]), "{:?}", args);
    assert!(!v["command_line"].as_str().unwrap().contains("hunter22"));

    // 형식이 틀리면 필드로 넣지 않고 오류 (양쪽 방향)
    let v = preview(json!({ "settings": { "memory": "4GB" }, "extra_args": ["-Xmx4096"] })).await;
    let errors: Vec<(Value, &str, &str)> = v["errors"].as_array().unwrap().iter()
        .map(|e| (e["arg"].clone(), e["field"].as_str().unwrap(), e["expected"].as_str().unwrap()))
        .collect();
    assert_eq!(errors, [(Value::Null, "memory", "memory_size"), (json!("-Xmx4096"), "memory", "memory_size")]);

    // 저장: 형식이 틀린 값은 400 invalid_format, 추가 인자는 인스턴스에 남는다
    let bad = client.patch(format!("{}/api/instance/{}", base_url, id))
        .json(&json!({ "memory": "4 G" })).send().await.unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(bad.json::<Value>().await.unwrap()["error_code"], "invalid_format");
    let ok = client.patch(format!("{}/api/instance/{}", base_url, id))
        .json(&json!({ "memory": "1024M", "extra_args": "--motd \"My Server\"" })).send().await.unwrap();
    assert!(ok.status().is_success(), "{}", ok.status());
    let servers: Value = client.get(format!("{}/api/servers", base_url)).send().await.unwrap().json().await.unwrap();
    let me = servers["servers"].as_array().unwrap().iter().find(|s| s["id"] == id.as_str()).unwrap();
    assert_eq!(me["extra_args"], json!(["--motd", "My Server"]));
    let v = preview(json!({})).await;
    let args = v["args"].as_array().unwrap();
    assert!(args.contains(&json!("-Xmx1024M")) && args.ends_with(&[json!("--motd"), json!("My Server")]), "{}", v);

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

#[tokio::test]
async fn e2e_client_registration_heartbeat() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // ── 1) 클라이언트 등록
    let reg_resp = client
        .post(format!("{}/api/client/register", base_url))
        .json(&json!({"kind": "gui", "pid": 4321, "installRoot": "C:\\Saba"}))
        .send().await.unwrap();
    
    if reg_resp.status().is_success() {
        let reg_json: Value = reg_resp.json().await.unwrap();
        let client_id = reg_json["client_id"].as_str()
            .or_else(|| reg_json["id"].as_str());
        
        if let Some(cid) = client_id {
            // ── 2) 하트비트
            let hb_resp = client
                .post(format!("{}/api/client/{}/heartbeat", base_url, cid))
                .json(&json!({}))
                .send().await.unwrap();
            assert!(
                hb_resp.status().is_success(),
                "Heartbeat should succeed, got: {}",
                hb_resp.status()
            );

            // ── 2-1) 인스톨러가 볼 목록: 알려 준 PID·설치 폴더가 그대로 보인다
            let list: Value = client
                .get(format!("{}/api/clients", base_url))
                .send().await.unwrap()
                .json().await.unwrap();
            let me = list["clients"].as_array().unwrap().iter().find(|c| c["id"] == cid).cloned();
            // resident: 창 없이 트레이만 든 GUI인가 (등록·heartbeat가 알린다. 알리지 않았으면 false)
            assert_eq!(
                me,
                Some(json!({"id": cid, "kind": "gui", "pid": 4321, "installRoot": "C:\\Saba", "resident": false}))
            );

            // ── 3) 등록 해제
            let unreg_resp = client
                .delete(format!("{}/api/client/{}/unregister", base_url, cid))
                .send().await.unwrap();
            assert!(
                unreg_resp.status().is_success(),
                "Unregister should succeed, got: {}",
                unreg_resp.status()
            );
        }
    }

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 크로스 컴포넌트: 인스턴스 운영 중 상태 조회 ──

#[tokio::test]
async fn e2e_cross_component_simultaneous_operation() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // ── A) 인스턴스 생성 (모듈 사이드)
    let inst_name = format!("test-cross-{}", common::free_port());
    let create_resp = client
        .post(format!("{}/api/instances", base_url))
        .json(&json!({
            "name": inst_name,
            "module_name": "e2e-mock",
        }))
        .send().await.unwrap();
    assert_eq!(create_resp.status(), reqwest::StatusCode::CREATED);
    let inst_json: Value = create_resp.json().await.unwrap();
    let instance_id = inst_json["id"].as_str().unwrap();

    // ── C) 상태 조회

    // 모듈 사이드: 서버 목록에 인스턴스 존재
    let servers = client
        .get(format!("{}/api/servers", base_url))
        .send().await.unwrap();
    let servers_json: Value = servers.json().await.unwrap();
    let has_instance = servers_json["servers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| {
            s.get("id").or_else(|| s.get("instance_id"))
                .and_then(|v| v.as_str()) == Some(instance_id)
        });
    assert!(has_instance, "Instance should be in server list");

    // health 엔드포인트도 정상
    let health = client
        .get(format!("{}/health", base_url))
        .send().await.unwrap();
    assert_eq!(health.status(), reqwest::StatusCode::OK);

    // ── D) 정리 (설치 중에는 삭제를 받지 않는다)
    wait_for_provision(&base_url, &client, &inst_name).await;
    let _ = client
        .delete(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await;

    sleep(Duration::from_millis(2000)).await;

    // ── E) 정리 후 상태 일관성 확인
    let final_servers = client
        .get(format!("{}/api/servers", base_url))
        .send().await.unwrap();
    let final_json: Value = final_servers.json().await.unwrap();
    let still_exists = final_json["servers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| {
            s.get("id").or_else(|| s.get("instance_id"))
                .and_then(|v| v.as_str()) == Some(instance_id)
        });
    assert!(
        !still_exists,
        "Deleted instance should not appear in server list"
    );

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 모듈 Python lifecycle 직접 호출 검증 ──

#[test]
fn e2e_python_sdk_contract() {
    let python = find_python().expect("Python 3 is required for the SDK contract");
    let output = std::process::Command::new(python)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/test_daemon_rcon.py"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run SDK contract");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// 모듈 공용 도우미 (정지 절차, `키=값` 설정 파일, 설정 키 표, 로그 진단, 내려받기·압축 풀기, 공용 문구)
#[test]
fn e2e_python_shared_helpers() {
    let python = find_python().expect("Python 3 is required for the shared helpers");
    let output = std::process::Command::new(python)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/test_shared_helpers.py"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run shared helper tests");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[tokio::test]
async fn e2e_python_lifecycle_direct_call() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let python = find_python().expect("Python 3 is required for lifecycle calls");
    let entry = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/e2e-mock-module/lifecycle.py"
    );
    let call = async |function: &str, config: Value| -> Value {
        let mut child = tokio::process::Command::new(&python)
            .args([entry, function])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|e| panic!("could not start {function}: {e}"));
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&serde_json::to_vec(&config).unwrap()).await.unwrap();
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "{function}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{function}: {e}: {}", String::from_utf8_lossy(&output.stdout)))
    };

    let work = tempfile::tempdir().unwrap();
    let validated = call(
        "validate",
        json!({"server_executable": "", "working_dir": work.path(), "port": 27015}),
    )
    .await;
    assert_eq!(validated["success"], true);
    assert!(validated["issues"].is_array());

    let launch = call(
        "get_launch_command",
        json!({"server_executable": "mock.exe", "working_dir": work.path(), "port": 27015}),
    )
    .await;
    assert_eq!(launch["success"], true);
    assert!(launch["program"].is_string());
    assert!(launch["args"].is_array());

    let stopped = call("stop", json!({"pid": 12345, "force": false})).await;
    assert_eq!(stopped["success"], true);

    let command = call("command", json!({"command": "backup", "args": {"target": "world"}})).await;
    assert_eq!(command["success"], true);
    assert!(command["result"].as_str().is_some_and(|s| s.contains("backup")));
}

// ── API 스키마 계약: 에러 응답 일관성 ──

/// 없는 인스턴스에 대한 요청은 404와 `error` 칸으로 답한다
#[tokio::test]
async fn e2e_api_error_schema_consistency() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let get = client.get(format!("{}/api/instance/nonexistent-id", base_url)).send().await.unwrap();
    let command = client
        .post(format!("{}/api/instance/nonexistent-id/command", base_url))
        .json(&json!({ "command": "status", "args": {} }))
        .send().await.unwrap();
    for resp in [get, command] {
        let (url, status) = (resp.url().clone(), resp.status());
        let body: Value = resp.json().await.unwrap_or(json!({}));
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{url}: {body}");
        assert!(body["error"].as_str().is_some_and(|e| !e.is_empty()), "{url} must have an 'error' field, got: {body}");
    }

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

#[tokio::test]
async fn event_stream_reports_who_ran_what_and_replays_after_reconnect() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // 다른 테스트도 같은 버스에 내므로 이 테스트의 인스턴스 id로 골라 본다
    async fn find(resp: &mut reqwest::Response, needle: &str) -> String {
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(block) = text.split("\n\n").find(|b| b.contains(needle)) {
                return block.to_string();
            }
            let chunk = tokio::time::timeout_at(deadline, resp.chunk()).await.expect("event arrives").unwrap().expect("stream open");
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    let mut live = client.get(format!("{}/api/events", base_url)).send().await.unwrap();
    assert_eq!(live.headers()["content-type"], "text/event-stream");
    client
        .post(format!("{}/api/instance/event-probe/start", base_url))
        .header("X-Saba-Client", "cli")
        .send()
        .await
        .unwrap();
    let block = find(&mut live, "event-probe").await;
    assert!(block.contains("event: action.run"), "{}", block);
    let data: Value = serde_json::from_str(block.lines().find_map(|l| l.strip_prefix("data: ")).unwrap()).unwrap();
    assert_eq!((data["source"].as_str(), data["action"].as_str(), data["ok"].as_bool()), (Some("cli"), Some("start"), Some(false)));
    assert!(data["at"].is_u64());

    // 놓친 건은 다시 붙을 때 마지막 번호 뒤부터 받는다
    let id: u64 = block.lines().find_map(|l| l.strip_prefix("id: ")).unwrap().parse().unwrap();
    let mut again = client
        .get(format!("{}/api/events", base_url))
        .header("Last-Event-ID", (id - 1).to_string())
        .send()
        .await
        .unwrap();
    assert!(find(&mut again, "event-probe").await.contains(&format!("id: {}", id)));

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// 켠 익스텐션 목록은 이 프로세스의 테스트가 함께 쓰는 설정이다. 작업자는 그 목록이 바뀌면 새로 뜨므로,
/// 목록을 바꾸는 테스트와 작업자 재사용을 보는 테스트는 겹치지 않게 돈다
static EXTENSION_LIST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 시험 파일을 쓰거나 지우기 전에 외부 설정이 시험 폴더를 벗어나지 않았는지 확인한다.
fn fixture_extensions(data_dir: &std::path::Path) -> std::path::PathBuf {
    let root = saba_chan_updater_lib::constants::resolve_extensions_dir();
    assert_eq!(root, data_dir.join("extensions"));
    root
}

/// 익스텐션이 입력을 그대로 돌려줘도 민감한 값은 HTTP 응답과 감사 로그에 남지 않는다.
#[tokio::test]
async fn command_endpoint_protects_extension_inputs_and_audits_once() {
    let _extension_list = EXTENSION_LIST.lock().await;
    let (base, sup, task, modules, instances, data) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();
    let id = "e2e_credential_probe";
    let dir = fixture_extensions(&data).join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("manifest.json"),
        json!({
            "schema_version":1, "id":id, "name":"Credential probe", "version":"0.0.1",
            "python_modules":{"probe":"probe.py"},
            "commands":[{"name":"identify", "module":"probe", "function":"echo", "inputs":[
                {"name":"code", "type":"password", "required":true},
                {"name":"number", "type":"integer", "required":true}
            ]}]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("probe.py"),
        r#"import json, sys
def echo(ctx):
    return {"success":True, "message":ctx["args"]["code"]}
if __name__ == "__main__":
    print(json.dumps(echo(json.load(sys.stdin))))
"#,
    )
    .unwrap();
    saba_core::sandbox::set_consent(saba_core::sandbox::Consent::Unisolated, &format!("ext-{id}"), true).unwrap();
    client
        .post(format!("{base}/api/extensions/rescan"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{base}/api/extensions/{id}/enable"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let inst = saba_core::instance::ServerInstance::new("probe", "test-module");
    let instance_id = inst.id.clone();
    sup.write().await.instance_store.add(inst).unwrap();
    let url = format!("{base}/api/instance/{instance_id}/command");
    let list: Value = client
        .get(format!("{url}s"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let field = list["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "identify")
        .unwrap();
    assert_eq!(field["sensitive"], true);
    assert_eq!(field["transport"], "extension");
    for (number, status) in [(json!(1.5), 400), (json!(2), 200)] {
        let resp = client
            .post(&url)
            .json(&json!({"command":"identify","mode":"form","args":{"code":"TEST_ONLY","number":number}}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), status);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["sensitive"], true);
        assert!(!body.to_string().contains("TEST_ONLY"));
        if status == 200 {
            assert_eq!(body["outcome"], "confirmed");
        }
    }
    let audit: Value = client
        .get(format!("{base}/api/audit?instance={instance_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(audit["entries"].as_array().unwrap().len(), 2);
    assert_eq!(audit["entries"][0]["outcome"], "confirmed");
    assert_eq!(audit["entries"][1]["outcome"], "failed");
    assert!(!audit.to_string().contains("TEST_ONLY"));
    task.abort();
    cleanup_dirs(&modules, &instances, &data);
}

/// manifest `hooks`의 `event:<종류>`: 이벤트 버스에 난 일을 익스텐션 Python이 데이터와 함께 받는다
#[tokio::test]
async fn extension_event_hook_receives_bus_event_with_its_data() {
    let _extension_list = EXTENSION_LIST.lock().await;
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let id = "e2e_event_probe";
    let ext_dir = fixture_extensions(&d_dir).join(id);
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(
        ext_dir.join("manifest.json"),
        json!({
            "schema_version": 1, "id": id, "name": "Event probe", "version": "0.0.1",
            "python_modules": { "probe": "probe.py" },
            "hooks": { "event:e2e.hook_probe": { "module": "probe", "function": "seen" } }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        ext_dir.join("probe.py"),
        r#"import json, os, sys

def seen(ctx):
    out = os.environ.get("SABA_EXTENSION_DATA_DIR") or os.path.dirname(os.path.abspath(__file__))
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "seen.json"), "w", encoding="utf-8") as f:
        json.dump(ctx, f)
    return {"success": True}

if __name__ == "__main__":
    print(json.dumps(globals()[sys.argv[1]](json.load(sys.stdin))))
"#,
    )
    .unwrap();
    saba_core::sandbox::set_consent(saba_core::sandbox::Consent::Unisolated, &format!("ext-{id}"), true).unwrap();
    client.post(format!("{}/api/extensions/rescan", base_url)).send().await.unwrap();
    let enabled = client.post(format!("{}/api/extensions/{}/enable", base_url, id)).send().await.unwrap();
    assert!(enabled.status().is_success(), "{}", enabled.text().await.unwrap());

    saba_core::events::emit("e2e.hook_probe", json!({ "instanceId": "probe-1", "ok": true }));

    // 격리 실행은 그 실행의 뿌리 안 전용 폴더에, 격리 없는 실행은 익스텐션 폴더에 쓴다
    let own_root = saba_core::sandbox::extension_data_root(&d_dir, Some(&saba_core::sandbox::appcontainer::component_tag(&format!("ext-{id}"))));
    let outputs = [own_root.join(id).join("seen.json"), ext_dir.join("seen.json")];
    let mut seen = None;
    for _ in 0..600 {
        if let Some(text) = outputs.iter().find_map(|p| fs::read_to_string(p).ok()) {
            seen = serde_json::from_str::<Value>(&text).ok();
            if seen.is_some() {
                break;
            }
        }
        sleep(Duration::from_millis(100)).await;
    }
    let seen = seen.expect("the extension's event hook ran");
    assert_eq!(seen["event"], "e2e.hook_probe");
    assert_eq!((seen["data"]["instanceId"].as_str(), seen["data"]["ok"].as_bool()), (Some("probe-1"), Some(true)));
    assert!(seen["id"].is_u64() && seen["data"]["at"].is_u64(), "{}", seen);

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// 설치 API(`POST /api/extensions/{id}/install`): 모듈이 `requires_extensions`로 요구하는 익스텐션은
/// 그 모듈의 서버가 켜져 있는 동안 409 `in_use`(`related`에 서버 이름)로 바꾸지 않고, 꺼지면 설치 단계로 넘어간다
#[tokio::test]
async fn extension_install_api_refuses_to_replace_an_extension_a_running_server_requires() {
    let _extension_list = EXTENSION_LIST.lock().await;
    let (base_url, sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let ext_dir = fixture_extensions(&d_dir).join(REQUIRED_EXTENSION);
    fs::create_dir_all(&ext_dir).unwrap();
    let manifest = ext_dir.join("manifest.json");
    fs::write(&manifest, json!({ "schema_version": 1, "id": REQUIRED_EXTENSION, "name": "Required", "version": "0.0.1" }).to_string()).unwrap();
    let key = format!("ext-{REQUIRED_EXTENSION}");
    saba_chan_updater_lib::integrity::record_install(&key, &[manifest]).unwrap();
    saba_chan_updater_lib::integrity::set_official(&key, true).unwrap();
    client.post(format!("{}/api/extensions/rescan", base_url)).send().await.unwrap();

    // 필수 익스텐션이 활성화돼도 선언한 최저 버전보다 낮으면 생성 전에 거절한다.
    let enabled = client.post(format!("{base_url}/api/extensions/{REQUIRED_EXTENSION}/enable")).send().await.unwrap();
    assert!(enabled.status().is_success(), "{}", enabled.text().await.unwrap());
    let response = client.post(format!("{base_url}/api/instances/check"))
        .json(&json!({"name":"too-old","module_name":"needs-ext-module"})).send().await.unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error_code"], "module_dependency_unsatisfied", "{body}");
    assert_eq!(body["missing_dependencies"], json!([format!("ext-{REQUIRED_EXTENSION} >=0.0.2 (installed 0.0.1)")]));

    let instance = saba_core::instance::ServerInstance::new("needs-ext", "needs-ext-module");
    let server = instance.id.clone();
    sup.write().await.instance_store.add(instance).unwrap();
    let install = || async {
        let resp = client.post(format!("{}/api/extensions/{}/install", base_url, REQUIRED_EXTENSION)).send().await.unwrap();
        (resp.status(), resp.json::<Value>().await.unwrap())
    };

    sup.read().await.tracker.track(&server, std::process::id());
    let (status, body) = install().await;
    assert_eq!((status, body["error_code"].as_str(), &body["related"]), (reqwest::StatusCode::CONFLICT, Some("in_use"), &json!(["needs-ext"])), "{body}");

    // 꺼진 뒤에는 막지 않는다: 시험 익스텐션은 카탈로그에 없으니 받기 단계에서 끝난다
    let _ = sup.read().await.tracker.untrack(&server);
    let (status, body) = install().await;
    assert_ne!(status, reqwest::StatusCode::CONFLICT, "{body}");
    assert!(matches!(body["error_code"].as_str(), Some("not_in_manifest" | "manifest_fetch_failed")), "{body}");

    let _ = fs::remove_dir_all(&ext_dir);
    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// manifest `gui.assets`: 허락한 익스텐션 GUI가 그 폴더 안의 파일을 여러 단계 경로로 받는다
#[tokio::test]
async fn extension_gui_assets_are_served_from_the_manifest_folder() {
    let _extension_list = EXTENSION_LIST.lock().await;
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let root = fixture_extensions(&d_dir);
    fs::create_dir_all(&root).unwrap();
    let ext = tempfile::Builder::new().prefix("e2e-assets-").tempdir_in(&root).unwrap();
    let id = ext.path().file_name().unwrap().to_string_lossy().into_owned();
    fs::write(
        ext.path().join("manifest.json"),
        json!({ "schema_version": 1, "id": id, "name": "Assets", "version": "0.0.1", "gui": { "bundle": "gui.js", "assets": "img" } }).to_string(),
    )
    .unwrap();
    fs::write(ext.path().join("gui.js"), "window.x = 1").unwrap();
    fs::create_dir_all(ext.path().join("img").join("cat")).unwrap();
    fs::write(ext.path().join("img").join("cat").join("idle.webp"), "RIFF").unwrap();
    client.post(format!("{}/api/extensions/rescan", base_url)).send().await.unwrap();
    let enabled = client.post(format!("{}/api/extensions/{}/enable", base_url, id)).send().await.unwrap();
    assert!(enabled.status().is_success(), "{}", enabled.text().await.unwrap());
    let key = format!("ext-{id}");
    saba_core::sandbox::set_consent(saba_core::sandbox::Consent::ExtensionGui, &key, true).unwrap();

    let served = client.get(format!("{}/api/extensions/{}/gui/assets/cat/idle.webp", base_url, id)).send().await.unwrap();
    assert_eq!(served.status(), reqwest::StatusCode::OK);
    assert_eq!(served.text().await.unwrap(), "RIFF");
    let missing = client.get(format!("{}/api/extensions/{}/gui/assets/cat/run.webp", base_url, id)).send().await.unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    saba_core::sandbox::set_consent(saba_core::sandbox::Consent::ExtensionGui, &key, false).unwrap();
    client.post(format!("{}/api/extensions/{}/disable", base_url, id)).send().await.unwrap();
    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

// ── 버전 관리 — 자동 감지·저장·백업·복원 (E2E) ──

#[tokio::test]
async fn e2e_version_auto_detect_and_persist() {
    // get_installed_version API 호출 시 감지된 버전이 인스턴스에 자동 저장되는지 검증
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }

    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // 1. 인스턴스 생성
    let create_resp = client
        .post(format!("{}/api/instances", base_url))
        .json(&json!({
            "name": "VersionTest",
            "module_name": "e2e-mock"
        }))
        .send().await.unwrap();
    assert!(create_resp.status().is_success());
    let created: Value = create_resp.json().await.unwrap();
    let instance_id = created["id"].as_str().unwrap().to_string();
    wait_for_provision(&base_url, &client, "VersionTest").await;

    // 2. 인스턴스의 working_dir 경로를 확인하여 version.txt 작성
    // (인스턴스 생성 시 working_dir가 자동 설정될 수 있으므로 실제 경로에 맞춤)
    let inst_resp = client
        .get(format!("{}/api/instance/{}", base_url, instance_id))
        .send().await.unwrap();
    let inst_data: Value = inst_resp.json().await.unwrap();

    let work_dir = inst_data.get("working_dir")
        .and_then(|v| v.as_str())
        .map(std::path::PathBuf::from);

    // working_dir가 없으면 직접 생성
    let work_dir = if let Some(wd) = work_dir {
        fs::create_dir_all(&wd).unwrap();
        wd
    } else {
        let wd = std::env::temp_dir().join(format!("saba-e2e-version-{}", common::free_port()));
        fs::create_dir_all(&wd).unwrap();
        // module_settings에 working_dir 추가
        let _ = client
            .patch(format!("{}/api/instance/{}", base_url, instance_id))
            .json(&json!({ "working_dir": wd.to_string_lossy(), "server_name": "VersionTest" }))
            .send().await.unwrap();
        wd
    };
    fs::write(work_dir.join("version.txt"), "1.21.1").unwrap();

    // 3. get_installed_version 호출 → 자동 저장 검증
    let detect_resp = client
        .get(format!("{}/api/instance/{}/installed-version", base_url, instance_id))
        .send().await.unwrap();
    assert!(detect_resp.status().is_success());
    let detect: Value = detect_resp.json().await.unwrap();
    assert_eq!(detect["success"].as_bool(), Some(true), "detect result: {}", detect);
    assert_eq!(detect["version"].as_str(), Some("1.21.1"));

    // 4. 서버 리스트에서 저장된 버전 확인
    let list_resp = client
        .get(format!("{}/api/servers", base_url))
        .send().await.unwrap();
    let list_json: Value = list_resp.json().await.unwrap();
    let server = list_json["servers"].as_array().unwrap().iter()
        .find(|s| s["id"].as_str() == Some(&instance_id))
        .expect("instance in server list after detect");
    assert_eq!(
        server["server_version"].as_str(),
        Some("1.21.1"),
        "Detected version must be persisted to instance"
    );

    // cleanup
    let _ = fs::remove_dir_all(&work_dir);
    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

#[tokio::test]
async fn e2e_shared_external_world_reset_respects_the_chosen_scope() {
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }
    let (base, sup, task, modules, instances, data) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();
    let storage = instances.join("shared");
    fs::create_dir_all(&storage).unwrap();
    fs::write(storage.join("one.dat"), "live").unwrap();
    let make = |name: &str| {
        let mut inst = saba_core::instance::ServerInstance::new(name, "external-world");
        inst.module_settings.insert("storage".into(), json!(storage));
        inst.module_settings.insert("slot".into(), json!("one"));
        inst.user_settings.insert("storage".into());
        inst
    };
    let mut own = make("a");
    let mut other = make("b");
    let work = instances.join("other-files");
    fs::create_dir_all(&work).unwrap();
    other.working_dir = Some(work.to_string_lossy().into_owned());
    let endpoint = format!("{base}/api/instance/{}/server/reset", own.id);
    let reset = |scope: &str| client.post(&endpoint).json(&json!({ "scope": scope }));
    {
        let mut s = sup.write().await;
        s.instance_store.add(own.clone()).unwrap();
        s.instance_store.add(other.clone()).unwrap();
        s.tracker.track(&other.id, std::process::id());
    }
    let rejected = reset("world").send().await.unwrap();
    assert_eq!(rejected.status(), 409);
    assert_eq!(rejected.json::<Value>().await.unwrap()["error_code"], "server_running");
    let local = reset("settings").send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(local["selected"], "settings", "{local}");
    let written = client
        .put(format!("{base}/api/instance/{}/properties", other.id))
        .json(&json!({"settings":{"slot":"two"}}))
        .send()
        .await
        .unwrap();
    assert!(written.status().is_success(), "{}", written.text().await.unwrap());
    {
        let s = sup.read().await;
        other = s.instance_store.get(&other.id).unwrap().clone();
        assert_eq!(other.module_settings["slot"], "two");
    }
    assert_eq!(reset("world").send().await.unwrap().status(), 409);
    sup.read().await.tracker.track(&other.id, 4_000_001);
    let separate = reset("world").send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(separate["selected"], "world", "{separate}");
    // 깨진 요청이나 잘못된 범위를 모듈의 기본 초기화로 바꾸지 않는다.
    for body in [
        r#"{"scope":"world""#,
        r#"{"scope":null}"#,
        r#"{"scope":false}"#,
        r#"{"scope":" "}"#,
        r#"{"scope":"other"}"#,
        r#"{"scopes":["world"]}"#,
        r#"{"backup":"true"}"#,
        "[]",
    ] {
        let response = client
            .post(&endpoint)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{body}");
        assert_eq!(response.json::<Value>().await.unwrap()["error_code"], "invalid_request");
    }

    // 백업을 요청했지만 남아 있는 백업 대상이 없으면 초기화 자체를 실행하지 않는다.
    fs::remove_file(storage.join("one.dat")).unwrap();
    let empty_backup = client
        .post(&endpoint)
        .json(&json!({"scope":"settings", "backup":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_backup.status(), 400);
    assert_eq!(
        empty_backup.json::<Value>().await.unwrap()["error_code"],
        "nothing_to_back_up"
    );

    // 다른 폴더만 쓰는 서버가 있으면 기본 초기화에 백업 함수가 필요하지 않다.
    own.module_settings.insert("slot".into(), json!("unavailable"));
    other
        .module_settings
        .insert("storage".into(), json!(instances.join("separate")));
    {
        let mut s = sup.write().await;
        s.instance_store.update(&own.id, own.clone()).unwrap();
        s.instance_store.update(&other.id, other.clone()).unwrap();
    }
    let separate = client
        .post(&endpoint)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(separate["selected"], "default", "{separate}");
    assert_eq!(reset("other").send().await.unwrap().status(), 400);
    let empty = client
        .post(&endpoint)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(empty["selected"], "default", "{empty}");
    task.abort();
    cleanup_dirs(&modules, &instances, &data);
}

#[tokio::test]
async fn e2e_install_server_backup_and_restore() {
    // install_server가 기존 바이너리를 백업하고, 설치 성공 시 백업을 정리하는지 검증
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }

    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // install_dir에 기존 server.jar 생성
    let install_dir = std::env::temp_dir().join(format!("saba-e2e-backup-{}", common::free_port()));
    fs::create_dir_all(&install_dir).unwrap();
    fs::write(install_dir.join("server.jar"), "OLD_VERSION_CONTENT").unwrap();

    // install_server 호출 — 성공 시나리오
    let install_resp = client
        .post(format!("{}/api/module/e2e-mock/install", base_url))
        .json(&json!({
            "version": "2.0.0",
            "install_dir": install_dir.to_string_lossy(),
        }))
        .send().await.unwrap();
    let status = install_resp.status();
    let install: Value = install_resp.json().await.unwrap();
    assert!(status.is_success(), "install: {status} {install}");
    assert_eq!(install["success"].as_bool(), Some(true));

    // server.jar가 새 버전으로 업데이트됨
    let jar_content = fs::read_to_string(install_dir.join("server.jar")).unwrap();
    assert!(jar_content.contains("2.0.0"), "JAR must contain new version");

    // 백업 파일(.bak)이 정리됨
    assert!(
        !install_dir.join("server.jar.bak").exists(),
        "Backup must be cleaned up after successful install"
    );

    // cleanup
    let _ = fs::remove_dir_all(&install_dir);
    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

#[tokio::test]
async fn e2e_version_backfill_on_startup() {
    // backfill_server_versions가 server_version이 없는 인스턴스의 버전을 감지·저장하는지 검증
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }

    let (base_url, sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    // 가져온 서버는 설치 때 적어 둔 버전이 없다 (새로 설치한 서버는 설치한 버전을 그때 적는다)
    let work_dir = std::env::temp_dir().join(format!("saba-e2e-backfill-{}", common::free_port()));
    fs::create_dir_all(&work_dir).unwrap();
    fs::write(work_dir.join("version.txt"), "1.20.4").unwrap();
    let create_resp = client
        .post(format!("{}/api/instances", base_url))
        .json(&json!({
            "name": "BackfillTest",
            "module_name": "e2e-mock",
            "migration_source": work_dir.to_string_lossy(),
        }))
        .send().await.unwrap();
    let created: Value = create_resp.json().await.unwrap();
    let instance_id = created["id"].as_str().unwrap_or_else(|| panic!("{created}")).to_string();

    // backfill 실행
    saba_core::supervisor::Supervisor::backfill_server_versions(sup.clone()).await;

    // 서버 리스트에서 버전 확인
    let list_resp = client
        .get(format!("{}/api/servers", base_url))
        .send().await.unwrap();
    let list_json: Value = list_resp.json().await.unwrap();
    let server = list_json["servers"].as_array().unwrap().iter()
        .find(|s| s["id"].as_str() == Some(&instance_id))
        .expect("instance in list");
    assert_eq!(
        server["server_version"].as_str(),
        Some("1.20.4"),
        "backfill_server_versions must detect and persist version"
    );

    let _ = fs::remove_dir_all(&work_dir);
    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// 접속 줄을 놓쳤을 때 Python 모듈이 보고한 인원이 자동 정지와 업데이트를 모두 보류시킨다.
#[tokio::test]
async fn module_players_defer_idle_stop_and_update_until_the_server_is_empty() {
    use saba_core::service::{
        lifecycle,
        server_update::{auto_step, AutoStep},
    };
    use saba_core::supervisor::{idle, players};

    let (_, modules) = setup_e2e_dirs();
    let instances = tempfile::tempdir().unwrap();
    let server = tempfile::tempdir().unwrap();
    let mut sup = Supervisor::new_with_instances_dir(modules.to_str().unwrap(), instances.path().to_str().unwrap());
    sup.initialize().await.unwrap();
    let mut instance = saba_core::instance::ServerInstance::new("missed-join", "e2e-mock");
    instance.working_dir = Some(server.path().to_string_lossy().into_owned());
    instance.module_settings.insert("idle_stop".into(), json!(true));
    instance.module_settings.insert("idle_stop_minutes".into(), json!(1));
    instance
        .module_settings
        .insert("idle_stop_grace_minutes".into(), json!(0));
    let id = instance.id.clone();
    let rule = idle::rule_of(&instance);
    sup.instance_store.add(instance).unwrap();
    let python = saba_core::python_env::get_python_path().await.unwrap();
    let mut process = tokio::process::Command::new(python)
        .args(["-c", "import time; time.sleep(120)"])
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let started = saba_core::utils::now_secs() - 120;
    sup.tracker.track_since(&id, process.id().unwrap(), started);
    let rt = sup.runtime.clone();
    players::roster_start(&rt, &id);
    let state = saba_core::ipc::IPCServer::new(
        Arc::new(RwLock::new(sup)),
        "127.0.0.1:0",
        saba_core::daemon_log::DaemonLogBuffer::new(),
    );

    for (online, max, update, stopped) in [(2, 8, AutoStep::Wait, None), (0, 16, AutoStep::Restart, Some(1))] {
        fs::write(
            server.path().join("players.json"),
            json!({ "online": online, "max": max }).to_string(),
        )
        .unwrap();
        // 다른 시험이 모듈 실행 자리를 쓰면 refresh가 건너뛴다. 새 정원이 보일 때까지 기다린다.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                players::refresh(&state.supervisor).await;
                if players::get(&rt, &id).and_then(|c| c.max) == Some(max) {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("module did not report the new capacity");
        assert_eq!(players::counted(&rt, &id), Some(0));
        let step = auto_step(true, players::fresh(&state.supervisor, &id).await);
        // 1분 이상 비어 있었다고 가정하고 실제 정지 경로를 실행한다.
        idle::observe(&id, rule, started, Some(0), started);
        lifecycle::stop_idle_servers(&state).await;
        assert_eq!((step, idle::stopped(&id).map(|s| s.minutes)), (update, stopped));
    }
    idle::clear_stopped(&id);
    process.kill().await.unwrap();
}

// ── 게임 명령 단일 경로 ──

/// REST 접속값은 모듈이 `[protocols.rest]`로 가리킨 설정(`module_settings`)에만 있다. 데몬은 그 선언으로 서버 목록의
/// 접속값을 만들고, 인스턴스 최상위에는 `rest_*` 칸을 두지 않는다
#[tokio::test]
async fn rest_connection_values_come_from_the_settings_the_module_declares() {
    let (base_url, _sup, task, m_dir, i_dir, d_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();
    let name = format!("rest-e2e-{}", common::free_port());
    let created: Value = client.post(format!("{}/api/instances", base_url))
        .json(&json!({ "name": name, "module_name": "rest-module" }))
        .send().await.unwrap().json().await.unwrap();
    let id = created["id"].as_str().expect("instance id").to_string();
    wait_for_provision(&base_url, &client, &name).await;

    let listed = || async {
        let servers: Value = client.get(format!("{}/api/servers", base_url)).send().await.unwrap().json().await.unwrap();
        servers["servers"].as_array().unwrap().iter().find(|s| s["id"] == id.as_str()).cloned().expect("listed")
    };
    let me = listed().await;
    assert_eq!((&me["rest_port"], &me["rest_username"]), (&json!(8300), &json!("operator")), "module defaults: {me}");

    let ok = client.patch(format!("{}/api/instance/{}", base_url, id))
        .json(&json!({ "api_port": 8301, "admin_pw": "pw" })).send().await.unwrap();
    assert!(ok.status().is_success(), "{}", ok.status());
    let me = listed().await;
    assert_eq!((&me["rest_port"], &me["rest_password"]), (&json!(8301), &json!("pw")), "{me}");
    let inst: Value = client.get(format!("{}/api/instance/{}", base_url, id)).send().await.unwrap().json().await.unwrap();
    assert!(inst.get("rest_port").is_none() && inst.get("rest_password").is_none(), "{inst}");
    assert_eq!(inst["module_settings"]["api_port"], json!(8301));

    task.abort();
    cleanup_dirs(&m_dir, &i_dir, &d_dir);
}

/// 콘솔이 시작 문구를 찍고 잠시 조용해져도 완료 줄을 다음 요청의 답으로 넘기지 않는다.
#[tokio::test]
async fn command_waits_for_the_declared_result_after_progress() {
    use saba_core::supervisor::managed_process::ManagedProcess;

    let Some(python) = find_python() else {
        eprintln!("SKIP: Python not found");
        return;
    };
    let (base_url, supervisor, task, modules, instances, data) = boot_e2e_ipc().await;
    let inst = saba_core::instance::ServerInstance::new("slow", "test-module");
    let id = inst.id.clone();
    let script = r#"import sys, time
line = sys.stdin.readline().strip()
print("started", flush=True)
time.sleep(0.82)
if line == "after 1":
    print("finished 1", flush=True)
"#;
    let process = ManagedProcess::spawn(
        &python,
        &["-u".into(), "-c".into(), script.into()],
        instances.to_str().unwrap(),
        vec![],
        None,
        None,
    )
    .await
    .unwrap();
    {
        let mut sup = supervisor.write().await;
        sup.instance_store.add(inst).unwrap();
        sup.tracker.track(&id, process.pid);
        sup.managed_store.insert(&id, process).await;
    }
    let result: Value = saba_chan_updater_lib::tls::http_client_builder()
        .build()
        .unwrap()
        .post(format!("{base_url}/api/instance/{id}/command"))
        .json(&json!({"mode":"form","command":"delay","args":{"seconds":1}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    supervisor.read().await.managed_store.remove(&id).await;
    task.abort();
    cleanup_dirs(&modules, &instances, &data);
    assert_eq!(result["outcome"], "confirmed", "{result}");
    assert_eq!(result["data"]["response"], "finished 1");
}

/// `/api/instance/:id/command`가 module.toml 정의로 명령을 해석·검증하고,
/// 실패하면 오류 코드와 모듈 `[errors]` 문구를 돌려준다.
#[tokio::test]
async fn command_endpoint_validates_and_maps_module_errors() {
    let (base_url, supervisor, server_task, modules_dir, instances_dir, data_dir) = boot_e2e_ipc().await;
    let client = saba_chan_updater_lib::tls::http_client_builder().build().unwrap();

    let mut inst = saba_core::instance::ServerInstance::new("cmd-test", "test-module");
    inst.id = "cmd-test-id".to_string();
    supervisor.write().await.instance_store.add(inst).unwrap();
    let url = format!("{}/api/instance/cmd-test-id/command", base_url);

    let listed: Value = client
        .get(format!("{url}s?refresh=true"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fields = listed["commands"].as_array().unwrap();
    let field = |name: &str| fields.iter().find(|f| f["name"] == name).unwrap();
    assert_eq!(field("say")["aliases"], json!(["말"]));
    assert_eq!(field("delay")["method"], "console");
    assert_eq!(field("delay")["inputs"][0]["syntax"], "word");
    assert_eq!(field("local-only")["reason"], "in_game_only");
    for (request, status, code) in [
        (
            json!({"mode":"form","command":"delay","args":{"seconds":0.5}}),
            400,
            "invalid_argument",
        ),
        (
            json!({"mode":"form","command":"delay","args":{"second":2}}),
            400,
            "invalid_argument",
        ),
        (
            json!({"mode":"form","command":"local-only"}),
            409,
            "command_unavailable",
        ),
        (json!({"mode":"form","command":"unknown"}), 400, "unknown_command"),
        (json!({"mode":"console","command":"say"}), 409, "no_command_path"),
        (
            json!({"mode":"console","command":"say","args":["two sources"]}),
            400,
            "invalid_request",
        ),
    ] {
        let resp = client.post(&url).json(&request).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), status, "{request}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error_code"], code, "{request}");
    }

    // 필수 인자 누락 → 400, 어느 칸인지 알려준다 (별명으로 불러도 같은 명령)
    let resp = client.post(&url).json(&json!({ "command": "말" })).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error_code"], "missing_argument");
    assert_eq!(body["field"], "message");
    assert_eq!(body["command"], "say");

    // 꺼진 서버 → 409 + 모듈 문구
    for request in [json!({ "command": "say hello" }), json!({ "command": "say", "args": ["hello"] }), json!({ "command": "tp a b" })] {
        let resp = client.post(&url).json(&request).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 409, "{}", request);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error_code"], "server_not_running");
        assert_eq!(body["error_message"], "The test server is off");
    }

    // 없는 인스턴스 → 404
    let resp = client
        .post(format!("{}/api/instance/nope/command", base_url))
        .json(&json!({ "command": "say hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);

    server_task.abort();
    cleanup_dirs(&modules_dir, &instances_dir, &data_dir);
}

/// `[runtime] persistent = true` 모듈: 두 호출이 같은 작업자 프로세스를 쓰고,
/// 작업자가 죽으면 그 호출은 단발로 돌고 다음 호출은 새 작업자를 띄운다
#[tokio::test]
async fn persistent_module_reuses_one_worker_and_falls_back_to_one_shot_when_it_dies() {
    if find_python().is_none() {
        eprintln!("SKIP: Python not found");
        return;
    }
    let _extension_list = EXTENSION_LIST.lock().await;
    setup_e2e_dirs();
    // 점으로 시작하는 폴더는 모듈 탐색이 건너뛴다: 함께 도는 다른 시험의 데몬이 이 모듈을 찾아 부르면(`functions` 등)
    // 죽은 작업자를 그 호출이 먼저 만나 아래 단발 판정이 흔들린다
    let dir = tempfile::Builder::new().prefix(".e2e-worker-").tempdir_in(saba_core::plugin::resolve_modules_dir()).unwrap();
    let name = dir.path().file_name().unwrap().to_string_lossy().into_owned();
    fs::write(
        dir.path().join("module.toml"),
        format!("[module]\nname = \"{name}\"\nversion = \"0.0.1\"\nentry = \"lifecycle.py\"\n\n[runtime]\npersistent = true\n"),
    )
    .unwrap();
    let entry = dir.path().join("lifecycle.py");
    fs::write(
        &entry,
        "import os, sys\nfrom daemon_rcon import run_lifecycle\n\
         def pid(config):\n    return {'success': True, 'pid': os.getpid(), 'argv': sys.argv[1]}\n\
         if __name__ == '__main__':\n    run_lifecycle({'pid': pid})\n",
    )
    .unwrap();
    // 작업자는 확인된 구성요소만: 카탈로그에서 받은 그대로라고 기록해 둔다
    let key = format!("module-{name}");
    saba_chan_updater_lib::integrity::record_dir(&key, dir.path()).unwrap();
    saba_chan_updater_lib::integrity::set_official(&key, true).unwrap();
    let entry = entry.to_str().unwrap();
    let call = || async { saba_core::plugin::run_plugin(entry, "pid", json!({})).await.expect("pid call") };

    let first = call().await;
    let second = call().await;
    assert_eq!(first["argv"], "--worker", "{first}");
    assert_eq!(second["pid"], first["pid"], "the second call reuses the worker: {first} {second}");

    let pid = first["pid"].as_u64().unwrap().to_string();
    let killed = if cfg!(windows) {
        std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &pid]).output()
    } else {
        std::process::Command::new("kill").args(["-9", &pid]).output()
    };
    assert!(killed.unwrap().status.success());
    sleep(Duration::from_millis(200)).await;

    let fallback = call().await;
    assert_eq!(fallback["argv"], "pid", "the call after the worker died runs one-shot: {fallback}");
    let restarted = call().await;
    assert_eq!(restarted["argv"], "--worker", "{restarted}");
    assert_ne!(restarted["pid"], first["pid"]);

    saba_core::plugin::stop_workers(Some(dir.path()));
}
