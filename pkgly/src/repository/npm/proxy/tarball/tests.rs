// ABOUTME: Tests npm tarball request parsing, client URL rewriting and upstream URL selection.
// ABOUTME: Covers path-prefixed upstreams, scoped packages, CDN hosts and legacy client URLs.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use nr_core::{repository::proxy_url::ProxyURL, storage::StoragePath};
use serde_json::{Value, json};
use url::Url;

use super::*;

fn route(url: &str) -> NpmProxyRoute {
    NpmProxyRoute {
        url: ProxyURL::try_from(url.to_owned()).expect("valid route url"),
        name: None,
    }
}

fn request(path: &str) -> TarballRequest {
    TarballRequest::parse(&StoragePath::from(path)).expect("tarball request")
}

fn base() -> Url {
    Url::parse("https://pkgly.test/repositories/main-s3/npm-proxy/").expect("base url")
}

fn rewritten(name: &str, tarball: &str) -> String {
    let mut manifest = json!({ "name": name, "dist": { "tarball": tarball } });
    rewrite_manifest_tarball(&mut manifest, &base(), None);
    manifest["dist"]["tarball"]
        .as_str()
        .expect("tarball string")
        .to_owned()
}

/// Candidate URLs with `+` (redirects may reach public hosts outside the
/// scope) or `=` (every hop must stay inside the scope) in front.
fn candidates_with(
    routes: &[NpmProxyRoute],
    trusted: &[&str],
    path: &str,
    declared: Option<&str>,
) -> Vec<String> {
    let trusted: Vec<ProxyURL> = trusted
        .iter()
        .map(|url| ProxyURL::try_from((*url).to_owned()).expect("trusted url"))
        .collect();
    let scope = ProxyScope::new(routes, &trusted);
    let declared = declared.map(|url| Url::parse(url).expect("declared url"));
    upstream_tarball_candidates(routes, &scope, &request(path), declared.as_ref())
        .iter()
        .map(|candidate| {
            let mark = match candidate.outside_scope {
                OutOfScope::PublicOnly => '+',
                OutOfScope::Refuse => '=',
            };
            format!("{mark}{}", candidate.url)
        })
        .collect()
}

fn candidates(routes: &[NpmProxyRoute], path: &str, declared: Option<&str>) -> Vec<String> {
    candidates_with(routes, &[], path, declared)
}

#[test]
fn parses_standard_unscoped_request() {
    let parsed = request("vite/-/vite-8.4.1.tgz");
    assert_eq!(parsed.package, "vite");
    assert_eq!(parsed.file, "vite-8.4.1.tgz");
    assert_eq!(parsed.version.as_deref(), Some("8.4.1"));
    assert_eq!(parsed.legacy_cache_path, None);
    assert_eq!(
        parsed.cache_path().to_string(),
        "packages/vite/vite-8.4.1.tgz"
    );
}

#[test]
fn parses_standard_scoped_request() {
    let parsed = request("@aws-sdk/client-s3/-/client-s3-3.700.0.tgz");
    assert_eq!(parsed.package, "@aws-sdk/client-s3");
    assert_eq!(parsed.version.as_deref(), Some("3.700.0"));
    assert_eq!(parsed.legacy_cache_path, None);
    assert_eq!(
        parsed.cache_path().to_string(),
        "packages/@aws-sdk/client-s3/client-s3-3.700.0.tgz"
    );
}

#[test]
fn legacy_prefixed_urls_resolve_to_the_real_package_name() {
    for (path, package, legacy) in [
        (
            "javascript/eslint/-/eslint-8.57.0.tgz",
            "eslint",
            "packages/javascript/eslint/eslint-8.57.0.tgz",
        ),
        (
            "javascript-upstream/vite/-/vite-8.4.1.tgz",
            "vite",
            "packages/javascript-upstream/vite/vite-8.4.1.tgz",
        ),
        (
            "javascript-upstream/@aws-sdk/client-s3/-/client-s3-3.700.0.tgz",
            "@aws-sdk/client-s3",
            "packages/javascript-upstream/@aws-sdk/client-s3/client-s3-3.700.0.tgz",
        ),
    ] {
        let parsed = request(path);
        assert_eq!(parsed.package, package, "{path}");
        assert!(parsed.version.is_some(), "{path}");
        assert_eq!(
            parsed.legacy_cache_path.as_ref().map(ToString::to_string),
            Some(legacy.to_owned()),
            "{path}"
        );
        let candidates: Vec<String> = parsed
            .cache_candidates()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(candidates[0], format!("packages/{package}/{}", parsed.file));
        assert_eq!(candidates[1], legacy);
    }
}

#[test]
fn non_tarball_paths_are_not_tarball_requests() {
    for path in [
        "vite",
        "vite/latest",
        "@scope/pkg",
        "@scope/pkg/1.0.0",
        "-/ping",
        "-/v1/search",
        "packages/vite/vite-8.4.1.tgz",
    ] {
        assert_eq!(
            TarballRequest::parse(&StoragePath::from(path)),
            None,
            "{path}"
        );
    }
}

#[test]
fn unusual_file_names_keep_the_package_but_have_no_version() {
    let parsed = request("vite/-/something-else.tgz");
    assert_eq!(parsed.package, "vite");
    assert_eq!(parsed.version, None);
}

#[test]
fn package_name_validation_rejects_url_and_path_tricks() {
    for name in ["vite", "@aws-sdk/client-s3", "left_pad.js", "JSONStream"] {
        assert!(is_valid_package_name(name), "{name}");
    }
    for name in [
        "",
        "..",
        "-",
        "a/b",
        "@scope",
        "@scope/",
        "@/pkg",
        "@scope/a/b",
        "http://evil.test/x",
        "evil:pkg",
        "a?b",
        "a#b",
        "a%2fb",
        "a b",
    ] {
        assert!(!is_valid_package_name(name), "{name}");
    }
}

#[test]
fn rewrite_drops_the_native_chainguard_prefix() {
    assert_eq!(
        rewritten(
            "eslint",
            "https://libraries.cgr.dev/javascript/eslint/-/eslint-8.57.0.tgz"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/eslint/-/eslint-8.57.0.tgz"
    );
}

#[test]
fn rewrite_drops_the_upstream_rebuild_prefix() {
    assert_eq!(
        rewritten(
            "vite",
            "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/vite/-/vite-8.4.1.tgz"
    );
}

#[test]
fn rewrite_keeps_scoped_packages_in_standard_shape() {
    assert_eq!(
        rewritten(
            "@aws-sdk/client-s3",
            "https://libraries.cgr.dev/javascript-upstream/@aws-sdk/client-s3/-/client-s3-3.700.0.tgz"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/@aws-sdk/client-s3/-/client-s3-3.700.0.tgz"
    );
}

#[test]
fn rewrite_hides_a_cdn_host_and_layout() {
    assert_eq!(
        rewritten(
            "@scope/pkg",
            "https://cdn.example.net/blobs/ab/cd/pkg-1.2.3.tgz?sig=abc"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/@scope/pkg/-/pkg-1.2.3.tgz"
    );
}

#[test]
fn rewrite_of_plain_npmjs_urls_is_unchanged_in_shape() {
    assert_eq!(
        rewritten(
            "left-pad",
            "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/left-pad/-/left-pad-1.3.0.tgz"
    );
    assert_eq!(
        rewritten(
            "@babel/core",
            "https://registry.npmjs.org/@babel/core/-/core-7.26.0.tgz"
        ),
        "https://pkgly.test/repositories/main-s3/npm-proxy/@babel/core/-/core-7.26.0.tgz"
    );
}

#[test]
fn rewrite_uses_the_packument_name_for_version_entries_without_one() {
    let mut manifest: Value = json!({
        "dist": { "tarball": "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz" }
    });
    rewrite_manifest_tarball(&mut manifest, &base(), Some("vite"));
    assert_eq!(
        manifest["dist"]["tarball"],
        "https://pkgly.test/repositories/main-s3/npm-proxy/vite/-/vite-8.4.1.tgz"
    );
}

#[test]
fn rewrite_without_a_usable_name_falls_back_to_the_url_tail() {
    for name in [
        Value::Null,
        json!("http://evil.test/x"),
        json!("../../admin"),
    ] {
        let mut manifest = json!({
            "name": name,
            "dist": { "tarball": "https://libraries.cgr.dev/javascript-upstream/@scope/pkg/-/pkg-1.0.0.tgz" }
        });
        rewrite_manifest_tarball(&mut manifest, &base(), None);
        assert_eq!(
            manifest["dist"]["tarball"],
            "https://pkgly.test/repositories/main-s3/npm-proxy/@scope/pkg/-/pkg-1.0.0.tgz"
        );
    }
}

#[test]
fn rewrite_never_leaves_the_repository_base() {
    let mut manifest = json!({
        "name": "evil:pkg",
        "dist": { "tarball": "https://cdn.example.net/blobs/x.tgz" }
    });
    rewrite_manifest_tarball(&mut manifest, &base(), None);
    let tarball = manifest["dist"]["tarball"].as_str().expect("tarball");
    assert!(tarball.starts_with(base().as_str()), "{tarball}");
}

#[test]
fn declared_url_is_read_from_the_requested_version() {
    let packument = json!({
        "name": "vite",
        "versions": {
            "8.4.0": { "dist": { "tarball": "https://libraries.cgr.dev/javascript/vite/-/vite-8.4.0.tgz" } },
            "8.4.1": { "dist": { "tarball": "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz" } }
        }
    })
    .to_string();
    let declared = declared_tarball(packument.as_bytes(), &request("vite/-/vite-8.4.1.tgz"));
    assert_eq!(
        declared
            .as_ref()
            .and_then(|d| d.url.as_ref())
            .map(Url::as_str),
        Some("https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz")
    );
    // A legacy client URL resolves to the same upstream location.
    let legacy = declared_tarball(
        packument.as_bytes(),
        &request("javascript-upstream/vite/-/vite-8.4.1.tgz"),
    );
    assert_eq!(legacy, declared);
}

#[test]
fn declared_url_falls_back_to_matching_the_file_name() {
    let packument = json!({
        "name": "odd",
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://cdn.example.net/blobs/odd-build7.tgz" } }
        }
    })
    .to_string();
    let declared = declared_tarball(packument.as_bytes(), &request("odd/-/odd-build7.tgz"));
    assert_eq!(
        declared
            .as_ref()
            .and_then(|d| d.url.as_ref())
            .map(Url::as_str),
        Some("https://cdn.example.net/blobs/odd-build7.tgz")
    );
}

#[test]
fn declared_url_is_absent_for_unknown_versions_and_bad_documents() {
    let packument = json!({
        "name": "vite",
        "versions": { "8.4.0": { "dist": { "tarball": "not a url" } } }
    })
    .to_string();
    assert_eq!(
        declared_tarball(packument.as_bytes(), &request("vite/-/vite-8.4.0.tgz"))
            .and_then(|d| d.url),
        None
    );
    assert_eq!(
        declared_tarball(packument.as_bytes(), &request("vite/-/vite-9.9.9.tgz")),
        None
    );
    assert_eq!(
        declared_tarball(b"<html>", &request("vite/-/vite-8.4.0.tgz")),
        None
    );
}

#[test]
fn plain_npmjs_uses_the_declared_url_once() {
    let routes = [route("https://registry.npmjs.org")];
    assert_eq!(
        candidates(
            &routes,
            "left-pad/-/left-pad-1.3.0.tgz",
            Some("https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz"),
        ),
        ["+https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz"]
    );
}

#[test]
fn declared_urls_under_a_route_are_fetched_where_upstream_says() {
    let routes = [route("https://registry.example.com/npm")];
    assert_eq!(
        candidates(
            &routes,
            "vite/-/vite-8.4.1.tgz",
            Some("https://registry.example.com/npm/blobs/ab/vite-8.4.1.tgz"),
        ),
        [
            "+https://registry.example.com/npm/blobs/ab/vite-8.4.1.tgz",
            "+https://registry.example.com/npm/vite/-/vite-8.4.1.tgz",
        ]
    );
}

/// Metadata may not steer the proxy to another path on a route's host: that
/// host can serve unrelated things (an admin API behind the same gateway).
#[test]
fn declared_urls_on_a_route_host_but_outside_its_path_are_dropped() {
    let routes = [route("https://libraries.cgr.dev/javascript")];
    for declared in [
        "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz",
        "https://libraries.cgr.dev/admin/secrets",
        "https://libraries.cgr.dev/javascript/../admin/vite-8.4.1.tgz",
        "https://libraries.cgr.dev/javascript%2F..%2Fadmin/vite-8.4.1.tgz",
        "http://libraries.cgr.dev/javascript/vite/-/vite-8.4.1.tgz",
        "https://libraries.cgr.dev:8443/javascript/vite/-/vite-8.4.1.tgz",
    ] {
        assert_eq!(
            candidates(&routes, "vite/-/vite-8.4.1.tgz", Some(declared)),
            ["+https://libraries.cgr.dev/javascript/vite/-/vite-8.4.1.tgz"],
            "{declared}"
        );
    }
}

#[test]
fn foreign_declared_hosts_are_never_fetched_unless_trusted() {
    // The route is a gateway in front of the registry; the packument still
    // advertises the registry's own host. Only the route is contacted, and the
    // conventional URL never contains the upstream path prefix.
    let routes = [route("https://pkgly.skyslope.com/chainguard/javascript")];
    for path in [
        "vite/-/vite-8.4.1.tgz",
        "javascript-upstream/vite/-/vite-8.4.1.tgz",
    ] {
        assert_eq!(
            candidates(
                &routes,
                path,
                Some("https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz"),
            ),
            ["+https://pkgly.skyslope.com/chainguard/javascript/vite/-/vite-8.4.1.tgz"],
            "{path}"
        );
    }
    // An internal service that the instance-wide egress policy allows for
    // some other integration is still outside this repository's scope.
    assert_eq!(
        candidates(
            &routes,
            "vite/-/vite-8.4.1.tgz",
            Some("http://10.0.0.5:8080/internal/vite-8.4.1.tgz"),
        ),
        ["+https://pkgly.skyslope.com/chainguard/javascript/vite/-/vite-8.4.1.tgz"]
    );
}

#[test]
fn trusted_origins_are_a_fallback_after_every_route_and_keep_redirects_in_scope() {
    let routes = [
        route("https://registry.example.com/npm/"),
        route("https://mirror.example.org"),
    ];
    let trusted = ["https://cdn.example.net/blobs/"];
    assert_eq!(
        candidates_with(
            &routes,
            &trusted,
            "@scope/pkg/-/pkg-1.2.3.tgz",
            Some("https://cdn.example.net/blobs/ab/pkg-1.2.3.tgz"),
        ),
        [
            "+https://registry.example.com/npm/@scope/pkg/-/pkg-1.2.3.tgz",
            "+https://mirror.example.org/@scope/pkg/-/pkg-1.2.3.tgz",
            "=https://cdn.example.net/blobs/ab/pkg-1.2.3.tgz",
        ]
    );
    // Same trusted host, path outside the trusted prefix.
    for declared in [
        "https://cdn.example.net/private/pkg-1.2.3.tgz",
        "https://cdn.example.net/blobs-other/pkg-1.2.3.tgz",
        "https://cdn.example.net/blobs/../private/pkg-1.2.3.tgz",
    ] {
        assert_eq!(
            candidates_with(
                &routes,
                &trusted,
                "@scope/pkg/-/pkg-1.2.3.tgz",
                Some(declared)
            )
            .len(),
            2,
            "{declared}"
        );
    }
}

#[test]
fn without_a_packument_only_conventional_urls_are_tried() {
    let routes = [route("https://pkgly.skyslope.com/chainguard/javascript")];
    assert_eq!(
        candidates(&routes, "javascript/eslint/-/eslint-8.57.0.tgz", None),
        ["+https://pkgly.skyslope.com/chainguard/javascript/eslint/-/eslint-8.57.0.tgz"]
    );
}

#[test]
fn conventional_url_keeps_a_package_named_like_the_route_suffix() {
    let routes = [route("https://registry.example.com/npm")];
    assert_eq!(
        candidates(&routes, "npm/-/npm-10.9.0.tgz", None),
        ["+https://registry.example.com/npm/npm/-/npm-10.9.0.tgz"]
    );
}

#[test]
fn non_http_declared_urls_are_never_candidates() {
    let routes = [route("https://registry.npmjs.org")];
    assert_eq!(
        candidates(
            &routes,
            "left-pad/-/left-pad-1.3.0.tgz",
            Some("file:///etc/passwd"),
        ),
        ["+https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz"]
    );
}

#[test]
fn declaration_matches_integrity_to_version_and_falls_back_to_shasum() {
    let document = json!({"versions":{
        "1.0.0":{"dist":{"integrity":"sha512-AA==","shasum":"ignore"}},
        "2.0.0":{"dist":{"integrity":"  ","shasum":"fallback","tarball":"https://example.com/odd-build7.tgz"}}
    }}).to_string();
    let first = declared_tarball(document.as_bytes(), &request("odd/-/odd-1.0.0.tgz")).unwrap();
    assert_eq!(first.digest.as_deref(), Some("sha512-AA=="));
    assert!(first.url.is_none());
    let second = declared_tarball(document.as_bytes(), &request("odd/-/odd-build7.tgz")).unwrap();
    assert_eq!(second.digest.as_deref(), Some("fallback"));
    assert_eq!(second.version, "2.0.0");
}
