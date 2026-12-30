//! 접속자 수. 모듈이 `[status] players`로 lifecycle 함수를 선언하면 데몬이 켜진 서버마다
//! 주기적으로 불러 마지막 값을 기억한다. 서버 목록(`ServerInfo.players`)과 relay 하트비트가 이 값을 읽는다.
//! 함수는 `{"success": true, "online": <정수>, "max": <정수>?}`를 돌려준다 (02-modules §2.3)
//!
//! 처음부터 지켜봤거나 재연결 뒤 명단을 복구한 서버에서는 접속·퇴장 문구로 센 수를 먼저 보인다.
//! 프로세스가 끝나면 지운다. 자동 정지 전에는 모듈이 알려 준 접속자 수도 확인한다.

use serde::{Deserialize, Serialize};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Mutex;

use super::runtime::Runtimes;
use super::Supervisor;

/// 다시 묻는 간격
pub const REFRESH_SECS: u64 = 60;
/// 함수 하나를 기다리는 시간. 넘기면 그 서버의 값은 비운다
pub const CALL_TIMEOUT_SECS: u64 = 10;
/// REST 포트에 붙어 보는 시간
const PROBE_TIMEOUT_SECS: u64 = 3;
/// 켜진 서버가 이만큼 계속 답하지 않으면 응답 없음으로 알린다. 첫 월드 생성(Minecraft)처럼 늦게 여는 서버를 기다린다
pub const UNRESPONSIVE_AFTER: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerCount {
    pub online: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// 인스턴스 하나의 접속자 상태 (`runtime::InstanceRuntime::players`)
#[derive(Default)]
pub(crate) struct Players {
    /// 모듈 함수가 알려 준 마지막 수
    count: Option<PlayerCount>,
    /// 접속·퇴장 문구로 센 접속자. 콘솔을 처음부터 읽는 프로세스에서만 센다
    roster: Option<Roster>,
    /// 센 수에 붙일 최대 인원: 모듈에 접속자 함수가 없거나(`Some(None)`), 함수가 수 없이 답했다
    /// (`{"success": true, "max": 8}` → `Some(Some(8))`). 함수가 실패하면 빠진다
    fallback: Option<Option<u32>>,
    /// 계속 실패한 상태 질문
    failure: Option<Failure>,
}

/// 인스턴스의 마지막 접속자 수. 접속·퇴장 문구로 센 수가 먼저고(최대 인원은 모듈 답에서 빌린다),
/// 콘솔을 처음부터 읽지 못한 서버(데몬 재시작 뒤 다시 붙음 등)는 모듈이 알려 준 수. 둘 다 없으면 None
pub fn get(rt: &Runtimes, instance_id: &str) -> Option<PlayerCount> {
    rt.existing(instance_id, |r| {
        let p = &r.players;
        let reported = p.count;
        let Some(roster) = p.roster.as_ref() else {
            return reported;
        };
        if !roster.complete {
            return reported.filter(|c| c.online > 0);
        }
        let max = reported.and_then(|c| c.max).or_else(|| p.fallback.flatten());
        Some(PlayerCount {
            online: roster.online(),
            max,
        })
    })
    .flatten()
}

/// 접속·퇴장 줄로 센 접속자 수만 (모듈 함수가 알려 준 수는 보지 않는다). 세지 않는 서버면 None. 채팅 연동(`chat_link`)이 쓴다
pub fn counted(rt: &Runtimes, instance_id: &str) -> Option<u32> {
    rt.existing(instance_id, |r| {
        r.players.roster.as_ref().filter(|r| r.complete).map(Roster::online)
    })
    .flatten()
}

/// 같은 이름을 쓰는 사람은 접속·퇴장 로그의 식별자로 구별한다. 외부에는 이름만 보낸다.
#[derive(Hash, Eq, PartialEq)]
enum Identity {
    Id(String),
    Name(String),
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.contains(|c: char| c.is_whitespace() || c.is_control() || c == '"')
}

/// 자동 정지·업데이트 판단용. 시작 중에는 빈 서버로 보지 않는다.
/// 콘솔에서 접속 줄을 놓쳤어도 마지막 상태 조회에 사람이 있으면 다음 갱신까지 기다린다.
pub(crate) fn for_stop(rt: &Runtimes, instance_id: &str) -> Option<u32> {
    rt.existing(instance_id, |r| {
        if r.ready.is_waiting() || r.players.roster.as_ref().is_some_and(|roster| !roster.complete) {
            return None;
        }
        let roster = r.players.roster.as_ref().map(Roster::online);
        roster
            .filter(|&n| n > 0)
            .or_else(|| r.players.count.map(|count| count.online))
            .or(roster)
    })
    .flatten()
}

/// 식별자를 주는 서버는 같은 이름의 접속자를 구분한다. 그 밖의 서버는 이름으로 센다.
/// `generation`은 그 프로세스를 지켜보는 쪽 표시다
struct Roster {
    generation: u64,
    members: std::collections::HashMap<Identity, String>,
    revision: u64,
    complete: bool,
    restored: bool,
    pending: bool,
}

impl Roster {
    fn online(&self) -> u32 {
        u32::try_from(self.members.len()).unwrap_or(u32::MAX)
    }
}

pub fn roster_start(rt: &Runtimes, instance_id: &str) -> u64 {
    start_roster(rt, instance_id, true)
}

pub(super) fn reattached_roster(rt: &Runtimes, instance_id: &str) -> u64 {
    start_roster(rt, instance_id, false)
}

fn start_roster(rt: &Runtimes, instance_id: &str, complete: bool) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let generation = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    rt.with(instance_id, |r| {
        r.players.count = None;
        r.players.roster = Some(Roster {
            generation,
            members: Default::default(),
            revision: 0,
            complete,
            restored: false,
            pending: !complete,
        });
    });
    generation
}

#[cfg(test)]
pub fn roster_change(rt: &Runtimes, instance_id: &str, generation: u64, name: &str, joined: bool) {
    member_change(rt, instance_id, generation, name, None, joined);
}

pub(super) fn member_change(
    rt: &Runtimes,
    instance_id: &str,
    generation: u64,
    name: &str,
    identity: Option<&str>,
    joined: bool,
) {
    rt.existing(instance_id, |r| {
        let Some(roster) = r.players.roster.as_mut().filter(|r| r.generation == generation) else {
            return;
        };
        let key = identity
            .map(|s| Identity::Id(s.into()))
            .unwrap_or_else(|| Identity::Name(name.into()));
        roster.revision += 1;
        if joined {
            super::idle::reset_wait(instance_id);
            roster.members.insert(key, name.to_owned());
        } else {
            let removed = roster.members.remove(&key);
            if roster.restored && removed.is_none() {
                // 복구한 명단과 콘솔의 식별자가 다르면 누가 나갔는지 단정하지 않는다.
                roster.complete = false;
            }
            if roster.members.is_empty() {
                roster.restored = false;
            }
        }
    });
}

pub(crate) fn targets(rt: &Runtimes, instance_id: &str, name: &str) -> Vec<String> {
    rt.existing(instance_id, |r| {
        // 전체 수는 몰라도 재연결 후 직접 본 입장의 식별자는 사용할 수 있다.
        let roster = r.players.roster.as_ref()?;
        Some(
            roster
                .members
                .iter()
                .filter_map(|(key, player)| match key {
                    Identity::Id(id) if player == name => Some(id.clone()),
                    _ => None,
                })
                .collect(),
        )
    })
    .flatten()
    .unwrap_or_default()
}

fn begin_baseline(rt: &Runtimes, id: &str, manual: bool) -> Option<(u64, u64)> {
    rt.existing(id, |r| {
        let roster = r.players.roster.as_mut()?;
        if !manual && (r.ready.is_waiting() || !roster.pending) || roster.complete {
            return None;
        }
        roster.pending = false;
        Some((roster.generation, roster.revision))
    })
    .flatten()
}

/// 재연결 직후 한 번 받은 명단을 사용한다. 조회 도중 접속자가 바뀌거나 일부만 확인되면 0명으로 간주하지 않는다.
fn restore_baseline(rt: &Runtimes, id: &str, instance: &str, ticket: (u64, u64), value: &Value) {
    let Some(count) = parse(value) else { return };
    let Some(list) = value["players"]
        .as_array()
        .filter(|items| items.len() == count.online as usize)
    else {
        return;
    };
    let mut members = std::collections::HashMap::new();
    for p in list {
        let Some(name) = p["name"]
            .as_str()
            .filter(|n| !n.trim().is_empty() && !n.contains(char::is_control) && n.chars().count() <= 64)
        else {
            return;
        };
        let identity = match p.get("id") {
            Some(Value::String(id)) if valid_id(id) => Identity::Id(id.clone()),
            None => Identity::Name(name.into()),
            _ => return,
        };
        if members.insert(identity, name.to_string()).is_some() {
            return;
        }
    }
    let added = rt.existing(id, |r| {
        let mut added = std::collections::BTreeSet::new();
        if let Some(roster) = &mut r.players.roster
            && !roster.complete
            && (roster.generation, roster.revision) == ticket
        {
            for (identity, name) in &members {
                if roster.members.get(identity) != Some(name) {
                    added.insert(name.clone());
                }
            }
            roster.members = members;
            roster.complete = true;
            roster.restored = !roster.members.is_empty();
            r.players.fallback = Some(count.max);
        }
        added
    });
    if let Some(players) = added.filter(|names| !names.is_empty()) {
        crate::events::emit(
            "instance.players_present",
            json!({ "instanceId": id, "instance": instance, "players": players }),
        );
    }
}

/// 접속·퇴장 줄로 센 지금 접속자: (인스턴스 ID, 이름). `instance_id`가 없으면 세는 모든 서버.
/// 다시 붙은 서버의 부분 목록은 접속 제한에만 쓴다.
pub fn present(rt: &Runtimes, instance_id: Option<&str>) -> Vec<(String, String)> {
    rt.all(|map| {
        map.iter()
            .filter(|(id, _)| instance_id.is_none_or(|want| want == id.as_str()))
            .filter_map(|(id, r)| r.players.roster.as_ref().map(|roster| (id, roster)))
            .flat_map(|(id, r)| r.members.values().map(move |name| (id.clone(), name.clone())))
            .collect()
    })
}

/// 지금 세는 목록이 `generation`의 것인가 (그 사이 새 프로세스가 세기 시작하지 않았다)
pub fn is_current(rt: &Runtimes, instance_id: &str, generation: u64) -> bool {
    rt.existing(instance_id, |r| r.players.roster.as_ref().is_some_and(|r| r.generation == generation)).unwrap_or(false)
}

/// 프로세스가 끝났다. 그 사이 새 프로세스가 세기 시작했으면 그대로 둔다
pub fn roster_end(rt: &Runtimes, instance_id: &str, generation: u64) {
    rt.existing(instance_id, |r| {
        if r.players.roster.as_ref().is_some_and(|r| r.generation == generation) {
            r.players.roster = None;
        }
    });
}

fn set(rt: &Runtimes, instance_id: &str, count: Option<PlayerCount>) {
    match count {
        Some(c) => rt.with(instance_id, |r| r.players.count = Some(c)),
        None => {
            rt.existing(instance_id, |r| r.players.count = None);
        }
    }
}

/// 계속 실패한 서버: 그 프로세스의 pid, 처음 실패한 때, 마지막 실패 이유, 로그에 남겼는지.
/// pid가 다르면 재시작한 새 프로세스이므로 이전 기록을 잇지 않는다
type Failure = (Option<u32>, std::time::Instant, String, bool);

/// 한 번의 결과를 적는다. 답하면 실패 기록을 지우고, 실패하면 처음 실패한 때는 두고 이유만 바꾼다.
/// 수 없이 `{"success": true}`만 돌려준 것도 답이다 (모듈이 수를 알 수 없는 설정, 예: 마인크래프트 enable-status=false)
fn record(rt: &Runtimes, instance_id: &str, pid: Option<u32>, result: Result<&Value, String>, now: std::time::Instant) {
    let reason = match result {
        Ok(value) if parse(value).is_some() || answered_without_count(value) => {
            forget(rt, instance_id);
            return;
        }
        Ok(value) => value.get("message").and_then(Value::as_str).unwrap_or("no answer").to_string(),
        Err(e) => e,
    };
    rt.with(instance_id, |r| {
        // 월드 생성 등으로 준비 문구를 기다리는 동안에는 무응답 시간을 쌓지 않는다.
        if r.ready.is_waiting() {
            r.players.failure = None;
            return;
        }
        let entry = r.players.failure.get_or_insert((pid, now, String::new(), false));
        if entry.0 != pid {
            *entry = (pid, now, String::new(), false);
        }
        entry.2 = reason;
        if !entry.3 && now.duration_since(entry.1) >= UNRESPONSIVE_AFTER {
            entry.3 = true;
            tracing::warn!("Server {} has not answered its status query for {:?}: {}", instance_id, now.duration_since(entry.1), entry.2);
        }
    });
}

fn answered_without_count(value: &Value) -> bool {
    value.get("success").and_then(Value::as_bool) == Some(true) && value.get("online").is_none_or(Value::is_null)
}

fn forget(rt: &Runtimes, instance_id: &str) {
    rt.existing(instance_id, |r| r.players.failure = None);
}

/// 켜진 서버가 `UNRESPONSIVE_AFTER` 넘게 상태 질문(접속자 수)에 답하지 않으면 마지막 실패 이유.
/// 그 pid의 프로세스에서 센 것만 본다. 팰월드처럼 REST 포트를 열지 못하면 명령·정상 종료도 닿지 않는다
pub fn unresponsive(rt: &Runtimes, instance_id: &str, pid: Option<u32>, now: std::time::Instant) -> Option<String> {
    silent_for(rt, instance_id, pid, now).map(|(_, reason)| reason)
}

/// `unresponsive`와 같은 판정에 답하지 않은 시간을 더한 것 (응답 없음 감시 `watchdog`와 서버 목록이 인스턴스 설정의 시간과 견준다)
pub fn silent_for(rt: &Runtimes, instance_id: &str, pid: Option<u32>, now: std::time::Instant) -> Option<(std::time::Duration, String)> {
    rt.existing(instance_id, |r| {
        let (failed_pid, since, reason, logged) = r.players.failure.as_ref()?;
        // 데몬 로그에 경고를 남긴 뒤에만 알린다: 화면과 로그가 어긋나지 않게
        (*failed_pid == pid && *logged && now.duration_since(*since) >= UNRESPONSIVE_AFTER).then(|| (now.duration_since(*since), reason.clone()))
    })
    .flatten()
}

/// 시험이 응답 실패 한 번을 적는다
#[cfg(test)]
pub(crate) fn fail_for_test(rt: &Runtimes, instance_id: &str, pid: Option<u32>, reason: &str, at: std::time::Instant) {
    record(rt, instance_id, pid, Err(reason.to_string()), at);
}

/// 모듈 응답을 읽는다. 실패 응답이나 정수가 아닌 값은 None (모르는 값을 0으로 보이지 않는다)
pub fn parse(result: &Value) -> Option<PlayerCount> {
    if result.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let int = |key: &str| result.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let online = int("online")?;
    Some(PlayerCount { online, max: max_of(result) })
}

/// 끄기 직전에만 빈 명단을 모듈과 한 번 대조한다. 평소 인원수 갱신은 콘솔에 묻지 않는다.
pub async fn fresh(sup: &tokio::sync::RwLock<Supervisor>, instance_id: &str) -> Option<u32> {
    let (rt, ticket, call) = {
        let s = sup.read().await;
        let rt = &s.runtime;
        if super::ready::is_waiting(rt, instance_id) {
            return None;
        }
        let ticket = rt.existing(instance_id, |r| r.players.roster.as_ref().map(|p| (p.generation, p.revision))).flatten();
        if ticket.is_some() {
            let known = for_stop(rt, instance_id);
            if known != Some(0) {
                return known;
            }
        }
        let function = s.instance_store.get(instance_id)
            .and_then(|i| s.module_loader.get_module(&i.module_name).ok())
            .and_then(|m| m.metadata.players_function.clone());
        let Some(function) = function else {
            return ticket.and_then(|_| for_stop(rt, instance_id));
        };
        (rt.clone(), ticket, s.instance_call(instance_id, &function).ok()?)
    };
    let value = query(sup, instance_id, call, ticket.is_some(), true).await.ok()??;
    let asked = parse(&value).map(|c| c.online);
    let Some(ticket) = ticket else { return asked };
    rt.existing(instance_id, |r| {
        let roster = r.players.roster.as_mut()?;
        if r.ready.is_waiting() || !roster.complete || (roster.generation, roster.revision) != ticket {
            return None;
        }
        if asked.is_some_and(|n| n > 0) {
            // 접속 줄을 놓쳤다. 명단을 복구하기 전까지는 다시 자동으로 끄지 않는다.
            roster.complete = false;
            super::idle::reset_wait(instance_id);
            return asked;
        }
        // 최대 인원만 알려 주는 모듈은 콘솔 집계를 쓴다.
        if value.get("success").and_then(Value::as_bool) == Some(false) {
            return None;
        }
        Some(r.players.count.map_or(0, |c| c.online).max(roster.online()))
    }).flatten()
}

/// 답의 `max`. 0이거나 정수가 아니면 모른다
fn max_of(result: &Value) -> Option<u32> {
    result.get("max").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|m| *m > 0)
}

/// 인원수 갱신은 콘솔 명령을 보내지 않는다. 명단을 요청했을 때만 데몬이 선언된 조회 한 줄을 보낸다.
/// 모듈은 콘솔 접근 권한을 받지 않고, 조회와 무관한 줄도 전달받지 않는다.
pub(crate) async fn query(
    sup: &tokio::sync::RwLock<Supervisor>,
    id: &str,
    mut call: crate::plugin::PluginCall,
    detail: bool,
    background: bool,
) -> anyhow::Result<Option<Value>> {
    let (source, retry) = if detail {
        let s = sup.read().await;
        let instance = s
            .instance_store
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("Instance not found"))?;
        let meta = s.module_loader.get_module(&instance.module_name)?.metadata;
        if let Some(name) = &meta.players_command {
            let field = crate::commands::find(&meta, name).ok_or_else(|| anyhow::anyhow!("Unknown player query"))?;
            anyhow::ensure!(
                crate::commands::Scope::new(instance, &meta)
                    .unavailable(field)
                    .is_none(),
                "Unavailable player query"
            );
        }
        // 기준 명단을 못 얻은 뒤에는 사용자가 직접 명단을 요청했을 때만 다시 복구한다.
        let ticket = if background {
            None
        } else {
            begin_baseline(&s.runtime, id, true).map(|ticket| (s.runtime.clone(), instance.name.clone(), ticket))
        };
        (meta.players_command.is_some().then_some(meta), ticket)
    } else {
        (None, None)
    };
    if detail && source.is_none() {
        call.config_mut()["players_detail"] = json!(true);
        if background || retry.is_some() {
            call.config_mut()["players_identity"] = json!(true);
        }
    }
    let call = call.timeout(CALL_TIMEOUT_SECS);
    let result = if background {
        call.try_run().await?
    } else {
        Some(call.run().await?)
    };
    let Some(mut value) = result else { return Ok(None) };
    if let Some(meta) = source
        && let Some(name) = &meta.players_command
        && let Some(field) = crate::commands::find(&meta, name)
        && !field.is_sensitive()
        && let Ok(crate::commands::Plan::Console { line }) =
            crate::commands::plan_field(field, &crate::commands::Args::Named(Default::default()))
        && &line == name
        && !line.contains(char::is_whitespace)
        && !crate::commands::has_line_break(name)
        && let Some(pattern) = field.reply_pattern.as_deref().and_then(crate::commands::compiled)
        && let Ok(reply) = crate::service::command::stdin_for(sup, id, &json!({"command":name}), Some(field)).await
        && let Some(text) = reply.pointer("/data/response").and_then(Value::as_str)
        && let Some(roster) = console_roster(&value, text, &pattern, meta.player_name_pattern.as_deref())
    {
        value = roster;
    }
    if let Some((rt, name, ticket)) = retry {
        restore_baseline(&rt, id, &name, ticket, &value);
    }
    Ok(Some(value))
}

fn console_roster(base: &Value, text: &str, pattern: &regex::Regex, names: Option<&str>) -> Option<Value> {
    let mut matches = pattern.captures_iter(text);
    let reply = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let number = |key| reply.name(key)?.as_str().parse::<u32>().ok();
    let online = number("online")
        .or_else(|| number("count"))
        .or_else(|| {
            if reply.name("empty").is_some() {
                return Some(0);
            }
            let summary = reply.name("summary")?.as_str();
            summary
                .split(|c: char| !c.is_ascii_digit())
                .find(|s| !s.is_empty())?
                .parse()
                .ok()
        })
        .or_else(|| parse(base).map(|count| count.online))?;
    let mut value = json!({"success":true, "online":online});
    if let Some(max) = number("capacity").or_else(|| max_of(base)) {
        value["max"] = json!(max);
    }
    let source = reply.name("names").map_or(text, |m| m.as_str());
    let mut players = Vec::new();
    if let Some(re) = names.and_then(crate::commands::compiled) {
        for caps in re.captures_iter(source) {
            let name = caps.name("name")?.as_str().trim();
            if name.is_empty() || name.chars().count() > 64 || name.contains(char::is_control) {
                return Some(value);
            }
            players.push(json!({"name":name}));
        }
    }
    if players.len() == online as usize {
        value["players"] = json!(players);
    }
    Some(value)
}

/// 켜진 서버 중 모듈이 접속자 함수를 선언한 것만 묻고, 나머지는 기억을 지운다.
/// REST 서버(`[protocols] supported`에 rest)는 응답 없음을 REST 포트에 붙어 보기만 해서 정한다: 요청을 보내면
/// 서버 로그에 접근 줄이 남는다(팰월드 `REST accessed endpoint`). 주기 경로는 콘솔·RCON·REST 요청을 보내지 않는다
pub async fn refresh(sup: &tokio::sync::RwLock<Supervisor>) {
    let (rt, mut calls, idle, probes) = {
        let s = sup.read().await;
        let mut calls = Vec::new();
        let mut idle = Vec::new();
        let mut probes = Vec::new();
        for instance in s.instance_store.list() {
            let module = s.module_loader.get_module(&instance.module_name).ok();
            let function = module.as_ref().and_then(|m| m.metadata.players_function.clone());
            let pid = s.tracker.get_pid(&instance.id);
            let probe = module.as_ref().zip(pid).and_then(|(m, pid)| {
                Some((instance.id.clone(), pid, m.metadata.rest_host(instance)?, m.metadata.rest_port(instance)?))
            });
            let call = match (function, pid) {
                (Some(f), Some(pid)) => s.instance_call(&instance.id, &f).ok().map(|c| (pid, c)),
                _ => None,
            };
            match call {
                Some((pid, c)) => calls.push((instance.id.clone(), pid, c, probe.is_none(), instance.name.clone())),
                None => idle.push((instance.id.clone(), probe.is_some())),
            }
            probes.extend(probe);
        }
        (s.runtime.clone(), calls, idle, probes)
    };
    // 목록에 보이는 칸(접속자 수·응답 없음)이 이번 갱신으로 바뀌면 화면이 목록을 다시 읽게 알린다 (`servers.changed`)
    let watched: Vec<(String, Option<u32>)> = calls
        .iter()
        .map(|(id, pid, _, _, _)| (id.clone(), Some(*pid)))
        .chain(idle.iter().map(|(id, _)| (id.clone(), None)))
        .chain(probes.iter().map(|(id, pid, _, _)| (id.clone(), Some(*pid))))
        .collect();
    let before = shown(&rt, &watched);
    for (id, probed) in idle {
        set(&rt, &id, None);
        if !probed {
            forget(&rt, &id);
        }
        rt.with(&id, |r| r.players.fallback = Some(None));
    }
    static START: Mutex<usize> = Mutex::new(0);
    calls.sort_by(|a, b| a.0.cmp(&b.0));
    rotate_calls(&mut calls, &mut START.lock().unwrap_or_else(|e| e.into_inner()));
    let mut asks = futures_util::stream::FuturesUnordered::new();
    for (id, pid, call, records, name) in calls {
        let rt = rt.clone();
        asks.push(Box::pin(async move {
            // 앞에서 돌린 순서로 자리를 시도한다. 기다리는 인스턴스는 이번 갱신을 건너뛴다
            let baseline = begin_baseline(&rt, &id, false);
            let result = query(sup, &id, call, baseline.is_some(), true).await;
            if let Some(ticket) = baseline {
                match &result {
                    Ok(Some(value)) => restore_baseline(&rt, &id, &name, ticket, value),
                    Ok(None) => {
                        // 실행 자리가 없어 호출하지 못한 경우에만 다음 갱신에 넘긴다.
                        rt.existing(&id, |r| {
                            if let Some(roster) = &mut r.players.roster
                                && roster.generation == ticket.0
                            {
                                roster.pending = true;
                            }
                        });
                    }
                    Err(e) => tracing::warn!("Could not confirm players after reattaching '{}': {}", id, e),
                }
                return;
            }
            apply_refresh(&rt, &id, Some(pid), result, std::time::Instant::now(), records);
        })
            as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>);
    }
    for (id, pid, host, port) in probes {
        let rt = rt.clone();
        asks.push(Box::pin(async move {
            let result = port_open(&host, port).await;
            apply_probe(&rt, &id, Some(pid), result, std::time::Instant::now());
        }));
    }
    while asks.next().await.is_some() {}
    if shown(&rt, &watched) != before {
        crate::events::emit_live("servers.changed", serde_json::json!({}));
    }
}

/// 서버 목록에 보이는 접속자 칸: 서버마다 (수, 응답 없음 이유)
fn shown(rt: &Runtimes, watched: &[(String, Option<u32>)]) -> Vec<(Option<PlayerCount>, Option<String>)> {
    let now = std::time::Instant::now();
    watched.iter().map(|(id, pid)| (get(rt, id), unresponsive(rt, id, *pid, now))).collect()
}

/// 포트 확인 실패 이유의 머리. 화면에 낼 때 `reason_text`가 화면 언어 문구로 바꾼다
const PORT_CLOSED: &str = "rest_port_closed:";

/// 포트에 TCP로 붙었다가 아무것도 보내지 않고 바로 끊는다
pub async fn port_open(host: &str, port: u16) -> Result<(), String> {
    match tokio::time::timeout(std::time::Duration::from_secs(PROBE_TIMEOUT_SECS), tokio::net::TcpStream::connect((host, port))).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(format!("{PORT_CLOSED}{port}")),
    }
}

/// 응답 없음 이유를 화면에 낼 글로. 포트 확인 실패는 화면 언어 문구(daemon.json `server.rest_port_closed`), 모듈이 준 이유는 그대로
pub fn reason_text(reason: &str, catalog: &crate::chat::i18n::Catalog) -> String {
    match reason.strip_prefix(PORT_CLOSED) {
        Some(port) => catalog.t("server.rest_port_closed", &[("port", port)]),
        None => reason.to_string(),
    }
}

fn apply_probe(rt: &Runtimes, id: &str, pid: Option<u32>, result: Result<(), String>, now: std::time::Instant) {
    let ok = json!({ "success": true });
    record(rt, id, pid, result.map(|()| &ok), now);
}

fn rotate_calls<T>(calls: &mut [T], start: &mut usize) {
    if !calls.is_empty() {
        calls.rotate_left(*start % calls.len());
        *start = (*start + 1) % calls.len();
    }
}

/// `records`가 false면 응답 없음 기록은 포트 확인(`apply_probe`)이 맡는다
fn apply_refresh(rt: &Runtimes, id: &str, pid: Option<u32>, result: anyhow::Result<Option<Value>>, now: std::time::Instant, records: bool) {
    if matches!(result, Ok(None)) {
        return;
    }
    let result = result.map(|value| value.expect("skipped above"));
    if let Err(e) = &result {
        tracing::debug!("player count for {} failed: {}", id, e);
    }
    set(rt, id, result.as_ref().ok().and_then(parse));
    match result.as_ref() {
        Ok(value) if answered_without_count(value) => rt.with(id, |r| r.players.fallback = Some(max_of(value))),
        _ => {
            rt.existing(id, |r| r.players.fallback = None);
        }
    }
    if records {
        record(rt, id, pid, result.as_ref().map_err(|e| e.to_string()), now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn console_roster_never_treats_an_unknown_summary_as_an_empty_server() {
        let pattern = regex::Regex::new(r"(?m)^(?P<summary>(?P<empty>none)|unavailable|users [0-9]+)$").unwrap();
        let parse = |text| console_roster(&Value::Null, text, &pattern, Some(r"(?m)^user: (?P<name>.+)$"));
        assert_eq!(parse("unavailable"), None);
        assert_eq!(parse("none").unwrap()["online"], 0);
        assert_eq!(
            parse("users 2\nuser: A\nuser: B").unwrap()["players"],
            json!([{"name":"A"},{"name":"B"}])
        );
        assert_eq!(parse("users 2\nuser: A").unwrap()["players"], Value::Null);
        assert_eq!(parse("none\nusers 2"), None);
    }

    #[tokio::test]
    async fn a_manual_player_query_can_restore_a_missed_baseline_without_polling() {
        let manifest = r#"[module]
name = "plain"
version = "1.0.0"
entry = "lifecycle.py"
[status]
players = "users"
"#;
        let hook = r#"import json,sys
cfg = json.load(sys.stdin)
print(json.dumps({"success":True,"online":1,"players":[{"name":"Visitor","id":"9"}]} if cfg.get("players_identity") else {"success":True,"max":4}))"#;
        let (state, id, _tmp) = crate::service::backup::tests::server_with(manifest, Some(hook)).await;
        let rt = state.supervisor.read().await.runtime.clone();
        reattached_roster(&rt, &id);
        begin_baseline(&rt, &id, false).unwrap();
        let call = state.supervisor.read().await.instance_call(&id, "users").unwrap();
        let mut rx = crate::events::bus().subscribe(None).rx;
        query(&state.supervisor, &id, call, true, false).await.unwrap();
        let present = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|e| e.kind == "instance.players_present" && e.data["instanceId"] == id)
            .map(|e| e.data["players"].clone())
            .collect::<Vec<_>>();
        assert_eq!(present, [json!(["Visitor"])]);
        assert_eq!(for_stop(&rt, &id), Some(1));
        assert_eq!(targets(&rt, &id, "Visitor"), ["9"]);
        assert!(begin_baseline(&rt, &id, false).is_none());
    }

    #[test]
    fn a_departure_with_an_unknown_key_invalidates_a_restored_list_until_confirmed() {
        let rt = Runtimes::default();
        let id = "different-keys";
        let generation = reattached_roster(&rt, id);
        let ticket = begin_baseline(&rt, id, false).unwrap();
        restore_baseline(&rt, id, "srv", ticket, &json!({"success":true,"online":1,"players":[{"name":"Alex"}]}));
        assert_eq!(for_stop(&rt, id), Some(1));
        roster_change(&rt, id, generation, "9876", false);
        assert_eq!(for_stop(&rt, id), None);
        assert!(begin_baseline(&rt, id, false).is_none());
        let ticket = begin_baseline(&rt, id, true).unwrap();
        restore_baseline(&rt, id, "srv", ticket, &json!({"success":true,"online":0,"players":[]}));
        assert_eq!(for_stop(&rt, id), Some(0));
    }

    #[tokio::test]
    async fn a_final_check_blocks_shutdown_if_a_join_was_missed() {
        let manifest = r#"[module]
name = "plain"
version = "1.0.0"
entry = "lifecycle.py"
[status]
players = "users"
"#;
        let hook = r#"import json,sys
cfg = json.load(sys.stdin)
print(json.dumps({"success": True, "online": 2} if cfg.get("players_detail") else {"success": True, "max": 8}))"#;
        let (state, id, _tmp) = crate::service::backup::tests::server_with(manifest, Some(hook)).await;
        let rt = state.supervisor.read().await.runtime.clone();
        roster_start(&rt, &id);
        assert_eq!(for_stop(&rt, &id), Some(0));
        assert_eq!(fresh(&state.supervisor, &id).await, Some(2));
        assert_eq!(for_stop(&rt, &id), None);
        assert_eq!(fresh(&state.supervisor, &id).await, None);
    }

    #[test]
    fn a_short_visit_between_idle_checks_starts_the_wait_again() {
        use crate::supervisor::idle;
        let rt = Runtimes::default();
        let id = "short-idle-visit";
        let g = roster_start(&rt, id);
        let rule = Some(idle::Rule { minutes: 10, grace_minutes: 0 });
        let observe = |t| idle::observe(id, rule, 1, for_stop(&rt, id), t);
        assert_eq!(observe(10), None);
        roster_change(&rt, id, g, "Alex", true);
        roster_change(&rt, id, g, "Alex", false);
        assert_eq!(observe(610), None);
        assert_eq!(observe(1210), Some(10));
        idle::forget(id);
    }

    #[tokio::test]
    async fn a_roster_query_waits_for_the_declared_reply_after_other_output() {
        use crate::supervisor::managed_process::ManagedProcess;
        let manifest = r#"[module]
name = "plain"
version = "1.0.0"
entry = "lifecycle.py"
[protocols]
supported = ["stdin"]
[status]
players = "capacity"
players_command = "who"
player_name_pattern = '(?P<name>[A-Za-z]+)'
[[commands.fields]]
name = "who"
method = "console"
console_template = "who"
reply_pattern = '(?m)^users (?P<online>[0-9]+): (?P<names>.+)$'
"#;
        let hook = r#"import json,sys
json.load(sys.stdin)
print(json.dumps({"success": True, "max": 8}))"#;
        let (state, id, tmp) = crate::service::backup::tests::server_with(manifest, Some(hook)).await;
        let script = r#"import sys,time
if sys.stdin.readline().strip() == 'who':
    print('unrelated', flush=True)
    time.sleep(0.83)
    print('users 1: Alex', flush=True)"#;
        let python = crate::python_env::detect_system_python().await.unwrap();
        let process = ManagedProcess::spawn(
            &python, &["-u".into(), "-c".into(), script.into()], tmp.path().to_str().unwrap(), vec![], None, None,
        ).await.unwrap();
        {
            let s = state.supervisor.read().await;
            s.tracker.track(&id, process.pid);
            s.managed_store.insert(&id, process).await;
        }
        let result = crate::service::servers::players(&state, &id).await.unwrap();
        state.supervisor.read().await.managed_store.remove(&id).await;
        assert_eq!(result["players"], json!([{"name":"Alex"}]), "{result}");
    }

    #[test]
    fn reattachment_uses_only_one_complete_snapshot_from_the_same_process() {
        let rt = Runtimes::default();
        let id = "test";
        let g = reattached_roster(&rt, id);
        member_change(&rt, id, g, "Alex", Some("11"), true);
        set(&rt, id, Some(PlayerCount { online: 0, max: None }));
        assert_eq!(counted(&rt, id), None);
        assert_eq!(for_stop(&rt, id), None);
        let ticket = begin_baseline(&rt, id, false).unwrap();
        assert!(begin_baseline(&rt, id, false).is_none());
        restore_baseline(&rt, id, "test", ticket, &json!({"online":2,"players":[]}));
        assert_eq!(counted(&rt, id), None);
        let g = reattached_roster(&rt, id);
        let ticket = begin_baseline(&rt, id, false).unwrap();
        member_change(&rt, id, g, "New", Some("12"), true);
        assert_eq!(targets(&rt, id, "New"), ["12"]);
        restore_baseline(&rt, id, "test", ticket, &json!({"online":0,"players":[]}));
        assert_eq!(counted(&rt, id), None);
        let g = reattached_roster(&rt, id);
        let ticket = begin_baseline(&rt, id, false).unwrap();
        restore_baseline(
            &rt,
            id,
            "test",
            ticket,
            &json!({"online":2,"players":[{"name":"Alex","id":"11"},{"name":"Alex","id":"22"}]}),
        );
        assert_eq!(counted(&rt, id), Some(2));
        member_change(&rt, id, g, "Alex", Some("11"), false);
        assert_eq!(targets(&rt, id, "Alex"), ["22"]);
        member_change(&rt, id, g, "Alex", Some("22"), false);
        assert_eq!(counted(&rt, id), Some(0));
    }

    // 콘솔 접속·퇴장 문구로 센 수가 먼저다. 모듈 함수는 최대 인원과, 콘솔을 처음부터 못 읽은 경우에만 쓴다
    #[test]
    fn join_and_leave_lines_count_players_before_the_module_count() {
        let id = "roster-count-test";
        let rt = Runtimes::default();
        assert_eq!(get(&rt, id), None);
        let generation = roster_start(&rt, id);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 0, max: None }), "counting starts at zero right away");
        roster_change(&rt, id, generation, "Bob", true);
        roster_change(&rt, id, generation, "사바쨩", true);
        roster_change(&rt, id, generation, "Ghost", false);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 2, max: None }));
        roster_change(&rt, id, generation, "Bob", true);
        assert_eq!(get(&rt, id).unwrap().online, 2, "a rejoin after a missed leave is one player");
        roster_change(&rt, id, generation, "Bob", false);
        roster_change(&rt, id, generation, "Bob", false);
        assert_eq!(get(&rt, id).unwrap().online, 1, "a second leave does not go below zero");
        assert_eq!(present(&rt, Some(id)), [(id.to_string(), "사바쨩".to_string())], "the counted roster names who is in now");
        assert!(present(&rt, None).contains(&(id.to_string(), "사바쨩".to_string())));

        // 모듈이 수 없이 최대 인원만 알려 주면 그 값을 붙인다
        apply_refresh(&rt, id, Some(1), Ok(Some(json!({ "success": true, "max": 8 }))), std::time::Instant::now(), true);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 1, max: Some(8) }));
        // 모듈이 수를 줘도 센 수가 먼저고, 최대 인원만 빌린다
        apply_refresh(&rt, id, Some(1), Ok(Some(json!({ "success": true, "online": 5, "max": 32 }))), std::time::Instant::now(), true);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 1, max: Some(32) }));
        // 모듈 함수가 실패해도 센 수는 그대로 보인다
        apply_refresh(&rt, id, Some(1), Err(anyhow::anyhow!("timeout")), std::time::Instant::now(), true);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 1, max: None }));

        roster_end(&rt, id, generation);
        assert_eq!(get(&rt, id), None, "a stopped server has no count");
        // 콘솔을 처음부터 못 읽은 서버(데몬 재시작 뒤 다시 붙음)는 모듈이 준 수를 쓴다
        apply_refresh(&rt, id, Some(1), Ok(Some(json!({ "success": true, "online": 5, "max": 32 }))), std::time::Instant::now(), true);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 5, max: Some(32) }));
    }

    #[test]
    fn a_restart_starts_from_zero_and_the_old_watch_cannot_touch_it() {
        let id = "roster-restart-test";
        let rt = Runtimes::default();
        let old = roster_start(&rt, id);
        roster_change(&rt, id, old, "Bob", true);
        let new = roster_start(&rt, id);
        assert_eq!(get(&rt, id).unwrap().online, 0);
        roster_change(&rt, id, old, "Alex", true);
        roster_end(&rt, id, old);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 0, max: None }));
        roster_end(&rt, id, new);
        assert_eq!(get(&rt, id), None);
    }

    #[tokio::test]
    async fn automatic_stop_does_not_trust_an_empty_roster_when_the_module_reports_players() {
        let tmp = tempfile::tempdir().unwrap();
        let sup = Supervisor::new_with_instances_dir(
            tmp.path().join("modules").to_str().unwrap(),
            tmp.path().join("instances").to_str().unwrap(),
        );
        let rt = sup.runtime.clone();
        let sup = tokio::sync::RwLock::new(sup);
        let id = "missed-join";
        let generation = roster_start(&rt, id);
        let report = |online| {
            apply_refresh(
                &rt,
                id,
                Some(7),
                Ok(Some(json!({ "online": online }))),
                std::time::Instant::now(),
                true,
            )
        };
        report(2);
        assert_eq!(fresh(&sup, id).await, Some(2));
        report(0);
        assert_eq!(fresh(&sup, id).await, Some(0));
        roster_change(&rt, id, generation, "Bob", true);
        assert_eq!(fresh(&sup, id).await, Some(1));
    }

    // REST 서버는 포트에 붙어 보기만 한다 (요청을 보내면 서버 로그에 접근 줄이 1분마다 남는다)
    #[tokio::test]
    async fn a_rest_server_is_probed_by_connecting_only() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(port_open("127.0.0.1", port).await.is_ok());
        drop(listener);
        assert!(port_open("127.0.0.1", port).await.is_err());

        // 함수가 답해도 포트가 닫혀 있으면 응답 없음이다. 함수 결과는 응답 없음을 정하지 않는다
        let id = "probe-test";
        let rt = Runtimes::default();
        let now = std::time::Instant::now();
        apply_refresh(&rt, id, Some(7), Ok(Some(json!({ "success": true, "max": 32 }))), now, false);
        let closed = port_open("127.0.0.1", port).await.unwrap_err();
        apply_probe(&rt, id, Some(7), Err(closed.clone()), now);
        apply_probe(&rt, id, Some(7), Err(closed), now + UNRESPONSIVE_AFTER);
        // 사용자에게 보이는 이유는 화면 언어로 (locales daemon.json)
        let reason = unresponsive(&rt, id, Some(7), now + UNRESPONSIVE_AFTER).unwrap();
        let ko = reason_text(&reason, &crate::chat::i18n::Catalog::for_language("ko"));
        assert!(ko.contains(&port.to_string()) && ko.contains("REST"), "{ko}");
        assert!(!ko.contains("closed"), "{ko}");
        assert_eq!(reason_text("connection refused", &crate::chat::i18n::Catalog::for_language("ko")), "connection refused");
        apply_refresh(&rt, id, Some(7), Err(anyhow::anyhow!("x")), now + UNRESPONSIVE_AFTER, false);
        apply_probe(&rt, id, Some(7), Ok(()), now + UNRESPONSIVE_AFTER);
        assert!(unresponsive(&rt, id, Some(7), now + UNRESPONSIVE_AFTER).is_none(), "an open port clears it");
    }

    #[test]
    fn each_refresh_rotates_the_first_instance() {
        let mut calls = vec!["a", "b", "c"];
        let mut start = 0;
        let mut first = Vec::new();
        for _ in 0..4 {
            calls.sort();
            rotate_calls(&mut calls, &mut start);
            first.push(calls[0]);
        }
        assert_eq!(first, ["a", "b", "c", "a"]);
    }

    #[test]
    fn skipping_a_busy_lane_preserves_count_and_failure_history() {
        let id = "busy-lane-test";
        let rt = Runtimes::default();
        let now = std::time::Instant::now();
        set(&rt, id, Some(PlayerCount { online: 3, max: None }));
        record(&rt, id, Some(123), Err("previous failure".into()), now);
        apply_refresh(&rt, id, Some(123), Ok(None), now + UNRESPONSIVE_AFTER, true);
        assert_eq!(get(&rt, id), Some(PlayerCount { online: 3, max: None }));
        assert_eq!(unresponsive(&rt, id, Some(123), now + UNRESPONSIVE_AFTER), None);
        assert_eq!(rt.existing(id, |r| r.players.failure.as_ref().unwrap().1), Some(now));
    }

    #[test]
    fn a_module_reply_becomes_a_count_only_when_it_is_a_real_number() {
        assert_eq!(parse(&json!({ "success": true, "online": 3, "max": 20 })), Some(PlayerCount { online: 3, max: Some(20) }));
        assert_eq!(parse(&json!({ "online": 0 })), Some(PlayerCount { online: 0, max: None }));
        assert_eq!(parse(&json!({ "online": 2, "max": 0 })), Some(PlayerCount { online: 2, max: None }), "max 0 means unknown");
        for bad in [json!({ "success": false, "online": 3 }), json!({ "online": -1 }), json!({ "online": "3" }), json!({ "online": 1.5 }), json!({})] {
            assert_eq!(parse(&bad), None, "{bad}");
        }
        assert_eq!(serde_json::to_value(PlayerCount { online: 1, max: None }).unwrap(), json!({ "online": 1 }));
    }

    // PC 실사용: 팰월드 REST 포트 bind가 실패했는데 데몬은 "실행 중"만 보여 줘서 명령·접속자·종료가 모두 조용히 안 됐다
    #[test]
    fn a_server_that_keeps_failing_its_status_query_is_reported_unresponsive() {
        let id = "unresponsive-test";
        let rt = Runtimes::default();
        let pid = Some(100);
        let start = std::time::Instant::now();
        let refused = json!({ "success": false, "message": "connection refused" });
        // 막 켜진 서버는 아직 답하지 않는다: 바로 알리지 않는다
        record(&rt, id, pid, Err("connection refused".into()), start);
        assert_eq!(unresponsive(&rt, id, pid, start + std::time::Duration::from_secs(60)), None);
        record(&rt, id, pid, Ok(&refused), start + std::time::Duration::from_secs(60));
        let later = start + UNRESPONSIVE_AFTER;
        // PC 확인: 화면에는 떴는데 데몬 로그에 경고가 없었다. 경고를 남긴 질문 뒤에야 알린다
        assert_eq!(unresponsive(&rt, id, pid, later), None, "not yet logged");
        record(&rt, id, pid, Ok(&refused), later);
        assert_eq!(unresponsive(&rt, id, pid, later).as_deref(), Some("connection refused"));
        assert_eq!(silent_for(&rt, id, pid, later + std::time::Duration::from_secs(120)), Some((UNRESPONSIVE_AFTER + std::time::Duration::from_secs(120), "connection refused".to_string())));

        // 한 번이라도 답하면 지운다
        record(&rt, id, pid, Ok(&json!({ "success": true, "online": 0 })), later);
        assert_eq!(unresponsive(&rt, id, pid, later + UNRESPONSIVE_AFTER), None);

        // 꺼진 서버는 기억하지 않는다
        record(&rt, id, pid, Ok(&refused), later);
        forget(&rt, id);
        assert_eq!(unresponsive(&rt, id, pid, later + UNRESPONSIVE_AFTER * 2), None);
    }

    // 마인크래프트 enable-status=false면 핑이 늘 실패해 서버가 꺼질 때까지 거짓 경보가 떴다.
    // 모듈이 수를 모른다고 답하는 것(`{"success": true}`)은 답한 것이다
    #[test]
    fn a_server_that_answers_without_a_count_is_not_unresponsive() {
        let id = "answers-without-count-test";
        let rt = Runtimes::default();
        let start = std::time::Instant::now();
        record(&rt, id, Some(1), Err("timeout".into()), start);
        record(&rt, id, Some(1), Ok(&json!({ "success": true })), start + UNRESPONSIVE_AFTER);
        assert_eq!(unresponsive(&rt, id, Some(1), start + UNRESPONSIVE_AFTER * 2), None);
    }

    // 60초 사이에 끝난 재시작이 이전 프로세스의 실패 시각을 이어받아 곧바로 응답 없음으로 보였다
    #[test]
    fn a_restarted_server_does_not_inherit_the_old_process_failures() {
        let id = "restart-inherits-test";
        let rt = Runtimes::default();
        let start = std::time::Instant::now();
        record(&rt, id, Some(1), Err("timeout".into()), start);
        record(&rt, id, Some(1), Err("timeout".into()), start + UNRESPONSIVE_AFTER);
        assert!(unresponsive(&rt, id, Some(1), start + UNRESPONSIVE_AFTER).is_some());
        // 새 프로세스: 이전 기록은 보이지 않고, 새로 실패하면 그때부터 다시 센다
        assert_eq!(unresponsive(&rt, id, Some(2), start + UNRESPONSIVE_AFTER), None);
        record(&rt, id, Some(2), Err("timeout".into()), start + UNRESPONSIVE_AFTER);
        assert_eq!(unresponsive(&rt, id, Some(2), start + UNRESPONSIVE_AFTER + std::time::Duration::from_secs(60)), None);
    }
}
