// ABOUTME: Minimum release age policy shared by proxy repositories.
// ABOUTME: Hides upstream versions until they have been published for a configured time.
//! Minimum release age ("cooldown") policy for proxy repositories.
//!
//! A proxy with a non-zero `minimum_release_age_hours` refuses to serve any
//! upstream version that was published more recently than that many hours
//! ago. Freshly published versions are the window in which compromised or
//! malicious releases are usually caught and unpublished, so delaying them
//! limits supply-chain exposure.
//!
//! The policy fails closed: when a version's publish time is unknown it is
//! treated as too new. Packages listed in `release_age_exclusions` bypass the
//! policy (exact name, case-insensitive, or a prefix ending in `*`).

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Repository configuration fields for the minimum release age policy.
///
/// Flattened into proxy configs so the JSON stays flat, for example
/// `{ "routes": [...], "minimum_release_age_hours": 72 }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
pub struct ReleaseAgeConfig {
    /// Hours a version must have been published upstream before it is served.
    /// `0` disables the policy.
    #[serde(default)]
    pub minimum_release_age_hours: u32,
    /// Package names exempt from the policy. Matching is case-insensitive;
    /// a trailing `*` matches by prefix (for example `@my-org/*`).
    #[serde(default)]
    pub release_age_exclusions: Vec<String>,
}

/// An active minimum release age policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAgePolicy {
    minimum_age: Duration,
    exclusions: Vec<String>,
}

impl ReleaseAgePolicy {
    /// Builds the policy, or `None` when the configured age is zero.
    pub fn from_config(config: &ReleaseAgeConfig) -> Option<Self> {
        if config.minimum_release_age_hours == 0 {
            return None;
        }
        let exclusions = config
            .release_age_exclusions
            .iter()
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        Some(Self {
            minimum_age: Duration::hours(i64::from(config.minimum_release_age_hours)),
            exclusions,
        })
    }

    /// Returns `true` when the policy must be enforced for `package`.
    pub fn applies_to(&self, package: &str) -> bool {
        let package = package.to_ascii_lowercase();
        !self
            .exclusions
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => package.starts_with(prefix),
                None => package == *pattern,
            })
    }

    /// Returns `true` when a version published at `published` may be served.
    /// Unknown publish times are rejected.
    pub fn allows(&self, published: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
        published.is_some_and(|published| published <= now - self.minimum_age)
    }

    /// Like [`Self::allows`], parsing an RFC 3339 timestamp.
    pub fn allows_timestamp(&self, published: Option<&str>, now: DateTime<Utc>) -> bool {
        self.allows(published.and_then(parse_timestamp), now)
    }
}

/// Parses an RFC 3339 timestamp as found in npm `time` and NuGet `published`.
pub fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.trim())
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
