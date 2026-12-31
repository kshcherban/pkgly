// ABOUTME: Applies the minimum release age policy to NuGet proxy documents.
// ABOUTME: Filters flat-container version lists and registration pages by publish time.
//! NuGet side of the minimum release age policy.
//!
//! The flat-container `index.json` used by `dotnet restore` lists versions
//! without timestamps, so publish times are taken from the upstream
//! registration (`catalogEntry.published`) and collected into one
//! [`PublishTimes`] map per package. Every NuGet document (flat-container
//! index, registration index, page and leaf) is filtered against that map.
//!
//! nuget.org reports `published` as `1900-01-01` for unlisted versions. That
//! sentinel says nothing about when the version was really published, so it is
//! never put into the map as-is: see [`UnlistedVersion`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Read;

use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use serde_json::Value;

use super::super::utils::normalize_version;
use crate::repository::proxy::release_age::{ReleaseAgePolicy, parse_timestamp};

/// Normalized version -> a timestamp the version is known to be published by.
///
/// For listed versions this is the upstream `published` value. Versions whose
/// publish time could not be established are absent, which blocks them.
pub(in crate::repository::nuget) type PublishTimes = HashMap<String, String>;

/// A version whose registration entry carries no usable publish time: it is
/// unlisted (`listed: false`) or dated with nuget.org's 1900 sentinel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UnlistedVersion {
    /// Normalized version.
    pub version: String,
    /// `catalogEntry.@id`: the catalog leaf that records the real `created` time.
    pub catalog_entry: Option<String>,
    /// A time the version provably existed at: the commit time of its catalog
    /// entry. The real publish time is not later than this.
    pub not_after: Option<String>,
}

/// Returns `true` for nuget.org's "unlisted" placeholder (`1900-01-01`) and
/// any other timestamp that cannot be a real publish time.
pub(super) fn is_sentinel_timestamp(value: &str) -> bool {
    parse_timestamp(value).is_none_or(|parsed| parsed.year() < 1901)
}

/// Collects publish times from a registration index, page, or standalone leaf.
///
/// Listed versions go into `times`; unlisted ones into `unlisted` for the
/// caller to resolve. Returns the `@id` of every page whose leaves are not
/// inlined and must be fetched separately.
pub(super) fn collect_publish_times(
    registration: &Value,
    times: &mut PublishTimes,
    unlisted: &mut Vec<UnlistedVersion>,
) -> Vec<String> {
    let mut external_pages = Vec::new();
    if registration.get("catalogEntry").is_some() {
        insert_leaf_time(registration, times, unlisted);
        return external_pages;
    }
    for page in items(registration) {
        match page.get("items").and_then(Value::as_array) {
            Some(leaves) => {
                for leaf in leaves {
                    insert_leaf_time(leaf, times, unlisted);
                }
            }
            None if page.get("catalogEntry").is_some() => insert_leaf_time(page, times, unlisted),
            None => {
                if let Some(id) = page.get("@id").and_then(Value::as_str) {
                    external_pages.push(id.to_owned());
                }
            }
        }
    }
    external_pages
}

/// Removes versions the policy does not allow from a flat-container index.
pub(super) fn filter_flatcontainer_index(
    index: &mut Value,
    times: &PublishTimes,
    policy: &ReleaseAgePolicy,
    now: DateTime<Utc>,
) -> usize {
    let Some(versions) = index.get_mut("versions").and_then(Value::as_array_mut) else {
        return 0;
    };
    let before = versions.len();
    versions.retain(|version| {
        version
            .as_str()
            .is_some_and(|version| version_allowed(times, version, policy, now))
    });
    before - versions.len()
}

/// Returns `true` when `version` was published long enough ago.
pub(in crate::repository::nuget) fn version_allowed(
    times: &PublishTimes,
    version: &str,
    policy: &ReleaseAgePolicy,
    now: DateTime<Utc>,
) -> bool {
    let published = times
        .get(&normalize_version(version))
        .map(String::as_str)
        .filter(|published| !is_sentinel_timestamp(published));
    policy.allows_timestamp(published, now)
}

/// Removes too-new leaves from a registration index or page document.
///
/// `lower`, `upper` and `count` are recomputed from what remains so they never
/// name a hidden version, and pages left empty are dropped. Pages whose leaves
/// are not inlined are narrowed using `times`. Returns the number of inline
/// leaves removed.
pub(super) fn filter_registration(
    registration: &mut Value,
    times: &PublishTimes,
    policy: &ReleaseAgePolicy,
    now: DateTime<Utc>,
) -> usize {
    let allowed = |version: &str| version_allowed(times, version, policy, now);
    let Some(entries) = registration.get_mut("items").and_then(Value::as_array_mut) else {
        return 0;
    };
    // A page document lists leaves directly; an index lists pages.
    let is_page_document = entries
        .iter()
        .any(|entry| entry.get("catalogEntry").is_some());
    let mut removed = 0;
    entries.retain_mut(|entry| {
        if entry.get("catalogEntry").is_some() {
            let keep = leaf_version(entry).is_some_and(&allowed);
            removed += usize::from(!keep);
            return keep;
        }
        match entry.get_mut("items").and_then(Value::as_array_mut) {
            Some(leaves) => {
                let before = leaves.len();
                leaves.retain(|leaf| leaf_version(leaf).is_some_and(&allowed));
                removed += before - leaves.len();
                let bounds = leaf_bounds(leaves);
                set_bounds(entry, bounds)
            }
            None => narrow_external_page(entry, times, &allowed),
        }
    });
    if is_page_document {
        let bounds = leaf_bounds(entries);
        set_bounds(registration, bounds);
    } else {
        let count = entries.len();
        registration["count"] = Value::from(count);
    }
    removed
}

/// Returns `true` when a filtered registration document has nothing left to serve.
pub(super) fn registration_is_empty(registration: &Value) -> bool {
    items(registration).next().is_none()
}

/// Orders two NuGet versions: up to four numeric parts, then SemVer
/// prerelease rules (a release sorts after its prereleases). Comparison is
/// case-insensitive and ignores build metadata.
pub(super) fn compare_versions(left: &str, right: &str) -> Ordering {
    VersionKey::parse(left).cmp(&VersionKey::parse(right))
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PrereleasePart {
    Numeric(u64),
    Text(String),
}

#[derive(Debug, PartialEq, Eq)]
struct VersionKey {
    numbers: [u64; 4],
    /// Empty for a release version.
    prerelease: Vec<PrereleasePart>,
}

impl VersionKey {
    fn parse(version: &str) -> Self {
        let normalized = normalize_version(version);
        let (core, prerelease) = match normalized.split_once('-') {
            Some((core, prerelease)) => (core, Some(prerelease)),
            None => (normalized.as_str(), None),
        };
        let mut numbers = [0; 4];
        for (slot, part) in numbers.iter_mut().zip(core.split('.')) {
            *slot = part.parse().unwrap_or(0);
        }
        let prerelease = prerelease
            .into_iter()
            .flat_map(|prerelease| prerelease.split('.'))
            .map(|part| match part.parse() {
                Ok(number) => PrereleasePart::Numeric(number),
                Err(_) => PrereleasePart::Text(part.to_owned()),
            })
            .collect();
        Self {
            numbers,
            prerelease,
        }
    }
}

impl Ord for VersionKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers).then_with(|| {
            match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.prerelease.cmp(&other.prerelease),
            }
        })
    }
}

impl PartialOrd for VersionKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// First version, last version and number of the given leaves.
fn leaf_bounds(leaves: &[Value]) -> Option<(String, String, usize)> {
    let lower = leaves.first().and_then(leaf_version)?;
    let upper = leaves.last().and_then(leaf_version)?;
    Some((lower.to_owned(), upper.to_owned(), leaves.len()))
}

/// Writes `lower`/`upper`/`count` on a page. Returns `false` when the page is
/// empty and must be dropped.
fn set_bounds(page: &mut Value, bounds: Option<(String, String, usize)>) -> bool {
    let Some((lower, upper, count)) = bounds else {
        page["count"] = Value::from(0);
        return false;
    };
    page["count"] = Value::from(count);
    // Only pages carry bounds; a document without them is left without.
    if page.get("lower").is_some() || page.get("upper").is_some() {
        page["lower"] = Value::from(lower);
        page["upper"] = Value::from(upper);
    }
    true
}

/// Narrows a page whose leaves are not inlined to the allowed versions inside
/// its `lower..=upper` range. Returns `false` when none remain.
fn narrow_external_page(
    page: &mut Value,
    times: &PublishTimes,
    allowed: &impl Fn(&str) -> bool,
) -> bool {
    let bound = |key: &str| page.get(key).and_then(Value::as_str).map(str::to_owned);
    let (Some(lower), Some(upper)) = (bound("lower"), bound("upper")) else {
        // Without a range the page cannot be judged; its leaves are still
        // filtered when the page itself is requested.
        return true;
    };
    let mut remaining: Vec<&str> = times
        .keys()
        .map(String::as_str)
        .filter(|version| {
            compare_versions(version, &lower) != Ordering::Less
                && compare_versions(version, &upper) != Ordering::Greater
                && allowed(version)
        })
        .collect();
    remaining.sort_by(|left, right| compare_versions(left, right));
    let (Some(first), Some(last)) = (remaining.first(), remaining.last()) else {
        return false;
    };
    let bounds = Some(((*first).to_owned(), (*last).to_owned(), remaining.len()));
    set_bounds(page, bounds)
}

/// Decodes a response body, transparently gunzipping it when needed.
/// nuget.org serves its SemVer 2.0 registration hive gzip-encoded.
pub(super) fn decode_body(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes.to_vec());
    }
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(bytes).read_to_end(&mut decoded)?;
    Ok(decoded)
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn leaf_version(leaf: &Value) -> Option<&str> {
    leaf.get("catalogEntry")?.get("version")?.as_str()
}

/// Commit time embedded in a nuget.org catalog leaf URL
/// (`.../catalog0/data/2026.10.23.23.06.32/<id>.<version>.json`).
fn catalog_commit_time(catalog_entry: &str) -> Option<String> {
    let mut segments = catalog_entry.rsplit('/');
    let _leaf = segments.next()?;
    let stamp = NaiveDateTime::parse_from_str(segments.next()?, "%Y.%m.%d.%H.%M.%S").ok()?;
    Some(stamp.and_utc().to_rfc3339())
}

fn insert_leaf_time(leaf: &Value, times: &mut PublishTimes, unlisted: &mut Vec<UnlistedVersion>) {
    let Some(entry) = leaf.get("catalogEntry") else {
        return;
    };
    let Some(version) = entry.get("version").and_then(Value::as_str) else {
        return;
    };
    let version = normalize_version(version);
    let published = entry.get("published").and_then(Value::as_str);
    let listed = entry.get("listed").and_then(Value::as_bool) != Some(false);
    if let Some(published) =
        published.filter(|published| listed && !is_sentinel_timestamp(published))
    {
        times.insert(version, published.to_owned());
        return;
    }
    let catalog_entry = entry.get("@id").and_then(Value::as_str).map(str::to_owned);
    // The catalog entry was committed after the version was created, so its
    // commit time bounds the publish time from above.
    let not_after = catalog_entry.as_deref().and_then(catalog_commit_time);
    unlisted.push(UnlistedVersion {
        version,
        catalog_entry,
        not_after,
    });
}

/// Real creation time recorded in a catalog leaf document, if it has one.
pub(super) fn catalog_created(catalog_leaf: &Value) -> Option<String> {
    catalog_leaf
        .get("created")
        .and_then(Value::as_str)
        .filter(|created| !is_sentinel_timestamp(created))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests;
