# 03. 익스텐션(= 플러그인) 시스템 — 코드 기준 분석

> 기준: saba-chan 저장소 (daemon, GUI, CLI) + saba-chan-extensions 저장소 (steamcmd, ue4_ini, xna, desktop_pet).
> 모든 내용은 코드에서 직접 추출했다. README와 그 밖의 문서는 참고하지 않았다(오래된 문서로 간주).
> 경로 약어: `ext/` = `saba-chan/src/extension/` (`mod.rs` 매니저 구조체·목록, `manifest.rs` manifest 타입·검사·`FIRED_HOOKS`, `error.rs`, `discovery.rs` 탐색·마운트, `enable.rs` 켜기·끄기·지우기, `hooks.rs` hook·명령·slot·`HookPlan`, `event_hooks.rs` 이벤트 hook 디스패처, `remote.rs` 원격 목록·패키지 설치, `state.rs` 번역·설정 저장), `plg/` = `saba-chan/src/plugin/mod.rs`, `EXT/` = `saba-chan-extensions/`.

---

> **요약**: 익스텐션 저장소에는 `desktop_pet`, `steamcmd`, `ue4_ini`, `xna`가 있다. 활성 목록과 익스텐션 글로벌 설정은 `<data_dir>/config.json`의 `extensions.enabled`, `extensions.settings`에 저장된다.

## 0. 용어 정리: "plugin" vs "extension" (프로젝트 오너 프레이밍 대비)

프로젝트 오너가 정의한 구조는 다음과 같다.

- **daemon** = 서비스의 주인. 모든 기능은 daemon을 거친다.
- **interface** (GUI/CLI) = 스스로는 아무것도 못 한다.
- **module** = Python으로 된 게임 서버 "매뉴얼".
- **plugin** (코드상 이름은 **extension**) = Python. daemon에 기능을 붙이거나 interface에 컴포넌트를 주입한다. 자유롭게 커스터마이즈할 수 있다.
- **server-chan** = daemon과 함께 쓰는 Discord 봇.

코드에서 이 단어들이 실제로 어떻게 쓰이는지는 다음과 같다.

| 코드상 이름 | 실제 의미 | 근거 |
|---|---|---|
| `crate::plugin` (`src/plugin/mod.rs`) | **개념이 아니라 실행기**다. "Python 파일 하나를 `python <file> <function>`로 띄우고 stdin JSON → stdout JSON을 주고받는 러너"일 뿐이다. **module의 `lifecycle.py`와 extension hook이 둘 다** 이 러너를 쓴다. | `plg/`. module 호출 예: `supervisor/status.rs`·`console.rs`·`queries.rs`…. extension 호출: `ext/hooks.rs` |
| `crate::extension` (`src/extension/`) | 오너가 말하는 "plugin". manifest 기반이고, hook, 명령, GUI/CLI 슬롯, instance_fields, config_fields를 가진다. | `ext/manifest.rs` |
| `ipc::ExtensionInfo` / `ExtensionListResponse { modules }` | 이름은 extension이지만 **실제로는 module 정보**다(명명 혼동). | `src/ipc/mod.rs`, `handlers/server.rs` |
| GUI `selectedExtension` | AddServer 모달에서 **module 이름**을 담는 상태다. | `saba-chan-gui/src/components/Modals/AddInstanceNewServer.tsx` |
| updater의 extension 업데이트 | 릴리즈 manifest의 `ext-<id>` 항목. 로컬 버전은 `extensions/*/manifest.json`의 id·version으로 읽는다. 데몬의 익스텐션 목록(`fetch_remote`)과 같은 manifest를 본다. | `updater/src/lib.rs`, `src/extension/remote.rs` `fetch_remote` |

**결론**: 코드에서 "plugin"과 "extension"은 서로 다른 계층이다. `plugin`은 Python 프로세스 실행 프로토콜이고, `extension`은 그 위의 확장 시스템이다. 오너가 말하는 "plugin"은 코드의 `extension`에 해당하고, 코드의 `plugin` 모듈은 module과 extension이 공유하는 하위 런타임이다.

---

## 1. Extension manifest.json 스키마 (Rust 역직렬화 기준)

### 1.1 `ExtensionManifest` (`ext/manifest.rs`)

| key | Rust 타입 | 필수/기본값 | 코드에서 실제 사용 여부 |
|---|---|---|---|
| `schema_version` | `u32` | `0` | `parse_manifest()`(`ext/manifest.rs`): `1`이면 모르는 키·발화되지 않는 hook·없는 python_modules 참조가 오류, `0`이면 같은 문제를 경고로만 남기고, 더 큰 값은 거부한다. 현재 네 manifest(desktop_pet·steamcmd·ue4_ini·xna) 모두 `1`이다. |
| `id` | `String` | **필수** | discovered 맵의 키. 영문·숫자·`-`·`_`만 허용한다(`ext/manifest.rs`). 스캔 시 폴더 이름이 id이거나 하이픈을 밑줄로 바꾼 이름이어야 한다(`ext/discovery.rs`). `mount()`는 `manifest.id == ext_id`를 검사한다(`ext/discovery.rs`). |
| `name` | `String` | **필수** | 목록과 로그 |
| `version` | `String` | **필수** | 업데이트 비교(SemVer, 파싱 실패 시 문자열 비교 `ext/remote.rs`), 익스텐션 간 의존성 버전 검사 |
| `description` / `descriptions` | `String` / `HashMap` | `""` / `{}` | 목록. `GET /api/extensions?lang=`이 GUI 언어에 맞는 `descriptions` 항목으로 바꿔 준다(`handlers/extension.rs`). |
| `author` | `String` | `""` | 목록 |
| `min_app_version` | `Option<String>` | `None` | enable(`ext/enable.rs`), 패키지 설치(`ext/remote.rs`)에서 강제하고, 목록·원격 목록에 `incompatible`로 표시한다(`ext/mod.rs`·`ext/remote.rs`). |
| `dependencies` | `HashMap<String,String>` | `{}` | 커스텀 디시리얼라이저 `deserialize_dependencies` (`ext/manifest.rs`): 배열 `["a"]` → `{"a":"*"}`, 맵은 그대로 받는다. 공식 manifest는 맵(`{}`)을 쓰고, 배열은 0.1.13까지 배포한 공식 익스텐션의 설치된 사본(`[]`)을 읽으려고 남긴다. enable/disable/unmount 검증에 쓰인다(아래 3.3). |
| `python_modules` | `HashMap<String,String>` | `{}` | 모듈 키 → 익스텐션 디렉토리 기준 상대경로. hook 바인딩과 명령이 참조한다(`ext/hooks.rs`). 값은 폴더 안 상대 경로만 받는다(모듈 `entry`와 같은 `utils::is_inner_relative_path`): 빈 값, 절대 경로, `..`·`.`가 든 경로는 `schema_version`과 무관하게 manifest 오류다. 신뢰 판정(`sandbox::component_in`)도 `..`·`.`가 든 진입점은 어느 구성요소에도 넣지 않는다. |
| `hooks` | `HashMap<String, HookBinding>` | `{}` | hook 이름 → 바인딩. 이름은 `FIRED_HOOKS`의 것이거나 이벤트 버스를 따르는 `event:<종류>`(§2.3 끝)다. |
| `gui` | `Option<GuiManifest>` | `None` | 번들/스타일 서빙에 쓰인다(`handlers/extension.rs`). `gui.slots`는 GUI가 읽는다(4.2). |
| `cli` | `Option<CliManifest>` | `None` | `/api/extensions` 응답에 그대로 실린다. `cli.slots`는 데이터 slot 선언이다(4.3). 인터페이스는 이 원본 대신 정규화된 `slots`를 읽는다. |
| `module_config_section` | `Option<String>` | `None` | **읽는 코드가 없다(dead 필드)**. module.toml의 익스텐션별 설정은 범용 `[extensions.<id>]` 섹션으로 받아 그대로 넘긴다(`module_loader/raw.rs`). |
| `instance_fields` | `HashMap<String, FieldDef>` | `{}` | disable/remove/unmount/install 시 "사용 중" 판정(`ext/discovery.rs`). **default 값을 인스턴스에 주입하는 코드는 없다.** |
| `config_fields` | `HashMap<String, FieldDef>` | `{}` | 목록 응답에만 실린다. 값 저장은 `config.json`의 `extensions.settings.<id>`. 스키마 검증은 없다. |
| `i18n_dir` | `Option<String>` | `None` | `load_i18n()` → `<dir>/<i18n_dir>/<locale>.json`. `i18n_dir`은 `..` 없는 상대 경로이며 실제 경로도 익스텐션 폴더 안이어야 한다. 중간 링크·정션도 거부한다. 위반하면 locales를 비우고 경고한다. locale은 한 단계 경로 이름이어야 한다(`ext/state.rs`). |
| `priority` | `i32` | `100` | 같은 hook·명령을 여러 익스텐션이 가질 때의 순서. 작을수록 먼저, 같으면 id 순(`ext/manifest.rs`·`ext/hooks.rs`). |
| `commands` | `Vec<ExtensionCommand>` | `[]` | 인스턴스 명령 카탈로그에 더하는 명령(`ext/manifest.rs`). `GET /api/instance/:id/commands`에 실리고(모듈의 정식 이름과 별명이 우선, `service/command/catalog.rs`), `POST /api/instance/:id/command`가 `plan_command`로 실행한다(`service/command.rs`, `extension/hooks.rs`). |
| `permissions` | `ModulePermissions` | 모두 false | 코드가 쓰는 위험한 능력 선언. 모듈 `[permissions]`와 같은 표다(02 문서 §1). 실행을 막거나 풀지 않고, `GET /api/extensions/:id/audit`(모듈 audit과 같은 모양)와 CLI 도구 `saba-core extension audit <폴더>...`가 코드와 대조해 선언하지 않은 능력을 알린다. |
| `runtime` | `plugin::Runtime` | `{"persistent": false}` | 실행 방식. 모듈 `[runtime]`과 같은 표다(02 §1.2). `persistent: true`면 hook·명령의 Python을 진입 파일마다 오래 사는 작업자 하나로 부른다(02 §2.1 끝). 격리해서 돌리는 익스텐션(확인되지 않았거나 고친 것)은 단발로 돈다. 실행기가 호출 때 manifest.json에서 읽고, 기본값이면 목록 응답에 싣지 않는다. saba-core 0.1.14-0부터 받는다(옛 데몬은 `schema_version: 1` manifest를 모르는 키로 거부한다). |

### 1.2 하위 구조체

- **`HookBinding`** (`ext/manifest.rs`): `module: String`(필수, `python_modules`의 키), `function: String`(필수), `condition: Option<String>`.
- **`GuiManifest`** (`ext/manifest.rs`): `bundle`, `styles`, `assets: Option<String>`, `builtin: Option<bool>`, `slots: HashMap<String, Value>`.
  - `assets`(saba-core 0.1.14-beta.2): 번들이 처음 쓸 때 받는 정적 파일(그림 등) 폴더. 익스텐션 폴더 기준 상대 경로다(예: `gui/assets`). 데몬이 `GET /api/extensions/:id/gui/assets/*path`로 번들과 같은 조건에 서빙하고(4.1 보안), 번들은 `host.assetUrl(이름)`으로 받는다(4.5). 그림을 번들에 data URI로 넣지 않아도 되어, 번들이 작아지고 쓰지 않는 그림을 읽지 않는다. 이 키를 모르는 데몬은 schema v1 manifest를 모르는 키로 거부하므로, 쓰는 익스텐션은 `min_app_version`을 이 버전 이상으로 둔다. 목록 응답의 `gui`에는 선언했을 때만 실린다.
  - `builtin`은 daemon에서 읽지 않는다.
  - `slots`는 slot id → 표시 정보 `{label?, icon?, description?}`이다(옛 모양인 컴포넌트 이름 문자열도 받고 빈 표시 정보로 본다). 데몬은 검사하지 않고 `/api/extensions`의 `gui`에 그대로 싣는다. GUI가 slot 표와 대조하고, 창마다 읽을 번들을 고르고, 탭·버튼·카드 이름을 정한다(4.2). `bundle` 없이 `slots`만 써도 된다(설정 탭 자동 폼).
- **`CliManifest`** (`ext/manifest.rs`): `slots: HashMap<String, Value>`. 데이터 slot 선언(4.3). 값은 항목 하나 또는 배열이다.
- **`FieldDef`** (`ext/manifest.rs`): `type`(필수), `default: Option<Value>`, `optional: Option<bool>`.
- **`ExtensionCommand`** (`ext/manifest.rs`): `name`, `label?`, `description?`, `risk?`(safe/caution/danger), `inputs[]`(모듈 명령과 같은 `CommandInput`), `module`, `function`, `condition?`.

알 수 없는 키는 `serde_ignored`로 모아 schema v1이면 오류, v0이면 경고(`warnings`, 목록 응답에 실림)로 처리한다(`ext/manifest.rs`).

### 1.3 실제 manifest에는 있는데 코드가 무시하는 것

| 키 / 값 | 위치 | 상태 |
|---|---|---|
| (닫힘) `instance_fields.ue4_ini_enabled`, `ue4_ini_section` | `EXT/ue4_ini/manifest.json` | 값을 넣는 코드가 없어 지웠다(palworld는 `requires_extensions`로 사용 중이 된다). |

### 1.4 코드는 지원하는데 실제 manifest에서 안 쓰는 것

- `gui`·`i18n_dir`: desktop_pet만 쓴다(`gui.bundle`·`styles`·`assets`·`slots`, `i18n_dir = "locales"`). steamcmd·ue4_ini·xna에는 없다.
- `commands`, `priority`, `config_fields`, `cli`: 현재 manifest에서 쓰지 않는다.
- `dependencies`의 비-익스텐션 컴포넌트 키: HTTP enable은 `enable()`이 `{"saba-core": APP_VERSION}`을 넘기므로(`ext/enable.rs`) `saba-core` 버전 요구는 검사된다. 그 밖의 컴포넌트 키(`gui` 등)에 버전을 쓰면 설치 버전을 모르므로 활성화할 수 없다(`ext/enable.rs`).
- `condition` 패턴은 `instance.ext_data.<key>` 하나뿐이다(`ext/hooks.rs`). 그 외 패턴은 warn을 남기고 false로 처리한다.

### 1.5 원격 목록 항목 (`RemoteExtensionInfo`, `ext/remote.rs`)

```
릴리즈 manifest 컴포넌트 "ext-<id>": { version, url, sha256, asset, install_dir?,
  meta: { name, description, descriptions?, icon?, author, min_app_version?, dependencies(배열|맵), has_gui, has_i18n } }
→ RemoteExtensionInfo { id, name, version, description, descriptions{언어:설명}, has_icon, author, download_url(=url), sha256, asset,
                        install_dir?, min_app_version?, incompatible?, dependencies, has_gui, has_i18n, tags[], homepage? }
```

`descriptions`는 익스텐션 manifest의 `descriptions` 그대로, `icon`은 폴더에 `icon.png`가 있을 때 익스텐션 저장소 커밋의 GitHub raw 주소다(`versions.py --extensions-ref`). 데몬은 `icon` 주소를 응답에서 빼고 `has_icon`만 싣는다. 그림은 데몬이 받아 두고 `GET /api/store/icons/ext-<id>`로 준다(01 §사바 스토리지 목록 캐시).

`from_release`(`ext/remote.rs`)가 `meta`를 바탕으로 `version`·`download_url`·`sha256`·`asset`·`install_dir`을 덮어쓰고, id는 컴포넌트 키에서 `ext-`를 뗀 값이다. `meta`는 코어 릴리즈 워크플로의 `versions.py`가 익스텐션 manifest에서 만든다(`D:scripts/versions.py`). `tags`/`homepage`는 넣지 않는다. `install_dir`은 폴더 이름을 쓰므로 `extensions/ue4_ini`다. `install_dir`과 `asset`은 daemon이 읽지 않는다(설치 폴더는 `ext_dir_on_disk`가 정한다, `ext/discovery.rs`).

---

## 2. Hook 시스템

### 2.1 Python 호출 프로토콜 (`plg/`)

- **명령**: `<venv python> <절대경로 module.py> <function>`. Python 경로는 `python_env::get_python_path()`(`plg/`)에서 얻는다. 매 호출마다 새 프로세스를 띄우는 short-lived 방식이다. manifest `runtime.persistent`를 밝힌 익스텐션은 진입 파일마다 오래 사는 작업자 하나로 부른다(같은 함수·같은 context·같은 답, 02 §2.1 끝).
- **stdin**: context JSON 한 덩어리. 쓴 다음 바로 닫는다(`plg/`).
- **stdout**: 최대 4 MiB를 모아 하나의 JSON으로 파싱한다. 실패하면 비어 있지 않은 마지막 줄을 JSON으로 파싱한다(앞의 print 무시). 둘 다 실패하면 `module_bad_output`, 상한 초과면 `module_output_too_large`, 종료 코드가 0이 아니면 `module_crashed`다.
- **stderr**: 줄 단위로 스트리밍한다. `PROGRESS:{json}` 줄은 `ExtensionProgress{percent,message,step,total,label}`로 파싱해 콜백을 호출하고 `LOOPBACK:`·`HOST:`는 중계로 처리하고 그 줄을 로그에 넣지 않는다. 나머지는 계속 비우고 마지막 200줄, 합계 64 KiB를 보존한다. 앞의 줄은 debug 로그로만 남긴다.
- **env**:
  - `PYTHONIOENCODING=utf-8`, `PYTHONUNBUFFERED=1`
  - 데몬 연결 정보 `SABA_IPC_PORT`, `SABA_IPC_URL`, `SABA_LANG`(IPC 토큰은 0.1.12부터 넣지 않는다)(요청의 `Accept-Language`, 없으면 config.json `gui.language`) (`plg/`).
  - `PYTHONPATH = <import 가드 폴더>:<extensions_dir의 부모>:<data_dir>/python-shared:<기존 PYTHONPATH>`. extensions 디렉토리의 **부모**를 넣으므로 `import extensions.steamcmd`가 동작한다. `sitecustomize.py`는 표준 라이브러리 경로를 먼저 두고, 활성 익스텐션 외의 `extensions.<id>` import를 거부한다.
  - `SABA_ENABLED_EXTENSIONS=<콤마 목록>`: `config.json`의 `extensions.enabled`에서 읽고, 목록이 없으면 빈 값으로 항상 설정한다(`plg/`).
  - import 가드: 데이터 폴더의 `python-guard/sitecustomize.py`(`plg/`, `src/plugin/sitecustomize.py`)가 `SABA_ENABLED_EXTENSIONS`에 없는 `extensions.<이름>` import를 `ModuleNotFoundError`로 막는다(`-`와 `_`는 같게 본다).
  - 공용 파일(`i18n.py`, `daemon_rcon.py`, `common_locales.json`, `saba_audit.py`)을 `<data_dir>/python-shared`에 내장본과 같게 맞춘다(`plg/` `ensure_shared_modules`).
- **확인되지 않은 익스텐션**: 플랫폼과 관계없이 모듈과 같은 거부·동의 정책을 따른다(02 문서 §2.1). Windows는 AppContainer를, 리눅스는 bubblewrap을 쓴다. `bwrap`을 쓸 수 없는 리눅스와 macOS는 격리할 수 없으므로 현재 파일 지문에 대한 동의가 없으면 `sandbox_unavailable`·`isolation_unsupported`와 `component`를 돌려준다. 모듈이 import하는 익스텐션도 각각 자기 동의가 있어야 격리 없이 실행할 수 있다. 모듈의 동의로 다른 익스텐션까지 승인하지 않는다.
  - hook은 확인된 모듈의 인스턴스에도 불리므로 config의 `instance_dir`·`working_dir`·`install_dir`은 읽기만 준다. 쓸 수 있는 곳은 그 실행의 뿌리 안 전용 폴더 `<data_dir>/sandbox-data/<꼬리표>/extension-data/<이름>`이고(공용 `extension-data/<이름>`이 아니다, 02 §2.1) 경로는 환경 변수 `SABA_EXTENSION_DATA_DIR`로 받는다. 모듈이 익스텐션을 import해 쓸 때(SteamCMD 등)는 `SABA_EXTENSION_DATA_ROOT/<id>`에 쓴다(격리된 모듈은 그 모듈만의 뿌리를 받는다, 02 §2.1). 이 경로는 공용 도우미 `daemon_rcon.extension_data_dir(<id>)`(saba-core 0.1.14-beta.2, 02 §2.5)로 얻는다: steamcmd의 포터블 SteamCMD 폴더와 xna의 받은 파일 보관 폴더가 쓴다. 인스턴스 폴더에 써야 하는 익스텐션은 비격리 동의가 있어야 한다. 데몬의 비밀 파일과 `backups/`는 상속을 끊어 두어 이 읽기 권한이 닿지 않는다(02 §2.1).
  - `server.pre_start`가 돌려준 `log_follower.program`도 모듈의 실행 대상과 같이 검사한다(인스턴스 폴더·사용자가 정한 서버 폴더 안, 셸 거부, `env_vars`의 `PATH`·`PATHEXT` 버림). 막히면 시작 결과가 `launch_outside_instance`다.
- **타임아웃과 자리**: 기본 `DEFAULT_PLUGIN_TIMEOUT_SECS = 120`이다. 함수 이름이 `install_server`면 설치 자리 2개를 쓰고, 훅을 포함한 나머지 호출은 일반 자리 8개를 쓴다. 기한은 자리 대기·내부 선조회·Python 환경 준비·실행 전체를 포함한다. 내부 선조회는 바깥 자리와 절대 기한을 재사용한다. 재진입은 바깥 자리를 빌리거나 캐시만 쓰고 캐시가 없으면 실패한다. 상한·정리 규칙은 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)을 따른다.
- **오류 필드**: 실행기와 훅은 [01 §7.1](01-daemon-core.md#71-srcpluginmodrs-python-모듈익스텐션-실행기-단발-프로세스)의 공통 오류를 유지한다. `error_code`·`module`·`function`·`phase`·`stderr_tail`을 문자열 하나로 바꾸지 않는다. 로컬은 stderr 끝을 보존하고 원격은 빼며, 원격 문자열의 IP·비밀값·절대 경로를 가린다. 모듈이 정한 실패 코드와 메시지는 유지한다.

### 2.2 디스패처 (`ext/hooks.rs`, `ext/hooks.rs`)

- `hooks_for(name)`(`ext/hooks.rs`): **enabled**이면서 해당 hook을 가진 익스텐션 목록. `priority`, 그다음 id 순으로 정렬한다.
- `plan_hook(name, ctx, only)`(`ext/hooks.rs`): 매니저 락 안에서 실행 목록만 정한다.
  1. 부를 익스텐션마다 context를 따로 만들고, `extension_config`에는 그 익스텐션 자신의 설정만 `{<id>: {k: v}}` 형태로 넣는다(`ext/hooks.rs`). 다른 익스텐션의 설정은 넘기지 않는다. 명령(`plan_command`)도 같다.
  2. `context.extension_data`로 `condition`을 평가한다(bool, 0이 아닌 숫자, 비어 있지 않은 문자열이면 true).
  3. `python_modules[binding.module]` 경로를 정한다. 없는 모듈이면 그 호출은 Err 결과가 된다.
- `HookPlan::run(timeout)`(`ext/hooks.rs`): **락 밖에서** 순서대로 실행한다. 결과에 `handled == true`가 있으면 **나머지 익스텐션을 건너뛴다**. 에러가 나거나 `success:false`로 답하면(Python 예외·격리 거부 포함) warn으로 기록하고 계속 진행한다(graceful). 결과를 버리는 호출부도 이 기록이 남는다.
- `run_hook` = `run_hook_timed(…, 120)`(`ext/hooks.rs`). `run_hook_to(ext_id, …)`(`ext/hooks.rs`)는 익스텐션 하나에만 보낸다.
- 결과 병합: 디스패처는 병합하지 않고 `Vec<(ext_id, Result<Value>)>`를 반환한다. 해석은 호출부마다 다르다(아래 표).

### 2.3 daemon이 발화하는 hook 전수 목록

`FIRED_HOOKS`(`ext/manifest.rs`)가 이 목록을 코드로 갖고 있고, manifest 검증이 이 목록을 기준으로 한다.

| hook | 발화 위치 | 트리거 / 경로 | 동기성 · 타임아웃 | context 키 | 결과 사용 |
|---|---|---|---|---|---|
| `daemon.startup` | `src/main.rs` | daemon 기동 직후 | `tokio::spawn` 백그라운드, 120s | `{}` (+extension_config) | 결과마다 `success`(기본 true), `message`, `error` → `ExtensionInitTracker`(`/api/extensions/init-status`) |
| `daemon.startup` (재발화) | `service/extensions.rs` | `POST /api/extensions/:id/enable` 성공 후 | spawn, 120s | `{}` | `run_hook_to`로 **방금 켠 익스텐션에만** 보낸다. |
| `daemon.shutdown` | `src/main.rs` | 종료 경로(Ctrl-C/SIGTERM, 종료 API, 워치독) | 동기(await), hook 120s, 전체 30s 상한 | `instances[] {id,name,module,extension_data,instance_dir}` | `handled` 여부를 로그로만 남긴다 |
| `server.pre_start` | `supervisor/start.rs` `run_pre_start_hook` (non-managed start, managed start. 문맥은 `plan_start`) | 서버 시작, 시작 전 검사(이미 켜짐·모듈 의존성·필수 익스텐션·포트 충돌)를 통과한 뒤 | 동기, 120s | 공통 + `config`(시작 설정, 비밀 값은 `***`), `managed`(bool). 두 시작 방식이 같은 키를 받는다 | 결과는 `server.stop`·`server.status`와 같은 규칙(`extension::hook_answer`)으로 읽는다: `handled:true`인 답이 먼저, 없으면 익스텐션의 실패(호출 실패·예외·`success:false`)를 답으로 쓰고 데몬이 대신 띄우지 않는다. `handled:true` + `success!=true` → 에러를 반환한다. `success:true`이면 `log_follower{program,args,working_dir,description,interactive,strip_prefix,env_vars}`로 `ManagedProcess::spawn`(interactive) 또는 `spawn_log_follower`를 실행한다. 그 결과를 그대로 반환하고 기본 시작 로직을 건너뛴다. |
| `server.stop` | `supervisor/stop.rs` `stop_server_inner` | `stop_server` 진입 직후, 정지 전 | 동기, 120s | 공통 | `handled:true`이면 cooldown을 기록하고 그대로 반환한다. 익스텐션이 Err이거나 `success:false`이면 실패를 반환한다(`extension::hook_answer`) |
| `server.status` | `supervisor/status.rs` `get_server_status` | `GET /api/instance/:id/status` | 동기, 120s | 공통 | `handled:true`이면 그대로 반환한다. 맡은 답이 없고 익스텐션이 Err이거나 `success:false`이면 그 실패를 상태 답으로 준다(`extension::hook_answer`) |
| `server.list_enrich` | `service/servers.rs` `enrich_results` | `GET /api/servers`, `extension_data`가 비어 있지 않고 캐시에 답이 없는 인스턴스마다 **함께** 실행(한 번에 4개까지, `LIST_ENRICH_AT_ONCE`) | 동기, **10s**, 결과를 30s TTL 캐시(`ipc/mod.rs`) | `instance_id, instance_name, module, extension_data, instance_dir` | `handled`와 무관하게 첫 번째 Ok를 캐시한다(실패는 캐시하지 않음). `handled:true`이면 `status`와 `extension_status[<res.extension_id or "default">]`를 채운다. `handled:true` 결과의 `status_line`(짧은 한 줄, 경로·비밀값 금지)은 디스코드 `/사바쨩 상태`에 나간다(05 §4 heartbeat `statusLine`) |
| `server.post_create` | `service/instance/create.rs` `create` | 인스턴스 생성(`POST /api/instances`), `instance_store.add` 성공 직후 | `tokio::spawn` 백그라운드, 120s. 결과를 기다리지 않고 바로 네이티브 프로비저닝으로 넘어간다 | 공통 + `migration` | 결과를 버린다. 프로비저닝과 동시에 돈다 |
| `server.pre_delete` | `service/instance/mod.rs` `pre_delete_hook` | 인스턴스 삭제 | 동기, 120s | 공통 | `handled`이면 2초 대기한다(파일 잠금 해제용) |
| `server.settings_changed` | `service/instance/settings.rs` `update` | 인스턴스 설정 PATCH, `extension_data`가 비어 있지 않을 때 | 동기, 120s | 공통 + `module_extensions`(module.toml [extensions.*] 전체), `settings`(바꾼 설정, 비밀 값은 `***`) | 결과를 버린다(`_results`) |
| `server.check_update` | `service/server_update/apply.rs` `server_update_status` | `GET /api/instance/:id/check-update`, 그리고 `/api/instance/:id/start`로 새로 켠 뒤 뒤에서(`update_available:true`면 `instance.update_notice {kind:"server"}`, `server.rs` `announce_updates`) | 동기(시작 뒤에는 spawn), 120s | 공통 + `install_dir, install, branch, app_id` | 설치 방식 익스텐션이 설치한 인스턴스에만 부른다(아니면 hook 없이 `{update_available:false, reason:"update_unsupported"}`, 모듈을 읽지 못했으면 판단하지 않고 아래로). 첫 번째 Ok를 그대로 응답한다. 모두 실패하면 오류 응답에 `update_available:false, reason:"check_failed"`를 붙인다(`update_status_from_hooks`). hook이 없으면 `{update_available:false, reason:"no_hook_handled"}`. `install`은 그 모듈 module.toml `[install]` 표 그대로(`method`, `app_id`, `anonymous`, `beta`, `download_size` 등, 없는 키는 빠진다)이고 인스턴스에 복사해 둔 값이 아니다: 모듈이 앱 ID를 바꾸면 기존 서버의 확인도 따라간다. `branch`는 사용자가 고른 브랜치(`extension_data["<방식>_beta"]`), 없으면 `[install].beta`, 그것도 없으면 null. `app_id`는 `install.app_id`와 같은 값으로, 0.1.14-beta.1까지의 익스텐션이 읽는다(`instance/update.rs` `check_update_context`, saba-core 0.1.14-beta.2). 결과에서 데몬과 화면이 읽는 키(모두 선택): `update_available`, `local_buildid`·`remote_buildid`(설치된 빌드와 새 빌드의 번호), `local_build_time`·`remote_build_time`(그 빌드를 받은 때·올라온 때, 유닉스 초), `reason`·`error`. 데몬은 `local_buildid`·`local_build_time`을 인스턴스 `server_build`에 적어 두고(01 인스턴스 필드), GUI는 새 버전 안내 줄과 정보 탭의 새 버전 줄에 `remote_*`를 보인다 |
| `command.<name>` (익스텐션 명령) | `service/command.rs` | `POST /api/instance/:id/command`에서 모듈이 처리하지 않은 양식 | 동기, 120s | 공통 + `running, args` | 명령 목록의 `method`와 `transport`는 `extension`이다. `success: false`이면 실패로 반환한다. 비밀번호 입력은 검증 실패·실행 결과·기록에서 가린다 |

서버 hook(`server.pre_start`·`stop`·`status`·`post_create`·`pre_delete`·`settings_changed`·`check_update`)과 익스텐션 명령은 공통 문맥을 받는다(`extension::hook_context`, 0.1.14-beta.2부터): `instance_id, instance_name, instance_dir, module, extension_data, instance`. `instance`는 REST 비밀번호와 비밀 설정 값(모듈이 password로 선언했거나 이름에 pass·token·secret 같은 낱말이 든 것)을 `***`로 가린 인스턴스다(`extension::redact_for_hooks`). 표의 "+"는 그 hook만 더 받는 키다. `daemon.*`와 `server.list_enrich`는 공통 문맥을 받지 않는다.

manifest에 발화되지 않는 hook을 새로 선언하면 `parse_manifest`가 v1에서 거부, v0에서 경고한다(`ext/manifest.rs`).

**이벤트 hook `event:<종류>`** (`extension/event_hooks.rs`): 데몬 이벤트 버스(01 §`GET /api/events`의 종류: `backup.done`, `instance.exit`, `instance.ready`, `instance.player` 등)에 난 일을 익스텐션이 받는다. 데몬은 익스텐션 이름을 모르고, 버스를 듣는 디스패처 하나가 `plan_hook` 경로(`run_hook_to`)로 넘긴다(`IPCServer::start`가 띄운다).

- 이름: `event:` 뒤에 이벤트 종류(영문 소문자·숫자·`_`·`.`). 종류 목록과 대조하지 않으므로 없는 종류는 받을 일이 없을 뿐 오류가 아니다. `event:`만 있거나 모양이 다르면 다른 hook처럼 "never fired"다. `condition`은 쓸 수 없다(이벤트에는 `extension_data`가 없다, v1 오류·v0 경고).
- context: `{event: <종류>, id: <이벤트 번호>, data: {at, ...이벤트 데이터}}` + 그 익스텐션 자신의 `extension_config`. 결과는 쓰지 않는다. 실패는 다른 hook처럼 로그에만 남는다.
- 넘기는 것: 버퍼에 남는 이벤트(`emit`)만. 지금 붙은 클라이언트에게만 가는 것(`emit_live`: `provision.progress`, `servers.changed`, `instance.update_checked`, `relay.status`)은 넘기지 않는다.
- 격리된 익스텐션(확인되지 않았고 비격리 동의가 없는 것, `sandbox::extension_isolated`): 격리는 데이터 폴더·다른 인스턴스를 가리지만 밖으로 나가는 네트워크는 열어 두므로, 릴레이 알림 채널에 올리는 것과 같은 모양(`relay_agent::relay_event`의 `data`)만 넘긴다. 경로·콘솔 줄·오류 원문은 빠지고, 릴레이에 올리지 않는 종류(`action.run`, `instance.player` 등)는 그 익스텐션에 넘기지 않는다. 확인된 익스텐션과 비격리 동의를 받은 익스텐션은 이벤트 데이터를 그대로 받는다.
- 인스턴스 문맥 없이 부른다: HOST 작업(`instance.stdin`·`instance.rcon`·`instance.rest`)은 `no_instance`다. 그래서 이벤트마다 게임 서버에 명령을 보내지 못한다.
- 상한: 익스텐션마다 줄 하나와 일꾼 하나. 디스패처는 줄에 넣기만 하므로 버스를 막지 않는다. 한 익스텐션의 hook은 한 번에 하나씩(기본 120s 타임아웃) 돌고, 느리거나 실패하거나 패닉해도 다른 익스텐션의 hook은 기다리지 않는다. 줄은 32건까지, 넘치면 가장 오래된 것을 버리고 줄이 빌 때까지 경고를 한 번 남긴다. 디스패처가 버스(256)에 뒤처지면 놓친 수를 경고로 남긴다.

- 업데이트 적용(`POST /api/instance/:id/apply-update`, `service/server_update/apply.rs` `begin_server_update_holding`)과 네이티브 프로비저닝(`service/instance/provision.rs` `install_new_server`)은 hook을 거치지 않는다. **module의 `lifecycle.py install_server`를 직접 호출**하고, module이 공용 `load_extension(i18n, "steamcmd")`(02 §2.5)로 익스텐션을 Python 라이브러리처럼 import한다. apply-update는 `install_method_<방식>`이 켜진 인스턴스만 받는다(`updatable`).

### 2.4 hook × extension 매트릭스

● = 선언했고 daemon이 발화함, 빈칸 = 미선언

| hook | steamcmd | ue4-ini |
|---|---|---|
| server.check_update | ● `check_update` | |

ue4-ini·xna·desktop-pet는 hook을 선언하지 않는다. steamcmd의 condition은 `instance.ext_data.install_method_steamcmd`다.

### 2.5 Python 쪽 엔트리포인트 호환성

| 파일 | `__main__` 디스패치 | daemon context와 맞는지 |
|---|---|---|
| `EXT/steamcmd/steamcmd.py` | `FUNCTIONS = check_update`. 진입점은 공용 `run_lifecycle`이다 | `check_update`는 `install.app_id`, `install_dir`, 브랜치는 `branch`(없으면 `"public"`)를 읽는다. daemon은 `install, branch, app_id, install_dir, extension_data`를 준다(위 hook 표). 원격 buildid를 읽지 못하면(SteamCMD 없음·`app_info_print` 실패·그 브랜치 buildid 없음) `reason:"check_failed", error`를 붙인다. OK |
| `EXT/ue4_ini/ue4_ini.py` | **`__main__`가 없다.** 함수 시그니처도 `(ini_path, …)`라 hook 프로토콜과 맞지 않는다 | hook을 선언하지 않으므로 문제없다. module이 `from extensions.ue4_ini import …`로 쓰는 **순수 라이브러리**다 |
| `EXT/xna/xna.py` | `__main__`가 없다 | hook을 선언하지 않는 **순수 라이브러리**다(terraria `validate`·`install_server`) |

---

## 3. 익스텐션 수명주기

### 3.1 저장 위치

- 익스텐션 디렉토리: `resolve_extensions_dir()` = `$SABA_EXTENSIONS_DIR` → `config.json` `paths.extensions` → `resolve_data_dir()/extensions` (`updater/src/component_dirs.rs` `resolve`). 옮길 때도 폴더 이름은 `extensions`로 둔다(01 §1.5). data_dir은 `$SABA_DATA_DIR`, Windows는 `%APPDATA%/saba-chan`, Unix는 `~/.config/saba-chan`이다.
- 활성 상태: `<data_dir>/config.json`의 `extensions.enabled`. 형식은 정렬된 enabled id 배열이다(`ext/state.rs`).
- 익스텐션 글로벌 설정: 같은 파일의 `extensions.settings`. 형식은 `{ext_id:{k:v}}`(`ext/state.rs`). 옛 `extensions_state.json`, `extensionConfig.json`은 한 번 이 두 키로 옮겨진다(`updater/src/config_file.rs`).
- 테스트 생성자 `new_isolated`는 config.json을 extensions 디렉토리 안에 둔다(`ext/mod.rs`).

### 3.2 발견 (discover / rescan / mount)

- `discover()`(`ext/discovery.rs`): 루트에 있는 `*.zip`을 먼저 푼 뒤 `scan()`을 실행한다. 다운로드와 ZIP 파일은 128 MiB, 항목은 10,000개, 누적 해제 크기는 512 MiB로 제한한다. 모듈 ZIP과 익스텐션 패키지는 같은 해제기(`src/archive.rs`)로 푼다. 상한 검사·경로 규칙·복사는 업데이트 zip과 같은 updater-lib `check_zip`·`zip_entry_path`·`copy_zip_entry`다: 폴더 밖을 가리키는 경로, Windows의 `이름:스트림`, 링크 항목은 거부하고, 권한 비트(SUID 등)는 옮기지 않는다. zip은 `.staging-<id>`에 풀어 manifest를 검사하고, 기존 폴더가 있으면 **새 내용으로 바꿔 끼운 뒤** zip을 삭제한다(`ext/discovery.rs`).
- `scan()`(`ext/discovery.rs`): 하위 디렉토리 중 `manifest.json`이 있는 것(`.`으로 시작하는 임시 폴더 제외)을 등록한다. **폴더 이름이 manifest.id(또는 하이픈→밑줄)와 다르면 건너뛰고**, 로드 실패와 함께 `load_errors`에 남긴다. 이 목록은 `GET /api/extensions`의 `failed`로 나간다(`handlers/extension.rs`).
- `rescan()`(`ext/discovery.rs`): `scan()`과 같다. 기존 항목의 manifest를 다시 읽고 새 항목을 추가한다. 디스크에서 사라진 항목은 그대로 남긴다.
- `mount(id)`(`ext/discovery.rs`): `ext_dir_on_disk`(discovered → `extension_dir`: 하이픈을 언더스코어로 바꾼 이름 → id 그대로. 둘 다 있으면 언더스코어 폴더로, `scan`·신뢰 판정(`sandbox`)도 같은 폴더를 쓴다)로 디렉토리를 찾고, `manifest.id == id`를 검사한다.
- `IPCServer::new`(`src/ipc/mod.rs`)에서 discover를 한 번 실행한다. 상태에 enabled로 되어 있지만 디스크에 없는 익스텐션은 `enabled_but_not_installed()`로 구분한다(`ext/mod.rs`).

### 3.3 enable / disable / remove / unmount

| 작업 | API | 동작 |
|---|---|---|
| enable | `POST /api/extensions/:id/enable` (`handlers/extension.rs`) | `enable()` → `enable_with_versions(id, {"saba-core": APP_VERSION})`(`ext/enable.rs`). `min_app_version`을 먼저 확인한다. dependencies 맵의 각 키를 확인한다. (a) discovered에 있는 익스텐션이면 **enabled 상태여야 하고**, `">=x"`이면 SemVer를 비교한다(`>=`만 지원, `^`/`~` 미지원). (b) 없으면 컴포넌트로 간주하는데, `"*"`이면 `dependency_missing`, 아니면 설치 버전(`saba-core`만 앎)과 비교한다. **의존성을 자동으로 활성화하지 않는다.** 성공하면 상태를 저장하고 그 익스텐션의 `daemon.startup`만 발화한다. 응답에 신뢰 표시 `trust`를 싣고, `verified`가 아니면 `warnings[{code:"extension_unverified"\|"extension_modified", extension}]`도 싣는다(알림일 뿐 켜기는 막지 않는다). |
| disable | `POST …/disable` | **실행 중인 인스턴스만** 검사한다(`handlers/extension.rs`). 역의존성(활성 익스텐션 중 이 id를 dependencies에 둔 것)이 있으면 409 `has_dependents`. 인스턴스의 `extension_data`에서 이 익스텐션의 instance_fields 키 중 하나라도 값이 있으면(true, 비어 있지 않은 문자열·배열·객체, 0이 아닌 숫자) 409 `in_use`(`ext/discovery.rs`). |
| remove | `DELETE /api/extensions/:id` | **정지된 인스턴스까지** 사용 여부를 검사하고(`handlers/extension.rs`), 활성 상태면 disable 검사를 거친 뒤 discovered에서 제거하고, 디렉토리를 `remove_dir_all`하고, `extensions.settings` 항목을 삭제한다(`ext/enable.rs`) |
| mount / unmount | `POST …/mount`, `…/unmount` | 디스크를 건드리지 않고 메모리에서만 등록/해제한다. unmount는 실행 중인 인스턴스만 검사하고 enabled에서도 제거한다 |
| rescan | `POST /api/extensions/rescan` | 위 3.2 |

켜기(`POST /api/extensions/:id/enable`) 실패 본문에는 그 익스텐션 id `extension`이 실린다(`naming_extension`). 설치에서 패키지의 `min_app_version`을 못 맞추면 `install_failed` 대신 `app_version_unsatisfied`(`related[0]` = 요구 버전, `extension`)로 답한다(`stage_package`). 사바쨩이 모자란 거절(`app_version_unsatisfied`, 구성요소가 `saba-core`인 `component_version_unsatisfied`)은 요구 버전을 `required_core`(`">="`를 뺀 버전, 0.1.14-beta.2~)로도 싣는다(`ExtensionError::required_core`). 에러 코드 → HTTP 매핑: `handlers/extension.rs`. not_found/not_mounted/manifest_not_found는 404, dependency_*·component_version_unsatisfied·app_version_unsatisfied는 422, has_dependents/in_use/folder_in_use는 409, id_mismatch는 400.

### 3.4 원격 목록 · 설치 · 업데이트

- **출처**: 최신 릴리즈의 서명된 manifest에 든 `ext-<id>` 컴포넌트다. `ExtensionManager::fetch_remote()`가 `relay::latest_catalog`를 부르고 `from_release`가 `meta`(이름·설명·작성자·`min_app_version`·의존성)와 `version`, `download_url`(R2), `sha256`, `asset`을 목록 항목으로 만든다(`ext/remote.rs`). `manifest_url`, `set_manifest_url`, raw `main/manifest.json`은 없다. 앱보다 새 버전을 요구하면 `incompatible`로 표시한다.
- `GET /api/extensions/manifest`: 원격 목록과 `check_updates_against` 결과를 돌려준다(`handlers/extension.rs`). `updates`에는 원격 판이 더 새롭고, 모듈과 같이 고정·바꾸기 대기가 없는(`AddonChoice::update_version`, 키 `ext-<id>`) 익스텐션만 싣는다.
- `GET /api/extensions/updates`: 업데이트 목록만 돌려준다(`handlers/extension.rs`).
- `POST /api/extensions/:id/install` (body `{download_url?, sha256?}`): body가 없거나 `{}`이면 원격 목록(서명된 카탈로그)에서 URL과 sha256을 찾는다. `download_url`만 주면 그 id의 카탈로그 URL과 같을 때만 카탈로그 sha256으로 받고, 다르면 해시 확인 없이 받지 않고 `sha256_required`로 거부한다. 둘 다 주면 그대로 받되, 카탈로그의 URL·해시와 같을 때만 공식 설치로 기록한다(`install_source`, `handlers/extension.rs`). 받기·검사·압축 해제는 락 없이 `stage_package`로 하고(sha256(있으면), manifest 스키마, id, `min_app_version` 확인, `ext/remote.rs`), 폴더 교체만 write 락 안에서 `install_staged`로 한다. 이미 설치된 익스텐션을 바꿀 때는 버전 고르기·모듈 카탈로그 설치와 같은 판정을 쓴다(`service/extensions.rs` `install_from`): 켜진 서버가 쓰면(모듈 `requires_extensions`와 인스턴스가 더한 필수 익스텐션, 또는 값이 있는 instance_fields, `updates::servers_using`) 409 `in_use`(`related`: 서버 이름), 카탈로그 그대로가 아닌 폴더(손으로 고쳤거나 직접 넣은 것)면 409 `extension_modified`·`extension_unverified`(`updates::hand_modified`)로 받기 전에 거부한다. 받은 뒤에는 서버 시작을 막은 채(`AddonSwapGate::try_hold_starts`) 사용 여부를 다시 보고 바꾸며, 시작·설치가 진행 중이면 `in_use`다. 새로 설치하는 익스텐션에는 이 검사를 하지 않는다. 바꿀 폴더의 `manifest.json` id가 설치할 id와 다르면(`a-b`와 `a_b`처럼 같은 폴더 이름이 되는 다른 익스텐션) `folder_in_use`(`related`: 설치할 id, 폴더 주인 id)로 거부한다(extensions/에 둔 zip도 같다, `ensure_folder_is_free_for`). 옛 폴더는 새 폴더가 자리 잡은 뒤에 지우며 실패하면 되돌린다(`ext/discovery.rs`·`ext/remote.rs`). 빠진 익스텐션 의존성도 차례로 함께 설치한다(`handlers/extension.rs`). 원격 목록에서 받을 때 그 버전이 설치된 버전보다 낮으면 `older_than_installed`로 거부한다(예전 서명 manifest 재전송 방지).
- 업데이터의 일괄 업데이트(`/api/updates/*`)는 설치된 `ext-*`만 비교하고, 적용 뒤 `rescan()`으로 다시 읽는다(`src/ipc/updates/`).
- `D:.github/workflows/publish.yml`의 `prepare` 작업은 `.github/release-addons.env`에서 익스텐션 저장소의 `EXTENSIONS_REF`를 읽는다. 값이 없으면 `main`을 쓴다. `gate` 작업은 `scripts/versions.py manifest --extensions-repo`로 `desktop_pet`, `steamcmd`, `ue4_ini`, `xna`를 각각 `ext-<id>.zip`으로 묶고 앱의 배포 목록에 넣는다.

### 3.5 의존성 처리

- 익스텐션 간 의존성: 현재 네 manifest 모두 `dependencies: {}`다.
- node: 데몬에는 Node 런타임 관리가 없다. 익스텐션 manifest에도 node 의존성을 선언할 방법이 없다.
- Python 의존성: 익스텐션별 requirements 선언이 없다. 공용 venv를 쓴다.

---

## 4. GUI 익스텐션 계약

### 4.1 로딩 경로 (Tauri)

1. Renderer `window.api.extensionList()` → JS 브리지 `saba-chan-gui/src/api/createApi.ts` → Tauri 명령 `daemon_request` → `GET /api/extensions`. 확장 관련 메서드는 `createApi.ts`에 있다. 데몬 요청은 Tauri 셸이 대행한다(토큰 인증 포함, `src-tauri/src/native.rs`, `daemon.rs`).
2. `ExtensionProvider`(`src/contexts/ExtensionContext.tsx`)가 enabled 익스텐션마다:
   - `window.api.extensionGuiBundle(id)` → `GET /api/extensions/:id/gui`(`responseType:'text'`, `createApi.ts`)로 JS 소스 문자열을 받는다. **Blob URL `<script>`**로 실행한다. `ext.gui`가 없으면 요청하지 않는다.
   - 확인되지 않았고 이 PC에서 허락하지 않은 익스텐션(목록의 `gui_allowed:false`, 또는 번들 요청이 403 `extension_gui_unapproved`)은 번들·스타일을 요청하지 않고 한 번 묻는다. 허락하면 `POST /api/sandbox/extension-gui/ext-<id>` 뒤 목록을 다시 받아 로드한다. 거절하면 그 실행에서는 다시 묻지 않고, 설정 > 보안 `ExtensionGuiSection`에서 허락하거나 지운다.
   - 전역 이름 규칙: `window["SabaExt" + PascalCase(id)]`. `-`와 `_` 구분자를 제거하고 다음 글자를 대문자로 바꾼다. steamcmd → `SabaExtSteamcmd`. 번들이 정확히 이 전역을 만들어야 한다.
   - 스타일: `GET …/gui/styles`가 있으면 `<style data-extension=id>`로 넣는다. Tauri는 배포 빌드에서 `index.html`의 인라인 `<style>`에 nonce를 붙이고 CSP `style-src`에 더한다. nonce가 있으면 `'unsafe-inline'`이 무시되어 이 `<style>`이 막히므로, `index.html`에는 인라인 `<style>`을 두지 않는다(첫 바탕색은 `public/boot.css`).
   - 정적 파일(`gui.assets`)은 미리 받지 않는다. 번들이 `host.assetUrl`을 부를 때 받는다(4.5). 버전이 바뀌거나 익스텐션을 내리면 받은 URL을 놓는다(`forgetAssets`).
   - 모듈의 **`registerSlots(): { [slotId]: Component | Component[] }`**를 호출해 슬롯 레지스트리에 병합한다. 레지스트리의 한 칸은 `{ext, Component?, meta}`(`SlotEntry`)이고 `meta`는 manifest `gui.slots[slotId]`다. 선언과 어긋나면(모르는 slot 이름, 선언하지 않고 등록) 콘솔에 경고만 남기고 등록은 그대로 한다(`extensions/slotTable.ts` `slotProblems`). 번들 없이 `Settings.tab`만 선언했으면 컴포넌트 없는 칸을 넣어 `config_fields` 자동 폼을 그린다.
   - 창(`ExtensionProvider surface`)마다 읽을 번들을 고른다(`loadsOn`): 메인 창은 메인 slot을 선언했거나 아무 slot도 선언하지 않은 것, 트레이 팝업(`surface="tray"`)은 `TrayPopup.section`을, 바탕화면 오버레이(`surface="desktop"`)는 `Desktop.overlay`를 선언한 것만 읽는다. 이 두 창은 허락되지 않은 번들을 묻지 않고 건너뛴다(묻는 것은 메인 창).
   - 버전이 바뀌면 전역을 삭제하고 style 태그를 제거한 뒤 다시 로드한다(핫로드,). 로드됨으로 기억했는데 전역이 없어도 다시 로드한다.
   - 실행이 실패한 번들은 자기가 남긴 전역만 되돌린다. 같은 확장을 겹쳐 읽은 다른 로드가 성공해 등록한 전역은 지우지 않는다.
3. React 공유: 호스트가 `window.React`와 `window.ReactDOM`을 전역으로 노출하고(`src/index.tsx`), 번들은 `window.React`를 참조한다(external 처리). 호스트는 React 19다: 번들은 JSX를 `window.React.createElement`(classic 런타임)로 만들거나 React 19의 `jsx-runtime`을 쓴다. React 18의 `jsx-runtime`을 번들에 넣으면 요소 모양이 달라 React 19가 그리지 못한다. 그 밖의 호스트 API(토스트, 데몬 API, 스토어 등)는 노출하지 않는다. 확장 컴포넌트는 props만으로 동작해야 한다.
4. 보안: 번들은 렌더러 컨텍스트에서 **그대로 eval**되므로 `window.api`(브리지의 모든 메서드)과 `window.__TAURI__`(`withGlobalTauri`)에 접근할 수 있다. 즉 번들은 AppContainer 밖에서 데몬 API 전체를 부른다. 셸 쪽 경계는 `daemon_request`의 경로 제한(`/api/…`·`/health`만, 셸이 직접 정하는 `/api/updates/launch-updater`·`/api/client/*`·`/api/daemon/shutdown`은 거부, 04 문서 §1.1)과 capability가 연 명령 목록(`src-tauri/capabilities/default.json`)뿐이다.
   - 그래서 데몬은 번들(`/gui`)과 스타일(`/gui/styles`), 정적 파일(`/gui/assets/*path`)을 **확인된(`verified`) 익스텐션이거나 사용자가 이 PC에서 허락한 익스텐션에만** 서빙한다(`extension::gui_allowed`, 플랫폼과 무관). 아니면 403 `{error_code:"extension_gui_unapproved", component:"ext-<id>"}`. manifest의 `gui.bundle`·`gui.styles`와 `gui.assets` 폴더 안 이름은 익스텐션 폴더 기준 상대 경로(`..`·절대 경로·이름에 `:`이 든 조각 없음)이고, 링크를 거치지 않는 일반 파일이어야 한다. 아니면 404(허락은 폴더 안 파일의 지문에 묶이기 때문이다).
   - `GET /api/extensions` 항목에 GUI 번들이 있으면 `gui_allowed: bool`이 실린다. false면 GUI는 번들을 요청하지 말고 사용자에게 물은 뒤 `POST /api/sandbox/extension-gui/ext-<id>`로 기록한다(원격 출처는 403 `consent_local_only`). 동의는 `config.json` `sandbox.extension_gui`에 익스텐션 폴더 전체의 파일 지문으로 남아, 파일이 하나라도 바뀌면 다시 묻는다. 철회는 `DELETE` 같은 경로.
   - 웹뷰 CSP(04 §1)는 스크립트를 앱 자신과 `blob:`으로만 열고 `unsafe-eval`이 없으므로, 번들 안에서 `eval`·`new Function`을 쓰면 실행되지 않는다.
   - 받아들인 위험: 허락한 번들은 데몬 API 전체(동의 라우트 포함)를 부를 수 있다. 허락은 그 익스텐션을 GUI에서 믿는다는 뜻이다.

`gui`를 가진 익스텐션은 `desktop-pet`(saba-chan-extensions, `Desktop.overlay`) 하나다.

### 4.2 슬롯과 props (slot 표 `saba-chan-gui/src/extensions/slotTable.ts`, 그리는 곳 `components/ExtensionSlot.tsx`)

slot 이름·창·종류는 `SLOT_TABLE` 한 곳에 있다. 종류: `inline`은 그 자리에 등록된 칸을 모두 그린다(`<ExtensionSlot>`). `page`·`button`·`card`는 익스텐션마다 첫 칸 하나가 탭·목록 한 줄·아이콘 버튼·선택 카드가 되고(`useSlotPages`), 그 id는 `ext:<익스텐션 id>`, 이름은 manifest `gui.slots[slotId].label`(익스텐션 i18n 키, 없으면 그 글자) → 익스텐션 `name`, 아이콘은 `icon`(GUI `Icon` 이름, 없으면 `extension`), 카드·디스코드 목록의 둘째 줄은 `description`이다. 모든 컴포넌트는 아래 props와 함께 `host`(4.5)를 받는다.

| slotId | 창·종류 | 호스트 위치 | 전달 props |
|---|---|---|---|
| `AppBar.status` | main · inline | `shell/AppBar.tsx` 상태 칸 | (없음) |
| `AppBar.actions` | main · button | `shell/ExtensionAppBar.tsx` 알림 버튼 옆. 누르면 버튼 아래 작은 창(`.ext-popover`), 바깥 클릭·Esc로 닫힘 | `close` |
| `App.page` | main · page | 맨 위 탭 줄(`ExtensionPageTabs`). 두 개까지 탭, 넘치면 "더보기" 메뉴. 화면은 `shell/ExtensionAppPage.tsx`, 익스텐션이 꺼지면 서버 화면으로 | (없음) |
| `Settings.tab` | main · page | 설정 왼쪽 목록 "정보" 바로 위(`Modals/SettingsModal.tsx`, `ExtensionSettingsPanel.tsx`). 컴포넌트가 없으면 `config_fields` 폼을 펼친 채로 | `t, getConfig(), setConfig(config)`(`GET/PUT /api/extensions/:id/config`) |
| `Discord.nav` | main · page | 디스코드 화면 왼쪽 목록, 사바쨩 설정 아래(`discord/DiscordPage.tsx`, view `{kind:'ext', id}`). 익스텐션이 꺼지면 연결 화면 | `guilds`(연결된 디스코드 서버), `t` |
| `ServerCard.badge` | main · inline | `servers/ServerRow.tsx` | `server` |
| `ServerCard.headerGauge` | main · inline | `servers/ServerDetail.tsx` 머리 | `server` |
| `ServerCard.provision` | main · inline | `servers/ServerDetail.tsx` (`server.provisioning`일 때) | `server, provisionProgress, onDismiss, t` |
| `ServerCard.expandedStats` | main · inline | `servers/ServerDetail.tsx` | `server, t` |
| `ServerDetail.section` | main · inline | `servers/ServerDetail.tsx` 상세 아래 | `server, t` |
| `ServerDetail.tab` | main · page | 서버 상세 탭 줄 "정보" 바로 앞(`servers/ServerDetail.tsx`) | `server, t` |
| `ServerSettings.tab` | main · inline | `ServerSettingsModal.tsx` (서버 상세 사바쨩 탭에만) | `server, activeTab, setActiveTab, settings, onSettingsChange, t` |
| `AddServer.options` | main · inline | `AddInstanceNewServer.tsx` | `t` |
| `AddServer.method` | main · card | 서버 추가 창의 "새로 만들기·가져오기" 아래 한 줄 카드(`Modals/AddInstanceModal.tsx`). 누르면 그 화면. 서버 만들기는 화면이 데몬 API로 한다 | `t, onBack, onClose` |
| `TrayPopup.section` | tray · inline | 트레이 팝업 서버 목록 아래(`shell/TrayPopup.tsx`, 최대 높이 160px, 데몬이 켜져 있을 때만) | `servers, t` |
| `Desktop.overlay` | desktop · inline | 바탕화면 오버레이 창(`shell/DesktopOverlay.tsx`, 셸 `overlay.rs`, 4.6). 창 크기는 그린 내용 크기에 맞춘다(가로 48–360, 세로 48–420 논리 px) | (없음) |

- `server` 객체는 `/api/servers`의 `ServerInfo`다. 여기서 `extension_data`와 `extension_status[<extension_id>]`(list_enrich 결과)를 컴포넌트가 읽는다.
- 구현 익스텐션은 `desktop-pet`(`Desktop.overlay`) 하나다. 번들 없이 데이터만 선언하는 slot은 4.3이다.

### 4.3 데이터 slot (manifest `cli.slots`, GUI·CLI 공통)

코드 없이 manifest에 데이터만 적는 slot. 이름은 GUI slot 이름과 같다. 옛 CLI 이름은 별칭으로 받아 새 이름으로 바꾼다(한 릴리스 뒤 제거, `SLOT_ALIASES`).

| 이름 | 옛 이름 | manifest 형태 | 인터페이스가 읽는 곳 |
|---|---|---|---|
| `ServerCard.badge` | `InstanceList.badge` | `{text, condition?}` | `GET /api/servers` 각 서버 `slots["ServerCard.badge"]` = `[{extension, text}]` |
| `ServerDetail.status` | `InstanceDetail.status` | `[{label, value_from}]` | 같은 곳 `slots["ServerDetail.status"]` = `[{extension, label, value}]` |
| `AddServer.options` | `CreateInstance.options` | `[{field, type, label, default?}]` | `GET /api/extensions` 각 익스텐션 `slots["AddServer.options"]` |

- 판정은 데몬이 한 번만 한다(`ExtensionManager::server_slots`, `src/extension/hooks.rs`). 켜진 익스텐션만, priority·id 순. `condition`은 `evaluate_condition`(`instance.ext_data.<키>`가 참). `value`는 `extension_status[<ext>][value_from]` → `extension_status.default[value_from]` → `extension_data[value_from]` 순으로 찾고, 없거나 `value_from`이 비밀값 이름(`password`·`token`·`secret`이거나 `_password` 등으로 끝남)이면 그 줄을 뺀다(목록은 원격으로도 나간다). 문자열이 아니면 JSON 문자열로 바꾼다. 항목이 없으면 `slots` 키 자체가 없다.
- `/api/extensions`의 `slots`는 `normalized_slots(cli)`: 통일 이름 키, 값은 늘 배열. 옛 이름과 새 이름을 함께 쓰면 이어 붙인다.
- `AddServer.options`의 답은 `POST /api/instances` 본문 `extension_data: {field: value}`로 보낸다. 데몬이 null이 아닌 값을 새 인스턴스 `extension_data`에 넣는다(객체가 아니면 400 `invalid_format`). 설치 방식이 주는 값이 뒤에서 덮는다. 짝 맺은 PC(원격 포트)는 선언한 종류에 맞는 값만 보낼 수 있고(비밀번호·파일·경로 칸은 선언한 `default` 그대로만), 웹 원격은 `extension_data`를 보내지 못한다(01 §1.4.2 3·5).
- CLI(`saba-chan-cli/src/slots.rs`)는 이 결과를 그대로 출력한다. GUI는 같은 자리에서 번들 컴포넌트와 데이터 slot을 함께 그린다.

### 4.3 i18n

- 로더: `window.api.extensionI18n(id, lang)` → `GET /api/extensions/:id/i18n/:locale` → `i18n.addResourceBundle(lang, "ext_<id>", …)`(`ExtensionContext.tsx`). 현재 언어와 `en`을 로드하고, 언어를 바꾸면 켜진 익스텐션의 그 언어 번역을 받아 화면을 다시 그린다(`loadI18nOnce`).

### 4.4 GUI에서 노출되지 않는 API

- `extension:icon` → 사바 스토리지 익스텐션 탭(`SabaStorageExtensions.tsx`, `window.api.extensionIcon`), `extension:initStatus` → `hooks/useExtensionInitStatus.ts`.

### 4.5 `host` (익스텐션 화면의 공식 통로, `src/extensions/host.ts`)

모든 slot 컴포넌트가 `host` prop으로 받는다. 창마다 할 수 있는 일은 그 창이 `HostWindowContext`로 넣는다(메인 창 `App.tsx`, 트레이 팝업 `TrayPopup.tsx`, 바탕화면 오버레이 `DesktopOverlay.tsx`, 없으면 아무것도 하지 않는 기본값).

| 칸 | 뜻 |
|---|---|
| `version` | 통로 버전 `1` |
| `extension` | 이 host를 받은 익스텐션 id |
| `t` | 익스텐션 자기 번역(`ext_<id>` 네임스페이스) |
| `servers()` | 그 창이 지금 아는 서버 목록(`ServerInfo[]`) |
| `run(instanceId, 'start'\|'stop'\|'restart')` | 넘겼으면 `true`, 하지 않았으면 `false`. 메인 창은 앱 버튼과 같은 `useServerStore` 액션(`startServer`·`stopServer`·`restartServer`)을 거친다: 정지·재시작은 확인 창을 띄우고 `true`를 돌려주므로, 사용자가 취소해도 `true`다(결과는 `on`으로 받는다). 트레이 팝업과 바탕화면 오버레이는 `instanceStart`·`instanceStop`·`instanceRestart`를 바로 부르고 데몬 답으로 `true`/`false`를 정한다. 이 PC 데몬이라고 확인한 때만 정지·재시작을 보내고, 원격 데몬이거나 아직 모르면 `false`(그 창들은 원격 정지를 두 번 눌러 확정한다) |
| `openApp(route?)` | 메인 창: 상단 페이지(`servers`·`discord`·`activity`·`settings`·`ext:<id>`)로 옮기거나, `server:<인스턴스 id>`(영문·숫자·`-`·`_` 128자까지)면 그 서버를 연다. 그 밖의 값은 무시한다. 트레이 팝업: 메인 창을 연다. 바탕화면 오버레이: 메인 창을 열고, `server:<id>`면 셸이 그 서버를 연다(`app:openServer`, 메인 창이 막 뜨는 중이면 준비된 뒤). 앱 탭이면 그 탭을 연다(`app:openRoute`) |
| `on(type, fn)` | 데몬 이벤트(`/api/events`, 01 문서) 구독. `type` `*`는 전부. 끊는 함수를 돌려준다. 트레이 팝업은 이벤트를 받지 않아 부르지 않는다 |
| `assetUrl(path)` | manifest `gui.assets` 폴더의 파일(그 폴더 기준 이름, `/`로 나눈다)을 이 창에서 그릴 수 있는 URL(`blob:`)로 준다(`Promise<string \| null>`). 처음 부를 때 이 PC 데몬에서 받고(`extensionGuiAsset`), 그 창이 닫히거나 익스텐션을 내릴 때까지 같은 URL을 준다. 데몬 요청은 셸이 토큰을 붙여 대행하므로 번들에 주소를 그대로 주지 않고 받은 파일의 URL을 준다. 형식은 이름의 확장자로 붙인다(webp·png·jpg·gif·svg·avif). 받지 못하면 `null`이고 다음에 다시 받는다 (0.1.14-beta.2) |

- 번들은 여전히 `window.api`에 손이 닿는다(4.1 보안). `host`는 그것을 쓰지 않아도 되게 하는 정해진 통로이고, 막는 장치는 아니다.

### 4.6 바탕화면 오버레이 창 (`Desktop.overlay`, 셸 `src-tauri/src/overlay.rs`)

- 셸이 띄우는 투명·틀 없음·항상 위·작업 표시줄에 없는 창 `desktop-overlay`(`index.html?desktop-overlay=1`)다. 켜진 익스텐션 중 번들이 있고 이 PC가 번들을 받을 수 있고(`gui_allowed`가 false가 아님) `gui.slots`에 `Desktop.overlay`를 선언한 것이 있고, GUI 설정 `desktopOverlay.enabled`(기본 켬)가 켜져 있을 때만 띄운다(`overlay::wanted_by`). 리눅스 Wayland 세션은 창 자리·항상 위를 앱이 정할 수 없어 띄우지 않는다.
- 다시 보는 때(`overlay::sync`): 셸이 데몬에 붙은 뒤(`finish_background_init`), 다룰 데몬을 바꾼 뒤(창을 내리고 새 데몬 기준으로), 메인 창이 그 slot을 쓰는 익스텐션의 켜기·허락이 바뀐 것을 본 뒤(`overlaySync`), 설정 스위치(`overlaySetEnabled`). 데몬에 닿지 않으면 지금 상태를 그대로 둔다. 익스텐션 목록은 이 PC 데몬의 것이다(`target: local`): 오버레이 번들은 원격 데몬을 고른 동안에도 이 PC 데몬에서 받는다. 오버레이 창의 렌더러도 같은 목록을 읽는다(`extensionList({local:true})`).
- 자리: 창 아래 가운데 점(물리 px)을 붙박이로 둔다. 처음에는 작업 영역 오른쪽 아래에서 16 논리 px 띄운다. 렌더러가 잰 내용 크기와 웹뷰 배율(`overlayFit`)로 그 점을 지키며 크기를 맞추고(창 크기는 모니터 배율이 아니라 웹뷰가 실제로 그리는 배율을 곱한다: 배율이 다른 모니터로 옮긴 뒤 웹뷰가 한동안 옛 배율로 그려도 자르지 않는다. 배율이 바뀌면 렌더러가 다시 알린다), 작업 영역 밖으로 나가지 않게 당긴 뒤 보인다(`overlay::place`). 지키는 점은 당기기 전의 점이다(`overlay::settle`): 말풍선으로 넓어져 가장자리에서 안쪽으로 당겨져도 좁아지면 원래 자리로 돌아온다. 잰 크기가 0이면(slot에 그릴 것이 없다, 번들을 못 읽었다) 창을 숨긴다. 사용자가 끌어 옮기면(`overlayStartDrag` → 셸 `overlay_drag`) 멈춘 뒤 그 점을 `desktopOverlay.{x,y}`에 저장한다. 끌기를 시작한 뒤 10초 안의 첫 이동과 그 뒤 이동마다 2초 안의 이동만 사용자가 옮긴 것이다(`overlay::dragging`): 모니터를 빼서 OS가 옮긴 자리는 저장하지 않는다. 저장한 점이 어느 모니터 안에도 없으면(그 모니터를 뺐다) 주 모니터의 처음 자리에 놓되 저장한 점은 지우지 않는다(`overlay::screen_for`). 창이 있는 동안 3초마다 놓아야 할 자리와 지금 자리를 맞춰 보고(`overlay::watch`, 끄는 중에는 건너뛴다) 다르면 다시 놓는다: 모니터를 다시 꽂으면 저장한 자리로 돌아가고, OS가 옮긴 창은 제자리로 온다.
- 창 일은 오버레이 화면(`DesktopOverlay.tsx`)이 한다: 누르면 메인 창(`overlayAction('open_app')`), 누른 채 4px 넘게 움직이면 창 끌기(`overlayStartDrag`, 셸이 OS 창 끌기를 시작한다. 그 누르기는 클릭이 아니다), 우클릭은 셸이 펫 옆에 작은 판 창 `overlay-menu`(`index.html?overlay-menu=1&scale=`, 너비 280)를 열거나 닫는다(`overlayMenu`). 판은 트레이 팝업과 같은 창(`window::Popup`: 펫이 화면 아래쪽이면 위에, 위쪽이면 아래에 놓고 보인 뒤 포커스를 잃거나 Esc면 닫는다)과 같은 판 화면(`QuickPanel.css`, 서버 줄 `ServerQuickList.tsx`)을 쓴다(`OverlayMenu.tsx`). 판: 데몬 상태, 서버 줄(꺼져 있으면 시작, 켜져 있으면 정지를 한 번 더 눌러 확정, 켜고 끄는 중이면 누를 수 없음), 펫 크기 막대(50~200%, 10% 칸), 사바쨩 열기, 바탕화면에서 숨기기(`desktopOverlay.enabled`를 끈다). 판의 데몬 요청도 오버레이와 같이 읽기와 서버 켜고 끄기로 묶인다(`overlay::limited`). 크기 막대는 `overlay_set_scale`로 셸에 알리고, 셸은 펫 창에 `overlay:scale {%}`을 보내고 멈춘 뒤 `desktopOverlay.scale`에 저장한다. 펫 창은 처음 크기를 주소(`scale=`)로 받고 slot 전체를 CSS zoom으로 키우며, 셸은 창 한도(360×420 논리 px)를 같은 비율로 늘린다.
- 데몬 이벤트(`events:message`)는 메인 창과 함께 이 창에도 보낸다(고른 데몬 스트림만). 창 권한은 `capabilities/desktop-overlay.json`: 데몬 요청·상태·고른 데몬·언어 읽기, 이벤트 수신(`listen`·`unlisten`만, 보내기 없음), 창 끌기, `overlay_fit`·`overlay_menu`·`overlay_action`. 알림·설정 쓰기·데몬 바꾸기는 없다. 이 창의 `daemon_request`는 읽기(GET)와 `POST /api/instance/{id}/{start|stop|restart}`만 보내고 나머지는 셸이 거절한다(`overlay::allows_request`). 테마·언어는 메인 창이 바꾸면 `storage` 이벤트로 따라간다.
- 사용자가 보는 창으로 세지 않는다: 트레이만 남은 판단(`window::tray_only`)에서 빠지고, 인터페이스만 종료(`close_all`)해도 트레이처럼 남는다. 완전히 종료하면 함께 끝난다.

---

## 5. 익스텐션별 기능 요약 · module과의 연결

### 5.1 desktop-pet (디렉토리명 `desktop_pet`)

- Python 없이 GUI 번들만 있다: `gui.bundle` `gui/dist/desktop-pet.js`, `gui.styles` `gui/pet.css`, `gui.assets` `gui/sprites`, slot `Desktop.overlay`(4.6).

### 5.2 steamcmd

- `SteamCMD` 클래스: 포터블 SteamCMD 탐색/설치, `install(...)`, `update`, buildid·브랜치 비교로 `check_update`. `check_update`는 설치된 빌드를 받은 때(appmanifest `LastUpdated`)와 그 브랜치의 빌드가 올라온 때(`app_info_print` branches의 `timeupdated`)를 `local_build_time`·`remote_build_time`으로 함께 답한다(Steam이 주지 않으면 `null`). 받은 SteamCMD 압축은 데몬 공용 `safe_extract`(02 §2.5)로 포터블 폴더에 바로 풀고, 풀기가 실패하면 실행 파일을 지워 다음 호출이 다시 받게 한다. 설치 시간 초과 때의 프로세스 트리 종료는 데몬 공용 `force_kill`이다. 포터블 SteamCMD를 받고 푸는 일은 포터블 폴더의 OS 파일 잠금으로 프로세스 사이에 한 번에 하나씩 하고, 기다린 쪽은 먼저 받은 쪽이 풀어 둔 SteamCMD를 쓴다. 설치(`app_update`)와 업데이트 확인(`app_info_print`)은 잠그지 않는다. `app_info_print`가 0이 아닌 코드로 끝나도 출력에 buildid가 있으면 그 출력을 쓴다(steamcmd 0.1.11).
- daemon hook으로 실제로 쓰이는 것은 `server.check_update` 하나뿐이다. 설치는 module의 `lifecycle.py install_server`가 `load_extension`으로 불러온 steamcmd의 `install_for_module`로 직접 수행한다(palworld·zomboid).
- `install_for_module(module_dir, install_dir, beta=None, executable=None)`: 모듈 module.toml `[install]`(`method = "steamcmd"`, `app_id`, `anonymous`, `beta`, `download_size`)을 읽어 SteamCMD를 준비하고 설치·업데이트한다. 앱 ID를 모듈 코드에 다시 적지 않는다. `[install]`에 steamcmd 앱 ID가 없으면 `ValueError`. `beta` 인자(인스턴스가 고른 브랜치, 02 §3.3 `list_versions`)가 있으면 `[install].beta`보다 먼저 쓴다. 반환은 `SteamCMD.install`과 같고, SteamCMD 준비·설치 중 오류도 예외 대신 공용 `errors.install_failed` 실패(`{success:false, message}`)로 답한다. `executable`(설치 폴더 기준 서버 실행 파일, steamcmd 0.1.11)을 주면 모듈 `install_server`가 그대로 돌려줄 `install_path`·`executable_path`(받은 파일이 없으면 `""`)를 붙인다. palworld·zomboid는 이것을 쓰고 `[module.dependencies] ext-steamcmd = ">=0.1.11"`이다.
- 설치가 성공하려면 정상 종료, 대상 앱의 완료 문구, 설치 상태와 요청 브랜치의 빌드가 일치해야 한다. Steam이 관리하는 `appmanifest`는 읽기만 한다. `requested_branch`, `local_branch`, `local_buildid`, `remote_buildid`를 비교해 `verification`으로 `matched`, `mismatch` 또는 `unverified`를 반환한다. 불일치는 `install_mismatch`, 확인 불가는 `install_unverified`로 중단한다.
- 설치 진행률은 SteamCMD 출력의 `progress:` 줄 → 설치 폴더 appmanifest의 `BytesDownloaded`/`BytesToDownload`(`_manifest_progress`) → 늘어난 디스크 크기와 모듈이 적은 어림 총량(module.toml `[install] download_size`, `_disk_progress`) 순으로 읽는다. 앱 ID별 크기 같은 게임 지식은 그 게임의 module.toml에만 둔다. `download_size`가 없는 모듈은 디스크 크기로 어림하지 않는다. 출력은 파이프에서 버퍼에 묶이기 쉽다. 디스크 크기가 어림 총량을 넘으면(미리 잡은 파일 크기·받기 임시 파일) 진행률을 올리지 않고 직전 값을 유지한다.
- instance_fields는 `install_method_steamcmd`(설치 방식 표시, hook 조건)와 `steamcmd_beta`(사용자가 고른 브랜치) 둘뿐이다. daemon이 module의 `[install] method`를 보고 **범용 규칙**(`install_method_<방식>`, `<방식>_beta`)으로 채운다(`ServerInstance::apply_install_extension_data`, `record_installed_version`). 앱 ID·익명 로그인·플랫폼 같은 모듈 값은 인스턴스에 복사하지 않아 `steamcmd_app_id`·`steamcmd_anonymous`·`steamcmd_platform` 필드는 지웠다(0.1.14-beta.2, `min_app_version` 0.1.14-beta.2). core에 steamcmd 이름은 없다.

### 5.3 xna

- 테라리아 모듈 0.1.11은 `ext-xna >=0.1.6`을 요구한다. Windows에서 `present`는 기존 XNA 파일 7개를 확인한다. `install`은 서버 설치와 실제 시작 때 DirectX 파일까지 확인한다. 미리보기에서는 파일을 쓰지 않는다.
- 서버 폴더에서 없거나 내용이 다른 파일만 교체한다. 캐시에 필요한 파일이 있으면 SHA-256을 확인해 쓴다. 그렇지 않으면 Microsoft XNA Framework 4.0 Refresh 설치 파일을 내려받아 SHA-256을 확인한다. 안쪽 DirectX 압축 파일은 Windows의 `SetupIterateCabinetW`로 서버 폴더의 임시 파일에 푼다. 각 파일의 SHA-256을 확인한 다음 서버 폴더에 저장한다. 시스템에는 설치하지 않는다.
- `permissions`는 내려받기(`network`)와 Windows 압축 해제 함수 호출(`native_code`)을 명시한다. 별도 프로그램을 실행하지 않는다. 이 선언은 정적 검사에 쓰며 격리 방식은 바꾸지 않는다.

### 5.4 ue4-ini (디렉토리명 `ue4_ini`)

- `ue4_ini.py`는 hook과 추가 권한이 없는 Python 라이브러리다. `section`에 지정한 구역에서 `OptionSettings` 한 줄을 읽고 쓴다. 대괄호는 생략할 수 있다. 구역을 지정하지 않으면 첫 `OptionSettings` 줄의 구역을 쓴다. 이때 해당 줄이 없으면 쓰기를 거부한다.
- `read_option_settings(ini_path, section)`는 파일이나 설정이 없으면 빈 사전을 돌려준다. 파일을 읽지 못하면 `OSError`, 값이 손상됐거나 같은 구역에 설정이 중복되면 `ValueError`를 낸다. 기존 `parse_option_settings`는 두 오류에도 빈 사전을 돌려준다.
- `write_option_settings(ini_path, props, section, quoted_keys, bare_keys)`는 기존 값을 모두 해석할 수 있을 때만 설정 줄을 교체한다. 다른 구역과 줄바꿈을 보존한다. 바뀐 내용이 있으면 공용 `atomic_write`로 저장한다. 손상된 파일은 그대로 두고 `False`를 돌려준다. `min_app_version`은 0.1.14-beta.4다.

- palworld가 `requires_extensions = ["steamcmd", "ue4-ini"]`로 요구한다(`M:palworld/module.toml`). INI를 건드릴 때 공용 `load_extension`으로 import하고, 없으면 그 함수만 `extension_required`를 돌려준다. disable하면 import 가드가 import를 막는다(2.1).

### 5.5 module → extension 참조 방식

1. `module.toml [install] requires_extensions = [...]`. 모듈을 설치하면(데몬 `POST /api/modules/manifest/:id/install`, 설치기) 요구하는 익스텐션을 받고 켠다(02-modules §5.2). 앱 업데이트로 모듈이 바뀌어도 새로 필요해진 것 중 없는 것을 받고 켠다(02-modules §5.3). 인스턴스에 복사하지 않는다: 인스턴스가 쓰는 익스텐션은 지금 모듈의 이 목록과 인스턴스 `required_extensions`(인스턴스가 더한 것, 예전 판이 만들 때 복사해 둔 모듈 목록도 그대로 읽는다)의 합이다(`Supervisor::effective_required_extensions`). 생성 시점에 검증하고(`service/instance/create.rs` `create`), 시작 시점에 관리형·비관리형 모두 다시 검증한다(`supervisor/start.rs` `plan_start` → `extension_required`, `installed_and_enabled_set`). module 기능 엔드포인트에서도 검사한다(`handlers/managed.rs`). `[module.dependencies]`의 `ext-<id>` 버전 요구도 시작 시 검사한다(`supervisor/start.rs` `unmet_module_dependencies`).
2. `module.toml [extensions.<id>]` 섹션은 `metadata.extensions["<id>"]`로 그대로 파싱된다(`module_loader/raw.rs`). settings_changed context의 `module_extensions`로 전달된다.
3. Python 레벨: 공용 `load_extension(i18n, "<id>")`(02 §2.5, `extensions.<pkg>`를 import한다). PYTHONPATH 주입과 import 가드에 의존한다. 모듈은 `SABA_ENABLED_EXTENSIONS`를 따로 읽지 않고, 그 익스텐션 import가 실패하면(없음·꺼짐, 가드의 `ModuleNotFoundError`) 받은 `extension_required` 답(`missing_extensions`)을 돌려준다(palworld·zomboid `install_server`, terraria `validate`·`install_server`·`get_launch_command`). 익스텐션 안의 다른 import 실패는 '없음'으로 보지 않고 예외로 올린다.

---

## 7. 불일치 · dead code · 스텁 · 원칙 위반

### 7.1 Dead code / 미구현

3. 읽는 코드가 없는 `module_config_section` 필드(`ext/manifest.rs`)가 남아 있다.

### 7.2 버그 · 위험

6. `daemon.startup` 120초 타임아웃(`main.rs` → `run_hook`)이 긴 설치 작업에는 짧을 수 있다.
9. disable은 실행 중인 인스턴스만 본다. 정지된 인스턴스가 쓰는 익스텐션을 끈 뒤 시작하면 `extension_required` 에러가 난다. (빈 값은 미사용으로 보고(`ext/discovery.rs`), remove는 정지된 인스턴스까지 검사한다(`handlers/extension.rs`).)
10. `get_extension_config` 핸들러 주석은 아직 `extensionConfig.json`이라고 적혀 있다.
11. `saba-core`가 아닌 컴포넌트 의존성(버전을 쓴 것)을 선언하면 켤 수 없다. `saba-core`는 데몬 버전으로 검사한다(`ext/enable.rs`).
15. GUI 번들을 Blob script로 무검증 실행하고, `window.api`에 전체 접근할 수 있다.

### 7.3 "daemon이 주인 / 플러그인은 자유롭게 커스터마이즈" 원칙 위반 (하드코딩된 플러그인 지식)

Core(daemon/GUI/CLI)가 특정 익스텐션을 이름으로 아는 곳들이다. 플러그인을 자유롭게 교체하거나 추가할 수 없게 만든다.

| 위치 | 하드코딩 내용 |
|---|---|
| module → extension | module이 `from extensions.x import`로 직접 의존한다. import 가드가 비활성 익스텐션 import를 막는다(`plg/`) |

### 7.4 GUI/CLI 슬롯 체계 비대칭

- GUI: 번들의 `registerSlots()`가 칸을 만들고 manifest `gui.slots`가 표시 정보와 읽을 창을 정한다(4.1·4.2). 선언과 다르면 경고만 한다.
