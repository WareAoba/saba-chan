//! 목록과 실행이 공유하는 별명·버전·설정 조건.
use crate::instance::ServerInstance;
use crate::module_loader::{CommandAliasInfo, CommandField, ModuleMetadata, SettingField};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// 여러 명령의 별명과 겹치는 낱말은 어느 쪽에도 할당하지 않는다. 정식 이름이 먼저다.
pub(crate) fn aliases(
    meta: &ModuleMetadata,
    localized: Vec<(String, Vec<String>)>,
    extra: &[CommandField],
) -> HashMap<String, CommandAliasInfo> {
    let mut map = all_aliases(meta, localized);
    let mut seen = HashSet::new();
    let mut conflicts: HashSet<_> = meta
        .commands
        .iter()
        .flat_map(|c| c.fields.iter())
        .chain(extra)
        .map(|f| f.name.to_lowercase())
        .collect();
    for info in map.values() {
        for alias in &info.aliases {
            let word = alias.to_lowercase();
            if !seen.insert(word.clone()) {
                conflicts.insert(word);
            }
        }
    }
    for info in map.values_mut() {
        info.aliases.retain(|s| !conflicts.contains(&s.to_lowercase()));
    }
    map
}

fn all_aliases(meta: &ModuleMetadata, localized: Vec<(String, Vec<String>)>) -> HashMap<String, CommandAliasInfo> {
    let mut map = meta.command_aliases.clone();
    for (cmd, words) in localized {
        crate::chat::api::push_words(&mut map.entry(cmd).or_default().aliases, words.into_iter());
    }
    let names: HashSet<_> = meta
        .commands
        .iter()
        .flat_map(|c| &c.fields)
        .map(|f| f.name.as_str())
        .collect();
    // 접속자 조회의 번역은 공통 이름으로 오며, 서버마다 실제 명령 이름은 다르다.
    if !names.contains("players")
        && let Some(target) = &meta.players_command
        && let Some(words) = map.remove("players")
    {
        crate::chat::api::push_words(
            &mut map.entry(target.clone()).or_default().aliases,
            words.aliases.into_iter(),
        );
    }
    map.retain(|key, _| names.contains(key.as_str()));
    map
}

/// 정식 이름은 이미 대조했다. 가장 길게 맞는 별명이 여럿이면 원문으로 재시도하지 않는다.
pub(crate) fn by_alias<'a>(
    meta: &'a ModuleMetadata,
    localized: Vec<(String, Vec<String>)>,
    request: &super::Request,
) -> Result<Option<(&'a CommandField, super::Args)>, super::PlanError> {
    let mut hit = None;
    let mut length = 0;
    let mut ambiguous = false;
    for (name, info) in all_aliases(meta, localized) {
        for alias in &info.aliases {
            let mut words = alias.split_whitespace();
            if !words.next().is_some_and(|s| crate::chat::words::same(s, &request.name)) {
                continue;
            }
            let mut tail = match &request.args {
                super::Args::Inline(s) => s.as_str(),
                _ => "",
            };
            let count = alias.split_whitespace().count();
            if count < length
                || !words.all(|word| {
                    let (part, rest) = super::split_word(tail);
                    tail = rest;
                    crate::chat::words::same(word, part)
                })
            {
                continue;
            }
            if count == length {
                ambiguous = true;
                continue;
            }
            ambiguous = false;
            length = count;
            let args = if count == 1 {
                request.args.clone()
            } else if tail.is_empty() {
                super::Args::Named(Default::default())
            } else {
                super::Args::Inline(tail.into())
            };
            hit = Some((name.clone(), args));
        }
    }
    if ambiguous {
        return Err(super::PlanError::new(
            "ambiguous_command",
            None,
            "Ambiguous command alias".into(),
        ));
    }
    Ok(hit.and_then(|(name, args)| Some((meta.commands.as_ref()?.fields.iter().find(|f| f.name == name)?, args))))
}

pub(crate) struct Scope<'a> {
    instance: &'a ServerInstance,
    settings: &'a [SettingField],
    values: serde_json::Map<String, Value>,
}

impl<'a> Scope<'a> {
    pub fn new(instance: &'a ServerInstance, meta: &'a ModuleMetadata) -> Self {
        let settings = meta.settings.as_ref().map(|s| s.fields.as_slice()).unwrap_or_default();
        let values = crate::instance::stored_settings(instance, settings);
        Self {
            instance,
            settings,
            values,
        }
    }

    pub fn unavailable(&self, field: &CommandField) -> Option<&'static str> {
        if method(field) == "in_game" {
            return Some("in_game_only");
        }
        if field
            .versions
            .as_deref()
            .is_some_and(|r| !crate::validator::version_matches(r, self.instance.server_version.as_deref()))
        {
            return Some("unsupported_version");
        }
        let matches =
            |cond| crate::validator::condition_matches(self.settings, cond, |key| self.values.get(key).cloned());
        if field.visible_when.as_ref().is_some_and(|c| matches(c) != Some(true))
            || field.disabled_when.as_ref().is_some_and(|c| matches(c) != Some(false))
        {
            return Some("unsupported_settings");
        }
        None
    }
}

pub fn method(field: &CommandField) -> &str {
    canonical_method(field.method.as_deref())
}

pub(crate) fn canonical_method(method: Option<&str>) -> &str {
    match method {
        Some("rcon") => "console",
        Some("dual" | "both") | None => "module",
        Some(other) => other,
    }
}
