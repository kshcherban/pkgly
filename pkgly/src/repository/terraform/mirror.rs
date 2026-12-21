// ABOUTME: Builds Terraform Provider Network Mirror protocol responses.

use std::collections::BTreeMap;

use super::types::{
    MirrorArchive, MirrorIndex, MirrorVersion, ProviderReleaseMetadata, mirror_hash,
};

/// Converts available version strings into a mirror `index.json` payload.
pub fn registry_versions_to_mirror_index<'a>(
    versions: impl IntoIterator<Item = &'a str>,
) -> MirrorIndex {
    let map = versions
        .into_iter()
        .map(|version| (version.to_string(), BTreeMap::new()))
        .collect();
    MirrorIndex { versions: map }
}

/// Builds a relative archive download URL with an optional ticket query parameter.
pub fn build_mirror_archive_url(
    version: &str,
    os: &str,
    arch: &str,
    ticket: Option<&str>,
) -> String {
    match ticket {
        Some(ticket) => format!("{version}/download/{os}/{arch}?ticket={ticket}"),
        None => format!("{version}/download/{os}/{arch}"),
    }
}

/// Converts persisted release metadata into a mirror `{version}.json` payload.
/// Returns `None` if any advertised archive lacks a valid SHA-256 digest.
pub fn mirror_version_from_release(
    release: &ProviderReleaseMetadata,
    url_builder: &dyn Fn(&str, &str) -> String,
) -> Option<MirrorVersion> {
    let mut archives = BTreeMap::new();
    for (platform_key, platform) in &release.platforms {
        let hash = mirror_hash(&platform.shasum)?;
        archives.insert(
            platform_key.clone(),
            MirrorArchive {
                url: url_builder(&platform.os, &platform.arch),
                hashes: vec![hash],
            },
        );
    }
    Some(MirrorVersion { archives })
}
