#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use crate::repository::proxy_indexing::{ProxyIndexing, ProxyIndexingError};
use crate::repository::test_helpers::test_storage;
use async_trait::async_trait;
use axum::body::to_bytes;
use bytes::Bytes;
use http::Request;
use nr_core::repository::project::{ProxyArtifactKey, ProxyArtifactMeta};
use nr_storage::{FileContent, StorageFile};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::Mutex;
use uuid::Uuid;

#[test]
fn cache_path_for_scoped_package() {
    let path = StoragePath::from("@scope/package/-/package-1.0.0.tgz");
    let cache = cache_path_for_npm_proxy(&path).expect("cache path");
    assert_eq!(
        cache.to_string(),
        "packages/@scope/package/package-1.0.0.tgz"
    );
}

#[test]
fn cache_path_for_unscoped_package() {
    let path = StoragePath::from("left-pad/-/left-pad-1.3.0.tgz");
    let cache = cache_path_for_npm_proxy(&path).expect("cache path");
    assert_eq!(cache.to_string(), "packages/left-pad/left-pad-1.3.0.tgz");
}

#[test]
fn cache_path_requires_tarball_segment() {
    let path = StoragePath::from("left-pad/latest");
    assert!(cache_path_for_npm_proxy(&path).is_none());
}

#[test]
fn metadata_cache_path_is_separate_from_scoped_package_paths() {
    let path = StoragePath::from("@babel/code-frame");
    let cache = metadata_cache_path_for_npm_proxy(&path);

    assert_eq!(
        cache.to_string(),
        "metadata-v2/packages/@babel/code-frame/document.json"
    );
}

#[test]
fn metadata_cache_path_uses_a_file_for_the_registry_root() {
    let cache = metadata_cache_path_for_npm_proxy(&StoragePath::default());

    assert_eq!(cache.to_string(), "metadata-v2/root/document.json");
}

#[test]
fn strip_suffix_ignore_ascii_case_rejects_non_utf8_boundaries() {
    assert_eq!(strip_suffix_ignore_ascii_case("é", "x"), None);
}

#[test]
fn normalize_routes_adds_default_when_empty() {
    let routes = normalize_routes(Vec::new());
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0], DEFAULT_ROUTE.clone());
}

#[test]
fn normalize_routes_keeps_existing_entries() {
    let custom = NpmProxyRoute {
        url: ProxyURL::try_from(String::from("https://mirror.npm.internal")).expect("valid url"),
        name: Some("mirror".to_string()),
    };
    let routes = normalize_routes(vec![custom.clone()]);
    assert_eq!(routes, vec![custom]);
}

fn npm_tarball_path() -> StoragePath {
    StoragePath::from("packages/@scope/package/package-1.2.3.tgz")
}

#[test]
fn npm_proxy_meta_from_cache_path_parses_scoped_tarball() {
    let path = npm_tarball_path();
    let meta =
        super::npm_proxy_meta_from_cache_path(&path, &[0; 4096], None, None).expect("metadata");
    assert_eq!(meta.package_name, "@scope/package");
    assert_eq!(meta.package_key, "@scope/package");
    assert_eq!(meta.version.as_deref(), Some("1.2.3"));
    assert_eq!(meta.cache_path, path.to_string());
    assert_eq!(meta.size, Some(4096));
}

#[test]
fn npm_proxy_meta_from_cache_path_handles_unscoped_tarball() {
    let path = StoragePath::from("packages/left-pad/left-pad-1.3.0.tgz");
    let meta =
        super::npm_proxy_meta_from_cache_path(&path, &[0; 1024], None, None).expect("metadata");
    assert_eq!(meta.package_name, "left-pad");
    assert_eq!(meta.package_key, "left-pad");
    assert_eq!(meta.version.as_deref(), Some("1.3.0"));
}

#[test]
fn npm_proxy_key_from_cache_path_parses_scoped_tarball() {
    let path = npm_tarball_path();
    let key = super::npm_proxy_key_from_cache_path(&path).expect("key");
    assert_eq!(key.package_key, "@scope/package");
    assert_eq!(key.version.as_deref(), Some("1.2.3"));
    assert_eq!(key.cache_path, Some(path.to_string()));
}

#[tokio::test]
async fn metadata_tarball_urls_rewritten_to_proxy_base() {
    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();

    let body = r#"{
        "name": "@scope/pkg",
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://registry.npmjs.org/@scope/pkg/-/pkg-1.0.0.tgz" } }
        }
    }"#;

    let tempdir = tempdir().unwrap();
    let meta_path = tempdir.path().join("package.json");
    std::fs::write(&meta_path, body).unwrap();
    let meta = nr_storage::StorageFileMeta::read_from_file(&meta_path).unwrap();

    let file = StorageFile::File {
        meta,
        content: nr_storage::StorageFileReader::Bytes(nr_storage::FileContentBytes::Bytes(
            Bytes::from(body),
        )),
    };

    let path = StoragePath::from("@scope/pkg");
    let response = super::render_metadata(&parts, &path, file, None)
        .await
        .expect("rewrite works")
        .expect("metadata response");

    let RepoResponse::Other(resp) = response else {
        panic!("expected Other response");
    };

    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body bytes");
    let rewritten: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let tarball = rewritten["versions"]["1.0.0"]["dist"]["tarball"]
        .as_str()
        .unwrap();
    assert_eq!(
        tarball,
        "https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg/-/pkg-1.0.0.tgz"
    );
}

#[tokio::test]
async fn metadata_tarball_urls_rewritten_for_yarn_escaped_scoped_request() {
    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/abc/npm-proxy/@scope%2fpkg")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();

    let body = r#"{
        "name": "@scope/pkg",
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://registry.npmjs.org/@scope/pkg/-/pkg-1.0.0.tgz" } }
        }
    }"#;

    let tempdir = tempdir().unwrap();
    let meta_path = tempdir.path().join("package.json");
    std::fs::write(&meta_path, body).unwrap();
    let meta = nr_storage::StorageFileMeta::read_from_file(&meta_path).unwrap();

    let file = StorageFile::File {
        meta,
        content: nr_storage::StorageFileReader::Bytes(nr_storage::FileContentBytes::Bytes(
            Bytes::from(body),
        )),
    };

    let path = StoragePath::from("@scope/pkg");
    let response = super::render_metadata(&parts, &path, file, None)
        .await
        .expect("rewrite works")
        .expect("metadata response");

    let RepoResponse::Other(response) = response else {
        panic!("expected Other response");
    };
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body bytes");
    let rewritten: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(
        rewritten["versions"]["1.0.0"]["dist"]["tarball"].as_str(),
        Some("https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg/-/pkg-1.0.0.tgz")
    );
}

#[tokio::test]
async fn serve_cached_response_rewrites_metadata_tarballs() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("@scope/pkg");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);
    let metadata = br#"{
        "name": "@scope/pkg",
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://registry.npmjs.org/@scope/pkg/-/pkg-1.0.0.tgz" } }
        }
    }"#;

    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(metadata)),
            &cache_path,
        )
        .await
        .expect("write metadata");

    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();

    let response = super::serve_cached_response(
        &parts,
        &storage,
        repository_id,
        &path,
        &cache_path,
        true,
        None,
    )
    .await
    .expect("rewrite succeeds")
    .expect("response exists");

    let RepoResponse::Other(resp) = response else {
        panic!("expected Other response");
    };

    let body = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read rewritten body");
    let rewritten: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let tarball = rewritten["versions"]["1.0.0"]["dist"]["tarball"]
        .as_str()
        .expect("tarball string");

    assert_eq!(
        tarball,
        "https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg/-/pkg-1.0.0.tgz"
    );
}

#[tokio::test]
async fn serve_cached_response_falls_back_to_legacy_metadata_cache() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("@scope/pkg");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);
    let metadata = br#"{
        "name": "@scope/pkg",
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://registry.npmjs.org/@scope/pkg/-/pkg-1.0.0.tgz" } }
        }
    }"#;

    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(metadata)),
            &path,
        )
        .await
        .expect("write legacy metadata");

    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();

    let response = super::serve_cached_response(
        &parts,
        &storage,
        repository_id,
        &path,
        &cache_path,
        true,
        None,
    )
    .await
    .expect("cache lookup succeeds")
    .expect("legacy cache response exists");

    let RepoResponse::Other(response) = response else {
        panic!("expected rewritten metadata response");
    };
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read rewritten body");
    let rewritten: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(
        rewritten["versions"]["1.0.0"]["dist"]["tarball"].as_str(),
        Some("https://pkgly.test/repositories/abc/npm-proxy/@scope/pkg/-/pkg-1.0.0.tgz")
    );
}

#[tokio::test]
async fn cached_file_information_falls_back_to_legacy_metadata_cache() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("@scope/pkg");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);

    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(b"legacy metadata")),
            &path,
        )
        .await
        .expect("write legacy metadata");

    let metadata =
        super::cached_file_information(&storage, repository_id, &cache_path, Some(&path))
            .await
            .expect("cache lookup succeeds")
            .expect("legacy metadata exists");

    assert_eq!(metadata.name(), "pkg");
}

#[tokio::test]
async fn serve_cached_response_ignores_a_directory_at_cache_path() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("@scope/pkg");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);
    let nested_path = cache_path.clone().push("unexpected.json");

    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(b"unexpected")),
            &nested_path,
        )
        .await
        .expect("seed malformed cache directory");

    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/abc/npm-proxy/@scope%2fpkg")
        .body(())
        .unwrap()
        .into_parts();

    let response = super::serve_cached_response(
        &parts,
        &storage,
        repository_id,
        &path,
        &cache_path,
        true,
        None,
    )
    .await
    .expect("cache lookup succeeds");

    assert!(response.is_none());
}

#[derive(Clone, Default)]
struct RecordingIndexer {
    recorded: Arc<Mutex<Vec<ProxyArtifactMeta>>>,
}

impl RecordingIndexer {
    async fn recorded(&self) -> Vec<ProxyArtifactMeta> {
        self.recorded.lock().await.clone()
    }
}

#[async_trait]
impl ProxyIndexing for RecordingIndexer {
    async fn record_cached_artifact(
        &self,
        meta: ProxyArtifactMeta,
    ) -> Result<(), ProxyIndexingError> {
        self.recorded.lock().await.push(meta);
        Ok(())
    }

    async fn evict_cached_artifact(
        &self,
        _key: ProxyArtifactKey,
    ) -> Result<(), ProxyIndexingError> {
        Ok(())
    }
}

#[test]
fn prerelease_cache_index_keeps_the_complete_version() {
    let path = StoragePath::from("packages/@scope/my-lib/my-lib-1.2.3-beta.1+build.4.tgz");
    let key = super::npm_proxy_key_from_cache_path(&path).expect("prerelease cache key");
    assert_eq!(key.package_key, "@scope/my-lib");
    assert_eq!(key.version.as_deref(), Some("1.2.3-beta.1+build.4"));
}

#[test]
fn percent_escape_case_keeps_the_same_registry_base() {
    for path in [
        "/Store/Npm/@scope%2fpkg",
        "/Store/Npm/@scope%2Fpkg",
        "/Store/Npm/@scope/pkg",
        "/Store/Npm/%40scope%2Fpkg",
        "/Store/Npm/%40scope/pkg",
    ] {
        assert_eq!(
            super::repository_base_path(path, &StoragePath::from("@scope/pkg")),
            Some("/repositories/Store/Npm".into())
        );
    }
}

#[tokio::test]
async fn metadata_tarballs_preserve_https_behind_a_reverse_proxy() {
    let (parts, _) = Request::builder()
        .uri("/repositories/store/npm/demo")
        .header(http::header::HOST, "registry.test")
        .header("x-forwarded-proto", "https")
        .body(())
        .unwrap()
        .into_parts();
    let body = r#"{"versions":{"1.0.0":{"dist":{"tarball":"https://registry.npmjs.org/demo/-/demo-1.0.0.tgz"}}}}"#;
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("metadata.json");
    std::fs::write(&file_path, body).unwrap();
    let file = StorageFile::File {
        meta: nr_storage::StorageFileMeta::read_from_file(&file_path).unwrap(),
        content: nr_storage::StorageFileReader::Bytes(nr_storage::FileContentBytes::Bytes(
            Bytes::from_static(body.as_bytes()),
        )),
    };
    let response = super::render_metadata(&parts, &StoragePath::from("demo"), file, None)
        .await
        .unwrap()
        .unwrap();
    let RepoResponse::Other(response) = response else {
        panic!("expected metadata")
    };
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value["versions"]["1.0.0"]["dist"]["tarball"],
        "https://registry.test/repositories/store/npm/demo/-/demo-1.0.0.tgz"
    );
}

#[test]
fn proxy_cache_keys_preserve_prerelease_and_build_case() {
    for package in ["my-hyphenated-lib", "@scope/my-hyphenated-lib"] {
        for version in ["1.2.3-RC.1+Build.X", "1.2.3-rc.1+build.x"] {
            let name = package.rsplit('/').next().unwrap();
            let path = StoragePath::from(format!("packages/{package}/{name}-{version}.tgz"));
            let key = super::npm_proxy_key_from_cache_path(&path).unwrap();
            assert_eq!(key.package_key, package);
            assert_eq!(key.version.as_deref(), Some(version));
        }
    }
}

#[test]
fn metadata_cache_files_never_block_other_package_or_version_paths() {
    for (first, second) in [
        ("demo", "demo/1.0.0-beta.1"),
        ("demo", "demo.json/1.0.0-beta.1"),
        ("@scope/demo", "@scope/demo/1.0.0-beta.1"),
    ] {
        let first = metadata_cache_path_for_npm_proxy(&StoragePath::from(first)).to_string();
        let second = metadata_cache_path_for_npm_proxy(&StoragePath::from(second)).to_string();
        assert!(
            !second.starts_with(&format!("{first}/")),
            "{first} blocks {second}"
        );
        assert_ne!(first, second);
    }
}

#[tokio::test]
async fn exact_version_metadata_rewrites_its_tarball_url() {
    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/store/npm-proxy/@scope/pkg/1.2.3-rc.1+Build.7")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();
    let body = br#"{"name":"@scope/pkg","version":"1.2.3-rc.1+Build.7","dist":{"tarball":"https://upstream.test/@scope/pkg/-/pkg-1.2.3-rc.1+Build.7.tgz"}}"#;
    let root = tempdir().unwrap();
    let path = root.path().join("manifest.json");
    std::fs::write(&path, body).unwrap();
    let file = StorageFile::File {
        meta: nr_storage::StorageFileMeta::read_from_file(&path).unwrap(),
        content: nr_storage::StorageFileReader::Bytes(nr_storage::FileContentBytes::Bytes(
            Bytes::from_static(body),
        )),
    };
    let response = super::render_metadata(
        &parts,
        &StoragePath::from("@scope/pkg/1.2.3-rc.1+Build.7"),
        file,
        None,
    )
    .await
    .unwrap()
    .unwrap()
    .into_response_default();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let metadata: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        metadata["dist"]["tarball"],
        "https://pkgly.test/repositories/store/npm-proxy/@scope/pkg/-/pkg-1.2.3-rc.1+Build.7.tgz"
    );
}

#[tokio::test]
async fn metadata_cache_upgrade_reads_previous_namespace_without_upstream() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("@scope/pkg");
    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(b"cached document")),
            &StoragePath::from("metadata/@scope/pkg"),
        )
        .await
        .unwrap();
    let cached = super::open_cached_file(
        &storage,
        repository_id,
        &metadata_cache_path_for_npm_proxy(&path),
        Some(&path),
    )
    .await
    .unwrap();
    assert!(
        cached.is_some(),
        "old metadata cache must remain usable without an upstream"
    );
    let version_path = StoragePath::from("@scope/pkg/1.0.0-beta.1");
    assert!(
        super::open_cached_file(
            &storage,
            repository_id,
            &metadata_cache_path_for_npm_proxy(&version_path),
            Some(&version_path)
        )
        .await
        .unwrap()
        .is_none(),
        "an older package cache file must not block a version cache miss"
    );
}

fn test_release_age_policy() -> ReleaseAgePolicy {
    ReleaseAgePolicy::from_config(&crate::repository::proxy::release_age::ReleaseAgeConfig {
        minimum_release_age_hours: 72,
        release_age_exclusions: Vec::new(),
    })
    .expect("policy enabled")
}

#[tokio::test]
async fn serve_cached_response_hides_versions_newer_than_release_age() {
    let repository_id = Uuid::new_v4();
    let storage = test_storage().await;
    let path = StoragePath::from("demo");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);
    let fresh = Utc::now().to_rfc3339();
    let metadata = serde_json::json!({
        "name": "demo",
        "dist-tags": { "latest": "2.0.0" },
        "versions": {
            "1.0.0": { "dist": { "tarball": "https://registry.npmjs.org/demo/-/demo-1.0.0.tgz" } },
            "2.0.0": { "dist": { "tarball": "https://registry.npmjs.org/demo/-/demo-2.0.0.tgz" } }
        },
        "time": { "1.0.0": "2020-01-01T00:00:00.000Z", "2.0.0": fresh }
    });
    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from(serde_json::to_vec(&metadata).unwrap())),
            &cache_path,
        )
        .await
        .expect("write metadata");

    // No Host header: the policy must still apply even though URLs are not rewritten.
    let (parts, _) = Request::builder()
        .uri("/demo")
        .body(())
        .unwrap()
        .into_parts();
    let policy = test_release_age_policy();
    let response = super::serve_cached_response(
        &parts,
        &storage,
        repository_id,
        &path,
        &cache_path,
        true,
        Some(&policy),
    )
    .await
    .expect("render succeeds")
    .expect("response exists");

    let RepoResponse::Other(resp) = response else {
        panic!("expected Other response");
    };
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let filtered: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(filtered["versions"].get("2.0.0").is_none());
    assert!(filtered["versions"].get("1.0.0").is_some());
    assert_eq!(filtered["dist-tags"]["latest"], "1.0.0");
}

#[test]
fn proxy_config_release_age_fields_are_optional_and_flat() {
    let legacy: super::NpmProxyConfig = serde_json::from_value(serde_json::json!({
        "routes": [{ "url": "https://registry.npmjs.org" }]
    }))
    .unwrap();
    assert_eq!(legacy.release_age.minimum_release_age_hours, 0);

    let config: super::NpmProxyConfig = serde_json::from_value(serde_json::json!({
        "routes": [],
        "minimum_release_age_hours": 72,
        "release_age_exclusions": ["@my-org/*"]
    }))
    .unwrap();
    assert_eq!(config.release_age.minimum_release_age_hours, 72);
    let round_trip = serde_json::to_value(&config).unwrap();
    assert_eq!(round_trip["minimum_release_age_hours"], 72);
}

#[test]
fn cache_path_ignores_upstream_path_prefixes_in_legacy_client_urls() {
    for (path, expected) in [
        (
            "javascript/eslint/-/eslint-8.57.0.tgz",
            "packages/eslint/eslint-8.57.0.tgz",
        ),
        (
            "javascript-upstream/vite/-/vite-8.4.1.tgz",
            "packages/vite/vite-8.4.1.tgz",
        ),
        (
            "javascript-upstream/@aws-sdk/client-s3/-/client-s3-3.700.0.tgz",
            "packages/@aws-sdk/client-s3/client-s3-3.700.0.tgz",
        ),
    ] {
        let cache = cache_path_for_npm_proxy(&StoragePath::from(path)).expect("cache path");
        assert_eq!(cache.to_string(), expected, "{path}");
        let key = npm_proxy_key_from_cache_path(&cache).expect("catalog key");
        assert!(!key.package_key.starts_with("javascript"), "{path}");
    }
}

#[test]
fn cache_path_keeps_canonical_package_paths() {
    let path = StoragePath::from("packages/@scope/package/package-1.2.3.tgz");
    assert_eq!(cache_path_for_npm_proxy(&path), Some(path));
}

#[tokio::test]
async fn prefixed_tarballs_use_the_real_package_key_and_stored_bytes() {
    let metadata = br#"{
        "name": "vite",
        "versions": {
            "8.4.0": { "version": "8.4.0", "dist": {
                "tarball": "https://libraries.cgr.dev/javascript/vite/-/vite-8.4.0.tgz" } },
            "8.4.1": { "version": "8.4.1", "dist": {
                "tarball": "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz" } }
        }
    }"#;
    let indexer = RecordingIndexer::default();
    for request in [
        "vite/-/vite-8.4.0.tgz",
        "vite/-/vite-8.4.1.tgz",
        "javascript-upstream/vite/-/vite-8.4.1.tgz",
    ] {
        let cache_path = cache_path_for_npm_proxy(&StoragePath::from(request)).expect("cache path");
        let request = TarballRequest::parse(&StoragePath::from(request)).unwrap();
        let declared = tarball::declared_tarball(metadata, &request).unwrap();
        super::record_npm_proxy_cache_hit(
            &indexer,
            &cache_path,
            b"abc",
            declared.url.as_ref(),
            Some(&declared),
        )
        .await
        .expect("tarball indexed");
    }

    let recorded = indexer.recorded().await;
    assert_eq!(recorded.len(), 3);
    for meta in &recorded {
        let version = meta.version.as_deref().expect("version");
        assert_eq!(meta.package_key, "vite");
        assert_eq!(meta.size, Some(3));
        assert_eq!(
            meta.content_digest.as_deref(),
            Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(meta.cache_path, format!("packages/vite/vite-{version}.tgz"));
    }
}

#[tokio::test]
async fn packument_tarballs_are_rewritten_to_standard_client_urls() {
    let (parts, _) = Request::builder()
        .uri("https://pkgly.test/repositories/main-s3/npm-proxy/vite")
        .header(http::header::HOST, "pkgly.test")
        .body(())
        .unwrap()
        .into_parts();
    let body = br#"{
        "name": "vite",
        "versions": {
            "8.4.0": { "name": "vite", "dist": {
                "tarball": "https://libraries.cgr.dev/javascript/vite/-/vite-8.4.0.tgz" } },
            "8.4.1": { "dist": {
                "tarball": "https://libraries.cgr.dev/javascript-upstream/vite/-/vite-8.4.1.tgz" } }
        }
    }"#;
    let root = tempdir().unwrap();
    let file_path = root.path().join("packument.json");
    std::fs::write(&file_path, body).unwrap();
    let file = StorageFile::File {
        meta: nr_storage::StorageFileMeta::read_from_file(&file_path).unwrap(),
        content: nr_storage::StorageFileReader::Bytes(nr_storage::FileContentBytes::Bytes(
            Bytes::from_static(body),
        )),
    };
    let response = super::render_metadata(&parts, &StoragePath::from("vite"), file, None)
        .await
        .unwrap()
        .unwrap()
        .into_response_default();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let rewritten: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for version in ["8.4.0", "8.4.1"] {
        assert_eq!(
            rewritten["versions"][version]["dist"]["tarball"],
            format!("https://pkgly.test/repositories/main-s3/npm-proxy/vite/-/vite-{version}.tgz")
        );
    }
}

#[tokio::test]
async fn declared_version_wins_over_a_misleading_tarball_filename() {
    let metadata = br#"{"versions":{"2.0.0":{"dist":{
        "tarball":"https://registry.example/demo/-/demo-1.0.0.tgz","integrity":"sha512-Ag=="
    }}}}"#;
    let request = TarballRequest::parse(&StoragePath::from("demo/-/demo-1.0.0.tgz")).unwrap();
    let declaration = tarball::declared_tarball(metadata, &request).unwrap();
    let indexer = RecordingIndexer::default();
    super::record_npm_proxy_cache_hit(
        &indexer,
        &request.cache_path(),
        b"abc",
        declaration.url.as_ref(),
        Some(&declaration),
    )
    .await
    .unwrap();
    let recorded = indexer.recorded().await;
    assert_eq!(recorded[0].version.as_deref(), Some("2.0.0"));
    assert_eq!(recorded[0].upstream_digest.as_deref(), Some("sha512-Ag=="));
}

#[tokio::test]
async fn offline_registry_root_returns_minimal_valid_json_when_uncached() {
    let storage = test_storage().await;
    let repository_id = Uuid::new_v4();
    let root = StoragePath::default();

    let get_resp = super::serve_cached_registry_root(&storage, repository_id, &root, true)
        .await
        .expect("offline root GET succeeds")
        .into_response_default();
    assert_eq!(get_resp.status(), StatusCode::OK);
    assert_eq!(
        get_resp
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let body = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(parsed, serde_json::json!({ "db_name": "registry" }));

    let head_resp = super::serve_cached_registry_root(&storage, repository_id, &root, false)
        .await
        .expect("offline root HEAD succeeds")
        .into_response_default();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let head_body = to_bytes(head_resp.into_body(), usize::MAX).await.unwrap();
    assert!(head_body.is_empty());
}

#[tokio::test]
async fn offline_registry_root_serves_cached_document_when_present() {
    let storage = test_storage().await;
    let repository_id = Uuid::new_v4();
    let root = StoragePath::default();
    let cached = br#"{"db_name":"custom-upstream","doc_count":42}"#;

    super::cache_registry_root(&storage, repository_id, &root, b"<html>not json</html>").await;
    let uncached = super::serve_cached_registry_root(&storage, repository_id, &root, true)
        .await
        .unwrap()
        .into_response_default();
    let uncached_body = to_bytes(uncached.into_body(), usize::MAX).await.unwrap();
    assert_eq!(uncached_body.as_ref(), br#"{"db_name":"registry"}"#);

    super::cache_registry_root(&storage, repository_id, &root, cached).await;
    // Saving again must not fail on PathCollision.
    super::cache_registry_root(&storage, repository_id, &root, cached).await;

    let get_resp = super::serve_cached_registry_root(&storage, repository_id, &root, true)
        .await
        .unwrap()
        .into_response_default();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let body = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), cached);

    let head_resp = super::serve_cached_registry_root(&storage, repository_id, &root, false)
        .await
        .unwrap()
        .into_response_default();
    assert_eq!(head_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn offline_registry_root_falls_back_to_legacy_root_cache() {
    let storage = test_storage().await;
    let repository_id = Uuid::new_v4();
    let root = StoragePath::default();
    let legacy = br#"{"db_name":"legacy-root"}"#;

    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from_static(legacy)),
            &StoragePath::from("metadata/root.json"),
        )
        .await
        .unwrap();

    let get_resp = super::serve_cached_registry_root(&storage, repository_id, &root, true)
        .await
        .unwrap()
        .into_response_default();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let body = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), legacy);
}

#[tokio::test]
async fn offline_release_age_allows_cached_packument_and_blocks_missing_or_recent() {
    let storage = test_storage().await;
    let repository_id = Uuid::new_v4();
    let policy = test_release_age_policy();
    let path = StoragePath::from("demo");
    let cache_path = metadata_cache_path_for_npm_proxy(&path);
    let fresh = Utc::now().to_rfc3339();
    let packument = serde_json::json!({
        "name": "demo",
        "versions": { "1.0.0": {}, "2.0.0": {} },
        "time": { "1.0.0": "2020-01-01T00:00:00.000Z", "2.0.0": fresh }
    });
    storage
        .save_file(
            repository_id,
            FileContent::Bytes(Bytes::from(serde_json::to_vec(&packument).unwrap())),
            &cache_path,
        )
        .await
        .unwrap();

    let file = super::open_cached_file(&storage, repository_id, &cache_path, Some(&path))
        .await
        .unwrap()
        .expect("cached packument");
    let (reader, meta) = file.file().unwrap();
    let bytes = reader
        .read_to_vec(meta.file_type.file_size as usize)
        .await
        .unwrap();
    assert!(release_age::version_allowed(
        &bytes,
        "1.0.0",
        &policy,
        Utc::now()
    ));
    assert!(!release_age::version_allowed(
        &bytes,
        "2.0.0",
        &policy,
        Utc::now()
    ));
    assert!(!release_age::version_allowed(
        &bytes,
        "3.0.0",
        &policy,
        Utc::now()
    ));

    // Missing packument remains strictly fail-closed.
    let missing_path = StoragePath::from("uncached");
    let missing_cache = metadata_cache_path_for_npm_proxy(&missing_path);
    assert!(
        super::open_cached_file(&storage, repository_id, &missing_cache, Some(&missing_path))
            .await
            .unwrap()
            .is_none()
    );
}
