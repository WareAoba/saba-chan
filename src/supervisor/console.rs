//! 게임 명령과 콘솔: 모듈 `command()`, stdin·RCON 경로, 콘솔 출력

use super::*;

impl Supervisor {
    /// 서버에 명령어 실행
    pub async fn execute_command(
        sup: &tokio::sync::RwLock<Self>,
        instance_id: &str,
        module_name: &str,
        command: &str,
        args: Value,
    ) -> Result<String> {
        let call = {
            let s = sup.read().await;
            tracing::info!(
                "Supervisor executing command '{}' for instance '{}' (module: {})",
                command,
                instance_id,
                module_name
            );

            // 인스턴스 정보 얻기
            let instance = s.instance_store.get(instance_id)
                .ok_or_else(|| anyhow::anyhow!("Instance not found: {}", instance_id))?;

            // 모듈 찾기
            let module = s.module_loader.get_module(module_name)?;
            let module_path = module.entry_path();

            // 명령어 config 구성
            let pid = s.tracker.get_pid(&instance.id);
            let instance_dir = s.instance_store.instance_dir(&instance.id);
            let working_dir = instance.working_dir.clone()
                .unwrap_or_else(|| instance_dir.join("server").to_string_lossy().to_string());
            let config = json!({
                "command": command,
                "args": args,
                "protocol_mode": &instance.protocol_mode,
                "working_dir": &working_dir,
                "rest_host": module.metadata.rest_host(instance),
                "rest_port": module.metadata.rest_port(instance),
                "pid": pid,
                "instance_id": instance_id,
                // 설치 때 기록한 게임 버전: 버전마다 명령 모양이 다른 게임(마인크래프트 gamerule 이름)이 본다
                "server_version": &instance.server_version,
            });

            // 플러그인 실행
            crate::plugin::PluginCall::new(module_path, "command", config).serving(pid).in_instance(s.host_context(instance_id))
        };
        let result = call.run().await?;

        // 결과 처리
        if let Some(success) = result.get("success").and_then(|s| s.as_bool()) {
            if success {
                let message = result
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or_default();
                Ok(message.to_string())
            } else {
                Err(module_failure(&result, module_name, "command"))
            }
        } else {
            Err(anyhow::anyhow!("Invalid response from module"))
        }
    }

    pub async fn routes_commands_to_stdin(&self, instance_id: &str) -> bool {
        self.stdin_process(instance_id).await.is_some()
    }

    pub(crate) async fn stdin_process(&self, instance_id: &str) -> Option<Arc<ManagedProcess>> {
        if !self.module_accepts_stdin(instance_id) {
            return None;
        }
        self.managed_store.get(instance_id).await.filter(|proc| proc.is_running() && proc.is_stdin_available())
    }

    /// 명령을 RCON으로 받을 인스턴스면 그 모듈의 기본 RCON 포트: RCON만 받는 모듈, 또는 stdin·rcon을 받는 모듈인데
    /// 관리형 시작을 꺼서 콘솔 stdin이 없는 인스턴스
    fn rcon_port_for(&self, instance: &crate::instance::ServerInstance) -> Option<u16> {
        let meta = &self.module_loader.get_module(&instance.module_name).ok()?.metadata;
        meta.rcon_only_port().or_else(|| meta.rcon_port_without_console().filter(|_| !self.uses_managed_start(instance)))
    }

    /// 명령을 RCON으로 받을 인스턴스면(`rcon_port_for`) 접속 정보를 만들어 둔다 (시작 전). 그 밖에는 아무것도 하지 않는다
    /// RCON을 더 쓰지 않으면(관리형 시작을 켬, 모듈 업데이트로 stdin·rest가 생김) 남은 접속 정보를 지운다.
    /// 준비하지 못하면 시작을 멈춘다: 비밀번호 없이 띄우면 명령을 보낼 길이 없다
    pub(crate) fn ensure_rcon_access(&self, instance: &crate::instance::ServerInstance) -> Result<()> {
        let dir = self.instance_store.instance_dir(&instance.id);
        let Some(port) = self.rcon_port_for(instance) else {
            let _ = std::fs::remove_file(dir.join(crate::protocol::rcon::ACCESS_FILE));
            return Ok(());
        };
        // 두 인스턴스가 동시에 처음 켜져도 같은 포트를 고르지 않게, 고르고 저장하는 동안 하나씩만
        static PICKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _picking = PICKING.lock().unwrap_or_else(|e| e.into_inner());
        // 다른 인스턴스의 RCON 포트와 저장해 둔 포트(게임·REST 등), 이 인스턴스의 포트는 고르지 않는다
        let taken: Vec<u16> = self
            .instance_store
            .list()
            .iter()
            .filter(|other| other.id != instance.id)
            .flat_map(|other| {
                let rcon = crate::protocol::rcon::load(&self.instance_store.instance_dir(&other.id)).map(|a| a.port);
                rcon.into_iter().chain(self.saved_ports(other))
            })
            .chain(self.saved_ports(instance))
            .collect();
        crate::protocol::rcon::ensure(&dir, port, &taken)
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("Could not prepare RCON access for '{}': {}", instance.name, e))
    }

    /// 명령을 RCON으로 보낼 인스턴스면 접속 정보: 모듈이 RCON을 받고, 시작할 때 접속 정보를 만들어 둔 경우.
    /// 관리형 시작 설정은 보지 않는다: 켜진 동안 설정을 바꿔도(재시작 필요) 지금 도는 서버는 시작 때 방식 그대로다.
    /// 접속 정보는 시작 준비(`ensure_rcon_access`)만 만들고 지우므로 지금 도는 서버의 방식을 따른다
    pub fn rcon_route(&self, instance_id: &str) -> Option<crate::protocol::rcon::Access> {
        let instance = self.instance_store.get(instance_id)?;
        self.module_loader.get_module(&instance.module_name).ok()?.metadata.rcon_port_without_console()?;
        crate::protocol::rcon::load(&self.instance_store.instance_dir(instance_id))
    }

    /// 인스턴스의 모듈이 콘솔 입력(`protocols.supported`에 "stdin")을 받는가
    pub fn module_accepts_stdin(&self, instance_id: &str) -> bool {
        self.instance_store.get(instance_id)
            .and_then(|inst| self.console_module(&inst.module_name))
            .is_some_and(|module| module.supports_protocol("stdin"))
    }

    fn console_module(&self, name: &str) -> Option<Arc<module_loader::ModuleMetadata>> {
        self.module_loader.modules().ok()?.iter()
            .find(|m| m.metadata.name == name)
            .map(|m| m.metadata.clone())
    }

    /// 읽기에 필요한 정보만 복사한다. 디스크 I/O와 구문 강조는 잠금을 놓은 뒤에 한다.
    pub(crate) async fn console_source(&self, id: &str, spans: bool) -> ConsoleSource {
        let instance = self.instance_store.get(id);
        let process = self.managed_store.get(id).await;
        let module = instance.filter(|_| spans || process.is_some())
            .and_then(|inst| self.console_module(&inst.module_name));
        let source = match process {
            Some(proc) => {
                let stdin = proc.is_stdin_available() && module.as_ref().is_some_and(|m| m.supports_protocol("stdin"));
                ConsoleLog::Live { proc, stdin }
            }
            None => ConsoleLog::Disk {
                dir: self.instance_store.instance_dir(id),
                missing: instance.is_none().then(|| id.to_owned()),
            },
        };
        ConsoleSource { source, spans, module }
    }

    pub async fn get_console_output(&self, id: &str, since: Option<u64>, count: Option<usize>) -> Result<Value> {
        self.console_source(id, false).await.read(since, count, false).await
    }

    pub async fn get_console_output_with_spans(&self, id: &str, since: Option<u64>, count: Option<usize>) -> Result<Value> {
        self.console_source(id, true).await.read(since, count, false).await
    }
}

enum ConsoleLog {
    Live { proc: Arc<ManagedProcess>, stdin: bool },
    Disk { dir: std::path::PathBuf, missing: Option<String> },
}

pub(crate) struct ConsoleSource {
    source: ConsoleLog,
    spans: bool,
    module: Option<Arc<module_loader::ModuleMetadata>>,
}

impl ConsoleSource {
    pub(crate) async fn read(self, since: Option<u64>, count: Option<usize>, disk_seen: bool) -> Result<Value> {
        let count = count.unwrap_or(100);
        let mut result = match self.source {
            ConsoleLog::Live { proc, stdin } => {
                let (epoch, lines) = proc.console_snapshot(since, count).await;
                json!({
                    "success": true, "lines": lines, "epoch": epoch,
                    "running": proc.is_running(), "stdin_available": stdin,
                })
            }
            ConsoleLog::Disk { dir, missing } => {
                // 디스크 줄 번호는 읽을 때마다 0부터다. 이미 받은 기록은 내용까지 다시 읽지 않는다.
                let lines = tokio::task::spawn_blocking(move || {
                    let path = managed_process::latest_console_log(&dir);
                    if !path.exists() {
                        return None;
                    }
                    Some(if disk_seen || count == 0 {
                        Vec::new()
                    } else {
                        managed_process::read_console_file(&path, count)
                    })
                }).await?;
                match (lines, missing) {
                    (Some(lines), _) => json!({ "success": true, "lines": lines, "running": false, "source": "disk" }),
                    (None, Some(id)) => anyhow::bail!("Instance not found: {}", id),
                    (None, None) => json!({ "success": true, "lines": [], "running": false, "source": "none" }),
                }
            }
        };
        if self.spans && let Some(lines) = result["lines"].as_array_mut().filter(|lines| !lines.is_empty()) {
            let name = self.module.as_ref().map_or("", |m| m.name.as_str());
            let rules = self.module.as_ref().and_then(|m| m.syntax_highlight.as_ref());
            highlight::for_module(name, rules).add_spans(lines, "content");
        }
        Ok(result)
    }
}
