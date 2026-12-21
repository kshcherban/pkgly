use crate::repository::terraform::tickets::{
    extract_ticket_from_query, generate_opaque_ticket, hash_ticket,
    is_terraform_ticket_artifact_path,
};

#[test]
fn opaque_tickets_are_unique_url_safe_and_hashed() {
    let t1 = generate_opaque_ticket();
    let t2 = generate_opaque_ticket();
    assert_ne!(t1, t2);
    assert!(t1.len() >= 40);
    assert!(
        t1.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );

    let h1 = hash_ticket(&t1);
    assert_eq!(h1.len(), 64);
    assert_eq!(h1, hash_ticket(&t1));
    assert_ne!(h1, hash_ticket(&t2));
    assert_ne!(h1, t1);
}

#[test]
fn extract_ticket_from_query_handles_multiple_params() {
    assert_eq!(
        extract_ticket_from_query(Some("ticket=abc123")),
        Some("abc123".to_string())
    );
    assert_eq!(
        extract_ticket_from_query(Some("foo=bar&ticket=xyz_789&baz=1")),
        Some("xyz_789".to_string())
    );
    assert_eq!(extract_ticket_from_query(Some("ticket=")), None);
    assert_eq!(extract_ticket_from_query(Some("foo=bar")), None);
    assert_eq!(extract_ticket_from_query(None), None);
}

#[test]
fn ticket_artifact_path_filter_allows_only_artifact_downloads() {
    // Allowed: mirror ZIP download, registry archive, SHA256SUMS, SHA256SUMS.sig
    assert!(is_terraform_ticket_artifact_path(
        "registry.terraform.io/hashicorp/null/3.2.3/download/linux/amd64"
    ));
    assert!(is_terraform_ticket_artifact_path(
        "v1/providers/hashicorp/null/3.2.3/archives/linux/amd64"
    ));
    assert!(is_terraform_ticket_artifact_path(
        "v1/providers/hashicorp/null/3.2.3/SHA256SUMS"
    ));
    assert!(is_terraform_ticket_artifact_path(
        "v1/providers/hashicorp/null/3.2.3/SHA256SUMS.sig"
    ));

    // Disallowed: metadata endpoints and upload
    assert!(!is_terraform_ticket_artifact_path(
        "registry.terraform.io/hashicorp/null/index.json"
    ));
    assert!(!is_terraform_ticket_artifact_path(
        "registry.terraform.io/hashicorp/null/3.2.3.json"
    ));
    assert!(!is_terraform_ticket_artifact_path(
        "v1/providers/hashicorp/null/versions"
    ));
    assert!(!is_terraform_ticket_artifact_path(
        "v1/providers/hashicorp/null/3.2.3/download/linux/amd64"
    ));
    assert!(!is_terraform_ticket_artifact_path("upload"));
}

#[test]
fn ticket_policy_matches_repository_visibility_and_authentication() {
    use super::tickets::requires_ticket;
    use nr_core::repository::Visibility::*;
    assert!(!requires_ticket(Public, false));
    assert!(requires_ticket(Public, true));
    assert!(requires_ticket(Private, false));
    assert!(requires_ticket(Hidden, false));
}
