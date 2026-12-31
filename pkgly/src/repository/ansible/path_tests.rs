// ABOUTME: Unit tests for Ansible Galaxy path parsing and pagination query isolation.
// ABOUTME: Covers root/API discovery, official plugin paths, traversal rejection, and canonical queries.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::{
    paths::{
        AnsiblePathError, AnsibleRequest, CollectionVersionQuery, RoleSearchQuery,
        RoleVersionQuery, parse_ansible_request,
    },
    types::{CollectionCoordinate, RoleCoordinate},
};

#[test]
fn parses_discovery_and_collection_routes_with_optional_api_and_trailing_slash() {
    for path in ["", "/", "api", "api/", "/api"] {
        assert_eq!(
            parse_ansible_request(path).unwrap(),
            AnsibleRequest::Discovery
        );
    }
    let coord = CollectionCoordinate::new("acme", "demo").unwrap();
    assert_eq!(
        parse_ansible_request("api/v3/collections/acme/demo/").unwrap(),
        AnsibleRequest::CollectionInfo {
            coord: coord.clone()
        }
    );
    assert_eq!(
        parse_ansible_request("v3/collections/acme/demo/versions/").unwrap(),
        AnsibleRequest::CollectionVersions {
            coord: coord.clone()
        }
    );
    assert_eq!(
        parse_ansible_request("api/v3/collections/acme/demo/versions/1.2.3/").unwrap(),
        AnsibleRequest::CollectionVersion {
            coord: coord.clone(),
            version: "1.2.3".into()
        }
    );
    assert_eq!(
        parse_ansible_request(
            "api/v3/plugin/ansible/content/published/collections/index/acme/demo/"
        )
        .unwrap(),
        AnsibleRequest::CollectionInfo {
            coord: coord.clone()
        }
    );
    assert_eq!(
        parse_ansible_request(
            "api/v3/plugin/ansible/content/published/collections/artifacts/acme-demo-1.2.3.tar.gz"
        )
        .unwrap(),
        AnsibleRequest::CollectionArtifact {
            coord,
            version: "1.2.3".into()
        }
    );
    assert_eq!(
        parse_ansible_request("api/v3/artifacts/collections/").unwrap(),
        AnsibleRequest::CollectionPublish
    );
}

#[test]
fn parses_role_routes_and_upload_path() {
    assert_eq!(
        parse_ansible_request("api/v1/roles/").unwrap(),
        AnsibleRequest::RoleSearch
    );
    assert_eq!(
        parse_ansible_request("v1/roles/11111111-1111-1111-1111-111111111111/versions/").unwrap(),
        AnsibleRequest::RoleVersions {
            role_id: "11111111-1111-1111-1111-111111111111".into()
        }
    );
    assert_eq!(
        parse_ansible_request("roles/acme/demo/1.0.0.tar.gz").unwrap(),
        AnsibleRequest::RoleUpload {
            coord: RoleCoordinate::new("acme", "demo").unwrap(),
            version: "1.0.0".into()
        }
    );
    assert_eq!(
        parse_ansible_request("api/v1/roles/artifacts/acme/demo/1.0.0.tar.gz").unwrap(),
        AnsibleRequest::RoleArtifact {
            coord: RoleCoordinate::new("acme", "demo").unwrap(),
            version: "1.0.0".into()
        }
    );
}

#[test]
fn rejects_traversal_and_encoded_separator_paths() {
    for path in [
        "../secret",
        "v3/collections/../secret",
        "v3/collections/acme%2fdemo",
        "v3/collections/acme\\demo",
        "v3/collections/acme/demo/versions/%2e%2e",
        "v3/collections//demo",
    ] {
        assert!(
            matches!(
                parse_ansible_request(path),
                Err(AnsiblePathError::InvalidPath(_))
            ),
            "path {path:?} must be rejected"
        );
    }
}

#[test]
fn pagination_queries_are_isolated_and_unknown_params_ignored() {
    let a = CollectionVersionQuery::parse(Some("limit=2&offset=0&url=evil")).unwrap();
    let b = CollectionVersionQuery::parse(Some("limit=2&offset=2")).unwrap();
    assert_ne!(a, b);
    assert_eq!(a.limit, Some(2));
    assert_eq!(a.offset, Some(0));
    assert_eq!(a.canonical_query_string(), "limit=2&offset=0");
    assert_eq!(b.canonical_query_string(), "limit=2&offset=2");
    assert!(CollectionVersionQuery::parse(Some("limit=bad")).is_err());

    let roles = RoleVersionQuery::parse(Some("page=2&page_size=50&next=https://evil")).unwrap();
    assert_eq!(roles.canonical_query_string(), "page=2&page_size=50");
    let search = RoleSearchQuery::parse(Some("owner__username=acme&name=demo&other=1")).unwrap();
    assert_eq!(
        search.canonical_query_string(),
        "owner__username=acme&name=demo"
    );
}
