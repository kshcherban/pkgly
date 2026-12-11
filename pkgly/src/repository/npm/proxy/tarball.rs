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

/// Finds the upstream tarball URL the packument in `bytes` declares for the
/// requested file: the `dist.tarball` of the requested version, or of any
/// version whose tarball has the requested file name.
pub(super) fn declared_tarball_url(bytes: &[u8], request: &TarballRequest) -> Option<Url> {
    #[derive(Deserialize)]
    struct Document {
        #[serde(default)]
        versions: HashMap<String, Version>,
    }
    #[derive(Deserialize)]
    struct Version {
        dist: Option<Dist>,
    }
    #[derive(Deserialize)]
    struct Dist {
        tarball: Option<String>,
    }
    fn tarball_of(version: &Version) -> Option<Url> {
        Url::parse(version.dist.as_ref()?.tarball.as_deref()?).ok()
    }

    let document: Document = serde_json::from_slice(bytes).ok()?;
    if let Some(url) = request
        .version
        .as_ref()
        .and_then(|version| document.versions.get(version))
        .and_then(tarball_of)
    {
        return Some(url);
    }
    document
        .versions
        .values()
        .filter_map(tarball_of)
        .find(|url| tarball_file_name(url).as_deref() == Some(request.file.as_str()))
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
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

/// Upstream URLs to try for a tarball, most trustworthy first:
///
/// 1. The packument's `dist.tarball` when it is on a configured route's own
///    origin (covers path prefixes such as `javascript-upstream/`).
/// 2. The conventional `<route>/<name>/-/<file>` URL on every route. This
///    keeps traffic on the configured route when the packument advertises
///    another host, which matters when the route is a gateway that adds
///    upstream credentials.
/// 3. The packument's `dist.tarball` on a foreign origin (a CDN).
///
/// Every candidate is still subject to the egress policy when it is fetched.
pub(super) fn upstream_tarball_candidates(
    routes: &[NpmProxyRoute],
    request: &TarballRequest,
    declared: Option<&Url>,
) -> Vec<Url> {
    let declared = declared.filter(|url| matches!(url.scheme(), "http" | "https"));
    let on_route_origin = declared.is_some_and(|declared| {
        routes.iter().any(|route| {
            Url::parse(route.url.as_str()).is_ok_and(|route| same_origin(&route, declared))
        })
    });
    let mut candidates: Vec<Url> = Vec::new();
    let mut push = |url: Url| {
        if !candidates.contains(&url) {
            candidates.push(url);
        }
    };
    if on_route_origin {
        declared.cloned().into_iter().for_each(&mut push);
    }
    routes
        .iter()
        .filter_map(|route| conventional_url(route, request))
        .for_each(&mut push);
    if !on_route_origin {
        declared.cloned().into_iter().for_each(&mut push);
    }
    candidates
}

#[cfg(test)]
mod tests;
