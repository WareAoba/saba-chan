# 02. 게임 모듈 시스템 (module.toml / lifecycle.py / Managed Process / 배포)

> 범위: `saba-chan` 데몬의 `src/supervisor/**`, `src/plugin/mod.rs`, `src/ipc/handlers/{managed,instance,server,command}.rs`, 공용 Python 유틸(`saba-chan/modules/`), 그리고 `saba-chan-modules` 리포(minecraft / palworld / zomboid / terraria / `__example`, 빌드 스크립트·워크플로).
> 원칙: 문서는 신뢰하지 않고 코드 기준으로 서술. 문서 주장과 코드가 다르면 표시함. 경로 약어: `D:` = saba-chan 저장소 루트, `M:` = saba-chan-modules 저장소 루트.

### 프로젝트 오너의 아키텍처 원칙 (판정 기준)

- **daemon** = 서비스의 주인. 모든 기능은 데몬을 거친다.
- **interface** (GUI/CLI) = 혼자서는 아무것도 못 한다.
- **module** = 게임 서버 운영법을 기술한 Python "매뉴얼".
- **plugin (= extension)** = Python. 데몬에 기능을 더하고 인터페이스에 컴포넌트를 주입한다.
- **server-chan** = 데몬과 함께 Discord 봇을 돌린다.

이 원칙을 어기는 지점은 각 절에 **[원칙 위반]** 으로 표시하고, §6.5에 다시 모았다.

---

## 1. 모듈 발견과 로딩

### 1.1 탐색 위치

| 항목 | 값 | 근거 |
|---|---|---|
| 모듈 루트 | `SABA_MODULES_PATH` 환경변수 → `config.json` `paths.modules` → `resolve_data_dir()/modules`(Windows `%APPDATA%/saba-chan/modules`, Linux/macOS `$HOME/.config/saba-chan/modules`). 사용자가 GUI 설정·`saba-chan-cli config move modules`·설치기로 옮길 수 있다(01 §1.5) | `D:updater/src/component_dirs.rs` `resolve` |
| GUI가 데몬을 띄울 때 | 모듈 폴더를 주입하지 않는다. 데몬이 위 순서로 정한다 | `D:saba-chan-gui/src-tauri/src/lifecycle.rs` |
| 레거시 경로 | `Supervisor::run()`은 지워졌다. `"./modules"`는 테스트에만 남았다 | `D:src/supervisor/tests.rs` |

`ModuleLoader::discover_modules()` (`D:src/module_loader/loader.rs`)의 동작은 다음과 같다.

- 모듈 루트 바로 아래에서 `module.toml`이 있는 폴더와 ZIP 파일을 찾는다. 점으로 시작하는 이름은 건너뛴다. ZIP 확장자는 대소문자를 구별하지 않는다.
- 모듈 ID는 `[module].name`이다. ID가 대소문자만 다르면 중복으로 본다. ID와 이름이 일치하는 폴더, 다른 이름의 폴더, ZIP 순으로 선택한다. 같은 순위에서는 경로 순으로 고른다. 선택하지 않은 중복 모듈은 로드 오류로 기록한다.
- ZIP에서는 가장 얕은 위치에 있는 `module.toml`의 상위 폴더를 사용한다. 같은 깊이에 후보가 둘 이상이면 로드를 거부한다. 모듈 이름은 점으로 시작하지 않는 단일 폴더 이름이어야 한다.
- ZIP 파일은 최대 128 MiB, 항목 수는 최대 20,000개, 압축 해제 크기는 최대 1 GiB다. 공용 해제기(`src/archive.rs`)는 실제 출력 크기도 검사한다. 폴더 밖의 경로와 링크 항목은 거부한다. ZIP의 권한 비트는 복사하지 않는다.
- 데몬은 `.extracted` 아래의 임시 폴더에서 ZIP을 풀고 `load_module_dir`로 진입 파일과 요구 버전을 확인한다. 검사에 실패하면 기존 파일을 유지하고 해당 ZIP을 목록에서 제외한다.
- 검사를 통과하면 `.extracted/<name>`의 내용과 비교한다. 파일이 같으면 실행 중인 워커와 파일을 유지한다. 다르면 준비 폴더와 교체한다. `LoadedModule.path`는 실행 폴더이고 `source`는 원본 폴더 또는 ZIP이다.
- 첫 탐색이 끝날 때까지 다른 요청은 기다린다. 데몬은 모듈 목록과 로드 오류를 같은 캐시에 보관한다. 새로고침, 설치, 제거, 모듈 경로 변경 때 캐시를 비운다. `GET /api/modules`는 로드 오류를 `failed[]`에 싣는다.
- `.py` 파일(`daemon_rcon.py`, `i18n.py`)이 같은 루트에 있어도 무시된다. 이 둘은 PYTHONPATH용 공용 라이브러리다 (§2.1).

**진입점 파일**: `[module].entry`가 데몬이 실행하는 Python 파일이다(보통 `lifecycle.py`). `LoadedModule::entry_path()`가 `<모듈 폴더>/<entry>`를 만들고(`D:src/module_loader/schema.rs`), 데몬의 모든 lifecycle 호출이 이 경로를 쓴다(예: `D:src/supervisor/status.rs`·`console.rs`·`queries.rs`·`stop.rs`). 로드할 때 `check_loadable()`이 이 파일이 실제로 있는지 확인하고, 없으면 모듈을 로드하지 않는다(`module_loader/schema.rs`). 검증 단계는 `entry`가 비었거나 절대 경로이거나 모듈 폴더 밖을 가리키면(`..`·`.` 포함) 거부한다(`module_loader/raw.rs`, 익스텐션 `python_modules`와 같은 `utils::is_inner_relative_path`).

### 1.2 module.toml 스키마 (Rust 역직렬화 기준, 전체)

파서는 `parse_module_toml()` → `serde_ignored::deserialize::<ModuleToml>` → `into_metadata()`이다 (`module_loader/raw.rs`). 이 구조체들이 계약 그 자체이고, 같은 구조체에서 JSON Schema가 나온다(`module_json_schema()` `module_loader/loader.rs`, `GET /api/modules/schema`, `saba-core module schema`). 모듈 저장소는 이것을 `M:schema/module.schema.json`으로 두고 `M:.github/workflows/check-modules.yml`에서 검사한다.

- **스키마 2** (0.1.9): `schema_version = 2`는 스키마 1에 설정 타입 `list`·`multiline`과 설정 키 `min_items`·`max_items`·`max_length`·`restart_required`·`visible_when`을 더한 것이다(`MODULE_SCHEMA_VERSION = 2`, `SETTING_TYPES_V2`). 이 타입·키가 스키마 1 모듈에 있으면 로드에 실패하고, 스키마 이전 모듈은 경고만 남기고 이 키를 끄며, `list`·`multiline` 타입은 0.1.8처럼 `text`로 다룬다. 0.1.8 데몬은 스키마 2 모듈을 로드하지 않으므로 스키마 2 모듈은 `[module.dependencies] saba-core = ">=0.1.9"`도 적는다. 0.1.9로 낸 공식 모듈은 스키마 1이었고, 지금 네 공식 모듈은 모두 스키마 2다. 표시 없는 모듈에게 권하는 버전은 1이다.
- **로드 실패 표시**: 스키마에 맞지 않으면 `failed[]`에 `error_code:"module_schema_invalid"`와 `problems`(`SchemaInvalid`. `schema_version`을 밝힌 모듈은 알려진 키의 타입 오류도 여기에 실린다), 데몬보다 새 스키마면 `"module_schema_unsupported"`와 `required`(`SchemaUnsupported`)가 실린다.
- **모르는 키·잘못된 값**: 모르는 키는 스키마와 상관없이 `warnings`(`unknown key '<경로>' (ignored)`)와 데몬 로그 경고로 남기고 무시한다(0.1.11부터. 더 새 데몬의 키를 쓴 모듈도 읽고, 그 키가 꼭 있어야 하는 모듈은 `saba-core` 버전 조건으로 막는다. 0.1.10까지는 스키마 1·2 모듈의 모르는 키에서 로드가 실패했다). `module validate`는 이 경고를 보여 주고, 내보내는 JSON Schema는 여전히 모르는 키를 막는다. 잘못된 값은 `[module] schema_version = 1`(또는 2)이면 모듈 로드가 실패하고, `schema_version`이 없으면(스키마 이전 모듈) `warnings`에만 남기고 로드한다. 데몬보다 새 버전이면 거부한다. 값 검사는 `entry` 경로, `risk` 값, `config.announce_command`·`backup.save_command`가 `[[commands.fields]]` 이름을 가리키는지다. 네 공식 모듈은 모두 `schema_version = 2`다.
- **알고 있는 키의 타입이 틀리면 모듈 전체 로드가 실패**한다. 예를 들어 settings의 `options`에 숫자를 넣으면 `Vec<String>`이라 실패한다.
- BOM: 파서가 앞의 UTF-8 BOM을 떼고 읽는다. 지금 `palworld/module.toml`에는 BOM이 없다.

표의 기호: ✔ = 필수(없으면 파싱 실패), ○ = 선택.

#### `[module]` (섹션 자체가 필수, `ModuleSection`)

| 키 | 타입 | 필수 | 기본값 / 비고 |
|---|---|---|---|
| `schema_version` | u32 | ○ | 1 또는 2. 위 규칙 참조 |
| `name` | String | ✔ | 모듈 ID. 인스턴스의 `module_name`과 매칭됨 |
| `version` | String | ✔ | semver 형식 기대(검증 없음) |
| `entry` | String | ✔ | 실행할 Python 파일. 파일이 없으면 모듈 로드 실패 (위 1.1 참조) |
| `description` | String | ○ | None |
| `icon` | String | ○ | 모듈 폴더 기준 상대경로. `/api/modules`가 base64로 인코딩해 응답 (`D:src/ipc/handlers/server.rs`). MIME은 무조건 `image/png` |
| `log_pattern` | String(regex) | ○ | `(?P<level>…)` 명명 그룹 필수. 콘솔 레벨 파싱에 쓰임 (§3.3) |
| `dependencies` | Table<String,String> | ○ | `[module.dependencies]`, 값은 `">=x.y.z"`. 두 단계로 강제된다. ① 로드: `saba-core` 요구 버전이 데몬보다 높으면 모듈을 로드하지 않고 `GET /api/modules`의 `failed[]`에 `error_code: "module_dependency_unsatisfied"`, `missing_dependencies`와 함께 싣는다 (`module_loader/schema.rs`, `D:src/ipc/handlers/server.rs`). ② 시작: 인스턴스 시작 전에 `saba-core`와 켜진 익스텐션(`ext-<id>`) 요구를 다시 확인하고, 못 맞추면 `module_dependency_unsatisfied`와 `missing_dependencies`, `module`(모듈 이름)로 시작을 거부한다. 로드 실패 항목·시작 거부·카탈로그 설치 거부 모두 `saba-core`가 모자라면 그 요구 버전을 `required_core`(`">="`를 뺀 버전, 0.1.14-beta.2~)로 함께 싣고, 클라이언트는 `missing_dependencies` 글자를 풀지 않고 이 값을 쓴다 (`D:src/supervisor/start.rs` `unmet_dependencies_response`). 데몬보다 새 스키마라 로드되지 못한 모듈은 시작도 `module_schema_unsupported`와 `required`, `module`로 거부한다(로드 실패 항목은 `module`이 없으면 모듈 폴더 이름으로 찾는다, `load_failure`). 다른 키(`gui`, `cli` 등)는 데몬이 알 수 없어 넘긴다 |
| `game_name`, `display_name`, `author` | String | ○ | 메타데이터에 실리고 `/api/modules` 응답에도 들어간다 (`D:src/ipc/mod.rs`) |

#### `[update]` (없어짐)
L3에서 지웠다. 모듈 업데이트는 릴리즈 manifest의 `module-<이름>` 항목으로 판정한다(§5). 옛 module.toml에 남아 있어도 모르는 섹션이라 조용히 무시된다.

#### `[protocols]` (`ProtocolsSection`)
| 키 | 타입 | 사용처 |
|---|---|---|
| `supported` | Vec<String> | `stdin`/`rest`/`rcon`. `rcon`은 다른 명령 길이 없을 때만 쓴다: `rest`가 없고, `stdin`도 없거나 관리형 시작을 꺼 콘솔이 없을 때(아래 RCON 정책, `ModuleMetadata::rcon_only_port`·`rcon_port_without_console`, `Supervisor::rcon_port_for`). 이 셋 밖의 값은 로드 때 거부한다(`PROTOCOLS`, `value_problems`). 포트 충돌 검사(REST를 받는 모듈만 그 REST 포트 설정 값을 REST 포트로 견준다, `Supervisor::rest_port_settings`), 인스턴스 생성 때 기본 REST 포트를 Windows 예약 범위 밖으로 옮길지 결정(`instance/create.rs` `choose_ports`), 명령·정지를 stdin으로 보낼지 판단(`mod.rs`) |
| `rcon_port` | u16 | 게임의 기본 RCON 포트. `supported`에 `rcon`만 있거나 `stdin`·`rcon`이 있고 `rest`가 없으면 필수다(없으면 로드 때 거부, `value_problems`). 데몬이 처음 시작할 때 이 값으로 인스턴스의 RCON 접속 정보를 만든다 |
| `default` | String | GUI로 전달만 함 (`ProtocolsInfo`). `supported`와 같은 값만 받는다 |
| `interaction_mode` | String | `console` 또는 `commands`. 데몬도 GUI도 해석하지 않는다. 데몬은 모든 모듈을 기본 managed로 시작하고(`Supervisor::uses_managed_start`), 그 판정을 `GET /api/servers`의 `ServerInfo.managed`로 알려 준다. GUI는 그 값을 따라(`utils/serverView.ts` `isManaged`) managed 서버에 콘솔 탭을 보이고, 입력칸은 `protocols.supported`에 `stdin`이 있을 때만 연다(`interactionOf`). REST 전용 서버는 읽기 전용 콘솔과 명령 탭을 함께 보인다 |
| `rest` | Table (`RestSettings`) | `[protocols.rest]`, saba-core 0.1.14-beta.2. 데몬이 REST로 붙을 때 쓰는 값이 어느 설정에 있는지 적는다. REST 접속값은 인스턴스 `module_settings`의 그 설정에만 있고(인스턴스 칸 `rest_host`·`rest_port`·`rest_username`·`rest_password`는 없앴다, 아래 "옮기기"), 모듈은 다른 설정처럼 그 설정 이름으로 받는다. 키: `host_setting`(호스트가 든 설정 이름, 기본 `rest_host`. 값도 그 설정의 기본값도 없으면 `127.0.0.1`), `port_setting`(포트가 든 설정 이름, 기본 `rest_port`. 적었으면 `port = true`인 `[[settings.fields]]` 이름이어야 한다), `password_setting`(선택. `type = "password"`인 설정 이름. "비밀번호 자동 생성"이 빈 값을 채우고, `get_launch_command`가 돌려준 `rest_credentials.rest_password`를 여기에 적는다), `username`(선택. 게임이 정한 기본 인증 사용자 이름). 가리킨 설정이 없거나 표시가 다르면 로드 오류다(`value_problems`). `supported`에 `rest`가 없으면 읽지 않는다(`ModuleMetadata::rest`). 표를 적지 않고 `rest`만 받는 모듈(0.1.14-beta.1까지의 모듈)은 기본 이름의 설정을 본다. 호스트·포트 설정은 원격(디스코드·챗봇)에서 바꿀 수 없다(`rest_target_settings`, 05 액션 원격 규칙). 0.1.14-beta.1까지의 `[credential_map]`과 데몬에 박혀 있던 값(사용자 이름 `admin`, 포트 8212)을 대신한다 |

> **RCON 정책**: 명령 경로의 우선순위는 STDIN → REST → RCON이다. 다른 경로가 있으면 RCON을 쓰지 않는다. 데몬의 RCON 클라이언트(`D:src/protocol/rcon.rs`, Source RCON 프로토콜)는 두 경우에 쓰인다: `[protocols] supported`에 `rcon`만 있는 모듈(정말 RCON만 받는 서버), 그리고 `stdin`·`rcon`을 받고 `rest`가 없는 모듈의 인스턴스 중 관리형 시작을 끈 것(`managed_start = false`. 콘솔 stdin이 없다, 사용자 결정). 판정은 `Supervisor::rcon_port_for` 하나다. 그런 인스턴스를 시작하면 데몬이 인스턴스 폴더에 `rcon.json`(`{port, password}`, 주인만 읽기, 원자적 쓰기)을 한 번 만든다(`Supervisor::ensure_rcon_access`). 포트는 `[protocols] rcon_port`부터 차례로 보아 다른 인스턴스의 RCON 포트·저장해 둔 포트(게임 포트와 `port = true` 설정 값: REST 포트도 그런 설정이다)도 이 인스턴스의 포트도 아니고 지금 열 수 있는 첫 포트(최대 200개)다. 그래서 같은 모듈의 인스턴스 둘이 같은 포트를 받지 않는다. 비밀번호는 무작위 16자다. 준비하지 못하면 시작이 실패한다. RCON을 더 쓰지 않게 되면(관리형 시작을 켬, 모듈이 업데이트로 `rest`나 `stdin`을 갖게 됨) 다음 시작 때 `rcon.json`을 지운다. 모듈 config에는 `rcon_port`·`rcon_password`로 이 값이 실린다(모듈 설정·요청의 같은 키보다 앞선다, `insert_instance_fields`). RCON만 받는 모듈은 시작 때 이 값을 게임 설정에 쓰고 RCON을 127.0.0.1에서만 받게 한다. 데몬은 늘 `127.0.0.1:<port>`에만 접속한다. 비밀번호는 `rcon.json`에만 저장하고 인스턴스 API 응답·로그·알림에 넣지 않는다. 실행 인자 미리보기에서는 `***`로 가리고, config 로그는 키 이름으로 가린다. `rcon.json`은 데몬 항목(`DAEMON_ENTRIES`)이라 모듈 데이터 폴더로 넘기지 않는다. 콘솔 명령(`method = "console"`)과 정의에 없는 한 줄, 모듈 HOST `instance.stdin`(`daemon_stdin_command`, 정지의 `request_console` 포함)은 콘솔이 있으면 stdin으로, 없고 RCON 경로가 있으면 RCON으로 간다(`command::stdin_for` → `rcon_for`). 명령 뒤에 끝 표시(빈 RESPONSE_VALUE)를 보내 그 답으로 여러 패킷 답의 끝을 알고, 끝 표시에 답하지 않는 서버는 첫 답 뒤 0.3초 조용하면 끝으로 본다(시간 초과로 다시 보내 명령이 두 번 도는 일을 막는다). 답은 모은 바이트를 한 번에 UTF-8로 바꿔 `data.response`에 담고 `protocol: "rcon"`을 붙인다. 실패는 400 `invalid_argument`(빈 줄·여러 줄·4096바이트 초과) 또는 502 `rcon_unreachable`·`rcon_auth_failed`·`rcon_timeout`(접속·인증·답 전체 5초)·`rcon_failed`다. 오류 문구에는 비밀번호와 서버 답을 넣지 않는다. RCON 경로가 있어도 서버가 꺼져 있으면 접속하지 않고 409 `server_not_running`이다. RCON 경로가 없는 서버(콘솔 없음)는 예전처럼 409 `no_command_path`다. 서버가 콘솔 입력을 읽지 않아 대기열이 차 있으면 기다리지 않고 503 `console_input_full`을 받는다. 데몬이 재시작해도 saba-runner에 다시 붙어 stdin을 유지한다. 정지는 데몬이 RCON으로 `stop_command`를 보내지 않는다. RCON만 받는 모듈의 `stop()`이 `daemon_rcon_command(instance_id, <정지 명령>)`(0.1.12, HOST `instance.rcon`)로 데몬 `/rcon`과 같은 길에 정지 명령을 보낸다. 데몬이 실패로 답하면 `ConnectionError`(`error_code` 속성)가 나므로, 모듈은 그때 `graceful_stop_unavailable`로 답한다. 한계: 정해진 RCON 포트를 바꾸는 API는 아직 없다. minecraft·zomboid는 `supported = ["stdin", "rcon"]`이다. 실행 직전에 관리형 시작이면 RCON을 끄고(minecraft `enable-rcon=false`, zomboid `RCONPassword` 비움), 관리형 시작을 껐고 데몬이 `rcon_port`·`rcon_password`를 넘기면 그 값으로 켠다(minecraft `enable-rcon`·`rcon.port`·`rcon.password`, `broadcast-rcon-to-ops=false`. zomboid `RCONPort`·`RCONPassword`). 사용자가 RCON 설정 항목으로 켤 수는 없다. 모듈은 RCON 받는 주소를 따로 127.0.0.1로 묶지 않는다(게임 설정에 RCON 전용 주소 항목이 없다). 비밀번호는 데몬이 만든 무작위 16자다. 명령은 늘 데몬 REST 경로로 가고, `configure()`는 저장할 때마다 module.toml `[remote_access] forced`(`RESTAPIEnabled=True`·`RCONEnabled=False`)를 공용 `remote_access_values`로 쓴다. 콘솔 명령은 `method = "console"` + `console_template`이다(예전 이름 `rcon`·`rcon_template`도 별칭으로 읽힌다).

#### `[config]` (`ConfigSection`)
| 키 | 타입 | 사용처 |
|---|---|---|
| `server_executable` | String | `working_dir + server_executable`로 실행파일 자동 해석 (`mod.rs`), 설치 시 백업 대상, 마이그레이션 (`instance/create.rs`) |
| `process_name` | String | 인스턴스 생성 시 `instance.process_name`에 복사 → auto-detect (`instance/create.rs`, `mod.rs`) |
| `default_port` | u16 | 인스턴스 생성 시 `instance.port` 기본값 |
| `stop_command` | String | managed stop 때 stdin으로 전송. 기본값 `"stop"` (`mod.rs`) |
| `stop_signal` | `"interrupt"` | 일반 정지에 콘솔 명령 대신 보낼 신호. `interrupt`면 managed stop이 Ctrl+C(unix는 SIGINT)를 보내고 서버가 저장하고 끝나기를 `stop_timeout`만큼 기다린다(§3.4 managed stop 2번). 저장 처리기가 Ctrl+C에만 붙은 서버(공식 정지 방법이 Ctrl+C뿐인 게임)용. 없으면 `stop_command`를 쓴다. 0.1.13 |
| `stop_timeout` | u64(초) | managed graceful stop 대기 시간. 기본값 30. 인스턴스 설정 `stop_timeout`이 있으면 그 값이 앞선다(§ 데몬이 읽는 setting) |
| `announce_command` | String | 게임 안 공지에 쓰는 `[[commands.fields]]` 이름 (예약 재시작 예고 등) |
| `kick_command` | String | 자동 강퇴에 쓸 등록 명령 이름. 첫 입력은 대상, 둘째 입력은 사유다. 참조한 명령이 없으면 검사를 통과하지 못한다 |
| `kick_id_prefix` | String | 지정하면 서버가 확인한 대상 ID 앞에 이 값을 붙인다. ID를 확인하지 못하면 이름으로 대신 실행하지 않는다 |

`java_path`·`ram` 같은 게임 설정은 `[config]`가 아니라 `[[settings.fields]]`에 있다. `[config]`의 모르는 키는 경고 뒤 무시한다. `executable_path`는 0.1.14-beta.4에서 지웠다: 데몬도 클라이언트도 읽지 않았고 `/api/modules` 응답에만 실려 있었다. 서버 실행 파일 이름은 `server_executable`, 실제 경로는 인스턴스의 `executable_path`(01)다. 옛 module.toml에 남아 있으면 모르는 키 경고로 넘긴다.

#### `[detection]` (`DetectionSection`)
| 키 | 타입 | 사용처 |
|---|---|---|
| `cmd_patterns` | Vec<String> | auto-detect 때 커맨드라인 필터 (`mod.rs`) |
| `dir_signatures` | Vec<String> | `POST /api/modules/detect`는 각 항목에 맞는 파일이 선택한 폴더 바로 아래에 있는지 확인한다. 한 항목에서 `\|`로 구분한 이름은 하나만 맞으면 된다. `*`는 파일 이름 패턴이다. 폴더 이름은 일치로 보지 않는다. `LoadedModule::matches_dir`는 여러 패턴에 같은 파일 목록을 쓴다. |
| `graceful_exit_patterns` | Vec<String> | 정상 종료 문구(정규식). 종료 판정에 쓴다 (§3.6) |
| `crash_artifacts` | Vec<String> | 크래시 때 생기는 파일. 종료 판정에 쓴다 (§3.6) |

예전 키 `process_patterns`는 읽는 곳이 없어 지웠다. 남은 module.toml도 그대로 로드된다(JSON Schema는 새 모듈에서 거절한다).

`common_paths`와 `[detection.linux]`는 스키마에 없고, 실제 모듈에서도 지워졌다.

#### `[launch]` (`LaunchSection`)
`log_files`(서버가 파일에 쓰는 로그, saba-runner가 따라 읽어 콘솔에 합친다. 서버를 띄우기 전에 기존 파일의 크기와 수정 시각을 기록한다. 덮어쓰기를 구분할 꼬리 바이트는 최근 파일부터 읽고 최대 500ms 기다린다. 이때 꼬리를 얻지 못한 파일은 첫 조회에서 기존 크기와 수정 시각을 기준으로 읽는다. 이 파일이 이전보다 길게 덮어써지면 추가 기록으로 볼 수 있다. 실행 중에는 500ms마다 확인하고 종료할 때 한 번 더 읽는다. 줄은 출력과 같이 `MAX_LINE`(64 KiB)에서 끊고, 파일이 줄어들거나 읽은 자리 앞의 바이트(끝 64바이트와 끝나지 않은 조각 전체 중 긴 쪽)가 달라지면 새로 쓴 파일로 보고 처음부터 읽으며 끝나지 않았던 앞 조각은 버린다, `runner/src/follow.rs` `read_new`), `console`(`pipe` 기본 / `pty`). palworld가 `console = "pty"`를 쓴다. pty에서 runner는 받은 출력을 줄 단위가 아니라 읽은 만큼 처리하고, Windows ConPTY가 보내는 커서 위치 질의(`ESC[6n`, 두 번에 나뉘어 와도)에 `ESC[1;1R`로 답한다(답이 없으면 콘솔 클라이언트가 멈춘다). 터미널 제어 문자는 지우지 않고 한 줄짜리 화면에 그려 본 모습으로 남긴다(`runner/src/screen.rs` `render`): `\r`로 덮어 쓴 줄은 마지막 내용만, 커서 이동(`ESC[nC`·`ESC[nG`·`ESC[r;cH`의 칸)과 글자 지우기(`ESC[nX`·`ESC[K`)는 빈칸으로 되살리고(ConPTY는 빈칸 대신 커서 이동을 보낸다), 넓은 글자는 두 칸으로 센다. 다른 줄로 가는 이동은 칸 위치만 쓴다. 줄바꿈 없이 쓴 조각(팰월드 REST 접근 로그)은 0.5초 동안 더 오는 출력이 없으면 한 줄로 내보낸다(`PARTIAL_LINE_IDLE`). 데몬은 러너 로그에서 따라 읽은 줄에 러너가 쓴 시각을 그대로 달아, 서버가 꺼진 뒤 디스크 기록과 같은 줄로 맞춰진다. `line_start`(선택, 정규식): 서버가 줄바꿈 없이 이어 쓴 출력을 맞는 자리마다 새 줄로 나눈다(줄 처음과 빈 맞음은 나누지 않는다, 파이프·pty 둘 다). 데몬이 saba-runner `--line-start`로 넘긴다(`RunnerLaunch::line_start`). 틀린 정규식이나 빈 글자에 맞는 정규식은 스키마 1 이상이면 `module_schema_invalid`, 스키마 이전 모듈은 경고 뒤 쓰지 않는다(`line_start_problem`). 없으면 나누지 않는다. palworld가 `line_start = '\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\] \[LOG\]'`(팰월드 자체 시각 머리, 0.1.11 데몬부터)를 쓴다. 0.1.10 데몬은 이 키를 몰라 스키마 1 모듈을 `module_schema_invalid`로 거절한다. 버전은 발행할 때만 올리므로 그 전의 main 데몬도 0.1.10으로 보고한다. 그래서 이 키를 쓰는 모듈은 0.1.11을 발행할 때 `saba-core = ">=0.1.11-0"`으로 올린다(`-0`이 없으면 `0.1.11-beta.N`·`-rc.N` 데몬이 정식보다 낮아 모듈을 받지 않는다, `dependency_with_zero_prerelease_accepts_test_releases_of_that_version`). `diagnose_files`(문자열 배열, saba-core 0.1.14-beta.2): 로그 진단이 콘솔 줄(`log_lines`)을 받지 못했을 때 끝부분을 읽을 로그 파일. 서버 폴더 기준 상대 경로이고 앞에서부터 줄이 있는 첫 파일을 쓴다. 절대 경로나 `..`가 든 값은 로드 오류다(`is_inner_relative_path`). 데몬은 모양만 검사하고 공용 도우미 `diagnose_log`(§2.5)가 읽는다(minecraft `logs/latest.log`, palworld `Pal/Saved/Logs/Pal.log`).

#### `[backup]` (`ModuleBackup`)
`paths`(`{설정 이름}` 치환. 경로 형식이 아닌 설정(`type="file"`·`format="path"`가 아닌 것) 값은 서버 폴더 안 상대 경로만 받고, 절대 경로나 `..`이면 그 경로를 백업·복원 범위에서 뺀다), `save_command`(백업 전에 실행할 명령 이름), `pause_command`·`resume_command`(켜진 서버에서 저장 전에 자동 저장을 멈추고 백업이 끝나면 실패해도 되돌리는 명령 이름. `pause_command`만 있으면 로드 실패), `save_done_pattern`(켜진 서버에서 `save_command`가 다 썼다고 알리는 콘솔 줄의 정규식. 데몬은 명령을 보낸 이후에 나온 줄만 최대 120초 기다린다. 콘솔이 없어 RCON으로 보내는 서버는 `save_command`의 RCON 답을 같은 120초까지 기다려 그 답에서 이 줄을 찾는다(다른 RCON 명령의 답은 5초). 틀린 정규식이면 로드 실패), `exclude`(폴더 안에서 담지 않을 파일 이름 패턴, `*` 가능. 켜진 서버가 잠가 두는 파일용), `hook`(true면 lifecycle `backup_paths()`가 경로를 준다), `snapshots`(true면 lifecycle `backup_snapshots()`가 게임이 스스로 만든 자동 백업을 `{success, snapshots: [{id, created, paths: [{from, to}]}]}`(새것부터, `from`은 스냅샷 안의 경로, `to`는 그것이 되돌아갈 월드 자리)로 준다. 스냅샷이 zip 하나면 항목에 `archive`(그 zip 경로)를 더하고 `from`은 zip 안의 상대 경로(`/`, 위로 올라가거나 절대 경로면 `module_path_outside`)로 준다. 데몬은 그 항목만 백업 폴더 안 `.snapshot-<uuid>`에 풀어 적고 그 자리를 지운다. 스냅샷이 폴더 하나면 항목에 `folder`(그 폴더 경로)를 더한다. 백업 목록에 함께 보이고, 사바쨩 백업으로 보관하거나 바로 복원하거나 지울 수 있다(지우면 `archive`, 아니면 `folder`, 둘 다 없으면 `from`들을 지운다. 그 자리가 경계의 뿌리이거나 `to`를 품으면 `module_path_outside`). 01 §백업). 네 모듈 모두 `hook`을 선언한다. 팰월드와 좀보이드는 `snapshots`도 선언한다. 세 명령 이름은 `[[commands.fields]]` 이름이어야 한다.
- `offline_only = true`이거나 실행 중 저장을 준비할 수 없으면 409 `backup_offline_required`로 중단한다. 저장을 선언한 모듈은 사용 가능한 명령과 `save_done_pattern`, 완료를 관찰할 경로가 필요하다. 저장 거절은 `backup_save_rejected`, 완료 미확인은 `backup_save_unconfirmed`다. 두 경우 모두 새 백업을 만들지 않는다.
- 중지 명령에 이미 자동 저장이 꺼져 있다는 답이 오면 백업 후에도 꺼 둔다. 콘솔 명령에 대한 완료 줄을 기다릴 때는 같은 서버의 다음 명령을 대기시킨다.
- 이전 모듈이 `folder`와 빈 `paths`를 함께 반환하면 데몬은 그 폴더만 건너뛴다. 다른 자동 백업은 목록에 남는다. 빈 폴더는 복원하거나 삭제하지 않는다.
- 켜진 서버가 잠근 파일(Windows 공유·잠금 위반 32·33)을 읽지 못하면 백업은 409 `backup_file_locked`(`file`: 파일 이름만)로 실패한다. 반쪽 백업을 만들지 않는다 (`backup::LockedFile`). 폴더를 걷는 사이 서버가 지운 파일·폴더(목록에는 있었지만 읽을 때 없는 것)는 실패가 아니라 건너뛴다. 디스크(또는 할당량)가 차서 쓰지 못하면 507 `backup_disk_full`이다(그 밖의 쓰기 실패는 500 `backup_failed`). 백업 뒤 `resume_command`를 보내지 못하거나 그 답의 첫 줄이 `[commands] failure_patterns`에 맞으면(서버가 거절) 백업은 남기되 500 `autosave_not_resumed`(`backup`: 백업 이름)로 실패를 알린다(자동 저장을 확인하고 필요하면 서버를 다시 시작한다). 켜진 서버에서 `pause_command`·`save_command`의 답이 `[commands] failure_patterns`에 맞으면(서버가 명령을 거절) 백업을 만들지 않고 409 `backup_save_rejected`(`command`, `reason`: 실패 모양의 `reason`)로, `pause_command`·`save_command`를 보내지 못했거나(`save_done_pattern` 유무와 상관없이) `save_done_pattern`의 줄이 한도 안에 나오지 않거나 그사이 서버가 꺼지면 409 `backup_save_unconfirmed`(`command`)로 실패한다. 이때 백업을 만들지 않고 오래된 백업도 정리하지 않는다(`backup.rs` `save_for_backup`). 서버가 켜져 있으면 어느 쪽이든 `resume_command`는 보낸다. 정지·재시작은 작업 잠금을 기다리지 않으므로, 켜진 서버를 묶는 사이 서버가 꺼지거나 다시 켜지면(프로세스가 없어지거나 추적을 새로 시작함. 정지 요청이 실패해 같은 프로세스가 돌고 있거나, 감시 주기가 런처 PID를 진짜 서버 PID로 바꿔 단 것(`replace_pid`, 추적 시작 시각은 그대로)은 해당하지 않는다) 종료 저장과 겹쳐 읽었을 수 있는 그 백업을 지우고 409 `backup_server_stopped`로 실패한다. 오래된 백업은 정리하지 않고, 그 서버에 `resume_command`를 보내지 않는다(다시 켜진 서버는 자동 저장이 켜진 채 시작한다). 백업이 실패하고 `resume_command`도 실패하면 상태는 백업 실패 그대로 두고 코드를 `backup_failed_autosave_off`로 바꾼다(`cause`: 백업 실패 코드, `command`: 되돌리지 못한 명령). 콘솔이 없는 서버(RCON 등)는 명령 답에서만 완료 줄을 찾는다. `remote = false` 명령은 `GET /api/instance/:id/commands`에 `remote:false`로 실리고, 액션 `server.command:<이름>`의 표면이 GUI·CLI뿐이다.
- 러너가 관리하는 서버에서 `pause_command`와 `resume_command`를 함께 쓰면 자동 저장을 끄기 전에 인스턴스 상태 폴더의 `backup-autosave.json`에 실행 정보를 기록한다. 자동 저장 재개에 성공하면 기록을 지운다. 데몬이 중단됐다가 같은 러너에 다시 연결되면 러너 PID, 게임 PID, 시작 시각, 모듈과 재개 명령이 모두 같은지 확인한다. 일치할 때만 현재 모듈의 `resume_command`를 보낸다. 정상 종료 때는 이 작업도 기다린다.
- `[backup]`이 없는 모듈: 수동 백업만 400 `backup_unsupported`이고, 자동 백업(업데이트 전·예약·복원 전)은 건너뛴다. 그래서 업데이트가 막히지 않는다 (`D:src/ipc/handlers/backup.rs`).
- `hook = true`일 때 `backup_paths()`가 실행 중인 월드를 확인할 수 없어 `server_running`을 반환하면 데몬은 409로 작업을 중단한다. 다른 호출 오류는 500으로 처리하고 오류 필드를 유지한다. 경로를 확인할 수 없으면 업데이트·복원도 진행하지 않는다 (`backup.rs`).
- `paths`는 문자열 배열이다. 선택 필드 `restore_roots`도 같은 형식이다. 빈 경로 또는 형식 오류가 있으면 `backup_failed`로 중단한다. `[backup].paths`에서만 `{설정 이름}`을 치환한다. 훅이 준 경로는 그대로 해석한다. 경로가 중복되면 첫 항목을 유지한다.
- 자동 백업마다 고유한 `id`와 한 쌍 이상의 `from`·`to`가 필요하다. `folder`를 주면 모든 원본이 그 안에 있어야 한다. `archive`와 `folder`는 함께 쓸 수 없다. 목록이 불완전하면 보관·복원·삭제를 중단한다.
- 복원 전 백업은 지금 설정이 가리키는 경로와 함께 복원이 덮을 경로도 담는다(월드 이름을 바꾼 뒤 옛 백업을 복원해도 옛 월드의 진행분이 남는다). 서버 폴더를 옮겨 백업 경로가 지금 서버 폴더·인스턴스 폴더·백업 경로·훅의 `restore_roots` 밖이면 복원은 400 `restore_outside`다. 기본 자리(인스턴스 폴더 안)에 있던 서버 폴더를 옮긴 경우에는 옛 자리를 가리키는 백업 경로를 지금 서버 폴더로 바꿔 복원한다.
- 백업 형식(0.1.9~): 파일 내용은 `backups/objects/<해시 앞 두 글자>/<sha256>`에 한 번만 두고(deflate), 백업 zip에는 매니페스트 `saba-backup-v2.json`(항목별 원래 절대 경로, 파일마다 상대 경로·해시·크기·수정 시각·내용 파일 크기·유닉스 권한 비트, 하위 폴더, 링크)과 요약 `saba-backup-v2-summary.json`(`size`·`stored`)만 담는다. 가장 새 백업과 크기·수정 시각이 같은 파일(그 백업 시작 2초 전보다 먼저 바뀐 것)은 내용 파일의 크기가 적어 둔 그대로이고 풀어 본 내용의 해시·크기가 맞을 때만 다시 읽지 않는다. 같은 해시의 내용 파일이 있는데 크기가 다르거나 풀어 본 내용이 맞지 않으면 망가진 것으로 보고 새로 쓴 것으로 바꾼다(`object_intact`). 이 데몬이 켜진 뒤 한 번 풀어 보아 맞았거나 새로 쓴 내용 파일은 크기·수정 시각이 그대로면 24시간 동안 다음 백업이 다시 풀지 않는다(`INTACT_OBJECTS`·`INTACT_FOR`, 월드가 크면 백업마다 수 초가 들었다). 그래서 크기·수정 시각을 그대로 둔 채 망가진 내용 파일은 그 시간 안에는 백업이 이어 쓰고, 복원이 막는다. 시간이 지나면 다시 풀어 보고 망가졌으면 새로 쓴 것으로 바꾼다. 새로 쓴 내용 파일은 매니페스트를 쓰기 전에 몇 갈래로 나눠 한꺼번에 디스크에 내린다. 백업을 지우거나 정리하면 남은 백업이 쓰지 않는 내용을 치운다. 이때 목록이 아니라 폴더의 백업 이름을 단 파일을 모두 보고(그 이름의 폴더는 백업이 아니다), 열거나 읽지 못하는 백업이 하나라도 있으면 치우지 않는다(열리지 않거나 매니페스트가 없는 것, 대상이 없는 링크는 목록에 `readable:false`로 보인다). 정리는 백업 zip마다 쓰는 내용을 데몬 안에 적어 두고, zip의 크기·수정 시각이 그대로면 매니페스트를 다시 읽지 않는다(`USED_CONTENT`, 데몬을 켠 뒤 첫 정리만 모두 읽는다). 백업 폴더(`backups/`)가 백업할 폴더 안에 있으면(서버 폴더가 인스턴스 폴더이고 경로가 `.` 등) 그 폴더는 담지 않는다. 판 2 zip은 혼자서는 내용이 없으므로 옮길 때는 `backups/` 전체(`objects/` 포함)를 함께 옮겨야 하고, 이름을 바꾼 zip은 백업으로 보지 않아 다음 정리가 그 내용을 지운다. 재사용은 크기·수정 시각만 보므로(rsync 빠른 검사와 같다) 수정 시각을 보존하며 같은 크기로 내용만 바꾸는 도구, 파일 시스템 시계가 데몬과 어긋난 네트워크 드라이브에서는 바뀐 내용을 놓칠 수 있다. Windows에서 백신이 막 쓴 임시 내용 파일을 잡고 있어 이름 바꾸기가 실패하면 그 백업 전체가 실패로 끝난다(성공으로 알리지 않는다). 복원은 내용의 해시·크기를 확인하고 맞지 않으면 실패해 되돌린다. 복원한 파일에는 매니페스트의 수정 시각과 유닉스 권한 비트(`mode`, 리눅스·맥에서 만든 백업에만 있다)를 되돌려 놓는다. 그래서 복원 뒤 첫 백업은 가장 새 백업에 더해 이 데몬이 방금 복원한 백업의 기록(크기·수정 시각)도 보고, 복원한 그대로인 파일은 다시 읽지 않는다(`LAST_RESTORED`, 다음 백업을 만들거나 데몬을 다시 켜면 잊는다). 0.1.8까지의 백업(`saba-backup.json`과 파일을 zip에 담은 판 1)도 그대로 복원한다. 판 2에는 `saba-backup.json`이 없어 0.1.8 데몬은 복원을 거절한다(`backup/mod.rs`). 만들기·지우기·정리·복원은 백업 폴더마다 하나씩 돈다.
- 복원할 때 남기는 복원 전 백업이 오래된 자동 백업을 정리해도, 복원 대상 백업은 지우지 않는다 (`D:src/backup/mod.rs`, `backup.rs`). 백업 파일 이름에는 밀리초가 붙고, 같은 밀리초의 백업이 이미 있으면(종류가 달라도) 두 자리 번호를 붙여 이름순이 만든 순서가 된다 (`backup/mod.rs` `unique_name`). 다만 이름은 지역 시각이라 서머타임이 끝나는 시간에는 뒤바뀔 수 있어, 목록·정리의 순서는 만든 시각(판 2는 요약의 시작 시각, 판 1은 이름의 시각과 파일 수정 시각 중 이른 것. 판 1은 모두 0.1.8까지 만든 것이라 옮겼다 되돌려 수정 시각이 새로 찍혀도 판 2보다 새것으로 보지 않는다)으로 정하고 같으면 이름으로 정한다.

#### `[[settings.fields]]` (`SettingFieldToml` → `SettingField`)
| 키 | 타입 | 기본값 |
|---|---|---|
| `name` | String | ✔ |
| `type` | String | `"text"` (`default_field_type`). `text`·`password`·`number`·`file`·`select`·`boolean` 중 하나(`SETTING_TYPES`), 스키마 2는 `list`·`multiline`도(`SETTING_TYPES_V2`). 밖이면 스키마 v1·v2 모듈은 로드에 실패하고, 스키마 이전 모듈은 경고만 남긴다. `list`는 문자열 배열(API·저장·모듈 config 모두): `options`가 있으면 항목마다 그중 하나, `format`·`pattern`은 항목마다, 빈 항목·같은 값 두 번은 `invalid_format`, `default`는 문자열 배열(만들 때 채운다), 빈 문자열은 받지 않는다(빈 목록은 `[]`), 프리셋 값도 로드 때 같은 규칙으로 검사한다. `multiline`은 줄바꿈을 받는 문자열이고 `format`·`pattern`은 값 전체에 쓴다 |
| `label` | String | 없으면 `name`으로 대체 |
| `description` | String | — |
| `required` | bool | — |
| `default` | toml::Value | — (`get_setting_default`가 Int/String/Float/Bool을 파싱). 스키마 2 `list`의 기본값은 PATCH와 같은 검사(`validate_setting_value`: 항목 수·중복·`options`·형식)를 받고, 맞지 않으면 로드 오류 |
| `min`, `max`, `step` | f64 | — |
| `options` | **Vec<String>** | 문자열만 허용 |
| `group` | String | 없음·`basic`(서버 설정), `saba-chan`, 또는 공통 카테고리 `player`·`world`·`mob`·`item`·`building`·`admin`·`pvp`·`communication`·`network`·`integration`·`advanced` (`module_loader::SETTING_GROUPS`, JSON Schema enum). `saba-chan`은 사바쨩 설정(실행 방식·Java 경로·메모리·실행 인자처럼 게임 설정 파일에 없는 값)이라는 선언이다: 설정 PATCH 뒤 `configure`의 `settings`로 넘기지 않는다. 카테고리는 표시용이다: GUI가 서버 설정 다음에 이 순서로 접는 카드를 그리고, 카드 이름은 앱 locales `server_settings.group_<id>`에만 둔다(모듈 locales에 쓰지 않는다). 모르는 이름은 로드되지만 `warnings`에 실리고 고급 카드에 보인다. 화면에 바로 드러나지 않는 성능·진단 값(저장 주기·틱·캐시·로그 형식)은 `advanced` |
| `port` | bool | `false`. 네트워크 포트 값이면 true. 같은 게임 인스턴스를 여럿 만들 때 데몬이 겹치지 않게 옮긴다 |
| `public` | string? | `"tcp"`·`"udp"`·`"both"`. 친구가 밖에서 접속하는 포트이면 그 프로토콜. 포트포워딩 확인(01 `/api/instance/:id/port-check`)이 이 칸만 본다. `port = true`가 필요하다. 옛 데몬은 모르는 칸 키로 무시한다 |
| `install` | bool | `false`. 서버를 만들 때 고르는 설정(받을 서버 파일·새 월드가 달라지는 값). GUI 새 서버 화면, 웹 원격 서버 만들기, CLI `server add`가 칸 종류(select·boolean·text·number, 그 밖의 종류는 만든 뒤 설정 화면에서)대로 묻고, 고친 칸만(비운 칸은 빼고) `POST /api/instances`의 `module_settings`로 보낸다. select 선택지 이름은 모듈 locales `settings.<칸>.options.<값>`(없으면 값 그대로, 설정 화면도 같다) |
| `install_options` | Vec<String> | 없음. `install = true`인 select에서 새 서버를 만들 때 고를 수 있는 `options`(사바쨩이 설치할 수 있는 값). 없으면 `options` 전부. 비어 있거나 `options` 밖의 값이 있거나 `default`·프리셋 값이 그 밖이거나 select·`install = true`가 아니면 로드 오류. 나머지 `options`는 가져온 서버를 판정할 때만 쓴다. 가져오기(`migration_source`)가 아닌 만들기에서 그 밖의 값을 보내면 400 `not_installable`(`fields`에 그 칸) |
| `arg` | String 또는 Vec<String> | — 이 값이 실행 인자로 들어가는 모양. 공백으로 나눈 토큰, `{value}`는 많아야 한 번(`"-port={value}"`, `"-servername {value}"`, `["-Xmx{value}", "-Xms{value}"]`). `{value}`가 없으면 boolean 플래그(있으면 true). `{value}`뿐인 모양은 로드 오류. 실행 인자 미리보기가 사용자가 친 추가 인자를 이 필드로 되돌릴 때 쓴다(`src/launch_args.rs`). 실제 실행 줄은 여전히 `get_launch_command`가 만든다 |
| `format` | String | — 값 형식: `memory_size`(숫자+K/M/G 한 글자, `4G`·`1024M`), `port`(1~65535 정수), `integer`, `path`(비어 있지 않고 줄바꿈 없음). 모르는 이름은 로드 오류 |
| `pattern` | String | — 값 전체가 맞아야 하는 정규식(잘못된 정규식은 로드 오류). `format`과 함께 PATCH 저장과 미리보기에서 검사한다(`validator::validate_format`) |
| `min_items`, `max_items` | u32 | 스키마 2, `list`만. 항목 수 범위(밖이면 400 `validation_failed`) |
| `max_length` | u32 | 스키마 2, `multiline`만. 글자 수 상한 |
| `restart_required` | bool | 스키마 2, `false`. 켜져 있을 때 바꾸면 다시 켜야 적용된다. PATCH 응답 `restart_required`에 실린다(01) |
| `visible_when` | `{field, equals}` 또는 `{field, in=[...]}` | 스키마 2. 다른 설정 값에 따라 보일지. `field`는 같은 모듈의 설정이고 자기 자신·순환·`list`·`multiline`·`password`·`file` 설정이면 로드 오류, 값은 그 설정 타입에 맞아야 한다. 비교는 타입으로 바꾼 값끼리(`number`는 "25565"와 25565가 같다), 값이 없으면 `default`로. 숨긴 설정은 값을 지우지 않고 `required`를 보지 않는다. `GET /api/instance/:id`의 `hidden`(CLI)과 GUI의 같은 계산이 쓴다(`validator::hidden_fields`) |
| `file_key` | String | — 이 설정이 게임 설정 파일에서 쓰는 키(예: `max-players`, `MaxPlayers`). 데몬은 읽지 않고 공용 도우미 `settings_to_file`·`settings_from_file`(§2.5)이 설정 이름과 파일 키를 이 한 곳에서 잇는다. 비었거나 `=`·줄바꿈이 들었거나 다른 설정과 겹치면 로드 오류(saba-core 0.1.11, 0.1.10 데몬은 모르는 키로 경고만 한다) |
| `runtime` | String | — 이 설정 값이 서버를 띄우는 런타임 실행 파일의 경로면 그 종류(saba-core 0.1.14-beta.2). 값은 데몬의 런타임 종류 표(`sandbox::RUNTIME_KINDS`)의 id이고 지금은 `java` 하나다(모르는 값은 로드 오류). 데몬이 이 선언으로 하는 일: ① 사용자가 직접 정한 값(`user_settings`)만 실행 대상 검사가 런타임으로 인정하고 격리 실행에 읽기로 연다(§3.1, §2.1 `ModuleMetadata::user_runtime_paths`), ② 원격(디스코드·챗봇)에서 바꾸지 못하게 한다, ③ 그 종류를 선언한 모듈의 호출에만 데몬이 찾은 런타임 목록(환경 변수, `java`는 `SABA_JAVA_RUNTIMES`)을 넘긴다. 선언 전 모듈(0.1.14-beta.1까지)이 쓰던 설정 이름 `java_path`는 `runtime`이 없어도 `java`로 읽는다(`LEGACY_RUNTIME_SETTINGS`, 모듈이 모두 선언하면 지운다). 새 런타임 종류(.NET 등)는 그 표에 한 줄과 탐색 함수를 더한다 |
| `versions` | String | — 이 설정이 있는 게임 버전 범위. 비교(`<` `<=` `>` `>=` `=`)와 점으로 나눈 숫자 버전을 공백이나 쉼표로 이은 것이고 모두 맞아야 한다(`"<1.21.9"`, `">=1.13 <1.20"`). 읽을 수 없으면 로드 오류. 데몬이 인스턴스의 `server_version`과 비교해(`validator::version_hidden`: 앞머리의 숫자만 본다 `1.21.9-pre2` → 1.21.9, 짧은 쪽은 0으로 채운다 `1.21` = `1.21.0`) 범위 밖인 설정 이름을 서버 목록·`GET /api/instance/:id`의 `version_hidden`으로 알리고(`hidden`에도 넣는다), 숨긴 설정이라 PATCH에서 `required`를 보지 않는다. 값은 지우지 않는다. 버전을 모르거나 숫자 버전이 아니면(스냅숏 이름, 브랜치 이름) 판단하지 않고 모두 남긴다. GUI 설정 탭은 그 설정을 그리지 않고 "설치된 버전(N)에 없는 설정 n개는 숨겼어요" 안내 줄을 보이며, 모듈 locales `settings_note.version_hidden`(선택, 한 문장)이 있으면 까닭으로 덧붙인다. 옛 데몬은 모르는 칸 키로 경고만 한다. 버전은 게임 서버에 묻지 않는다: 설치 때 고른(또는 그때의 최신) 버전을 만들기·버전 설치가 `server_version`에 적고, 가져온 서버는 `get_installed_version`이 파일에서 읽는다 |

- `fields`가 비어 있으면 `settings = None`이 된다.
- 옮기기: 문자열로 저장된 값의 설정이 모듈 업데이트로 `list`가 되면, 데몬이 인스턴스를 읽을 때(시작, 모듈 다시 읽기) 쉼표로 나누고 앞뒤 공백·빈 항목을 버려 배열로 바꾼다(`validator::migrate_list_values`, `Supervisor::migrate_settings`). 파일에는 다음 저장 때 쓴다.
- 옮기기(0.1.14-beta.2): 0.1.14-beta.1까지의 `instance.json`이 인스턴스 칸으로 저장한 REST 접속값(`rest_host`·`rest_port`·`rest_username`·`rest_password`)은 같은 때(`Supervisor::migrate_settings`) 모듈이 선언한 설정(`[protocols.rest]`)으로 한 번 옮겨 바로 저장한다(`ServerInstance::take_legacy_rest`). 인스턴스 칸이 데몬이 접속하던 값이라 같은 설정에 남아 있던 옛 값을 덮는다. 사용자 이름은 옮기지 않는다(모듈이 선언한다). REST를 받지 않는 모듈이면 쓰이지 않던 값이라 버린다. 모듈을 찾지 못한 인스턴스의 칸은 파일에 그대로 두고 모듈이 생긴 뒤 옮긴다. 같은 때 인스턴스 `extension_data`에 복사해 두던 모듈 `[install]` 값(`<방식>_app_id`·`_anonymous`·`_platform`·`_download_url`)도 지운다(`drop_install_copies`, §`[install]`).
- `players_detail`·`players_identity`·`stop_call_limit`·`backup_source`·`scope`는 데몬이 호출마다 정해 넣는 키다(`RESERVED_CALL_KEYS`). 같은 이름의 설정은 로드하되 경고하고, 그 값은 모듈 config에 싣지 않는다(`insert_instance_fields`).
- REST 접속값이 든 설정과 런타임 경로 설정은 이름이 정해져 있지 않다: `[protocols.rest]`와 설정 필드의 `runtime`이 가리킨다(적지 않은 옛 모듈만 `rest_host`·`rest_port`, `java_path` 이름으로 읽는다).
- 데몬이 직접 의미를 부여하는 setting 이름은 시작 경로를 고르는 `managed_start`(`mod.rs`), 자동 재시작의 `auto_restart`·`restart_on_unknown_exit`(`mod.rs`), 세션 로그 보관 수 `log_sessions_keep`(`mod.rs`), 접속자 없을 때 자동 정지 `idle_stop`(불리언, 기본 끔)·`idle_stop_minutes`(기본 30, 1~1440)·`idle_stop_grace_minutes`(기본 15, 0~1440)(`supervisor::idle`: 접속자 수 갱신(§2.3 `[status] players`) 바로 뒤 1분마다 `service::lifecycle::stop_idle_servers`가 기존 조회 결과를 확인한다(`players::for_stop`). 준비 문구를 기다리는 동안이나 콘솔·모듈 중 한쪽이라도 접속자를 확인하면 빈 시간을 세지 않는다. 0명이 `idle_stop_minutes`분 이어지고 켠 지 `idle_stop_grace_minutes`분이 지났으면 저장 후 정지한다. 강제 종료하지 않는다(`graceful_stop`을 끈 서버는 바로 끈다, §3.4). 저장 후 종료를 요청할 길이 없다는 답(`graceful_stop_unavailable`)을 받으면 그 실행(켠 시각)이 바뀌거나 그 서버의 설정을 저장할 때까지 다시 해 보지 않는다(`idle::give_up`·`idle::retry`). 수를 모르는 동안과 사람이 있는 동안은 처음부터 다시 센다. 이 판정을 위해 서버에 따로 묻지 않는다. 정지의 감사 출처와 `instance.stopped`의 `source`는 `idle`), 응답 없는 서버 감시 `unresponsive_action`(`off`·`notify`(기본)·`restart`)·`unresponsive_minutes`(기본 10, 5~1440)(`supervisor::watchdog`에서 접속자 수 갱신이 모은 응답 실패 기록(`players::silent_for`)을 본다. 준비 문구를 기다리는 동안의 응답 실패는 제외한다. 켜진 서버가 그 시간 넘게 답하지 않으면 끊김 한 번에 한 번 `instance.unresponsive`를 내고 `restart`면 다시 시작한다(감사 출처 `watchdog`). 다시 시작한 서버도 답이 없으면 또 다시 시작하지 않고 알리기만 한다. 서버 목록의 `unresponsive`·`unresponsive_minutes`도 이 시간이 지난 뒤부터 실린다(`off`여도). 이 감시를 위해 서버에 따로 묻지 않는다), 정지 대기 시간(초) `stop_timeout`(모듈 `[config] stop_timeout`보다 앞선다, 1~3600, `supervisor::stop_timeout_of`. 데몬이 기다리는 managed 정지에 쓴다. non-managed 정지는 모듈 `stop()` 호출 하나이고, 그 호출의 시간 제한이 `stop_timeout + 30`초다(`supervisor::module_stop_limit`))이다. 자동 재시작·자동 정지·응답 없음 감시 값을 데몬이 실제로 쓰는 모양(기본값·범위 적용)은 서버 정보의 `effective`로 알린다(`supervisor::Effective`, 01 문서 `ServerInfo`). 이 값들도 module_settings라서 모듈 함수 config에 펼쳐 들어간다. 모듈 `stop()`의 config에는 데몬이 실제로 쓸 `stop_timeout`(인스턴스 값, 모듈 값, 기본 30 순)과 그 호출의 시간 제한 `stop_call_limit`(초, non-managed면 `stop_timeout + 30`, managed면 120)이 늘 실린다. `stop_call_limit`이 없으면(0.1.8 데몬) 모듈은 120초 안에 끝나게 기다린다. non-managed 정지(`managed:false`)의 모듈은 이 값만큼 기다리고 자기 상한을 두지 않는다. managed 정지(`managed:true`)의 모듈은 저장·종료 요청만 보내고 바로 `success`를 돌려준다(기다림과 강제 종료는 데몬이 한다).
- 실제 모듈에서 쓰이는 type 값: `text`, `number`, `boolean`, `select`, `password`, `file` (지금 공식 모듈은 모두 스키마 2).

#### `[[commands.fields]]` (`CommandFieldToml` → `CommandField`)
| 키 | 타입 | 비고 |
|---|---|---|
| `name` | String ✔ | |
| `label` | String | 없으면 `name` |
| `description` | String | |
| `method` | String | `console`은 stdin 또는 RCON, `rest`는 HTTP, `module`은 lifecycle의 `command()`를 쓴다. `in_game`은 게임 안에서만 쓸 수 있다. 데몬은 목록에 사유를 싣고 실행을 거절한다 |
| `http_method` | String | REST 전용. 기본 `GET` |
| `endpoint_template` | String | REST 전용. 없으면 `/<name>` |
| `console_template` | String | 예를 들어 `"kick {player}"` 형식이다. 데몬은 각 값을 한 번만 치환한다. 값에 들어 있는 `{key}`는 다시 해석하지 않는다. CR·LF·NUL을 거절한다. 공백이 있는 중간 인자는 인용 규칙이 필요하다 |
| `console_heads` | String[] | `module`이 명령 한 줄을 조립할 때 허용할 첫 낱말들이다. 데몬은 `prepare_only: true`로 호출하고, 반환한 `line`이 한 줄이고 첫 낱말이 일치할 때만 콘솔로 보낸다. 동적 명령에는 허용하지 않는다 |
| `risk` | String | `safe` / `caution` / `danger`, 없으면 caution |
| `inputs` | Vec<CommandInput> | |
| `remote` | bool | 기본 true. false면 heartbeat 명령 목록에 싣지 않고 디스코드·챗봇 채팅 명령에서 없는 명령(`UNKNOWN_COMMAND`)이다. 데몬 기능이 같은 일을 하는 명령용(접속자 목록은 채팅 `players`) |
| `sensitive` | bool | 기본 false. true이거나 비밀번호 입력이 있으면 응답과 기록에서 값을 가린다 |
| `versions` | String | 설정과 같은 버전 조건이다. 서버의 게임 버전에 적용한다 |
| `visible_when`, `disabled_when` | 조건 | 인스턴스 설정으로 사용 가능 여부를 판정한다. 목록과 실행에 같은 조건을 쓴다 |
| `reply_pattern` | String | 콘솔 답에서 값을 뽑는 정규식(이름 있는 그룹). 맞고 모듈 locales `commands.<이름>.done`이 있으면 채팅 답이 그 문구에 그룹 값을 넣는다 (`{{그룹}}`) |

새 모듈에는 위 표의 이름을 쓴다. 구버전의 `rcon`은 `console`로, `dual`·`both`와 생략한 방식은 `module`로 읽는다. `rcon_template`은 `console_template`의 옛 이름이다. `command_template`은 지원하지 않는다. 호환 이름의 지원 종료일은 정하지 않았다. 스키마 버전을 선언한 모듈은 알 수 없는 방식이 있으면 로드 검사에서 실패한다. 동적 목록은 잘못된 항목을 제외한다.

`[commands]`의 `failure_patterns`에 맞으면 422 `command_failed`와 `outcome: "rejected"`를 반환한다. 선택한 `reason` 그룹만 사유로 쓴다. `unchanged_patterns`는 이미 같은 상태인 답을 가려낸다. 그다음 명령의 `reply_pattern`에 맞는 부분만 콘솔 답으로 전달한다. 일치하는 답을 못 받은 명령은 전송만 확인한다. `redact_patterns`는 출력에서 가릴 문구를 지정한다. 러너는 기록 전에 이 규칙을 적용한다. 데몬도 RCON 응답을 반환하기 전에 같은 규칙을 줄마다 적용한다. `secret` 그룹으로 가릴 부분을 고를 수 있다.

데몬은 같은 인스턴스에 표준 입력 명령을 한 번에 하나씩 보낸다. 전송 직전의 커서 뒤에서 서버가 출력한 줄만 읽는다. 입력을 그대로 반복한 줄은 제외한다. 마지막 출력 뒤 0.4초 동안 새 줄이 없으면 결과를 판정한다. 양식에 `reply_pattern`이 있고 거절·변경 없음·완료 중 어느 조건에도 맞지 않으면 응답을 더 기다린다. 100ms 간격으로 최대 15회 읽고 명령을 다시 보내지 않는다. 백업은 별도의 저장 완료 조건을 확인한다.

채팅 명령 답(디스코드, `D:src/chat/mod.rs`. 데몬은 문구 키·값만 보내고 문장은 릴레이가 만든다, 04 §4.3)은 성공·실패와 짧은 이유만 쓴다. 결과에 따라 적용 확인·변경 없음·전송 뒤 미확인·거절·실패를 구별한다. 콘솔 원문은 싣지 않는다. 모듈·익스텐션의 `message`와 REST 결과 값은 아래 줄에 붙인다. REST 결과는 `/command`의 `output`(01 §`/command`)과 같은 규칙으로 정리하되 칸 이름은 답하는 언어로 단다(`• **이름**: 값`, 표는 `📋 **이름** (수)` 아래 한 줄씩). 모듈은 locales `commands.<이름>.output.<응답 키>`로 결과 칸 이름을 줄 수 있다(예: 팰월드 `metrics`의 `serverfps` → "서버 FPS"). 설정의 `file_key`와 같은 키는 설정 이름을 쓰므로 따로 적지 않는다. 틀린 인자는 데몬 검사 결과의 `rule`(`missing`·`not_number`·`out_of_range`·`not_option`·`not_boolean`·`line_break`·`one_word`·`quote`·`too_many`)과 `params`(`value`·`min`·`max`·`options`)로 응답 언어 문구(릴레이 문구 표 `command.invalid.*`)를 쓴다. `POST /api/instance/:id/command`의 400 본문에도 `rule`·`params`가 실린다. 입력이 없는 명령에 말을 붙이면 400 `invalid_argument`(`too_many`)이고, `boolean` 칸은 `true/false/on/off/yes/no/1/0`만 받는다. 숫자 칸은 NaN·무한대를 받지 않는다. `[status] players`를 선언한 모듈은 채팅 `players`(모듈 별명 포함)가 접속자 조회(`GET /api/instance/:id/players`)다.

`[commands] hook = true`이면 `instance_commands()`가 인스턴스별 명령과 구성요소 상태를 준다. 데몬은 같은 인스턴스의 동시 조회를 합치고 결과를 최대 60초간 재사용한다. 서버 시작·정지, 설정 변경, 모듈 다시 읽기와 `watch_paths`의 변경은 캐시를 무효화한다. 이 경로는 서버 폴더 아래에 둔다. 폴더는 바로 아래 항목의 이름·크기·수정 시각을 본다. `GET /api/instance/:id/commands?refresh=true`로 갱신할 수 있다. 정적 명령을 실행할 때는 이 함수를 호출하지 않는다.

`[[commands.fields.inputs]]`에는 `name`이 필요하다. `label`, `type`, `required`, `placeholder`, `default`, `min`, `max`, `options`, `syntax`, `pattern`은 선택 사항이다. `type`은 `text`·`password`·`number`·`integer`·`select`·`boolean` 중 하나다. `integer`는 부호 있는 64비트 정수만 받는다. `pattern`은 값 전체에 일치해야 한다. 선언하지 않은 키는 `unknown_argument` 규칙으로 거절한다.

`syntax = "word"`는 공백을 포함한 값만, `"quoted"`는 모든 값을 큰따옴표로 감싼다. 내부 큰따옴표는 거절한다. `"rest"`는 마지막 칸에서만 남은 원문을 받는다. 기존 양식은 인용된 자리에 공백을 허용하고 마지막 칸에 남은 말을 모은다.

#### `[[syntax_highlight.rules]]` (`HighlightRuleToml`)
`name`✔, `pattern`✔(regex, `(?P<hl>…)` 선택), `color`✔(시맨틱 토큰), `background`, `bold`=false, `italic`=false, `underline`=false, `priority`=0. `/api/modules`로 GUI에 그대로 전달되고, 데몬은 Python 전용 정규식 문법에 경고만 남긴다.
- 데몬 토큰화(`src/supervisor/highlight.rs`): `GET /api/instance/:id/console?spans=1`이면 줄마다 `spans: [[start, end, token]]`를 붙인다. 오프셋은 `content`의 UTF-16 코드 단위, 오름차순·겹침 없음, 칠할 곳만 들어 있다. 디스크 폴백 줄에도 붙고, 4096바이트를 넘는 줄은 앞부분만 본다.
  - 토큰은 16개로 고정: `error, warn, info, debug, success, string, number, keyword, timestamp, player, command, selector, ip, uuid, path, dim` (`TOKENS`). `warning`→`warn`, `trace`→`debug`, `comment`→`dim`으로 바꾸고, 색 값(`#hex`)이나 모르는 이름의 규칙은 경고를 남기고 뺀다. `bold`·`italic`·`background`·`underline`은 spans에 싣지 않는다(굵기·색은 클라이언트 테마가 토큰별로 정한다). 줄 맨 앞(시작 0) 조각이 `timestamp`이면 사바쨩 웹 콘솔은 줄 앞에 데몬 시각을 붙일 때 그 조각을 빼고 보인다(시각이 두 번 보이지 않게, GUI `utils/consoleLine.ts` `withoutOwnStamp`).
  - 엔진은 Rust `regex`(선형 시간). lookaround(`(?=`, `(?!`, `(?<=`, `(?<!`)는 컴파일되지 않아 그 규칙은 빠진다. 모듈 적합성 검사가 이를 막는다(saba-chan-modules `conformance`).
  - 겹치면 priority가 큰 규칙, 같으면 먼저 선언된 규칙이 이긴다. 모듈 규칙 뒤에 공통 규칙(스택 프레임·`... N more`→dim, `Caused by:`→error, IPv4[:포트]→ip, UUID→uuid, 따옴표 문자열→string, 퍼센트→number)이 남은 칸만 칠한다.
  - 컴파일 결과는 모듈 이름별로 캐시하고, 규칙 지문이 바뀌면(모듈 업데이트) 다시 만든다.

#### `[install]` (`InstallSectionToml` → `ModuleInstallConfig`)
| 키 | 타입 | 기본값 |
|---|---|---|
| `method` | String | `"manual"` (`steamcmd` / `download` / `manual`) |
| `app_id` | u32 | — |
| `anonymous` | bool | `true` |
| `install_subdir` | String | — |
| `platform` | String | — |
| `download_url` | String | — |
| `beta` | String | — |
| `download_size` | u64 | — 받을 파일의 대략적인 크기(바이트). 설치 방식 익스텐션이 진행률을 어림하는 데 쓴다(steamcmd: 설치 폴더가 늘어난 크기 ÷ 이 값). 없으면 익스텐션이 크기를 알 수 있을 때만 진행률을 낸다. saba-core 0.1.14-beta.2 (그 전에는 steamcmd 익스텐션이 앱 ID별 크기 표를 갖고 있었다) |
| `requires_extensions` | Vec<String> | `[]`. 인스턴스 생성·non-managed 시작·`/api/module/:name/install` 때 필수 익스텐션 검증에 사용 (`instance/create.rs`, `supervisor/start.rs`, `managed.rs-`) |

`[install]` 값은 module.toml 한 곳에만 있다(0.1.14-beta.2): 데몬은 인스턴스 `extension_data`에 설치 방식 표시 `install_method_<방식>`과 그 인스턴스만의 값(사용자가 고른 브랜치 `<방식>_beta`)만 적고, 앱 ID 같은 모듈 값은 복사하지 않는다(`ServerInstance::apply_install_extension_data`). 설치 방식 익스텐션은 module.toml `[install]`(`install_for_module`)이나 `server.check_update` hook ctx의 `install`(이 표 그대로)·`branch`에서 읽는다(03 §4). 모듈이 앱 ID를 바꾸면 기존 서버의 업데이트 확인도 따라간다.

zomboid의 `beta_branch` 키와 lifecycle의 `use_beta` 분기는 지워졌다. 받을 브랜치의 기본값은 module.toml `[install].beta` 한 곳에 둔다: 설치·업데이트(`install_for_module`)와 업데이트 확인(hook ctx `branch`: 사용자가 고른 `<방식>_beta`, 없으면 이 값)이 같은 값을 쓴다. 서버마다 브랜치를 고르게 하려면 새 키 없이 `list_versions`·`install_server`를 쓴다(§3.3 `list_versions`): 설치 방식 익스텐션으로 받는 모듈의 버전 목록은 브랜치 목록이고, 고른 값은 데몬이 그 인스턴스의 `<방식>_beta`에 적는다.

#### `[extensions.<익스텐션 id>]`
익스텐션이 읽는 모듈별 설정. 데몬은 내용을 보지 않고 `ModuleMetadata.extensions`에 그대로 넘긴다. 예전 `[docker]` 섹션(`ContainerSectionToml`)은 Docker 익스텐션과 함께 지워졌다.

`[extensions.saba-core]`는 데몬이 읽는 예약 표다(0.1.9). 이 이름은 데몬 몫이라 `saba-core`라는 id의 익스텐션은 설치·인식하지 않는다(`extension::is_valid_extension_id`). 0.1.8 로더도 `[extensions.*]`는 내용을 보지 않으므로 이 키가 있는 모듈을 그대로 로드한다.
이 표는 버전 사이를 잇는 자리라, 이 데몬이 모르는 키(더 새 데몬의 키)가 있어도 모듈을 거부하지 않고 경고만 남긴다(`DAEMON_TABLE_KEYS`). 아는 키의 값이 틀리면 그 항목만 버리고 경고한다.
- `ready_patterns` (Vec<String>, 정규식): 콘솔에 이 중 하나가 찍히면 서버가 준비된 것이다. 데몬이 콘솔을 읽는 시작(managed)에만 쓰인다. 켜지는 중에 들어온 정지는 이 문구가 찍힌 뒤 `stop_command`나 Ctrl+C(`stop_signal`)를 보낸다(§3.4). 정규식이 아니거나 목록이 아니면 그 항목만 버리고 모듈 경고(`warnings`)를 남긴다(로드는 실패하지 않는다).
- `ready_timeout` (u64, 초, 기본 600, 최대 900): 시작 뒤 이 시간 안에 준비 문구가 없으면 `ready_timeout`으로 닫는다. 0이거나 숫자가 아니면 경고를 남기고 기본값을 쓴다. 900보다 크면 경고를 남기고 900을 쓴다(디스코드가 시작을 시킨 채널을 15분 기억한다, 05 §4.4).
- `player_join_patterns`·`player_leave_patterns` (Vec<String>, 정규식): 콘솔 줄이 맞으면 그 플레이어가 들어오거나 나간 것이다. 각 정규식에 이름 그룹 `(?P<name>…)`이 있어야 하고, 없거나 정규식이 아니면 그 항목만 버리고 경고한다.
- `chat_patterns` (Vec<String>, 정규식, 0.1.12): 콘솔 줄이 맞으면 게임 채팅이다(게임 채팅 전달). 각 정규식에 이름 그룹 `(?P<name>…)`과 본문 그룹 `(?P<message>…)`이 둘 다 있어야 하고, 없거나 정규식이 아니면 그 항목만 버리고 경고한다. 접속·퇴장 문구처럼 로그 머리를 줄 처음에 묶어, 채팅 본문에 친 글이 다른 줄로 보이지 않게 쓴다. 0.1.11 데몬은 이 키를 모르는 키 경고로 넘긴다.
- `chat_send` (String, 함수 이름, 0.1.12): 디스코드 → 게임 채팅을 보내는 lifecycle 함수. 데몬이 `POST /api/instance/:id/chat`(액션 `server.chat`)에서 한 줄로 다듬은 `chat_name`·`chat_text`를 config에 얹어 부르고, 함수는 게임 채팅으로 알린 뒤 `{"success": true}`를 돌려준다(마인크래프트 `tellraw`, 테라리아 `say`, 팰월드 REST 공지). 함수 이름 규칙에 맞지 않으면 버리고 경고한다. 없으면 `server.chat`이 그 서버에 보이지 않는다(`actions::module_support`). 0.1.11 데몬은 모르는 키 경고로 넘긴다.
- `progress_patterns` (Vec<String>, 정규식, 0.1.11): 갱신마다 새 줄로 찍는 진행 표시의 모양. 데몬이 saba-runner `--progress`로 넘기고(`RunnerLaunch::progress_patterns`), 러너는 같은 정규식에 맞고 숫자만 다른 줄이 이어지는 동안(한 단계) 첫 줄만 바로 쓰고 마지막 줄은 들고 있다가 다른 줄이 오거나 출력이 0.5초 멈추면 쓴다(`runner/src/main.rs` `Fold`, 숫자는 `digits_blanked`로 지우고 견준다). 그래서 로그·콘솔에 단계마다 두 줄만 남는다(테라리아 월드 생성은 갱신마다 CRLF로 새 줄을 써서 한 실행에 2만 줄이 넘었다, PC 실측). 정규식이 아니면 그 항목만 버리고 경고한다. 0.1.10 데몬은 이 키를 모르는 키 경고로 넘기고 접지 않는다.
- `platforms` (Vec<String>, 0.1.11): 이 모듈이 돌아가는 OS. 값은 `std::env::consts::OS` 이름 `windows`·`linux`·`macos`(대소문자 무시, `module_support::PLATFORMS`)이고 모르는 이름은 그 항목만 버리고 경고한다. 목록이 아니거나 아는 이름이 하나도 남지 않으면(0.1.12부터) 경고하고 선언하지 않은 것으로 본다. 선언하지 않은 모듈은 어느 OS에서도 막지 않는다(`unsupported_on`). 선언한 OS가 아닌 데몬은 서버 만들기(`POST /api/instances` 409)와 시작(`unmet_dependencies_response`)을 `module_platform_unsupported` `{module, platforms, os}`로 거절하고(`platform_unsupported_body`), 모듈 목록에 `platforms`와 `platform_supported`를 싣는다. GUI 새 서버 만들기는 그 모듈 카드를 막고 "이 OS 미지원"을, CLI `module list`는 버전 옆에 같은 표시를 보인다. 0.1.10 데몬은 이 키를 모르는 키로 경고만 하고 무시하므로 버전 조건을 올리지 않아도 된다. 공식 모듈은 리눅스를 확인한 뒤 적는다
- `architectures` (Vec<String>, 0.1.12): 이 모듈이 돌아가는 CPU. 값은 `std::env::consts::ARCH` 이름 `x86_64`·`aarch64`(대소문자 무시, `module_support::ARCHITECTURES`)이고 `amd64`·`x64`·`arm64`는 바꿔 읽는다(`ARCH_ALIASES`). 나머지 읽는 규칙은 `platforms`와 같다(`read_name_list`). 이름 목록과 판정은 데몬과 설치기가 함께 쓰는 `updater/src/module_support.rs` 하나에 있다. 선언하지 않은 모듈은 어느 CPU에서도 막지 않는다. OS가 맞고 CPU가 다르면 서버 만들기(409)와 시작을 `module_arch_unsupported` `{module, architectures, arch}`로 거절한다(`host_unsupported_body`. OS가 다르면 `module_platform_unsupported`가 먼저다). 모듈 목록은 `architectures`를 싣고, `platform_supported`는 OS와 CPU가 모두 맞을 때만 참이며 거짓이면 `unsupported_reason`(`os`·`arch`)을 함께 싣는다(`unsupported_on`). CLI `module list`는 이유에 따라 "이 OS 미지원"·"이 CPU 미지원"을 보이고, GUI용 문구 키는 `add_server_modal.platform_unsupported`·`arch_unsupported`(`_detail`)다. 에뮬레이션(x86 서버를 ARM에서 돌리기)은 하지 않는다. 0.1.11 데몬은 이 키를 모르는 키로 경고만 하고 무시한다(CPU 검사 없이 OS 검사만 한다)
- `version_pattern`은 관리형 서버 시작 로그에서 `version` 그룹을 한 번 읽는다. 같은 프로세스와 기존 기록을 확인한 뒤 `server_version`을 갱신한다. 게임에 버전 확인 명령을 보내지 않는다.

시작 한 번(자동 재시작 포함)마다 `instance.ready {instanceId, instance, ok, code?}` 이벤트가 한 번 나온다(`supervisor/ready.rs`, 01 §`GET /api/events`). 패턴이 없거나 콘솔을 읽지 않는 시작은 시작이 성공한 때 바로 `ok:true`다. 준비되기 전에 끝나면 `ok:false`와 `code`: `start_failed`, `stopped_while_starting`, `ready_timeout`. 데몬이 띄운 프로세스가 준비 문구 전에 끝나 이미 치워졌으면 `start_failed`다. 감독자가 시작을 시도하지 않은 요청(사전 점검에 막힘, 다른 작업 중, 이미 켜짐, 시작 중)에는 알림이 없다. relay로도 올린다(01 §relay 이벤트).

관리형 서버는 콘솔의 접속·퇴장 패턴을 읽어 `instance.player {instanceId, instance, player, change}` 이벤트를 낸다. `change`는 `join` 또는 `leave`다. 이름은 제어 문자를 빼고 64자로 제한한다. 두 패턴을 모두 선언했으면 같은 프로세스의 접속자를 ID 또는 이름으로 추적한다. 새 프로세스는 0명에서 시작한다. 실행 중인 서버에 다시 연결하면 §1.2의 `[status]` 경로로 기준 명단을 한 번 얻는다. 확인할 때까지 빈 서버 자동 정지를 보류한다. 수동 명단 조회로도 기준을 복구할 수 있다. 새 입장을 확인하면 자동 정지 대기 시간을 초기화한다. 전체 명단을 받기 전에도 새로 입장한 사람의 ID로 접속 제한을 적용한다. 이전 로그의 ID는 쓰지 않는다. 기준 명단을 복구하면 새로 확인한 사람의 이름으로 `instance.players_present`를 보낸다.

게임 채팅 문구(`chat_patterns`)가 있으면 같은 콘솔 감시에서 접속·퇴장 문구에 맞지 않는 줄을 채팅 문구로 본다(`player_events.rs` `parse_chat`, 시스템 줄은 보지 않는다). 인스턴스 설정 `game_chat`(`off` 기본·`all`·`keyword`, 01 §`PATCH /api/instance/:id`)대로 보낼 채팅을 고르고(`game_chat.rs` `GameChat::pick`, 설정은 줄마다 읽어 켜 둔 서버도 바로 따른다), 데몬이 디스코드에 보낼 한 줄 `\[서버 이름\] **이름**: 본문`을 만들어 `instance.chat {instanceId, instance, text}`를 낸다(`compose`). 이름·서버 이름은 64자, 본문은 300자에서 자르고 제어 문자를 빼며, 디스코드 서식·멘션 문자(`\ * _ ~ ` | > < # - [ ] ( ) @ :`)는 백슬래시로 이스케이프한다. `keyword`는 본문 첫머리에 감지 단어(`game_chat_keyword`)가 있을 때만 단어를 떼고 보낸다(영문 대소문자 무시, 단어가 글자·숫자로 끝나면 바로 뒤가 공백이거나 끝이어야 한다). 뗀 뒤 본문이 비면 보내지 않는다. relay로 올린다(01 §relay 이벤트). non-managed 시작에는 없다. 채팅 연동(`/채팅연동`, 01 §`POST /api/instance/:id/chat-link/:guild`)을 켠 서버는 `game_chat`과 상관없이 채팅 전체 한 줄을 `linkText`로, 받을 채널을 `links`로 같은 이벤트에 싣는다(`chat_link::chat_event`, `game_chat`이 고른 줄이 없으면 `text`는 없다). 연동은 접속·퇴장 문구로 접속자를 세는 서버에서만 켜지고, 센 접속자가 0명이 되면 꺼진다. 디스코드에서 게임으로 보내는 역방향은 `chat_send`다. 데몬이 보낸 본문이 콘솔 채팅으로 되돌아오면(모듈 호출 중 또는 전송 성공 후 30초 안, 채팅 본문이 `이름: 본문`과 똑같거나, 쓴 사람이 보낸 이름이고 본문이 같은 줄 하나. 일부만 같거나 다른 사람이 같은 말을 한 채팅은 거르지 않는다) 디스코드로 다시 보내지 않는다(`game_chat::is_echo`).

#### `[credential_map]` (없어짐)
0.1.14-beta.2에서 지웠다. REST 비밀번호가 든 설정은 `[protocols.rest] password_setting`이 가리키고, 모듈은 게임 설정 파일의 비밀번호를 `get_launch_command`의 `rest_credentials.rest_password`로 돌려준다(§2.2). 옛 module.toml에 남아 있으면 모르는 키 경고로 넘긴다.

#### `[remote_access]` (`RemoteAccessSection`, saba-core 0.1.14-beta.2)
사바쨩이 정하는 원격 접속(RCON·REST) 값. 키는 게임 설정 파일의 키이고 값은 파일에 쓰는 문자열이다. 데몬은 모양만 검사하고 읽지 않는다: 공용 도우미 `remote_access_values`·`enforce_remote_access`(§2.5)가 설정 저장(`configure`)·첫 설치·실행 전에 같은 값을 쓴다. 같은 값을 코드 여러 곳에 적지 않으려는 것이다.

| 키 | 타입 | 뜻 |
|---|---|---|
| `forced` | Table<String,String> | 늘 이 값으로 둔다 |
| `rcon.port`, `rcon.password` | String | `[remote_access.rcon]`(선택). 데몬이 준 RCON 포트·비밀번호(config `rcon_port`·`rcon_password`, 위 RCON 정책)를 쓰는 파일 키. 표를 적으면 둘 다 필수 |
| `rcon.on` | Table<String,String> | 관리형 시작을 끈 서버가 데몬의 RCON 접속 정보를 받았을 때(`rcon_access`) 함께 쓰는 값 |
| `rcon.off` | Table<String,String> | 그 밖의 경우(관리형 시작, 데몬이 접속 정보를 주지 않음)에 쓰는 값 |

```toml
[remote_access]
forced = { RESTAPIEnabled = "True", RCONEnabled = "False" }   # palworld

[remote_access.rcon]                                               # minecraft
port = "rcon.port"
password = "rcon.password"
on = { enable-rcon = "true", broadcast-rcon-to-ops = "false" }
off = { enable-rcon = "false" }
```

#### `[aliases]`
`module_aliases: Vec<String>`, `[aliases.commands.<cmd>] = { aliases = [...], description = "..." }`. 여기에는 언어가 없는 낱말(`pz`·`mc` 같은 약어)만 둔다. 이 낱말은 어느 언어에서나 맞춘다.
언어마다의 별명은 모듈 locales `<lang>.json`의 `aliases`에 둔다: `{"module": [낱말], "commands": {"<명령>": [낱말]}}`. 명령 이름은 내장(`start`·`stop`·`status`), 접속자 조회(`players`, `[status] players`를 선언한 모듈만), 채팅에서 부를 수 있는 `[[commands.fields]]`(`remote = false`가 아닌 것)의 이름이다. 별명이 없는 언어는 키를 두지 않아도 된다(conformance `alias_problems`). 게임명은 module.toml `display_name`과 그 언어 locales의 `module.display_name`이다.
채팅(디스코드)은 답하는 언어(디스코드는 길드 봇 언어, 없으면 앱 언어)의 별명·게임명만 맞춘다(`ModuleView::in_language`, `chat::api::locale_aliases`). 모듈 이름·명령 이름·서버 이름은 언어와 상관없이 늘 맞춘다. 게임명·별명으로 서버를 부르는 것은 그 게임의 서버가 하나일 때만이다(01 §4 `serverWords`). `GET /api/modules`의 `module_aliases`·`command_aliases`는 module.toml 낱말에 앱 언어의 locales 별명을 더한 값이다(GUI·CLI가 쓴다).
명령 목록과 실행은 모듈의 공통 별명과 요청 언어의 별명을 합친다. 정식 이름이 우선이다. 여러 단어의 별명은 가장 길게 맞는 것을 고른다. 같은 별명이 여러 명령을 가리키면 목록에서 빼고 양식 실행 시 `ambiguous_command`로 거절한다. `players` 번역은 해당 정식 이름이 없으면 `[status] players_command`에 연결한다.

#### `[errors]`
오류 코드 → 사용자 문구. 메타데이터 `errors`에 실리고, `POST /api/instance/:id/command`가 실패 응답에 `error_message`로 붙인다 (`D:src/ipc/handlers/command.rs`). 문구는 GUI 언어의 모듈 locales `errors.<code>`가 있으면 그것을, 없으면 module.toml 값을 쓴다 (`module_errors`). 모듈 함수가 `error_code` 없이 `{success:false, message}`로 실패하면 `[errors]` 문구 대신 그 `message`를 `error_message`로 붙인다(`command_reply`): 상태로 정한 대체 코드 `internal_server_error`의 문구가 모듈이 알려 준 사유를 덮지 않게 한다.

#### `[[presets]]` (`ModulePreset`)
서버를 만들 때 고르는 추천 설정 묶음(예: "친구용 소규모", "하드코어"). `id`(소문자·숫자·`-`·`_`, 모듈 안에서 겹치지 않음), `label?`, `description?`, `[presets.settings]`(`[[settings.fields]]` 이름 → 값). 값은 그 설정의 규칙(형식·범위·select 선택지)을 따라야 하고, `password`·`file`·`path` 형식 설정은 넣지 못한다. 어기면 스키마 v1 모듈은 로드에 실패한다. 표시 문구는 모듈 locales의 `presets.<id>.label`·`description`이 덮는다. `GET /api/modules`의 각 모듈 `presets`, heartbeat `modules[].presets`(`{id, label}`만)에 실리고, `POST /api/instances`의 `preset`으로 고른다(01 §`POST /api/instances`). CLI는 `server add --preset <id>`(주지 않으면 새 서버일 때 묻는다), `module info`가 id를 보여 준다.

#### `[[queries]]` (`QueryToml` → `ModuleQuery`)
읽기 전용 조회(예: 접속자 목록). 액션 `server.query:<name>`(`kind=query`, risk `safe`, 모든 표면)이 되어 GUI·CLI·디스코드·챗봇 도구로 쓰인다(01 §액션 카탈로그). 키: `name`(소문자·숫자·`-`·`_`, 모듈 안에서 겹치지 않음), `label?`, `description?`, `function`(lifecycle.py `FUNCTIONS`의 함수 이름, Python 식별자), `inputs`(`[[commands.fields]]`의 입력과 같은 모양: `name`·`type`·`required`·`label`·`placeholder`·`default`·`min`·`max`·`options`), `private`(기본 false. 진단·관리용처럼 부른 사람만 보면 되는 결과면 true. 길드 설정 `privateQueries`가 켜지면 디스코드 답을 부른 사람에게만 보인다, 05 §4.4 (e)). 로드 때 검사: 이름 형식·중복, `function`이 식별자인지, 데몬이 정해진 뜻으로 부르며 상태를 바꾸는 함수(`start`·`stop`·`command`·`configure`·`get_launch_command`·`import_settings`·`install_server`·`reset_properties`·`reset_server`·`accept_agreements`·`functions`)가 아닌지, 입력 이름 형식·중복, 입력 `type`이 `text`(기본)·`number`·`select`인지, `select`에 `options`가 있는지, `min ≤ max`. 어기면 스키마 v1 모듈은 로드에 실패하고, `schema_version`이 없는 모듈은 경고만 남기되 `[[queries]]`를 모두 끈다. 표시 문구는 모듈 locales의 `queries.<name>.label`·`description`이 덮는다(없으면 `label`·`description`, 그것도 없으면 `name`). `GET /api/modules`의 각 모듈 `queries`에 실린다.

```toml
[[queries]]
name = "players"
label = "접속자 목록"
description = "지금 접속한 플레이어"
function = "list_players"
inputs = [{ name = "limit", type = "number", min = 1, max = 100 }]
```

#### `[[agreements]]` (`ModuleAgreement`)
서버를 켜기 전에 별도 확인을 요구하는 약관만 선언한다. `id`는 소문자·숫자·`-`·`_`로 구성하며 모듈 안에서 고유해야 한다. `url`은 원문을 가리키는 HTTPS 주소다. 이름은 모듈 locales의 `agreements.<id>`를 쓰고, 없으면 id를 표시한다. 데몬은 모듈의 선언만 확인한다.

```toml
[[agreements]]
id = "test_terms"
url = "https://example.org/terms"
```

- 동의는 인스턴스 레코드 `accepted_agreements`(`{id: 동의 시각 RFC3339}`)에 남는다. 만들 때 `POST /api/instances`의 `accept_agreements:[id]`, 만든 뒤 `POST /api/instance/:id/agreements {accept:[id]}`로 받는다. 원격(디스코드·챗봇·원격 MCP)에서 온 동의는 403 `agreement_local_only`(사람이 직접 원문을 보고 동의해야 하는 법적 동의).
- 동의하지 않은 약관이 남아 있으면 시작 전 점검에서 409 `agreement_required`와 `agreements:[{id, label, url, accepted, accepted_at}]`를 반환한다. 데몬은 파일 내용으로 사용자의 동의를 추정하지 않는다.
- 약관을 선언한 모듈은 설치·재설치·업데이트 때 `accepted_agreements:[id]`를 받는다. 동의 API의 요청을 처리할 때 데몬은 모듈의 `accept_agreements`를 호출한다.
- 공식 Minecraft 모듈 0.1.17부터 `[[agreements]]`와 `accept_agreements` 훅을 사용하지 않는다. `validate`는 `success`, `issues`, `java_info`를 반환하며, 이전의 `eula_accepted` 필드와 `EULA_NOT_ACCEPTED` 진단은 제거했다. 설치하거나 실제 시작 명령을 만들 때 `ensure_eula`가 서버 폴더의 [Minecraft EULA](https://aka.ms/MinecraftEULA) 설정 파일에 `eula=true`를 쓴다. 이미 설정돼 있으면 파일을 다시 쓰지 않는다. 설정을 쓰지 못하면 오류를 반환한다. 진단과 명령 미리보기는 파일을 변경하지 않는다. 데몬은 이 처리로 개인 동의 시각을 기록하지 않는다.

#### `[[lists]]` (`ModuleList`)
게임이 지키는 플레이어 이름 명단(화이트리스트·관리자·밴 등)을 목록 화면으로 보이는 선언. 선언한 모듈의 서버에만 GUI "플레이어" 탭이 생긴다(`GET /api/modules`의 `lists`). 데몬은 게임 이름을 보지 않는다.

| 키 | 필수 | 뜻 |
|---|---|---|
| `id` | ✔ | 소문자·숫자·`-`·`_`, 모듈 안에서 겹치지 않음. 이름은 모듈 locales `lists.<id>`(없으면 id) |
| `add` | ✔ | 이름을 넣는 `[[commands.fields]]` 이름. 첫 입력이 플레이어 이름이고, 나머지 입력(예: 이유)은 화면이 옆 칸으로 보인다 |
| `remove` | ✔ | 이름을 빼는 `[[commands.fields]]` 이름 (첫 입력이 플레이어 이름) |
| `setting` | – | 이 명단을 쓸지 정하는 boolean `[[settings.fields]]` 이름(예: 화이트리스트 사용). 화면이 스위치로 보이고 설정 PATCH로 저장한다 |
| `danger` | – | 넣으면 그 사람을 막는 명단(밴). 넣기 단추가 위험 색이고 단추 글이 목록 이름이다 |

```toml
[[lists]]
id = "whitelist"
add = "whitelist-add"
remove = "whitelist-remove"
setting = "white_list"
```

- 지금 명단은 lifecycle `read_lists`(§2.3, 선택 함수)가 읽어 준다. 데몬은 `GET /api/instance/:id/lists`(01)로 선언·이름·명단을 한 번에 돌려준다.
- 넣기·빼기는 새 계약이 없다: `add`·`remove`가 가리키는 명령을 `POST /api/instance/:id/command`로 그대로 보낸다. 그래서 명령을 받을 수 있을 때(보통 켜진 서버)만 고칠 수 있다.
- 검사(`player_list_problems`): id 형식·중복, `add`·`remove`가 없는 명령이거나 입력이 없음, `setting`이 boolean 설정이 아님 → 스키마를 밝힌 모듈은 로드 오류, 스키마 이전 모듈은 경고를 남기고 목록을 켜지 않는다.

#### `[permissions]` (`ModulePermissions`)
모듈 Python 코드가 쓰는 위험한 능력의 선언. 모두 bool, 기본 false. 선언은 실행을 막거나 풀지 않는다: 격리(§2.1)는 신뢰 표시로만 정해진다. 검사기가 코드에서 찾은 능력 중 선언하지 않은 것을 알린다.

| 키 | 뜻 |
|---|---|
| `network` | 네트워크 접속(socket, urllib, requests 등). 데몬 API 호출(`daemon_rcon`)은 들지 않는다 |
| `spawn_process` | 다른 프로그램 실행·프로세스 신호(subprocess, os.system, os.kill 등) |
| `native_code` | 네이티브 코드(ctypes, cffi, winreg) |
| `dynamic_code` | 실행 중에 만든 코드 실행(eval, exec, compile, 동적 `__import__`, pickle, importlib) |
| `env_secrets` | 환경 변수 전체 읽기(`dict(os.environ)` 등) |
| `fs_outside_instance` | 서버 작업 폴더 밖 파일 쓰기(정적 검사로 찾지 못한다: 선언만) |

- 검사: `GET /api/module/:name/audit` → `{success, declared, findings, undeclared}`(실패 500 `audit_failed`), CLI 도구 `saba-core module audit <모듈 폴더>...`. 검사기는 데몬이 modules 폴더에 쓰는 `saba_audit.py`(`module_audit::SCRIPT`)다. 모르는 권한 이름은 `declares`가 None을 돌려 선언 없음으로 세지 않는다.
- 새 권한은 `ModulePermissions`, `PERMISSIONS`, `saba_audit.py` 표에 한 줄씩 더한다.

```toml
[permissions]
network = true
spawn_process = true
```

#### `[status]` (`StatusSection`)
켜진 서버의 상태를 더 알려 주는 함수(Q-5). `players`는 접속자 수를 돌려주는 lifecycle 함수 이름(`[[queries]]`의 `function`과 같은 검사: Python 식별자, 상태를 바꾸는 함수가 아님. 어기면 스키마 v1은 로드 실패, 스키마 이전 모듈은 경고만 남기고 부르지 않는다). 데몬은 켜진(트래커에 PID가 있는) 서버마다 1분에 한 번, 10초 제한으로 부르고 마지막 값을 기억한다(`supervisor/players.rs`). 실패하거나 서버가 꺼지면 값을 지운다. 값은 `GET /api/servers`의 `players`와 relay 하트비트 `servers[].players`(05 §4)로 나간다. 같은 프로세스에서 5분 넘게 계속 실패하면(시간 초과 포함) 마지막 실패 `message`가 `GET /api/servers`의 `unresponsive`로 나가고 GUI에 응답 없음 경고로 보인다(01 §ServerInfo). 수를 알 수 없는 설정이면 실패 대신 `{"success": true}`를 돌려줘야 경고가 뜨지 않는다. `[protocols] supported`에 `rest`가 있는 모듈은 함수 결과 대신 REST 포트(`[protocols.rest]`가 가리키는 설정 값, 없으면 그 설정의 기본값)에 3초 안에 TCP로 붙는지로 응답 없음을 정한다(이유 문구는 화면 언어의 daemon.json `server.rest_port_closed`, `players::reason_text`). 붙기만 하고 아무것도 보내지 않는다(요청을 보내면 팰월드가 로그에 `REST accessed endpoint` 줄을 1분마다 남긴다). 1분 갱신은 콘솔·RCON 명령이나 REST 요청을 보내지 않는다(0.1.12, 사용자 지정): 모듈은 `players_detail`이 없을 때 그런 경로를 쓰지 말고 아는 값(`max` 등)만 돌려준다. 명단 조회는 아래 두 방식 중 하나를 쓴다.

- `players_command`가 있으면 명단 요청, 재연결 시 명단 복구, 정지 직전의 빈 명단 확인 때 데몬이 그 이름의 콘솔 명령을 한 번 보낸다. 명령은 필수 입력이나 비밀값을 받지 않고 결과가 이름 한 단어여야 한다. `reply_pattern`이 한 번만 맞아야 한다. `online` 또는 `count`로 인원을 읽는다. `empty`는 0명, `summary`는 첫 숫자, `capacity`는 정원이다. `player_name_pattern`의 `name` 그룹은 `names` 그룹 안에서 찾는다. `names`가 없으면 답 전체에서 찾는다.
- `players_command`가 없으면 명단을 요청하거나 정지 직전에 빈 명단을 확인할 때 `players_detail: true`를 보낸다. 기준 명단 복구와 정지 직전 확인에는 `players_identity: true`도 보낸다. 모듈은 `online`, 선택 항목 `max`, `players: [{name, id?}]`를 반환한다.
- 복구한 명단에 없는 식별자로 퇴장이 기록되면 인원을 확정하지 않는다. 사용자가 명단을 조회해 다시 확인할 수 있다.
- 이름 수와 인원이 다르면 인원을 유지한다. 명단이 비었다는 이유로 0명으로 처리하지 않는다.

```toml
[status]
players = "player_count"
```

#### `[[diagnose]]` (`DiagnoseRule`, saba-core 0.1.11)
콘솔 줄에서 알려진 문제를 찾는 규칙. 키: `code`(모듈 안에서 겹치지 않음), `severity`(`critical`·`error`·`warning`·`info`, 없으면 `error`), `patterns`(Python 정규식 목록, 대소문자 무시, 비면 안 됨). 어기면 로드 오류다. 데몬은 검사만 하고, 모듈 `diagnose_log()`가 공용 도우미 `load_diagnose_rules`·`diagnose_lines`(§2.5)로 데몬이 준 `log_lines`에 맞춘다(0.1.14-beta.2부터는 이 절차 전체가 공용 `diagnose_log(config, module_dir, i18n)` 하나다: `log_lines`가 없으면 `[launch] diagnose_files`를 읽는다). 규칙마다 처음 맞는 줄 하나가 `{code, severity, matched_line, message, solution}`이 되고, 문구는 모듈 locales의 `errors.detect.<소문자 code>`·`errors.solutions.<소문자 code>`다(모듈이 다른 키 모양을 넘길 수 있다).

```toml
[[diagnose]]
code = "PORT_IN_USE"
severity = "critical"
patterns = ["FAILED TO BIND TO PORT", "Address already in use"]
```

#### `[runtime]` (`plugin::Runtime`, saba-core 0.1.14-0)
실행 방식. 키는 `persistent`(불, 없으면 `false`) 하나다. `true`면 데몬이 호출마다 Python을 띄우지 않고 오래 사는 작업자 하나로 부른다(§2.1 끝). 격리해서 돌리는 구성요소(확인되지 않았거나 고친 것)는 선언해도 단발로 돈다. 함수·config·답은 그대로이고, 진입점이 공용 `run_lifecycle`이어야 한다. 모듈 로더는 이 키를 읽지 않고 실행기가 호출 때 module.toml에서 읽는다. 익스텐션 manifest의 `runtime`도 같은 표다(03 §1.1).

```toml
[runtime]
persistent = true
```

#### `[patterns]` (이름 붙인 정규식 조각, saba-core 0.1.14-beta.2)
여러 정규식이 같이 쓰는 머리(로그 머리, 플레이어 이름 규칙)를 이름 하나에 둔다(`ModuleToml.patterns`, `module_loader/raw.rs` `resolve_pattern_fragments`·`expand_pattern_refs`). 값은 정규식 조각이고, 데몬이 읽는 정규식 키에서 `{이름}`으로 쓰면 로드할 때 `(?:조각)`으로 바뀐다. 클라이언트·러너·API(`GET /api/modules`)는 바뀐 정규식만 본다.
- 바뀌는 키: `[module] log_pattern`, `[launch] line_start`, `[detection] graceful_exit_patterns`, `[backup] save_done_pattern`, `[[settings.fields]] pattern`, `[status] player_name_pattern`, `[commands]`의 `failure_patterns`·`unchanged_patterns`·`redact_patterns`, `[[commands.fields]] reply_pattern`, `[[syntax_highlight.rules]] pattern`, `[extensions.saba-core]`의 `version_pattern`·`ready_patterns`·`player_join_patterns`·`player_leave_patterns`·`chat_patterns`·`progress_patterns`. 정규식이 아닌 키(`[backup] paths`·`data_roots`의 `{설정 이름}` 등)는 바꾸지 않는다. `[[diagnose]] patterns`는 모듈 Python(`load_diagnose_rules`)이 module.toml에서 직접 읽으므로 바꾸지 않는다.
- 참조 규칙: `{이름}`은 `[patterns]`에 선언한 이름일 때만 바뀐다. 이름은 글자·숫자·`_`이고 숫자로 시작하지 않으므로 반복 횟수 `{2}`·`{1,16}`은 그대로이고, 선언하지 않은 이름도 쓴 그대로 남는다. 선언한 이름을 글자로 쓰려면 `\{이름}`처럼 여는 괄호를 막는다.
- 조각은 다른 조각을 참조할 수 있다. 자기 자신을 (다른 조각을 거쳐서라도) 참조하는 조각, 이름이 틀린 조각, 풀어서 `(?:…)`로 감싸도 정규식이 아닌 조각은 스키마 오류(`module_schema_invalid`의 `problems`: `patterns.<이름> refers to itself (a -> b -> a)` 등)이고, 스키마 이전 모듈은 경고만 남기고 그 조각을 쓰지 않는다(참조가 글자 그대로 남는다).
- 한 모듈에서 조각을 풀어 넣는 글자는 조각끼리와 정규식 키를 합쳐 1 MiB까지다(`PATTERN_EXPANSION_LIMIT`). 넘기는 조각과 키는 위 오류처럼 다룬다(`patterns.<이름>: [patterns] expand to more than … bytes in this module`). 스키마 이전 모듈에서 넘긴 키는 쓴 그대로 남고, `[extensions.saba-core]` 목록의 그 항목은 버린다.
- 이 키를 모르는 데몬은 `[patterns]`를 모르는 키 경고로 넘기고 `{이름}`을 글자 그대로 읽어 준비 문구 같은 것을 찾지 못한다. 그래서 `[patterns]`를 쓰는 모듈은 `[module.dependencies] saba-core`로 이 기능이 실린 버전 이상을 요구한다.

```toml
[patterns]
log_head = '^\[\d{2}:\d{2}:\d{2}(?:\] \[[^\]]*/| )INFO\](?: \[[^\]]*\])?: '
player_name = '[A-Za-z0-9_]{1,16}'

[extensions.saba-core]
player_join_patterns = ['{log_head}(?P<name>{player_name}) joined the game\s*$']
```
---

## 2. lifecycle.py 프로토콜

### 2.1 실행 방식 (`D:src/plugin/mod.rs`)

- **명령줄**: `<python_exe> <module_path>/lifecycle.py <function_name>`
  - Python 실행파일은 `python_env::get_python_path()`가 정한다(데몬이 관리하는 venv).
  - cwd는 진입 파일이 든 구성요소 폴더다. 이름에 TOKEN·SECRET·PASSWORD 등이 든 환경 변수는 물려주지 않고(`SECRET_ENV_MARKERS`), `PYTHONPYCACHEPREFIX`는 `<data_dir>/pycache`다.
- **stdin**: config 전체를 JSON 한 덩어리로 쓰고 바로 닫는다(`shutdown`).
- **stdout**: 최대 4 MiB를 모아 JSON으로 파싱한다. 전체가 JSON이 아니면 **마지막 비어 있지 않은 줄**을 JSON으로 본다(`parse_plugin_output`). JSON을 읽지 못하면 `module_bad_output`, 상한을 넘으면 `module_output_too_large`다.
- **stderr**: 줄 단위로 스트리밍된다.
  - `PROGRESS:{json}` 형식의 줄은 `ExtensionProgress {percent, message, step, total, label}`로 파싱해 콜백에 넘긴다. 설치 진행률 표시에 쓰인다.
  - `LOOPBACK:` 줄은 중계로 처리한다. 나머지는 계속 읽어 비우고 마지막 200줄, 합계 64 KiB를 보존한다. 앞의 줄은 `debug` 로그로만 남는다.
- **종료 코드**: 0이 아니면 stdout의 JSON과 관계없이 `module_crashed`다. 공용 `run_lifecycle`은 모르는 함수·예외·직렬화 실패도 JSON으로 답하고 종료 코드 0을 지킨다.
- **타임아웃**: 기본 `DEFAULT_PLUGIN_TIMEOUT_SECS = 120`이다. 기한은 자리 대기, 내부 `functions` 조회, Python 환경 준비, 실행과 출력 수집 전체를 포함한다. 기한·출력 상한에 걸리면 프로세스 트리를 끝내고 읽기 작업을 멈춘다. 동시 실행 자리와 단계별 오류는 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)을 따른다.
  - `install_server`는 어디서 부르든(프로비저닝, 업데이트, `POST /api/module/:name/install` → `Supervisor::install_server`) 1800초(`plugin::INSTALL_TIMEOUT_SECS`)를 쓴다.
  - 프로비저닝 설치는 끝날 때까지 인스턴스 작업 잠금(`InstanceLock`)을 쥔다: 그동안 시작·업데이트·삭제·복원은 `instance_busy`다.
- **확인되지 않은 구성요소**: 신뢰 표시가 `verified`가 아닌 모듈·익스텐션의 Python은 격리를 요구한다(`D:src/sandbox/`). Windows는 AppContainer를, 리눅스는 bubblewrap을 쓴다(아래). `bwrap`이 없거나 쓸 수 없는 리눅스(사용자 네임스페이스를 막은 시스템)와 macOS는 격리가 없으므로 기본으로 실행하지 않는다. 이때 응답은 `{success:false, action_required:"sandbox_unavailable", error_code:"isolation_unsupported", component, message}`다. 백신 검사는 하지 않으며 예전 `scan-verdicts.json`도 읽지 않는다. 신뢰 키는 모듈 `module-<폴더 이름>`, 익스텐션 `ext-<manifest id>`다.
  - 비격리 동의는 기존 `POST /api/sandbox/unisolated/:component`와 `config.json`의 `sandbox.unisolated`를 쓴다. 이 PC의 현재 파일 지문(상대 경로와 sha256)에만 유효하다. `__pycache__` 안의 실행 코드도 예외가 아니므로 모든 실파일을 포함한다. 그 폴더가 있던 옛 동의는 다시 받아야 할 수 있다. 데몬의 정상 Python 캐시는 구성요소 밖에 둔다. 파일이 바뀌면 다시 동의해야 한다. GUI·CLI는 기존 동의 안내와 `sandbox.isolation_unsupported.message`를 쓴다. 게임 서버 프로세스의 격리 정책은 바꾸지 않는다.
  - Python을 그 구성요소만 쓰는 AppContainer `saba-chan.untrusted.<키 sha256 앞 16자>`(능력 `internetClient`만. 루프백 예외를 주지 않으므로 같은 PC의 데몬 API·로컬 프록시에는 닿지 못한다) 안에서 Job Object에 넣어 띄운다(`sandbox/appcontainer.rs`).
    - 안에서는 포트를 열 수 없고 LAN·루프백(데몬 API, 로컬 게임 서버 REST)에 닿지 않는다.
    - 폴더 권한: 읽기는 venv와 그 기반 Python, 그 구성요소 폴더, `python-shared`, `extensions_dir`, `python-guard`, 그리고 데몬이 아는 Java 런타임 설치 폴더(`sandbox::runtime_homes`: 데몬 환경의 `JAVA_HOME`, 데몬 PATH의 모든 `java`, 알려진 설치 위치의 JDK·JRE(`SABA_JAVA_RUNTIMES`와 같은 목록). 링크를 따라간 실제 실행 파일이 `<폴더>/bin/java(w)`이고 그 폴더에 `release` 파일이 있을 때만. 모듈은 `java -version`으로 런타임을 확인하는데 AppContainer는 Program Files 밖 폴더를 읽지 못한다). 이 런타임 폴더는 권한을 주지 못하면(관리자가 설치한 폴더 등) 경고만 하고 빼고 띄운다. 모든 구성요소가 함께 읽는 이 폴더들(venv와 기반 Python, `python-shared`, `extensions_dir`과 그 부모의 목록, `python-guard`, Java 런타임)은 프로필 SID가 아니라 ALL APPLICATION PACKAGES(`S-1-15-2-1`)에 한 번만 준다(`Grants::shared`). 프로필마다 주면 그 폴더 DACL에 구성요소 수만큼 ACE가 쌓여 64KB 한도에 닿고, 그 뒤로는 모든 격리 실행이 `build ACL … os error 87`로 멈춘다. 함께 쓰는 권한이라 런타임 기록(`sandbox-grants.json`)에는 남기지 않고 거두지도 않는다. 사용자가 런타임 경로 설정(모듈이 `runtime`으로 선언한 설정, 예: minecraft `java_path`)에 정한 값(인스턴스 `user_settings`에 있는 것, 아래)은 설정을 저장할 때 같은 판정으로 그 구성요소 프로필에 읽기를 준다(`sandbox::open_user_runtime`. 실행 때 받는 config의 값은 모듈 기본값과 구별할 수 없어 쓰지 않는다). 그 경로는 파일 시스템에 묻기 전에 로컬 드라이브의 절대 경로이고 `..`가 없는지 본다(UNC·장치 경로는 거부, `\\?\C:\` 같은 로컬 드라이브 경로는 받는다, `sandbox::plain_local_path`). 읽기/쓰기는 `<data_dir>/pycache-sandbox/<꼬리표>`, `<data_dir>/sandbox-temp/<꼬리표>`(꼬리표는 프로필 이름과 같은 16자), 그리고 모듈이면 config의 `instance_dir`·`working_dir`·`install_dir`와 `instance_data_dirs`(`instance_dir` 자체의 쓰기는 가져오기의 `import_settings` 호출(데몬이 `migration_import: true`를 싣는다)에만 준다. 다른 호출은 인스턴스 폴더를 읽기만 하고 그 안의 서버 폴더·데이터 폴더에 쓴다, `sandbox::field_access`. 이 폴더 키들은 데몬만 정하고 모듈 설정의 같은 키는 config에 싣지 않는다. `import_settings`로 아무 경로나 넣을 수 있어서다. `instance_data_dirs`는 데몬이 인스턴스를 가리키는 호출(처음 설치하는 `install_server` 포함)마다 모듈 설정 값 중 그 인스턴스 폴더 안을 가리키는 경로를 인스턴스 폴더 바로 아래 항목 단위로 모은 목록이다(`Supervisor::insert_instance_fields`): 좀보이드 `cache_dir`처럼 서버 폴더 옆에 둔 모듈 데이터를 쓸 수 있게 한다. 인스턴스 폴더 자체, `..`가 든 경로, 데몬 항목 `instance::DAEMON_ENTRIES`(`instance.json`·`settings.json`·`managed.pid`·`run`·`logs`·`backups`·`rcon.json`·`migration`. 대소문자(유니코드)와 끝의 점·공백을 가리지 않고, `~`·`:`가 든 이름도 같은 항목으로 본다, `is_daemon_entry`)와 이미 있는 파일은 넣지 않는다. 익스텐션은 이것들을 읽기만 하고 자기 뿌리 안의 전용 폴더 `<data_dir>/sandbox-data/<꼬리표>/extension-data/<이름>`에 쓴다, 03 문서), 그리고 이 실행이 import한 익스텐션이 쓸 `<data_dir>/sandbox-data/<꼬리표>/extension-data`(`SABA_EXTENSION_DATA_ROOT`, 아래). `extensions_dir`의 부모와 인스턴스 폴더 키 각각의 바로 위 폴더에는 목록만 준다(`os.makedirs(..., exist_ok=True)`가 위 폴더부터 확인한다). 모듈이 쓸 인스턴스 폴더가 아직 없으면 데몬이 먼저 만든다. 인스턴스 폴더 권한은 하위로 상속되므로, 데몬 항목(`instance::DAEMON_ENTRIES` 전부: 비밀이 든 `instance.json`·`settings.json`·`rcon.json`, `logs/`·`backups/`·`run`·`managed.pid`, 가져온 서버의 원래 설정 보관본 `migration/`)은 상속을 끊은 보호 DACL(데몬 사용자·SYSTEM·Administrators)로 둔다: 비밀 파일은 저장할 때마다(`saba_atomic_file::Mode::Secret`), 백업 폴더는 백업을 만들 때, 모두 격리 실행에 권한을 주기 직전에도(`sandbox::protect_daemon_entries`) 끊는다. 인스턴스 폴더 자체에 쓰기를 줄 때(가져오기의 `import_settings`)는 아직 없는 데몬 폴더(`logs`·`backups`·`migration`)를 먼저 만들어 같이 막고, 데몬 항목 자리가 링크(정션 포함)이거나 만들지 못하면 인스턴스 폴더 권한을 주지 않는다. 그 실행이 끝나면(기다리던 요청이 끊겨도) 시작할 때 없던 데몬 항목 자리에 생긴 것(파일·폴더·링크)을 지운다(`Isolation::clear_daemon_entries_on_drop`, 놓을 때 지운다). 요청이 끊겨 버려질 때는 실행 표(`drive`의 `Running`)가 먼저 프로세스(그룹·Job)에 끝내라는 신호를 보내고 그 다음에 지운다. 놓는 자리에서는 기다릴 수 없어 종료를 확인하지 않으므로, 신호를 받은 프로세스가 끝나기 직전 짧은 틈에 그 자리에 새로 만든 것은 남을 수 있다(평소 종료·시간 초과는 종료를 기다린 뒤 지운다). 가져오기는 그동안 그 인스턴스의 작업 잠금을 쥐어 시작·설정 저장·백업이 409로 거절되므로 데몬이 그 자리에 만든 것은 지우지 않는다(데몬의 원자적 쓰기 임시 파일은 `.<이름>.<pid>-<n>.tmp`라 데몬 항목 이름과 겹치지 않는다). 데이터 폴더 자체와 그 위, 드라이브 루트, 사용자 폴더 루트에는 주지 않는다. 목록 권한도 드라이브 루트와 사용자 폴더와 그 위에는 주지 않는다. 표시를 바꾸려면 그 폴더의 WRITE_OWNER가 있어야 하는데, 사용자가 `C:\` 바로 아래 만든 폴더(`C:\Games` 등)는 상속받은 "수정" 권한뿐이라 소유자에게도 없다. 이때는 소유자가 데몬 사용자일 때만, 소유자가 원래 가진 DACL 고치기 권한으로 그 폴더에 OWNER RIGHTS(`S-1-3-4`) `READ_CONTROL`·`WRITE_DAC`·`WRITE_OWNER` ACE를 잠깐 더해 핸들을 열고, 표시를 붙이기 전에 원래 DACL로 되돌린다(ACE는 남지 않는다). 그래서 사용자가 서버 폴더로 고른 `C:\` 바로 아래 폴더도 그 구성요소가 실제로 쓸 수 있게 된다(쓰기를 준 다른 폴더와 같다). 표시를 지원하지 않는 볼륨이라 붙이지 못하면 경고만 남기고 계속한다(그 폴더 쓰기가 안 될 수 있다). 권한은 그 프로필 SID에 대한 폴더 ACL로 남는다(한 번 주면 다시 쓰지 않는다. 서버 실행 파일의 낮은 수준은 아래 "서버 폴더의 낮은 수준 표시 걷기"에서 서버를 띄우기 전에 덮인다). 런타임 폴더 읽기 권한(데몬 런타임, 사용자가 정한 런타임 경로) 중 그 프로필 SID의 명시 ACE로 열린 것(지금 더한 것, 예전 데몬이 더해 둔 것. 데몬이 더하는 권한·상속 표시와 똑같은 ACE만 데몬 것으로 보고, 관리자가 따로 준 다른 모양의 ACE는 기록하지 않는다. 위 폴더에서 상속받았거나 ALL APPLICATION PACKAGES로 이미 읽을 수 있는 폴더는 이 폴더에서 거둘 것이 없어 빼고, 판정은 격리 실행마다 `[Sandbox] runtime …` 로그 한 줄)은 `<data_dir>/sandbox-grants.json`(프로필 → 폴더)에 기록하고, 데몬이 시작할 때 지금 데몬이 아는 런타임도 아니고 그 프로필 모듈의 인스턴스가 쓰는 사용자 런타임 경로(`Supervisor::user_runtimes`)도 아닌 것은 거둔다(`sandbox::reconcile_runtimes`, 그 SID의 명시 ACE를 뺀다). 폴더가 남아 있는데 거두지 못한 것은 기록에 두고 다음 시작 때 다시 시도한다. 폴더 ACL 고치기는 데몬 안에서 한 번에 하나씩 한다(같은 폴더에 동시에 쓰면 한쪽 ACE가 사라진다). AppContainer 프로세스는 낮은 무결성 수준으로 돌고, 표시가 없는 보통 폴더는 중간 수준(낮은 수준의 쓰기 금지)이라 DACL만으로는 쓰지 못한다. 그래서 읽기/쓰기를 준 폴더에는 하위까지 상속되는 낮은 수준 표시(`ML;OICI;NW;;;LW`)도 붙인다(이미 있으면 다시 쓰지 않는다). SetSecurityInfo는 표시를 이미 있는 하위 항목에 퍼뜨리지 않으므로(DACL은 퍼진다), 처음 붙일 때 하위 항목을 걸으며 상속 표시를 직접 써 넣는다(`sync_inherited_low`, 링크는 따라가지 않는다. 가져온 서버 폴더의 원래 설정 파일도 격리 실행이 고칠 수 있게). 인스턴스를 지우며 거둘 때(`sandbox::release`)도 같은 걷기로 하위의 상속 표시를 빼고, 그 뒤 서버를 띄우려고 실행 파일에 직접 붙였던 중간 수준 표시도 뗀다(`drop_medium_labels`. 폴더 표시를 뗀 뒤라 기본 수준과 같다). 그 폴더는 같은 사용자의 다른 낮은 수준 프로세스도 DACL이 허용하는 만큼 쓸 수 있다. 그 폴더의 서버 실행 파일은 데몬이 중간 수준으로 띄우므로, 낮은 수준 프로세스가 바꿔 둔 파일이 중간 수준으로 실행될 수 있다. 쓰기를 줄 경로나 그 위 폴더가 심볼릭 링크·정션이면 쓰기를 주지 않고(읽기는 준다), ACL과 표시는 경로를 다시 찾지 않고 연 핸들에 쓴다(핸들의 최종 경로가 확인한 경로와 다르거나 링크류 재분석 지점이면 실행을 멈춘다. 압축(WOF)·중복 제거처럼 이름 대리 표시가 없는 재분석 지점은 같은 파일이라 보통처럼 다룬다). 프로필이 구성요소마다 달라서 한 구성요소가 받은 권한을 다른 구성요소가 쓰지 못한다. 예전의 공용 프로필 `saba-chan.untrusted`는 더 쓰지 않는다. 제거기는 데몬을 끈 뒤 설치 폴더를 지우기 전에 `saba-core sandbox reset`을 부른다(`sandbox::reset`): 인스턴스 기록의 인스턴스 폴더·작업 폴더·실행 파일 폴더에서 낮은 수준 표시를 덮고, 이 사용자의 AppContainer 매핑(`HKCU\Software\Classes\Local Settings\…\AppContainer\Mappings`의 `Moniker`) 중 사바쨩 프로필(`saba-chan.untrusted.*`와 예전 공용 프로필, `is_saba_profile`)마다 그 폴더들과 바로 위 폴더, 데몬 Python의 기반 설치, `sandbox-grants.json`에 기록된 런타임 폴더에서 그 SID의 명시 ACE를 거둔 뒤(그 ACE가 있는 폴더만 고친다) `DeleteAppContainerProfile`로 프로필을 지운다(프로필 폴더 `%LOCALAPPDATA%\Packages\<이름>`과 매핑도 지워진다). 인스턴스를 남겨도 그 폴더의 권한·표시는 거둔다(다시 설치하면 격리 실행 때 다시 준다). 거두지 못한 것은 `FAIL  <경로>: <이유>` 줄로 찍고 종료 코드 1이며, 제거기는 그 줄을 남은 항목으로 보인다.
    - 환경: `PYTHONPYCACHEPREFIX`는 `pycache-sandbox/<꼬리표>`, `TEMP`·`TMP`·`TMPDIR`는 `sandbox-temp/<꼬리표>`.
    - 시간 초과면 Job째 끝낸다.
  - 리눅스(`sandbox/bwrap.rs`): `/usr/bin/bwrap`·`/bin/bwrap`·`/usr/local/bin/bwrap`(PATH는 따르지 않는다)을 찾아 데몬이 처음 쓸 때 빈 격리를 한 번 띄워 본다. 실패하면(사용자 네임스페이스를 막은 시스템) 격리할 수 없는 플랫폼으로 본다. Python을 `bwrap` 안에서 띄운다: 시스템 폴더(`/usr`·`/bin`·`/sbin`·`/lib*`·`/etc`·`/nix/store`·`/run/systemd/resolve`)만 읽기 전용으로 보이고(합쳐진 `/usr`의 `/bin -> usr/bin`은 링크로 둔다), `/tmp`는 빈 폴더, `/dev`·`/proc`는 새로 만든다. `/etc/resolv.conf`가 시스템 폴더 밖(`/run/NetworkManager` 등)을 가리키면 그 파일도 읽기 전용으로 붙인다. 데몬 환경의 `SSL_CERT_FILE`·`SSL_CERT_DIR`·`REQUESTS_CA_BUNDLE`이 시스템 폴더 밖의 있는 경로(사내 CA 묶음 등)를 가리키면 그 파일·폴더도 읽기 전용으로 붙인다(`bwrap::CERTIFICATE_ENV`. 붙이지 않으면 격리 안의 내려받기가 인증서 확인에 실패한다). 홈·데이터 폴더·다른 인스턴스·`/run/user`는 보이지 않는다. 그 위에 Windows와 같은 권한 목록(`Grants`, 위. 기반 Python은 `pyvenv.cfg` `home`이 `<루트>/bin`이므로 표준 라이브러리까지 보이게 `<루트>`를 준다)을 붙인다: 읽기는 읽기 전용, 쓰기는 쓰기(목록 권한은 붙이지 않는다. 붙인 폴더의 위 폴더는 bwrap이 만든다). 권한 목록은 실행마다 만들므로, 모듈이 `runtime`으로 선언한 설정에 든 Java 경로(minecraft `java_path`. Windows는 설정 저장 때 연다)도 Java 설치 모양인 폴더면 그 실행에 읽기로 붙이고, 그 설정 경로가 거친 링크(`current` 등)도 아래처럼 남긴다. 권한은 실제 경로에 붙고 명령·설정은 원래 경로를 쓰므로, 준 폴더의 원래 경로가 거친 링크(`/home -> /var/home` 같은, `Grants::links`)는 격리 안에 같은 링크로 만든다. 쓰기는 Windows처럼 링크를 거친 경로를 막되, 데이터·인스턴스 폴더와 그 위가 거치는 링크만 받는다(`planted_link`: 그 안의 링크는 격리된 구성요소가 만들어 둔 것일 수 있다). 위 폴더부터 붙여 안쪽 쓰기 폴더가 바깥 읽기 폴더에 덮이지 않는다. 인스턴스 폴더의 데몬 항목(`instance::DAEMON_ENTRIES`, Windows가 상속을 끊는 것과 같은 목록)은 같은 사용자라 파일 권한으로 막지 못하므로, 있는 것만 그 위에 덮는다(`Grants::hidden`. 인스턴스 폴더에 쓰기를 줄 때 데몬 폴더를 먼저 만들고 실행 뒤 새로 생긴 데몬 항목을 지우는 것은 Windows와 같다): 파일은 데이터 폴더의 읽기 전용 빈 파일(`sandbox-temp/empty`), 폴더는 빈 tmpfs라 내용이 보이지 않고 바뀌어도 남지 않는다. 네임스페이스는 네트워크만 함께 쓰고(`--unshare-all --share-net`, 설치가 내려받는다) `--die-with-parent`·`--new-session`을 건다. 네트워크를 함께 쓰므로 Windows와 달리 127.0.0.1에도 닿는다(데몬 API는 토큰이 데이터 폴더에 있어 쓰지 못한다). 공용 도우미는 여전히 `SABA_LOOPBACK_DIR`로 데몬에 맡긴다. 같은 네트워크 네임스페이스라 abstract unix 소켓(파일 시스템에 이름이 없는 소켓)도 닿는다: 파일 숨김과 상관없이 보이므로, 데몬을 데스크톱 세션에서 돌리면 X11·Xwayland처럼 abstract 소켓으로 듣는 세션 서비스가 격리된 Python에도 열려 있다. 막으려면 네트워크 네임스페이스를 나누고 필요한 통신만 중계하거나 abstract 소켓 연결을 커널에서 막아야 해서(seccomp, Landlock의 abstract 소켓 범위 제한) 지금은 하지 않는다. 헤드리스 서버에는 이런 세션 소켓이 없다. 경로 소켓은 보이지 않는다: `/tmp`는 빈 tmpfs라 `/tmp/.X11-unix`가 없고, `/run/user/<uid>`(Wayland·세션 버스·PulseAudio 소켓)도 붙이지 않는다. 세션 주소 환경 변수 `DBUS_SESSION_BUS_ADDRESS`·`DISPLAY`·`WAYLAND_DISPLAY`·`XAUTHORITY`는 넘기지 않는다(`bwrap::SESSION_ENV`). 데몬은 `bwrap`을 프로세스 그룹으로 띄워 시간 초과·취소 때 그룹째 끝내고, 안의 프로세스는 bwrap과 함께 끝난다. 이때 확인되지 않은 모듈의 실행 대상 검사(아래)도 Windows처럼 건다.
  - 격리를 준비하지 못하면(오래된 Windows, ACL 오류 등) 격리 없이 돌리지 않고 `{success:false, action_required:"sandbox_unavailable", message, detail, component}`를 돌려준다. 사용자가 `POST /api/sandbox/unisolated/:component`로 동의하면 그 구성요소는 격리 없이 돈다. 동의는 `config.json` `sandbox.unisolated`에 파일 지문(상대 경로와 sha256)으로 남아, 파일이 하나라도 바뀌면 다시 묻는다.
  - 격리되는 것은 lifecycle Python 실행(설치·설정·상태 스크립트)뿐이다. **게임 서버 프로세스는 격리되지 않는다**: 데몬이 사용자 권한(중간 무결성)으로 띄우고, 확인되지 않은 모듈이면 띄울 대상의 위치만 본다(아래 "확인되지 않은 모듈의 실행 대상"). 백신 검사도 하지 않으므로, 확인되지 않은 모듈이 설치 중 서버 폴더에 둔 실행 파일은 그대로 사용자 권한으로 돈다. 서버 폴더를 격리 실행의 쓰기 범위에서 빼는 구조 변경은 0.1.8 과제다.
- **데몬 락**: lifecycle 호출은 데몬 락 밖에서 실행한다. 보통 `PluginCall`로 락 안에서 값을 챙기고 락을 놓은 뒤 부른다.
- **환경변수**:
  - `PYTHONIOENCODING=utf-8`, `PYTHONUNBUFFERED=1`
  - `PYTHONPATH` = `<python-guard>` + `<extensions_dir의 부모>` + `<data_dir>/python-shared` + 기존 `PYTHONPATH`.
    - 그래서 `import extensions.steamcmd`, `import daemon_rcon`, `import i18n`이 가능하다.
    - `python-guard/sitecustomize.py`는 활성 목록에 없는 `extensions.<이름>` import를 막는다.
    - 격리 없이 도는 실행은 플랫폼과 관계없이 확인된 익스텐션 또는 그 익스텐션의 현재 지문에 따로 비격리 동의한 익스텐션만 import한다. 모듈의 동의는 다른 익스텐션을 승인하지 않는다. 차단한 항목은 `SABA_UNVERIFIED_EXTENSIONS`에 넣는다. 격리된 실행은 활성 익스텐션을 같은 격리 안에서 import한다. 빠진 항목이 모두 미검증 차단 항목이면 모듈의 `extension_required`를 `extension_not_verified`로 바꾼 뒤 호출 진단 필드를 붙인다.
    - `sitecustomize.py`는 표준 라이브러리 경로를 데몬이 추가한 경로보다 먼저 둔다.
  - `SABA_ENABLED_EXTENSIONS` = 활성 익스텐션 ID를 콤마로 연결한 문자열. `<data_dir>/config.json`의 `extensions.enabled`에서 읽는다. 목록이 없으면 빈 값이다.
  - `SABA_IPC_PORT`, `SABA_IPC_URL`(데몬 API 주소), `SABA_LANG`(요청의 `Accept-Language`, 없으면 `config.json`의 `gui.language`, 비었으면 OS 언어, 실행마다 다시 읽음)을 넣는다 (`daemon_env`). IPC 토큰(`SABA_TOKEN_PATH`)은 0.1.12부터 넣지 않고 상속 환경에서도 지운다.
  - `SABA_EXTENSION_DATA_ROOT` = 모듈이 import한 익스텐션(SteamCMD 등)이 받은 파일을 `<뿌리>/<익스텐션 id>`에 두는 뿌리(`sandbox::extension_data_root`). 보통은 `<data_dir>/extension-data`, 격리 실행은 구성요소마다 따로인 `<data_dir>/sandbox-data/<꼬리표>/extension-data`다(공용 폴더에 쓰게 하면 확인된 실행이 그 파일을 격리 없이 실행할 수 있다). 데몬이 만들고 격리 실행에는 쓰기를 준다. 격리 실행에는 공용 `<data_dir>/extension-data` 아래 어디에도 쓰기를 주지 않는다: 그 폴더에 붙은 낮은 수준 표시를 물려받은 실행 파일(포터블 SteamCMD 등)은 격리 없는 실행에서도 낮은 무결성으로 떠 제대로 돌지 못한다. 0.1.14-beta.3까지는 격리된 익스텐션의 전용 폴더가 공용 `extension-data/<이름>`이라 표시가 남았을 수 있어, 데몬이 시작할 때 그 아래 실행 파일의 표시를 덮는다(`sandbox::restore_extension_data`).
  - `SABA_LOOPBACK_DIR` = 격리 실행에만 둔다. AppContainer는 127.0.0.1에 닿지 못하므로(능력은 `internetClient`뿐) 공용 도우미 `daemon_rcon.loopback_exchange`·`loopback_http`가 이 값이 있으면 직접 연결하지 않고 데몬에 맡긴다(`plugin/loopback.rs`). 도우미는 stderr에 `LOOPBACK:{id, port, data(base64), timeout, idle_ms?}` 한 줄을 쓰고, 데몬은 `127.0.0.1:port`와 주고받은 결과를 `<SABA_LOOPBACK_DIR>/<id>.json`(`{ok:true, data}` 또는 `{ok:false, error}`)으로 둔다. 도우미가 읽고 지운다. 허용 포트는 데몬이 만든 config의 게임 포트 `port`와 모듈이 선언한 REST 포트 설정(`[protocols.rest] port_setting`, 기본 `rest_port`)뿐이고(다른 `*_port` 모듈 설정은 모듈이 `import_settings`로 바꿀 수 있어 넣지 않는다), 밖이거나 데몬 API 포트면 `port_not_allowed`로 거절하고 로그만 남긴다. 그 포트에서 듣는 프로세스가 모두 데몬이 추적하는 그 인스턴스의 서버이거나 그 자식이 아니면(다른 프로세스가 같은 포트를 다른 주소로 듣는 경우, 서버가 꺼져 있을 때 포함. REST 중계 `instance.rest`도 같은 판정) `port_not_served`로 거절한다. 서버 PID는 데몬이 `PluginCall::serving`으로 넘긴 값이고 config의 `pid`는 쓰지 않는다. 상한은 보내기 64 KiB, 받기 1 MiB, 요청당 30초, `idle_ms` 2초, 한 실행 64건이고, 넘친 요청은 `too_many_requests`로 바로 거절한다. 받기는 서버가 닫을 때까지이고, `idle_ms`가 있으면 답이 온 뒤 그만큼 조용할 때 끝난다(마인크래프트 상태 핑처럼 닫지 않는 프로토콜). `LOOPBACK:` 줄은 인증 머리글이 들 수 있어 로그에 남기지 않는다. 격리 준비에 실패해 사용자 동의로 격리 없이 도는 실행에는 두지 않는다.
  - `SABA_JAVA_RUNTIMES` = (설정 필드에 `runtime = "java"`를 선언한 모듈의 호출에만 넣는다, 0.1.14-beta.2. 선언 전 모듈은 `java_path` 설정이 있으면 받는다. 런타임 종류마다 환경 변수 하나: `sandbox::RUNTIME_KINDS`) 데몬이 찾은 Java 런타임의 JSON 배열 `[{java, home, version, major, arch}]`(`sandbox::java_runtimes`). 순서는 데몬 환경의 `JAVA_HOME`, PATH의 모든 `java`, 알려진 설치 위치(Windows는 Program Files 두 곳, 그 밖은 `/usr/lib`의 `<공급자>/<jdk>`, 공급자 폴더는 `JAVA_VENDOR_DIRS`)다. `release` 파일이 있는 실제 JDK·JRE만 들고(Oracle `javapath` 같은 바로가기는 빠진다), `version`은 그 `JAVA_VERSION`, `major`는 주 버전(`1.8.0_381`→8), `arch`는 `release`의 `OS_ARCH`(`amd64`·`x86` 등, 없으면 빈 문자열)다. 모듈은 필요한 주 버전 이상의 64비트 런타임을 여기서 고르고, 격리 실행에서도 이 폴더들은 읽을 수 있다. 사용자가 정한 런타임 경로 설정 값은 따로 config로 온다.
  - `SABA_HOST_MEMORY` = PC 전체 물리 메모리(바이트, 10진 문자열, `system_monitor::host_memory_bytes`, 데몬 실행 중 한 번 잰 값). 읽지 못하면 넣지 않는다. 모듈은 힙 크기 같은 실행 인자의 기본값을 PC에 맞춰 정할 때 쓴다(minecraft의 메모리 자동값).

**반환 경로와 `data_roots` (0.1.10)**

모듈이 돌려준 백업·복원·설치·마이그레이션 경로는 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)의 데몬 측 실제 경로 검사를 받는다. `verified`인 모듈도 예외가 아니다.

서버 폴더 밖의 데이터가 필요하면 `module.toml`의 `[extensions.saba-core]` 예약 표에 `data_roots` 문자열 배열을 선언한다. 값은 `{home}` 또는 path형 설정 자리로 시작해야 한다. path형은 `type = "file"` 또는 `format = "path"`다. `{home}`은 확인된 모듈만 쓸 수 있다. 데몬 데이터 폴더와 데몬 전용 인스턴스 항목은 경계에서 거부한다. 다른 절대 경로, `..`, 다른 자리, 중간의 추가 자리·드라이브는 그 항목만 버리고 경고한다.

```toml
[extensions.saba-core]
data_roots = ["{cache_dir}", "{data_home}", "{home}/Zomboid"]
```

`{home}`은 확인된 모듈에 한해 데몬 사용자의 홈 폴더를 가리킨다. 미확인 모듈은 이 루트를 받지 않는다. `{설정}`은 사용자가 고른 값(`user_settings`) 또는 마이그레이션·시작 후 보충의 `import_settings`가 판정한 path형 값만 루트로 쓴다. 가져온 값의 출처 키는 인스턴스의 `imported_settings` 집합으로 저장한다. 값은 `module_settings` 한곳에만 둔다. 일반 재조회가 값을 바꾸면 그 키의 출처 기록을 지운다. 같은 값을 다시 읽었을 때는 기록을 유지한다. 모듈 기본값만으로 외부 폴더 접근을 허용하지 않는다. 데몬에 게임 이름 분기는 없다.

`data_roots`의 `{설정}` 값이 없고 그 설정의 보충을 시도한 적이 없으면 데몬은 시작 뒤 `import_settings`를 호출한다. 호출은 인스턴스별로 누락 설정을 모아 잠금 밖에서 일반 호출 제한으로 실행한다. `{home}`은 보충 대상이 아니다. 데몬은 반환한 누락 루트 설정만 저장하고 `imported_settings`에 기록한다. 기존 값과 사용자가 정한 키는 저장 직전에도 확인해 보존한다. 호출 전 `instance.json`의 `data_roots_backfill_attempted` 집합에 시도할 설정 이름을 저장한다. 이 집합이 비면 필드를 생략한다. 같은 설정의 빈 결과·실패·중단은 다음 시작에 반복하지 않는다. 모듈 업데이트로 새 루트 설정이 추가되면 아직 시도하지 않은 설정만 보충한다. 실패는 로그에 남기고 데몬 기동은 계속한다.

좀보이드 모듈은 옛 외부 INI 배치에서 부모의 `Saves`·`db`를 유지하도록 `import_settings`에서 `data_home`을 돌려준다. 데몬의 시작 후 보충은 기존 인스턴스에도 이 값을 저장한다. 현재 선택한 INI 폴더는 이 계약으로 바꾸지 않는다.

**오래 사는 작업자** (`[runtime] persistent = true`, `D:src/plugin/worker.rs`): 단발 실행이 기본이고, 선언한 구성요소 가운데 확인된 것(카탈로그에서 받은 그대로, `Trust::Verified`)만 진입 파일마다 작업자 하나를 쓴다. 격리해서 돌리는 구성요소(확인되지 않았거나 고친 것)는 선언해도 단발로 돈다: 격리가 그 호출에 준 권한(가져오기의 인스턴스 폴더 쓰기 등)은 호출이 끝나 프로세스 트리가 끝날 때 거둬진다. 떠 있던 작업자의 구성요소가 확인되지 않게 되면(파일을 고치면) 다음 호출이 그 작업자를 끝내고 단발로 돈다.

- 띄우기: `<python> <진입 파일> --worker`. 명령·작업 폴더·환경은 단발 실행과 같은 준비(`Launch`)로 만든다. `SABA_HOST_DIR`은 호출마다 만들지 않고 작업자와 함께 산다. 작업자는 뜨면 stdout에 `{"saba_worker": 1}` 한 줄을 쓴다(20초 안).
- 호출: 요청 `{"function": <이름>, "config": <단발 실행의 stdin과 같은 JSON>}` 한 줄을 stdin에 쓰면, 작업자는 stderr에 `WORKER:done` 한 줄을 쓴 뒤 stdout에 답 JSON 한 줄을 쓴다. 함수나 자식 프로세스의 출력이 줄바꿈 없이 끝났으면 표시가 그 줄 끝에 붙어 오므로, 데몬은 줄 끝의 표시를 알아보고 앞부분은 그 호출의 stderr로 받는다. 답은 단발 실행과 같은 규칙으로 읽는다(`module_bad_output`, 4 MiB 상한, `stderr_tail`, 익스텐션 확인 실패 안내). `PROGRESS:`·`HOST:` 줄도 그 호출 동안 같은 방식으로 처리한다. 호출 사이에 쓴 stderr는 debug 로그로만 남는다.
- SDK `run_lifecycle`이 `--worker`를 받으면 요청을 줄마다 처리한다(`_serve_worker`). 함수의 `print`와 자식 프로세스가 물려받은 stdout은 stderr로 가고, stdin은 빈 입력이다. 호출마다 작업 폴더를 구성요소 폴더로 되돌린다. 모듈 전역 상태는 호출 사이에 남는다.
- 한 번에 한 호출만 한다. 작업자가 다른 호출을 하는 중이면 그 호출은 기다리지 않고 단발로 돈다.
- 단발로 돌리는 경우: 작업자가 뜨지 못하거나 첫 줄이 인사가 아니면(SDK 진입점이 아님), 또는 인사를 기다리는 사이에 호출 기한이 지나면(그 호출은 `module_timeout`) 그 준비가 바뀔 때까지 단발로만 돌리고 경고를 한 번 남긴다. 답하기 전에 작업자가 끝나면 작업자를 끝내고 그 호출을 단발로 다시 돌린다(함수가 두 번 돌 수 있다).
- 기한을 넘기면 작업자를 끝내고 단발 실행의 시간 초과와 같은 `module_timeout`(`phase: "run"`)으로 답한다(기한이 이미 지나 단발로 다시 돌리지 않는다). 답이 4 MiB를 넘으면 작업자를 끝내고 `module_output_too_large`다.
- 다시 띄우기: 명령·환경(`SABA_LANG`, 켠 익스텐션 목록 등), 진입 파일과 module.toml·manifest.json의 수정 시각이 바뀌면 다음 호출이 새로 띄운다. 진입 파일이 아닌 파일을 고치면 구성요소가 확인되지 않게 되어 단발로 돈다(위). zip 모듈(`.extracted/`)은 확인된 구성요소가 아니라 작업자가 되지 않는다.
- 끝내기(`plugin::stop_workers`): 구성요소 폴더를 바꿀 때(`utils::swap_dir`의 설치·업데이트는 그 폴더의 작업자, 익스텐션이면 모든 작업자. 데몬이 직접 적용하는 업데이트(`ipc/updates/`)도 적용 전에 같은 규칙), 모듈·익스텐션을 지울 때, 익스텐션을 끌 때, 모듈·익스텐션 폴더를 옮길 때, 데몬이 끝날 때(`daemon.shutdown` hook 뒤). 호출 중인 작업자는 그 호출이 끝나면 끝낸다. 끝낼 때는 프로세스 트리를 끝낸다(Unix 프로세스 그룹, Windows Job·AppContainer). 데몬이 갑자기 끝나도 작업자는 stdin이 닫혀 스스로 끝난다.

### 2.2 모듈 측 디스패치 관례

네 모듈과 `__example` 모두 모듈 최상위에 `FUNCTIONS` 표를 두고 진입점은 공용 `daemon_rcon.run_lifecycle(FUNCTIONS)`이다. SDK 최소 버전은 §2.5의 표를 따른다. palworld는 표의 함수마다 `ExtensionMissing`(공용 `load_extension`이 준 `extension_required` 답, §2.5)을 그 답으로 돌려주는 감싸기를 더해 넘긴다.

1. `sys.argv[1]`을 읽는다.
2. stdin JSON을 읽는다. 비어 있으면 `{}`로 두고, 해석할 수 없으면 함수를 부르지 않고 `{"success":false,"message":"Invalid JSON config on stdin: ..."}`로 답한다.
3. `FUNCTIONS[name](config)`를 호출한다. `PathOutside`는 `module_path_outside`와 `message`·`path`로 답한다. 그 밖의 함수 예외는 `module_exception`과 `message`로 답하고 traceback을 stderr에 쓴다.
4. 결과 JSON 한 줄을 stdout에 쓴다. 직렬화할 수 없는 값은 `success:false`, `error_code:"module_bad_output"`, `message`로 바꾼다.

모르는 함수 이름이 오면 `{"success":false,"message":"Unknown function: X","available":[...]}`를 돌려준다. 어느 경우든 종료 코드는 0이다. 적합성 키트가 깨진 stdin과 예외 경로를 검사한다(`M:conformance/test_conformance.py` `test_bad_stdin_is_answered_not_run`, `test_bad_settings_or_unknown_function`, `test_safe_call_or_unknown_function`).

예약 함수 `functions`: 모듈이 구현한 lifecycle 함수 이름(`FUNCTIONS`의 키, `functions` 자신은 빼고)을 `{"success": true, "functions": [...]}`로 돌려준다. 공용 진입점 `daemon_rcon.run_lifecycle(FUNCTIONS)`은 표에 `functions`가 없으면 이렇게 자동으로 답한다. 데몬은 이 목록을 `GET /api/modules`의 `functions`로 내보내고, 목록에 없는 선택 함수는 부르지 않고 `not_supported`로 답한다(01 §`GET /api/modules`). 답하지 못하는 옛 모듈은 목록을 모르는 것으로 다뤄 아무것도 숨기지 않는다. `functions`는 `[[queries]]`·`[status] players`의 `function`으로 쓸 수 없다.

**에러 관례 (코드에서 관찰한 것)**:
- 공통 응답: `success: bool`, `message: str`.
- 데몬 호출 실패의 `error_code`·`module`·`function`·`phase`·`stderr_tail`은 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)을 따른다. supervisor·훅·HTTP·비동기 설치 상태까지 필드를 유지한다. 모듈이 정한 실패 코드와 메시지는 바꾸지 않는다.
- `get_launch_command` 성공: `program`, `args[]`, `working_dir`, `env_vars{}`. Windows에서는 데몬이 로컬 절대 경로인 `working_dir`의 8.3 이름을 긴 이름으로 바꾼 뒤 같은 경로로 실행 검사와 서버 시작을 한다. 변환할 수 없으면 원래 경로를 유지한다. 저장된 설정과 실행 인자는 바꾸지 않는다. 그 밖의 선택 키:
  - `rest_credentials{rest_password}`: 게임 설정 파일에 있는(또는 모듈이 만든) REST 비밀번호. 데몬이 `[protocols.rest] password_setting` 설정에 적는다(관리형 시작, `supervisor/start.rs` `sync_rest_credentials`. 선언이 없으면 쓰지 않는다). 0.1.14-beta.1까지의 게임 키(`AdminPassword`)를 최상위에 두는 방식은 읽지 않는다.
  - `extra_args_placed: true`: 받은 `extra_args`를 모듈이 알맞은 자리(예: JVM 인자는 `-jar` 앞)에 넣었다. 없으면 데몬이 `args` 끝에 붙인다(`supervisor::launch_args`).
- `get_launch_command` 사용자 조치 필요: `action_required: "<code>"`를 넣으면 데몬이 결과를 그대로 GUI에 넘긴다 (`mod.rs`). minecraft는 `action_required: "executable_not_found"` + `options:["update_path","install_new"]`를 쓴다.
- 익스텐션 누락: `error_code: "extension_required"`, `missing_extensions[]`. 공용 도우미 `extension_required(i18n, *익스텐션 id)`가 이 답을 만든다(문구는 공용 `errors.extension_required`, 0.1.14-beta.2).
- 데몬은 그 실행에서 확인되지 않아 import를 막은 익스텐션(`SABA_UNVERIFIED_EXTENSIONS`)만으로 `missing_extensions`가 채워진 `extension_required`를 `error_code: "extension_not_verified"`, `unverified_extensions[]`, 영문 `message`로 바꿔 돌려준다(`plugin/mod.rs` `explain_unverified_extensions`). 모듈이 import 실패를 삼켜도 설치·활성화 안내 대신 "파일이 바뀌어 확인되지 않음"이 보이게 하려는 것이다.
- `status`: `status` 문자열과 `pid`를 데몬이 읽는다. 나머지 키는 버린다 (`mod.rs`). 선택 함수다(0.1.14-beta.2): 모듈에 없으면 데몬이 추적하는 PID가 살아 있는지로 `{server, status: "running"|"stopped", pid, start_time}`을 답한다(`Supervisor::get_server_status`).
- `install_server`: `success`, `executable_path`, `install_path`를 프로비저닝 경로가 읽는다 (`service/instance/provision.rs` `install_new_server`) `install_path`는 인스턴스의 `working_dir`가 되는데, 확인되지 않은 모듈(Windows)이 돌려준 값은 실제 경로가 인스턴스 폴더 안의 폴더일 때만 받는다(파일은 받지 않는다)(`sandbox::accepts_module_dir`. 그 폴더는 다음 격리 실행에 쓰기를 받는다).
  - 첫 설치에서 고른 설정을 게임 설정 파일에 쓰지 못하면 설치는 실패다: `{success:false, error_code:"settings_write_failed", message}`. 로그만 남기고 성공을 돌려주지 않는다.
- `get_installed_version`: `version`.
- `get_credentials`: `success`, `rest_password`, 선택 `rest_username`. 데몬은 REST 자격증명만 쓴다 (`command.rs`). 사용자 이름은 `rest_username`이 있으면 그것, 없으면 `[protocols.rest] username`이고, 둘 다 없거나 비밀번호가 없으면 인증 없이 보낸다. 지금은 palworld만 구현한다.
- `read_properties`: `success`, `properties{}`, 선택 `exists`(false면 파일이 없어 기본값을 보인다)·`message`. `import_settings`의 `settings{}`와 함께 키는 설정 이름(`[[settings.fields]] name`)만 쓰고 게임 파일 키나 설정 화면에 없는 키는 넣지 않는다(공용 `settings_from_file`). CLI `properties show`에 보인 키를 `properties set`(`PUT /properties`, 모르는 키는 `unknown_setting`)에 그대로 쓰고, 가져오기가 쓰이지 않는 키를 `module_settings`에 쌓지 않게 하려는 것이다. 적합성 키트가 잰다.
- `import_settings`: `success`, `settings{}`. `port`는 인스턴스 필드로도 맞춘다(`ServerInstance::apply_imported_settings`). REST 접속값은 모듈 설정이라 `settings{}`의 그 설정 이름으로만 돌아온다. 마이그레이션에서는 `executable_path`(작업 폴더 기준 상대 경로, 모듈이 찾은 서버 실행 파일), `extra_args`(문자열 배열, 쓰던 시작 스크립트에만 있던 실행 인자. 모듈이 스스로 정하는 메모리·GC 같은 인자는 빼고 준다. 데몬은 인스턴스의 추가 실행 인자로 저장하고(`service/instance/create.rs` `apply_imported`), 문자열이 아닌 항목이나 줄바꿈이 있으면 받지 않는다)와 `detected`(판정 결과, 데몬은 내용을 보지 않고 생성 응답에 넘긴다)도 읽는다.
- `config_files`: `success`, `files[]`(절대 경로). 선택 함수. 사바쨩이 고칠 수 있는 게임 설정 파일(설정 저장·시작 전 정책·약관이 쓰는 파일)이다. 데몬은 마이그레이션 때 지금 있는 것만 보관하고, 연결 해제(삭제) 때 그 내용으로 되돌린다(01 `POST /api/instances`·`DELETE /api/instance/:id`). minecraft `server.properties`·`eula.txt`, palworld `PalWorldSettings.ini`, zomboid 프로필 ini.
- `instance_commands`: `success`, `commands[]`(명령 필드 + `group`), `components` (`[commands] hook = true`일 때).
- `install_server`: config에 인스턴스 설정 `settings{}`가 온다(프로비저닝·업데이트, `instance_id`를 준 `POST /api/module/:name/install`).
- `list_versions`: config `settings{}`(인스턴스 설정, 만들기 화면이 고른 설정)로 그 설정에서 받을 수 있는 버전만 `versions`에 주고(쪽 나누기도 거른 뒤), 그중 받을 수 있는 최신을 `latest.release`(예전 모양 `latest_release`)에 준다. 예: Minecraft `server_type`이면 그 종류의 받을 곳이 내놓은 버전만이고, Paper·Folia는 안정 빌드가 나온 가장 새 버전이 최신이며 그보다 새 것은 목록에서도 뺀다. 받을 곳을 읽지 못하면 거르지 않는다. 데몬은 처음 설치와 버전을 비운 `POST /api/module/:name/install`에서 이 값만 읽는다(`Supervisor::latest_version`. 없으면 모듈의 `message`를 까닭으로 싣는다). `versions`의 항목이 객체면 `id`(설치에 넘길 값)와 선택 `name`(화면에 보일 이름, 없으면 `id`), `type`을 가진다. 설치 방식 익스텐션으로 받는 모듈(`[install] method`가 `manual`·`download`가 아님)이 이 함수를 구현하면 목록은 그 방식의 브랜치 목록이다(예: zomboid의 Steam 브랜치 `public`·`unstable`·`legacy41`): 화면은 버전 칸을 브랜치 칸으로 보이고, 고른 `id`가 `install_server`의 `version`으로 오며, 설치가 끝나면 데몬이 인스턴스 `extension_data`의 `<방식>_beta`에 적어 업데이트 확인(`server.check_update`)과 업데이트(`install_server`에 `version`으로 다시 넘긴다)가 같은 브랜치를 쓴다. `server_version`에는 적지 않는다. 이런 모듈은 처음 설치 때 `version`이 오지 않으면 기본 브랜치로 받는다.
- `backup_paths`는 `success`, `paths[]`, 선택 항목 `restore_roots[]`를 돌려준다. `restore_roots`는 옛 백업에 들어 있는 폴더를 복원할 때만 쓰는 추가 허용 범위다. 새 백업에는 포함하지 않는다.

### 2.3 데몬이 호출하는 함수 전체 목록과 전달 config

| 함수 | 호출 지점 | 데몬이 넣는 config 키 |
|---|---|---|
| `get_launch_command` | managed 시작·non-managed 시작(`supervisor/start.rs` `launch_command_call`), 실행 인자 미리보기(`Supervisor::launch_preview`) | (요청 payload.config) + `server_executable`, `working_dir`, `port`, **`module_settings`를 최상위로 펼침**(REST 접속값도 `[protocols.rest]`가 가리키는 설정 이름 그대로 여기에 있다), `protocol_mode`, `server_version`, `instance_id`, `extra_args`(사용자가 더한 인자, 문자열 배열), `managed: true/false` (`insert_instance_fields`). 미리보기에서는 `preview: true`도 온다: 이때 모듈은 설정 파일을 쓰는 등 부작용을 내지 않는다 |
| `stop` | non-managed 정지 `mod.rs`, stdin을 쓸 수 없는 managed 서버(REST 전용, stdin 없는 재부착)의 정지 `mod.rs` | `server_executable`, `working_dir`, `module_settings`(펼침), `protocol_mode`, `server_version`, `instance_id`(`insert_instance_fields`, `mod.rs`), `pid`, `force`, `managed`. 추적 중인 PID가 없으면 non-managed에서는 부르지 않는다 (`mod.rs`). 콘솔이 있는 managed 서버는 이 함수를 부르지 않고 데몬이 `stop_command`를 stdin으로 보낸 뒤 기다린다 (`mod.rs`) |
| `status` | non-managed 상태 조회 `mod.rs`. 선택 함수: 없으면 부르지 않고 데몬이 추적 PID로 답한다(§2.2) | `server_executable`, `working_dir`, `pid`, `module_settings`(펼침) |
| `command` | `POST /api/instance/:id/command`에서 명령의 `method`가 `module`일 때 → `mod.rs` | `command`, `args`, `prepare_only`, `protocol_mode`, `working_dir`, `rest_host`, `rest_port`(데몬이 REST로 붙을 주소: `[protocols.rest]` 설정 값이나 그 기본값, REST가 없는 모듈이면 null), `pid`, `instance_id`, `server_version`(설치 때 기록한 게임 버전, 모르면 null). 조립 전용 호출은 `line`을 준다. 콘솔 답을 반환할 때는 `response`에 둔다. 일치하는 답만 전달하며 `message`에 담긴 주변 줄도 제거한다 |
| `get_credentials` | `/rest` 요청 시. 결과를 캐시하므로 캐시가 있으면 Python을 띄우지 않는다 (`command.rs`) | `working_dir` |
| `validate` | `POST /api/instance/:id/validate`, 그리고 `POST /api/instance/:id/start`의 시작 전 점검(`server.rs`) → `mod.rs` | `server_executable`(=executable_path), `working_dir`, `port`, `extension_data`, 인스턴스 값(위와 같음), `running` |
| `configure` | `PUT /properties`, 인스턴스 설정 PATCH 후 동기화 (`service/instance/settings.rs` `update`) → `manage_properties` `mod.rs` | `working_dir`, `extension_data`, 인스턴스 값, `port`, `settings{}`. PATCH 동기화의 `settings`에는 데몬 필드(`protocol_mode`·`executable_path`·`working_dir`·`server_version`·`extension_data`·`managed_start`·`rcon_*`·`enable_rcon`)와 모듈이 `group = "saba-chan"`으로 선언한 사바쨩 설정이 빠진다 |
| `read_properties` | `GET /properties` | `working_dir`, `extension_data`, 인스턴스 값, `port` |
| `reset_properties` | `POST /properties/reset` | 위와 같음 |
| `reset_server` | `POST /server/reset` | 위와 같은 설정을 전달한다. `scope`를 생략하면 모듈의 기본 범위를 사용한다. 지정하면 `reset_preview`가 선언한 ID여야 한다. 데몬은 요청 형식과 범위를 백업·초기화 전에 검사한다. |
| `reset_preview` | `GET /server/reset` | 선택 함수. 파일을 지우지 않고 `{success, scopes:[{id, label?, note?, items:[{label, paths[]}]}]}`를 돌려준다. `paths`는 서버 폴더 기준 상대 경로나 절대 경로다. 데몬은 파일의 존재 여부와 크기를 확인한다. 범위를 지정하면 선택한 경로의 경계와 다른 서버와의 충돌을 검사한다. 범위를 생략하면 공유 데이터 충돌 검사에 백업 경로를 쓴다. |
| `read_lists` | `GET /api/instance/:id/lists` (`[[lists]]`를 선언한 모듈만) | `read_properties`와 같음. 선택 함수. 읽기만 한다(꺼진 서버에도 온다). `{success, lists:{<목록 id>: [{name, added?, note?}]}}`: `added`는 넣은 때(ISO 8601 날짜나 시각), `note`는 덧붙일 말(예: 밴 이유). 데몬은 선언한 id의 이 세 값만 남긴다 |
| `import_settings` | 마이그레이션 인스턴스 생성 `instance/create.rs` `migration_import_call`, `GET /api/instance/:id/settings/live` (`managed.rs`) | 마이그레이션은 `working_dir`·`instance_dir`(서버 폴더에 더하지 않고 인스턴스에 둘 것의 자리. minecraft는 맞는 포터블 JRE가 없으면 `<instance_dir>/java`에 받고, 받지 못하면 `warning`)·`migration_import: true`(가져오기 호출 표시. 런타임을 받는 일은 이 호출에서만 한다. 시간 한도는 설치와 같은 `INSTALL_TIMEOUT_SECS`), live는 위와 같음(인스턴스를 가리키는 다른 호출도 `instance_dir`을 받는다, `insert_instance_fields`: 켜기 전 점검 `validate`도 인스턴스 폴더에 받은 포터블 JRE를 본다). 마인크래프트와 좀보이드는 기존 인스턴스의 설정을 동기화할 때 시작 스크립트에서 메모리나 프로필을 다시 가져오지 않는다. 마이그레이션에서는 실행 스크립트의 값도 돌려준다. minecraft `ram`(`user_jvm_args.txt`·`run.bat`·`start.bat`·`run.sh`·`start.sh`의 `-Xmx`), zomboid `ram`(GB)·`server_name`(`-servername`, 없으면 데이터 폴더 `Server/`에 하나뿐인 프로필)·`data_home`(`-cachedir=`). 모듈 기본값으로 덮지 않게 하려는 것이다 |
| `config_files` | 마이그레이션 인스턴스 생성(가져온 설정을 저장한 뒤) → `manage_properties("config_files")` | `read_properties`와 같음 |
| `instance_commands` | 명령 목록 조회 또는 정적 명령에 없는 이름의 실행 중 캐시를 갱신할 때 (`[commands] hook = true`일 때, `D:src/ipc/handlers/command.rs`) | `working_dir`, 인스턴스 값(`insert_instance_fields`) |
| `accept_agreements` | `POST /api/instance/:id/agreements` (동의를 기록한 뒤) | `validate`와 같은 config + `accepted_agreements:[id]`(지금까지 동의한 전부). 약관을 선언한 모듈이 해당 ID에 필요한 처리를 수행한다 |
| `diagnose_log` | `POST /diagnose` | `working_dir`, `log_lines[]`(managed일 때 최근 500줄 중 이번 실행분, `mod.rs`) |
| `list_versions` | `GET /api/module/:name/versions`(버전 칸·브랜치 칸), 프로비저닝(download 방식), 버전을 비운 `POST /api/module/:name/install` | `include_snapshots`, `page`, `per_page`, `settings?`(목록 query `settings`, 최신을 고를 때 인스턴스 설정) |
| `get_version_details` | `GET /api/module/:name/version/:v` | `version` |
| `install_server` | `POST /api/module/:name/install`, 프로비저닝·업데이트(모두 1800초) | `version`, `install_dir`(사용자가 고른 폴더에 처음 설치할 때는 그 안의 `.saba-installing`. 성공하면 데몬이 내용을 고른 폴더로 옮기고 돌려받은 `install_path`·`executable_path`를 옮긴 자리로 바꾼다. 실패하면 그 폴더와 옮긴 항목만 지운다(설치 중에 사용자가 넣은 파일은 남는다, `InstallStaging`). 그래서 모듈은 `install_dir`의 절대 경로를 설치한 파일 안에 적지 않는다), `accepted_agreements`(동의한 `[[agreements]]` id), `settings`(프로비저닝 때, 그리고 `POST /api/module/:name/install`에 `instance_id`가 있을 때 그 인스턴스 `module_settings`), `instance_data_dirs`(같은 때), `server_executable`(요청 값, 없으면 모듈 `server_executable`), `initial_settings` 등 |
| `get_installed_version` | `GET /installed-version`, 데몬 초기화 시 backfill `mod.rs` | `validate`와 같은 config(`Supervisor::instance_call`: `server_executable`, `working_dir` 등). `server_executable`은 시작과 같이 `resolve_executable`로 정한다(인스턴스 경로, 옛 `module_settings.executable_path`, `working_dir` + 모듈 `server_executable` 순) |
| `[[queries]]`의 `function` | `POST /api/instance/:id/query/:name`(액션 `server.query:<name>`) → `Supervisor::query_instance` | `validate`와 같은 config(`Supervisor::instance_call`) + `args{입력 이름: 값}`(명령 입력과 같이 검사·기본값 채움, 숫자는 숫자로). 돌려줄 것: `{"success": true, "data": <JSON>}` 또는 실패 `{"success": false, "message": "..."}`. `data`가 없으면 `success`·`message`를 뺀 나머지를 data로 본다. 읽기만 해야 한다(감사에 남지 않고 챗봇·일반 사용자도 부른다) |
| `[status] players`의 함수 | 기동 중 1분 갱신, `GET /api/instance/:id/players`, 재연결 시 기준 명단 복구, 정지 직전 빈 명단 확인 | `working_dir`, 인스턴스 값. `[status]`의 상세 조회 조건에 맞을 때만 `players_detail`·`players_identity`를 더한다. 읽기만 한다. 주기 갱신에서는 게임에 명령을 보내지 않는다 |
| `backup_paths` | `[backup] hook = true`일 때 | `working_dir`, `extension_data`, 인스턴스 값, `backup_source`. `files`는 정지 상태이므로 현재 게임 파일을 확인한다. `settings`는 설정 변경 전후를 비교하므로 전달받은 설정을 쓴다. `running`은 실행 중인 서버가 쓰는 경로를 반환한다. 어떤 경로를 쓰는지 알 수 없으면 `success: false`, `error_code: server_running`을 반환한다. |
| `backup_snapshots` | 백업 목록·스냅샷 보관·복원·삭제 때 `[backup] snapshots = true`인 모듈 (`D:src/service/backup.rs`) | `backup_paths`와 같음 |
| `chat_send`의 함수 | `POST /api/instance/:id/chat`(액션 `server.chat`, 켜진 서버만) | `validate`와 같은 config(`Supervisor::instance_call`) + `chat_name`·`chat_text`(한 줄로 다듬은 값) |
| `functions` | 예약 함수. 데몬이 모듈이 구현한 함수 목록을 물을 때(`plugin::FUNCTIONS_QUERY`) | 없음 |

모듈의 `start` 함수는 모든 모듈에서 지워졌다(FUNCTIONS에 없음). non-managed 모드도 `get_launch_command`로 데몬이 직접 spawn한다 (`mod.rs`).

**`__example__lifecycle.py` 주석의 "함수 요약"과 다른 점**:
- `validate`를 "실패하면 시작 안 됨", `configure`를 "시작 전"에 부른다고 적는다. 실제로는 `POST /api/instance/:id/start`가 `validate`를 시작 전 점검으로 부르고(critical 문제만 막고, 점검이 실패하면 막지 않는다) 이어서 `get_launch_command`를 부른다. `configure`는 시작 때 부르지 않는다. `/managed/start`와 `/server/:name/start`를 직접 부르면 점검도 없다.
- `status`는 non-managed 인스턴스의 status API 요청 때만 호출된다. 모니터 루프는 PID 스냅샷만 본다.
- config에 `settings{}`가 항상 오지는 않는다. `instance_id`는 인스턴스 필드를 넣는 호출(`insert_instance_fields`, `D:src/supervisor/instance_config.rs`)에 들어가고, REST 접속값은 인스턴스에 따로 둔 값이 없어 다른 모듈 설정처럼 그 설정 이름으로 들어간다(0.1.14-beta.2). `settings{}`는 `configure`에만 들어가고, 그 외 함수에서는 `module_settings`가 **최상위로 펼쳐져** 들어간다(템플릿 주석은 `instance_id`가 항상 온다고 적는다).

### 2.4 함수 구현 매트릭스 (FUNCTIONS 딕셔너리 기준)

✔ = 디스패치 테이블에 있음, – = 없음.

| 함수 (데몬 호출 여부) | minecraft | palworld | zomboid | terraria | __example |
|---|---|---|---|---|---|
| get_launch_command (호출) | ✔ | ✔ | ✔ | ✔ | ✔ |
| stop (non-managed, stdin 없는 managed) | ✔ | ✔ | ✔ | ✔ | ✔ |
| status (non-managed만. 없으면 데몬이 추적 PID로 답한다) | ✔ | – | – | – | – |
| command (호출) | ✔ | ✔ | ✔ | – | ✔ |
| get_credentials (호출) | – | ✔ | – | – | – |
| validate (호출) | ✔ | ✔ | ✔ | ✔ | ✔ |
| configure (호출) | ✔ | ✔ | ✔ | ✔ | ✔ |
| read_properties (호출) | ✔ | ✔ | ✔ | ✔ | – |
| reset_properties (호출) | ✔ | ✔ | – | – | – |
| reset_server (호출) | ✔ | ✔ | ✔ | ✔ | – |
| reset_preview (호출) | ✔ | ✔ | ✔ | ✔ | – |
| read_lists (호출) | ✔ | – | – | – | – |
| accept_agreements (호출) | – | – | – | – | – |
| diagnose_log (호출) | ✔ | ✔ | ✔ | – | ✔ |
| list_versions (호출) | ✔ | – | ✔ | ✔ | – |
| get_version_details (호출) | ✔ | – | – | – | – |
| install_server (호출) | ✔ | ✔ | ✔ | ✔ | ✔ |
| get_installed_version (호출) | ✔ | – | – | ✔ | – |
| import_settings (호출) | ✔ | ✔ | ✔ | ✔ | ✔ |
| config_files (호출) | ✔ | ✔ | ✔ | ✔ | – |
| backup_paths (hook일 때 호출) | ✔ | ✔ | ✔ | ✔ | – |
| backup_snapshots (`[backup] snapshots`) | – | ✔ | ✔ | – | – |
| player_count (`[status] players`) | ✔ | ✔ | ✔ | ✔ | – |
| send_chat (`chat_send`) | ✔ | ✔ | – | ✔ | – |
| instance_commands (호출) | ✔ | – | – | – | – |

출처: 각 lifecycle의 최상위 `FUNCTIONS` 표.

**영향**:
- 데몬 초기화 때의 backfill(`get_installed_version`)은 함수 목록(`functions`)에 없는 palworld·zomboid에서 부르지 않는다.
- 목록에 없는 선택 함수(zomboid의 설정 초기화, palworld의 버전 목록 등)는 데몬이 부르지 않고 `not_supported`로 답한다(§2.2 `functions`). `status`만 예외로, 없으면 데몬이 추적 PID로 답한다.

### 2.5 공용 Python 유틸 (`<data_dir>/python-shared/`)

- `i18n.py`: `I18n(module_dir)`가 `locales/<lang>.json`을 읽는다. 언어는 `SABA_LANG`으로 정하고 기본값은 `en`이다. 점 표기 키와 `{{var}}` 보간을 지원한다.
- `daemon_rcon.py`: 모듈 공용 헬퍼다. 이름은 예전 `from daemon_rcon import ...` 줄을 살리려고 남겼고 RCON 소켓은 열지 않는다. HOST 통로 요청(stdin `daemon_stdin_command`, REST `daemon_rest`, RCON `daemon_rcon_command`), 루프백 중계, PID 확인·강제 종료, 설정값 조회·형 변환, 원자적 파일 저장(`atomic_write`), `run_lifecycle` 진입점이 들어 있다 (`D:modules/daemon_rcon.py`). RCON만 받는 모듈은 `daemon_rcon_command`로 정지 명령을 보낸다(RCON 정책).
  - `saba-core` 0.1.14-rc.3부터 다음 세 함수를 쓸 수 있다. `module_manifest(module_dir)`는 모듈 선언을 읽는다. `setting_fields(module_dir, version=...)`는 `version_matches(versions, version)`로 게임 버전에 맞는 필드를 고른다.
  - palworld(`PalworldRestClient`)는 `daemon_rest`를, minecraft·zomboid·__example은 공용 `daemon_stdin_command`와 PID 헬퍼 `is_process_alive`·`wait_for_exit`·`force_kill`을 쓴다 (`M:zomboid/lifecycle.py`).
  - `atomic_write(path, data)`(saba-core 0.1.10부터)는 같은 폴더의 고유 임시 파일(`.<이름>.*.tmp`)에 쓰고 fsync한 뒤 바꾼다. 원래 파일이 있으면 그 권한을 잇는다(Windows `ReplaceFileW`로 DACL, POSIX는 권한 비트). 격리된 모듈처럼 DACL을 옮길 권한이 없어 `ReplaceFileW`가 거부되면, 같은 폴더에 만든 임시 파일과 원래 파일의 소유자·DACL·무결성 표시와 EFS 암호화 여부가 똑같을 때만 `os.replace`로 바꾼다(둘 다 폴더 권한만 물려받은 경우. 무결성 표시 SACL의 자동 상속 제어 플래그 `AI`·`AR`은 비교하지 않는다: 데몬이 기존 하위 파일에 맞춘 상속 표시에는 없고 OS가 새 파일에 붙인 표시에는 있다, `_same_access`). 다르거나 폴더에 임시 파일을 만들 권한이 없으면(`PermissionError`) 원래 파일을 제자리에서 덮어쓴다(`_overwrite_in_place`: 파일의 권한·무결성 표시를 그대로 두고, 쓰다 실패하면 원래 내용으로 되돌린다). 모듈이 게임 설정 파일을 쓸 때 쓴다.
  - payload의 `rcon_port`와 `rcon_password`는 데몬 `/rcon` 핸들러가 무시한다. RCON 접속에는 데몬이 만든 `rcon.json` 값만 쓴다(RCON 정책).
- 공용 문구 `common_locales.json`(saba-core 0.1.11부터): `i18n.t`가 모듈 locales(지금 언어 → `en`)에 없는 키를 이 파일의 지금 언어 → `en`에서 찾는다. 정지·설치처럼 어느 게임에나 같은 문구(`messages.force_killed`, `errors.graceful_stop_unavailable`, `errors.install_failed`, 0.1.14-beta.2의 `errors.chat_failed`·`errors.extension_required` 등 18개, 10개 언어)를 모듈마다 두지 않는다. 모듈에 같은 키가 있으면 모듈 것이 앞선다.
- 0.1.11 공용 도우미 (모듈마다 따로 구현하던 것, `SINCE` `0.1.11-0`):
  - 설정 키 표: `setting_file_keys(module_dir)`, `settings_to_file(module_dir, settings, true=, false=)`(줄바꿈이 든 값은 `ValueError`: 다른 키를 만들어 낸다), `settings_from_file(module_dir, values, true=, false=, case_insensitive=)`(module.toml 타입대로, 모르는 참·거짓 표기는 뺀다), `format_setting`. 이름 ↔ 파일 키는 `[[settings.fields]] file_key` 한 곳이다.
  - `키=값` 설정 파일: `read_key_values(path, encodings=, case_insensitive=, first_wins=, strip_values=)`, `update_key_values(path, updates, encodings=, case_insensitive=, delete_empty=, write_encoding=)`. 바뀐 키만 고치고 주석·순서·줄바꿈 표기·인코딩(BOM 포함)을 지키며, 같은 키의 둘째 줄부터 지우고, 원래 인코딩으로 못 쓰는 값이면 UTF-8로 쓴다(`atomic_write`). 게임이 한 인코딩으로만 읽으면 `write_encoding`으로 그 인코딩(BOM 없이)으로 바꿔 쓴다. 값은 첫 `=` 뒤 그대로다(앞뒤 공백도 값이다). 인코딩 추측 기본 순서는 UTF-8 → cp949 → 시스템 로캘 → latin-1이고, 준 `encodings` 어느 것으로도 못 읽으면 `UnicodeDecodeError`를 내고 쓰지 않는다. 기존 파일과 결과 바이트가 같으면 파일을 교체하지 않는다. CRLF·LF·CR이 섞여 있어도 각 줄의 끝을 유지한다.
  - 정지: `graceful_stop(config, request, i18n, module_dir=)`가 모듈 `stop()`의 절차(§3.4: force면 그 PID만 강제 종료 → 아니면 `request()` → 요청할 길이 없으면 `graceful_stop_unavailable` → managed면 바로 반환 → `stop_timeout`만큼 기다린 뒤에만 강제 종료)다. 모듈은 저장 후 종료를 요청하는 방법만 넘긴다: `request_console(config, command)`(데몬 `/stdin`), `request_terminate(pid)`(POSIX SIGTERM), REST 등. `stop_timeout(config, module_dir)`는 인스턴스 값 → module.toml `[config] stop_timeout` → 30초, 상한은 `stop_call_limit - 30`(없으면 90).
  - 로그 진단: `load_diagnose_rules(module_dir)`, `diagnose_lines(lines, rules, i18n, message=, solution=)`, `tail_lines(path, limit)`(데몬이 `log_lines`를 주지 않는 non-managed용).
  - 설치: `progress(percent, message)`(stderr `PROGRESS:` 줄), `download(url, dest, on_progress=, timeout=, checksums=)`(sha1·sha256을 늘 계산하고 주어진 값과 다르면 `ChecksumMismatch`, `Content-Length`보다 적게 받고 끝나면 `IOError`. 받을 수 있는 만큼씩 읽어 조금씩 오는 응답도 전체 한도(timeout×10)에서 끊는다. `dest.part`에 받고 성공해야 dest로 바꾸므로 실패해도 dest에 있던 파일은 그대로다), `safe_extract(archive, dest, prefix=, strip_top=, keep_existing=)`(zip·tar. 모든 항목을 먼저 `safe_join`으로 검사해(`./` 같은 표기는 정규화해 `keep_existing`과 비교한다) 하나라도 밖으로 나가면 아무것도 풀지 않는다. 장치 항목은 풀지 않는다. 심볼릭 링크는 상대 경로로 dest 안을 가리킬 때만 POSIX에서 파일을 다 쓴 뒤 만들고, 다 만든 뒤 실제 경로가 dest 밖이면 지운다. tar 하드 링크는 푼 대상을 복사한다. zip은 CRC를 먼저 본다).
- 0.1.14 공용 도우미 (세 모듈이 따로 갖던 것, `SINCE` `0.1.14-0`):
  - `setting_defaults_to_file(module_dir, true=, false=)`: 새 서버의 설정 파일 값. `[[settings.fields]]` 중 `file_key`와 `default`가 둘 다 있는 칸을 파일 표기로 바꾼다(`settings_to_file`과 같은 규칙). 기본값은 module.toml 한 곳에만 둔다.
  - `stop_command(module_dir)`: 콘솔 정지 명령. module.toml `[config] stop_command`, 없으면 데몬과 같은 `stop`.
  - `delete_paths(paths, root=)`: 초기화로 지울 파일·폴더를 지우고 `(지운 것, ["이름: 오류"])`를 돌려준다. 심볼릭 링크는 링크만 지운다(Windows 정션은 `rmtree`가 거절해 오류로 센다). 없는 것은 건너뛰고, 읽을 수 없는 것(`lstat` 권한 오류)은 '없음'이 아니라 오류로 센다.
  - `chat_reply(send, i18n)`: 모듈 `send_chat()`의 답. `send()`가 예외를 내거나 `success:false`를 주면 문구 `errors.chat_failed`(`{{error}}`, 0.1.14-beta.2부터 공용 문구에 있다)로 실패를 돌려준다. `PathOutside`는 그대로 올린다.
- 0.1.14-beta.2 공용 도우미 (모듈·익스텐션이 따로 갖던 것, `SINCE` `0.1.14-beta.2`):
  - 원격 접속: `rcon_access(config)`는 관리형 시작을 끈 서버(`managed: false`)에 데몬이 준 RCON 접속 정보 `(포트, 비밀번호)` 문자열 쌍, 그 밖에는 `None`. `remote_access_values(module_dir, config=None)`는 module.toml `[remote_access]`가 정한 `{게임 설정 파일 키: 값}`(`forced` + `rcon_access`가 있으면 `rcon.on`과 포트·비밀번호, 없으면 `rcon.off`). `enforce_remote_access(module_dir, config, current, update)`는 실행 전에 파일에서 읽은 `current`와 다른 값만 `update(바뀔 값)`으로 쓰고 쓴 값을 돌려준다(파일에 없는 키는 빈 값으로 본다). 설정 저장·첫 설치·실행 전이 모두 이 값을 쓴다.
  - Java: `auto_heap_mb()`는 메모리 설정을 비운 Java 서버의 힙 크기(MB). `SABA_HOST_MEMORY`로 정한다: 8G, PC − 1.5GB가 8G 미만이면 4G, 4G 미만이면 PC − 1.5GB, 최소 2G, 모르면 8G. `java_release_major(java_home)`는 JRE 폴더 `release` 파일의 `JAVA_VERSION` 주 버전(`1.8.0_462` → 8, 모르면 0. 실행하지 않는다).
  - `diagnose_log(config, module_dir, i18n, *, files=None)`: 모듈 `diagnose_log()`의 절차. 데몬이 준 `log_lines`가 있으면 그것, 없으면 `files`(모듈이 계산한 경로), 그다음 module.toml `[launch] diagnose_files`(서버 폴더 기준) 가운데 줄이 있는 첫 파일의 끝부분을 `[[diagnose]]` 규칙에 맞춘다. `{success, issues, lines_analyzed}`.
  - `extension_required(i18n, *익스텐션 id)`: 필요한 익스텐션이 없거나 꺼져 있을 때의 답(`error_code: "extension_required"`, `missing_extensions`, 공용 문구 `errors.extension_required`).
  - `list_dir(path)`: 폴더 항목 이름(정렬). 없는 폴더는 빈 목록, 읽지 못하는 폴더는 `OSError`(빈 폴더로 보고 넘어가지 않는다).
  - `fetch_json(url, *, timeout=15, user_agent="saba-chan")`: url의 JSON 응답. HTTP 오류·연결 실패·JSON이 아닌 답은 예외 그대로 올린다.
  - `extension_data_dir(extension_id)`: 익스텐션이 받은 파일을 두는 폴더 `SABA_EXTENSION_DATA_ROOT/<id>`(03 §익스텐션 데이터 폴더). 환경 변수가 없으면 `EnvironmentError`.
- 0.1.14-beta.4 공용 도우미 (모듈이 따로 갖던 것, `SINCE` `0.1.14-beta.4`):
  - `setting_default(module_dir, name)`: 설정 칸의 기본값(`[[settings.fields]] default`, 없으면 `None`). 코드에 기본값을 다시 적지 않는다.
  - `player_capacity(config)`: `player_count()`의 가벼운 답. 설정 `max_players`(`config_value`)가 양의 정수면 `{success:true, max}`, 아니면 `{success:true}`. 1분 갱신(`players_detail` 없음)에 게임에 묻지 않는 모듈이 그대로 돌려주고, 목록 답에도 `max`를 같은 규칙으로 싣는다.
  - `java_heap(value)`: 메모리 설정 → JVM 힙 크기. 크기 단위가 붙은 값(`4G`·`1024M`·`512K`)은 그대로, GB 숫자는 `G`(소수는 `M`: 0.5 → `512M`), 비었거나 읽을 수 없으면 `auto_heap_mb()`. `COMPACT_OBJECT_HEADERS`는 Java 25 이상에 넣는 `-XX:+UseCompactObjectHeaders`(JEP 519).
  - `safe_name(name)`: 사용자가 정한 이름(서버·월드·파일)이 한 단계 경로 조각인지. 빈 값, 구분자·드라이브 `:`·Windows가 받지 않는 글자(`<>"|?*`)·제어 문자, Windows가 잘라 내는 끝 공백·점(`.`·`..` 포함)이 있으면 `False`. 여러 단계 이름은 조각마다 본다. 경로를 합칠 때는 그다음 `safe_join`이 루트 밖으로 나가지 않는지 본다.
  - `load_extension(i18n, extension_id)`: 모듈이 쓰는 익스텐션 패키지 `extensions.<id>`(`-`는 `_`)를 `(패키지, None)`으로 돌려준다. 없거나 꺼져 있으면(import 가드의 `ModuleNotFoundError`) `(None, extension_required 답)`. 익스텐션 안의 다른 import 실패는 그대로 올린다(익스텐션 고장을 '없음'으로 덮지 않는다).
- 배포: 데몬 실행 파일에 공용 파일이 들어 있다. 첫 lifecycle 실행 때 데몬 전용 `<data_dir>/python-shared/`에 쓴다. 이 경로만 공용 유틸리티의 import 경로로 쓴다. 모듈 폴더는 `PYTHONPATH`에 넣지 않는다. 적합성 키트의 `--shared-libs`에는 `<data_dir>/python-shared/`를 지정한다.

**경로 도우미와 SDK 버전 (0.1.10)**

`daemon_rcon.safe_join(root, *parts)`는 이름 조각을 합친 실제 경로가 `root` 안이면 `Path`로 돌려준다. 절대 경로, 드라이브, `..`, 구분자가 든 이름 조각과 루트 밖으로 나가는 링크는 `PathOutside`다. `run_lifecycle`은 이 예외를 `{success:false, error_code:"module_path_outside", message, path}`로 바꾼다.

`daemon_rcon.py` 머리의 `SINCE`가 공용 SDK 이름의 최소 버전 표다. 모듈이 쓰는 상수(`COMPACT_OBJECT_HEADERS`)와 `i18n`의 이름도 같은 표에 넣는다.

| 공개 이름 | 처음 제공한 코어 버전 |
|---|---|
| `i18n.I18n` | `0.1.1` |
| `daemon_stdin_command` | `0.1.2` (릴리스 커밋 기준) |
| `is_process_alive`, `wait_for_exit`, `force_kill` | `0.1.2` (릴리스 커밋 기준) |
| `config_value`, `load_setting_types`, `coerce_setting`, `run_lifecycle` | `0.1.2` (릴리스 커밋 기준) |
| `loopback_exchange`, `loopback_http` | `0.1.8` (릴리스 커밋 기준) |
| `safe_join`, `atomic_write` | `0.1.10` |
| `PathOutside` | `0.1.10` |
| `daemon_rest` | `0.1.10` |
| `daemon_rcon_command` | `0.1.12` |
| `setting_file_keys`, `format_setting`, `settings_to_file`, `settings_from_file`, `read_key_values`, `update_key_values`, `stop_timeout`, `request_console`, `request_terminate`, `graceful_stop`, `load_diagnose_rules`, `diagnose_lines`, `tail_lines`, `progress`, `download`, `ChecksumMismatch`, `safe_extract` | `0.1.11-0` (0.1.11 미리보기부터 받도록 `-0`) |
| `setting_defaults_to_file`, `stop_command`, `delete_paths`, `chat_reply` | `0.1.14-0` |
| `rcon_access`, `remote_access_values`, `enforce_remote_access`, `auto_heap_mb`, `java_release_major`, `diagnose_log`, `extension_required`, `list_dir`, `fetch_json`, `extension_data_dir` | `0.1.14-beta.2` |
| `setting_default`, `player_capacity`, `java_heap`, `COMPACT_OBJECT_HEADERS`, `safe_name`, `load_extension` | `0.1.14-beta.4` |

이력 근거: 공개 태그 `test23`(`f493b78e`, 코어 `0.1.1`)에 `i18n.I18n`이 있다. 기존 통신·설정·프로세스 함수는 `97db8a0e`(`0.1.2` 릴리스 커밋)에 있다. 루프백 함수는 `1862c5c0`(`0.1.7` 릴리스 커밋)에는 없고 `77333cab`(`0.1.8` 릴리스 커밋)에 있다. 공개 origin에는 `test`~`test23` 태그만 있다. 따라서 `0.1.2`·`0.1.8` 값은 릴리스 커밋에 근거한 보수적 값이며 최초 공개 배포 태그로 확정한 값은 아니다.

`saba_audit.py`는 `daemon_rcon`·`i18n`의 import와 별칭 사용을 표와 비교한다. 선언이 없거나 낮으면 `sdk_version` finding으로 실패하며 함수 이름·현재 선언·필요 버전을 알린다. 버전은 SemVer 순서로 비교한다: 미리보기 꼬리표도 조각마다 견주므로 `0.1.14-beta.2` 선언은 `0.1.14-beta.4` 이름을 쓰지 못한다(`-0`은 그 판의 모든 미리보기보다 앞선다). 모듈은 `[module.dependencies] saba-core = ">=<버전>"`으로 최소 버전을 선언한다. 범위·상한은 지원하지 않는다. 익스텐션 감사의 기존 호환성은 manifest의 코어 의존성도 같은 방법으로 읽어 유지한다.

데몬·CLI 감사는 Rust가 TOML 선언을 읽어 검사기에 넘긴다. 데몬이 쓰는 Python은 3.11 이상이다(01 §Python). 단독 `saba_audit.py`로 `module.toml`을 읽으려면 `tomllib`이 필요하다. Python 3.10에서 이 단독 실행은 명확히 실패하며 `saba-core module audit` 사용을 안내한다. 선언 누락 finding으로 잘못 바꾸지 않는다.

`daemon_stdin_command`, `daemon_rest(instance_id, method, path, *, body=None, timeout=10)`, `daemon_rcon_command(instance_id, command, *, timeout=10)`는 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)의 HOST 통로만 쓴다. 대상은 인자로 받은 `instance_id`가 아니라 데몬의 호출 문맥이다. `SABA_HOST_DIR`이 없으면 `no_host` `ConnectionError`다. HOST 실패는 `error_code` 속성이 있는 `ConnectionError`다. 격리 실행(확인되지 않은 모듈)에서는 자기 인스턴스의 `daemon_rest`만 되고 `daemon_stdin_command`·`daemon_rcon_command`는 `op_not_allowed`다.

기존 `run_lifecycle`의 최초 제공 버전은 올리지 않는다. 0.1.10부터 `PathOutside`를 별도로 바꾸고, 일반 함수 예외에 `module_exception`을 넣는다. 결과 직렬화 실패에는 `module_bad_output`으로 답하며 종료 코드 0을 유지한다.

---

## 3. Managed Process 모델

### 3.1 두 가지 실행 경로

시작 경로는 데몬이 고른다. `POST /api/instance/:id/start`가 `Supervisor::uses_managed_start`(인스턴스 설정 `managed_start`, 없으면 managed)로 경로를 정하고, 시작 전 점검(§2.3 `validate`)을 거쳐 아래 둘 중 하나를 부른다 (`D:src/ipc/handlers/server.rs`, `D:src/supervisor/mod.rs` `uses_managed_start`). GUI는 이 경로만 부른다 (`D:saba-chan-gui/src/api/createApi.ts`).

| | managed | non-managed |
|---|---|---|
| 엔트리 | `Supervisor::start_managed_server` | `Supervisor::start_server` |
| 사전 검사 | 같다(`Supervisor::plan_start`): 중복 실행 방지(managed_store와 tracker PID 생존 확인, 죽은 tracker 항목은 지운다), 모듈 의존성·지원 OS, 필수 익스텐션(`extension_required`), 포트 충돌, 시작 중 표시(`StartGuard`), extension `server.pre_start` hook | (왼쪽과 같다) |
| spawn | `ManagedProcess::spawn_with_runner`(러너가 10초 안에 `runner.json`을 쓰지 못하면 러너와 그 자식을 끝내고 시작 실패). saba-runner가 없으면 시작하지 않고 `RunnerMissing`(422 `runner_missing`)으로 거절한다 (`supervisor/start.rs` `start_managed_server_inner`) | `TokioCommand` — stdio 모두 `null`, 콘솔 없음 |
| 추적 키 | `tracker.track(instance.id, pid)` | `tracker.track(instance.id, pid)` (`mod.rs`) |
| PID 영속화 | `<instances>/.saba-state/<id>/managed.pid`, runner면 `<instances>/.saba-state/<id>/run/` (`InstanceStore::state_dir`. 인스턴스 폴더는 서버와 격리 실행도 쓰므로 그 안의 기록은 믿지 않는다. 인스턴스를 지우면 함께 지운다). 예전 배치(`<instance_dir>/managed.pid`·`run/`)는 처음 시작 때 한 번만 옮겨 받는다(`Supervisor::adopt_legacy_records`): `managed.pid`는 이름만 바꿔 옮기고(파일 시각 유지), 예전 자리에 `runner.json`이 있으면 그 러너가 끝날 때까지 예전 자리에서 읽는다는 표시 `<id>/legacy-run`을 둔다(`InstanceStore::runner_home`. 다시 붙지 못하거나 서버를 새로 띄우면 지우고, 인스턴스 폴더의 예전 `run/`에서 러너가 남긴 파일과 빈 폴더를 치운다, `clear_run_dir`. 링크는 따라가지 않는다. 러너가 이미 끝난 예전 `run/`은 옮겨 받을 때 치운다). 다 옮기면 `.saba-state/legacy-adopted`를 남기고, 그 뒤로는 예전 자리의 PID 기록을 보지 않는다(이 표시가 있는 PC를 예전 버전으로 되돌려 서버를 띄운 뒤 다시 올리면 그 서버에는 다시 붙지 않는다) | 없음 |
| 자격증명 동기화 | `rest_credentials.rest_password` → `[protocols.rest] password_setting` 설정 | 없음 |

- 필수 익스텐션은 두 경로 모두 검사한다: 모듈 `[install] requires_extensions`와 인스턴스 `required_extensions`의 합 중 꺼졌거나 설치되지 않은 것이 있으면 `{success:false, error_code:"extension_required", missing_extensions}`로 거절한다(`effective_required_extensions`, 0.1.14-beta.2부터 managed도).
- 핸들러 쪽 준비(작업 잠금, 포트 확인 리스너 기다리기, 비밀번호 채우기, API 시작 기록, 익스텐션 상태 캐시 비우기)도 두 경로가 같다(`server.rs` `launch`). 작업 기록은 `server::start`가 한 줄 남긴다.
- 두 경로 모두 인스턴스 ID로 추적하므로 모니터·포트 충돌 검사·정지·상태가 같은 키를 쓴다.
- **확인되지 않은 모듈의 실행 대상 (Windows, bubblewrap으로 격리하는 리눅스)**: `get_launch_command`가 돌려준 `program`은 두 경로 모두 띄우기 전에 검사한다(`Supervisor::guard_launch`, `sandbox::check_launch`). 신뢰 표시가 `verified`인 모듈은 검사하지 않는다.
  - 허용: 실제 경로(링크·`..`를 푼 것)가 인스턴스 폴더나 사용자가 정한 서버 폴더(`working_dir`) 안에 있는 파일. 모듈이 돌려준 `working_dir`은 허용 위치로 쓰지 않는다.
  - 경로가 있는 상대 `program`은 데몬 폴더가 아니라 모듈이 돌려준 `working_dir` 기준으로 풀어 검사하고, 검사한 그 절대 경로로 띄운다.
  - 허용: 경로 없는 `java`·`javaw`(런타임 종류 표 `sandbox::RUNTIME_KINDS`의 실행 파일 이름), 그리고 사용자가 정한 런타임 경로 설정(모듈이 설정 필드에 `runtime`으로 선언한 것, 예: minecraft `java_path`. 인스턴스 `user_settings`에 있고 로컬 드라이브 절대 경로인 것, `ModuleMetadata::user_runtime_paths`)이 가리키는 그 런타임 실행 파일. 인스턴스 `user_settings`는 사용자가 직접 정한 `module_settings` 키다: 만들 때 보낸 값이 모듈 기본값(`{instance_dir}`을 바꾼 값 포함)·고른 프리셋과 다를 때, 설정 저장(`PATCH`)에서 값이 바뀐 키만 기록하고, 게임 파일에서 읽어 온 값(`import_settings`)은 기록에서 뺀다. 원격(디스코드·챗봇)은 런타임 경로 설정을 바꿀 수 없다(05 문서 액션 원격 규칙). 이 기록이 생기기 전에 만든 인스턴스는 `user_settings`가 비어 있어, 사용자가 정한 런타임 경로도 데몬의 `JAVA_HOME`·PATH JDK가 아니면 `launch_outside_instance`가 된다(기본값과 구별할 수 없어 자동으로 옮기지 않는다). 서버 설정에서 Java 경로를 다시 골라 저장하면 기록된다(값이 바뀐 저장만 기록하므로 같은 경로면 한 번 비워 저장한 뒤 다시 고른다. 오류 문구도 다시 고르라고 안내한다). 실행 대상·인자 파일 검사는 모듈이 준 경로가 로컬 드라이브 절대 경로가 아니면 파일 시스템에 묻지 않고 거부하거나 건너뛴다(`plain_local_path`). 인자는 그대로, `@파일`, `-옵션=값`·`-옵션:값`의 값, 그리고 Windows에서는 `;`로 나눈 경로 목록(클래스 경로 `-cp a.jar;b.jar`, `-Djava.class.path=…`)의 항목마다 본다(`sandbox::argument_files`). Java가 인자처럼 읽는 것도 같이 본다: `env_vars`의 `JAVA_TOOL_OPTIONS`·`JDK_JAVA_OPTIONS`·`_JAVA_OPTIONS`, `CLASSPATH`(경로 목록), 그리고 인자·이 변수들이 가리키는 인자 파일(`@파일`, `-XX:VMOptionsFile=파일`)의 내용(한 단계만. 로컬 경로가 아니거나 1 MiB를 넘거나 읽지 못하면 막는다)(`sandbox::indirect_arguments`). 낱말은 Java처럼 나눈다: 따옴표(`"`·`'`)는 낱말 중간에서도 벗기고, 따옴표 안 `\`를 이스케이프로 보는 규칙과 글자 그대로 보는 규칙 둘 다로 나눈 낱말을 모두 본다(`java_tokens`). 폴더·와일드카드(`-cp .`, `lib\*`)는 인스턴스 폴더 안이면 막지 않는다: 확인되지 않은 모듈이 서버 폴더에 둔 코드는 서버로 돌 수 있다(§2.1 격리 범위, 게임 서버는 격리하지 않는다). 데몬의 `JAVA_HOME`·PATH가 가리키는 JDK의 `bin/java(w)`도 인정한다(§2.1의 읽기를 주는 런타임과 같은 판정, `sandbox::daemon_runtimes`).
  - 모듈이 돌려준 `env_vars`의 `PATH`·`PATHEXT`(대소문자 무시)는 버린다. 경로 없는 `java`는 데몬의 PATH로 찾는다.
  - 거부: 셸·스크립트 호스트(`cmd`, `powershell`, `wscript`, `mshta`, `rundll32`, `regsvr32` 등)와 `.bat`·`.cmd`·`.ps1`·`.vbs` 같은 스크립트는 어디 있든 거부한다.
  - 거부하면 `{success:false, action_required:"launch_outside_instance", message, file}`를 돌려준다.
  - 실행 인자가 가리키는 파일(인자 그대로, `@파일`, `-옵션=파일`·`-옵션:파일`, 상대 경로는 작업 폴더 기준)도 로컬 드라이브 경로여야 한다. 아니면 `launch_outside_instance`다.
- **서버 폴더의 낮은 수준 표시 걷기 (Windows)**: 격리 실행에 쓰기를 준 폴더에는 낮은 수준 표시가 붙고, 그 안에 받은 서버 파일(Java 등)도 표시를 상속한다. 낮은 수준 표시가 걸린 실행 파일로 띄운 프로세스는 낮은 무결성으로 돌아 뜨지 못한다(예: `0xC0000135`, `0xC0000022`). 프로세스 수준은 실행 파일의 표시만 따르므로, 데몬은 서버를 띄우기 전에(모듈이 띄우든 익스텐션 시작 훅이 띄우든, 모든 실행이 지나는 `sandbox::guard_launch_for`에서) 신뢰 표시와 상관없이 인스턴스 폴더와 사용자가 정한 서버 폴더, 그 아래 폴더의 실행 파일(`.exe`·`.com`, 대소문자 무시) 중 낮은 수준이 걸린 것에 중간 수준 표시를 직접 붙인다(`sandbox::restore_server_folders` → `appcontainer::clear_low_labels`). 띄울 파일 자체가 그 폴더 안에 있으면 확장자와 상관없이 그 파일도 덮는다(확장자가 다른 PE도 Windows가 띄운다, `appcontainer::clear_low_label_of`). 직접 붙인 표시는 상속받은 표시보다 앞에 와서 그 파일의 수준이 되고, 위 폴더 표시가 다시 퍼져도 남는다. 폴더와 다른 파일의 표시는 그대로 둔다: 폴더 표시를 걷으면 모든 하위 파일에 상속 계산이 퍼지고 다음 격리 실행이 다시 붙이며 또 퍼져, 큰 서버 폴더(파일 4만 개)는 시작마다 수십 초가 걸렸다. 그래서 격리된 모듈은 서버 설정 파일 등을 계속 쓸 수 있고, 중간 수준이 된 실행 파일은 낮은 수준 프로세스가 고치지 못한다(지우고 새로 만든 파일은 상속 표시를 받아 다음 시작 때 다시 덮인다). 0.1.6까지 격리되어 표시가 남은 폴더도 다음 시작 때 고쳐진다. 덮기부터 서버 프로세스를 띄울 때까지는 격리 실행이 권한을 주지 못하게 잠근다(`sandbox::LaunchGate`, 격리 실행은 권한을 주기 전에 같은 잠금을 잡는다). 한 폴더에서 실패해도 나머지를 마저 보고, 낮은 수준이 걸린 실행 파일을 덮지 못했거나 그 표시를 읽지 못했거나 폴더 목록을 읽지 못했으면(실행 파일이 남았는지 알 수 없다) 띄우지 않고 `{success:false, action_required:"server_folder_label", file, detail}`을 돌려준다. 볼륨이 파일 보안 정보를 두지 않으면(FAT·exFAT, `GetVolumeInformationW`에 `FILE_PERSISTENT_ACLS` 없음) 표시가 있을 수 없으므로 넘어간다. 걷기는 실제 경로(`canonicalize`, `\\?\` 긴 이름)에서 시작하고, 각 경로를 열 때 `GetFinalPathNameByHandleW` 결과와 비교해 중간 폴더가 정션이면 고치지 않는다(`\\?\` 머리·짧은 이름(8.3)·대소문자·끝 구분자는 같게 본다, `appcontainer::same_final_path`). 링크가 아닌 재분석 지점(목록의 속성으로 거른다)은 실행 파일이 아니어도 열어 보고(압축(WOF)·중복 제거 파일·폴더는 보통처럼 다룬다), 폴더 자체나 그 아래 파일·폴더가 동기화 폴더(OneDrive 등)의 클라우드 파일(재분석 태그 `0x9000_?01A`)이면 실행 파일 여부와 상관없이 막되 `action_required: "server_in_sync_folder"`(file은 그 파일)로 알린다. 사용자 결정으로 동기화 폴더 아래 서버는 지원하지 않는다(폴더를 옮기라고 안내).

**잠금**: `launch`는 비밀번호 자동 생성 때만 write lock을 잡고, `start_managed_server`는 검사·준비·등록 때만 락을 짧게 잡는다. 익스텐션 hook, `get_launch_command`, 프로세스 띄우기는 락 밖에서 한다 (`D:src/ipc/handlers/server.rs` `launch`).

### 3.2 상태와 종료 판정

- `state_machine.rs`는 지워졌다.
- 데몬이 노출하는 "상태"는 다음과 같다.
  - managed: `running`/`stopped` 두 값이다. `watch::channel<bool>`의 `is_running()`으로 정한다 (`mod.rs`).
  - non-managed: 모듈 `status()`가 돌려준 문자열을 그대로 쓴다. Python이 실패하면 `"unknown"`이다.
  - extension hook `server.status`가 `handled: true`를 돌려주면 그 결과가 우선한다.
- managed 서버가 끝나면 `judge_exit`가 `user_stop` / `crash` / `start_failed` / `in_game_stop` / `unknown_exit`로 가르고 기록한다 (`D:src/supervisor/exit.rs`). 이력은 `GET /api/instance/:id/events`로 본다. 이력은 인스턴스 폴더의 `exit-events.json`에도 저장해서 데몬을 다시 켜도 남는다.
- `ProcessTracker`(`D:src/supervisor/process.rs`)는 PID와 시작 시각만 기록한다(`track`, `track_since`, `replace_pid`, `untrack`). 강제 종료는 `ManagedProcess::force_kill`(서버와 runner 모두 `force_kill_tree`)이다. 서버·runner·플러그인 Python을 강제로 끝내는 길(`force_kill`, 비관리 서버, 실행 중인 인스턴스 삭제, 포트가 겹친 자동 감지 서버, 시간 초과한 플러그인 실행)은 모두 `process::force_kill_tree` 하나를 쓴다. 끝내는 단위: Windows는 `taskkill /F /T`의 프로세스 트리다(runner 없이 띄운 런처형 서버(PalServer.exe)도 실제 서버가 남지 않는다. 트리에서 떨어진 손자는 Job Object를 쥔 쪽이 끝낸다: runner의 서버 Job, 플러그인 실행기의 Python Job). Unix는 그 PID가 이끄는 프로세스 그룹 전체와 그 PID다: runner(pipe 모드)와 의사 콘솔의 서버(pty 모드), 플러그인 Python은 그룹 리더로 뜨므로 런처 스크립트(PalServer.sh)가 띄운 실제 서버도 남지 않는다. 그룹 리더가 아닌 프로세스(runner 없이 띄운 서버)는 그 PID 하나만 끝나고, 데몬 자신의 그룹은 건드리지 않는다. `force_kill_pid`는 그 PID 하나만 끝낸다(업데이트 때 GUI를 닫는 `close_guis`는 GUI가 띄운 데몬·업데이터를 남겨야 한다).

### 3.3 콘솔 캡처와 로그 파싱 (`managed_process/mod.rs`)

- **링 버퍼**: `LogBuffer`. 기본 10,000줄. 단조 증가하는 `id`를 붙여 `get_since(id)`와 `get_recent(n)`으로 폴링한다. IPC는 조회와 SSE 스트림을 지원한다. `console_snapshot`은 한 번 잠가 세대와 해당 줄을 함께 읽는다.
- **stdout/stderr 리더**: 각각 tokio task로 줄 단위로 읽는다. stderr 줄은 레벨이 Info로 파싱되더라도 **Warn으로 올린다**.
- **콘솔 인코딩**: 줄마다 UTF-16LE인지 UTF-8인지만 가린다(`saba_runner::Lines`). 코드 페이지(CP949 등)로는 바꾸지 않으므로 그 밖의 인코딩은 대체 문자로 깨진다. 모듈은 서버가 콘솔에 UTF-8로 찍게 한다(minecraft는 `-Dstdout.encoding=UTF-8`).
- **레벨 파싱**: `parse_log_level(line, log_pattern)`이 `(?P<level>)` 캡처를 매핑한다.
  - ERROR/FATAL → Error, WARN/WARNING → Warn, DEBUG/TRACE → Debug, 그 외 → Info.
  - 패턴이 없거나 매치되지 않으면 Info다.
  - 정규식이 틀리면 warn 로그를 남기고 패턴 없이 동작한다.
  - zomboid 패턴의 `LOG` 같은 값도 Info가 된다.
- **디스크 영속화**: 직접 실행이면 `<instance_dir>/logs/console.log`에 append한다. 포맷은 `[datetime] [source/level] content`이다. 10MiB가 되면 파일을 교체하고 2개(`.1`, `.2`)를 보관한다. 기록 대기열 512줄 중 서버 출력은 최대 256줄을 사용한다. 나머지는 명령과 시스템 안내를 위해 남긴다. 출력 한도에 이르면 콘솔 잠금을 풀고 최대 2초 기다린다. 대기 시간이 지나거나 기록 전송에 실패하면 디스크 기록을 중단하고 콘솔에 한 번 경고한다. 메모리 콘솔은 계속 갱신한다. saba-runner로 띄우면 runner가 `<instance_dir>/logs/sessions/<시각>.log`에 쓰고, 기본 20개(`log_sessions_keep`)를 남긴다 (`managed_process/runner.rs` `prune_sessions`). runner는 줄을 모았다가 0.1초마다 파일로 내리고, 파일이 32MiB(`saba_runner::SESSION_LOG_MAX_BYTES`)를 넘게 되면 `<시각>.log.1`로 넘기고 같은 이름으로 새로 쓴다(앞 조각은 `.1`~`.3`, `SESSION_LOG_PIECES`. 더 오래된 조각은 지운다). 데몬은 한 번에 최대 256KiB씩 읽는다. 파일이 바뀌었는지 확인할 때 열린 파일과 현재 경로의 크기, 수정 시각, 생성 시각을 비교한다. 종료 신호를 받은 뒤에도 이전 파일의 끝과 새 파일을 모두 읽는다(`Follow::run`). 서버를 켤 때 지난 세션은 앞 조각까지 한 묶음으로 세어 개수와 합친 크기 512MiB(`SESSION_LOGS_MAX_BYTES`)에 맞게 오래된 것부터 지운다. 가장 최근 세션은 크기 때문에 지우지 않는다(개수로만 지운다).
- **데몬 재시작 시 재부착**: `initialize → reattach_orphaned_managed` (`mod.rs`).
  - saba-runner가 쥔 서버면 `attach_runner`가 콘솔 기록, stdin, 종료 코드를 그대로 다시 잡는다 (`managed_process/runner.rs`).
  - `runner.json`의 `format`(러너 형식 번호, 없으면 0)은 `ManagedProcess::runner_format`에 남는다. 코어 교체 판정이 쓴다(01 §4.3 7).
  - 기록한 PID가 아직 그 프로세스인지는 살아 있는지에 더해 시작 시각으로 본다(`process::is_same_process`): 기록한 때(runner는 `runner.json`의 `started_at`, `managed.pid`는 파일 수정 시각)보다 10초 넘게 늦게 시작한 프로세스는 재부팅 뒤 같은 PID를 받은 다른 프로세스로 보고 붙지 않는다(정지할 때 그 프로세스를 끄지 않게). 시작 시각을 읽지 못하면 살아 있는지만 본다.
  - runner가 없고 `managed.pid`의 PID만 살아 있으면 `create_reattached_stub`을 만든다. 이 스텁은 디스크 로그를 로드하고, 5초마다 PID 생존을 폴링하며, **stdin을 쓸 수 없고 새 출력도 받지 못한다** (`managed_process/mod.rs`).
- **disk fallback**: 관리 프로세스가 없으면 `console.rs`의 `ConsoleSource::read`가 가장 최근 디스크 로그(세션 로그 또는 `console.log`)를 읽는다. `since`는 무시한다. `disk=seen`을 받으면 본문을 생략한다. 콘솔 복원과 지난 로그 조회는 `managed_process/log_file.rs`에서 파일 끝부터 필요한 줄만 읽는다. 복원은 마지막 4MiB로 제한하며 시작점에서 잘린 줄을 제외한다. 러너의 세션 로그에는 러너가 쓰는 서버 출력·러너 안내 말고도 데몬이 콘솔에 넣는 줄(보낸 명령 `[INPUT/INFO]`, 크래시 안내 같은 `[SYSTEM/…]`)을 데몬이 한 줄씩 덧붙인다(`LogBuffer::append_own`. 따라 읽기는 자기가 덧붙인 줄을 되읽으면 버린다, `take_own`). 그래서 서버가 꺼진 뒤와 데몬이 다시 붙은 뒤에도 같은 줄이 보인다(보낸 사람 `by`는 남지 않는다). 다시 붙었다는 안내는 덧붙이지 않는다.
- **log follower**: 익스텐션이 `server.pre_start`에서 `log_follower{program,args,working_dir,interactive,strip_prefix,env_vars}`를 돌려주면 `spawn_log_follower`(읽기 전용) 또는 `spawn`(양방향)으로 그 프로세스를 managed_store에 등록한다. 종료 판정 대상은 아니다 (`mod.rs`).

### 3.4 콘솔 입력, 정지, 강제 종료

- `POST /api/instance/:id/stdin`의 `command` 또는 `line`을 원문 한 줄로 처리한다. 입력 기록에는 표시용 문구를 남긴다. 게임이 입력을 되풀이하면 그 줄은 다시 기록하지 않는다(`LogBuffer::take_echo`, 리눅스 테라리아 등. 클라이언트는 보낸 명령을 이미 보인다).
- **managed stop** (`mod.rs`):
  1. `force`이면 `force_kill`을 한다.
  2. 모듈이 `[config] stop_signal = "interrupt"`이면 `ManagedProcess::interrupt`로 Ctrl+C를 보낸다(`managed_process/mod.rs`). saba-runner가 띄운 서버는 러너의 stdin 포트에 첫 줄 `<토큰> interrupt`(`saba_runner::interrupt_request`)로 연결해 부탁하고, 러너가 `ok` 또는 `error: 까닭` 한 줄로 답한다(5초 안). 러너는 파이프 서버면 Windows에서 서버의 창 없는 콘솔에 잠깐 붙어(`AttachConsole`) `CTRL_C_EVENT`를 보내고(러너 자신은 무시, 원래 콘솔로 돌아가지 않는다), unix에서 서버 PID에 SIGINT를 보낸다. 의사 콘솔(`console = "pty"`) 서버면 입력에 0x03을 넣는다. 러너는 `CREATE_NEW_PROCESS_GROUP`으로 떠 Ctrl+C가 꺼진 상태를 물려주므로, 파이프 서버를 띄우는 동안만 켠다(`SetConsoleCtrlHandler(NULL, FALSE)`). 런처가 남긴 진짜 서버를 따라가면 그 PID로 보낸다. 러너 없이 띄운 서버는 unix에서만 데몬이 SIGINT를 보낸다. 보내지 못하면(옛 러너는 답 없이 닫는다) 경고를 남기고 다음 길(3·4번)로 넘어간다. 보냈으면 5번처럼 기다린다. 켜지는 중이면 3번처럼 준비 문구까지 들고 있다가 보낸다(Ctrl+C 저장 처리기도 준비 뒤에야 붙는다). 테스트 `normal_stop_sends_ctrl_c_when_the_module_asks_for_it`, `a_ctrl_c_stop_while_starting_waits_for_the_ready_line`, `an_interrupt_asks_the_runner_and_reports_its_answer`, 러너 `an_interrupt_connection_sends_ctrl_c_once_and_answers`.
  3. 모듈이 `stdin`을 지원하고 stdin이 열려 있으면 `stop_command`를 stdin으로 보낸다. 그 시작이 아직 `ready_patterns`를 기다리는 중이면(켜지는 중) 준비 문구가 찍히거나 프로세스가 끝날 때까지, 길어야 5번의 대기 시간만큼 들고 있다가 보낸다. 준비 전에 받은 명령을 실패하는 서버가 있어서다(minecraft 26.3은 `An unexpected error occurred while trying to execute that command`만 찍고 계속 돈다). 테스트 `a_stop_while_starting_waits_for_the_ready_line`.
  4. 그 밖(REST 전용 게임, stdin 없는 스텁)이면 모듈 `stop()`에 `pid`, `managed: true`, `force: false`를 넘긴다. 모듈이 `{success:false, error_code:"graceful_stop_unavailable"}`로 답하면 기다리거나 강제 종료하지 않고 그 응답을 돌려준다(아래).
  5. 0.5초 간격으로 `is_running`을 확인한다. 기다리는 시간은 graceful이면 인스턴스 설정 `stop_timeout`, 모듈 `stop_timeout`, 기본 30초 순이고, force면 5초다.
  6. 시간이 지나면 강제 종료하고 2초 더 기다린다.
  7. `managed_store`에서 제거하고 종료를 판정·기록하고, `managed.pid`를 삭제하고, 30초짜리 stop cooldown(`STOP_COOLDOWN_SECS`)을 등록한다.
  - palworld는 stdin이 없어 4번 경로로 간다. 모듈 `stop()`이 REST로 저장·종료를 요청한다 (`M:palworld/lifecycle.py`).
- **non-managed stop**: 추적 중인 PID가 있을 때만 Python `stop()`에 `pid`와 `force`를 넘긴다. 모듈이 REST나 kill을 직접 처리한다. `success=false`이면 Err가 된다 (`mod.rs`). minecraft·zomboid는 일반 정지에서 바로 죽이지 않고 콘솔 정지(콘솔이 없을 때 불리므로 보통 실패) → POSIX면 SIGTERM → 30초 대기 → 강제 종료 순서를 밟는다. Windows처럼 보낼 정상 종료 신호가 없으면 끝내지 않고 `graceful_stop_unavailable`로 답한다(아래).
- **저장 후 종료를 요청할 길이 없을 때**: 콘솔도 REST도 없는 서버(runner 없이 다시 붙은 서버 등)에서 `force: false`인 `stop()`은 서버를 끝내지 말고 `{success:false, error_code:"graceful_stop_unavailable", message}`를 돌려준다(message는 모듈 locales). 데몬의 정지는 두 경로(managed 4번, non-managed) 모두 이 답을 받으면 서버를 그대로 둔다(`supervisor::stop_server`). 사람이 부른 정지·재시작(`POST /api/instance/:id/stop`·`/restart`, `server::user_stop`·`user_restart`: 앱·웹·CLI·디스코드·챗봇·원격 데몬 중계)은 그때 묻지 않고 바로 `force: true`로 다시 정지한다(사용자 결정). 챗봇이 고른 정지·재시작은 되묻기 단계가 "묻지 않음"이 아니면 늘 먼저 묻는다(`actions::needs_confirm`). 예약 작업(재시작·업데이트)과 유휴 정지는 강제 종료하지 않고 그만둔다(`server::stop`). 이 구분은 저장 후 종료를 고른 서버의 것이다: 인스턴스 모듈 설정 `graceful_stop`을 끈 서버는 사용자가 "바로 끄기"를 고른 것이므로 사람이 부른 정지든 예약·유휴·업데이트 정지·재시작이든 처음부터 `force: true`로 끈다(`service::lifecycle::stop_recorded`, 정지 경로가 모두 거친다).
- **extension 위임**: `server.stop` hook은 정지 전에 불린다. `handled`를 돌려주면 그대로 반환하고, 정지를 맡을 익스텐션이 실패하면 실패를 돌려준다 (`mod.rs`).

### 3.5 명령 경로 (stdin/REST/RCON)

- 데몬의 프로토콜 계층에는 REST(`rest.rs`, `client.rs`)와 RCON만 받는 모듈용 RCON 클라이언트(`rcon.rs`)가 있다.
- `POST /api/instance/:id/command`에서 `mode = "form"`은 등록된 양식만 실행한다. 정적 이름과 템플릿의 고정 낱말, 인스턴스별 명령, 별명, 익스텐션 순으로 찾는다. `mode = "console"`은 별도 인자 없이 원문 한 줄을 보낸다. 양식과 이름이 겹치는 하위 명령에도 이 모드를 쓸 수 있다. 생략하면 기존처럼 양식부터 찾고 등록되지 않은 이름은 원문 경로를 쓴다. 한 줄 인자와 별도 `args`를 함께 주지 않는다.
- `/rcon`과 `/stdin`은 원문 경로를 공유한다. `/stdin`은 모듈이 표준 입력을 허용해야 한다. 데몬은 연결된 표준 입력을 우선하고, 연결이 없으면 등록된 RCON 경로를 사용한다. 경로가 없으면 409 `no_command_path`, 입력 대기열이 찼으면 503 `console_input_full`이다. 명령마다 프로세스의 전송 순서를 확보한 뒤 콘솔 위치를 기록한다. 일반 명령은 최대 1.5초, 답이 시작되면 마지막 줄 이후 0.4초까지 수집한다. 게임의 답이 없는 경우 응답 상태는 `sent`다.
- **REST 경로**: `/api/instance/:id/rest`. 붙을 곳은 요청 payload, 없으면 `[protocols.rest]`가 가리키는 인스턴스 설정 값(그 기본값)이고, 모듈이 REST 포트를 선언하지 않았으면 400 `rest_not_supported`다. `get_credentials`(캐시)로 게임 설정 파일의 비밀번호를 읽는다. Basic Auth의 사용자 이름은 모듈이 준 `rest_username`, 없으면 `[protocols.rest] username`이다(데몬에 박힌 기본값은 없다).
- **원격 접속 값**: 사바쨩이 정하는 RCON·REST 값은 module.toml `[remote_access]` 한 곳에 있고, 공용 도우미가 설정 저장·첫 설치·실행 전에 같은 값을 쓴다(§1.2 `[remote_access]`, §2.5). minecraft는 관리형 시작이면 `enable-rcon=false`, 관리형 시작을 끈 서버는 데몬이 준 포트·비밀번호로 `enable-rcon=true`를 쓴다(위 RCON 정책). zomboid는 같은 규칙으로 `RCONPort`·`RCONPassword`를 쓰고 끌 때는 `RCONPassword`를 비운다. palworld는 늘 `RESTAPIEnabled=True`·`RCONEnabled=False`다.
- `SupervisorError`(`error.rs`)는 지워졌다. 핸들러는 `anyhow` + 수동 JSON을 쓴다.

### 3.6 크래시 감지와 자동 재시작

- **크래시 판정** (`D:src/supervisor/crash.rs`): 데몬이 정지를 보냈으면 `user_stop`, 메모리 상한을 넘어 러너가 끝냈으면 `crash`(근거 `memory limit N MiB reached`, 아래 메모리 상한), 예외 종료 코드(Windows `0xC…`, 잡지 못한 .NET·C++ 예외 `0xE0434352`·`0xE06D7363`)·크래시 시그널(데몬이 보내지 않은 SIGKILL 포함: 리눅스 OOM killer)·이번 실행 중 생긴 `crash_artifacts` 파일이 있으면 `crash`, 콘솔 끝 50줄에 `graceful_exit_patterns`가 있으면 `in_game_stop`, 시작 뒤 30초(`STARTUP_GRACE`) 안에, 모듈이 선언한 준비 문구(`ready_patterns`)가 찍히기 전에 끝나면 `start_failed`(준비 문구가 찍힌 뒤의 종료는 코드 0이면 `in_game_stop`, 아니면 `unknown_exit`. 준비했는지는 준비 알림이 본 문구와 콘솔 끝 50줄로 정한다. 준비 문구를 선언하지 않은 모듈은 시간만 본다, `ExitFacts::ready`·`ready::take_ready`·`ready::any_match`. 근거는 걸린 시간과 콘솔 마지막 줄, 포트 충돌 같은 시작 실패. 데몬 재시작 뒤 PID로 다시 붙은 서버는 시작 시각을 모르므로 빼고, 러너로 다시 붙은 서버는 러너가 띄운 시각을 쓴다), 종료 코드 0이면 `in_game_stop`, 그 밖은 `unknown_exit`다. 흔적이 없으면 크래시로 보지 않는다(SIGKILL만 예외: 사람이 보낸 `kill -9`와 OOM killer를 가를 수 없어 크래시로 본다).
- **자동 재시작**: `auto_restart`(기본 켬)가 켜져 있으면 `crash`를 재시작한다. `restart_on_unknown_exit`(기본 끔)까지 켜면 `unknown_exit`도 재시작한다. `start_failed`는 다시 켜도 같은 이유로 실패하므로 재시작하지 않는다. 첫 대기 5초에서 두 배씩 늘고, 10분 안에 3번을 넘으면 포기한다 (`crash.rs`, `mod.rs`). 데몬 루프가 예약을 가져가 대기 뒤 `POST /api/instance/:id/start`와 같은 경로로 시작한다 (`D:src/main.rs`, `server.rs`). 대기하는 동안 정지 요청이나 시작이 있었으면(인스턴스별 실행 세대가 예약 때와 다르면) 그만둔다. 판정과 재시작 여부는 콘솔에 System 줄로 남는다.
- `monitor_processes_taken_at`(`monitor.rs`)가 하는 일은 다음과 같다.
  1. `managed_store.cleanup_dead()`로 죽은 항목을 꺼내 종료를 판정하고, `managed.pid`를 삭제한 뒤 cooldown을 등록한다.
  2. 추적 중인 PID가 스냅샷에 없으면 untrack한다. 정지 요청 없이 사라진 non-managed 서버는 데몬이 띄운 것이면 종료 코드로, 아니면 `unknown_exit`로 판정한다(01 §7.3 `events.rs`). saba-runner가 아직 서버를 돌리면(런처가 끝나고 실제 서버가 남은 경우) runner가 보는 PID로 옮긴다. runner는 띄운 프로세스가 30초 안에 **정상 종료(코드 0)**하고 job에 프로세스를 남겼을 때만 남은 것을 서버로 따라간다. 실패 코드로 끝났으면(예: `0xC0000135` DLL 없음) 시작 실패로 끝낸다.
  3. `auto_detect`가 켜진 인스턴스는 `process_name`(+`cmd_patterns`)으로 외부 프로세스를 찾고, 실행 파일·작업 폴더·명령줄 경로가 이 인스턴스 폴더(사용자 서버 폴더, 실행 파일 폴더, 인스턴스 폴더) 아래에 있는 것만 추적한다. 같은 모듈 인스턴스가 하나뿐이어도 폴더가 맞지 않는 같은 이름 프로세스(다른 데이터 폴더의 `java.exe` 등)는 잡지 않고, 여럿이면 더 깊은 폴더 쪽이 주인이다(`process_monitor::pick_owned_process`). 포트가 충돌하면 그 프로세스를 **강제 kill**하고 `PortConflictStopEvent`를 쌓는다.
- **메모리 상한** (`memory_limit_mb`, 인스턴스 레코드, MiB): 비우면 제한 없음. 데몬이 saba-runner에 `--memory-limit <MiB>`로 넘기고, 러너는 Windows Job에 `JOB_OBJECT_LIMIT_JOB_MEMORY`를 건다(서버와 그 자식의 커밋 메모리 합, `runner/src/job.rs`). 넘으면 할당이 실패하고 Job이 완료 포트로 알린다. 러너는 그때 Job을 끝내고(종료 코드 8) `exit.json`에 `memory_limit_mb`를 남긴다. 데몬은 이것을 `crash`로 판정하므로 `auto_restart`면 다시 켠다. Java 서버면 상한을 `-Xmx`보다 1~2GB 크게 잡는다(힙 밖 메모리). Windows만 적용한다. 다른 OS의 데몬은 상한 값을 저장하지 않고 `PATCH /api/instance/:id`에 422 `memory_limit_unsupported`로 답하며(앱·웹·CLI가 그 까닭을 사용자 언어로 보인다), 그 전에 저장된 값이 있으면 지우지 않고 `GET /api/instance/:id`가 `memory_limit_unsupported:true`를 싣는다. 상한을 거는 데몬인지는 `GET /api/servers`·`GET /api/instance/:id`의 `memory_limit_supported`로 알린다(01 문서 `ServerInfo`). 클라이언트는 이 값으로 입력을 잠그고 까닭을 보인다. 러너는 세션 로그에 적용하지 않는다는 줄을 남기고 제한 없이 돌린다. 관리형 시작을 끈 서버(러너 없이 별도 창으로 띄운다)도 제한 없이 돈다. 원격(디스코드·챗봇) 설정 변경으로는 바꿀 수 없다.
- `Supervisor::monitor()` stub은 지워졌다.
- `process_name`은 Windows 값(`java.exe`)이고 Linux용 override가 없다. 이름 비교는 부분 문자열(`"java".contains("java.exe")`는 거짓)이라 **Linux에서 minecraft와 zomboid의 auto-detect는 매치에 실패한다** (`D:src/process_monitor.rs`).

---

## 4. 모듈별 기능 요약

공통 사항:
- 버전은 각 `module.toml`의 `version`이 기준이다(카탈로그 판은 릴리스 manifest). author는 모두 WareAoba다.
- `locales/` 아래에 10개 언어 JSON이 있다: `de, en, es, fr, ja, ko, pt-BR, ru, zh-CN, zh-TW`.
- 네 모듈은 `schema_version = 2`를 쓴다. 모두 `[aliases]`(한국어 별칭), `[errors]`(사용자용 오류 문구), `[backup]`, `config.announce_command`를 선언한다.
- RC3의 네 모듈은 `saba-core >=0.1.14-rc.3`을 요구한다. 팰월드와 프로젝트 좀보이드는 설치한 브랜치와 빌드를 확인하는 `ext-steamcmd >=0.1.12`도 요구한다.
- RC2에 포함한 네 모듈은 `saba-core >=0.1.14-rc.2`가 필요하다. 데몬이 백업 경로를 정할 때 `backup_source`를 전달한다. 지원하지 않는 초기화 범위에는 공용 오류 문구 `errors.unknown_reset_scope`를 쓴다.

### 4.1 minecraft (`M:minecraft/`)

| 항목 | 내용 |
|---|---|
| protocols | `supported=["stdin","rcon"]`, `rcon_port=25575`, default stdin, `interaction_mode=console`. `[remote_access.rcon]`(`rcon.port`·`rcon.password`, 켜면 `enable-rcon=true`, 끄면(관리형) `enable-rcon=false`)이 관리형 시작을 끈 서버의 RCON을 켠다 |
| 서버 종류 | 설정 `server_type`(`install = true`): vanilla, paper, folia, purpur, pufferfish, spigot, craftbukkit, fabric, quilt, forge, neoforge. 판정·설치 소스·실행 대상은 `M:minecraft/server_types.py`의 표(`SERVER_TYPES`, versions.list 접두사, Main-Class, 폴더 흔적)만 읽는다. 판정은 jar 안의 `META-INF/versions.list`(번들된 서버 jar 이름)와 MANIFEST Main-Class, 그다음 폴더 흔적(`config/paper-global.yml`, `purpur.yml`, `.fabric/`, `libraries/net/neoforged/neoforge/<버전>/` 등)으로 한다. 설치는 모든 종류가 된다. jar를 받는 종류: vanilla(Mojang), paper·folia(PaperMC Fill v3, 안정 채널, sha256 검사), purpur(Purpur API, md5), fabric(Fabric meta 서버 런처 → `fabric-server-launch.jar`), pufferfish(Pufferfish Jenkins, 그 버전의 가장 새 성공 빌드, 공식 체크섬 없음). 공식 설치기를 돌리는 종류: quilt(Quilt 설치기 `install server … --download-server`), forge(promotions의 추천 판, 없으면 최신 판, `--installServer`), neoforge(그 버전의 가장 새 안정판, 없으면 베타), spigot·craftbukkit(BuildTools `--compile`, 몇 분 걸림, Linux는 git 필요). 설치기 jar는 maven `.sha256`으로 확인하고(BuildTools는 공식 체크섬이 없다), 고정 판 포터블 Java(`<서버 폴더>/java/`)로 서버 폴더 안의 `.saba-install-*` 폴더에서 돌린 뒤 그 폴더를 지운다. 메이븐 저장소와 임시 파일도 그 폴더에 둔다. 설치기가 끝난 뒤 고른 종류로 판정되지 않으면 실패다. 1.17+ Forge/NeoForge는 `@libraries/…/<버전>/win_args.txt`(또는 unix)로 띄운다. 고른 종류와 서버 파일이 다르면 `validate`가 `SERVER_TYPE_MISMATCH` 경고를 낸다 |
| 플러그인·모드 | `M:minecraft/plugins.py`가 `plugins/*.jar`·`mods/*.jar`의 `paper-plugin.yml`·`plugin.yml`·`fabric.mod.json`·`quilt.mod.json`·`META-INF/(neoforge.)mods.toml`을 읽어 판정한다(파일 이름은 보지 않는다, `.jar.disabled`는 꺼짐). 서버 종류, 내장 구성요소 설정, 시작 로그의 활성화·비활성화 기록도 확인한다. 호환되지 않거나 꺼진 항목은 실행 목록에서 뺀다. 로드 여부를 확정하지 못한 항목은 `unverified`로 표시한다. `instance_commands()`가 plugin.yml에 선언된 명령을 자유 입력 한 칸(`{args}`)으로, `M:minecraft/plugin_catalog/<slug>.json`(플러그인 id `match`가 키, 공식 문서·소스 기준)의 명령을 입력 칸까지 준다. 한국어 문구는 `plugin_catalog/locales/ko.json`, 없으면 데이터의 영어. 카탈로그 22종 740개(EssentialsX·Spawn·Chat·Discord, LuckPerms, WorldEdit, WorldGuard, Multiverse Core·Portals·NetherPortals·Inventories, CoreProtect, GriefPrevention, Geyser, Floodgate, ViaVersion, PlaceholderAPI, Vault, spark, Chunky, ChunkyBorder, Citizens). 콘솔에서 못 쓰는 명령은 각 파일 `player_only`에 이름만 적는다 |
| 설치 | `install.method="download"`. `ServerInstaller`(`installer.py`)가 Mojang `version_manifest_v2`에서 버전 목록을 받아 jar를 내려받는다. Java는 `JavaDetector`와 `JavaDownloader`(`java.py`, Adoptium API)로 감지하거나 `<working_dir>/java/`에 번들로 받는다. 내려받기·체크섬·압축 풀기는 공용 `download`·`safe_extract`(§2.5)를 쓴다 |
| 실행 | `get_launch_command`가 `java -Xmx/-Xms{ram}`, 자바 실행 프로필, `jvm_args`, 실행 대상(`server_types.launch_target`: `-jar <서버 jar> nogui` 또는 Forge/NeoForge 인자 파일)을 만든다. 인자 파일로 뜨는 Forge/NeoForge는 설치기의 run.bat처럼 `user_jvm_args.txt`의 인자도 넣되(사용자 인자 앞), 사바쨩이 정하는 메모리·실행 프로필 GC·콘솔 인코딩 옵션은 뺀다(`_managed_jvm_arg`, 실험·진단 옵션 잠금 풀기는 남긴다). 가져오기의 `import_settings`는 쓰던 시작 스크립트(start.bat·run.sh 등) 실행 줄(java 또는 java를 담은 변수 뒤에 `-jar`·`-cp`·`@인자 파일`이 오는 첫 줄, `_script_java_args`. 안내 문구처럼 실행 대상이 없는 줄은 건너뛴다)의 JVM 인자 중 같은 기준으로 고른 것을 `extra_args`로 돌려준다(변수가 남은 인자는 뺀다). 메모리도 user_jvm_args.txt, 그다음 이 실행 줄의 `-Xmx`에서 읽고, 실행할 때 입력받는 값(`-Xmx%RAM%G`)이면 가져오지 않는다. 시작 전에 `[remote_access.rcon]` 값을 맞춘다(`_enforce_rcon_policy`, 공용 `enforce_remote_access`): 관리형 시작이면 `enable-rcon=false`, 관리형 시작을 끈 서버는 데몬이 준 포트·비밀번호로 `enable-rcon=true`(§1.2 RCON 정책). 힙 크기는 공용 `java_heap`(§2.5)이 정한다: `ram`이 비었거나 읽을 수 없으면 `SABA_HOST_MEMORY`로 정한다(`auto_heap_mb`: 8G, PC − 1.5GB가 8G 미만이면 4G, 4G 미만이면 PC − 1.5GB, 최소 2G, 모르면 8G). 설정 `java_tuning`(기본 켬)이 힙 크기로 프로필을 고른다(`_java_tuning`): 6G 이하 소규모(Aikar G1에서 `AlwaysPreTouch`를 빼고 `-Xms1G`, Java 12 이상이면 `-XX:G1PeriodicGCInterval=60000`), 16G 미만 표준(Aikar G1, Xms=Xmx), 16G 이상 대규모(Aikar G1에 Aikar 문서의 12GB 초과용 값: NewSize 40·MaxNewSize 50·영역 16M·Reserve 15·IHOP 20). 설정 `java_gc`(`g1` 기본, `zgc`)가 `zgc`이고 Java 21 이상이면 힙 크기와 상관없이 세대별 ZGC(Java 21·22는 `-XX:+ZGenerational`)를 쓴다. 6G 이하는 소규모처럼 `-Xms1G`에 `AlwaysPreTouch`를 빼고, 그 위는 Xms=Xmx다. Java 25 이상이면 공용 `COMPACT_OBJECT_HEADERS`(`-XX:+UseCompactObjectHeaders`)를 더한다. 사용자가 `jvm_args`·`extra_args`에 `-XX:+Use…GC`를 넣으면 프로필의 GC 옵션을 넣지 않는다. 끄면 `-Xmx`·`-Xms`만 넣는다. 받을 Java는 `JavaDownloader.preferred_major`: 그 버전의 최대 Java를 알면(BuildTools `javaVersions`) 고정 판 중 25에 가장 가까운 판, 모르면 최소 요구 이상에서 가장 낮은 고정 판 |
| 설정 | `ServerPropertiesManager`가 `server.properties`의 Java 구분자와 이스케이프, 이어진 줄을 읽는다. 유니코드 이스케이프가 잘못됐거나 서로게이트 쌍이 불완전하면 파일을 덮어쓰지 않는다. `errors.invalid_property_character`로 안내한다. 변경할 키의 중복 항목을 합치고 다른 줄은 보존한다. 폐지된 키는 버전 조건으로 거른다. 1.21.2부터 `spawn-animals`와 `spawn-npcs`, 1.21.9부터 `allow-nether`, `enable-command-block`, `pvp`, `spawn-monsters`를 제외한다. 26.2부터 채팅·명령 도배 한도를 분리한다. 26.4부터 연결 ID, 상태 응답의 공개 연락처, 구버전 상태 조회, 연결 키 교체 주기를 지원한다. `debug` 설정은 Bukkit 계열에서 표시한다. `file_key`와 공용 `settings_to_file`·`settings_from_file`로 이름을 변환한다. 새 파일과 초기화에는 `module.toml`의 기본값과 `[remote_access]`를 쓴다. 전체 초기화 후 파일을 다시 만들 때는 인스턴스 포트와 월드 이름을 유지한다. 설정만 초기화할 때는 포트를 유지하고 월드 이름을 기본값으로 돌린다. 미리보기는 파일을 만들지 않는다. 서버를 다시 설치하면 기존 설정을 보존한다. |
| 월드 | 백업과 초기화는 같은 `level-name`에서 기본 월드와 `_nether`, `_the_end` 경로를 구한다. 실행 중에 파일의 `level-name`과 인스턴스의 `level_name`이 다르면 409 `server_running`으로 백업을 중단한다. 설치·편집에서 월드 이름을 지정할 때도 백업과 같은 경로 검사를 한다. 설정 파일, 실행 파일, 부가 기능 폴더와 겹치는 이름을 거부한다. `world`는 월드만, 기본값 `all`은 나머지 초기화 항목도 포함한다. |
| 명령 | Java 26.4.1의 루트 87개와 별칭 5개를 기준으로 양식 96개를 둔다. 콘솔 94개와 조립 함수 2개다. `weather`는 초 단위를 명시하고 `gamerule`은 버전에 맞는 규칙 이름을 쓴다. Folia에서는 지원하지 않는 `save-all` 계열과 그 명령이 필요한 실행 중 백업을 막는다. `save-flush`는 저장 완료를 확인한다 |
| 정지 | managed는 데몬이 stdin으로 `stop`을 보낸다. 모듈 `stop()`은 공용 `graceful_stop`(§2.5)에 요청 함수만 넘긴다. force가 아니면 콘솔 `stop`(`instance_id` 필요) → SIGTERM(POSIX) 순서로 요청하고, non-managed면 `stop_timeout`만큼 기다린 뒤에만 `force_kill`한다. 콘솔 없이 다시 붙은 managed 서버(`managed:true`)면 요청만 보내고 바로 돌려준다(기다림과 강제 종료는 데몬). 둘 다 보낼 수 없으면(콘솔 없는 Windows) 끝내지 않고 `graceful_stop_unavailable`로 답한다(§3.4). `command()`도 `daemon_stdin_command`로 콘솔에 보낸다 (`:1425-`) |
| 기타 | `ensure_eula`(설치·시작), diagnose_log(module.toml `[[diagnose]]` 규칙 + 공용 `diagnose_lines`), `MinecraftPing`(SLP 기반 status), `get_installed_version`(jar 내부 `version.json` 파싱), syntax_highlight 규칙 40개(Vanilla·Forge `[시각] [스레드/레벨]`과 Paper 콘솔 `[시각 레벨]`을 모두 받는다). 색은 모두 GUI 팔레트 토큰이다(`saba-chan-gui/src/utils/syntaxHighlight.ts`). |
| 미등록 | `get_credentials`만 없다. `import_settings`, `reset_properties`, `reset_server`는 등록됨 |
| 동봉 파일 | `_sample_log.txt`, `test_lifecycle.py`가 리포에 있고 zip에도 들어간다. 패키저는 `__pycache__`·`tests` 폴더와 `.pyc`만 뺀다 (`D:scripts/versions.py`) |

### 4.2 palworld (`M:palworld/`)

| 항목 | 내용 |
|---|---|
| protocols | `supported=["rest"]`, `interaction_mode=commands`. `[protocols.rest]`: `host_setting="rest_host"`, `port_setting="rest_port"`, `password_setting="admin_password"`, `username="admin"`. `[remote_access] forced`: `RESTAPIEnabled=True`, `RCONEnabled=False` |
| 설치 | `steamcmd`, app_id 2394010, `download_size` 5.7GB, `requires_extensions=["steamcmd","ue4-ini"]`. steamcmd 익스텐션의 `install_for_module`이 `[install]`을 읽어 설치한다. 익스텐션을 불러올 수 없으면 `extension_required`를 돌려준다 |
| 실행 | `--port=<port>`. 실제 서버 `Pal/Binaries/Win64/PalServer-Win64-Shipping-Cmd.exe`가 있으면 런처 대신 그것을 직접 띄운다. `[launch] console = "pty"`. 시작 전 `_enforce_rest_policy`로 INI에 `[remote_access]` 값(공용 `enforce_remote_access`)·REST 포트·AdminPassword를 보장하고, 그 비밀번호를 `rest_credentials.rest_password`로 돌려주어 데몬이 `admin_password` 설정에 적게 한다 |
| 정지 | stdin이 없어 데몬이 모듈 `stop()`을 부른다. 공용 `graceful_stop`(§2.5)으로 REST 정지를 요청하고 `stop_timeout` 안에 안 끝나면 강제 종료한다. REST를 쓸 수 없으면 끝내지 않고 `graceful_stop_unavailable`로 답한다(§3.4) |
| 설정 | `PalWorldSettings.ini`의 `OptionSettings=(...)`를 **`extensions.ue4_ini`** 익스텐션으로 파싱한다. 파일 키는 settings 필드의 `file_key`이다. 로그 진단은 `[[diagnose]]` 규칙이다(콘솔 줄이 없으면 `[launch] diagnose_files`의 `Pal/Saved/Logs/Pal.log`). INI가 없거나 비어 있으면 첫 저장이나 시작 때 동봉한 `DefaultPalWorldSettings.ini`를 기준으로 파일을 만든다. 새 기본값은 `CrossplayPlatforms`에 `Epic`을 포함한다. 기존 목록은 유지한다. 배정한 공개 포트·REST 포트와 설정한 접속·관리자 암호를 유지한다. 설정을 조회할 때는 서버 폴더의 기본 파일도 읽을 수 있다. 목록 값 키(`_LIST_KEYS`, `DenyTechnologyList`·`CrossplayPlatforms`)는 화면의 `PALBOX,RepairBench`를 INI에 `("PALBOX","RepairBench")`로 쓰고 읽을 때 쉼표 형태로 되돌린다. `configure()`는 저장마다 `[remote_access]` 값(`RESTAPIEnabled=True`·`RCONEnabled=False`)을 쓴다 |
| 가져오기·초기화 | 운영체제에 따라 `PalServer.exe` 또는 `PalServer.sh`를 찾는다. 설정이 손상됐거나 예전 확장이 남긴 `.saba-bak`만 있으면 읽기·쓰기·초기화를 중단한다. `ue4-ini` 0.1.12에서 일부 값만 읽는 경우를 막기 위해 원문과 결과의 키 순서를 대조한다. 관리자 암호의 공백과 따옴표를 유지한다. 초기화 범위는 `settings`다. 게임 자동 백업에서 빈 폴더는 제외한다. |
| 명령 | 1.1.1.106792 기준 REST 9개와 대상 확인 후 REST로 보내는 `kick`·`ban`·`unban` 3개를 지원한다. `game-data`는 해당 API가 켜져 있어야 한다. `force-stop`은 즉시 종료다. `id:`가 붙은 ID, Steam ID 또는 일치하는 닉네임 하나를 쓴다. 동명이인은 거절한다. 나머지 5개는 게임 안에서만 쓴다. 백업은 `SaveApiDiag`의 저장 완료 성공 줄을 기다린다 |
| 의존성 | `extensions.ue4_ini`는 INI를 만질 때 공용 `load_extension`으로 불러온다(`_ue4_ini`). 익스텐션이 없으면 모듈은 로드되고, INI를 만지는 함수만 `extension_required`를 돌려준다 |
| 미등록 | `get_installed_version`, `list_versions`·`get_version_details`, `status`(데몬이 추적 PID로 답한다) |

### 4.3 zomboid (`M:zomboid/`)

| 항목 | 내용 |
|---|---|
| protocols | `supported=["stdin"]`, console, `stop_command="quit"`. `[remote_access.rcon]`: 관리형 시작이면 `RCONPassword`를 비워 RCON을 끄고, 관리형 시작을 끈 서버는 데몬이 준 값을 `RCONPort`·`RCONPassword`에 쓴다 |
| 설치 | `steamcmd`, app_id 380870, `download_size` 6.3GB. steamcmd 익스텐션의 `install_for_module`로 설치하고, 익스텐션을 불러올 수 없으면 `extension_required`를 돌려준다. `list_versions`는 `public`과 `pre-release`를 준다. 설치 요청의 `version`, 기존 `install_branch`, `public` 순서로 고른다. 정식판으로 돌아갈 때도 브랜치를 명시한다. 업데이트 확인은 같은 브랜치의 빌드를 비교한다 |
| 실행 | 지원 플랫폼은 Windows다. `StartServer64.bat` 또는 `StartServer64_nosteam.bat`에서 클래스 경로와 네이티브 라이브러리 설정을 읽는다. 그다음 `java ... zombie.network.GameServer -servername <name> -cachedir=...`를 직접 구성한다. 힙 크기는 minecraft와 같은 공용 `java_heap`으로 정한다(`ram`은 GB 숫자, 비었거나 읽을 수 없으면 `auto_heap_mb`). 동봉 JRE의 `release` 파일 `JAVA_VERSION`(공용 `java_release_major`)이 25 이상이면 공용 `COMPACT_OBJECT_HEADERS`를 더한다(스크립트에 이미 있으면 두지 않는다, 버전을 못 읽으면 넣지 않는다). GC는 기본으로 스크립트(공식 ZGC) 그대로이고, 설정 `java_gc = "g1"`이면 GC 옵션(`-XX:+Use…GC`, `ZGenerational`)을 `-XX:+UseG1GC` 하나로 바꾼다(`_gc_flags`). 동봉 JRE는 바꾸지 않는다. 사용자가 더한 `extra_args`는 모듈이 넣는다(`extra_args_placed: true`): JVM 인자(`-D`·`-X`·`-javaagent:` 등, `_is_jvm_arg`)는 `-cp` 앞에(스크립트에 이미 있으면 거듭 넣지 않는다), 나머지는 게임 인자로 메인 클래스 뒤에 둔다. 가져오기의 `import_settings`는 쓰던 스크립트 java 줄의 JVM 인자 중 공식 스크립트 인자·메모리·GC·라이브러리 경로·데이터 폴더(`_managed_jvm_arg`)가 아닌 것을 `extra_args`로 돌려준다(Steam 업데이트가 스크립트를 되돌려도 남게). `ProjectZomboid64.json`은 읽지 않는다. 사용자가 만든 스크립트에 값을 모르는 변수(`%NAME%`, `$X`, 실행할 때 입력받는 값)가 남으면 그 인자는 실행·가져오기 모두에서 뺀다(게임 인자는 값을 받는 옵션째로, `_known_game_args`). classpath 변수를 모르면 `java/` 폴더로 만든다. `set "VAR=값"`과 `%~dp0`도 읽는다 |
| 준비 | 관리형 서버에서 `General` 또는 `Network`의 시작 완료 로그나 `General`의 포트 대기 로그를 확인한 뒤 준비 완료를 알린다. 콘솔에 입력한 명령은 이 판정에 쓰지 않는다. |
| 설정 | `IniManager`가 공용 `read_key_values`·`update_key_values`로 `Zomboid/Server/<servername>.ini`를 다룬다. saba 키 → INI 키는 settings 필드의 `file_key`이다. 로그 진단은 `[[diagnose]]` 규칙으로 `server-console.txt`를 본다. 필드 185개 중 `file_key`가 있는 필드는 175개다. 42.23.0의 서버 생성 INI와 이전 버전의 키를 구분한다. `[backup] hook = true`라 `backup_paths()`가 세이브 위치를 계산한다 |
| 프로필 | 처음 가져올 때 시작 스크립트에서 메모리, 프로필, 데이터 폴더, Steam 사용 여부와 디버그 모드를 읽는다. 설정을 다시 읽을 때는 현재 프로필의 INI만 확인한다. 실행 스크립트의 값이 바뀌어도 자동 메모리와 기본 프로필을 유지한다. 시작할 때는 서버 폴더 안에 있는 Java만 쓴다. 스크립트의 클래스 경로를 쓸 수 없으면 `java` 폴더에서 JAR 파일을 찾는다. 사용할 파일이 없으면 시작을 중단한다. 실행 인자에 지정된 프로필·포트는 한 번만 넣는다. 관리자 암호는 계정이 없을 때만 넣는다. 초기화 범위는 `world`다. |
| 명령 | 42.23.0 기준 양식 67개다. 콘솔 54개와 조립 함수 8개를 지원한다. `godmod`와 `invisible`은 대상이 있으면 `godmodplayer`, `invisibleplayer`로 보낸다. B42의 `removeadmin`은 일반 사용자 권한을 지정하는 `setaccesslevel`로 보낸다. 접속한 플레이어 문맥이 필요한 5개는 게임 전용이다. `log`는 서버 디버그 모드(`debug_mode`)를 켠 뒤 다시 시작하면 사용할 수 있다. 기본값은 꺼짐이다. `adduser`와 `setpassword`는 비밀번호를 가린다. 백업은 `Saving finish`를 기다린다 |
| 정지 | managed는 데몬이 stdin으로 `quit`을 보낸다. 모듈 `stop()`(non-managed, stdin 없는 managed)은 공용 `graceful_stop`으로 force가 아니면 콘솔 `quit`(`instance_id` 필요) → SIGTERM(POSIX) 순서로 요청하고, non-managed면 `stop_timeout`만큼 기다린 뒤에만 강제 종료한다. managed(`managed:true`)면 요청만 보내고 바로 돌려준다(기다림과 강제 종료는 데몬). 둘 다 보낼 수 없으면(콘솔 없는 Windows) 끝내지 않고 `graceful_stop_unavailable`로 답한다(§3.4). PID 확인·종료는 공용 헬퍼를 쓴다. `status()`는 없다(데몬이 추적 PID로 답한다). |
| 미구현 | `get_version_details`, `get_installed_version`, `reset_properties` |

### 4.4 terraria (`M:terraria/`)

- 공식 `TerrariaServer.exe`는 표준 입력으로 제어한다(`protocols.supported = ["stdin"]`). Windows에서는 서버 설치와 실제 시작 때 `xna` 익스텐션 0.1.6 이상이 XNA 4.0과 필요한 DirectX 파일을 서버 폴더에 둔다. 기존 서버는 첫 시작 때 빠진 파일을 받는다. 실행 미리보기는 파일을 바꾸지 않는다(03 §5.3).
- 설정 파일은 `serverconfig.txt`(`[config_files]`, 가져오기 해제 때 되돌린다). 실행 인자 모양은 `module.toml`의 `arg`에서 읽는다. 다시 설치하면 기존 파일을 보존한다. `world`가 상대 경로이면 서버 폴더를 기준으로 읽는다. 파일 이름의 대소문자를 구분하는 환경에서는 `.wld` 확장자만 허용한다. 월드 이름이나 폴더를 바꾸면 `world`·`worldpath`·`worldname`을 함께 갱신한다. `world` 범위의 초기화는 해당 `.wld` 파일과 게임이 만든 `.bak`·`.bak숫자`만 삭제한다.
- 1.4.6.2 기준 콘솔 양식 21개와 저장 후 종료 명령 `exit`을 지원한다. `exit-nosave`는 저장 없이 종료한다. `playing` 응답과 접속·퇴장 로그는 12개 언어를 지원한다. `save` 진행률만으로 완료를 입증할 수 없어 백업은 서버를 정지한 뒤에만 허용한다.
- `status()`는 없다. 데몬이 추적하는 PID로 실행 상태를 확인한다.

### 4.5 __example (`M:__example/`)

- 파일명이 `__example__module.toml`, `__example__lifecycle.py`다. 로더는 `module.toml`과 `entry`(여기서는 `lifecycle.py`)를 요구하므로 **이름을 바꿔야** 동작한다. 폴더명도 `_`로 시작해 빌드에서 제외된다(의도된 것).
- `name = "mygame"`인데 폴더명은 `__example`이다. toml 주석은 "폴더명과 동일"을 요구한다(예시 값).
- 템플릿 주석의 "데몬 호출 시점" 중 `validate`·`configure` 설명과 "`instance_id` 항상 포함"은 §2.3과 다르다. `rcon_port`·`rcon_password` 예시는 지워졌다.
- RCON 대신 stdin을 가르친다: `protocols.supported = ["stdin"]`, RCON 설정·자격증명 예시 삭제, 정지는 공용 `graceful_stop`에 요청 함수(`request_console`·`request_terminate`)만 넘긴다(§2.5, `__example__lifecycle.py`, `__example__module.toml`). 진입점은 공용 `run_lifecycle()`이고, 주석의 명령 방식도 `method="console"`로 맞췄다(e1d7743). `stop()`의 콘솔 정지는 콘솔이 없을 때 불리므로 보통 실패하고 대기 후 강제 종료로 넘어간다.
- `install_server`는 실제 모듈처럼 공용 `load_extension`으로 steamcmd를 불러 `install_for_module`을 쓴다.
- `get_credentials`, `read_properties`, `status`가 없다(`status`는 선택 함수라 데몬이 추적 PID로 답한다고 주석에 적는다). 명령은 stdin으로 가므로 콘솔 모듈에는 지장이 없지만, REST 모듈을 만들면 `[protocols.rest]`를 적고 `get_credentials`를 직접 추가해야 한다(toml 주석에 `[protocols.rest]`·`[remote_access]`·`diagnose_files`·`runtime`·`download_size` 예시가 있다).
- settings에 `managed_start`와 `graceful_stop`이 있다. `managed_start`는 데몬이 시작 경로를 고르는 데 쓴다(§3.1). `graceful_stop`은 데몬이 정지 방식을 고를 때 읽는다: 끄면(`false`) 어느 인터페이스·예약·유휴 정지든 저장 후 종료 없이 `force: true`로 끈다(§3.4 "저장 후 종료를 요청할 길이 없을 때", `service::lifecycle::stop_recorded`). 모듈 `stop()`은 읽지 않고 데몬이 넘기는 `force`만 본다(설정 동기화에서는 뺀다, `instance/settings.rs`). 인터페이스는 이 설정으로 `force`를 고르지 않는다.

### 4.6 i18n과 locales

- 모듈 측: `I18n(MODULE_DIR)`이 `locales/<SABA_LANG>.json`을 읽고, 없으면 `en`으로 대체한다. 키 구조는 `module`, `aliases`(언어별 별명, §2 `[aliases]`), `settings`, `settings_note`(`version_hidden`: 버전 때문에 숨긴 설정의 까닭 한 문장, §1.2 `versions`), `commands`, `presets`, `queries`, `errors`, `messages`, `reset` 등이다(minecraft ko.json 기준). 별도 약관을 선언한 모듈은 `agreements.<id>`에 명칭을 둔다. `queries.<name>.label`·`description`과 `[errors]` 코드의 `errors.<code>`는 데몬도 읽는다: 액션 목록(`GET /api/actions?instance=`)과 heartbeat `actions`의 조회 제목·설명(`actions::module_locale`, `<모듈 폴더>/locales/<lang>.json`). `reset.label`·`reset.description`은 서버 초기화(`reset_server`)가 무엇을 지우고 남기는지 GUI 초기화 화면에 보여 주는 문구다(모듈마다 다르다: minecraft는 JAR·eula.txt만 남김, palworld는 설정만 기본값으로, zomboid는 월드 세이브만 지움).
- 인터페이스 측: `GET /api/module/:name/locales`가 그 모듈 폴더(`module.path`, ZIP 모듈은 `.extracted/<name>`)의 `locales/*.json`을 하나의 맵으로 묶어 돌려준다 (`D:src/ipc/handlers/config.rs`). GUI는 이를 `mod_<name>` 네임스페이스로 쓴다.

---

## 5. 패키징과 배포

### 5.1 릴리즈에 싣기 (`D:scripts/versions.py manifest`, `D:.github/workflows/publish.yml`)

- 모듈 저장소에는 릴리즈 워크플로가 없다. 검사용 `M:.github/workflows/check-modules.yml`(스키마·적합성 검사)만 있다.
- 코어 릴리즈 워크플로가 `saba-chan-modules`의 `main`을 checkout하고(`publish.yml` `publish` 작업), `versions.py manifest --modules-repo`가 모듈마다 `module-<name>.zip`을 만든다(`versions.py`, `_`·`.`로 시작하는 폴더는 뺀다). 버전은 각 `module.toml`의 `[module].version`, 목록 화면용 정보(`display_name`, `description`, `game_name`, `requires_extensions`, 아이콘 URL)는 `meta`에 들어간다. 받기 전에도 앱 언어로 보이고 이 기기에서 도는지 알 수 있게 `meta`에 `display_names`·`descriptions`(`{<locale>: 모듈 locales의 module.display_name·module.description}`, 문구가 없는 언어는 빠지고 하나도 없으면 키가 없다, `module_translations`)와 `[extensions.saba-core]`의 `platforms`·`architectures`(목록일 때만, 값 그대로)도 싣는다. 데몬과 설치기는 그 값을 설치된 모듈과 같은 규칙으로 다듬어 판정한다(`module_support::catalog_unsupported_on`, 설치기는 05 §맥 첫 실행).
- 이 zip들은 코어·GUI·CLI와 **같은 릴리즈 manifest**(`components`의 `module-<name>` 키)에 실려 서명되고, R2 `releases/<version>/`에 올라간다. 그래서 모듈 목록과 버전은 릴리즈 단위로 고정된다.
- 업데이터·데몬은 버전이 오른 모듈·익스텐션만 받으므로, 워크플로는 지난 릴리즈(릴레이 `check?channel=beta`의 최신) manifest를 `--previous`로 넘긴다. 지난 판보다 버전이 낮거나, 같은 버전인데 zip 안 파일 내용이 다르면(지난 zip을 R2에서 받아 파일별 sha256 비교, zip 시각은 보지 않는다) 서명 전에 멈춘다(`versions.py` `addon_version_problems`). 버전은 발행 때 바뀐 것만 한 번 올린다.

### 5.2 데몬의 목록·설치

- **`GET /api/modules/manifest`**: `relay::latest_catalog`로 최신 릴리즈 manifest를 받아 `module-*` 항목을 `{modules:{<이름>:{version, sha256, size_bytes, ...meta}}}`로 돌려준다 (`D:src/ipc/handlers/server.rs`).
- **`POST /api/modules/manifest/:id/install`** (`server.rs`):
  1. `id`가 점으로 시작하거나 단일 폴더 이름이 아니면 거부한다.
  2. manifest의 `module-<id>`가 없으면 실패한다.
  - 이미 설치된 모듈을 바꾸는 것은 판 고르기(05 §확인)와 같은 규칙이다: 켜진 서버가 쓰면 409 `module_in_use`, 손으로 고쳤거나 직접 넣은 모듈이면 409 `module_modified`·`module_unverified`로 받기 전에 거절한다. 받은 뒤에는 바꿀 때까지 서버 시작을 막고(`AddonSwapGate::try_hold_starts`, 시작·설치 중이면 `module_in_use`) 켜진 서버를 다시 본다.
  - 설치된 모듈 버전이 manifest 버전보다 높으면 받지 않는다(`version::is_downgrade`). 릴레이가 예전 서명 manifest를 다시 보내 옛 버전을 깔게 하는 것을 막는다.
  3. R2 URL에서 `<modules>/.tmp-module-<id>-<uuid>.zip`으로 받으며 SHA-256을 확인한다(`download_verified`).
  4. `.staging-<id>-<uuid>`에 풀고 데몬과 같은 규칙(`load_module_dir`: `module.toml` 파싱, 진입 파일, `saba-core` 요구 버전)으로 읽고 요청한 ID와 대조한다. 준비 폴더와 기존 폴더의 모듈 ID가 요청과 일치할 때만 기존 `<modules>/<id>`와 바꾼다(`install_staged_module`). 기존 폴더는 `.old-<id>`로 옮겨 두었다가 새 폴더가 자리를 잡으면 지우고, 옮기다 실패하면 되돌린다. 모듈 탐색은 점으로 시작하는 항목을 건너뛰고, 데몬은 기동할 때 모듈·익스텐션 폴더의 `.staging-*`·`.old-*`·`.tmp-*`를 지운다(`utils::remove_install_leftovers`, 설치 도중 끝났을 때 남은 것). 단일 실행 잠금을 못 잡고 계속 가는 경우에는 정리하지 않는다. 또 `.old-<id>`가 있는데 `<id>`가 없으면(옛 폴더를 옮긴 뒤 새 폴더를 두기 전에 끝났다) 지우지 않고 `<id>`로 되돌린다. 그래서 업데이트해도 지워진 파일이 남지 않는다. 묻지 않는 자동 교체(05 §확인, `swap_dir_untouched`)가 남긴 것도 같이 본다: `.<id>.saba-new`는 지우고, `.<id>.saba-old`는 `<id>`가 없으면 되돌리며(지문은 새 판을 넣은 뒤에 적으므로, 지문이 있으면 교체를 마친 뒤 사용자가 지운 것이라 되돌리지 않는다) 있으면 남기고 옮기지 못한 맨 위 점 항목(.env·.git)만 `<id>`로 옮긴다(지문이 없으면 그때 내용으로 적는다)(다음 교체가 지문으로 정리).
  - manifest의 `requires`(예: `{"saba-core": ">=0.1.10"}`)를 못 맞추면 받지 않고 422 `{success:false, error, error_code:"module_dependency_unsatisfied", module, missing_dependencies:["saba-core >=0.1.10 (installed 0.1.9)"], required_core?:"0.1.10"}`로 답한다(로드 실패·시작 응답과 같은 꼴, `unmet_requires_body`).
  5. 새 모듈이 `[install] requires_extensions`로 요구하는 익스텐션을 맞춘다(`service/extensions.rs` `prepare_for_module`). 디스크에 없으면 카탈로그에서 의존 익스텐션과 함께 받고(`POST /api/extensions/:id/install`과 같은 경로), 의존 익스텐션부터 켠다(`ExtensionManager::enable_for_module`). 설치 전 판도 요구하던 익스텐션은 사용자가 일부러 껐을 수 있으므로 다시 켜지 않는다(이번에 새로 받은 것은 켠다). 처음 설치면 요구하는 것을 모두 켜고, 업데이트면 새로 필요해진 것만 켠다. 켠 것마다 그 익스텐션의 `daemon.startup`을 돌린다. 결과는 응답의 `extensions:{installed:[id], enabled:[id], failed:[{id, error, error_code, related, required_core?}]}`다(`required_core`는 사바쨩이 모자라 켜지 못했을 때 요구 버전). 모듈 설치는 이미 끝났으므로 익스텐션 실패는 `success:true`인 채 `failed`로만 알린다. GUI는 켠 것을 알림으로, 실패를 경고로 보이고 익스텐션 목록을 새로 받는다. CLI `module install`도 같은 문구를 낸다.
  - 실패도 HTTP 200 `{ok:false, error}`로 돌려준다.
- **신뢰 표시 알림**: 서명된 카탈로그에서 받지 않았거나(`unverified`) 받은 뒤 바뀐(`modified`) 모듈로 인스턴스를 만들면 `POST /api/instances` 응답에 `module_trust`와 `warnings[{code, module}]`가 실린다. 알림일 뿐 만들기·실행은 막지 않는다(`module_audit.rs` `trust_warnings`). CLI는 경고 줄로 보인다.
- **`DELETE /api/modules/:id`** 요청을 받으면 데몬은 모듈을 다시 탐색한다. `[module].name`이 일치하는 모듈의 실제 `source`만 삭제한다. ZIP이면 압축을 푼 `.extracted/<name>`도 정리한다. 로드에 실패한 폴더는 `module.toml`과 오류 기록이 있을 때 폴더 이름으로 제거할 수 있다. 서버가 시작 중이거나 실행 중인 서버가 해당 모듈을 사용하면 409 `module_in_use`를 돌려준다.

### 5.3 업데이터

- `check_for_updates`가 같은 manifest에서 **설치된 모듈만** 골라 버전을 비교한다(`D:updater/src/lib.rs`). 새 모듈 설치는 목록 화면(§5.2)의 몫이다.
- **업데이트한 모듈의 익스텐션**: 앱 업데이트로 모듈이 바뀌면 새 판의 `[install] requires_extensions` 중 디스크에 없는 것을 카탈로그에서 받고 켠다(§5.2의 `prepare_for_module`과 같은 일, `service/extensions.rs` `prepare_after_update`). 대상은 완료 마커 `update-complete.json`의 `updated_components` 중 `module-*`이고, 데몬이 마커에 `extensions_prepared: true`를 먼저 적어 마커 하나에 한 번만 한다(`UpdateCompletionMarker::take_unprepared_at`). 업데이터가 적용하면 다시 뜬 데몬이 기동 때, 데몬이 바로 적용하면(`POST /api/updates/apply`) 적용 뒤에 한다(`UpdateState::modules_updated`). 옛 판이 요구하던 목록은 남지 않으므로 이미 깔린 익스텐션은 켜짐 상태를 그대로 둔다(사용자가 껐을 수 있다). 결과는 데몬 로그에만 남고, 받지 못한 익스텐션은 시작할 때 `extension_required`로 알린다.
- 무결성 검사는 업데이터가 적용할 때 zip에서 푼 파일마다 기록한 SHA-256(`<data_dir>/installed-files.json`)과 디스크 파일을 비교한다. manifest의 zip 해시와는 비교하지 않는다 (`D:updater/src/integrity.rs`). 설치기로 처음 깐 모듈은 기록이 없어 결과에 나오지 않는다.
- **installer**: 고른 모듈의 `requires_extensions`를 `ext-<id>`에서 받아 설치하고, 받은 것을 `config.json`의 `extensions.enabled`에 더해 켜 둔다(`installer/core/src/lib.rs` `enable_extensions`, 있던 항목은 그대로). 데몬은 시작할 때 이 목록을 읽는다. 모듈 목록도 같은 manifest의 `module-*`에서 만든다(`installer/gui/src-tauri/src/lib.rs` `get_available_modules`, `installer/core/src/release.rs` `modules`). 하드코딩 폴백은 없고, 받지 못하면 화면이 알린다.

### 5.4 모듈 메이커 (새 모듈을 만드는 길)

- 메이커 스킬과 도구는 모듈 저장소 `maker/`에 있고 앱에 싣지 않는다. 사용자는 에이전트별로 받는다: Claude Code는 받은 저장소의 `.claude/skills/`, Codex는 스킬 설치기, 그 밖은 저장소의 `AGENTS.md`. Claude Code 플러그인 마켓은 아직 열지 않았다(사용자 지시). 메이커 버전은 `maker/.claude-plugin/plugin.json`, 맞는 데몬은 `maker/SKILL.md` 머리의 `metadata.saba-core`다.
- 데몬은 `GET /api/maker`(`D:src/ipc/handlers/maker.rs`)로 이 PC의 경로(`saba-core`·러너, 데몬 venv Python, 공용 런타임 `<data_dir>/python-shared`, 모듈 폴더)와 받는 스키마 버전, 저장소·가이드 주소만 알려 준다. CLI `module maker`(`--json`이면 그대로)와 GUI `ModuleMakerCard`가 이것을 쓰고, 메이커 `check.py`는 `saba-chan-cli module maker --json`으로 `--saba-core`·공용 런타임을 채운다.
- 여러 정규식이 같은 머리나 이름 규칙을 쓰면 메이커는 그 조각을 `[patterns]`에 한 번 두고 `{이름}`으로 참조한다(§1.2 `[patterns]`, saba-core 0.1.14-beta.2 이상을 요구한다). 조각을 고치면 그것을 쓰는 정규식이 모두 함께 바뀐다.
- 직접 만든 모듈은 모듈 폴더에 두면 확인되지 않은 모듈로 격리 실행된다(§5.2 신뢰 표시). 공개하려면 모듈 저장소 PR을 거쳐 다음 릴리스 manifest에 실린다(§5.1).

---

## 6. 불일치, 죽은 코드, 미완성, 원칙 위반

### 6.1 로더와 모듈·문서 사이의 불일치
현재 알려진 항목 없음.

### 6.2 데몬 측 죽은 코드와 stub
현재 알려진 항목 없음.

### 6.3 모듈 측 미완성과 버그
현재 알려진 항목 없음.

### 6.4 데몬 프로토콜과 운영 문제
현재 알려진 항목 없음.

### 6.5 [원칙 위반] 모듈 지식이 데몬 바깥이나 데몬 하드코딩에 있는 곳

| # | 위치 | 내용 | 원칙 |
|---|---|---|---|
| 9 | `M:palworld/lifecycle.py` `_ue4_ini()`(ue4-ini), `zomboid`/`palworld` `install_server`(steamcmd), `M:terraria/lifecycle.py` `validate`·`install_server`·`get_launch_command`(xna) | 모듈이 플러그인(`extensions.*`)을 Python import로 직접 사용(공용 `load_extension` 한 길로 모았다). 데몬은 import 가드로 꺼진 익스텐션 import만 막는다 (`D:src/plugin/mod.rs`) | 플러그인 기능 주입은 데몬이 중개해야 하는데, 모듈과 플러그인이 직접 결합 |
| 10 | `modules/daemon_rcon.py`, palworld, zomboid 콜백 | 모듈이 데몬 HTTP API를 역호출(rcon/rest/stdin). 토큰과 `SABA_IPC_URL`을 쓴다 | "매뉴얼"인 모듈이 능동 클라이언트로 동작. 경계가 모호함 |

---

### 부록: 핵심 수치
- 데몬의 lifecycle 호출 함수는 §2.3 표에 있다. 모듈의 `start`는 지워졌다.
