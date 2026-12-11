#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use crate::repository::proxy::release_age::{ReleaseAgeConfig, parse_timestamp};
use serde_json::json;

fn policy(exclusions: &[&str]) -> ReleaseAgePolicy {
    ReleaseAgePolicy::from_config(&ReleaseAgeConfig {
        minimum_release_age_hours: 72,
        release_age_exclusions: exclusions.iter().map(|s| s.to_string()).collect(),
    })
    .unwrap()
}

fn now() -> DateTime<Utc> {
    parse_timestamp("2026-01-10T00:00:00Z").unwrap()
}

fn packument() -> Value {
    json!({
        "name": "demo",
        "dist-tags": { "latest": "2.1.0", "next": "3.0.0-beta.1", "legacy": "1.0.0" },
        "versions": {
            "1.0.0": { "version": "1.0.0" },
            "2.0.0": { "version": "2.0.0" },
            "2.1.0": { "version": "2.1.0" },
            "3.0.0-beta.1": { "version": "3.0.0-beta.1" },
            "9.9.9": { "version": "9.9.9" }
        },
        "time": {
            "created": "2020-01-01T00:00:00.000Z",
            "modified": "2026-01-09T00:00:00.000Z",
            "1.0.0": "2020-01-01T00:00:00.000Z",
            "2.0.0": "2025-12-01T00:00:00.000Z",
            "2.1.0": "2026-01-09T00:00:00.000Z",
            "3.0.0-beta.1": "2026-01-09T12:00:00.000Z"
        }
    })
}

#[test]
fn removes_new_and_undated_versions() {
    let mut doc = packument();
    let removed = filter_package_document(&mut doc, &policy(&[]), now());
    assert_eq!(removed, 3);
    let versions: Vec<_> = doc["versions"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(versions, vec!["1.0.0", "2.0.0"]);
    assert!(doc["time"].get("2.1.0").is_none());
    assert!(doc["time"].get("modified").is_some());
}

#[test]
fn repoints_latest_to_highest_remaining_stable_version() {
    let mut doc = packument();
    filter_package_document(&mut doc, &policy(&[]), now());
    assert_eq!(doc["dist-tags"]["latest"], "2.0.0");
    assert_eq!(doc["dist-tags"]["legacy"], "1.0.0");
}

#[test]
fn prerelease_tag_falls_back_below_removed_version() {
    let mut doc = packument();
    filter_package_document(&mut doc, &policy(&[]), now());
    // 3.0.0-beta.1 removed; highest remaining version below it is 2.0.0.
    assert_eq!(doc["dist-tags"]["next"], "2.0.0");
}

#[test]
fn drops_tag_without_any_eligible_version() {
    let mut doc = json!({
        "name": "fresh",
        "dist-tags": { "latest": "1.0.0" },
        "versions": { "1.0.0": {} },
        "time": { "1.0.0": "2026-01-09T00:00:00Z" }
    });
    filter_package_document(&mut doc, &policy(&[]), now());
    assert!(doc["versions"].as_object().unwrap().is_empty());
    assert!(doc["dist-tags"].get("latest").is_none());
}

#[test]
fn excluded_packages_are_untouched() {
    let mut doc = packument();
    assert_eq!(
        filter_package_document(&mut doc, &policy(&["demo"]), now()),
        0
    );
    assert_eq!(doc, packument());
}

#[test]
fn documents_without_versions_are_untouched() {
    let mut doc = json!({ "objects": [], "total": 0 });
    assert_eq!(filter_package_document(&mut doc, &policy(&[]), now()), 0);
}

#[test]
fn version_allowed_checks_publish_time() {
    let bytes = serde_json::to_vec(&packument()).unwrap();
    assert!(version_allowed(&bytes, "2.0.0", &policy(&[]), now()));
    assert!(!version_allowed(&bytes, "2.1.0", &policy(&[]), now()));
    assert!(!version_allowed(&bytes, "9.9.9", &policy(&[]), now()));
    assert!(version_allowed(&bytes, "2.1.0", &policy(&["demo"]), now()));
    assert!(!version_allowed(b"not json", "1.0.0", &policy(&[]), now()));
}

#[test]
fn select_version_resolves_versions_and_tags() {
    let mut doc = packument();
    filter_package_document(&mut doc, &policy(&[]), now());
    assert_eq!(select_version(&doc, "1.0.0").unwrap()["version"], "1.0.0");
    assert_eq!(select_version(&doc, "latest").unwrap()["version"], "2.0.0");
    assert!(select_version(&doc, "2.1.0").is_none());
}
