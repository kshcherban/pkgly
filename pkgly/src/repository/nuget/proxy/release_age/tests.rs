#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use std::io::Write;

use super::*;
use crate::repository::proxy::release_age::{ReleaseAgeConfig, parse_timestamp};
use serde_json::json;

fn policy() -> ReleaseAgePolicy {
    ReleaseAgePolicy::from_config(&ReleaseAgeConfig {
        minimum_release_age_hours: 72,
        release_age_exclusions: Vec::new(),
    })
    .unwrap()
}

fn now() -> DateTime<Utc> {
    parse_timestamp("2026-01-10T00:00:00Z").unwrap()
}

fn leaf(version: &str, published: &str) -> Value {
    json!({ "catalogEntry": { "version": version, "published": published } })
}

fn registration() -> Value {
    json!({
        "count": 2,
        "items": [
            { "@id": "https://up/reg/demo/page/1.0.0/1.0.0.json", "count": 2, "items": [
                leaf("1.0.0", "2025-01-01T00:00:00+00:00"),
                leaf("1.1.0-beta+sha.abc", "2026-01-09T00:00:00+00:00")
            ]},
            { "@id": "https://up/reg/demo/page/2.0.0/3.0.0.json", "count": 3, "lower": "2.0.0", "upper": "3.0.0" }
        ]
    })
}

/// Publish times of everything in [`registration`] plus the external page.
fn times() -> PublishTimes {
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    collect_publish_times(&registration(), &mut times, &mut unlisted);
    times.insert("2.0.0".into(), "2025-02-01T00:00:00Z".into());
    times.insert("2.5.0".into(), "2025-03-01T00:00:00Z".into());
    times.insert("3.0.0".into(), "2026-01-09T12:00:00Z".into());
    times
}

#[test]
fn collects_inline_times_and_external_pages() {
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    let pages = collect_publish_times(&registration(), &mut times, &mut unlisted);
    assert_eq!(pages, vec!["https://up/reg/demo/page/2.0.0/3.0.0.json"]);
    assert_eq!(times.get("1.0.0").unwrap(), "2025-01-01T00:00:00+00:00");
    assert!(
        times.contains_key("1.1.0-beta"),
        "build metadata is stripped"
    );
    assert!(unlisted.is_empty());
}

#[test]
fn collects_times_from_a_page_document() {
    let page = json!({ "items": [leaf("2.0.0", "2025-06-01T00:00:00Z")] });
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    assert!(collect_publish_times(&page, &mut times, &mut unlisted).is_empty());
    assert!(times.contains_key("2.0.0"));
}

#[test]
fn filters_flatcontainer_versions() {
    let mut index = json!({ "versions": ["1.0.0", "1.1.0-beta", "9.0.0"] });
    let removed = filter_flatcontainer_index(&mut index, &times(), &policy(), now());
    assert_eq!(removed, 2);
    assert_eq!(index, json!({ "versions": ["1.0.0"] }));
}

#[test]
fn sentinel_timestamps_are_recognised() {
    for value in [
        "1900-01-01T00:00:00+00:00",
        "1900-01-01T00:00:00Z",
        "1900-12-31T23:59:59Z",
        "0001-01-01T00:00:00Z",
        "not a date",
        "",
    ] {
        assert!(is_sentinel_timestamp(value), "{value}");
    }
    for value in ["1901-01-01T00:00:00Z", "2011-01-07T07:49:36Z"] {
        assert!(!is_sentinel_timestamp(value), "{value}");
    }
}

/// nuget.org dates unlisted versions 1900-01-01. That must never count as
/// "published long ago": a version published and unlisted inside the window
/// would otherwise download freely.
#[test]
fn unlisted_sentinel_dates_do_not_count_as_old() {
    let mut times = PublishTimes::new();
    times.insert("1.0.0".into(), "1900-01-01T00:00:00+00:00".into());
    assert!(!version_allowed(&times, "1.0.0", &policy(), now()));
}

#[test]
fn unlisted_versions_are_collected_for_resolution_not_as_times() {
    let registration = json!({ "items": [{ "items": [
        { "catalogEntry": {
            "@id": "https://api.nuget.org/v3/catalog0/data/2026.01.09.10.11.12/demo.1.0.0.json",
            "version": "1.0.0", "listed": false, "published": "1900-01-01T00:00:00+00:00" } },
        // The sentinel alone is enough, whatever `listed` says.
        { "catalogEntry": {
            "@id": "https://api.nuget.org/v3/catalog0/data/2025.03.04.05.06.07/demo.1.1.0.json",
            "version": "1.1.0", "published": "1900-01-01T00:00:00+00:00" } },
        // So is `listed: false` with a plausible date.
        { "catalogEntry": {
            "@id": "https://feed.example/catalog/demo.1.2.0.json",
            "version": "1.2.0", "listed": false, "published": "2020-01-01T00:00:00Z" } },
        { "catalogEntry": { "version": "1.3.0", "listed": false } },
        { "catalogEntry": { "version": "2.0.0", "listed": true, "published": "2025-01-01T00:00:00Z" } }
    ]}]});
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    collect_publish_times(&registration, &mut times, &mut unlisted);

    assert_eq!(times.keys().collect::<Vec<_>>(), ["2.0.0"]);
    assert_eq!(
        unlisted,
        [
            UnlistedVersion {
                version: "1.0.0".into(),
                catalog_entry: Some(
                    "https://api.nuget.org/v3/catalog0/data/2026.01.09.10.11.12/demo.1.0.0.json"
                        .into()
                ),
                not_after: Some("2026-01-09T10:11:12+00:00".into()),
            },
            UnlistedVersion {
                version: "1.1.0".into(),
                catalog_entry: Some(
                    "https://api.nuget.org/v3/catalog0/data/2025.03.04.05.06.07/demo.1.1.0.json"
                        .into()
                ),
                not_after: Some("2025-03-04T05:06:07+00:00".into()),
            },
            UnlistedVersion {
                version: "1.2.0".into(),
                catalog_entry: Some("https://feed.example/catalog/demo.1.2.0.json".into()),
                not_after: None,
            },
            UnlistedVersion {
                version: "1.3.0".into(),
                catalog_entry: None,
                not_after: None,
            },
        ]
    );
    // The commit-time bound decides without a lookup when it is old enough.
    assert!(policy().allows_timestamp(unlisted[1].not_after.as_deref(), now()));
    assert!(!policy().allows_timestamp(unlisted[0].not_after.as_deref(), now()));
    // Nothing unresolved is servable.
    for version in ["1.0.0", "1.1.0", "1.2.0", "1.3.0"] {
        assert!(
            !version_allowed(&times, version, &policy(), now()),
            "{version}"
        );
    }
}

#[test]
fn catalog_leaf_created_time_is_used_and_sentinels_are_rejected() {
    let leaf = json!({
        "created": "2026-07-31T05:33:06.283Z",
        "published": "1900-01-01T00:00:00Z",
        "listed": false
    });
    assert_eq!(
        catalog_created(&leaf).as_deref(),
        Some("2026-07-31T05:33:06.283Z")
    );
    assert_eq!(
        catalog_created(&json!({ "created": "1900-01-01T00:00:00Z" })),
        None
    );
    assert_eq!(
        catalog_created(&json!({ "published": "2020-01-01T00:00:00Z" })),
        None
    );
    assert_eq!(catalog_created(&json!({ "created": 5 })), None);
}

#[test]
fn filters_inline_pages_and_recomputes_their_bounds() {
    let mut value = json!({ "count": 1, "items": [
        { "count": 3, "lower": "1.0.0", "upper": "1.2.0", "items": [
            leaf("1.0.0", "2025-01-01T00:00:00Z"),
            leaf("1.1.0", "2025-02-01T00:00:00Z"),
            leaf("1.2.0", "2026-01-09T00:00:00Z")
        ]}
    ]});
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    collect_publish_times(&value, &mut times, &mut unlisted);

    assert_eq!(filter_registration(&mut value, &times, &policy(), now()), 1);
    let page = &value["items"][0];
    assert_eq!(page["count"], 2);
    assert_eq!(page["lower"], "1.0.0");
    assert_eq!(
        page["upper"], "1.1.0",
        "upper must not name a hidden version"
    );
    assert_eq!(value["count"], 1);
}

#[test]
fn narrows_pages_that_are_not_inlined() {
    let mut value = registration();
    assert_eq!(
        filter_registration(&mut value, &times(), &policy(), now()),
        1
    );
    // Inline page: 1.1.0-beta is too new.
    assert_eq!(value["items"][0]["count"], 1);
    // External page 2.0.0..3.0.0: 3.0.0 is too new, so the page ends at 2.5.0.
    let external = &value["items"][1];
    assert_eq!(external["lower"], "2.0.0");
    assert_eq!(external["upper"], "2.5.0");
    assert_eq!(external["count"], 2);
    assert_eq!(
        external["@id"], "https://up/reg/demo/page/2.0.0/3.0.0.json",
        "the page identifier still locates the upstream page"
    );
    assert_eq!(value["count"], 2);
}

#[test]
fn drops_pages_left_without_any_allowed_version() {
    let mut value = json!({ "count": 2, "items": [
        { "count": 1, "lower": "5.0.0", "upper": "5.0.0", "items": [
            leaf("5.0.0", "2026-01-09T00:00:00Z")
        ]},
        { "@id": "https://up/reg/demo/page/6.0.0/7.0.0.json", "count": 2,
          "lower": "6.0.0", "upper": "7.0.0" }
    ]});
    let mut times = PublishTimes::new();
    times.insert("5.0.0".into(), "2026-01-09T00:00:00Z".into());
    times.insert("6.0.0".into(), "2026-01-09T00:00:00Z".into());
    // 7.0.0 has no known publish time at all.
    filter_registration(&mut value, &times, &policy(), now());
    assert_eq!(value["count"], 0);
    assert!(value["items"].as_array().unwrap().is_empty());
    assert!(registration_is_empty(&value));
}

#[test]
fn filters_leaves_in_page_documents_and_recomputes_bounds() {
    let mut page = json!({ "count": 3, "lower": "1.0.0", "upper": "2.0.0",
        "parent": "https://up/reg/demo/index.json", "items": [
        leaf("1.0.0", "2025-01-01T00:00:00Z"),
        leaf("1.5.0", "2025-01-02T00:00:00Z"),
        leaf("2.0.0", "2026-01-09T00:00:00Z")
    ]});
    let mut times = PublishTimes::new();
    let mut unlisted = Vec::new();
    collect_publish_times(&page, &mut times, &mut unlisted);

    assert_eq!(filter_registration(&mut page, &times, &policy(), now()), 1);
    assert_eq!(page["count"], 2);
    assert_eq!(page["lower"], "1.0.0");
    assert_eq!(page["upper"], "1.5.0");
    assert!(!registration_is_empty(&page));
}

#[test]
fn page_documents_can_be_filtered_to_nothing() {
    let mut page = json!({ "count": 1, "lower": "2.0.0", "upper": "2.0.0", "items": [
        leaf("2.0.0", "2026-01-09T00:00:00Z")
    ]});
    let mut times = PublishTimes::new();
    times.insert("2.0.0".into(), "2026-01-09T00:00:00Z".into());
    assert_eq!(filter_registration(&mut page, &times, &policy(), now()), 1);
    assert_eq!(page["count"], 0);
    assert!(registration_is_empty(&page));
}

/// The leaves' own `published` values are not trusted: an unlisted leaf says
/// 1900 but is hidden unless the resolved times allow it.
#[test]
fn registration_filtering_uses_resolved_times_not_inline_sentinels() {
    let page = json!({ "count": 2, "lower": "1.0.0", "upper": "1.1.0", "items": [
        leaf("1.0.0", "2025-01-01T00:00:00Z"),
        leaf("1.1.0", "1900-01-01T00:00:00+00:00")
    ]});
    let mut times = PublishTimes::new();
    times.insert("1.0.0".into(), "2025-01-01T00:00:00Z".into());

    let mut blocked = page.clone();
    filter_registration(&mut blocked, &times, &policy(), now());
    assert_eq!(blocked["count"], 1);
    assert_eq!(blocked["upper"], "1.0.0");

    // Once its real creation time is known and old enough, it is served.
    times.insert("1.1.0".into(), "2025-06-01T00:00:00Z".into());
    let mut resolved = page;
    filter_registration(&mut resolved, &times, &policy(), now());
    assert_eq!(resolved["count"], 2);
    assert_eq!(resolved["upper"], "1.1.0");
}

#[test]
fn nuget_versions_are_ordered() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for (left, right, expected) in [
        ("1.0.0", "1.0.1", Less),
        ("1.9.0", "1.10.0", Less),
        ("4.1.4.3", "4.1.4.10", Less),
        ("4.1.4", "4.1.4.0", Equal),
        ("1.0", "1.0.0", Equal),
        ("2.0.0-beta-541", "2.0.0", Less),
        ("2.0.0", "2.0.0-rc-556", Greater),
        ("4.3.0-dev-02360", "4.3.0-dev-02358", Greater),
        ("1.0.0-alpha.2", "1.0.0-alpha.10", Less),
        ("1.0.0-alpha.1", "1.0.0-alpha.beta", Less),
        ("1.0.0-ALPHA", "1.0.0-alpha", Equal),
        ("1.0.0+build.1", "1.0.0+build.2", Equal),
    ] {
        assert_eq!(compare_versions(left, right), expected, "{left} vs {right}");
    }
}

#[test]
fn decode_body_handles_plain_and_gzip() {
    let plain = br#"{"a":1}"#;
    assert_eq!(decode_body(plain).unwrap(), plain);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(plain).unwrap();
    let gzipped = encoder.finish().unwrap();
    assert_eq!(decode_body(&gzipped).unwrap(), plain);
}
