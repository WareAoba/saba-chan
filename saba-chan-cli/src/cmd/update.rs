//! `update` — 사바쨩 자체 업데이트 (확인 → 받기 → 적용)
//!
//! 모듈·익스텐션만 바뀌면 데몬이 바로 적용한다. 데몬·GUI·CLI·업데이터가 끼면
//! `requires_updater`가 오고, 데몬이 업데이터를 띄운 뒤 스스로 꺼진다.
//! 그때 CLI도 바로 끝낸다 (실행 중인 CLI 파일은 교체되지 않으므로).

use crate::cli::UpdateCmd;
use crate::cmd::{coerce, split_pairs};
use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::{self, s};
use serde_json::{json, Map, Value};
use std::time::Duration;

pub async fn run(ctx: &Ctx, cmd: UpdateCmd) -> Result<()> {
    match cmd {
        UpdateCmd::Status => {
            let r = ctx.api.update_status().await?;
            // 사용자가 되돌려 고정한 사바쨩 (`GET /api/updates/versions`)
            let held = without_route(ctx.api.update_versions().await)?.as_ref().and_then(held_row);
            ctx.out.data(&r, |r| print_status(r, held));
            Ok(())
        }
        UpdateCmd::Check => {
            let spin = crate::progress::spinner(&t!("update.checking"));
            let r = ctx.api.update_check().await;
            spin.finish_and_clear();
            let r = r?;
            ctx.out.data(&r, |r| {
                print_status(r, None);
                if r.get("updates_available").and_then(Value::as_u64).unwrap_or(0) > 0 {
                    say!();
                    say!(
                        "{}",
                        output::dim("saba-chan-cli update download && saba-chan-cli update apply")
                    );
                }
            });
            Ok(())
        }
        UpdateCmd::Download { components } => download(ctx, &components).await,
        UpdateCmd::Apply { components } => apply(ctx, &components).await,
        UpdateCmd::Last { clear } => {
            if clear {
                let r = ctx.api.clear_update_last_result().await?;
                ctx.out.done(&t!("update.last_cleared"), &r);
                return Ok(());
            }
            let r = ctx.api.update_last_result(crate::i18n::lang()).await?;
            ctx.out.data(&r, |r| print_last(ctx, r));
            Ok(())
        }
        UpdateCmd::Integrity => {
            let spin = crate::progress::spinner(&t!("update.verifying"));
            let r = ctx.api.update_integrity().await;
            spin.finish_and_clear();
            let r = r?;
            ctx.out.data(&r, |r| {
                let comps = r
                    .get("components")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // 업데이터가 설치한 컴포넌트만 기록이 있다 (설치기로 처음 깐 것은 빠진다)
                if comps.is_empty() {
                    say!("{}", output::dim(&t!("update.integrity_empty")));
                    return;
                }
                let mut t = output::table(&[t!("col.name"), t!("col.state"), t!("col.what")]);
                for c in &comps {
                    let st = s(c, "status");
                    let mark = match st {
                        "Verified" => console::style(t!("update.int_verified")).green().to_string(),
                        "FileNotFound" => console::style(t!("update.int_missing")).yellow().to_string(),
                        "Tampered" => console::style(t!("update.int_changed")).red().to_string(),
                        "Error" => console::style(t!("update.int_error")).red().to_string(),
                        other => output::dim(other),
                    };
                    let mut what = s(c, "message").to_string();
                    if let Some(f) = c
                        .get("file_path")
                        .and_then(Value::as_str)
                        .filter(|f| !f.is_empty() && !what.contains(*f))
                    {
                        what = format!("{} ({})", what, f);
                    }
                    let name = if s(c, "display_name").is_empty() {
                        s(c, "component")
                    } else {
                        s(c, "display_name")
                    };
                    t.add_row(vec![name.to_string(), mark, what]);
                }
                output::print_table(t);
                say!();
                say!("{}", integrity_summary(r));
            });
            Ok(())
        }
        UpdateCmd::Repair => repair(ctx).await,
        UpdateCmd::Rollback => rollback(ctx).await,
        UpdateCmd::Versions { name } => versions(ctx, &name).await,
        UpdateCmd::Pin { name, version } => pin(ctx, &name, &version).await,
        UpdateCmd::Unpin { name } => unpin(ctx, &name).await,
        UpdateCmd::Config { pairs } => config(ctx, &pairs).await,
    }
}

fn names(items: &[Value]) -> String {
    items.iter().map(component_name).collect::<Vec<_>>().join(", ")
}

/// `update repair`: 데몬이 점검하고, 바뀌었거나 없어진 구성요소만 지금 판 그대로 다시 받아 덮는다.
/// 데몬·GUI·업데이터가 끼면 업데이트와 같은 길(다시 시작을 묻고 업데이터)로 간다
async fn repair(ctx: &Ctx) -> Result<()> {
    let spin = crate::progress::spinner(&t!("update.repair_checking"));
    let plan = ctx.api.update_repair_plan().await;
    spin.finish_and_clear();
    let plan = plan.map_err(older_daemon)?;
    let list = |key: &str| plan.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let (todo, unavailable) = (list("repair"), list("unavailable"));
    if !ctx.out.json {
        say!("{}", integrity_summary(&plan));
    }
    for u in &unavailable {
        ctx.out.warn(&t!("update.repair_unavailable", name = component_name(u)));
    }
    if todo.is_empty() {
        if !unavailable.is_empty() {
            return Err(crate::error::CliError::Partial { message: t!("update.repair_failed"), data: plan }.into());
        }
        ctx.out.data(&plan, |_| say!("{}", t!("update.nothing_to_repair")));
        return Ok(());
    }
    if !ctx.out.json {
        say!("{}", t!("update.repair_list", list = names(&todo)));
    }
    // 받는 동안 받기 시작한 구성요소를 한 줄씩 알린다 (진행률에 잡히지 않을 만큼 빨리 받은 것은 끝난 뒤에)
    let mut shown: Vec<String> = Vec::new();
    let show = |key: &str, shown: &mut Vec<String>| {
        if let Some(item) = todo.iter().find(|i| s(i, "component") == key).filter(|_| !shown.iter().any(|k| k == key)) {
            shown.push(key.to_string());
            if !ctx.out.json {
                say!("{}  {} {}", t!("update.downloading"), component_name(item), s(item, "installed"));
            }
        }
    };
    let r = follow_progress(&ctx.api, ctx.api.update_repair(), |p| show(s(p, "component"), &mut shown)).await;
    let r = crate::client::partial(r)?;
    for key in r.get("repaired").and_then(Value::as_array).into_iter().flatten().chain(r.get("needs_updater").and_then(Value::as_array).into_iter().flatten()) {
        show(key.as_str().unwrap_or_default(), &mut shown);
    }
    for e in r.get("errors").and_then(Value::as_array).into_iter().flatten() {
        ctx.out.warn(&output::show(e));
    }
    if r.get("requires_updater").and_then(Value::as_bool) == Some(true) {
        return hand_to_updater(ctx, r).await;
    }
    let repaired: Vec<Value> = r
        .get("repaired")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|k| todo.iter().find(|i| i.get("component") == Some(k)).cloned())
        .collect();
    let failed = r.get("errors").and_then(Value::as_array).is_some_and(|e| !e.is_empty()) || !unavailable.is_empty();
    if !(repaired.is_empty() || failed && ctx.out.json) {
        ctx.out.done(&t!("update.repaired", list = names(&repaired)), &r);
    }
    if failed {
        return Err(crate::error::CliError::Partial { message: t!("update.repair_failed"), data: r }.into());
    }
    Ok(())
}

/// 라우트가 없는 옛 데몬(업데이트 도중 CLI만 먼저 바뀌고 코어는 다시 시작을 기다릴 때)의 404를 데몬을 먼저 업데이트하라는 안내로 바꾼다
fn older_daemon(e: anyhow::Error) -> anyhow::Error {
    match e.downcast::<crate::error::CliError>() {
        Ok(crate::error::CliError::Api { status: 404, code, body, .. }) => {
            crate::error::CliError::Api { status: 404, code, message: t!("update.daemon_too_old"), body }.into()
        }
        Ok(other) => other.into(),
        Err(e) => e,
    }
}

/// `정상 9 · 바뀜/읽기 실패 1 · 파일 없음 1` (`update integrity`와 같은 줄)
fn integrity_summary(r: &Value) -> String {
    t!(
        "update.integrity_summary",
        verified = output::show(r.get("verified").unwrap_or(&Value::Null)),
        failed = output::show(r.get("failed").unwrap_or(&Value::Null)),
        skipped = output::show(r.get("skipped").unwrap_or(&Value::Null))
    )
}

/// 라우트가 없는 옛 데몬(404)이면 None. 다른 오류는 그대로
fn without_route(r: Result<Value>) -> Result<Option<Value>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) => match e.downcast::<crate::error::CliError>() {
            Ok(crate::error::CliError::Api { status: 404, .. }) => Ok(None),
            Ok(other) => Err(other.into()),
            Err(e) => Err(e),
        },
    }
}

/// 사용자가 되돌려 고정했으면 상태 표의 사바쨩 줄 (이름·지금·최신·고정). 고정이 아니면 None
fn held_row(v: &Value) -> Option<Vec<String>> {
    let until = v.get("held_until_newer_than").and_then(Value::as_str)?;
    Some(vec![
        t!("update.status_app"),
        output::show(v.get("installed").unwrap_or(&Value::Null)),
        output::show(v.get("latest").unwrap_or(&Value::Null)),
        output::dim(&t!("update.status_pinned", until = until)),
    ])
}

/// 되돌릴 수 있는 판을 알리는 줄. 남긴 판이 없으면 None
fn rollback_offer(r: &Value) -> Option<String> {
    (r.get("available").and_then(Value::as_bool) == Some(true)).then(|| {
        t!("update.rollback_available", version = s(r, "version"), current = s(r, "current"), at = local_time(s(r, "updated_at")))
    })
}

/// 되돌려도 새 판으로 남아 돌아갈 판에서 읽히지 않을 모듈·익스텐션을 알리는 줄 (데몬의 `needs_newer_core`). 없으면 None
fn rollback_addons_warning(r: &Value) -> Option<String> {
    let addons: Vec<Value> = r.get("needs_newer_core").and_then(Value::as_array)?.iter().map(|k| json!({ "component": k })).collect();
    (!addons.is_empty()).then(|| t!("update.rollback_addons", version = s(r, "version"), list = names(&addons)))
}

/// `update rollback`: 데몬이 업데이터를 띄워 직전 판으로 되돌린다 (데몬은 꺼지고 되돌린 뒤 다시 켜진다)
async fn rollback(ctx: &Ctx) -> Result<()> {
    let info = ctx.api.update_rollback_info().await.map_err(older_daemon)?;
    let Some(offer) = rollback_offer(&info) else {
        ctx.out.data(&info, |_| say!("{}", t!("update.no_rollback")));
        return Ok(());
    };
    if !ctx.out.json {
        say!("{}", offer);
    }
    if let Some(warning) = rollback_addons_warning(&info) {
        ctx.out.warn(&warning);
    }
    ctx.ask.ensure(&t!("update.rollback_confirm", version = s(&info, "version")))?;
    // 되돌린 뒤 데몬을 다시 띄우게 한다 (GUI 없이 쓰는 PC도 있다)
    let relaunch: Vec<String> = crate::bootstrap::daemon_binary()
        .map(|p| vec![p.display().to_string(), "--spawned".to_string()])
        .unwrap_or_default();
    let spin = crate::progress::spinner(&t!("update.rolling_back"));
    let r = ctx.api.update_rollback(&relaunch).await;
    spin.finish_and_clear();
    let r = r?;
    ctx.out.done(&t!("update.rollback_launched"), &r);
    ctx.out.hint(&t!("update.rollback_after"));
    // 이 셸은 되돌리는 CLI 파일로 떠 있고 데몬도 내려간다: 셸 안에서도 여기서 끝낸다
    output::flush();
    std::process::exit(0);
}

/// `update versions|pin|unpin`이 받는 이름(모듈 이름·익스텐션 id, 또는 키 `module-…`·`ext-…`)의 키와 보일 이름 ("마인크래프트 모듈")
async fn addon_target(ctx: &Ctx, arg: &str) -> Result<(String, String)> {
    let modules = ctx.api.modules().await?;
    for m in modules.get("modules").and_then(Value::as_array).into_iter().flatten() {
        let name = s(m, "name");
        if !name.is_empty() && (arg == name || arg.strip_prefix("module-") == Some(name)) {
            let shown = if s(m, "display_name").is_empty() { name } else { s(m, "display_name") };
            return Ok((format!("module-{name}"), t!("update.name_module", name = shown)));
        }
    }
    let extensions = ctx.api.extensions().await?;
    for e in extensions.get("extensions").and_then(Value::as_array).into_iter().flatten() {
        let id = s(e, "id");
        if !id.is_empty() && (arg == id || arg.strip_prefix("ext-") == Some(id)) {
            let shown = if s(e, "name").is_empty() { id } else { s(e, "name") };
            return Ok((format!("ext-{id}"), t!("update.name_extension", name = shown)));
        }
    }
    Err(crate::error::usage(t!("update.not_an_addon", name = arg)))
}

/// 판 목록의 줄: 판과 표시(설치됨 · 최신, 내려짐), 뺀 판 안내
fn version_lines(r: &Value) -> Vec<String> {
    let mut lines: Vec<String> = r
        .get("versions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|v| {
            let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
            let marks: Vec<String> = if flag("yanked") {
                vec![t!("update.version_yanked")]
            } else {
                [(flag("installed"), t!("update.current")), (flag("latest"), t!("update.latest"))].into_iter().filter(|(on, _)| *on).map(|(_, m)| m).collect()
            };
            format!("  {}  {}", s(v, "version"), marks.join(" · ")).trim_end().to_string()
        })
        .collect();
    if lines.is_empty() {
        lines.push(t!("update.versions_none"));
    }
    let excluded: Vec<&str> = r.get("excluded").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if !excluded.is_empty() {
        lines.push(t!("update.versions_excluded", n = excluded.len(), list = excluded.join(", ")));
    }
    lines
}

/// `update versions <이름>`: 이 PC의 사바쨩으로 돌아가는 판 (데몬이 서명을 확인한 것)
async fn versions(ctx: &Ctx, arg: &str) -> Result<()> {
    let (key, name) = addon_target(ctx, arg).await?;
    let r = ctx.api.addon_versions(&key).await.map_err(older_daemon)?;
    ctx.out.data(&r, |r| {
        say!("{}", t!("update.versions_title", name = name, core = s(r, "core")));
        for line in version_lines(r) {
            say!("{}", line);
        }
    });
    Ok(())
}

/// 판 목록에서 고른 판이 고를 수 없는 까닭. 고를 수 있으면 None
fn unpickable(list: &Value, version: &str, arg: &str) -> Option<String> {
    let row = list.get("versions").and_then(Value::as_array).into_iter().flatten().find(|v| s(v, "version") == version);
    match row {
        Some(v) if v.get("yanked").and_then(Value::as_bool) != Some(true) => None,
        Some(_) => Some(t!("update.pin_yanked", version = version, arg = arg)),
        None => Some(t!("update.pin_unavailable", version = version, arg = arg)),
    }
}

/// 판 바꾸기의 결과 줄: 바꿨으면 `done`, 켜진 서버를 기다리면 기다리는 까닭
fn switch_outcome(r: &Value, done: String) -> String {
    if s(r, "state") != "waiting" {
        return done;
    }
    let servers: Vec<&str> = r.get("waiting_for").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if servers.is_empty() {
        t!("update.pin_waiting_busy", version = s(r, "version"))
    } else {
        t!("update.pin_waiting", servers = servers.join(", "), version = s(r, "version"))
    }
}

/// 판 목록의 가장 새 판 (`latest` 줄): 데몬이 고정을 풀 기준(`until_newer_than`)으로 삼고, 고정 풀기가 바꿀 판
fn newest(list: &Value) -> Option<String> {
    let mut rows = list.get("versions").and_then(Value::as_array).into_iter().flatten();
    rows.find(|v| v.get("latest").and_then(Value::as_bool) == Some(true)).map(|v| s(v, "version").to_string())
}

/// 고정 확인 문장: 설치된 판에서 고른 판으로 바꾸고, 지금 가장 새 판보다 새 판이 나올 때까지 둔다
fn pin_question(list: &Value, name: &str, version: &str) -> String {
    let until = newest(list).unwrap_or_else(|| version.to_string());
    t!("update.pin_confirm", name = name, from = s(list, "installed"), version = version, until = until)
}

/// `update pin <이름> <판>`: 묻고, 데몬이 받아 바꾸고 고정한다
async fn pin(ctx: &Ctx, arg: &str, version: &str) -> Result<()> {
    let (key, name) = addon_target(ctx, arg).await?;
    let list = ctx.api.addon_versions(&key).await.map_err(older_daemon)?;
    if let Some(why) = unpickable(&list, version, arg) {
        return Err(crate::error::usage(why));
    }
    ctx.ask.ensure(&pin_question(&list, &name, version))?;
    let spin = crate::progress::spinner(&format!("{} {} {}", t!("update.downloading"), key, version));
    let r = ctx.api.addon_pin(&key, version).await;
    spin.finish_and_clear();
    let r = r?;
    ctx.out.done(&switch_outcome(&r, t!("update.pinned_done", name = name, version = version)), &r);
    Ok(())
}

/// `update unpin <이름>`: 묻고, 고정을 풀고 가장 새 판으로 바로 바꾼다
async fn unpin(ctx: &Ctx, arg: &str) -> Result<()> {
    let (key, name) = addon_target(ctx, arg).await?;
    let list = ctx.api.addon_versions(&key).await.map_err(older_daemon)?;
    let newest = newest(&list).ok_or_else(|| crate::error::usage(t!("update.versions_none")))?;
    ctx.ask.ensure(&t!("update.unpin_confirm", name = name, version = newest))?;
    let spin = crate::progress::spinner(&format!("{} {} {}", t!("update.downloading"), key, newest));
    let r = ctx.api.addon_unpin(&key).await;
    spin.finish_and_clear();
    let r = r?;
    let version = s(&r, "version").to_string();
    ctx.out.done(&switch_outcome(&r, t!("update.unpinned_done", name = name, version = version)), &r);
    Ok(())
}

/// 상태 표. `held`는 사용자가 되돌려 고정한 사바쨩 줄 (`held_row`)
fn print_status(r: &Value, held: Option<Vec<String>>) {
    let comps = r
        .get("components")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if comps.is_empty() {
        say!("{}", output::dim(&t!("update.not_checked")));
    }
    let mut t = output::table(&[
        t!("col.name"),
        t!("update.current"),
        t!("update.latest"),
        t!("col.state"),
    ]);
    for c in &comps {
        // 사용자가 고른 판은 그 판보다 새 판이 나올 때까지 그대로 둔다
        let pinned = c.get("pinned").filter(|p| p.is_object()).map(|p| output::dim(&t!("update.status_pinned", until = s(p, "until_newer_than"))));
        let state = pinned.unwrap_or_else(|| match component_state(c) {
            ComponentState::Ready => console::style(t!("update.ready")).cyan().to_string(),
            ComponentState::Update => console::style(t!("common.update_available")).yellow().to_string(),
            ComponentState::Reinstall => console::style(t!("update.reinstall_official")).yellow().to_string(),
            ComponentState::NotInstalled => output::dim(&t!("update.not_installed")),
            ComponentState::Latest => output::dim(&t!("update.up_to_date")),
        });
        t.add_row(vec![
            component_name(c),
            output::show(c.get("current_version").unwrap_or(&Value::Null)),
            output::show(c.get("latest_version").unwrap_or(&Value::Null)),
            state,
        ]);
    }
    let has_held = held.is_some();
    if let Some(row) = held {
        t.add_row(row);
    }
    if !comps.is_empty() || has_held {
        output::print_table(t);
    }
    let err = s(r, "error");
    if !err.is_empty() {
        tell!("{} {}", console::style("!").yellow().bold(), err);
    }
    if let Some(at) = r.get("last_check").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        say!("{}", output::dim(&t!("update.last_check", at = local_time(at))));
    }
}

#[derive(Debug, PartialEq)]
enum ComponentState {
    Ready,
    Update,
    /// 버전은 같지만 공식 카탈로그 판이 아니라 다시 받는다 (업데이터 `reinstall_from_catalog`)
    Reinstall,
    NotInstalled,
    Latest,
}

fn component_state(c: &Value) -> ComponentState {
    let flag = |k: &str| c.get(k).and_then(Value::as_bool) == Some(true);
    if flag("downloaded") {
        ComponentState::Ready
    } else if !flag("installed") {
        ComponentState::NotInstalled
    } else if flag("update_available") && !s(c, "current_version").is_empty() && s(c, "current_version") == s(c, "latest_version") {
        ComponentState::Reinstall
    } else if flag("update_available") {
        ComponentState::Update
    } else {
        ComponentState::Latest
    }
}

/// 모듈·익스텐션은 사용자 언어로 "palworld 모듈", 나머지는 데몬이 준 이름
fn component_name(c: &Value) -> String {
    let key = s(c, "component");
    if let Some(id) = key.strip_prefix("module-") {
        return t!("update.name_module", name = id);
    }
    if let Some(id) = key.strip_prefix("ext-") {
        return t!("update.name_extension", name = id);
    }
    if s(c, "display_name").is_empty() { key } else { s(c, "display_name") }.to_string()
}

/// RFC 3339 시각을 이 PC 시간대의 `2026-11-08 18:03`으로. 읽지 못하면 그대로
fn local_time(at: &str) -> String {
    saba_chan_updater_lib::timestamp::parse_rfc3339(at)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string())
}

/// 받기 결과의 실패들. 구성요소를 고르지 않은 받기는 실패해도 `errors` 없이 `{ok:false, error}`만 온다
fn download_errors(r: &Value) -> Vec<String> {
    let mut errors: Vec<String> = r
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|e| {
            if e.is_string() {
                output::show(e)
            } else {
                format!("{}: {}", s(e, "component"), s(e, "error"))
            }
        })
        .collect();
    if errors.is_empty() && r.get("success").and_then(Value::as_bool) == Some(false) {
        errors.push(match s(r, "error") {
            "" => t!("update.download_failed"),
            e => e.to_string(),
        });
    }
    errors
}

/// 하나도 받지 못한 답(502 `{success: false, error}`)도 일부만 받은 답처럼 읽는다 (`download_errors`가 그 문구를 보인다)
fn whole_failure(r: Result<Value>) -> Result<Value> {
    match r {
        Err(e) => match e.downcast::<crate::error::CliError>() {
            Ok(crate::error::CliError::Api { status: 502, body, .. }) if body.is_object() => Ok(body),
            Ok(other) => Err(other.into()),
            Err(e) => Err(e),
        },
        ok => ok,
    }
}

/// `req`(받기·고치기)가 끝날 때까지 이 PC 데몬이 내는 받기 진행(`update.progress`)을 `on`에 넘긴다.
/// 이벤트 스트림에 붙지 못했거나 끊기면 진행 없이 끝을 기다린다
async fn follow_progress<T>(api: &crate::client::Api, req: impl std::future::Future<Output = T>, mut on: impl FnMut(&Value)) -> T {
    let mut events = api.local_events().await.ok();
    tokio::pin!(req);
    loop {
        let next = async {
            match events.as_mut() {
                Some(stream) => stream.next().await,
                None => std::future::pending().await,
            }
        };
        let ended = tokio::select! {
            r = &mut req => return r,
            event = next => match event {
                Ok(Some(e)) => {
                    if e.kind == "update.progress" {
                        on(&e.data);
                    }
                    false
                }
                _ => true,
            },
        };
        if ended {
            events = None;
        }
    }
}

async fn download(ctx: &Ctx, components: &[String]) -> Result<()> {
    let bar = crate::progress::bytes_bar(&t!("update.downloading"));
    let r = follow_progress(&ctx.api, ctx.api.update_download(components), |p| {
        if !p.get("active").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }
        if let Some(total) = p.get("totalBytes").and_then(Value::as_u64).filter(|t| *t > 0) {
            bar.set_length(total);
        }
        bar.set_position(p.get("bytesReceived").and_then(Value::as_u64).unwrap_or(0));
        let c = s(p, "component");
        if !c.is_empty() {
            bar.set_message(c.to_string());
        }
    })
    .await;
    bar.finish_and_clear();
    let r = crate::client::partial(whole_failure(r))?;
    let errors = download_errors(&r);
    for e in &errors {
        ctx.out.warn(e);
    }
    let n = r.get("downloaded").and_then(Value::as_array).map_or(0, |a| a.len());
    if !errors.is_empty() {
        // 일부만 받았으면 받은 것은 사람에게 알리고 실패로 끝낸다 (--json은 오류 문서 하나에 결과를 싣는다)
        if n > 0 && !ctx.out.json {
            ctx.out.done(&t!("update.downloaded", n = n), &r);
        }
        return Err(crate::error::CliError::Partial { message: t!("update.download_failed"), data: r }.into());
    }
    ctx.out.done(&t!("update.downloaded", n = n), &r);
    if n > 0 {
        ctx.out.hint("saba-chan-cli update apply");
    }
    Ok(())
}

/// 업데이터 없이 끝난 적용의 결과: (알릴 문구, 실패 여부). 오류가 있으면 일부만 적용됐어도 실패다
fn apply_outcome(r: &Value) -> (Option<String>, bool) {
    let applied: Vec<String> = r
        .get("applied")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(output::show)
        .collect();
    let failed = r.get("errors").and_then(Value::as_array).is_some_and(|e| !e.is_empty());
    let done = if !applied.is_empty() {
        Some(t!("update.applied", list = applied.join(", ")))
    } else if failed {
        None
    } else {
        Some(t!("update.nothing_to_apply"))
    };
    (done, failed)
}

async fn apply(ctx: &Ctx, components: &[String]) -> Result<()> {
    let spin = crate::progress::spinner(&t!("update.applying"));
    let r = ctx.api.update_apply(components).await;
    spin.finish_and_clear();
    let r = crate::client::partial(r)?;
    for e in r.get("errors").and_then(Value::as_array).into_iter().flatten() {
        ctx.out.warn(&output::show(e));
    }
    if r.get("requires_updater").and_then(Value::as_bool) != Some(true) {
        let (done, failed) = apply_outcome(&r);
        if failed {
            // 일부 적용은 사람에게만 따로 알리고, --json은 오류 문서 하나에 결과를 싣는다
            if let Some(msg) = done.filter(|_| !ctx.out.json) {
                ctx.out.done(&msg, &r);
            }
            return Err(crate::error::CliError::Partial { message: t!("update.apply_failed"), data: r }.into());
        }
        if let Some(msg) = done {
            ctx.out.done(&msg, &r);
        }
        return Ok(());
    }
    hand_to_updater(ctx, r).await
}

/// 데몬·GUI·업데이터가 낀 적용(`requires_updater`): 다시 시작을 묻고 데몬에 업데이터를 띄우게 한 뒤, 다시 뜬 데몬의 결과를 보이고 끝낸다
async fn hand_to_updater(ctx: &Ctx, r: Value) -> Result<()> {
    // 실패한 구성요소가 있어도 코어 업데이트는 막지 않는다 (GUI와 같다): 알리고 종료 코드로 실패를 남긴다
    let (_, failed) = apply_outcome(&r);
    if failed {
        ctx.out.warn(&t!("update.apply_failed"));
    }
    let list: Vec<String> = r
        .get("needs_updater")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(output::show)
        .collect();
    ctx.ask.ensure(&t!("update.confirm_restart", list = list.join(", ")))?;
    // 적용 뒤 데몬을 다시 띄우게 한다 (GUI 없이 쓰는 PC도 있다)
    let relaunch: Vec<String> = crate::bootstrap::daemon_binary()
        .map(|p| vec![p.display().to_string(), "--spawned".to_string()])
        .unwrap_or_default();
    // 적용 전 결과를 기억해 두어야 업데이터가 남긴 새 결과를 가려낸다
    let before = ctx.api.update_last_result(crate::i18n::lang()).await.ok().and_then(|l| result_stamp(&l));
    let launched = ctx.api.launch_updater(&relaunch).await?;
    if !ctx.out.json {
        ctx.out.done(&t!("update.updater_launched"), &Value::Null);
    }
    // 데몬이 다시 뜨면 결과와 패치노트를 바로 보인다 (GUI 없는 PC). 실행 중인 CLI 파일은 업데이터가 비켜 두고 바꾼다
    let last = wait_for_result(ctx, before.as_deref()).await;
    if let Some(l) = last.as_ref().filter(|_| !ctx.out.json) {
        print_last(ctx, l);
    }
    let code = match apply_result(&r, &launched, last.as_ref(), failed) {
        Ok(v) => {
            if ctx.out.json {
                ctx.out.data(&v, |_| {});
            }
            0
        }
        Err(e) => {
            ctx.out.error(&e);
            if last.is_none() {
                ctx.out.hint(&t!("update.after_hint"));
            }
            e.exit_code()
        }
    };
    // 이 셸은 옛 CLI 파일로 떠 있으니 셸 안에서도 여기서 끝낸다
    output::flush();
    std::process::exit(code);
}

/// 적용·실행·새 결과를 하나로. 구성요소 실패, 업데이터 실패, 시간 초과는 그 내용을 실은 오류다
fn apply_result(apply: &Value, launch: &Value, last: Option<&Value>, failed: bool) -> std::result::Result<Value, crate::error::CliError> {
    let data = json!({ "apply": apply, "launch": launch, "last": last });
    let message = match last {
        None => t!("update.result_timeout"),
        Some(l) if failed || l.pointer("/result/success").and_then(Value::as_bool) != Some(true) => t!("update.apply_failed"),
        Some(_) => return Ok(data),
    };
    Err(crate::error::CliError::Partial { message, data })
}

/// 업데이터가 적용하고 데몬을 다시 띄우기까지 기다리는 최대 시간
const APPLY_WAIT: Duration = Duration::from_secs(15 * 60);

async fn config(ctx: &Ctx, pairs: &[String]) -> Result<()> {
    if pairs.is_empty() {
        let r = ctx.api.update_config().await?;
        let cfg = r.get("config").cloned().unwrap_or(Value::Null);
        ctx.out.data(&cfg, |c| {
            let mut rows = Vec::new();
            crate::cmd::flatten(c, "", &mut rows);
            output::print_kv(
                &rows
                    .iter()
                    .map(|(k, v)| (k.clone(), output::show(v)))
                    .collect::<Vec<_>>(),
            );
        });
        return Ok(());
    }
    // 값의 형식은 지금 값을 따른다 (못 읽으면 추측한다: 데몬이 틀린 형식을 거절한다)
    let current = ctx
        .api
        .update_config()
        .await
        .ok()
        .and_then(|r| r.get("config").cloned());
    let patch = config_patch(current.as_ref(), pairs)?;
    let r = ctx.api.save_update_config(Value::Object(patch)).await?;
    ctx.out.done(&t!("update.config_saved"), &r);
    Ok(())
}

/// `update config KEY=VALUE`를 데몬에 보낼 값으로. 앱에서 바꿀 수 없는 키(데몬이 관리하는 상태, 예전 GitHub 설정 등)는 막고,
/// 값은 지금 값의 형식에 맞춘다 (`config set`과 같은 규칙: `auto_apply=off`는 거짓)
fn config_patch(current: Option<&Value>, pairs: &[String]) -> Result<Map<String, Value>> {
    let settable = saba_chan_updater_lib::SETTABLE_CONFIG_KEYS;
    let mut patch = Map::new();
    for (k, raw) in split_pairs(pairs)? {
        if !settable.contains(&k.as_str()) {
            return Err(crate::error::usage(t!(
                "update.unknown_key",
                key = k,
                keys = settable.join(", ")
            )));
        }
        // 주소·채널은 숫자처럼 보여도 문자열이다
        let v = match k.as_str() {
            "relay_url" | "channel" => Value::String(raw),
            _ => coerce(&raw, current.and_then(|c| c.get(&k)))?,
        };
        patch.insert(k, v);
    }
    Ok(patch)
}

/// `update last`와 적용 뒤 기다리기가 함께 쓰는 결과 표시: 줄 + 앱 언어 패치노트
fn print_last(ctx: &Ctx, r: &Value) {
    let rows = last_rows(r);
    if rows.is_empty() {
        say!("{}", output::dim(&t!("update.no_last")));
        return;
    }
    output::print_kv(&rows);
    // 패치노트는 GUI처럼 앱 언어로 (없으면 데몬이 영어·한국어 순으로 고른다)
    if let Some(notes) = r.get("notes").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) {
        say!();
        output::heading(&t!("update.notes"));
        say!("{}", notes.trim_end());
    }
    // 이미 확인한 결과(GUI가 패치노트를 열었다)는 확인 안내를 하지 않는다
    if r.get("acknowledged").and_then(Value::as_bool) != Some(true) {
        ctx.out.hint("saba-chan-cli update last --clear");
    }
}

/// 결과의 시각. 업데이터가 남긴 결과마다 다르므로 적용 전 결과와 새 결과를 가른다
fn result_stamp(r: &Value) -> Option<String> {
    r.get("result").and_then(|v| v.get("timestamp")).and_then(Value::as_str).map(str::to_string)
}

fn is_new_result(before: Option<&str>, r: &Value) -> bool {
    result_stamp(r).is_some_and(|t| before != Some(t.as_str()))
}

/// 업데이터가 끝나고 데몬이 다시 떠서 새 결과를 줄 때까지 기다린다. 그 사이 데몬이 꺼져 있는 오류는 기다림의 일부다
async fn wait_for_result(ctx: &Ctx, before: Option<&str>) -> Option<Value> {
    let spin = crate::progress::spinner(&t!("update.waiting_result"));
    let deadline = tokio::time::Instant::now() + APPLY_WAIT;
    let mut found = None;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Ok(r) = ctx.api.update_last_result(crate::i18n::lang()).await {
            if is_new_result(before, &r) {
                found = Some(r);
                break;
            }
        }
    }
    spin.finish_and_clear();
    found
}

/// 마지막 적용 결과 (`{result: {timestamp, success, updated_components, failed, message}, version}`). 결과가 없으면 빈 목록
fn last_rows(r: &Value) -> Vec<(String, String)> {
    let Some(res) = r.get("result").filter(|v| v.is_object()) else {
        return Vec::new();
    };
    let list = |key: &str| -> Vec<String> {
        res.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
    };
    let ok = res.get("success").and_then(Value::as_bool) == Some(true);
    let mut rows = Vec::new();
    // 사용자 되돌리기는 릴리즈가 아니라 돌아간 판(`version`)과 그 전 판(`replaced_by`)을 보인다
    let reverted = s(res, "result") == "reverted";
    if let Some(v) = if reverted { res.get("version") } else { r.get("version") }.and_then(Value::as_str) {
        rows.push((t!("col.version"), v.to_string()));
    }
    rows.push((
        t!("update.result"),
        if ok { console::style(t!("update.result_ok")).green().to_string() } else { console::style(t!("update.result_failed")).red().to_string() },
    ));
    rows.push((t!("update.when"), s(res, "timestamp").to_string()));
    let updated = list("updated_components");
    if !updated.is_empty() {
        rows.push((t!("update.updated"), updated.join(", ")));
    }
    for f in list("failed") {
        rows.push((t!("update.failed_one"), console::style(f).red().to_string()));
    }
    if reverted {
        rows.push((t!("col.what"), t!("update.last_reverted", version = s(res, "version"), from = s(res, "replaced_by"))));
    }
    // 다 되돌리지 못했으면 원문에 되살리는 차례가 있다
    if let Some(m) = res.get("message").and_then(Value::as_str).filter(|m| !(m.is_empty() || reverted && ok)) {
        rows.push((t!("col.what"), m.to_string()));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 업데이트 설정도 지금 값의 형식을 따르고, 데몬이 관리하는 상태 키는 저장 전에 막는다
    #[test]
    fn update_config_values_follow_the_current_type() {
        let current = json!({ "enabled": true, "auto_apply": true, "channel": "stable", "relay_url": null, "failed_release": null });
        let pairs = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let patch = config_patch(Some(&current), &pairs(&["auto_apply=off", "enabled=1", "channel=1"])).unwrap();
        assert_eq!(Value::Object(patch), json!({ "auto_apply": false, "enabled": true, "channel": "1" }));
        assert!(config_patch(Some(&current), &pairs(&["auto_apply=maybe"])).is_err());
        for key in ["failed_release", "user_held", "live_update_migrated", "source"] {
            assert!(config_patch(Some(&current), &pairs(&[&format!("{key}=x")])).is_err(), "{key}");
        }
    }

    /// 이벤트 스트림에 받기 진행 두 건을 흘리고, 받기 요청에는 잠깐 뒤에 답하는 가짜 데몬
    async fn daemon_that_reports_progress() -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let json = |body: Value| format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.to_string().len(), body);
                    if head.starts_with("GET /health") {
                        use hmac::{Hmac, KeyInit, Mac};
                        let challenge = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("x-saba-challenge:").map(|v| v.trim().to_string()));
                        let token = std::fs::read_to_string(saba_chan_updater_lib::constants::token_file_path()).unwrap_or_default();
                        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(token.trim().as_bytes()).unwrap();
                        mac.update(challenge.unwrap_or_default().as_bytes());
                        let _ = sock.write_all(json(json!({ "ok": true, "proof": hex::encode(mac.finalize().into_bytes()) })).as_bytes()).await;
                    } else if head.starts_with("GET /api/events") {
                        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n").await;
                        for (got, active) in [(512, true), (0, false)] {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let data = json!({ "component": "gui", "active": active, "bytesReceived": got, "totalBytes": 1024, "percent": 50 });
                            let _ = sock.write_all(format!("event: update.progress\ndata: {data}\n\n").as_bytes()).await;
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    } else if head.starts_with("POST /api/updates/download") {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        let _ = sock.write_all(json(json!({ "success": true, "downloaded": ["gui"], "count": 1 })).as_bytes()).await;
                    }
                });
            }
        });
        port
    }

    /// 받는 동안의 진행은 묻지 않고 데몬의 `update.progress` 이벤트로 받는다
    #[tokio::test]
    async fn a_download_follows_the_progress_events_of_the_daemon() {
        let api = crate::client::Api::new(daemon_that_reports_progress().await, None);
        let mut heard = Vec::new();
        let answer = follow_progress(&api, api.update_download(&["gui".to_string()]), |p| heard.push(p.clone())).await.unwrap();
        assert_eq!(answer["count"], 1);
        assert_eq!(heard.iter().map(|p| (p["bytesReceived"].clone(), p["active"].clone())).collect::<Vec<_>>(), [(json!(512), json!(true)), (json!(0), json!(false))]);
    }

    /// 고르지 않은 받기가 실패하면 `errors` 없이 `{ok:false, error}`만 온다: 0개 받음으로 끝내지 않는다 (cloud-review-426 P2)
    #[test]
    fn a_failed_full_download_is_a_failure() {
        assert_eq!(download_errors(&json!({ "success": false, "error": "net down" })), vec!["net down".to_string()]);
        assert_eq!(download_errors(&json!({ "success": false })).len(), 1);
        assert!(download_errors(&json!({ "success": true, "downloaded": [], "count": 0 })).is_empty());
        assert_eq!(
            download_errors(&json!({ "success": false, "errors": [{ "component": "gui", "error": "x" }] })),
            vec!["gui: x".to_string()]
        );
    }

    #[test]
    fn same_version_updates_read_as_official_reinstall_and_missing_parts_as_not_installed() {
        let c = |installed: bool, avail: bool, cur: &str, latest: &str| {
            json!({"installed": installed, "update_available": avail, "current_version": cur, "latest_version": latest})
        };
        assert_eq!(component_state(&c(true, true, "0.1.12", "0.1.12")), ComponentState::Reinstall);
        assert_eq!(component_state(&c(true, true, "0.1.11", "0.1.12")), ComponentState::Update);
        assert_eq!(component_state(&c(false, true, "", "0.1.13")), ComponentState::NotInstalled);
        assert_eq!(component_state(&c(true, false, "0.1.13", "0.1.13")), ComponentState::Latest);
        assert_eq!(local_time("not a time"), "not a time");
        assert!(!local_time("2026-11-08T09:03:53Z").contains('T'));
        assert_eq!(
            local_time("2026-11-08T18:03:53+09:00"),
            local_time("2026-11-08T09:03:53Z")
        );
        for invalid in [
            "2026-11-08T09:03:53",
            "2026-11-08T09:03:53Z[UTC]",
            "2026-02-29T09:03:53Z",
        ] {
            assert_eq!(local_time(invalid), invalid);
        }
    }

    #[test]
    fn modules_and_extensions_are_named_in_the_users_language() {
        crate::i18n::init("en");
        assert!(component_name(&json!({"component": "module-palworld", "display_name": "Module: palworld"})).contains("palworld"));
        assert!(!component_name(&json!({"component": "module-palworld", "display_name": "Module: palworld"})).contains("Module:"));
        assert_eq!(component_name(&json!({"component": "cli", "display_name": "CLI"})), "CLI");
    }

    /// 버전 목록: 설치된 것·최신 표시, 내려진 버전은 고를 수 없고, 목록에 없는 버전도 고를 수 없다
    #[test]
    fn the_version_list_marks_versions_and_refuses_yanked_or_missing_ones() {
        crate::i18n::init("en");
        let list = json!({
            "versions": [
                { "version": "1.3.0", "installed": false, "latest": true, "yanked": false },
                { "version": "1.2.0", "installed": false, "latest": false, "yanked": true },
                { "version": "1.1.0", "installed": true, "latest": false, "yanked": false },
            ],
            "excluded": ["2.0.0"],
        });
        let lines = version_lines(&list);
        assert_eq!(lines[0], format!("  1.3.0  {}", t!("update.latest")));
        assert_eq!(lines[1], format!("  1.2.0  {}", t!("update.version_yanked")));
        assert_eq!(lines[2], format!("  1.1.0  {}", t!("update.current")));
        assert!(lines[3].contains("2.0.0"));
        assert_eq!(version_lines(&json!({ "versions": [], "excluded": [] })), vec![t!("update.versions_none")]);

        assert_eq!(unpickable(&list, "1.3.0", "m"), None);
        assert_eq!(unpickable(&list, "1.2.0", "m"), Some(t!("update.pin_yanked", version = "1.2.0", arg = "m")));
        assert_eq!(unpickable(&list, "2.0.0", "m"), Some(t!("update.pin_unavailable", version = "2.0.0", arg = "m")));
    }

    /// 고정 확인은 고정이 풀리는 기준으로 목록의 가장 새 버전을 말한다 (데몬의 `until_newer_than`): 설치된 버전이 최신이 아닐 때도
    #[test]
    fn the_pin_question_names_the_newest_version_as_the_end_of_the_pin() {
        let list = json!({
            "installed": "1.2.0",
            "versions": [
                { "version": "1.4.0", "installed": false, "latest": false, "yanked": true },
                { "version": "1.3.0", "installed": false, "latest": true, "yanked": false },
                { "version": "1.2.0", "installed": true, "latest": false, "yanked": false },
                { "version": "1.1.0", "installed": false, "latest": false, "yanked": false },
            ],
        });
        assert_eq!(pin_question(&list, "m", "1.1.0"), t!("update.pin_confirm", name = "m", from = "1.2.0", version = "1.1.0", until = "1.3.0"));
    }

    /// 켜진 서버를 기다리는 판 바꾸기는 "바꿨어요"로 끝내지 않고 무엇을 기다리는지 말한다
    #[test]
    fn a_waiting_switch_names_what_it_waits_for() {
        crate::i18n::init("en");
        assert_eq!(switch_outcome(&json!({ "state": "applied", "version": "1.1.0" }), "done".into()), "done");
        let waiting = switch_outcome(&json!({ "state": "waiting", "version": "1.1.0", "waiting_for": ["alpha"] }), "done".into());
        assert_eq!(waiting, t!("update.pin_waiting", servers = "alpha", version = "1.1.0"));
        let busy = switch_outcome(&json!({ "state": "waiting", "version": "1.1.0", "waiting_for": [] }), "done".into());
        assert_eq!(busy, t!("update.pin_waiting_busy", version = "1.1.0"));
    }

    /// 데몬이 오류를 돌려준 적용은 "적용할 게 없어요"로 성공 처리하지 않는다 (cloud-review-300 P3-4)
    #[test]
    fn an_apply_with_errors_fails() {
        let (done, failed) = apply_outcome(&json!({ "applied": [], "errors": ["boom"] }));
        assert!(done.is_none() && failed);
        let (done, failed) = apply_outcome(&json!({ "applied": ["gui"], "errors": ["boom"] }));
        assert!(done.unwrap().contains("gui") && failed);
        let (done, failed) = apply_outcome(&json!({ "applied": [], "errors": [] }));
        assert!(done.is_some() && !failed);
    }

    /// 적용 뒤 기다리기는 업데이터가 남긴 새 결과에서만 끝난다: 적용 전 결과나 결과 없음은 아직이다
    #[test]
    fn waiting_ends_only_on_a_result_newer_than_the_one_before_apply() {
        let old = json!({ "result": { "timestamp": "2026-10-20T10:00:00Z", "success": true } });
        let new = json!({ "result": { "timestamp": "2026-10-20T13:40:00Z", "success": false } });
        let before = result_stamp(&old);
        assert_eq!(before.as_deref(), Some("2026-10-20T10:00:00Z"));
        assert!(!is_new_result(before.as_deref(), &old));
        assert!(!is_new_result(before.as_deref(), &json!({ "result": null })));
        assert!(is_new_result(before.as_deref(), &new));
        // 적용 전에 결과가 없었으면 처음 생긴 결과가 새 결과다
        assert!(is_new_result(None, &new));
        assert!(!is_new_result(None, &json!({})));
    }

    /// 적용 뒤 실패나 시간 초과는 --json에서도 오류 문서({ok:false, error_code})로 끝나고, 적용 내용을 함께 싣는다
    #[test]
    fn a_failed_or_timed_out_apply_ends_as_an_error_document() {
        let apply = json!({ "applied": ["saba-core"], "errors": [] });
        let launch = json!({ "success": true });
        let good = json!({ "result": { "timestamp": "t", "success": true } });
        let bad = json!({ "result": { "timestamp": "t", "success": false } });

        let v = apply_result(&apply, &launch, Some(&good), false).unwrap();
        assert_eq!(v["last"], good);

        for (last, failed) in [(Some(&bad), false), (Some(&good), true), (None, false)] {
            let doc = apply_result(&apply, &launch, last, failed).unwrap_err().to_json();
            assert_eq!(doc["ok"], json!(false));
            assert_eq!(doc["error_code"], json!("partial"));
            assert_eq!(doc["apply"], apply);
            assert_eq!(doc["last"], last.cloned().unwrap_or(Value::Null));
        }
    }

    /// 되돌릴 판이 있으면 그 판·지금 판·업데이트한 때를 한 줄로 알리고, 없으면 알리지 않는다
    #[test]
    fn the_rollback_offer_names_both_versions() {
        crate::i18n::init("en");
        let offer = rollback_offer(&json!({ "available": true, "version": "0.1.13", "current": "0.1.14", "updated_at": "2026-11-12T03:09:00Z" })).unwrap();
        assert!(offer.contains("0.1.13") && offer.contains("0.1.14") && offer.contains("2026-11-12 "), "{offer}");
        assert!(rollback_offer(&json!({ "available": false, "current": "0.1.14" })).is_none());
        let warn = rollback_addons_warning(&json!({ "available": true, "version": "0.1.13", "needs_newer_core": ["module-minecraft", "ext-music"] })).unwrap();
        assert_eq!(warn, t!("update.rollback_addons", version = "0.1.13", list = format!("{}, {}", t!("update.name_module", name = "minecraft"), t!("update.name_extension", name = "music"))));
        assert!(rollback_addons_warning(&json!({ "available": true, "version": "0.1.13", "needs_newer_core": [] })).is_none());
        let confirm = crate::i18n::try_t_in("ko", "update.rollback_confirm").unwrap();
        assert_eq!(crate::i18n::fill(&confirm, &[("version", "0.1.13".into())]), "0.1.13으로 되돌릴까요?");
    }

    /// update last는 원시 객체 대신 버전·결과·구성요소·실패를 줄로 보인다
    #[test]
    fn the_last_result_reads_as_rows() {
        let r = json!({ "success": true, "version": "0.1.7", "notes": "고친 것", "result": {
            "timestamp": "2026-10-19T13:05:00Z", "success": false, "updated_components": ["saba-core", "cli"],
            "failed": ["gui: 파일이 쓰기 중"], "message": null
        } });
        let rows: Vec<(String, String)> = last_rows(&r).into_iter().map(|(k, v)| (k, console::strip_ansi_codes(&v).to_string())).collect();
        assert_eq!(rows[0], (t!("col.version"), "0.1.7".to_string()));
        assert_eq!(rows[1].1, t!("update.result_failed"));
        assert!(rows.contains(&(t!("update.updated"), "saba-core, cli".to_string())));
        assert!(rows.contains(&(t!("update.failed_one"), "gui: 파일이 쓰기 중".to_string())));
        assert!(last_rows(&json!({ "success": true, "result": null })).is_empty());
    }

    /// 새 CLI가 이 라우트가 없는 옛 데몬을 부르면(업데이트 도중 CLI만 먼저 바뀐 때) `HTTP 404` 대신 데몬을 먼저 업데이트하라고 알린다
    #[test]
    fn a_daemon_without_the_route_is_told_to_update_first() {
        let api = |status: u16| -> anyhow::Error {
            crate::error::CliError::Api { status, code: None, message: format!("HTTP {status}"), body: Value::Null }.into()
        };
        assert_eq!(older_daemon(api(404)).to_string(), t!("update.daemon_too_old"));
        assert_eq!(older_daemon(api(409)).to_string(), "HTTP 409");
    }

    /// 사용자가 되돌려 고정했을 때만 상태 표에 사바쨩 고정 줄을 더한다. 라우트가 없는 옛 데몬(404)이면 줄 없이 보인다
    #[test]
    fn the_status_shows_the_app_hold_only_when_held() {
        let row: Vec<String> = held_row(&json!({ "installed": "0.1.13", "latest": "0.1.14", "held_until_newer_than": "0.1.14" }))
            .unwrap()
            .iter()
            .map(|c| console::strip_ansi_codes(c).to_string())
            .collect();
        assert_eq!(row, [t!("update.status_app"), "0.1.13".into(), "0.1.14".into(), t!("update.status_pinned", until = "0.1.14")]);
        assert!(held_row(&json!({ "installed": "0.1.14", "latest": null, "held_until_newer_than": null })).is_none());

        let api = |status: u16| -> anyhow::Error {
            crate::error::CliError::Api { status, code: None, message: format!("HTTP {status}"), body: Value::Null }.into()
        };
        assert!(without_route(Err(api(404))).unwrap().is_none());
        assert!(without_route(Err(api(500))).is_err());
    }

    /// 사용자 되돌리기 결과는 돌아간 판과 그 전 판을 사용자 언어로 보인다 (마커의 영어 원문이 아니라)
    #[test]
    fn a_rollback_result_reads_in_the_user_language() {
        let r = json!({ "success": true, "version": null, "result": {
            "timestamp": "2026-11-12T03:09:00Z", "success": true, "updated_components": [], "result": "reverted",
            "version": "0.1.13", "replaced_by": "0.1.14", "message": "Rolled back from 0.1.14 to 0.1.13"
        } });
        let rows: Vec<(String, String)> = last_rows(&r).into_iter().map(|(k, v)| (k, console::strip_ansi_codes(&v).to_string())).collect();
        assert_eq!(rows[0], (t!("col.version"), "0.1.13".to_string()));
        let what = &rows.iter().find(|(k, _)| *k == t!("col.what")).unwrap().1;
        assert_eq!(what, &t!("update.last_reverted", version = "0.1.13", from = "0.1.14"));
        assert!(what.contains("0.1.14") && what.contains("0.1.13"), "{what}");
    }
}
