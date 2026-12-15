// ABOUTME: Maps npm tarball requests between client-facing URLs, cache paths and upstream URLs.
// ABOUTME: Keeps client URLs in the standard `<name>/-/<file>.tgz` shape for any upstream layout.
//! Tarball URL handling for the npm proxy.
//!
//! Upstream registries are free to host tarballs anywhere: under a different
//! path prefix (Chainguard serves rebuilt packages from `javascript-upstream/`
//! next to `javascript/`), or on another host entirely (a CDN). Clients of
//! this proxy must never see that layout. They always get the standard npm
//! shape `<repository>/<name>/-/<file>.tgz`, and the proxy works out where the
//! bytes really live when the tarball is requested.

use nr_core::storage::StoragePath;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use url::Url;

use super::super::{configs::NpmProxyRoute, utils::extract_version_from_file};
use crate::utils::upstream::{OutOfScope, UrlScope};
use nr_core::repository::proxy_url::ProxyURL;

/// A parsed tarball request `[<legacy prefix>/]<name>/-/<file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TarballRequest {
    /// Real package name, for example `vite` or `@aws-sdk/client-s3`.
    pub package: String,
    /// Tarball file name, for example `vite-8.4.1.tgz`.
    pub file: String,
    /// Version parsed from the file name, when it follows `<name>-<version>.tgz`.
    pub version: Option<String>,
    /// Cache path used by releases that kept the upstream path prefix
    /// (`packages/javascript/eslint/eslint-8.57.0.tgz`). Only set when the
    /// request carried such a prefix.
    pub legacy_cache_path: Option<StoragePath>,
}

impl TarballRequest {
    /// Parses the trailing `<name>/-/<file>` (or `@scope/<name>/-/<file>`)
    /// segments of `path`. Leading segments are an upstream path prefix that
    /// older releases leaked into client URLs; they are ignored for naming.
    pub(super) fn parse(path: &StoragePath) -> Option<Self> {
        if path.is_directory() {
            return None;
        }
        let components: Vec<String> = path.clone().into_iter().map(String::from).collect();
        let length = components.len();
        if length < 3 || components[length - 2] != "-" {
            return None;
        }
        let file = components[length - 1].clone();
        let name_index = length - 3;
        let scoped = name_index > 0 && components[name_index - 1].starts_with('@');
        let start = if scoped { name_index - 1 } else { name_index };
        let package = components[start..=name_index].join("/");
        if !is_valid_package_name(&package) {
            return None;
        }
        let legacy_cache_path = (start > 0).then(|| {
            StoragePath::from(format!(
                "packages/{}/{file}",
                components[..=name_index].join("/")
            ))
        });
        Some(Self {
            version: extract_version_from_file(&file, &package),
            package,
            file,
            legacy_cache_path,
        })
    }

    /// Canonical cache path: `packages/<name>/<file>`.
    pub(super) fn cache_path(&self) -> StoragePath {
        tarball_cache_path(&self.package, &self.file)
    }

    /// Cache paths to probe, canonical first.
    pub(super) fn cache_candidates(&self) -> Vec<StoragePath> {
        let mut candidates = vec![self.cache_path()];
        candidates.extend(self.legacy_cache_path.clone());
        candidates
    }

    /// Standard npm tarball path relative to a registry base.
    fn conventional_path(&self) -> String {
        format!("{}/-/{}", self.package, self.file)
    }
}

/// Canonical cache path of `file` belonging to `package`.
pub(super) fn tarball_cache_path(package: &str, file: &str) -> StoragePath {
    StoragePath::from(format!("packages/{package}/{file}"))
}

/// Accepts `name` and `@scope/name` made of characters that are safe to place
/// in a URL path and a storage path.
pub(super) fn is_valid_package_name(name: &str) -> bool {
    fn valid_segment(segment: &str) -> bool {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment != "-"
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-~!*'()".contains(c))
    }
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, package)| valid_segment(scope) && valid_segment(package)),
        None => valid_segment(name),
    }
}

/// Last path segment of an upstream tarball URL.
pub(super) fn tarball_file_name(url: &Url) -> Option<String> {
    url.path_segments()?
        .next_back()
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
}

/// Rewrites `manifest.dist.tarball` to `<base><name>/-/<file>`.
///
/// The name comes from the manifest (or `fallback_name`, the enclosing
/// packument's name); only the file name is taken from the upstream URL. The
/// upstream path prefix and host are never copied into the client URL.
pub(super) fn rewrite_manifest_tarball(
    manifest: &mut Value,
    base: &Url,
    fallback_name: Option<&str>,
) {
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .or(fallback_name)
        .filter(|name| is_valid_package_name(name))
        .map(str::to_owned);
    let Some(tarball) = manifest
        .get_mut("dist")
        .and_then(|dist| dist.get_mut("tarball"))
    else {
        return;
    };
    let Some(parsed) = tarball
        .as_str()
        .and_then(|url| Url::parse(url).or_else(|_| base.join(url)).ok())
    else {
        return;
    };
    let relative = match (name, tarball_file_name(&parsed)) {
        (Some(name), Some(file)) => format!("{name}/-/{file}"),
        // Without a usable name fall back to the trailing segments of the URL.
        _ => match TarballRequest::parse(&StoragePath::from(parsed.path())) {
            Some(request) => request.conventional_path(),
            None => parsed.path().trim_start_matches('/').to_owned(),
        },
    };
    if let Ok(rewritten) = base.join(&relative) {
        *tarball = Value::String(rewritten.to_string());
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct DeclaredTarball {
    pub version: String,
    pub url: Option<Url>,
    pub digest: Option<String>,
}

/// Resolve the URL and checksum from the same version, even for custom filenames.
pub(super) fn declared_tarball(bytes: &[u8], request: &TarballRequest) -> Option<DeclaredTarball> {
    #[derive(Deserialize)]
    struct Document {
        versions: HashMap<String, Version>,
    }
    #[derive(Deserialize)]
    struct Version {
        dist: Option<Dist>,
    }
    #[derive(Deserialize)]
    struct Dist {
        tarball: Option<String>,
        integrity: Option<String>,
        shasum: Option<String>,
    }

    let document: Document = serde_json::from_slice(bytes).ok()?;
    let (version, entry) = request
        .version
        .as_ref()
        .and_then(|version| document.versions.get_key_value(version))
        .or_else(|| {
            document.versions.iter().find(|(_, entry)| {
                entry
                    .dist
                    .as_ref()
                    .and_then(|dist| dist.tarball.as_deref())
                    .and_then(|url| Url::parse(url).ok())
                    .and_then(|url| tarball_file_name(&url))
                    .as_deref()
                    == Some(&request.file)
            })
        })?;
    let dist = entry.dist.as_ref()?;
    let digest = [dist.integrity.as_deref(), dist.shasum.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned);
    Some(DeclaredTarball {
        version: version.clone(),
        url: dist.tarball.as_ref().and_then(|url| Url::parse(url).ok()),
        digest,
    })
}

/// `<route>/<name>/-/<file>`: the tarball location every npm registry serves.
fn conventional_url(route: &NpmProxyRoute, request: &TarballRequest) -> Option<Url> {
    let mut url = Url::parse(route.url.as_str()).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(request.conventional_path().split('/'));
    Some(url)
}

/// The URL prefixes a proxy repository may fetch from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ProxyScope {
    /// The configured routes.
    pub routes: UrlScope,
    /// Routes plus `trusted_tarball_origins`.
    pub all: UrlScope,
}

impl ProxyScope {
    pub(super) fn new(routes: &[NpmProxyRoute], trusted: &[ProxyURL]) -> Self {
        let parse = |url: &ProxyURL| Url::parse(url.as_str()).ok();
        let route_urls: Vec<Url> = routes
            .iter()
            .filter_map(|route| parse(&route.url))
            .collect();
        let all = route_urls
            .iter()
            .cloned()
            .chain(trusted.iter().filter_map(parse));
        Self {
            all: UrlScope::new(all),
            routes: UrlScope::new(route_urls),
        }
    }
}

/// An upstream tarball location and how far its redirects may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TarballCandidate {
    pub url: Url,
    pub outside_scope: OutOfScope,
}

/// Upstream URLs to try for a tarball, most trustworthy first.
///
/// Where the proxy fetches from is decided by the repository's configuration,
/// not by upstream metadata. The packument's `dist.tarball` (`declared`) is
/// only a hint, and it is used only when it lies inside the repository scope:
///
/// 1. `declared`, when it is under a configured route.
/// 2. The conventional `<route>/<name>/-/<file>` URL on every route.
/// 3. `declared`, when it is under a `trusted_tarball_origins` prefix.
///
/// A declared URL anywhere else is dropped: it is never fetched or cached,
/// however the instance-wide egress policy would judge it.
///
/// Redirects answered by a route (1 and 2) may leave the scope, but only to a
/// public destination ([`OutOfScope::PublicOnly`]): the operator chose the
/// route, and registries commonly redirect downloads to public object storage.
/// A fetch that starts from metadata (3) must stay inside the scope on every
/// hop ([`OutOfScope::Refuse`]).
pub(super) fn upstream_tarball_candidates(
    routes: &[NpmProxyRoute],
    scope: &ProxyScope,
    request: &TarballRequest,
    declared: Option<&Url>,
) -> Vec<TarballCandidate> {
    let mut candidates: Vec<TarballCandidate> = Vec::new();
    let mut push = |url: Url, outside_scope: OutOfScope| {
        if !candidates.iter().any(|candidate| candidate.url == url) {
            candidates.push(TarballCandidate { url, outside_scope });
        }
    };
    let on_route = declared.filter(|url| scope.routes.contains(url));
    if let Some(declared) = on_route {
        push(declared.clone(), OutOfScope::PublicOnly);
    }
    for route in routes {
        if let Some(url) = conventional_url(route, request) {
            push(url, OutOfScope::PublicOnly);
        }
    }
    if let Some(declared) = declared.filter(|url| on_route.is_none() && scope.all.contains(url)) {
        push(declared.clone(), OutOfScope::Refuse);
    }
    candidates
}

#[cfg(test)]
mod tests;
