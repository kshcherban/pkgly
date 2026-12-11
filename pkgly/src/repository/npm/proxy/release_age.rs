// ABOUTME: Applies the minimum release age policy to npm packuments.
// ABOUTME: Removes too-new versions and repoints dist-tags at the best remaining version.
//! npm side of the minimum release age policy.
//!
//! npm package documents ("packuments") carry a `time` map of
//! `version -> ISO timestamp`. Versions whose timestamp is missing or newer
//! than the policy cutoff are removed from `versions` and `time`, and any
//! `dist-tags` entry pointing at a removed version is moved to the highest
//! remaining version not above it (stable tags only move to stable versions).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::repository::proxy::release_age::ReleaseAgePolicy;

/// Filters a packument in place. Returns the number of versions removed.
/// Documents without a `name` or `versions` object are left untouched.
pub(super) fn filter_package_document(
    document: &mut Value,
    policy: &ReleaseAgePolicy,
    now: DateTime<Utc>,
) -> usize {
    let Some(name) = document.get("name").and_then(Value::as_str) else {
        return 0;
    };
    if !policy.applies_to(name) {
        return 0;
    }
    let times = publish_times(document);
    let Some(versions) = document.get_mut("versions").and_then(Value::as_object_mut) else {
        return 0;
    };
    let before = versions.len();
    versions
        .retain(|version, _| policy.allows_timestamp(times.get(version).map(String::as_str), now));
    let remaining: Vec<String> = versions.keys().cloned().collect();
    let removed = before - remaining.len();
    if removed == 0 {
        return 0;
    }
    if let Some(time) = document.get_mut("time").and_then(Value::as_object_mut) {
        time.retain(|key, _| is_time_bookkeeping(key) || remaining.contains(key));
    }
    if let Some(tags) = document.get_mut("dist-tags").and_then(Value::as_object_mut) {
        repoint_dist_tags(tags, &remaining);
    }
    removed
}

/// Returns `true` when `version` of the packument in `bytes` may be served.
/// Parses only the `name` and `time` fields so large packuments stay cheap.
pub(super) fn version_allowed(
    bytes: &[u8],
    version: &str,
    policy: &ReleaseAgePolicy,
    now: DateTime<Utc>,
) -> bool {
    #[derive(Deserialize)]
    struct TimesOnly {
        name: Option<String>,
        #[serde(default)]
        time: HashMap<String, Value>,
    }
    let Ok(document) = serde_json::from_slice::<TimesOnly>(bytes) else {
        return false;
    };
    if let Some(name) = document.name.as_deref()
        && !policy.applies_to(name)
    {
        return true;
    }
    policy.allows_timestamp(document.time.get(version).and_then(Value::as_str), now)
}

/// Resolves `version_or_tag` in an already filtered packument.
pub(super) fn select_version(document: &Value, version_or_tag: &str) -> Option<Value> {
    let versions = document.get("versions")?.as_object()?;
    if let Some(version) = versions.get(version_or_tag) {
        return Some(version.clone());
    }
    let tagged = document.get("dist-tags")?.get(version_or_tag)?.as_str()?;
    versions.get(tagged).cloned()
}

fn publish_times(document: &Value) -> HashMap<String, String> {
    document
        .get("time")
        .and_then(Value::as_object)
        .map(|time| {
            time.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn is_time_bookkeeping(key: &str) -> bool {
    matches!(key, "created" | "modified" | "unpublished")
}

fn repoint_dist_tags(tags: &mut Map<String, Value>, remaining: &[String]) {
    let parsed: Vec<semver::Version> = remaining
        .iter()
        .filter_map(|version| semver::Version::parse(version).ok())
        .collect();
    let mut stale = Vec::new();
    for (tag, target) in tags.iter_mut() {
        let Some(current) = target.as_str() else {
            continue;
        };
        if remaining.iter().any(|version| version == current) {
            continue;
        }
        match replacement_for(current, &parsed) {
            Some(version) => *target = Value::String(version.to_string()),
            None => stale.push(tag.clone()),
        }
    }
    for tag in stale {
        tags.remove(&tag);
    }
}

fn replacement_for<'a>(
    removed: &str,
    candidates: &'a [semver::Version],
) -> Option<&'a semver::Version> {
    let removed = semver::Version::parse(removed).ok()?;
    let allow_prerelease = !removed.pre.is_empty();
    candidates
        .iter()
        .filter(|candidate| *candidate <= &removed)
        .filter(|candidate| allow_prerelease || candidate.pre.is_empty())
        .max()
}

#[cfg(test)]
mod tests;
