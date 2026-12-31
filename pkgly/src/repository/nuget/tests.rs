#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use crate::repository::{RepositoryType, test_helpers::test_storage};
use ahash::HashMap;
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn create_new_nuget_hosted_accepts_default_config() {
    let storage = test_storage().await;
    let mut configs = HashMap::default();
    configs.insert(
        NugetRepositoryConfigType::get_type_static().to_string(),
        json!({ "type": "Hosted" }),
    );

    let result = NugetRepositoryType::default()
        .create_new("nuget-hosted".into(), Uuid::new_v4(), configs, storage)
        .await;

    let repository = result.expect("hosted repository to be created");
    assert_eq!(repository.repository_type, "nuget");
    assert!(
        repository
            .configs
            .contains_key(NugetRepositoryConfigType::get_type_static()),
        "expected nuget config to be persisted",
    );
}

#[tokio::test]
async fn create_new_nuget_proxy_requires_upstream_url() {
    let storage = test_storage().await;
    let mut configs = HashMap::default();
    configs.insert(
        NugetRepositoryConfigType::get_type_static().to_string(),
        json!({ "type": "Proxy", "config": {} }),
    );

    let result = NugetRepositoryType::default()
        .create_new("nuget-proxy".into(), Uuid::new_v4(), configs, storage)
        .await;

    match result {
        Err(RepositoryFactoryError::InvalidConfig(repository, message)) => {
            assert_eq!(repository, "nuget");
            assert!(
                message.contains("upstream_url"),
                "expected upstream_url validation error, got: {message}"
            );
        }
        other => panic!("expected invalid config error, got: {other:?}"),
    }
}

#[tokio::test]
async fn create_new_nuget_virtual_accepts_valid_config_shape() {
    let storage = test_storage().await;
    let mut configs = HashMap::default();
    configs.insert(
        NugetRepositoryConfigType::get_type_static().to_string(),
        json!({
            "type": "Virtual",
            "config": {
                "member_repositories": [
                    {
                        "repository_id": Uuid::new_v4(),
                        "repository_name": "member-1",
                        "priority": 0,
                        "enabled": true
                    }
                ],
                "resolution_order": "Priority",
                "cache_ttl_seconds": 60,
                "publish_to": null
            }
        }),
    );

    let result = NugetRepositoryType::default()
        .create_new("nuget-virtual".into(), Uuid::new_v4(), configs, storage)
        .await;

    let repository = result.expect("virtual repository to be created");
    assert_eq!(repository.repository_type, "nuget");
}

#[test]
fn nuget_proxy_config_release_age_fields_are_optional_and_flat() {
    let legacy: NugetRepositoryConfig = serde_json::from_value(json!({
        "type": "Proxy",
        "config": { "upstream_url": "https://api.nuget.org/v3/index.json" }
    }))
    .unwrap();
    let NugetRepositoryConfig::Proxy(legacy) = legacy else {
        panic!("expected proxy config");
    };
    assert_eq!(legacy.release_age.minimum_release_age_hours, 0);

    let config: NugetRepositoryConfig = serde_json::from_value(json!({
        "type": "Proxy",
        "config": {
            "upstream_url": "https://api.nuget.org/v3/index.json",
            "minimum_release_age_hours": 168,
            "release_age_exclusions": ["Contoso.*"]
        }
    }))
    .unwrap();
    let NugetRepositoryConfig::Proxy(config) = config else {
        panic!("expected proxy config");
    };
    assert_eq!(config.release_age.minimum_release_age_hours, 168);
    assert_eq!(config.release_age.release_age_exclusions, vec!["Contoso.*"]);
}

fn test_release_age_policy() -> crate::repository::proxy::release_age::ReleaseAgePolicy {
    crate::repository::proxy::release_age::ReleaseAgePolicy::from_config(
        &crate::repository::proxy::release_age::ReleaseAgeConfig {
            minimum_release_age_hours: 72,
            release_age_exclusions: Vec::new(),
        },
    )
    .expect("release age policy enabled")
}

fn test_catalog_cache() -> moka::future::Cache<String, String> {
    moka::future::Cache::builder().max_capacity(100).build()
}

fn test_publish_times_cache() -> moka::future::Cache<String, std::sync::Arc<proxy::PublishTimes>> {
    moka::future::Cache::builder().max_capacity(100).build()
}

#[tokio::test]
async fn cached_publish_times_reads_index_page_and_standalone_leaf() {
    use nr_storage::{FileContent, Storage};
    use std::io::Write;

    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let policy = test_release_age_policy();
    let catalog_created = test_catalog_cache();

    let index = json!({
        "count": 2,
        "items": [
            {
                "@id": "https://pkgly.test/v3/registration/demo/page/1.0.0/1.1.0.json",
                "count": 1,
                "items": [{
                    "catalogEntry": {
                        "version": "1.0.0",
                        "listed": true,
                        "published": "2020-01-01T00:00:00+00:00"
                    }
                }]
            },
            {
                "@id": "https://pkgly.test/v3/registration/demo/page/2.0.0/2.0.0.json",
                "count": 1,
                "lower": "2.0.0",
                "upper": "2.0.0"
            }
        ]
    });
    let page = json!({
        "count": 1,
        "items": [{
            "catalogEntry": {
                "version": "2.0.0",
                "listed": true,
                "published": "2021-02-03T04:05:06+00:00"
            }
        }]
    });
    let leaf = json!({
        "@id": "https://pkgly.test/v3/registration/demo/3.0.0.json",
        "catalogEntry": {
            "version": "3.0.0",
            "listed": true,
            "published": "2022-03-04T05:06:07+00:00"
        }
    });

    // Store page gzip-encoded to verify transparent gunzip during offline fallback.
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(page.to_string().as_bytes()).unwrap();
    let page_gz = encoder.finish().unwrap();

    for (path, bytes) in [
        (
            "v3/registration/demo/index.json",
            serde_json::to_vec(&index).unwrap(),
        ),
        ("v3/registration/demo/page/2.0.0/2.0.0.json", page_gz),
        (
            "v3/registration/demo/3.0.0.json",
            serde_json::to_vec(&leaf).unwrap(),
        ),
        (
            "v3/registration/demo/corrupt.json",
            b"not valid json".to_vec(),
        ),
    ] {
        storage
            .save_file(
                repo_id,
                FileContent::Content(bytes),
                &nr_core::storage::StoragePath::from(path),
            )
            .await
            .unwrap();
    }

    let times =
        proxy::collect_cached_publish_times(&storage, repo_id, "demo", &policy, &catalog_created)
            .await
            .expect("read cached publish times")
            .expect("cached publish times found");

    assert_eq!(
        times.get("1.0.0").map(String::as_str),
        Some("2020-01-01T00:00:00+00:00")
    );
    assert_eq!(
        times.get("2.0.0").map(String::as_str),
        Some("2021-02-03T04:05:06+00:00")
    );
    assert_eq!(
        times.get("3.0.0").map(String::as_str),
        Some("2022-03-04T05:06:07+00:00")
    );
}

#[tokio::test]
async fn cached_publish_times_resolves_unlisted_locally_and_blocks_unverified() {
    use nr_storage::{FileContent, Storage};

    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let policy = test_release_age_policy();
    let catalog_created = test_catalog_cache();
    let recent_commit = chrono::Utc::now().format("%Y.%m.%d.%H.%M.%S").to_string();
    let cached_catalog_url =
        format!("https://api.nuget.org/v3/catalog0/data/{recent_commit}/demo.1.2.0.json");
    let uncached_catalog_url =
        format!("https://api.nuget.org/v3/catalog0/data/{recent_commit}/demo.1.3.0.json");

    catalog_created
        .insert(cached_catalog_url.clone(), "2020-05-01T00:00:00Z".into())
        .await;

    let index = json!({
        "count": 1,
        "items": [{
            "count": 3,
            "items": [
                {
                    "catalogEntry": {
                        "@id": "https://api.nuget.org/v3/catalog0/data/2020.01.01.00.00.00/demo.1.1.0.json",
                        "version": "1.1.0",
                        "listed": false,
                        "published": "1900-01-01T00:00:00+00:00"
                    }
                },
                {
                    "catalogEntry": {
                        "@id": cached_catalog_url,
                        "version": "1.2.0",
                        "listed": false,
                        "published": "1900-01-01T00:00:00+00:00"
                    }
                },
                {
                    "catalogEntry": {
                        "@id": uncached_catalog_url,
                        "version": "1.3.0",
                        "listed": false,
                        "published": "1900-01-01T00:00:00+00:00"
                    }
                }
            ]
        }]
    });

    storage
        .save_file(
            repo_id,
            FileContent::Content(serde_json::to_vec(&index).unwrap()),
            &nr_core::storage::StoragePath::from("v3/registration/demo/index.json"),
        )
        .await
        .unwrap();

    let times =
        proxy::collect_cached_publish_times(&storage, repo_id, "demo", &policy, &catalog_created)
            .await
            .expect("read cached publish times")
            .expect("resolved unlisted versions present");

    assert!(
        times.contains_key("1.1.0"),
        "old commit bound resolves offline"
    );
    assert_eq!(
        times.get("1.2.0").map(String::as_str),
        Some("2020-05-01T00:00:00Z"),
        "cached catalog leaf created time resolves offline"
    );
    assert!(
        !times.contains_key("1.3.0"),
        "recent unlisted version without cached catalog leaf must stay blocked"
    );
}

#[tokio::test]
async fn publish_times_fallback_uses_cache_without_poisoning_ttl_cache_and_fails_closed_when_missing()
 {
    use nr_storage::{FileContent, Storage};

    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let policy = test_release_age_policy();
    let cache = test_publish_times_cache();
    let catalog_created = test_catalog_cache();

    // Missing cached registration fails closed with RELEASE_AGE_UNVERIFIED.
    let err = proxy::resolve_publish_times_with_fallback(
        &storage,
        repo_id,
        "missing",
        &policy,
        &cache,
        &catalog_created,
        || async { Err(NugetError::Upstream("connection refused".into())) },
    )
    .await
    .expect_err("must fail closed when no cached registration exists");
    assert_eq!(
        err.to_string(),
        NugetError::Upstream(proxy::RELEASE_AGE_UNVERIFIED.to_owned()).to_string()
    );

    // Cached registration allows offline verification without storing partial fallback in TTL cache.
    let index = json!({
        "count": 1,
        "items": [{
            "count": 2,
            "items": [
                {
                    "catalogEntry": {
                        "version": "1.0.0",
                        "listed": true,
                        "published": "2020-01-01T00:00:00+00:00"
                    }
                },
                {
                    "catalogEntry": {
                        "version": "2.0.0",
                        "listed": true,
                        "published": chrono::Utc::now().to_rfc3339()
                    }
                }
            ]
        }]
    });
    storage
        .save_file(
            repo_id,
            FileContent::Content(serde_json::to_vec(&index).unwrap()),
            &nr_core::storage::StoragePath::from("v3/registration/demo/index.json"),
        )
        .await
        .unwrap();

    let times = proxy::resolve_publish_times_with_fallback(
        &storage,
        repo_id,
        "demo",
        &policy,
        &cache,
        &catalog_created,
        || async { Err(NugetError::Upstream("connection refused".into())) },
    )
    .await
    .expect("offline fallback succeeds with cached registration");

    assert!(proxy::version_allowed(
        &times,
        "1.0.0",
        &policy,
        chrono::Utc::now()
    ));
    assert!(!proxy::version_allowed(
        &times,
        "2.0.0",
        &policy,
        chrono::Utc::now()
    ));
    assert!(!proxy::version_allowed(
        &times,
        "3.0.0",
        &policy,
        chrono::Utc::now()
    ));
    assert!(
        cache.get("demo").await.is_none(),
        "offline fallback must not poison the in-memory TTL cache"
    );

    // Only unverified unlisted versions must still fail closed.
    let recent_commit = chrono::Utc::now().format("%Y.%m.%d.%H.%M.%S").to_string();
    let unverified_index = json!({
        "count": 1,
        "items": [{
            "count": 1,
            "items": [{
                "catalogEntry": {
                    "@id": format!("https://api.nuget.org/v3/catalog0/data/{recent_commit}/onlynew.1.0.0.json"),
                    "version": "1.0.0",
                    "listed": false,
                    "published": "1900-01-01T00:00:00+00:00"
                }
            }]
        }]
    });
    storage
        .save_file(
            repo_id,
            FileContent::Content(serde_json::to_vec(&unverified_index).unwrap()),
            &nr_core::storage::StoragePath::from("v3/registration/onlynew/index.json"),
        )
        .await
        .unwrap();
    let err = proxy::resolve_publish_times_with_fallback(
        &storage,
        repo_id,
        "onlynew",
        &policy,
        &cache,
        &catalog_created,
        || async { Err(NugetError::Upstream("connection refused".into())) },
    )
    .await
    .expect_err("unverified cached registration must fail closed");
    assert_eq!(
        err.to_string(),
        NugetError::Upstream(proxy::RELEASE_AGE_UNVERIFIED.to_owned()).to_string()
    );
}

#[tokio::test]
async fn cached_json_and_nuspec_do_not_call_discover_resources() {
    use axum::body::to_bytes;
    use nr_storage::{FileContent, Storage};

    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();

    let flat_index = json!({ "versions": ["1.0.0"] });
    let flat_path = nr_core::storage::StoragePath::from("v3/flatcontainer/demo/index.json");
    storage
        .save_file(
            repo_id,
            FileContent::Content(serde_json::to_vec(&flat_index).unwrap()),
            &flat_path,
        )
        .await
        .unwrap();

    let reg_index = json!({ "count": 0, "items": [] });
    let reg_path = nr_core::storage::StoragePath::from("v3/registration/demo/index.json");
    storage
        .save_file(
            repo_id,
            FileContent::Content(serde_json::to_vec(&reg_index).unwrap()),
            &reg_path,
        )
        .await
        .unwrap();

    let nuspec_path =
        nr_core::storage::StoragePath::from("v3/flatcontainer/demo/1.0.0/demo.nuspec");
    storage
        .save_file(
            repo_id,
            FileContent::Content(b"<package><metadata><id>demo</id></metadata></package>".to_vec()),
            &nuspec_path,
        )
        .await
        .unwrap();

    for path in [&flat_path, &reg_path] {
        let value = proxy::read_cached_json(&storage, repo_id, path)
            .await
            .expect("read cached json")
            .expect("cached json present");
        assert!(value.is_object());
    }

    let response = proxy::read_cached_nuspec(&storage, repo_id, &nuspec_path, &http::Method::GET)
        .await
        .expect("read cached nuspec")
        .expect("cached nuspec present")
        .into_response_default();
    assert_eq!(response.status(), http::StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("<id>demo</id>")
    );

    // Verify route classification covers every cacheable endpoint without resource discovery.
    assert_eq!(
        proxy::UpstreamTarget::Flatcontainer("demo/index.json".into()).flatcontainer_relative(),
        Some("demo/index.json")
    );
    assert_eq!(
        proxy::UpstreamTarget::Registration("demo/index.json".into()).flatcontainer_relative(),
        None
    );
}
