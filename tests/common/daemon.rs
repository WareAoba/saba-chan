//! 실제 데몬을 띄우는 시험은 임시 데이터 폴더와 로컬 IPC만 쓴다.

use saba_chan_updater_lib::config_file::ConfigFile;
use saba_core::remote_daemon::config::{save_settings_in, Settings};
use std::path::Path;
use std::process::Stdio;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout, Duration};

pub struct Daemon {
    pub child: Child,
    pub data: tempfile::TempDir,
    pub http: reqwest::Client,
    pub url: String,
    pub token: String,
}

pub fn command(dir: &Path, port: u16) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_saba-core"));
    cmd.arg("--spawned")
        .env("SABA_NO_TRAY", "1")
        .env("SABA_DATA_DIR", dir)
        .env("LOCALAPPDATA", dir)
        .env("SABA_IPC_PORT", port.to_string())
        .env("SABA_MODULES_PATH", dir.join("modules"))
        .env("SABA_EXTENSIONS_DIR", dir.join("extensions"))
        .env("SABA_INSTANCES_PATH", dir.join("instances"))
        .env_remove("SABA_AUTH_DISABLED")
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

impl Daemon {
    pub async fn start(stdout: Stdio, stderr: Stdio) -> Self {
        let data = tempfile::tempdir().unwrap();
        let settings = Settings {
            enabled: false,
            ..Settings::default()
        };
        save_settings_in(&ConfigFile::at(data.path()), &settings).unwrap();

        let port = super::free_port();
        let url = format!("http://127.0.0.1:{port}");
        let mut child = command(data.path(), port)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap();
        let http = saba_chan_updater_lib::tls::http_client_builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let token_path = data.path().join(".ipc_token");
        let token = timeout(Duration::from_secs(30), async {
            loop {
                assert!(child.try_wait().unwrap().is_none(), "daemon exited early");
                if let Ok(token) = std::fs::read_to_string(&token_path) {
                    if let Ok(response) = http
                        .get(format!("{url}/health"))
                        .header("X-Saba-Token", &token)
                        .send()
                        .await
                    {
                        let health = response.json::<serde_json::Value>().await.unwrap();
                        assert_eq!(health["pid"], child.id().unwrap(), "unexpected daemon on test port");
                        assert_eq!(health["token"], "valid");
                        break token;
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("daemon never came up");
        Self {
            child,
            data,
            http,
            url,
            token,
        }
    }

    // 환경 준비 중 강제로 끊으면 자식 프로세스가 남을 수 있다. kill_on_drop은 실패할 때만 쓴다.
    pub async fn shutdown(mut self) {
        let response = self
            .http
            .post(format!("{}/api/daemon/shutdown", self.url))
            .header("X-Saba-Token", &self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let status = timeout(Duration::from_secs(15), self.child.wait())
            .await
            .expect("daemon did not stop")
            .unwrap();
        assert!(status.success(), "{status}");
        // 격리한 데몬은 현재 사용자의 알림 등록에 쓸 아이콘도 만들지 않는다.
        #[cfg(windows)]
        {
            use saba_chan_updater_lib::notify_app_id::{GUI_APP_ID, ICON_FILE};
            assert!(!self.data.path().join(GUI_APP_ID).join(ICON_FILE).exists());
        }
    }
}
