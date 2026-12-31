// ABOUTME: Focused unit tests for Ansible repository config and coordinate validation.
// ABOUTME: Covers Galaxy proxy defaults, explicit empty routes, and role/collection identities.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use nr_core::repository::config::RepositoryConfigType;
use serde_json::json;

use super::{
    configs::{AnsibleProxyConfig, AnsibleRepositoryConfig, AnsibleRepositoryConfigType},
    types::{
        CollectionCoordinate, RoleCoordinate, collection_url, parse_collection_filename,
        parse_collection_version, role_download_url,
    },
};

#[test]
fn proxy_config_defaults_missing_config_to_official_galaxy() {
    let config = serde_json::from_value::<AnsibleRepositoryConfig>(json!({
        "type": "Proxy",
        "config": {}
    }))
    .expect("proxy config deserializes");
    let AnsibleRepositoryConfig::Proxy(proxy) = config else {
        panic!("expected proxy config");
    };
    assert_eq!(
        proxy.routes.len(),
        1,
        "missing routes must default to official Galaxy"
    );
    assert_eq!(
        proxy.routes[0].url.as_str(),
        "https://galaxy.ansible.com/api"
    );
    assert_eq!(AnsibleProxyConfig::default().routes.len(), 1);
    assert!(
        AnsibleRepositoryConfigType
            .validate_config(json!({"type":"Hosted","config":{}}))
            .is_ok()
    );
    assert!(
        AnsibleRepositoryConfigType
            .validate_config(json!({
                "type":"Proxy","config":{"routes":[]}
            }))
            .is_err()
    );
}

#[test]
fn collection_and_role_identities_and_local_urls_are_separate() {
    let collection = CollectionCoordinate::new("Acme", "Demo").expect("collection coordinate");
    let role = RoleCoordinate::new("acme", "demo").expect("role coordinate");
    assert_ne!(collection.project_key(), role.project_key());
    assert_ne!(collection.storage_path("1.0.0"), role.storage_path("1.0.0"));
    assert_eq!(
        collection_url("https://pkgly.test/repositories/s/r", &collection),
        "https://pkgly.test/repositories/s/r/api/v3/collections/acme/demo/"
    );
    assert_eq!(
        role_download_url("https://pkgly.test/repositories/s/r", &role, "1.0.0"),
        "https://pkgly.test/repositories/s/r/api/v1/roles/artifacts/acme/demo/1.0.0.tar.gz"
    );
    assert_eq!(
        parse_collection_filename("acme-demo-1.0.0.tar.gz")
            .expect("filename parses")
            .0,
        collection
    );
    assert!(parse_collection_version("1.0.0").is_ok());
    assert!(parse_collection_version("v1.0.0").is_err());
    assert!(parse_collection_filename("../acme-demo-1.0.0.tar.gz").is_none());
}

#[test]
fn overwrite_revision_path_is_fresh_and_not_a_reserved_meta_name() {
    let canonical = "collections/acme/demo/acme-demo-1.0.0.tar.gz";
    let first = super::hosted::fresh_overwrite_path(canonical);
    let second = super::hosted::fresh_overwrite_path(canonical);
    assert_ne!(first, second);
    assert!(first.starts_with("collections/acme/demo/revisions/"));
    assert!(first.ends_with("/acme-demo-1.0.0.tar.gz"));
    assert!(!first.split('/').any(|segment| segment == ".nr-meta"));
}

#[test]
fn unsafe_coordinates_are_rejected() {
    assert!(CollectionCoordinate::new("../acme", "demo").is_err());
    assert!(CollectionCoordinate::new("acme", "demo/name").is_err());
    assert!(RoleCoordinate::new("..", "demo").is_err());
    assert!(RoleCoordinate::new("acme", "demo/name").is_err());
}
