# saba-chan-cli

사바쨩 데몬을 터미널에서 다루는 명령줄 도구입니다. GUI로 할 수 있는 일은 모두 여기서도 할 수 있고,
모든 동작은 데몬 API를 거칩니다 (CLI가 직접 서버 파일을 만지지 않습니다).

## 빠르게

```sh
saba-chan-cli                      # 터미널에서 인자 없이 → 전체 화면 메뉴 (SABA_NO_TUI=1이면 대화형 셸)
saba-chan-cli status               # 데몬·서버·디스코드·업데이트 한눈에
saba-chan-cli server add           # 새 서버 (필요한 것을 물어봐요)
saba-chan-cli start pal            # 이름은 일부만 적어도 돼요
saba-chan-cli console pal          # 콘솔 보면서 입력 (:q 나가기, 서버는 계속 돌아요)
saba-chan-cli run pal kick Steve   # 게임 명령 (모듈이 정의한 명령, 별명도 됨)
```

데몬이 꺼져 있으면 켤지 물어봅니다. CLI를 닫아도 데몬과 서버는 계속 돕니다.

## 명령

| 갈래 | 하는 일 |
|---|---|
| `status`, `version` | 전체 상태, 설치된 부분의 버전 |
| `server` (`start` `stop` `restart` `console` `run`은 바로 써도 됨) | 목록·정보·추가·삭제·켜기·끄기·콘솔·게임 명령·접속자(`players`)·한 줄 보내고 답 받기(`rcon`)·저장된 로그(`log`)·모듈 조회(`query`)·설정(`settings`, `set`)·게임 설정 파일(`properties`)·REST·버전·업데이트·설치 진행·종료 기록·점검(`validate`, `diagnose`)·모듈 약관·초기화·순서 |
| `module` | 게임 모듈 목록·정보·명령·설치할 수 있는 버전·받기·지우기·폴더 감지·서버 파일만 받기 |
| `extension` | 익스텐션 목록·켜기·끄기·받기·업데이트·지우기·설정 |
| `bot` | 디스코드 봇 연결: 페어링(코드 표시 → 디스코드에 입력)·연결·끊기·디스코드 서버별 접두사·슬래시 명령 모양·언어·노래하는·읽어주는 사바쨩·채널 배정·서버 관리(청소·음소거·채널)·되묻기·AI 에이전트·개인정보 지우기 |
| `chatbot`, `perm` | 말하는 사바쨩 설정·도구, 디스코드 명령 권한(레벨별 명령·멤버 레벨) |
| `backup`, `schedule` | 백업 만들기·복원·지우기, 예약 작업 |
| `remote` | 원격 데몬: 이 PC의 원격 연결, 같은 계정의 다른 PC와 짝 맺기·잊기 (아무 명령에나 `--daemon <이름>`) |
| `sandbox` | 확인되지 않은 구성요소를 격리 없이 돌리는 동의 주기·보기·취소 |
| `audit`, `events`, `monitor`, `notice` | 활동 기록, 데몬 이벤트 따라가기, PC·서버별 사용량, 알림함 |
| `update` | 사바쨩 업데이트 확인·받기·적용·마지막 결과·무결성 확인·고치기·되돌리기·모듈/익스텐션 버전 고정·설정 |
| `config` | 앱 설정 보기·바꾸기 (`cli.키`는 CLI 전용 칸), 폴더 위치·옮기기, 자동 시작, 공개 주소 |
| `daemon` | 데몬 켜기·끄기·다시 켜기·로그·붙은 앱 창(`clients`) |
| `do` | 데몬 액션을 id로, 여러 단계는 `--steps`, 뒤에서 이어 가는 실행은 `--run` |
| `tui`, `gui`, `shell`, `completions` | 전체 화면 메뉴, 앱으로 전환, 대화형 셸, 셸 자동 완성 스크립트 (`completions --install`은 쓰는 셸이 읽는 자리에 설치) |
| `agent`, `mcp` | 이 PC의 AI 에이전트(Claude Code·Codex)에 로컬 MCP 등록·해제, MCP 서버 |
| `install`, `uninstall` | 창 없이 설치·제거 |

`saba-chan-cli <명령> --help`로 자세한 사용법을 볼 수 있습니다.

게임 명령은 설치된 모듈이 정합니다 (`saba-chan-cli server commands pal`). 디스코드에서 서버와 명령을 부르는 말은 `server discord`로 정합니다. 인자는 순서대로 주거나
`이름=값`으로 줍니다. 빠진 인자는 물어보고, 되돌릴 수 없는 명령은 확인을 받습니다.
정의되지 않은 줄은 콘솔에 그대로 보냅니다 (모듈이 허용할 때).

## 스크립트에서

- `--json`: stdout에는 JSON 하나만 나갑니다. 안내·진행 표시는 stderr로 갑니다.
- `--yes` (`-y`): 확인 질문에 예. 터미널이 아니면 묻지 않으므로, 확인이 필요한 명령은 `--yes`가 있어야 합니다.
- 종료 코드: `0` 성공 · `1` 실패 · `2` 사용법 오류·여러 개가 맞음 · `3` 데몬에 연결할 수 없음 · `4` 대상 없음 · `130` 취소
- 실패하면 `--json` 출력에 `error`, `error_code`, (있으면) `suggestions`가 들어갑니다.

## 설정과 환경 변수

| 무엇 | 어디서 |
|---|---|
| 데몬 포트 | `--port`, `SABA_IPC_PORT`, 설정 파일의 `ipcPort`, 기본 57474 |
| 언어 | `--lang`, `SABA_LANG`, 설정 파일의 `language`, 시스템 언어, 영어 |
| 데몬 실행 파일 | `SABA_CORE_PATH`, CLI와 같은 폴더 |
| 색 끄기 | `--no-color`, `NO_COLOR` |

문구는 `locales/<언어>/cli.json`에 있습니다. 영어·한국어는 실행 파일에 들어 있고, 없는 문구는 영어로 보입니다.
새 언어는 그 파일 하나만 더하면 됩니다.

## 익스텐션이 CLI에 더하는 것

익스텐션 manifest의 `cli.slots`로 화면에 내용을 끼울 수 있습니다 (데이터만, 코드 실행 없음).

- `ServerCard.badge` `{text, condition?}`: 서버 목록 이름 옆 표시. `condition`은 `instance.ext_data.<키>`.
- `ServerDetail.status` `[{label, value_from}]`: 서버 정보에 줄 추가.
- `AddServer.options` `[{field, type, label, default?}]`: 서버를 추가할 때 묻고 `extension_data`에 저장.

조건 판정과 값 찾기는 데몬이 하고, CLI는 `GET /api/servers`·`GET /api/extensions`의 `slots`를 그대로 보인다. 옛 이름(`InstanceList.badge`·`InstanceDetail.status`·`CreateInstance.options`)도 별칭으로 받는다.

## 빌드

```sh
cargo build -p saba-chan-cli --release
cargo test -p saba-chan-cli
```
