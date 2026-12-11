#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;

fn policy(hours: u32, exclusions: &[&str]) -> ReleaseAgePolicy {
    ReleaseAgePolicy::from_config(&ReleaseAgeConfig {
        minimum_release_age_hours: hours,
        release_age_exclusions: exclusions.iter().map(|s| s.to_string()).collect(),
    })
    .expect("policy enabled")
}

fn now() -> DateTime<Utc> {
    parse_timestamp("2026-01-10T00:00:00Z").unwrap()
}

#[test]
fn zero_hours_disables_policy() {
    assert!(ReleaseAgePolicy::from_config(&ReleaseAgeConfig::default()).is_none());
}

#[test]
fn allows_versions_older_than_minimum() {
    let policy = policy(72, &[]);
    assert!(policy.allows_timestamp(Some("2026-01-07T00:00:00Z"), now()));
    assert!(policy.allows_timestamp(Some("2025-06-01T12:00:00.000Z"), now()));
}

#[test]
fn rejects_versions_newer_than_minimum() {
    let policy = policy(72, &[]);
    assert!(!policy.allows_timestamp(Some("2026-01-07T00:00:01Z"), now()));
    assert!(!policy.allows_timestamp(Some("2026-01-09T23:00:00+00:00"), now()));
}

#[test]
fn rejects_unknown_or_invalid_timestamps() {
    let policy = policy(1, &[]);
    assert!(!policy.allows_timestamp(None, now()));
    assert!(!policy.allows_timestamp(Some("yesterday"), now()));
}

#[test]
fn honours_timezone_offsets() {
    let policy = policy(24, &[]);
    // 2026-01-09T01:00:00+02:00 == 2026-01-08T23:00:00Z, 25h before now.
    assert!(policy.allows_timestamp(Some("2026-01-09T01:00:00+02:00"), now()));
}

#[test]
fn exclusions_match_exact_names_case_insensitively() {
    let policy = policy(24, &["Newtonsoft.Json", " left-pad "]);
    assert!(!policy.applies_to("newtonsoft.json"));
    assert!(!policy.applies_to("LEFT-PAD"));
    assert!(policy.applies_to("left-pad-extra"));
}

#[test]
fn exclusions_support_prefix_wildcards() {
    let policy = policy(24, &["@my-org/*", "Contoso.*"]);
    assert!(!policy.applies_to("@my-org/utils"));
    assert!(!policy.applies_to("contoso.logging"));
    assert!(policy.applies_to("@other/utils"));
}

/// `allows` is a plain time comparison shared by every package format. It
/// knows nothing about registry-specific placeholders: NuGet's 1900 "unlisted"
/// date is recognised and withheld by the NuGet proxy before it gets here, and
/// npm has no such placeholder.
#[test]
fn allows_is_a_pure_comparison_against_the_cutoff() {
    let policy = policy(72, &[]);
    let cutoff = parse_timestamp("2026-01-07T00:00:00Z").unwrap();
    assert!(policy.allows(Some(cutoff), now()));
    assert!(!policy.allows(Some(cutoff + Duration::seconds(1)), now()));
    assert!(!policy.allows(None, now()));
    // A timestamp in the future is never old enough.
    assert!(!policy.allows_timestamp(Some("2026-02-01T00:00:00Z"), now()));
    // Very old real timestamps (npm packages from 2010) stay allowed.
    assert!(policy.allows_timestamp(Some("2010-11-09T23:36:08.000Z"), now()));
}
