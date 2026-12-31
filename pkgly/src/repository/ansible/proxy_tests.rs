// ABOUTME: Unit tests for Ansible proxy URL rewriting, query isolation, and hash validation.
// ABOUTME: Covers local metadata links, pagination rewriting, and immutable download URL generation.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use super::{
    paths::{RoleSearchQuery, RoleVersionQuery},
    proxy::{
        AnsibleProxy, rewrite_collection_info, rewrite_collection_version,
        rewrite_collection_versions, rewrite_role_search, rewrite_role_versions,
    },
    types::{CollectionCoordinate, RoleCoordinate, normalize_sha256},
};

const BASE: &str = "http://pkgly.test/repositories/primary/ansible";

#[test]
fn rewrites_collection_metadata_and_pagination_to_local_urls() {
    let coord = CollectionCoordinate::new("acme", "demo").unwrap();
    let mut info = json!({
        "href": "/api/v3/plugin/ansible/content/published/collections/index/acme/demo/",
        "namespace": "acme",
        "name": "demo",
        "versions_url": "/api/content/published/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/",
        "highest_version": {
            "href": "/api/content/published/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/1.0.0/",
            "version": "1.0.0"
        },
        "created_at": "2024-01-01T00:00:00Z",
        "updated_at": "2024-01-02T00:00:00Z"
    });
    rewrite_collection_info(BASE, &coord, &mut info);
    assert_eq!(
        info["href"],
        format!("{BASE}/api/v3/collections/acme/demo/")
    );
    assert_eq!(
        info["versions_url"],
        format!("{BASE}/api/v3/collections/acme/demo/versions/")
    );
    assert_eq!(
        info["highest_version"]["href"],
        format!("{BASE}/api/v3/collections/acme/demo/versions/1.0.0/")
    );

    let mut versions = json!({
        "meta": {"count": 2},
        "links": {
            "first": "/api/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/?limit=2&offset=0&evil=1",
            "previous": null,
            "next": "/api/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/?limit=2&offset=2",
            "last": "/api/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/?limit=2&offset=4"
        },
        "data": [{
            "version": "1.0.0",
            "href": "/api/content/published/v3/plugin/ansible/content/published/collections/index/acme/demo/versions/1.0.0/",
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-02T00:00:00Z",
            "marks": []
        }]
    });
    rewrite_collection_versions(BASE, &coord, &mut versions);
    assert_eq!(
        versions["data"][0]["href"],
        format!("{BASE}/api/v3/collections/acme/demo/versions/1.0.0/")
    );
    assert_eq!(
        versions["links"]["first"],
        "/repositories/primary/ansible/api/v3/collections/acme/demo/versions/?limit=2&offset=0"
    );
    assert_eq!(
        versions["links"]["next"],
        "/repositories/primary/ansible/api/v3/collections/acme/demo/versions/?limit=2&offset=2"
    );
    assert_eq!(
        versions["links"]["last"],
        "/repositories/primary/ansible/api/v3/collections/acme/demo/versions/?limit=2&offset=4"
    );
    assert!(versions["links"]["previous"].is_null());
}

#[test]
fn rewrites_collection_version_download_and_preserves_dependencies() {
    let coord = CollectionCoordinate::new("acme", "demo").unwrap();
    let mut version = json!({
        "version": "1.0.0",
        "href": "/api/v3/plugin/.../versions/1.0.0/",
        "namespace": {"name": "acme", "metadata_sha256": "abc"},
        "collection": {"id": "upstream-id", "name": "demo", "href": "/upstream/"},
        "artifact": {"filename": "acme-demo-1.0.0.tar.gz", "sha256": "a".repeat(64), "size": 1},
        "download_url": "https://galaxy.ansible.com/api/v3/plugin/ansible/content/published/collections/artifacts/acme-demo-1.0.0.tar.gz",
        "metadata": {"dependencies": {"acme.dep": ">=1.0.0"}},
        "signatures": []
    });
    rewrite_collection_version(BASE, &coord, "1.0.0", &mut version);
    assert_eq!(
        version["download_url"],
        format!("{BASE}/api/v3/collections/artifacts/acme/demo/1.0.0.tar.gz")
    );
    assert_eq!(
        version["collection"]["href"],
        format!("{BASE}/api/v3/collections/acme/demo/")
    );
    assert_eq!(version["namespace"]["metadata_sha256"], "abc");
    assert_eq!(version["metadata"]["dependencies"]["acme.dep"], ">=1.0.0");
}

#[test]
fn rewrites_role_search_and_versions_with_root_relative_next_link() {
    let mut search = json!({
        "count": 51,
        "next": "https://upstream/api/v1/roles/?owner__username=acme&name=demo&page=2&page_size=1",
        "next_link": "https://upstream/api/v1/roles/?owner__username=acme&name=demo&page=2&page_size=1",
        "previous": null,
        "results": [{
            "id": 42,
            "username": "acme",
            "name": "demo",
            "github_user": "acme",
            "github_repo": "ansible-role-demo",
            "github_branch": "main",
            "summary_fields": {"namespace": {"id": 1, "name": "acme"}}
        }]
    });
    rewrite_role_search(BASE, &mut search, &RoleSearchQuery::default());
    assert_eq!(search["results"][0]["id"], "acme.demo");
    assert!(search["results"][0].get("github_user").is_none());
    assert!(search["results"][0].get("github_repo").is_none());
    assert!(search["results"][0].get("github_branch").is_none());
    assert_eq!(
        search["next_link"],
        "/repositories/primary/ansible/api/v1/roles/?owner__username=acme&name=demo&page=2&page_size=1"
    );
    assert!(search["previous_link"].is_null());

    let coord = RoleCoordinate::new("acme", "demo").unwrap();
    let mut versions = json!({
        "count": 51,
        "next": "https://upstream/api/v1/roles/42/versions/?page=2&page_size=50",
        "next_link": "https://upstream/api/v1/roles/42/versions/?page=2&page_size=50",
        "previous": null,
        "results": [{
            "name": "1.0.0",
            "download_url": "https://github.com/acme/ansible-role-demo/archive/1.0.0.tar.gz"
        }, {
            "name": "../evil",
            "download_url": "https://github.com/acme/ansible-role-demo/archive/evil.tar.gz"
        }]
    });
    let mut query = RoleVersionQuery::default();
    rewrite_role_versions(BASE, "acme.demo", &coord, &mut versions, &mut query);
    assert_eq!(versions["results"].as_array().unwrap().len(), 1);
    assert_eq!(
        versions["results"][0]["download_url"],
        format!("{BASE}/api/v1/roles/artifacts/acme/demo/1.0.0.tar.gz")
    );
    assert_eq!(
        versions["next_link"],
        "/repositories/primary/ansible/api/v1/roles/acme.demo/versions/?page=2&page_size=50"
    );
    assert!(versions["previous_link"].is_null());
}

#[test]
fn role_search_pagination_preserves_filters_and_prefers_non_null_alias() {
    let mut search = json!({
        "next_link": null,
        "next": "https://upstream/api/v1/roles/?page=2",
        "previous_link": null,
        "previous": null,
        "results": []
    });
    let current = RoleSearchQuery {
        owner_username: Some("acme".into()),
        name: Some("demo".into()),
        page: Some(1),
        page_size: Some(1),
    };
    rewrite_role_search(BASE, &mut search, &current);
    assert_eq!(
        search["next_link"],
        "/repositories/primary/ansible/api/v1/roles/?owner__username=acme&name=demo&page=2&page_size=1"
    );
    assert!(search["previous_link"].is_null());
}

#[test]
fn relative_download_url_preserves_route_base_without_trailing_slash() {
    let base = url::Url::parse("https://upstream.test/route-two/api").unwrap();
    let resolved = super::proxy::AnsibleProxy::route_directory_base(&base)
        .join("v3/collections/artifacts/acme-demo-1.0.0.tar.gz")
        .unwrap();
    assert_eq!(
        resolved.as_str(),
        "https://upstream.test/route-two/api/v3/collections/artifacts/acme-demo-1.0.0.tar.gz"
    );
    let with_slash = url::Url::parse("https://upstream.test/route-two/api/").unwrap();
    assert_eq!(
        super::proxy::AnsibleProxy::route_directory_base(&with_slash),
        with_slash
    );
}

#[test]
fn relative_download_urls_follow_supplying_route_and_final_metadata_url() {
    let route_base = url::Url::parse("https://upstream.test/route-two/api").unwrap();
    let request_url = url::Url::parse(
        "https://upstream.test/route-two/api/v3/collections/acme/demo/versions/1.0.0/",
    )
    .unwrap();
    let direct = super::proxy::MetadataSource {
        route_base: route_base.clone(),
        request_url: request_url.clone(),
        effective_url: request_url.clone(),
    };
    assert_eq!(
        direct
            .resolve_download_url("v3/collections/artifacts/acme-demo-1.0.0.tar.gz")
            .unwrap()
            .as_str(),
        "https://upstream.test/route-two/api/v3/collections/artifacts/acme-demo-1.0.0.tar.gz"
    );
    let redirected = super::proxy::MetadataSource {
        route_base,
        request_url,
        effective_url: url::Url::parse(
            "https://upstream.test/final/meta/collections/acme/demo/1.0.0/",
        )
        .unwrap(),
    };
    assert_eq!(
        redirected
            .resolve_download_url("artifact.tar.gz")
            .unwrap()
            .as_str(),
        "https://upstream.test/final/meta/collections/acme/demo/1.0.0/artifact.tar.gz"
    );
}

#[test]
fn official_galaxy_collection_redirects_allow_only_the_exact_cdn_origin() {
    let galaxy =
        url::Url::parse("https://galaxy.ansible.com/api/v3/collections/acme/demo/versions/1.0.0/")
            .unwrap();
    let cdn = url::Url::parse(
        "https://ansible-galaxy-ng.s3.dualstack.us-east-1.amazonaws.com/artifacts/acme-demo-1.0.0.tar.gz",
    )
    .unwrap();
    let route = url::Url::parse("https://galaxy.ansible.com/api").unwrap();
    let scope = super::proxy::AnsibleProxy::download_scope_for_url(&galaxy, &route, false)
        .expect("official galaxy artifact URL accepted");
    assert!(scope.contains(&cdn));
    assert!(!scope.contains(&url::Url::parse("https://cdn.example.com/artifact.tar.gz").unwrap()));

    assert!(super::proxy::AnsibleProxy::download_scope_for_url(&cdn, &route, false).is_err());

    let custom_route = url::Url::parse("https://mirror.example.com/api").unwrap();
    let custom_artifact = url::Url::parse(
        "https://mirror.example.com/api/v3/collections/acme/demo/versions/1.0.0/artifact.tar.gz",
    )
    .unwrap();
    let custom_scope =
        super::proxy::AnsibleProxy::download_scope_for_url(&custom_artifact, &custom_route, false)
            .expect("custom upstream artifact accepted");
    assert!(!custom_scope.contains(&cdn));

    let github =
        url::Url::parse("https://github.com/acme/ansible-role-demo/archive/1.0.0.tar.gz").unwrap();
    let github_scope =
        super::proxy::AnsibleProxy::download_scope_for_url(&github, &custom_route, true)
            .expect("role GitHub artifact accepted");
    assert!(
        github_scope.contains(
            &url::Url::parse("https://codeload.github.com/acme/ansible-role-demo/tar.gz/1.0.0")
                .unwrap()
        )
    );
    assert!(!github_scope.contains(&cdn));
}

#[test]
fn sha256_metadata_accepts_local_base64_and_s3_hex() {
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(super::proxy::sha256_meta_matches(
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
        expected
    ));
    assert!(super::proxy::sha256_meta_matches(
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0",
        expected
    ));
    assert!(super::proxy::sha256_meta_matches(expected, expected));
    assert!(super::proxy::sha256_meta_matches(
        &expected.to_ascii_uppercase(),
        expected
    ));
    assert!(!super::proxy::sha256_meta_matches("not-a-digest", expected));
    assert!(!super::proxy::sha256_meta_matches(
        &"0".repeat(64),
        expected
    ));
}

#[test]
fn proxy_cache_keys_are_scoped_by_path_and_query_and_hashes_are_strict() {
    let base = url::Url::parse("https://galaxy.ansible.com/api").unwrap();
    let a = AnsibleProxy::metadata_cache_key(
        &base,
        "v3/collections/acme/demo/versions",
        "limit=2&offset=0",
    );
    let b = AnsibleProxy::metadata_cache_key(
        &base,
        "v3/collections/acme/demo/versions",
        "limit=2&offset=2",
    );
    let c = AnsibleProxy::metadata_cache_key(
        &base,
        "v3/collections/acme/other/versions",
        "limit=2&offset=0",
    );
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert_eq!(
        a,
        AnsibleProxy::metadata_cache_key(
            &base,
            "v3/collections/acme/demo/versions",
            "limit=2&offset=0",
        )
    );
    assert!(normalize_sha256(&"A".repeat(64)).is_some());
    assert!(normalize_sha256("not-a-hash").is_none());
    assert!(normalize_sha256(&"a".repeat(63)).is_none());
}

#[test]
fn proxy_archive_validation_errors_map_to_bad_gateway() {
    use super::{AnsibleRepositoryError, archive::ArchiveError, proxy::map_archive_error};

    assert!(matches!(
        map_archive_error(ArchiveError::InvalidMetadata("bad manifest".into())),
        AnsibleRepositoryError::BadGateway(_)
    ));
    assert!(matches!(
        map_archive_error(ArchiveError::Malformed("corrupt tar".into())),
        AnsibleRepositoryError::BadGateway(_)
    ));
    assert!(matches!(
        map_archive_error(ArchiveError::UnsafePath("../escape".into())),
        AnsibleRepositoryError::BadGateway(_)
    ));
    assert!(matches!(
        map_archive_error(ArchiveError::TooLarge("too big".into())),
        AnsibleRepositoryError::BadGateway(_)
    ));
}

#[test]
fn role_search_rewriting_falls_back_to_summary_fields_namespace() {
    let mut search = json!({
        "count": 1,
        "next": null,
        "previous": null,
        "results": [{
            "id": 99,
            "name": "demo",
            "github_user": "github_owner",
            "github_repo": "ansible-role-demo",
            "summary_fields": {
                "namespace": {
                    "id": 7,
                    "name": "galaxy_ns"
                }
            }
        }]
    });
    rewrite_role_search(BASE, &mut search, &RoleSearchQuery::default());
    assert_eq!(search["results"][0]["id"], "galaxy_ns.demo");
    assert_eq!(search["results"][0]["username"], "galaxy_ns");
    assert_eq!(
        search["results"][0]["summary_fields"]["namespace"]["name"],
        "galaxy_ns"
    );
}
