//! 데몬 액션 카탈로그: 데몬이 할 수 있는 일을 한 곳에 선언하고 모든 표면(GUI·CLI·디스코드·챗봇)이 읽는다
//!
//! 액션은 기존 HTTP 라우트를 데몬 안에서 부르는 얇은 층이다 (`IPCServer::router`를 직접 부른다. 새 로직은 없다).
//! - 목록: [`list`]. 인스턴스를 주면 모듈·익스텐션 명령이 `server.command:<이름>`으로, 모듈 `[[queries]]`가
//!   `server.query:<이름>`(읽기 전용, 모든 표면)으로 펼쳐진다.
//! - 계획: [`plan`]은 입력을 검증하고 요약만 만든다(부작용 없음). planId는 요청자·길드·via에 묶이고 10분 산다.
//! - 실행: [`run`]은 밑 라우트를 불러 `{success, result}`로 감싼다.
//! - 여러 단계 계획: [`plan_steps`]가 단계마다 검증·판정해 planId 하나로 묶는다 (`steps.rs`).
//! - 원격 설정 변경은 바꾸기 전 값을 요약에 싣고, 실행 뒤 되돌리는 계획(`undoPlanId`)을 하나 더 만든다.
//! - 원격 관리 실행은 길드당 시간당 횟수를 넘으면 `rate_limited` (`nodeSettings[guild].adminRunsPerHour`, 기본 10).
//! - 표면: `surfaces`는 코드 상수다. 챗봇 경로는 여기 없는 액션을 레벨 판정 전에 거부한다(설정으로 풀 수 없다).
//!   릴레이에서 온 요청만 P1 레벨을 본다(`crate::chat::permissions`). GUI·CLI는 판정하지 않는다.

use crate::chat::permissions::{NodePermissions, Requester};
use crate::ipc::internal::{into_internal, InternalResponse};
use crate::ipc::IPCServer;
use crate::module_loader::{LoadedModule, ModuleQuery};
use saba_chan_updater_lib::CLI_STEM;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Gui,
    Cli,
    Discord,
    Chatbot,
}

impl Surface {
    pub fn name(self) -> &'static str {
        match self {
            Surface::Gui => "gui",
            Surface::Cli => "cli",
            Surface::Discord => "discord",
            Surface::Chatbot => "chatbot",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Surface::Gui, Surface::Cli, Surface::Discord, Surface::Chatbot].into_iter().find(|v| v.name() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Query,
    Command,
    Admin,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Query => "query",
            Kind::Command => "command",
            Kind::Admin => "admin",
        }
    }
}

/// 입력 필드 하나
#[derive(Debug)]
pub struct Field {
    pub name: &'static str,
    /// JSON Schema 타입
    pub ty: &'static str,
    pub required: bool,
    /// 경로의 `:<name>` 자리에 들어간다 (본문에는 넣지 않는다)
    pub in_path: bool,
    /// 다른 조회 액션의 결과에서 고르는 값 (스키마의 `optionsFrom`)
    pub options_from: Option<OptionsFrom>,
    /// 배열 칸의 항목 모양 (JSON Schema 글, 스키마의 `items`). 말하는 사바쨩이 항목을 만들 때 본다
    pub items: Option<&'static str>,
}

/// 입력 칸의 값을 고를 목록: 같은 인스턴스에서 `action`을 부른 결과의 `list` 배열, 항목의 `value` 키가 값이고 `label` 키가 보일 이름
#[derive(Debug)]
pub struct OptionsFrom {
    pub action: &'static str,
    pub list: &'static str,
    pub value: &'static str,
    pub label: &'static str,
}

const fn field(name: &'static str, ty: &'static str, required: bool) -> Field {
    Field { name, ty, required, in_path: false, options_from: None, items: None }
}

const fn path_field(name: &'static str) -> Field {
    Field { name, ty: "string", required: true, in_path: true, options_from: None, items: None }
}

/// 액션 선언
#[derive(Debug)]
pub struct Def {
    pub id: &'static str,
    pub kind: Kind,
    pub risk: &'static str,
    pub surfaces: &'static [Surface],
    /// 인스턴스를 받는가 (경로의 `:id`)
    pub instance: bool,
    pub method: &'static str,
    pub path: &'static str,
    pub fields: &'static [Field],
    /// true면 입력 객체를 그대로 본문으로 보낸다 (설정 바꾸기처럼 키가 정해져 있지 않은 것)
    pub open_input: bool,
    /// 디스코드에서 고정 요구 레벨 (프리셋·덮어쓰기와 상관없이). `level_movable`이면 고정이 아니라 기본값이다
    pub discord_level: Option<i64>,
    /// `discord_level`을 길드가 명령별 덮어쓰기로 옮길 수 있는가. 그 길드에만 닿는 설정은 옮길 수 있고,
    /// PC 전체에 닿는 것(앱 업데이트, 공통 챗봇 값)은 고정이다
    pub level_movable: bool,
    /// 디스코드 작업 메뉴에 싣는가 (heartbeat `surfaces`에 discord를 넣는가). 전용 명령이 같은 액션을 부르는
    /// 것(길드 설정은 "/사바쨩")과 메뉴에서 뺀 것은 false다. 챗봇 목록에는 그대로 남고, 액션 자체도 디스코드에서 계속 부를 수 있다
    pub remote_menu: bool,
    /// 디스코드 서버 주인도 `discord_level` 주인으로 본다 (길드 공통 설정, 원격 데몬). 챗봇 경로는 아니다
    pub guild_owner: bool,
    /// 부른 사람만 보면 되는 조회 (진단·관리용). 길드 설정 "조회 결과 나만 보기"가 켜지면 디스코드 답을 부른 사람에게만 보인다.
    /// 서버 상태·접속자처럼 다 같이 보는 조회는 false
    pub private: bool,
    /// 길드 설정과 상관없이 늘 부른 사람에게만 보이는 조회 (서버 주소처럼 채널에 남으면 안 되는 값). 문장 명령은 답이 채널에
    /// 그대로 보이므로 이름으로 찾지 않는다 (`named_action`)
    pub secret: bool,
}

use Surface::{Chatbot, Cli, Discord, Gui};
const ALL: &[Surface] = &[Gui, Cli, Discord, Chatbot];
const LOCAL: &[Surface] = &[Gui, Cli];
const LOCAL_AND_CHATBOT: &[Surface] = &[Gui, Cli, Chatbot];

/// 예약 작업 하나의 모양 (`scheduler::ScheduledTask`). 시각은 데몬 PC의 시간대다
const SCHEDULE_ITEM: &str = r#"{
  "type": "object",
  "required": ["action"],
  "description": "Set every_minutes, or at (HH:MM, the PC's local time). With at, at most one of weekdays, every_days or date; none means every day.",
  "properties": {
    "action": { "enum": ["backup", "restart", "announce", "update", "start", "stop", "save", "command"] },
    "every_minutes": { "type": "integer" },
    "at": { "type": "string" },
    "weekdays": { "type": "array", "items": { "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] } },
    "every_days": { "type": "integer" },
    "start_date": { "type": "string", "description": "YYYY-MM-DD, with every_days" },
    "date": { "type": "string", "description": "YYYY-MM-DD, once" },
    "warn_minutes": { "type": "array", "items": { "type": "integer" }, "description": "restart, update, stop: in-game warnings this many minutes before" },
    "message": { "type": "string", "description": "announce" },
    "command": { "type": "string", "description": "command: a game command name" },
    "args": { "type": "object", "description": "command: input name to value" },
    "enabled": { "type": "boolean" }
  }
}"#;
const LOCAL_AND_DISCORD: &[Surface] = &[Gui, Cli, Discord];

const fn def(id: &'static str, kind: Kind, risk: &'static str, surfaces: &'static [Surface], instance: bool, method: &'static str, path: &'static str) -> Def {
    Def { id, kind, risk, surfaces, instance, method, path, fields: &[], open_input: false, discord_level: None, level_movable: false, remote_menu: true, guild_owner: false, private: false, secret: false }
}

/// 첫 판 액션. 새 기능은 여기 한 줄을 더하면 모든 표면에 퍼진다.
/// 챗봇 범위: 관리 액션은 설치·생성·설정·예약·복원만. 삭제·종료·업데이트·권한·비밀값은 열지 않는다
pub static ACTIONS: &[Def] = &[
    def("instance.list", Kind::Query, "safe", ALL, false, "GET", "/api/servers"),
    def("server.status", Kind::Query, "safe", ALL, true, "GET", "/api/instance/:id/status"),
    // 시작·정지·재시작·백업 만들기는 위험도가 아니라 조작 가능 명단(`crate::controllers`)과 유저 이상이 한다 (기본 유저)
    Def { discord_level: Some(crate::chat::permissions::USER), level_movable: true, ..def("server.start", Kind::Command, "safe", ALL, true, "POST", "/api/instance/:id/start") },
    Def { discord_level: Some(crate::chat::permissions::USER), level_movable: true, ..def("server.stop", Kind::Command, "safe", ALL, true, "POST", "/api/instance/:id/stop") },
    Def { discord_level: Some(crate::chat::permissions::USER), level_movable: true, ..def("server.restart", Kind::Command, "safe", ALL, true, "POST", "/api/instance/:id/restart") },
    def("server.console.tail", Kind::Query, "safe", LOCAL_AND_CHATBOT, true, "GET", "/api/instance/:id/console?count=20"),
    // 접속자 이름까지 (검수 13번). 모듈이 `[status] players`를 선언한 서버만 (heartbeat `modules`, 인스턴스 목록)
    def("server.players", Kind::Query, "safe", ALL, true, "GET", "/api/instance/:id/players"),
    // 디스코드 게임 채팅 채널의 글을 게임 채팅으로 (모듈 `chat_send`). 릴레이 게임 채팅 경로가 부르고 디스코드 메뉴에는 없다. 레벨은 권한 화면에서 정한다
    Def {
        fields: &[field("name", "string", true), field("text", "string", true)],
        remote_menu: false,
        ..def("server.chat", Kind::Command, "safe", LOCAL_AND_DISCORD, true, "POST", "/api/instance/:id/chat")
    },
    // 채팅 연동 켜기·끄기 (`/채팅연동`, `supervisor::chat_link`). 디스코드 채널을 잇는 일이라 디스코드에서만 부른다. 릴레이 전용 명령이 부르고 메뉴에는 없다
    Def {
        fields: &[path_field("guild"), field("channel", "string", true), field("direction", "string", false)],
        remote_menu: false,
        ..def("server.chat_link", Kind::Command, "safe", &[Discord], true, "POST", "/api/instance/:id/chat-link/:guild")
    },
    // 포트포워딩 확인: 릴레이가 밖에서 게임 포트에 접속해 본다. 공인 주소가 결과에 있어 챗봇에는 열지 않는다 (디스코드는 요약만 보인다)
    // 서버 주소: 릴레이가 본 이 PC의 접속 주소 + 밖에 여는 포트. 공인 주소라 부른 사람에게만 보이고 챗봇에는 열지 않는다.
    // 기본은 유저(Lv1) 이상이고 길드가 명령별로 옮길 수 있다 (게스트에게 PC 공인 IP를 보이지 않는다)
    Def { secret: true, discord_level: Some(crate::chat::permissions::USER), level_movable: true, ..def("server.address", Kind::Query, "safe", LOCAL_AND_DISCORD, true, "GET", "/api/instance/:id/address") },
    Def { private: true, ..def("server.port_check", Kind::Query, "safe", LOCAL_AND_DISCORD, true, "POST", "/api/instance/:id/port-check") },
    // 시작·정지 기록은 디스코드에서 쓰지 않는다 (사용자 디스코드 검수 3번)
    def("instance.events", Kind::Query, "safe", LOCAL_AND_CHATBOT, true, "GET", "/api/instance/:id/events"),
    // 로그 전체 읽기·내보내기 (검수 9번). 디스코드 메뉴에는 없고 내보내기는 파일로 첨부된다
    Def {
        fields: &[field("source", "string", false), field("lines", "integer", false), field("before", "integer", false)],
        ..def("server.logs.read", Kind::Query, "safe", LOCAL_AND_CHATBOT, true, "GET", "/api/instance/:id/logs")
    },
    Def {
        fields: &[field("source", "string", false), field("since", "integer", false), field("until", "integer", false)],
        ..def("server.logs.export", Kind::Query, "safe", LOCAL_AND_CHATBOT, true, "GET", "/api/instance/:id/logs/export")
    },
    Def { private: true, ..def("monitor.summary", Kind::Query, "safe", ALL, false, "GET", "/api/system/metrics?sizes=false") },
    // 디스코드 메뉴에서만 뺀다 (검수 4번). 챗봇 복원이 목록을 보고, 디스코드에서 부르는 것은 계속 받는다
    Def { remote_menu: false, private: true, ..def("backup.list", Kind::Query, "safe", ALL, true, "GET", "/api/instance/:id/backups") },
    // from_snapshot: 지금 상태 대신 게임이 만든 가장 새 자동 백업을 보관한다 (`[backup] snapshots` 모듈)
    Def {
        fields: &[field("from_snapshot", "boolean", false)],
        discord_level: Some(crate::chat::permissions::USER),
        level_movable: true,
        ..def("backup.create", Kind::Command, "safe", ALL, true, "POST", "/api/instance/:id/backups")
    },
    // 디스코드에서도 복원한다 (검수 14번). 백업은 목록에서 고른다
    Def {
        fields: &[Field { options_from: Some(OptionsFrom { action: "backup.list", list: "backups", value: "name", label: "label" }), ..path_field("name") }],
        ..def("backup.restore", Kind::Admin, "danger", ALL, true, "POST", "/api/instance/:id/backups/:name/restore")
    },
    Def {
        fields: &[field("name", "string", true), field("module_name", "string", true), field("preset", "string", false), field("module_settings", "object", false)],
        ..def("instance.create", Kind::Admin, "caution", LOCAL_AND_CHATBOT, false, "POST", "/api/instances")
    },
    Def { open_input: true, ..def("instance.settings.set", Kind::Admin, "caution", LOCAL_AND_CHATBOT, true, "PATCH", "/api/instance/:id") },
    // 목록을 통째로 바꾼다: `revision`은 `instance.schedule.get`에서 읽은 판이다. 그사이 바뀐 일정은 덮어쓰지 않는다.
    // 말하는 사바쨩은 읽은 판을 꼭 실어야 한다 (`refuse_unread_schedule`)
    Def {
        fields: &[
            Field { items: Some(SCHEDULE_ITEM), ..field("schedule", "array", true) },
            field("backup_keep", "integer", false),
            field("revision", "string", false),
        ],
        ..def("instance.schedule.set", Kind::Admin, "caution", LOCAL_AND_CHATBOT, true, "PUT", "/api/instance/:id/schedule")
    },
    def("instance.delete", Kind::Admin, "danger", LOCAL, true, "DELETE", "/api/instance/:id"),
    Def { fields: &[path_field("module")], ..def("module.install", Kind::Admin, "caution", LOCAL_AND_CHATBOT, false, "POST", "/api/modules/manifest/:module/install") },
    Def { fields: &[path_field("extension")], ..def("extension.enable", Kind::Admin, "caution", LOCAL, false, "POST", "/api/extensions/:extension/enable") },
    Def { fields: &[path_field("extension")], ..def("extension.disable", Kind::Admin, "caution", LOCAL, false, "POST", "/api/extensions/:extension/disable") },
    // 챗봇 설정. 디스코드에서는 소유자만, 그 길드 것만. 키는 받지 않고 챗봇 자신은 못 바꾼다(확인을 끄지 못하게)
    Def { fields: &[path_field("guild")], discord_level: Some(crate::chat::permissions::OWNER), level_movable: true, remote_menu: false, ..def("chatbot.settings.get", Kind::Query, "safe", LOCAL_AND_DISCORD, false, "GET", "/api/chatbot/guilds/:guild") },
    Def {
        fields: &[
            path_field("guild"),
            field("enabled", "boolean", false),
            field("memo", "string", false),
            field("effort", "string", false),
            field("ambient", "boolean", false),
            field("ambientMinutes", "integer", false),
            field("ambientEffort", "string", false),
            field("confirmLevel", "string", false),
            field("memory", "boolean", false),
            field("moderation", "boolean", false),
            field("tools", "array", false),
            field("tokenLimit", "integer", false),
            field("balanceAlert", "number", false),
        ],
        discord_level: Some(crate::chat::permissions::OWNER),
        level_movable: true,
        remote_menu: false,
        ..def("chatbot.settings.set", Kind::Admin, "caution", LOCAL_AND_DISCORD, false, "PATCH", "/api/chatbot/guilds/:guild")
    },
    // 내 PC 공통 챗봇 값 (디스코드 /설정 "사바쨩 전체"): 모델과 API 키. 키는 바꾸기·지우기만 하고 요약·결과·감사에서 가린다.
    // 이 PC의 모든 길드에 닿으므로 디스코드는 소유자(PC 주인)만, 챗봇 표면 없음
    Def {
        fields: &[field("model", "string", false), field("apiKey", "string", false)],
        discord_level: Some(crate::chat::permissions::OWNER),
        remote_menu: false,
        ..def("chatbot.common.set", Kind::Admin, "caution", LOCAL_AND_DISCORD, false, "PATCH", "/api/chatbot/common")
    },
    // 디스코드 길드 설정. 원격에서는 요청이 온 길드만 (`guild`를 그 길드로 고정한다)
    Def {
        fields: &[path_field("guild"), field("locale", "string", false), field("sleeping", "boolean", false), field("sleepBlocks", "array", false), field("bedtime", "object", false), field("music", "object", false), field("tts", "object", false), field("confirmLevel", "string", false), field("commandRisks", "object", false)],
        discord_level: Some(crate::chat::permissions::OWNER),
        level_movable: true,
        remote_menu: false,
        guild_owner: true,
        ..def("discord.settings.set", Kind::Admin, "caution", LOCAL_AND_DISCORD, false, "PATCH", "/api/discord/:guild/settings")
    },
    // 켜짐 알림 (길드마다 서버마다, 기본 꺼짐). 디스코드에서는 관리자 이상, 요청이 온 길드만. 서버 루트 메뉴(`/<서버> 켜짐-알림`)에 싣는다
    Def {
        fields: &[path_field("guild"), field("enabled", "boolean", true)],
        discord_level: Some(crate::chat::permissions::ADMIN),
        level_movable: true,
        guild_owner: true,
        ..def("instance.start_notice.set", Kind::Admin, "caution", LOCAL_AND_DISCORD, true, "PUT", "/api/instance/:id/start-notice/:guild")
    },
    // 자리 꽉 참 알림 (길드마다 서버마다, 기본 꺼짐). 켜짐 알림과 같은 규칙
    Def {
        fields: &[path_field("guild"), field("enabled", "boolean", true)],
        discord_level: Some(crate::chat::permissions::ADMIN),
        level_movable: true,
        guild_owner: true,
        ..def("instance.full_notice.set", Kind::Admin, "caution", LOCAL_AND_DISCORD, true, "PUT", "/api/instance/:id/full-notice/:guild")
    },
    // 앱 화면에서 하던 일을 액션으로 (원격 MCP가 앱과 같은 표면으로 닿게). 디스코드·챗봇 표면은 넓히지 않는다
    def("instance.get", Kind::Query, "safe", LOCAL, true, "GET", "/api/instance/:id"),
    // 말하는 사바쨩도 읽는다: 읽어야 기존 예약을 지우지 않고 더하거나 고친다 (SINCE 0.1.14-beta.2)
    def("instance.schedule.get", Kind::Query, "safe", LOCAL_AND_CHATBOT, true, "GET", "/api/instance/:id/schedule"),
    Def { fields: &[field("name", "string", true)], ..def("instance.rename", Kind::Admin, "caution", LOCAL, true, "POST", "/api/instance/:id/rename") },
    def("module.list", Kind::Query, "safe", LOCAL, false, "GET", "/api/modules"),
    def("module.available", Kind::Query, "safe", LOCAL, false, "GET", "/api/modules/manifest"),
    def("extension.list", Kind::Query, "safe", LOCAL, false, "GET", "/api/extensions"),
    def("extension.available", Kind::Query, "safe", LOCAL, false, "GET", "/api/extensions/manifest"),
    // 공식 목록에서만 받는다 (주소·해시를 받지 않는다)
    Def { fields: &[path_field("extension")], ..def("extension.install", Kind::Admin, "caution", LOCAL, false, "POST", "/api/extensions/:extension/install") },
    // 게임 서버 업데이트 (사바쨩 앱 업데이트 `update.*`와 다르다)
    // 디스코드는 관리자(Lv2) 이상이 기본 (길드가 옮길 수 있다). 켜진 서버는 5분 예고 → 정지 → 업데이트 → 다시 켜기 (`server_update.rs`)
    Def { discord_level: Some(crate::chat::permissions::ADMIN), level_movable: true, private: true, ..def("server.update.check", Kind::Query, "safe", LOCAL_AND_DISCORD, true, "GET", "/api/instance/:id/check-update") },
    Def { discord_level: Some(crate::chat::permissions::ADMIN), level_movable: true, ..def("server.update.apply", Kind::Admin, "caution", LOCAL_AND_DISCORD, true, "POST", "/api/instance/:id/apply-update") },
    // 예고 중인 업데이트 취소 (끄기 시작 전까지)
    Def { discord_level: Some(crate::chat::permissions::ADMIN), level_movable: true, ..def("server.update.cancel", Kind::Admin, "safe", LOCAL_AND_DISCORD, true, "DELETE", "/api/instance/:id/apply-update") },
    // 게임 설정 파일 원문 (관리자 비밀번호가 들어 있다). 원격 MCP에는 비밀값째 준다 (`MCP_UNLOCKED`, `strips_secrets`)
    def("instance.properties.get", Kind::Query, "safe", LOCAL, true, "GET", "/api/instance/:id/properties"),
    Def { fields: &[field("settings", "object", true)], ..def("instance.properties.set", Kind::Admin, "caution", LOCAL, true, "PUT", "/api/instance/:id/properties") },
    def("server.diagnose", Kind::Query, "safe", LOCAL, true, "POST", "/api/instance/:id/diagnose"),
    // 콘솔 입력 한 줄 (GUI 명령 창과 같은 `POST /command`). 무엇이든 보낼 수 있어 늘 묻는다
    Def { fields: &[field("command", "string", true)], ..def("server.console.send", Kind::Command, "danger", LOCAL, true, "POST", "/api/instance/:id/command") },
    Def {
        fields: &[Field { options_from: Some(OptionsFrom { action: "backup.list", list: "backups", value: "name", label: "label" }), ..path_field("name") }],
        ..def("backup.delete", Kind::Admin, "danger", LOCAL, true, "DELETE", "/api/instance/:id/backups/:name")
    },
    // 알림함 (`crate::notices`): 앱·CLI와 같은 목록. 원격 MCP도 앱 표면으로 닿는다. 디스코드·챗봇에는 열지 않는다
    def("notice.list", Kind::Query, "safe", LOCAL, false, "GET", "/api/notices"),
    def("notice.clear", Kind::Admin, "safe", LOCAL, false, "DELETE", "/api/notices"),
    def("update.check", Kind::Query, "safe", LOCAL_AND_DISCORD, false, "POST", "/api/updates/check"),
    // 원격(디스코드)에서도 끝까지 가도록 받기·적용·업데이터 띄우기를 한 번에 한다 (`/api/updates/install`)
    Def { discord_level: Some(crate::chat::permissions::OWNER), ..def("update.apply", Kind::Admin, "danger", LOCAL_AND_DISCORD, false, "POST", "/api/updates/install") },
];

/// 길드를 받는 액션의 경로 필드 (원격이면 요청이 온 길드로 고정)
const GUILD_FIELD: &str = "guild";

/// 모듈·익스텐션 명령 액션의 접두어 (`server.command:<이름>`)
pub const COMMAND_PREFIX: &str = "server.command:";

/// 모듈 조회 액션의 접두어 (`server.query:<이름>`, module.toml `[[queries]]`)
pub const QUERY_PREFIX: &str = "server.query:";

/// 챗봇에 넣지 않는 설정 키 (비밀값). 모듈 설정의 password 형식 필드도 뺀다
const SECRET_KEYS: &[&str] = &["rest_password", "rcon_password", "password", "token", "secret", "apikey", "api_key"];

pub fn find(id: &str) -> Option<&'static Def> {
    ACTIONS.iter().find(|d| d.id == id)
}

/// 관리 액션의 요구 레벨 (프리셋 열 `admin`): 느슨 2, 기본 2, 엄격 3
pub fn admin_level(preset: &str) -> i64 {
    use crate::chat::permissions::{ADMIN, OWNER};
    if preset == "strict" {
        OWNER
    } else {
        ADMIN
    }
}

pub(crate) fn is_secret_key(key: &str, password_fields: &[String]) -> bool {
    let lower = key.to_ascii_lowercase();
    password_fields.iter().any(|f| f == key) || SECRET_KEYS.iter().any(|s| lower == *s || lower.ends_with(&format!("_{}", s)))
}

/// 원격(디스코드·챗봇)에서 바꿀 수 없는 인스턴스 키: 실행 파일·폴더·인자·메모리 상한과 그 밖으로 새는 연결 대상
const LAUNCH_KEYS: &[&str] = &[
    "executable_path",
    "working_dir",
    "instance_dir",
    "extra_args",
    "extension_data",
    "rest_host",
    "memory_limit_mb",
    // 사용 모드와 그 명단·자동 강퇴: PC 앱·웹에서만 바꾼다 (디스코드·말하는 사바쨩 불가)
    "access",
    "controllers",
    "controllers_only",
    "kick_players",
    // 게임 서버 자동 업데이트: 예약 업데이트처럼 이 PC에서만 켠다
    "auto_update",
];

/// 모듈 설정 필드 중 원격에서 다루지 않는 것들
#[derive(Debug, Default)]
struct FieldRules {
    /// password 형식
    secret: Vec<String>,
    /// 실행 대상·인자가 되는 값: file 형식, path 형식, 형식·정규식 없이 실행 인자로 들어가는 글자 값,
    /// 런타임 경로 설정(`runtime`: 어떤 형식으로 선언하든 실행 대상 검사가 런타임으로 인정한다), REST 접속 대상
    launch: Vec<String>,
}

fn field_rules(module: &crate::module_loader::LoadedModule) -> FieldRules {
    let mut rules = FieldRules::default();
    for f in module.metadata.settings.iter().flat_map(|s| s.fields.iter()) {
        if f.field_type == "password" {
            rules.secret.push(f.name.clone());
        }
        let free_text_arg = !f.arg.is_empty() && f.field_type == "text" && f.format.is_none() && f.pattern.is_none();
        if f.field_type == "file" || f.format.as_deref() == Some("path") || free_text_arg || f.runtime.is_some() {
            rules.launch.push(f.name.clone());
        }
    }
    // 데몬이 REST로 붙을 곳을 정하는 설정 (`[protocols.rest]`)
    rules.launch.extend(module.metadata.rest_target_settings().into_iter().map(str::to_string));
    rules
}

/// 원격 입력에서 비밀값·실행 관련 키를 어느 깊이에서든 찾는다
fn forbidden_remote_key(v: &Value, rules: &FieldRules) -> Option<String> {
    match v {
        Value::Object(m) => m.iter().find_map(|(k, v)| {
            if is_secret_key(k, &rules.secret) || LAUNCH_KEYS.contains(&k.as_str()) || rules.launch.iter().any(|f| f == k) {
                Some(k.clone())
            } else {
                forbidden_remote_key(v, rules)
            }
        }),
        Value::Array(a) => a.iter().find_map(|x| forbidden_remote_key(x, rules)),
        _ => None,
    }
}

/// 원격으로 나가는 결과에서 비밀값을 어느 깊이에서든 지운다
fn strip_secrets(v: &mut Value, password_fields: &[String]) {
    match v {
        Value::Object(m) => {
            m.retain(|k, _| !is_secret_key(k, password_fields));
            m.values_mut().for_each(|x| strip_secrets(x, password_fields));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| strip_secrets(x, password_fields)),
        _ => {}
    }
}

/// 원격으로 나가는 결과에서 PC의 로컬 정보를 어느 깊이에서든 뺀다 (알림 push 경로와 같은 기준):
/// 실행 파일·폴더·인자 키, 콘솔 줄이 든 종료 근거, 자동 재시작 실패 원문, 그리고 문자열 안의 절대 경로
pub(crate) fn strip_local_details(v: &mut Value) {
    const LOCAL_KEYS: [&str; 6] = ["working_dir", "executable_path", "extra_args", "extension_data", "install_path", "stderr_tail"];
    if v.get("success").and_then(Value::as_bool) == Some(false) && v.get("module").is_some() && v.get("function").is_some() {
        for (key, value) in v.as_object_mut().into_iter().flatten() {
            if !matches!(key.as_str(), "module" | "function" | "error_code" | "phase") {
                mask_console_with_paths(value, true);
            }
        }
    }
    match v {
        Value::Object(m) => {
            m.retain(|k, _| !LOCAL_KEYS.contains(&k.as_str()));
            // 파일로 첨부되는 결과(로그 내보내기)는 줄마다 가린다: 통째로 보면 traceback 규칙이 내용을 한 줄로 줄인다
            let file = m.contains_key("fileName").then(|| m.remove("content")).flatten();
            if m.get("evidence").and_then(Value::as_str).is_some_and(|e| !crate::supervisor::crash::shareable_evidence(e)) {
                m.remove("evidence");
            }
            if let Some(args) = m.get_mut("note_args").and_then(Value::as_object_mut) {
                args.remove("reason");
            }
            m.values_mut().for_each(strip_local_details);
            if let Some(content) = file {
                let masked = match content {
                    Value::String(text) => Value::String(text.split('\n').map(|line| mask_local_text(line, false).unwrap_or_else(|| line.to_string())).collect::<Vec<_>>().join("\n")),
                    other => other,
                };
                if let (Some(text), true) = (masked.as_str(), m.contains_key("bytes")) {
                    m.insert("bytes".into(), text.len().into());
                }
                m.insert("content".into(), masked);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(strip_local_details),
        Value::String(s) => {
            if let Some(masked) = mask_local_text(s, false) {
                *s = masked;
            }
        }
        _ => {}
    }
}

/// 전역 권한 덮어쓰기 키로 쓸 수 있는 액션인가: 원격(디스코드·챗봇)에서 부를 수 있고 레벨이 코드에 고정되지 않은 것(기본값만 있는 것은 된다).
/// 인스턴스 액션은 `<instance>/<action id>`로만 판정하므로(`authorize`) 전역 키를 받지 않는다
pub fn overridable(id: &str) -> bool {
    find(id).is_some_and(|d| !d.instance && (d.discord_level.is_none() || d.level_movable) && d.surfaces.iter().any(|s| matches!(s, Surface::Discord | Surface::Chatbot)))
}

/// 문자열의 절대 경로를 `<path>`로 바꾸고, Python traceback은 마지막 줄(예외 문구)만 남긴다. 바뀐 것이 없으면 None
fn mask_local_text(text: &str, single_component: bool) -> Option<String> {
    static QUOTED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PATHS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // 따옴표로 시작하는 경로는 닫는 따옴표까지 (공백 포함)
    let quoted = QUOTED.get_or_init(|| {
        regex::Regex::new(r#""(?:\\\\|[A-Za-z]:[\\/]|/[^\s/"]+/)[^"\r\n]*"|'(?:\\\\|[A-Za-z]:[\\/]|/[^\s/']+/)[^'\r\n]*'"#).unwrap()
    });
    // Windows 드라이브·UNC 경로, 그리고 둘 이상의 조각으로 된 Unix 절대·홈 경로 (URL의 `://`는 `/` 다음이 `/`라 걸리지 않는다).
    // 경로에 공백이 있을 수 있어 그 줄의 끝(또는 따옴표)까지 가린다
    let paths = PATHS.get_or_init(|| {
        regex::Regex::new(r#"\\\\[^\\\s"'<>|]+\\[^\r\n"'<>|]*|\b[A-Za-z]:[\\/][^\r\n"'<>|]*|(?P<pre>^|[\s"'(=:\[])~?/(?:[^\s/"'<>|]+/)+[^\r\n"'<>|]*"#).unwrap()
    });
    let base = if text.contains("Traceback (most recent call last)") {
        text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
    } else {
        text
    };
    let base = quoted.replace_all(base, |c: &regex::Captures| {
        let q = &c[0][..1];
        format!("{q}<path>{q}")
    });
    let mut masked = paths.replace_all(&base, "${pre}<path>").into_owned();
    if single_component {
        static SINGLE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let paths = SINGLE.get_or_init(|| regex::Regex::new(r#"(?P<pre>^|[\s\"'(=:\[])~?/[^\s/\"'<>|][^\r\n\"'<>|]*"#).unwrap());
        masked = paths.replace_all(&masked, "${pre}<path>").into_owned();
    }
    (masked != text).then_some(masked)
}

/// 이 길드에 열지 않은 인스턴스를 결과의 `servers`·`instances` 목록(어느 깊이든, 원소의 `id`)에서 뺀다
fn retain_allowed(v: &mut Value, allowed: &[String]) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if let (true, Some(items)) = (k == "servers" || k == "instances", x.as_array_mut()) {
                    items.retain(|s| s.get("id").and_then(Value::as_str).is_none_or(|id| allowed.iter().any(|a| a == id)));
                }
                retain_allowed(x, allowed);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| retain_allowed(x, allowed)),
        _ => {}
    }
}

// ── 목록 ────────────────────────────────────────────────

/// 언어 카탈로그 (`locales/<lang>/daemon.json`의 `actions`)
fn catalog(locale: &str) -> crate::chat::i18n::Catalog {
    crate::chat::i18n::Catalog::for_language(locale)
}

fn translated(cat: &crate::chat::i18n::Catalog, key: &str) -> Option<String> {
    let text = cat.t(key, &[]);
    (text != key).then_some(text)
}

fn schema(def: &Def) -> Value {
    if def.open_input {
        return json!({ "type": "object", "additionalProperties": true });
    }
    let props: Map<String, Value> = def
        .fields
        .iter()
        .map(|f| {
            let mut prop = json!({ "type": f.ty });
            if let Some(o) = &f.options_from {
                prop["optionsFrom"] = json!({ "action": o.action, "list": o.list, "value": o.value, "label": o.label });
            }
            if let Some(items) = f.items.and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                prop["items"] = items;
            }
            (f.name.to_string(), prop)
        })
        .collect();
    let required: Vec<&str> = def.fields.iter().filter(|f| f.required).map(|f| f.name).collect();
    json!({ "type": "object", "properties": props, "required": required })
}

/// 원격 요청의 입력: 길드 칸은 요청이 온 길드로 데몬이 채우므로(`plan`) 묻지 않는다
fn remote_schema(def: &Def) -> Value {
    let mut input = schema(def);
    if let Some(props) = input["properties"].as_object_mut() {
        props.remove(GUILD_FIELD);
    }
    if let Some(required) = input["required"].as_array_mut() {
        required.retain(|f| f != GUILD_FIELD);
    }
    input
}

/// 필수 입력마다 ` 이름=<이름>`
fn cli_args(required: &[&str]) -> String {
    required.iter().map(|n| format!(" {}=<{}>", n, n)).collect()
}

/// 같은 일을 하는 CLI 한 줄 ("CLI로 보기"). `<server>`·`<필드>` 자리는 화면이 채운다
fn cli_line(def: &Def) -> String {
    let mut line = format!("{} do {}", CLI_STEM, def.id);
    if def.instance {
        line.push_str(" --server <server>");
    }
    let required: Vec<&str> = def.fields.iter().filter(|f| f.required).map(|f| f.name).collect();
    line + &cli_args(&required)
}

fn view(def: &Def, cat: &crate::chat::i18n::Catalog) -> Value {
    let title_key = format!("actions.{}.title", def.id);
    let description = translated(cat, &format!("actions.{}.description", def.id));
    json!({
        "id": def.id,
        "kind": def.kind.name(),
        "risk": def.risk,
        "surfaces": def.surfaces.iter().map(|s| s.name()).collect::<Vec<_>>(),
        "scope": if def.instance { "instance" } else { "none" },
        "input": schema(def),
        "titleKey": title_key,
        "title": translated(cat, &title_key).unwrap_or_else(|| def.id.to_string()),
        "description": description,
        "route": format!("{} {}", def.method, def.path.split('?').next().unwrap_or(def.path)),
        "cli": cli_line(def),
    })
}

/// 모듈 명령 한 개 (`GET /api/instance/:id/commands`의 항목) → 액션. 이름·설명은 요청 언어의 모듈 locales
/// `commands.<name>.label`·`description`이 먼저고, 없으면 module.toml 값 (`locale`은 그 모듈의 locales 한 언어)
fn command_view(cmd: &Value, locale: &Value) -> Option<Value> {
    let name = cmd.get("name")?.as_str()?;
    let risk = crate::commands::risk_of(cmd.get("risk").and_then(Value::as_str));
    // danger 명령도 챗봇이 고를 수 있다: 늘 확인 계획을 거치고 요청자가 확인한다 (`needs_confirm`).
    // `remote = false` 명령은 이 PC 화면에서만
    let surfaces = if cmd["sensitive"] == true || cmd.get("remote").and_then(Value::as_bool) == Some(false) {
        vec!["gui", "cli"]
    } else {
        vec!["gui", "cli", "discord", "chatbot"]
    };
    let text = |key: &str| {
        locale
            .pointer(&format!("/commands/{}/{}", name, key))
            .and_then(Value::as_str)
    };
    let inputs = cmd.get("inputs").cloned().unwrap_or(json!([]));
    let props: Map<String, Value> = inputs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let mut prop = json!({ "type": input_type(i) });
            for (key, target) in [
                ("min", "minimum"),
                ("max", "maximum"),
                ("options", "enum"),
                ("default", "default"),
            ] {
                if let Some(v) = i.get(key).filter(|v| !v.is_null()) {
                    prop[target] = v.clone();
                }
            }
            if let Some(pattern) = i.get("pattern").and_then(Value::as_str) {
                prop["pattern"] = json!(format!("^(?:{})$", pattern));
            }
            if i["type"] == "password" {
                prop["writeOnly"] = json!(true);
                prop.as_object_mut()?.remove("default");
            }
            Some((i.get("name")?.as_str()?.to_string(), prop))
        })
        .collect();
    let required: Vec<&str> = inputs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i.get("required").and_then(Value::as_bool) == Some(true) && i["default"].is_null())
        .filter_map(|i| i.get("name")?.as_str())
        .collect();
    Some(json!({
        "id": format!("{}{}", COMMAND_PREFIX, name),
        "kind": "command",
        "risk": risk,
        "surfaces": surfaces,
        "scope": "instance",
        "input": { "type": "object", "properties": props, "required": required, "additionalProperties": false },
        "titleKey": Value::Null,
        "title": text("label").or_else(|| cmd.get("label").and_then(Value::as_str)).unwrap_or(name),
        "description": text("description").map(Value::from).or_else(|| cmd.get("description").cloned()),
        "source": cmd.get("source"),
        "method": cmd.get("method"),
        "transport": cmd.get("transport"),
        "sensitive": cmd["sensitive"] == true,
        "aliases": cmd.get("aliases"),
        "ready": cmd.get("ready"),
        "reason": cmd.get("reason"),
        "versions": cmd.get("versions"),
        "route": "POST /api/instance/:id/command",
        "cli": format!("{} do {}{} --server <server>{}", CLI_STEM, COMMAND_PREFIX, name, cli_args(&required)),
    }))
}

fn input_type(input: &Value) -> &'static str {
    match input.get("type").and_then(Value::as_str) {
        Some("number") => "number",
        Some("integer") => "integer",
        Some("boolean") => "boolean",
        _ => "string",
    }
}

/// 모듈 locales 한 언어 (`<모듈>/locales/<lang>.json`). 없거나 못 읽으면 Null
pub(crate) fn module_locale(module: &LoadedModule, lang: &str) -> std::sync::Arc<Value> {
    crate::chat::api::module_locale(std::path::Path::new(&module.path), lang).unwrap_or_default()
}

/// 조회 문구: 모듈 locales `queries.<name>.<key>` → module.toml 값
fn query_text(locale: &Value, query: &ModuleQuery, key: &str) -> Option<String> {
    let declared = if key == "label" { &query.label } else { &query.description };
    locale.pointer(&format!("/queries/{}/{}", query.name, key)).and_then(Value::as_str).map(str::to_string).or_else(|| declared.clone())
}

fn query_input_schema(query: &ModuleQuery) -> Value {
    let props: Map<String, Value> = query.inputs.iter().map(|i| (i.name.clone(), json!({ "type": if i.input_type.as_deref() == Some("number") { "number" } else { "string" } }))).collect();
    let required: Vec<&str> = query.inputs.iter().filter(|i| i.required == Some(true)).map(|i| i.name.as_str()).collect();
    json!({ "type": "object", "properties": props, "required": required })
}

/// 모듈 조회 한 개 → 액션 (`locale`은 그 모듈의 locales 한 언어)
fn query_view(query: &ModuleQuery, locale: &Value) -> Value {
    json!({
        "id": format!("{}{}", QUERY_PREFIX, query.name),
        "kind": "query",
        "risk": "safe",
        "surfaces": ALL.iter().map(|s| s.name()).collect::<Vec<_>>(),
        "scope": "instance",
        "input": query_input_schema(query),
        "titleKey": Value::Null,
        "title": query_text(locale, query, "label").unwrap_or_else(|| query.name.clone()),
        "description": query_text(locale, query, "description"),
        "route": "POST /api/instance/:id/query/:name",
        "cli": format!("{} do {}{} --server <server>{}", CLI_STEM, QUERY_PREFIX, query.name, cli_args(&query.inputs.iter().filter(|i| i.required == Some(true)).map(|i| i.name.as_str()).collect::<Vec<_>>())),
    })
}

/// 인스턴스의 모듈
async fn instance_module(server: &IPCServer, instance: &str) -> Option<LoadedModule> {
    let sup = server.supervisor.read().await;
    let module = sup.instance_store.get(instance)?.module_name.clone();
    sup.module_loader.get_module(&module).ok()
}

/// `GET /api/actions` 본문
pub async fn list(server: &IPCServer, surface: Option<Surface>, instance: Option<&str>, locale: &str) -> Value {
    let cat = catalog(locale);
    let mut actions: Vec<Value> = ACTIONS
        .iter()
        .filter(|d| surface.is_none_or(|s| d.surfaces.contains(&s)))
        .filter(|d| instance.is_none() || d.instance)
        .map(|d| view(d, &cat))
        .collect();
    if let Some(id) = instance {
        // 모듈이 지원해야 하는 액션은 그 인스턴스의 모듈이 지원할 때만
        let module = instance_module(server, id).await;
        actions.retain(|a| match a["id"].as_str().and_then(module_support) {
            Some(supports) => module.as_ref().is_some_and(supports),
            None => true,
        });
        // 조회는 모든 표면에 열려 있다
        let texts = module
            .as_ref()
            .map(|m| module_locale(m, &crate::chat::i18n::normalize_language(locale)))
            .unwrap_or_default();
        if let Some(module) = module {
            actions.extend(module.metadata.queries.iter().map(|q| query_view(q, &texts)));
        }
        let resp = call(server, "GET", &format!("/api/instance/{}/commands", seg(id)), None).await;
        for cmd in resp
            .body
            .get("commands")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(v) = command_view(cmd, &texts) {
                let on = surface.is_none_or(|s| {
                    v["surfaces"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == s.name()))
                });
                if on {
                    actions.push(v);
                }
            }
        }
    }
    json!({ "actions": actions, "locale": crate::chat::i18n::normalize_language(locale) })
}

/// 원격(디스코드·챗봇)에서 부를 수 있는가
fn reachable_remotely(surfaces: &Value) -> bool {
    surfaces.as_array().is_some_and(|a| a.iter().any(|s| s == "discord" || s == "chatbot"))
}

/// `GET /api/permissions/:guildId/commands`: 이 길드에서 원격으로 부를 수 있는 명령·액션마다 지금 요구 레벨.
/// 권한 화면의 계단은 이 목록을 그대로 그린다 (판정은 `authorize`와 같은 `required_level`)
pub async fn permission_board(server: &IPCServer, guild_id: &str, locale: &str) -> Value {
    let bot = server.config_store.get_bot_config().await;
    let node = bot.node_settings.get(guild_id);
    let perms = NodePermissions::from_node(node);
    let risks = crate::service::discord::GuildSettings::from_node(node).unwrap_or_default().command_risks;
    let allowed: Option<Vec<String>> =
        node.and_then(|n| n.get("allowedInstances")).and_then(Value::as_array).map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_string)).collect());
    let instances: Vec<(String, String, String)> = {
        let sup = server.supervisor.read().await;
        sup.instance_store
            .list()
            .iter()
            .filter(|i| allowed.as_ref().is_none_or(|a| a.contains(&i.id)))
            .map(|i| (i.id.clone(), i.name.clone(), i.module_name.clone()))
            .collect()
    };
    // keys: 덮어쓰기 키 (먼저 보는 것부터). 화면은 첫 키에 쓰고, 프리셋대로 되돌릴 때는 모두 지운다.
    // riskKey: 디스코드 되묻기 단계 키 (`discord.commandRisks`, `needs_confirm`과 같은 모양). confirmRisk는 이 길드에서 쓰는 단계
    let entry = |instance: &str, action: &str, name: &str, title: &Value, kind: &str, risk: &str, level: i64, preset: i64, fixed: bool, keys: Vec<String>| {
        let overridden = !fixed && keys.iter().any(|k| perms.override_level(k).is_some());
        let risk_key = if instance.is_empty() { action.to_string() } else { format!("{instance}/{action}") };
        let confirm_risk = risks.get(&risk_key).map_or(risk, String::as_str);
        json!({
            "key": keys.first(),
            "keys": keys,
            "instance": (!instance.is_empty()).then_some(instance),
            "name": name,
            "title": title,
            "kind": kind,
            "risk": risk,
            "riskKey": risk_key,
            "confirmRisk": confirm_risk,
            "level": level,
            "preset": preset,
            "overridden": overridden,
            "fixed": fixed,
        })
    };
    let action_entry = |instance: &str, a: &Value| -> Option<Value> {
        let id = a["id"].as_str()?;
        let def = find(id);
        let kind = def.map(|d| d.kind).unwrap_or(Kind::Query);
        let risk = a["risk"].as_str().unwrap_or("safe");
        let fixed = def.and_then(|d| d.discord_level);
        let level = required_level(&perms, instance, id, None, kind, risk, fixed);
        let preset = fixed.unwrap_or_else(|| preset_need(&perms, kind, risk));
        let name = builtin_command(id).unwrap_or(id);
        let pinned = fixed.is_some() && !movable(id);
        let mut item = entry(instance, id, name, &a["title"], kind.name(), risk, level, preset, pinned, override_keys(instance, id));
        // 조작 가능 명단에 있는 사람도 하는 일 (권한 계단의 "조작 가능" 묶음)
        if crate::controllers::CONTROLLED_ACTIONS.contains(&id) {
            item["controllers"] = json!(true);
        }
        Some(item)
    };
    let mut items = Vec::new();
    let globals = list(server, None, None, locale).await;
    for a in globals["actions"].as_array().into_iter().flatten() {
        if a["scope"] == "none" && reachable_remotely(&a["surfaces"]) {
            items.extend(action_entry("", a));
        }
    }
    for (id, _, _) in &instances {
        let actions = list(server, None, Some(id), locale).await;
        let actions: Vec<&Value> = actions["actions"].as_array().into_iter().flatten().filter(|a| reachable_remotely(&a["surfaces"])).collect();
        // 내장 명령(start 등)은 액션 하나로만 둔다
        let builtin: Vec<&str> = actions.iter().filter_map(|a| a["id"].as_str().and_then(builtin_command)).collect();
        for a in actions {
            match a["id"].as_str().and_then(|i| i.strip_prefix(COMMAND_PREFIX)) {
                Some(cmd) if builtin.contains(&cmd) => {}
                Some(cmd) => {
                    let risk = a["risk"].as_str().unwrap_or("caution");
                    let level = perms.required(id, cmd, risk);
                    let keys = vec![format!("{}/{}", id, cmd)];
                    let mut item = entry(id, a["id"].as_str().unwrap_or_default(), cmd, &a["title"], "command", risk, level, perms.preset_need(risk), false, keys);
                    // 게임(모듈·플러그인) 명령: 화면은 칩에 명령 원문을, 번역 이름은 말풍선에 쓴다
                    item["module"] = json!(true);
                    items.push(item);
                }
                None if a["scope"] == "instance" => items.extend(action_entry(id, a)),
                None => {}
            }
        }
    }
    json!({
        "guildId": guild_id,
        "instances": instances.iter().map(|(id, name, module)| json!({ "id": id, "name": name, "module": module })).collect::<Vec<_>>(),
        "items": items,
    })
}

/// 입력 칸마다 언어별 제목 (`title: {<locale>: …}`). 제목이 하나도 없는 칸은 그대로 둔다
fn with_field_titles(mut input: Value, titles: impl Fn(&str) -> Map<String, Value>) -> Value {
    if let Some(props) = input["properties"].as_object_mut() {
        for (name, field) in props.iter_mut() {
            let title = titles(name);
            if !title.is_empty() {
                field["title"] = Value::Object(title);
            }
        }
    }
    input
}

/// heartbeat `metadata.actions` (디스코드·챗봇 표면만, 인스턴스 펼침 없이). 상한: 64개, 32768바이트.
/// 고정 액션 뒤에 모듈 조회(`server.query:<이름>`, `module` 필드로 어느 모듈의 것인지)를 모듈·이름 순으로 붙인다
pub const HEARTBEAT_MAX_ACTIONS: usize = 64;
pub const HEARTBEAT_MAX_BYTES: usize = 32768;

/// 모듈이 지원해야 쓸 수 있는 고정 액션과 그 판정
fn module_support(id: &str) -> Option<fn(&LoadedModule) -> bool> {
    match id {
        "server.players" => Some(|m| m.metadata.players_function.is_some()),
        "server.chat" => Some(|m| m.metadata.chat_send_function.is_some()),
        // 밖에 여는 포트(`public`)를 선언한 모듈만 확인할 것이 있다
        "server.port_check" | "server.address" => Some(|m| m.metadata.settings.as_ref().is_some_and(|s| s.fields.iter().any(|f| f.public.is_some()))),
        _ => None,
    }
}

pub fn heartbeat_actions(locales: &[&str], modules: &[LoadedModule]) -> (Vec<Value>, bool) {
    let cats: Vec<(&str, crate::chat::i18n::Catalog)> = locales.iter().map(|l| (*l, catalog(l))).collect();
    let remote = |d: &Def| -> Vec<Surface> { d.surfaces.iter().copied().filter(|s| *s == Chatbot || (*s == Discord && d.remote_menu)).collect() };
    let mut defs: Vec<&Def> = ACTIONS.iter().filter(|d| !remote(d).is_empty()).collect();
    defs.sort_by_key(|d| d.id);
    let mut out = Vec::new();
    let mut size = 2usize;
    let mut truncated = false;
    let mut items = Vec::new();
    for d in defs {
        let title: Map<String, Value> = cats
            .iter()
            .map(|(l, c)| (l.to_string(), json!(translated(c, &format!("actions.{}.title", d.id)).unwrap_or_else(|| d.id.to_string()))))
            .collect();
        let mut item = json!({
            "id": d.id,
            "kind": d.kind.name(),
            "risk": d.risk,
            "surfaces": remote(d).iter().map(|s| s.name()).collect::<Vec<_>>(),
            "scope": if d.instance { "instance" } else { "none" },
            "title": title,
            "input": with_field_titles(remote_schema(d), |name| {
                cats.iter().filter_map(|(l, c)| Some((l.to_string(), json!(translated(c, &format!("actions.field.{}", name))?)))).collect()
            }),
        });
        // 서버 슬래시 루트 아래 짧은 이름 (`/<서버> 상태`): 제목의 "서버"를 뺀 것. 문구가 있는 언어만
        let name: Map<String, Value> =
            cats.iter().filter_map(|(l, c)| Some((l.to_string(), json!(translated(c, &format!("actions.{}.name", d.id))?)))).collect();
        if !name.is_empty() {
            item["name"] = Value::Object(name);
        }
        // 고정 요구 레벨: 명령별 덮어쓰기·프리셋보다 먼저다 (`authorize`). 옮길 수 있는 기본값은 덮어쓰기 다음이다
        if let Some(level) = d.discord_level {
            item[if d.level_movable { "defaultLevel" } else { "level" }] = json!(level);
        }
        if d.private {
            item["private"] = json!(true);
        }
        if d.secret {
            item["secret"] = json!(true);
        }
        // 조작 가능 명단에 있는 사람도 하는 일: 릴레이는 이 표시로 명단을 적용할 액션을 안다
        if crate::controllers::CONTROLLED_ACTIONS.contains(&d.id) {
            item["controllers"] = json!(true);
        }
        // 모듈이 지원해야 하는 액션: 그 모듈 이름들 (릴레이는 이 모듈의 서버에만 하위 명령을 만든다)
        if let Some(supports) = module_support(d.id) {
            let mut names: Vec<&str> = modules.iter().filter(|m| supports(m)).map(|m| m.metadata.name.as_str()).collect();
            names.sort_unstable();
            item["modules"] = json!(names);
        }
        items.push(item);
    }
    let mut modules: Vec<&LoadedModule> = modules.iter().filter(|m| !m.metadata.queries.is_empty()).collect();
    modules.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    for m in modules {
        let module_locales: Vec<(&str, std::sync::Arc<Value>)> =
            locales.iter().map(|l| (*l, module_locale(m, l))).collect();
        let mut queries: Vec<&ModuleQuery> = m.metadata.queries.iter().collect();
        queries.sort_by(|a, b| a.name.cmp(&b.name));
        for q in queries {
            let text = |key: &str| -> Map<String, Value> {
                module_locales
                    .iter()
                    .filter_map(|(l, loc)| Some((l.to_string(), json!(query_text(loc, q, key)?))))
                    .collect()
            };
            let mut title = text("label");
            for l in locales {
                title.entry(l.to_string()).or_insert_with(|| json!(q.name));
            }
            let mut item = json!({
                "id": format!("{}{}", QUERY_PREFIX, q.name),
                "kind": "query",
                "risk": "safe",
                "surfaces": ["discord", "chatbot"],
                "scope": "instance",
                "module": m.metadata.name,
                "title": title,
                "input": with_field_titles(query_input_schema(q), |name| {
                    let declared = q.inputs.iter().find(|i| i.name == name).and_then(|i| i.label.clone());
                    module_locales
                        .iter()
                        .filter_map(|(l, loc)| {
                            let label = loc.pointer(&format!("/queries/{}/inputs/{}/label", q.name, name)).and_then(Value::as_str).map(str::to_string).or_else(|| declared.clone())?;
                            Some((l.to_string(), json!(label)))
                        })
                        .collect()
                }),
            });
            let description = text("description");
            if !description.is_empty() {
                item["description"] = Value::Object(description);
            }
            if q.private {
                item["private"] = json!(true);
            }
            items.push(item);
        }
    }
    // 상한을 넘으면 칸 제목부터 뺀다 (릴레이는 제목이 없으면 칸 이름을 보인다)
    let total: usize = 2 + items.iter().map(|i| i.to_string().len() + 1).sum::<usize>();
    if total > HEARTBEAT_MAX_BYTES {
        for item in &mut items {
            for field in item["input"]["properties"].as_object_mut().into_iter().flat_map(|p| p.values_mut()) {
                if let Some(f) = field.as_object_mut() {
                    f.remove("title");
                }
            }
        }
    }
    for item in items {
        let len = item.to_string().len() + 1;
        if out.len() >= HEARTBEAT_MAX_ACTIONS || size + len > HEARTBEAT_MAX_BYTES {
            truncated = true;
            break;
        }
        size += len;
        out.push(item);
    }
    (out, truncated)
}

// ── 계획·실행 ────────────────────────────────────────────

/// 요청한 쪽
#[derive(Debug, Clone)]
pub struct Caller {
    pub surface: Surface,
    /// 릴레이에서 온 요청 (레벨 판정 대상)
    pub remote: Option<Requester>,
    pub origin: crate::audit::Origin,
    pub locale: String,
}

impl Caller {
    /// GUI·CLI에서 온 HTTP 요청 (`X-Saba-Client`)
    pub fn local(origin: crate::audit::Origin, locale: String) -> Self {
        let surface = if origin.source == "gui" { Gui } else { Cli };
        Self { surface, remote: None, origin, locale }
    }

    /// 원격 MCP(계정 주인의 AI 에이전트): 앱과 같은 표면, 길드 없는 요청자. 레벨은 주인 판정(`owner`)으로 정해진다
    pub fn mcp(user: String, owner: String, confirmed_by: Option<String>, user_name: Option<String>, locale: String) -> Self {
        let mut origin = crate::audit::Origin::new(MCP_VIA);
        origin.user = Some(user.clone());
        origin.user_name = user_name;
        origin.via = Some(MCP_VIA.to_string());
        let who = Requester { guild_id: None, user_id: Some(user), owner_id: Some(owner), via_chatbot: false, confirmed_by, guild_owner_id: None };
        Self { surface: Gui, remote: Some(who), origin, locale }
    }

    /// planId를 묶는 키: 출처·길드·사용자 (via는 계획에 따로 남겨 실행 때 상한으로 쓴다)
    fn owner_key(&self) -> String {
        match &self.remote {
            Some(r) => format!("relay|{}|{}", r.guild_id.as_deref().unwrap_or(""), r.user_id.as_deref().unwrap_or("")),
            None => format!("local|{}", self.origin.source),
        }
    }
}

/// 실패 (`{success:false, error_code, error, ...}`)
#[derive(Debug, Clone, PartialEq)]
pub struct ActionError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub data: Value,
}

impl ActionError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), data: Value::Null }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "success": false, "error_code": self.code, "error": self.message });
        if let Value::Object(extra) = &self.data {
            for (k, val) in extra {
                v[k] = val.clone();
            }
        }
        v
    }
}

/// 실행할 것 하나로 푼 액션
#[derive(Debug, Clone)]
struct Resolved {
    id: String,
    kind: Kind,
    risk: String,
    surfaces: Vec<Surface>,
    discord_level: Option<i64>,
    guild_owner: bool,
    method: &'static str,
    uri: String,
    body: Option<Value>,
    instance: Option<String>,
    /// `server.command:<이름>`의 명령 이름 (레벨 덮어쓰기 키)
    command: Option<String>,
    input: Map<String, Value>,
}

fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn bad_input(field: &str, reason: &str) -> ActionError {
    ActionError { data: json!({ "field": field, "reason": reason }), ..ActionError::new(400, "invalid_input", format!("Invalid input '{}': {}", field, reason)) }
}

fn type_ok(ty: &str, v: &Value) -> bool {
    match ty {
        "string" => v.is_string(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        _ => true,
    }
}

/// 선언과 입력으로 부를 라우트를 만든다 (검증만, 부작용 없음)
async fn resolve(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller) -> Result<Resolved, ActionError> {
    resolve_in(server, id, instance, input, caller, None).await
}

/// `module_hint`: 아직 없는 서버(같은 계획에서 만들 서버)의 모듈. 원격 설정 검사에 쓴다
async fn resolve_in(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller, module_hint: Option<&str>) -> Result<Resolved, ActionError> {
    let mut input = match input {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err(bad_input("input", "must be an object")),
    };
    if let Some(name) = id.strip_prefix(QUERY_PREFIX) {
        let Some(instance) = instance else { return Err(bad_input("instance", "required")) };
        if server.supervisor.read().await.instance_store.get(instance).is_none() {
            return Err(ActionError::new(404, "instance_not_found", format!("Instance not found: {}", instance)));
        }
        let query = instance_module(server, instance).await.and_then(|m| m.metadata.queries.iter().find(|q| q.name == name).cloned());
        let Some(query) = query else { return Err(ActionError::new(404, "unknown_action", format!("Unknown action: {}", id))) };
        if let Some(key) = input.keys().find(|k| !query.inputs.iter().any(|i| &i.name == *k)) {
            return Err(bad_input(key, "unknown field"));
        }
        let args = crate::commands::bind(&query.inputs, &crate::commands::Args::Named(input.clone()))
            .map_err(|e| bad_input(e.field.as_deref().unwrap_or("input"), &e.message))?;
        return Ok(Resolved {
            id: id.to_string(),
            kind: Kind::Query,
            risk: "safe".into(),
            surfaces: ALL.to_vec(),
            discord_level: None,
            guild_owner: false,
            method: "POST",
            uri: format!("/api/instance/{}/query/{}", seg(instance), seg(name)),
            body: Some(json!({ "args": Value::Object(args) })),
            instance: Some(instance.to_string()),
            command: None,
            input,
        });
    }
    if let Some(name) = id.strip_prefix(COMMAND_PREFIX) {
        let Some(instance) = instance else {
            return Err(bad_input("instance", "required"));
        };
        let list = crate::service::command::catalog(server, instance, Some(name), false)
            .await
            .map_err(|_| ActionError::new(404, "instance_not_found", "Instance not found".to_string()))?;
        let Some(cmd) = list["commands"].as_array().and_then(|c| c.first()) else {
            return Err(ActionError::new(
                404,
                "unknown_action",
                format!("Unknown action: {}", id),
            ));
        };
        if matches!(
            cmd["reason"].as_str(),
            Some("unsupported_settings" | "unsupported_version" | "in_game_only")
        ) {
            return Err(ActionError::new(
                409,
                "command_unavailable",
                "Command is unavailable for this server".to_string(),
            ));
        }
        let view = command_view(cmd, &Value::Null).ok_or_else(|| bad_input("command", "invalid command"))?;
        let inputs = serde_json::from_value::<Vec<crate::module_loader::CommandInput>>(cmd["inputs"].clone())
            .map_err(|_| bad_input("command", "invalid inputs"))?;
        let input = crate::commands::bind(&inputs, &crate::commands::Args::Named(input))
            .map_err(|e| bad_input(e.field.as_deref().unwrap_or("args"), &e.message))?;
        let surfaces = view["surfaces"].as_array().into_iter().flatten().filter_map(|s| s.as_str().and_then(Surface::parse)).collect();
        return Ok(Resolved {
            id: id.to_string(),
            kind: Kind::Command,
            risk: view["risk"].as_str().unwrap_or("caution").to_string(),
            surfaces,
            discord_level: None,
            guild_owner: false,
            method: "POST",
            uri: format!("/api/instance/{}/command", seg(instance)),
            body: Some(json!({ "command": name, "args": Value::Object(input.clone()), "mode": "form" })),
            instance: Some(instance.to_string()),
            command: Some(name.to_string()),
            input,
        });
    }
    let Some(def) = find(id) else { return Err(ActionError::new(404, "unknown_action", format!("Unknown action: {}", id))) };
    let instance = match (def.instance, instance) {
        (true, None) => return Err(bad_input("instance", "required")),
        (true, Some(i)) => Some(i.to_string()),
        (false, _) => None,
    };
    // 원격 요청이 다루는 길드는 그 요청이 온 길드뿐이다. 길드 없이 오는 원격 MCP(PC 주인)는 앱처럼 길드를 고른다
    if let Some(who) = caller.remote.as_ref().filter(|w| !(w.guild_id.is_none() && caller.origin.via.as_deref() == Some(MCP_VIA))) {
        if def.fields.iter().any(|f| f.in_path && f.name == GUILD_FIELD) {
            let Some(own) = who.guild_id.clone() else { return Err(bad_input(GUILD_FIELD, "required")) };
            match input.get(GUILD_FIELD) {
                Some(g) if g.as_str() != Some(own.as_str()) => return Err(bad_input(GUILD_FIELD, "only this server's settings")),
                _ => {
                    input.insert(GUILD_FIELD.into(), Value::String(own));
                }
            }
        }
    }
    let mut body = input.clone();
    if !def.open_input {
        for key in input.keys() {
            if !def.fields.iter().any(|f| f.name == key) {
                return Err(bad_input(key, "unknown field"));
            }
        }
    }
    let mut uri = def.path.to_string();
    if let Some(i) = &instance {
        uri = uri.replace(":id", &seg(i));
    }
    for f in def.fields {
        match input.get(f.name) {
            None if f.required => return Err(bad_input(f.name, "required")),
            None => {}
            // PATCH는 null이 그 키를 기본값으로 되돌린다
            Some(Value::Null) if !f.required && def.method == "PATCH" => {}
            Some(v) if !type_ok(f.ty, v) => return Err(bad_input(f.name, &format!("must be {}", f.ty))),
            Some(v) if f.in_path => {
                let text = v.as_str().unwrap_or_default();
                if text.is_empty() {
                    return Err(bad_input(f.name, "required"));
                }
                uri = uri.replace(&format!(":{}", f.name), &seg(text));
                body.remove(f.name);
            }
            Some(_) => {}
        }
    }
    // 원격(디스코드·챗봇)은 비밀값과 실행 파일·폴더·인자를 바꾸지 못한다 (어느 깊이든, 모듈 필드 포함).
    // 원격 MCP는 사용 모드와 그 명단만 바꾼다 (`MCP_ACCESS_KEYS`)
    if caller.remote.is_some() && matches!(def.id, "instance.settings.set" | "instance.create") {
        let mut input = input.clone();
        if caller.origin.via.as_deref() == Some(MCP_VIA) {
            input.retain(|k, _| !MCP_ACCESS_KEYS.contains(&k.as_str()));
        }
        let module = match &instance {
            Some(i) => server.supervisor.read().await.instance_store.get(i).map(|x| x.module_name.clone()).or_else(|| module_hint.map(str::to_string)),
            None => input.get("module_name").and_then(Value::as_str).map(str::to_string),
        };
        let rules = match module {
            Some(m) => server.supervisor.read().await.module_loader.get_module(&m).map(|m| field_rules(&m)).unwrap_or_default(),
            None => FieldRules::default(),
        };
        if let Some(key) = forbidden_remote_key(&Value::Object(input.clone()), &rules) {
            return Err(bad_input(&key, "this value cannot be changed remotely"));
        }
        // 서버 설정은 한 칸씩만 (묶음 값은 안에 무엇이 있는지 원격에서 다 볼 수 없다)
        if def.id == "instance.settings.set" {
            if let Some((key, _)) = input.iter().find(|(_, v)| v.is_object() || v.is_array()) {
                return Err(bad_input(key, "this value cannot be changed remotely"));
            }
        }
    }
    // GET은 본문이 없으므로 남은 입력을 쿼리로 싣는다
    if def.method == "GET" && !body.is_empty() {
        let query: Vec<String> = body
            .iter()
            .map(|(k, v)| format!("{}={}", seg(k), seg(&v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))))
            .collect();
        uri.push(if uri.contains('?') { '&' } else { '?' });
        uri.push_str(&query.join("&"));
    }
    let body = if def.method == "GET" || def.method == "DELETE" || (body.is_empty() && !def.open_input && def.fields.is_empty()) {
        None
    } else {
        Some(Value::Object(body))
    };
    Ok(Resolved {
        id: def.id.to_string(),
        kind: def.kind,
        risk: def.risk.to_string(),
        surfaces: def.surfaces.to_vec(),
        discord_level: def.discord_level,
        guild_owner: def.guild_owner,
        method: def.method,
        uri,
        body,
        instance,
        command: None,
        input,
    })
}

/// 원격으로 나가는 결과에서 지울 모듈 password 필드 이름 (모든 모듈)
async fn all_password_fields(server: &IPCServer) -> Vec<String> {
    let sup = server.supervisor.read().await;
    sup.module_loader.discover_modules().unwrap_or_default().iter().flat_map(|m| field_rules(m).secret).collect()
}

/// 길드가 `allowedInstances`를 정했으면 그 목록 (원격만)
async fn allowed_instances(server: &IPCServer, caller: &Caller) -> Option<Vec<String>> {
    let guild = caller.remote.as_ref()?.guild_id.clone()?;
    let bot = server.config_store.get_bot_config().await;
    let list = bot.node_settings.get(&guild)?.get("allowedInstances")?.as_array()?.clone();
    Some(list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

/// `discord_level`이 길드가 옮길 수 있는 기본값인가 (`Def::level_movable`)
fn movable(id: &str) -> bool {
    find(id).is_some_and(|d| d.level_movable)
}

/// 원격 요청 하나의 요구 레벨 (`authorize`와 권한 계단 공통). 고정 레벨 → 명령별 덮어쓰기 → 프리셋 순이다
fn required_level(perms: &NodePermissions, instance: &str, id: &str, command: Option<&str>, kind: Kind, risk: &str, fixed: Option<i64>) -> i64 {
    if let Some(level) = fixed {
        // 옮길 수 있는 기본 레벨이면 명령별 덮어쓰기가 먼저다
        if movable(id) {
            return override_keys(instance, id).iter().find_map(|k| perms.override_level(k)).unwrap_or(level);
        }
        return level;
    }
    if let Some(cmd) = command {
        return perms.required(instance, cmd, risk);
    }
    override_keys(instance, id).iter().find_map(|k| perms.override_level(k)).unwrap_or_else(|| preset_need(perms, kind, risk))
}

/// 덮어쓰기가 없을 때의 요구 레벨: 관리 액션은 `admin`, 나머지는 risk별 프리셋
fn preset_need(perms: &NodePermissions, kind: Kind, risk: &str) -> i64 {
    if kind == Kind::Admin {
        perms.admin_need()
    } else {
        perms.preset_need(risk)
    }
}

/// 요구 레벨 스냅샷의 재료: 디스코드·챗봇에서 부를 수 있는 액션과 모듈 명령, 서버 목록 (heartbeat가 싣는 것과 같은 목록)
#[derive(Default)]
pub struct RemoteTargets {
    /// heartbeat `actions` 항목 (`heartbeat_actions`): `id`·`risk`·`scope`를 읽는다
    pub actions: Vec<Value>,
    /// 모듈 이름 → 원격으로 부르는 명령 (이름, risk)
    pub commands: Vec<(String, Vec<(String, String)>)>,
    /// (인스턴스 id, 모듈 이름)
    pub instances: Vec<(String, String)>,
}

/// heartbeat `permissions[guild].required` (SINCE 0.1.14-beta.2): 한 길드에서 액션·모듈 명령마다 지금 요구 레벨.
/// 판정(`authorize`)·권한 계단과 같은 `required_level`로 세어, 릴레이가 규칙을 따로 갖지 않고 이 값만 읽게 한다.
/// `actions`·`commands`는 덮어쓰기가 없는 서버에서의 값이고(서버 없는 액션은 최종값), `servers`에는 서버마다 그와 다른 것만 싣는다.
/// `allowed`는 그 길드가 볼 수 있는 서버다 (없으면 모두)
pub fn required_snapshot(perms: &NodePermissions, allowed: Option<&[&str]>, targets: &RemoteTargets) -> Value {
    let instances: Vec<&(String, String)> = targets.instances.iter().filter(|(id, _)| allowed.is_none_or(|a| a.contains(&id.as_str()))).collect();
    let mut actions = Map::new();
    let mut commands = Map::new();
    let mut servers: Map<String, Value> = Map::new();
    for a in &targets.actions {
        let Some(id) = a["id"].as_str() else { continue };
        // 모듈 조회(`server.query:<이름>`)는 표에 없다: 권한 계단과 같이 조회로 본다
        let def = find(id);
        let kind = def.map_or(Kind::Query, |d| d.kind);
        let risk = a["risk"].as_str().unwrap_or("safe");
        let fixed = def.and_then(|d| d.discord_level);
        if a["scope"] != "instance" {
            actions.insert(id.to_string(), json!(required_level(perms, "", id, None, kind, risk, fixed)));
            continue;
        }
        let base = fixed.unwrap_or_else(|| preset_need(perms, kind, risk));
        actions.insert(id.to_string(), json!(base));
        for (instance, _) in &instances {
            let level = required_level(perms, instance, id, None, kind, risk, fixed);
            if level != base {
                servers.entry(instance.clone()).or_insert_with(|| json!({}))["actions"][id] = json!(level);
            }
        }
    }
    for (module, list) in &targets.commands {
        let mut defaults = Map::new();
        for (name, risk) in list {
            let base = perms.default_required(name, risk);
            defaults.insert(name.clone(), json!(base));
            for (instance, _) in instances.iter().filter(|(_, m)| m == module) {
                let level = perms.required(instance, name, risk);
                if level != base {
                    servers.entry(instance.clone()).or_insert_with(|| json!({}))["commands"][name.as_str()] = json!(level);
                }
            }
        }
        commands.insert(module.clone(), Value::Object(defaults));
    }
    json!({ "actions": actions, "commands": commands, "servers": servers })
}

/// 액션의 덮어쓰기 키 (먼저 보는 것부터). 내장 서버 액션은 명령 경로·권한 화면과 같은 키(`<instance>/stop` 등)가 먼저다
fn override_keys(instance: &str, id: &str) -> Vec<String> {
    if instance.is_empty() {
        return vec![id.to_string()];
    }
    let action_key = format!("{}/{}", instance, id);
    match builtin_command(id) {
        // players는 릴레이 사전 판정이 액션 키(`<instance>/server.players`)만 보므로 그 키에 쓴다 (둘 다 읽는다)
        Some("players") => vec![action_key, format!("{}/players", instance)],
        Some(cmd) => vec![format!("{}/{}", instance, cmd), action_key],
        None => vec![action_key],
    }
}

/// 표면과 레벨 판정. 챗봇 경로는 표면부터 본다 (레벨·설정으로 풀 수 없다)
async fn authorize(server: &IPCServer, r: &Resolved, caller: &Caller) -> Result<(), ActionError> {
    authorize_in(server, r, caller, None).await
}

/// `authorize`. `new_server_module`은 같은 계획에서 앞서 만들 서버(`@N`)를 쓰는 단계일 때 그 생성 단계의 모듈이다
/// (아직 없는 서버라 원격 포트 규칙이 그 모듈의 PC 전용 칸을 이것으로 찾는다. 모듈이 없으면 빈 이름)
async fn authorize_in(server: &IPCServer, r: &Resolved, caller: &Caller, new_server_module: Option<&str>) -> Result<(), ActionError> {
    // 원격 포트(짝 맺은 PC)에서 온 계획·실행은 대상 라우트·칸을 원격 포트의 규칙으로 미리 본다.
    // 실행이 안에서 부르는 라우터도 같은 규칙 층(`remote_daemon::server::rules`)을 지나지만, 여러 단계 계획이
    // 앞 단계만 돌고 뒤 단계에서 멈추지 않게 계획 때 거절한다
    // 원격 MCP도 웹 원격·짝 맺은 PC와 같이 PC에서만 하는 일과 PC 전용 칸을 막는다
    // 원격 MCP는 계정 주인의 개인 에이전트라 앱 업데이트와 게임 설정 원문은 연다 (`MCP_UNLOCKED`)
    let mcp = caller.origin.via.as_deref() == Some(MCP_VIA);
    let remote_rules = (caller.remote.is_none() && caller.origin.source == "remote") || (mcp && !MCP_UNLOCKED.contains(&r.id.as_str()));
    if remote_rules {
        if let Some(refused) = crate::remote_daemon::server::refusal(server, r.method, &r.uri, r.body.as_ref(), new_server_module).await {
            let (status, code) = (refused.status().as_u16(), refused.code());
            return Err(match refused {
                crate::remote_daemon::server::Refused::Fields(fields) => ActionError {
                    data: json!({ "fields": fields }),
                    ..ActionError::new(status, code, "These settings can only be changed on the PC")
                },
                crate::remote_daemon::server::Refused::Route(..) => ActionError::new(status, code, "This can only be done on that PC itself"),
            });
        }
    }
    if !r.surfaces.contains(&caller.surface) {
        return Err(ActionError::new(403, "action_not_allowed", format!("'{}' is not available from {}", r.id, caller.surface.name())));
    }
    let Some(who) = &caller.remote else { return Ok(()) };
    let bot = server.config_store.get_bot_config().await;
    let node = who.guild_id.as_deref().and_then(|g| bot.node_settings.get(g));
    let perms = NodePermissions::from_node(node);
    let denied = |need: i64| {
        let level = perms.effective_level(who);
        ActionError {
            data: json!({ "args": { "need": need, "level": level, "via": who.via_chatbot.then_some("chatbot") } }),
            ..ActionError::new(403, "PERMISSION_DENIED", "Permission denied")
        }
    };
    // 디스코드 서버 주인은 길드 공통 설정에서 PC 주인과 같다 (사다리·금지와 상관없이, 직접 명령만)
    if r.guild_owner && !who.via_chatbot && who.user_id.is_some() && who.guild_owner_id == who.user_id {
        return Ok(());
    }
    let instance = r.instance.as_deref().unwrap_or("");
    // 전용 멤버 서버는 길드 레벨과 따로 논다: 명단에 디스코드를 이은 사람만 하고(금지 레벨은 빼고), 나머지는 레벨과 상관없이 거절한다
    let gate = match instance {
        "" => crate::controllers::Gate::Levels,
        id => server.supervisor.read().await.instance_store.get(id).map_or(crate::controllers::Gate::Levels, |i| {
            crate::controllers::gate_for(i.access, &i.controllers, who.user_id.as_deref(), who.via_chatbot)
        }),
    };
    // 금지된 사람은 전용 멤버여도 막는다
    perms.check_basic(who).map_err(|d| denied(d.need))?;
    // 이 길드에 열리지 않은 인스턴스
    if let (Some(i), Some(allowed)) = (&r.instance, allowed_instances(server, caller).await) {
        if !allowed.contains(i) {
            // 레벨 문제가 아니므로 PERMISSION_DENIED(레벨 안내)와 따로 둔다. relay 번역표의 NODE_NOT_ALLOWED
            return Err(ActionError {
                data: json!({ "args": { "instance": i } }),
                ..ActionError::new(403, "NODE_NOT_ALLOWED", "This server is not available in this Discord server")
            });
        }
    }
    match gate {
        crate::controllers::Gate::Allow => return Ok(()),
        crate::controllers::Gate::Deny => {
            let mut refused = denied(crate::chat::permissions::USER);
            refused.data["args"]["members_only"] = json!(true);
            return Err(refused);
        }
        crate::controllers::Gate::Levels => {}
    }
    let need = required_level(&perms, instance, &r.id, r.command.as_deref(), r.kind, &r.risk, r.discord_level);
    if !perms.meets(perms.effective_level(who), need) {
        return Err(denied(need));
    }
    // 예약 작업은 나중에 요청자 없이 돈다: 새로 넣거나 켜는 서버 명령은 요청자가 지금 그 명령을 쓸 수 있어야 한다
    if r.id == "instance.schedule.set" && !instance.is_empty() {
        for (cmd, risk) in scheduled_commands(server, instance, r.body.as_ref()).await {
            perms.check(who, instance, &cmd, &risk).map_err(|d| denied(d.need))?;
        }
    }
    Ok(())
}

/// 예약 저장에서 새로 넣거나 바꾼 켜진 작업이 돌릴 서버 명령과 그 risk (정식 이름. 모르는 명령은 저장이 거절한다)
async fn scheduled_commands(server: &IPCServer, instance: &str, body: Option<&Value>) -> Vec<(String, String)> {
    let Some(tasks) = body
        .and_then(|b| b.get("schedule"))
        .and_then(|s| serde_json::from_value::<Vec<crate::scheduler::ScheduledTask>>(s.clone()).ok())
    else {
        return Vec::new();
    };
    let sup = server.supervisor.read().await;
    let Some(current) = sup.instance_store.get(instance) else { return Vec::new() };
    let meta = sup.module_loader.get_module(&current.module_name).ok().map(|m| m.metadata);
    let mut out = Vec::new();
    for task in tasks.iter().filter(|t| t.enabled && !current.schedule.contains(t)) {
        use crate::scheduler::TaskAction;
        let found = match task.action {
            TaskAction::Start => Some(("start".to_string(), "caution")),
            TaskAction::Stop => Some(("stop".to_string(), "caution")),
            TaskAction::Restart => Some(("restart".to_string(), "caution")),
            // 공지·저장도 모듈의 게임 명령(`announce_command`·`[backup] save_command`)으로 돈다: 그 명령의 레벨을 본다
            TaskAction::Command | TaskAction::Announce | TaskAction::Save => meta
                .as_ref()
                .and_then(|m| crate::commands::find(m, &scheduled_command_name(m, task)?))
                .map(|f| (f.name.clone(), crate::commands::risk_of(f.risk.as_deref()))),
            _ => None,
        };
        out.extend(found.map(|(cmd, risk)| (cmd, risk.to_string())));
    }
    out
}

/// 예약 작업이 돌릴 모듈 게임 명령의 이름 (명령·공지·저장). 그 밖의 작업이나 모듈이 선언하지 않았으면 None
pub(crate) fn scheduled_command_name(meta: &crate::module_loader::ModuleMetadata, task: &crate::scheduler::ScheduledTask) -> Option<String> {
    use crate::scheduler::TaskAction;
    match task.action {
        TaskAction::Command => task.command.clone(),
        TaskAction::Announce => meta.announce_command.clone(),
        TaskAction::Save => meta.backup.as_ref().and_then(|b| b.save_command.clone()),
        _ => None,
    }
}

/// 내장 서버 액션에 대응하는 내장 명령 이름 (레벨 키 `<instance>/<명령>`)
fn builtin_command(action: &str) -> Option<&'static str> {
    match action {
        "server.start" => Some("start"),
        "server.stop" => Some("stop"),
        "server.restart" => Some("restart"),
        "server.status" => Some("status"),
        "server.players" => Some("players"),
        _ => None,
    }
}

/// 원격 MCP가 바꾸는 사용 모드·전용 멤버 명단·자동 강퇴 목록 (`LAUNCH_KEYS` 중). 디스코드·챗봇은 그대로 못 바꾼다
const MCP_ACCESS_KEYS: &[&str] = &["access", "controllers", "controllers_only", "kick_players"];

/// 원격 MCP가 웹 원격·짝 맺은 PC의 PC 전용 규칙(라우트·칸)을 받지 않는 액션
const MCP_UNLOCKED: &[&str] = &["update.check", "update.apply", "instance.properties.get", "instance.properties.set"];

/// 원격 결과에서 비밀값을 지우는가. 원격 MCP의 게임 설정 원문 읽기만 그대로 준다
pub(crate) fn strips_secrets(id: &str, caller: &Caller) -> bool {
    caller.remote.is_some() && !(id == "instance.properties.get" && caller.origin.via.as_deref() == Some(MCP_VIA))
}

/// 원격 MCP에서 온 요청의 `origin.via`. 디스코드 길드가 아니라 앱과 같은 고정 규칙으로 묻는다
pub const MCP_VIA: &str = "mcp";

/// 되묻기 단계(`all`·`caution`·`danger`·`none`)가 이 risk를 묻는가. 모르는 단계는 `danger`
pub fn level_asks(level: &str, risk: &str) -> bool {
    match level {
        "all" => true,
        "caution" => risk != "safe",
        "none" => false,
        _ => risk == "danger",
    }
}

/// 되묻기는 두 길뿐이다.
/// - 디스코드(릴레이): 요청자만 누르는 버튼. 직접 요청은 길드 디스코드 설정 `confirmLevel`, 말하는 사바쨩은 챗봇 설정
///   `confirmLevel`을 따른다. 말하는 사바쨩이 고른 관리 액션은 단계와 상관없이 늘 묻는다
/// - 앱·웹·CLI·원격 MCP(`origin.via = "mcp"`): 그 화면의 확인. 길드와 상관없이 위험과 서버 정지·재시작을 묻는다
pub async fn needs_confirm(server: &IPCServer, action: &str, instance: Option<&str>, kind: Kind, risk: &str, caller: &Caller) -> bool {
    let fixed = || risk == "danger" || matches!(action, "server.stop" | "server.restart");
    let guild_risk = match (&caller.remote, caller.origin.via.as_deref()) {
        (Some(who), via) if via != Some(MCP_VIA) => Some(who),
        _ => None,
    };
    let Some(who) = guild_risk else {
        // 원격 MCP의 예약은 나중에 묻지 않고 돌므로(디스코드의 예약 제한을 받지 않는다) 저장할 때 늘 묻는다
        if action == "instance.schedule.set" && caller.origin.via.as_deref() == Some(MCP_VIA) {
            return true;
        }
        // 안전한 조회는 이 규칙 밖이다
        return !(kind == Kind::Query && risk == "safe") && fixed();
    };
    let guild = who.guild_id.as_deref().unwrap_or("");
    let node = server.config_store.get_bot_config().await.node_settings.get(guild).cloned();
    let settings = crate::service::discord::GuildSettings::from_node(node.as_ref()).unwrap_or_default();
    // 길드가 이 명령의 위험 단계를 바꿨으면 그 단계로 묻는다
    let key = instance.map_or_else(|| action.to_string(), |i| format!("{i}/{action}"));
    let risk = settings.command_risks.get(&key).map_or(risk, String::as_str);
    if kind == Kind::Query && risk == "safe" {
        return false;
    }
    if caller.surface == Chatbot || who.via_chatbot {
        let cfg = server.config_store.get_chatbot().effective(guild);
        let level = cfg.get("confirmLevel").and_then(Value::as_str).unwrap_or("all");
        // 정지·재시작은 저장하지 못하는 서버도 바로 끝내므로 챗봇은 "묻지 않음"이 아니면 늘 묻는다
        return kind == Kind::Admin || (fixed() && level != "none") || level_asks(level, risk);
    }
    level_asks(&settings.confirm_level, risk)
}

/// 계획 하나: 액션 하나, 여러 단계, 또는 채팅 처리기가 해석한 문장 명령
enum PlanBody {
    One(Box<Resolved>),
    Steps(Vec<steps::Step>),
    Text(Box<TextPlan>),
}

/// 문장 명령의 계획 (`plan_text`): 원문과 해석한 명령
struct TextPlan {
    text: String,
    target: crate::chat::Target,
}

struct StoredPlan {
    body: PlanBody,
    owner: String,
    via_chatbot: bool,
    /// 확인을 거쳐야 하는 계획 (`needsConfirm`)
    needs_confirm: bool,
    created: Instant,
}

impl StoredPlan {
    fn new(body: PlanBody, caller: &Caller, needs_confirm: bool) -> Self {
        Self { body, owner: caller.owner_key(), via_chatbot: caller.remote.as_ref().is_some_and(|w| w.via_chatbot), needs_confirm, created: Instant::now() }
    }
}

fn store_plan(plan_id: String, plan: StoredPlan) {
    let mut store = plans().lock().unwrap_or_else(|e| e.into_inner());
    store.retain(|_, p| p.created.elapsed() < PLAN_TTL);
    // 확인을 기다리는 계획은 많아야 이만큼. 넘으면 가장 오래된 것부터 버린다
    while store.len() >= MAX_PLANS {
        let Some(oldest) = store.iter().min_by_key(|(_, p)| p.created).map(|(k, _)| k.clone()) else { break };
        store.remove(&oldest);
    }
    store.insert(plan_id, plan);
}

fn expires_at() -> String {
    saba_chan_updater_lib::timestamp::utc_rfc3339(jiff::Timestamp::now() + PLAN_TTL)
}

const PLAN_TTL: Duration = Duration::from_secs(600);
const MAX_PLANS: usize = 500;

fn plans() -> &'static Mutex<HashMap<String, StoredPlan>> {
    static PLANS: std::sync::OnceLock<Mutex<HashMap<String, StoredPlan>>> = std::sync::OnceLock::new();
    PLANS.get_or_init(Default::default)
}

fn new_plan_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `POST /api/actions/:id/plan`: 검증과 요약만
pub async fn plan(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller) -> Result<Value, ActionError> {
    plan_one(server, id, instance, input, caller, false).await
}

/// `confirmed`: 요청자가 확인 버튼을 눌러 다시 보낸 요청이라 묻지 않는다 (문장 명령)
async fn plan_one(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller, confirmed: bool) -> Result<Value, ActionError> {
    let r = resolve(server, id, instance, input, caller).await?;
    authorize(server, &r, caller).await?;
    refuse_restore_while_running(server, &r).await?;
    refuse_unread_schedule(server, &r, caller).await?;
    let summary = summarize(server, &r, &caller.locale).await;
    let plan_id = new_plan_id();
    let confirm = !confirmed && needs_confirm(server, &r.id, r.instance.as_deref(), r.kind, &r.risk, caller).await;
    let mut view = json!({
        "success": true,
        "planId": plan_id,
        "actionId": r.id,
        "instance": r.instance,
        "summary": summary,
        "risk": r.risk,
        "needsConfirm": confirm,
        "expiresAt": expires_at(),
    });
    // 원격 화면은 요약 줄 대신 이 글을 보인다 (`Text`, 문장은 릴레이가 만든다). 글이 없는 액션은 요약 줄 그대로
    if caller.remote.is_some() {
        if let Some(text) = plan_text_of(server, &r).await {
            view["text"] = text.to_json();
        }
    }
    store_plan(plan_id, StoredPlan::new(PlanBody::One(Box::new(r)), caller, confirm));
    Ok(view)
}

/// 문장 명령의 계획 (릴레이 `plan {text}`): 해석·권한·위험 명령 판정은 채팅 처리기가 한다 (문장 명령과 같은 규칙).
/// 실행할 것이 있으면 그 명령의 액션 id·서버와 planId를, 없으면(도움말·목록·모르는 명령·거절) 답만 돌려준다.
/// 확인은 액션 계획과 같은 규칙(`needs_confirm`)이다. danger는 서버 이름으로 불러야 한다 (채팅 처리기)
pub async fn plan_text(server: &IPCServer, text: &str, caller: &Caller) -> Result<Value, ActionError> {
    let req = chat_request(text, caller);
    let (settings, cat) = chat_settings(server, caller).await;
    let target = match crate::chat::interpret(server, &settings, &cat, &req).await {
        crate::chat::Interpreted::Run(target) => target,
        crate::chat::Interpreted::Reply(reply) => {
            // 모듈 명령이 아닌 낱말: 그 서버의 인스턴스 액션 이름이면 그 액션의 계획 (슬래시 서버 루트와 같은 명령)
            if let Some((id, instance)) = named_action(&reply, caller.surface) {
                return plan_one(server, id, Some(&instance), &json!({}), caller, confirmed_by_requester(caller)).await;
            }
            let reply = slash_only(&reply, &cat).unwrap_or(reply);
            return Ok(chat_json(reply, true, caller));
        }
    };
    let plan_id = new_plan_id();
    // 요청자가 확인 버튼을 눌러 다시 보낸 문장은 묻지 않는다
    let confirmed = confirmed_by_requester(caller);
    let confirm = !confirmed && {
        let id = target.action_id();
        let kind = ACTIONS.iter().find(|d| d.id == id).map_or(Kind::Command, |d| d.kind);
        needs_confirm(server, &id, Some(target.instance()), kind, target.risk(), caller).await
    };
    let view = json!({
        "success": true,
        "planId": plan_id,
        "actionId": target.action_id(),
        "instance": target.instance(),
        "summary": [],
        "risk": target.risk(),
        "needsConfirm": confirm,
        "expiresAt": expires_at(),
    });
    store_plan(plan_id, StoredPlan::new(PlanBody::Text(Box::new(TextPlan { text: text.to_string(), target: *target })), caller, confirm));
    Ok(view)
}

/// 확인을 묻기 전의 권한 검사 (릴레이 `check`): 계획과 같은 해석·권한 판정을 지나되 계획을 남기지 않는다.
/// 통과하면 `{success, actionId, instance, risk}`. 확인 버튼을 만들기 전에 불러, 권한이 없는 요청자에게 확인부터 묻지 않는다
pub async fn check(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller) -> Result<Value, ActionError> {
    let r = resolve(server, id, instance, input, caller).await?;
    authorize(server, &r, caller).await?;
    Ok(json!({ "success": true, "actionId": r.id, "instance": r.instance, "risk": r.risk }))
}

/// 문장 명령의 권한 검사 (`check {text}`): `plan_text`와 같은 해석. 실행할 것이 없거나 거절이면 계획과 같은 답
pub async fn check_text(server: &IPCServer, text: &str, caller: &Caller) -> Result<Value, ActionError> {
    let req = chat_request(text, caller);
    let (settings, cat) = chat_settings(server, caller).await;
    match crate::chat::interpret(server, &settings, &cat, &req).await {
        crate::chat::Interpreted::Run(target) => Ok(json!({ "success": true, "actionId": target.action_id(), "instance": target.instance(), "risk": target.risk() })),
        crate::chat::Interpreted::Reply(reply) => match named_action(&reply, caller.surface) {
            Some((id, instance)) => check(server, id, Some(&instance), &json!({}), caller).await,
            None => Ok(chat_json(slash_only(&reply, &cat).unwrap_or(reply), true, caller)),
        },
    }
}

fn confirmed_by_requester(caller: &Caller) -> bool {
    caller.remote.as_ref().is_some_and(|w| w.confirmed_by_requester())
}

/// 채팅 처리기가 모르는 명령이라고 한 문장(`UNKNOWN_COMMAND`, 서버는 찾음)의 명령 낱말이 인스턴스 액션 이름이면 그 액션과 서버.
/// 이 표면에 내보낸 것, 입력이 필요 없는 것, 위험이 아닌 것만 고른다 (입력이 필요하거나 위험한 액션은 슬래시 서버 루트에서 고른다)
fn named_action(reply: &crate::chat::Reply, surface: Surface) -> Option<(&'static str, String)> {
    let pick = |d: &Def| d.instance && d.risk != "danger" && !d.secret && d.surfaces.contains(&surface) && d.fields.iter().all(|f| !f.required);
    action_by_word(reply, pick).map(|(d, instance)| (d.id, instance))
}

/// 모르는 명령 낱말이 비밀 액션(부른 사람에게만 답하는 것, 서버 주소)의 이름이면 슬래시 명령으로 다시 부르라는 안내.
/// 문장 명령의 답은 채널 모두가 보므로 비밀 액션은 문장으로 실행하지 않는다
fn slash_only(reply: &crate::chat::Reply, cat: &crate::chat::i18n::Catalog) -> Option<crate::chat::Reply> {
    let (d, _) = action_by_word(reply, |d| d.instance && d.secret && d.surfaces.contains(&Discord))?;
    let command = ["name", "title"].iter().find_map(|k| translated(cat, &format!("actions.{}.{}", d.id, k))).unwrap_or_else(|| d.id.to_string());
    let name = reply.args.get("name").and_then(Value::as_str).unwrap_or_default();
    Some(crate::chat::Text::key("errors.slash_only").var("command", command).var("name", name).into())
}

/// 채팅 처리기가 모르는 명령이라고 한 문장(서버는 찾음)의 명령 낱말이 이름인 인스턴스 액션과 그 서버. `pick`에 맞는 것만 고른다.
/// 이름은 언어마다 짧은 이름·제목(띄어쓰기 무시)과 액션 id·그 끝 낱말이다. 남는 낱말이 있으면 고르지 않는다
fn action_by_word(reply: &crate::chat::Reply, pick: impl Fn(&Def) -> bool) -> Option<(&'static Def, String)> {
    if reply.code != Some("UNKNOWN_COMMAND") {
        return None;
    }
    let instance = reply.args.get("instance")?.as_str()?;
    let command = reply.args.get("command")?.as_str()?;
    let extra = reply.args.get("extra").and_then(Value::as_str).unwrap_or_default();
    let fold = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    let want = fold(&format!("{command} {extra}"));
    let cats: Vec<_> = crate::chat::i18n::languages().into_iter().map(catalog).collect();
    let names = |d: &Def| {
        let tail = d.id.rsplit('.').next().unwrap_or(d.id);
        let texts = cats.iter().flat_map(|c| ["name", "title"].map(|k| translated(c, &format!("actions.{}.{}", d.id, k)))).flatten();
        [d.id.to_string(), tail.to_string()].into_iter().chain(texts).collect::<Vec<_>>()
    };
    ACTIONS.iter().filter(|d| pick(d)).find(|d| names(d).iter().any(|n| fold(n) == want)).map(|d| (d, instance.to_string()))
}

/// 문장 계획 실행: 답은 문장 명령과 같다 (`text`). 시작했는데 이미 켜져 있었으면 `already_running`.
/// 실행할 때 문장을 다시 해석한다: 계획 뒤에 바뀐 권한·서버 상태로 판정하고 답한다
async fn run_text(server: &IPCServer, plan: TextPlan, caller: &Caller) -> Result<Value, ActionError> {
    let req = chat_request(&plan.text, caller);
    let (settings, cat) = chat_settings(server, caller).await;
    let target = match crate::chat::interpret(server, &settings, &cat, &req).await {
        crate::chat::Interpreted::Run(target) if target.action_id() == plan.target.action_id() && target.instance() == plan.target.instance() => target,
        // 같은 문장이 다른 명령·서버를 가리키게 됐다 (서버 이름이 바뀌었거나 지워짐): 계획을 다시 만들게 한다
        crate::chat::Interpreted::Run(_) => return Err(ActionError::new(404, "plan_expired", "The plan no longer matches; plan again")),
        crate::chat::Interpreted::Reply(reply) => return Ok(chat_json(reply, true, caller)),
    };
    let done = crate::chat::execute(server, &settings, &cat, &req, &target).await;
    let mut out = chat_json(done.reply, done.ok, caller);
    out["actionId"] = json!(target.action_id());
    out["instance"] = json!(target.instance());
    if done.already_running {
        out["already_running"] = json!(true);
    }
    Ok(out)
}

fn chat_request(text: &str, caller: &Caller) -> crate::chat::ChatRequest {
    let who = caller.remote.as_ref();
    crate::chat::ChatRequest {
        text: text.to_string(),
        guild_id: who.and_then(|w| w.guild_id.clone()),
        user_id: who.and_then(|w| w.user_id.clone()),
        remote: caller.remote.clone(),
    }
}

async fn chat_settings(server: &IPCServer, caller: &Caller) -> (crate::chat::ChatSettings, crate::chat::i18n::Catalog) {
    let bot = server.config_store.get_bot_config().await;
    (crate::chat::ChatSettings::from(&bot), catalog(&caller.locale))
}

/// 채팅 답의 모양: `{success, text}`(`text`는 릴레이가 문장으로 만드는 `Text`), 알아보지 못한 입력·거절이면 `code`·`args`도.
/// 챗봇에는 IP·비밀처럼 보이는 값을 가린다
fn chat_json(reply: crate::chat::Reply, ok: bool, caller: &Caller) -> Value {
    let mut out = json!({ "success": ok && reply.code.is_none(), "text": reply.text.to_json() });
    if let Some(code) = reply.code {
        out["code"] = json!(code);
        out["args"] = reply.args;
    }
    if caller.surface == Chatbot || caller.remote.as_ref().is_some_and(|w| w.via_chatbot) {
        mask_console(&mut out);
    }
    out
}

/// 켜진 서버의 복원은 계획부터 거절한다 (먼저 끄는 단계가 앞에 있는 여러 단계 계획은 실행 때 라우트가 본다)
async fn refuse_restore_while_running(server: &IPCServer, r: &Resolved) -> Result<(), ActionError> {
    match (r.id.as_str(), &r.instance) {
        ("backup.restore", Some(i)) if crate::service::backup::is_running(server, i).await => {
            Err(ActionError::new(409, "server_running", "Stop the server before restoring a backup"))
        }
        _ => Ok(()),
    }
}

/// 예약 바꾸기는 목록을 통째로 보낸다: 읽은 판(`revision`)이 지금과 다르면 계획부터 거절한다 (저장 때 한 번 더 본다).
/// 말하는 사바쨩은 읽은 판 없이 바꾸지 못한다 (읽지 않고 보내면 기존 예약이 지워진다)
async fn refuse_unread_schedule(server: &IPCServer, r: &Resolved, caller: &Caller) -> Result<(), ActionError> {
    let ("instance.schedule.set", Some(i)) = (r.id.as_str(), &r.instance) else { return Ok(()) };
    let sup = server.supervisor.read().await;
    let Some(instance) = sup.instance_store.get(i) else { return Ok(()) };
    match r.input.get("revision").and_then(Value::as_str) {
        Some(read) if read != crate::scheduler::schedule_revision(instance) => {
            Err(ActionError::new(409, "schedule_changed", "The schedule was changed elsewhere; read it again"))
        }
        None if caller.surface == Chatbot || caller.remote.as_ref().is_some_and(|w| w.via_chatbot) => {
            Err(bad_input("revision", "read the schedule first (instance.schedule.get) and send its revision"))
        }
        _ => Ok(()),
    }
}

/// 계획의 원격용 확인 글. 예약 바꾸기는 달라지는 작업만 적는다
async fn plan_text_of(server: &IPCServer, r: &Resolved) -> Option<crate::chat::Text> {
    let ("instance.schedule.set", Some(i)) = (r.id.as_str(), &r.instance) else { return None };
    let after: Vec<crate::scheduler::ScheduledTask> = serde_json::from_value(r.input.get("schedule")?.clone()).ok()?;
    let sup = server.supervisor.read().await;
    let instance = sup.instance_store.get(i)?;
    let keep = instance.backup_keep.unwrap_or(crate::service::backup::DEFAULT_KEEP as u32);
    let keep_after = r.input.get("backup_keep").and_then(Value::as_u64).map_or(keep, |k| k as u32);
    Some(summary::schedule_changes(&instance.schedule, &after, (keep, keep_after)))
}

/// 원격 설정 변경의 바꾸기 전 값 (`input`의 키마다). 인스턴스 칸에 없으면 모듈 설정에서, 그것도 없으면 Null
async fn current_values(server: &IPCServer, instance: &str, keys: impl Iterator<Item = &String>) -> Map<String, Value> {
    let sup = server.supervisor.read().await;
    let Some(inst) = sup.instance_store.get(instance) else { return Map::new() };
    let whole = serde_json::to_value(inst).unwrap_or_default();
    keys.map(|k| {
        let v = whole.get(k).filter(|v| !v.is_null()).or_else(|| inst.module_settings.get(k)).cloned().unwrap_or(Value::Null);
        (k.clone(), v)
    })
    .collect()
}

/// 계획 요약에 싣는 값: 비밀값 키는 어느 깊이에서든 `***`로 (있었는지만 보인다)
fn masked(key: &str, v: &Value, password_fields: &[String]) -> Value {
    if is_secret_key(key, password_fields) {
        return if v.is_null() { Value::Null } else { json!("***") };
    }
    match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), masked(k, x, password_fields))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(|x| masked("", x, password_fields)).collect()),
        other => other.clone(),
    }
}

/// 묶음 값의 이전 값은 바꾸는 칸만 남긴다
fn project(before: &Value, input: &Value) -> Value {
    match (before, input) {
        (Value::Object(b), Value::Object(i)) => Value::Object(i.iter().map(|(k, x)| (k.clone(), b.get(k).map_or(Value::Null, |y| project(y, x)))).collect()),
        _ => before.clone(),
    }
}

/// 무엇을 바꾸는지 사람이 읽을 요약 `[{labelKey, label, value}]`
async fn summarize(server: &IPCServer, r: &Resolved, locale: &str) -> Vec<Value> {
    let cat = catalog(locale);
    let item = |key: &str, value: Value| {
        let label_key = format!("actions.field.{}", key);
        json!({ "labelKey": label_key, "label": translated(&cat, &label_key).unwrap_or_else(|| key.to_string()), "value": value })
    };
    let mut out = vec![item("action", json!(translated(&cat, &format!("actions.{}.title", r.id)).unwrap_or_else(|| r.id.clone())))];
    if let Some(i) = &r.instance {
        let name = server.supervisor.read().await.instance_store.get(i).map(|x| x.name.clone()).unwrap_or_else(|| i.clone());
        out.push(item("instance", json!(name)));
    }
    // 서버 설정은 바꾸기 전 값을 함께 (`before`)
    let before = match (r.id.as_str(), &r.instance) {
        ("instance.settings.set", Some(i)) => Some(current_values(server, i, r.input.keys()).await),
        _ => None,
    };
    let secret = all_password_fields(server).await;
    for (k, v) in &r.input {
        let mut row = item(k, masked(k, v, &secret));
        if let Some(b) = &before {
            row["before"] = masked(k, &project(b.get(k).unwrap_or(&Value::Null), v), &secret);
        }
        out.push(row);
    }

    match r.id.as_str() {
        // 덮어쓸 대상: 복원할 백업의 시각
        "backup.restore" => {
            if let Some(i) = &r.instance {
                let resp = call(server, "GET", &format!("/api/instance/{}/backups", seg(i)), None).await;
                let name = r.input.get("name").and_then(Value::as_str).unwrap_or_default();
                let found = resp.body.get("backups").and_then(Value::as_array).into_iter().flatten().find(|b| b.get("name").and_then(Value::as_str) == Some(name)).cloned();
                out.push(item("backup", found.unwrap_or(Value::Null)));
                out.push(item("overwrites", json!(translated(&cat, "actions.field.overwrites_instance").unwrap_or_else(|| "server files".into()))));
            }
        }
        // 받을 모듈의 출처·신뢰와 지금 판
        "module.install" => {
            let module = r.input.get("module").and_then(Value::as_str).unwrap_or_default();
            let manifest = call(server, "GET", "/api/modules/manifest", None).await;
            let entry = manifest.body.pointer("/manifest/modules").and_then(|m| m.get(module)).cloned();
            out.push(item("source", json!(translated(&cat, "actions.field.official_catalog").unwrap_or_else(|| "official catalog".into()))));
            out.push(item("trust", json!("verified")));
            out.push(item("version", entry.as_ref().and_then(|e| e.get("version")).cloned().unwrap_or(Value::Null)));
            let installed = server.supervisor.read().await.module_loader.get_module(module).ok().map(|m| m.metadata.version.clone());
            out.push(item("installed", json!(installed)));
        }
        _ => {}
    }
    out
}

/// `POST /api/actions/:id/run`: 입력으로 바로, 또는 planId로 (여러 단계 계획은 id `plan` 또는 빈 값)
pub async fn run(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, plan_id: Option<&str>, caller: &Caller) -> Result<Value, ActionError> {
    let (r, caller) = match plan_id {
        Some(pid) => {
            // 여러 단계 실행이 돌고 있으면 계획을 쓰기 전에 409. 자리는 실행이 끝날 때까지 쥔다 (한 액션·되돌리기 계획은 막지 않는다)
            let lane = if is_steps_plan(pid) { Some(steps::Lane::take(caller)?) } else { None };
            let stored = take_plan(pid, id, caller)?;
            // 계획을 만든 경로의 상한을 쓴다 (챗봇이 만든 계획은 사람이 확인해도 챗봇 상한)
            let mut caller = caller.clone();
            if let Some(who) = caller.remote.as_mut() {
                who.via_chatbot |= stored.via_chatbot;
            }
            if stored.via_chatbot {
                caller.surface = Chatbot;
                caller.origin.via = Some("chatbot".to_string());
            }
            match stored.body {
                PlanBody::Steps(steps) => {
                    // 누른 사람으로 지금 있는 단계를 다시 판정한다 (새 서버를 쓰는 단계는 그 차례에)
                    for step in &steps {
                        if let steps::Step::Ready(r) = step {
                            authorize(server, r, &caller).await?;
                        }
                    }
                    if steps.iter().any(steps::Step::is_admin) {
                        admit(server, &caller).await?;
                    }
                    return steps::run_steps(server, steps, caller, lane).await;
                }
                PlanBody::One(r) => {
                    authorize(server, &r, &caller).await?;
                    (*r, caller)
                }
                PlanBody::Text(plan) => return run_text(server, *plan, &caller).await,
            }
        }
        None => {
            let r = resolve(server, id, instance, input, caller).await?;
            authorize(server, &r, caller).await?;
            // 확인이 필요한 액션은 계획 없이 실행하지 않는다 (디스코드는 버튼, 앱·CLI는 확인 창을 거친다)
            if needs_confirm(server, &r.id, r.instance.as_deref(), r.kind, &r.risk, caller).await {
                return Err(ActionError::new(409, "confirm_required", "This action needs a plan and a confirmation"));
            }
            (r, caller.clone())
        }
    };
    if r.kind == Kind::Admin {
        admit(server, &caller).await?;
    }
    Ok(execute(server, &r, &caller).await)
}

fn is_steps_plan(pid: &str) -> bool {
    plans().lock().unwrap_or_else(|e| e.into_inner()).get(pid).is_some_and(|p| matches!(p.body, PlanBody::Steps(_)))
}

/// planId를 꺼낸다 (1회용). 다른 요청자·다른 액션이면 `plan_not_yours`
fn take_plan(pid: &str, id: &str, caller: &Caller) -> Result<StoredPlan, ActionError> {
    let mut store = plans().lock().unwrap_or_else(|e| e.into_inner());
    store.retain(|_, p| p.created.elapsed() < PLAN_TTL);
    let Some(p) = store.get(pid) else { return Err(ActionError::new(404, "plan_expired", "The plan expired or does not exist")) };
    let same_action = match &p.body {
        PlanBody::One(r) => id.is_empty() || r.id == id,
        PlanBody::Steps(_) => id.is_empty() || id == steps::PLAN_ID,
        PlanBody::Text(t) => id.is_empty() || t.target.action_id() == id,
    };
    if p.owner != caller.owner_key() || !same_action {
        return Err(ActionError::new(403, "plan_not_yours", "This plan belongs to another request"));
    }
    // 디스코드에서 만든 확인 계획은 요청자 본인이 확인 버튼을 눌렀을 때만 (릴레이 `confirmedBy`). 계획은 버튼을 위해 남긴다
    if p.needs_confirm && p.owner.starts_with("relay|") && !caller.remote.as_ref().is_some_and(|w| w.confirmed_by_requester()) {
        return Err(ActionError::new(409, "confirm_required", "This plan needs the requester's confirmation"));
    }
    Ok(store.remove(pid).expect("checked"))
}

/// 원격 관리 실행 횟수 (길드당 최근 한 시간). 여러 단계 계획은 한 번으로 센다
const DEFAULT_ADMIN_RUNS_PER_HOUR: usize = 10;

fn admin_runs() -> &'static Mutex<HashMap<String, std::collections::VecDeque<Instant>>> {
    static RUNS: std::sync::OnceLock<Mutex<HashMap<String, std::collections::VecDeque<Instant>>>> = std::sync::OnceLock::new();
    RUNS.get_or_init(Default::default)
}

async fn admit(server: &IPCServer, caller: &Caller) -> Result<(), ActionError> {
    let Some(guild) = caller.remote.as_ref().and_then(|w| w.guild_id.clone()) else { return Ok(()) };
    let limit = {
        let bot = server.config_store.get_bot_config().await;
        bot.node_settings.get(&guild).and_then(|n| n.get("adminRunsPerHour")).and_then(Value::as_u64).filter(|n| *n > 0).map(|n| n as usize).unwrap_or(DEFAULT_ADMIN_RUNS_PER_HOUR)
    };
    let hour = Duration::from_secs(3600);
    let mut runs = admin_runs().lock().unwrap_or_else(|e| e.into_inner());
    let recent = runs.entry(guild).or_default();
    while recent.front().is_some_and(|t| t.elapsed() >= hour) {
        recent.pop_front();
    }
    if recent.len() >= limit {
        let wait = recent.front().map(|t| hour.saturating_sub(t.elapsed()).as_secs()).unwrap_or(0);
        return Err(ActionError {
            data: json!({ "args": { "perHour": limit, "retryInSecs": wait } }),
            ..ActionError::new(429, "rate_limited", "Too many changes from this Discord server in the last hour")
        });
    }
    recent.push_back(Instant::now());
    Ok(())
}

async fn localize_port_labels(server: &IPCServer, instance: &str, result: &mut Value, lang: &str) {
    let locale = {
        let sup = server.supervisor.read().await;
        let module = sup.instance_store.get(instance).and_then(|i| sup.module_loader.get_module(&i.module_name).ok());
        module.map(|m| module_locale(&m, lang)).unwrap_or_default()
    };
    for p in result.get_mut("ports").and_then(Value::as_array_mut).into_iter().flatten() {
        let field = p.get("field").and_then(Value::as_str).unwrap_or_default().to_string();
        if let Some(label) = locale.pointer(&format!("/settings/{}/label", field)).and_then(Value::as_str) {
            p["label"] = json!(label);
        }
    }
}

/// PC 주인이 디스코드에 주소를 알려 주지 않게 했으면(`shareAddress:false`) 디스코드에는 주소·포트를 빼고 `hidden`만 준다
fn hide_address(surface: Surface, result: &mut Value) {
    if surface == Discord && result.get("shareAddress").and_then(Value::as_bool) == Some(false) {
        *result = json!({ "instanceId": result.get("instanceId").cloned().unwrap_or(Value::Null), "hidden": true });
    }
}

/// 결과를 챗봇에 IP·비밀처럼 보이는 값을 가려 보내는 액션: 콘솔, 모듈 조회(접속자 목록 등), 모듈 명령의 답
fn chatbot_masked(id: &str) -> bool {
    matches!(id, "server.console.tail" | "server.players" | "server.logs.read" | "server.logs.export") || id.starts_with(QUERY_PREFIX) || id.starts_with(COMMAND_PREFIX)
}

/// 푼 액션 하나를 실행한다: 밑 라우트 응답을 `{success, actionId, status, result}`로.
/// 원격 서버 설정 변경이 성공하면 바꾸기 전 값으로 되돌리는 계획을 함께 만든다 (`undoPlanId`)
async fn execute(server: &IPCServer, r: &Resolved, caller: &Caller) -> Value {
    let previous = match (r.id.as_str(), &r.instance, &caller.remote) {
        ("instance.settings.set", Some(i), Some(_)) => Some((i.clone(), current_values(server, i, r.input.keys()).await)),
        _ => None,
    };
    let resp = crate::audit::with_origin(caller.origin.clone(), call_as(server, r.method, &r.uri, r.body.clone(), Some(caller.origin.clone()))).await;
    let mut result = resp.body;
    if chatbot_masked(&r.id) && caller.surface == Chatbot {
        mask_console(&mut result);
    }
    if caller.remote.is_some() {
        if strips_secrets(&r.id, caller) {
            strip_secrets(&mut result, &all_password_fields(server).await);
        }
        strip_local_details(&mut result);
        if let Some(allowed) = allowed_instances(server, caller).await {
            retain_allowed(&mut result, &allowed);
        }
    }
    // 서버가 거절한 명령(`rejected`, 모듈의 실패 모양)도 실패다: 문장 명령(`chat`)과 같다
    let rejected = result.get("rejected").map(|r| r.get("reason").and_then(Value::as_str).map(str::to_string));
    let ok = resp.status.is_success()
        && rejected.is_none()
        && result.get("success").and_then(Value::as_bool) != Some(false)
        && result.get("ok").and_then(Value::as_bool) != Some(false);
    // 관리 액션은 밑 라우트가 감사에 남기지 않으므로 액션 id로 한 줄 남긴다 (시작·명령·복원은 라우트가 남긴다)
    if r.kind == Kind::Admin && !ROUTE_AUDITED.contains(&r.id.as_str()) {
        let code = if ok { None } else { crate::audit::failure_code(&result) };
        record_admin(server, r, caller, ok, resp.status.as_u16(), code.as_deref()).await;
    }
    // 원격에서 만든 서버는 그 길드의 허용 목록에 더한다 (목록을 정해 둔 길드만)
    if let (true, "instance.create", Some(new_id)) = (ok, r.id.as_str(), result.get("id").and_then(Value::as_str)) {
        steps::allow_in_guild(server, caller, new_id).await;
    }
    // 서버 주소의 포트 이름은 요청 언어의 모듈 문구로 (모듈 locales `settings.<칸>.label`, 없으면 module.toml)
    if let (true, "server.address", Some(instance)) = (ok, r.id.as_str(), &r.instance) {
        localize_port_labels(server, instance, &mut result, &caller.locale).await;
        hide_address(caller.surface, &mut result);
    }
    // 예약의 실행 이력은 길다: 말하는 사바쨩에는 일정과 판이 잘리지 않게 뺀다
    if r.id == "instance.schedule.get" && caller.surface == Chatbot {
        if let Some(map) = result.as_object_mut() {
            map.remove("history");
        }
    }
    // 백업 목록 항목에 사람이 읽을 이름을 붙인다 (복원 칸에서 고를 때 보인다)
    if ok && r.id == "backup.list" {
        summary::label_backups(&mut result, &catalog(&caller.locale));
    }
    let mut out = json!({ "success": ok, "actionId": r.id, "status": resp.status.as_u16(), "result": result });
    // 원격 화면은 JSON을 그리지 않으므로 요청 언어의 요약을 함께 준다. 실패면 짧은 이유 (`reason`)
    if let (true, Some(_)) = (ok, &caller.remote) {
        if let Some(text) = summary::text(&r.id, &out["result"], &catalog(&caller.locale)) {
            out["text"] = text.to_json();
        }
    }
    if let (false, Some(_)) = (ok, &caller.remote) {
        // 서버가 낸 까닭은 사람에게만 그대로 보인다. AI 에이전트에는 고정 문구를 준다 (원문은 `result.rejected`에 자료로 남는다)
        let agent = caller.origin.via.as_deref() == Some(MCP_VIA);
        let reason = match &rejected {
            Some(Some(reason)) if !agent => crate::chat::Text::from(reason.as_str()),
            Some(_) => crate::chat::reason("rejected", &out["result"]),
            None => crate::chat::reason(&crate::commands::error_code(resp.status.as_u16(), &out["result"]), &out["result"]),
        };
        out["reason"] = reason.to_json();
    }
    if let (true, Some((instance, before))) = (ok, previous) {
        if let Some(undo) = undo_plan(server, &instance, before, caller).await {
            out["undoPlanId"] = json!(undo);
            out["undoExpiresAt"] = json!(expires_at());
        }
    }
    out
}

/// 바꾸기 전 값으로 되돌리는 계획 (같은 요청자, 같은 경로 상한). 전에 값이 없던 키는 되돌릴 수 없어 뺀다
async fn undo_plan(server: &IPCServer, instance: &str, before: Map<String, Value>, caller: &Caller) -> Option<String> {
    let input: Map<String, Value> = before.into_iter().filter(|(_, v)| !v.is_null()).collect();
    if input.is_empty() {
        return None;
    }
    let r = resolve(server, "instance.settings.set", Some(instance), &Value::Object(input), caller).await.ok()?;
    let plan_id = new_plan_id();
    let confirm = needs_confirm(server, &r.id, r.instance.as_deref(), r.kind, &r.risk, caller).await;
    store_plan(plan_id.clone(), StoredPlan::new(PlanBody::One(Box::new(r)), caller, confirm));
    Some(plan_id)
}

/// 밑 라우트가 스스로 감사에 남기는 관리 액션 (`backup.restore` → `restore`)
const ROUTE_AUDITED: [&str; 1] = ["backup.restore"];

/// 관리 액션 감사 한 줄: `action`은 액션 id, 입력은 비밀을 가려 남긴다
async fn record_admin(server: &IPCServer, r: &Resolved, caller: &Caller, ok: bool, status: u16, code: Option<&str>) {
    let (name, args) = {
        let sup = server.supervisor.read().await;
        let instance = r.instance.as_deref().and_then(|i| sup.instance_store.get(i));
        let module_name = instance.map(|i| i.module_name.clone()).or_else(|| r.input.get("module_name").and_then(Value::as_str).map(str::to_string));
        let module = module_name.and_then(|m| sup.module_loader.get_module(&m).ok()).map(|m| m.metadata);
        let input = Value::Object(r.input.clone());
        let (_, args) = crate::audit::redact(module.as_deref(), instance, None, Some(&input));
        (instance.map(|i| i.name.clone()), args)
    };
    let event = crate::audit::Event {
        action: &r.id,
        instance_id: r.instance.as_deref().unwrap_or(""),
        instance: name.as_deref(),
        command: None,
        args: args.as_ref(),
        daemon: None,
        ok,
        status,
        code,
        outcome: None,
    };
    crate::audit::log().record(&caller.origin, &event);
}

/// 읽기 전용 조회 (릴레이 `query`): `kind=query`인 액션만 계획 없이
pub async fn query(server: &IPCServer, id: &str, instance: Option<&str>, input: &Value, caller: &Caller) -> Result<Value, ActionError> {
    let is_query = if id.starts_with(QUERY_PREFIX) {
        true
    } else if id.starts_with(COMMAND_PREFIX) {
        false
    } else {
        find(id).is_some_and(|d| d.kind == Kind::Query)
    };
    if !is_query {
        return Err(ActionError::new(400, "not_a_query", format!("'{}' is not a read-only action", id)));
    }
    run(server, id, instance, input, None, caller).await
}

/// 챗봇에 보내는 콘솔에서 IP 주소(IPv4·IPv6)와 비밀처럼 보이는 값을 가린다
/// (`password=…`·`token: …`의 값, 글자와 숫자가 섞인 32자 이상 문자열)
pub(crate) fn mask_console(result: &mut Value) {
    mask_console_with_paths(result, false);
}

fn mask_console_with_paths(result: &mut Value, module_paths: bool) {
    struct Masks {
        ipv4: regex::Regex,
        ipv6: regex::Regex,
        keyed: regex::Regex,
        token: regex::Regex,
    }
    static MASKS: std::sync::OnceLock<Masks> = std::sync::OnceLock::new();
    let m = MASKS.get_or_init(|| Masks {
        ipv4: regex::Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("regex"),
        // 후보만 넓게 잡고 실제 IPv6인지는 파싱으로 본다 (`12:34:56` 같은 시각은 남는다)
        ipv6: regex::Regex::new(r"[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}").expect("regex"),
        keyed: regex::Regex::new(r"(?i)\b((?:pass(?:word|wd)?|token|secret|api[_-]?key|key)\s*[=:]\s*)\S+").expect("regex"),
        token: regex::Regex::new(r"\b[A-Za-z0-9_\-]{32,}").expect("regex"),
    });
    fn mask(s: &str, m: &Masks) -> String {
        let s = m.ipv4.replace_all(s, "x.x.x.x");
        let s = m.ipv6.replace_all(&s, |c: &regex::Captures| {
            let found = &c[0];
            if found.parse::<std::net::Ipv6Addr>().is_ok() { "x:x::x".to_string() } else { found.to_string() }
        });
        let s = m.keyed.replace_all(&s, "${1}***");
        m.token
            .replace_all(&s, |c: &regex::Captures| {
                let found = &c[0];
                let mixed = found.chars().any(|ch| ch.is_ascii_alphabetic()) && found.chars().any(|ch| ch.is_ascii_digit());
                if mixed { "***".to_string() } else { found.to_string() }
            })
            .into_owned()
    }
    fn walk(v: &mut Value, m: &Masks, module_paths: bool) {
        match v {
            Value::String(s) => {
                let masked = mask(s, m);
                let masked = if module_paths { mask_local_text(&masked, true).unwrap_or(masked) } else { masked };
                if masked != *s {
                    *s = masked;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, m, module_paths)),
            Value::Object(o) => o.values_mut().for_each(|x| walk(x, m, module_paths)),
            _ => {}
        }
    }
    walk(result, m, module_paths);
}

// ── 안에서 라우트 부르기 ─────────────────────────────────

async fn call(server: &IPCServer, method: &str, uri: &str, body: Option<Value>) -> InternalResponse {
    call_as(server, method, uri, body, None).await
}

/// 데몬 라우터를 안에서 부른다 (인증·감사 미들웨어를 그대로 거친다). `origin`이 있으면 감사 출처로 쓴다
pub(crate) async fn call_as(server: &IPCServer, method: &str, uri: &str, body: Option<Value>, origin: Option<crate::audit::Origin>) -> InternalResponse {
    match route_once(server, method, uri, body, origin).await {
        Ok(resp) => into_internal(resp).await,
        Err(e) => crate::service::Failure::coded(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error", e).into(),
    }
}

/// `call_raw_as`가 읽는 본문 상한. 원격 중계 한 메시지(16 MiB)에 base64로 넉넉히 들어간다
const RAW_BODY_LIMIT: usize = 4 * 1024 * 1024;

/// `call_as`와 같되 본문을 JSON으로 풀지 않고 그대로 돌려준다 (그림 같은 JSON이 아닌 응답)
pub(crate) async fn call_raw_as(server: &IPCServer, method: &str, uri: &str, origin: Option<crate::audit::Origin>) -> (axum::http::StatusCode, axum::body::Bytes) {
    let resp = match route_once(server, method, uri, None, origin).await {
        Ok(resp) => resp,
        Err(e) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, json!({ "success": false, "error": e, "error_code": "internal_server_error" }).to_string().into()),
    };
    let status = resp.status();
    match axum::body::to_bytes(resp.into_body(), RAW_BODY_LIMIT).await {
        Ok(bytes) => (status, bytes),
        Err(e) => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, json!({ "success": false, "error": e.to_string(), "error_code": "internal_server_error" }).to_string().into()),
    }
}

/// `call_as`와 같되 답을 읽지 않고 그대로 돌려준다 (콘솔 스트림처럼 끝없이 흐르는 본문)
pub(crate) async fn call_response_as(server: &IPCServer, method: &str, uri: &str, origin: Option<crate::audit::Origin>) -> Result<axum::response::Response, String> {
    route_once(server, method, uri, None, origin).await
}

async fn route_once(server: &IPCServer, method: &str, uri: &str, body: Option<Value>, origin: Option<crate::audit::Origin>) -> Result<axum::response::Response, String> {
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1")
        .header("content-type", "application/json");
    if let Some(token) = crate::ipc::auth::expected_token() {
        req = req.header("X-Saba-Token", token);
    }
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let Ok(mut req) = req.body(axum::body::Body::from(body)) else {
        return Err("bad request".into());
    };
    if let Some(origin) = origin.or_else(|| Some(crate::audit::current())) {
        req.extensions_mut().insert(origin);
    }
    // 라우터는 실패하지 않는다 (`Infallible`)
    let Ok(res) = server.router().oneshot(req).await;
    Ok(res)
}

mod steps;
pub(crate) mod summary;
pub use steps::{plan_steps, run_status};

#[cfg(test)]
mod tests;
