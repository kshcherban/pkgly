// ABOUTME: Tests tolerant parsing of the `groups` and `roles` ID-token claims.
// ABOUTME: Covers lists, single strings, JSON-array strings, comma lists, and odd types.
#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use serde_json::json;

use super::super::IdTokenClaims;

fn parse(extra: serde_json::Value) -> IdTokenClaims {
    let mut claims = json!({ "iss": "https://issuer.example/", "sub": "user-1" });
    claims
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(claims).expect("claims must always deserialize")
}

fn groups(claims: &IdTokenClaims) -> Option<Vec<String>> {
    super::lenient_string_list("groups", claims.groups.as_ref(), false)
}

fn roles(claims: &IdTokenClaims) -> Option<Vec<String>> {
    super::lenient_string_list("roles", claims.roles.as_ref(), false)
}

fn strings(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|value| value.to_string()).collect())
}

#[test]
fn missing_claims_are_none() {
    let claims = parse(json!({}));
    assert_eq!(groups(&claims), None);
    assert_eq!(roles(&claims), None);
}

#[test]
fn null_claims_are_none() {
    let claims = parse(json!({ "groups": null, "roles": null }));
    assert_eq!(groups(&claims), None);
    assert_eq!(roles(&claims), None);
}

#[test]
fn list_of_strings_is_kept_in_order() {
    let claims = parse(json!({ "groups": ["b", "a"], "roles": ["admin"] }));
    assert_eq!(groups(&claims), strings(&["b", "a"]));
    assert_eq!(roles(&claims), strings(&["admin"]));
}

#[test]
fn single_string_becomes_one_element() {
    let claims = parse(json!({ "groups": "engineering-all" }));
    assert_eq!(groups(&claims), strings(&["engineering-all"]));
}

#[test]
fn single_string_with_spaces_is_not_split_on_whitespace() {
    let claims = parse(json!({ "groups": "Engineering Team" }));
    assert_eq!(groups(&claims), strings(&["Engineering Team"]));
}

#[test]
fn json_array_string_is_parsed() {
    let claims = parse(json!({ "groups": "[\"pkgly-users\"]", "roles": "[\"a\", \"b\"]" }));
    assert_eq!(groups(&claims), strings(&["pkgly-users"]));
    assert_eq!(roles(&claims), strings(&["a", "b"]));
}

#[test]
fn json_array_string_ignores_unusable_elements() {
    let claims = parse(json!({ "groups": "[\"a\", 1, null, \"\", \"b\"]" }));
    assert_eq!(groups(&claims), strings(&["a", "b"]));
}

#[test]
fn comma_separated_string_is_literal_by_default() {
    let claims = parse(json!({ "groups": " a, b ,,c ,  " }));
    assert_eq!(groups(&claims), strings(&["a, b ,,c ,"]));
}

#[test]
fn malformed_json_array_string_stays_literal() {
    let claims = parse(json!({ "groups": "[a,b" }));
    assert_eq!(groups(&claims), strings(&["[a,b"]));
}

#[test]
fn empty_and_blank_strings_yield_empty_list() {
    let claims = parse(json!({ "groups": "", "roles": "   " }));
    assert_eq!(groups(&claims), strings(&[]));
    assert_eq!(roles(&claims), strings(&[]));
}

#[test]
fn list_drops_empty_and_non_string_elements() {
    let claims =
        parse(json!({ "groups": ["a", "", "  ", 7, null, true, ["x"], {"k": "v"}, " b "] }));
    assert_eq!(groups(&claims), strings(&["a", "b"]));
}

#[test]
fn list_elements_are_not_comma_split() {
    let claims = parse(json!({ "groups": ["CN=ops,OU=teams"] }));
    assert_eq!(groups(&claims), strings(&["CN=ops,OU=teams"]));
}

#[test]
fn odd_top_level_types_never_fail_the_login() {
    for odd in [json!(42), json!(true), json!({ "a": "b" }), json!(1.5)] {
        let claims = parse(json!({ "groups": odd.clone(), "roles": odd }));
        assert_eq!(groups(&claims), None);
        assert_eq!(roles(&claims), None);
    }
}

#[test]
fn other_claims_still_parse_with_odd_groups() {
    let claims = parse(json!({ "email": "a@example.com", "groups": 5 }));
    assert_eq!(claims.email.as_deref(), Some("a@example.com"));
    assert_eq!(claims.sub, "user-1");
}

#[test]
fn comma_in_membership_cannot_grant_admin_by_default() {
    use super::super::{
        OAuth2GroupRoleMapping, OAuth2ProviderKind, extract_roles, map_roles_from_claims,
    };
    let provider = OAuth2ProviderKind::Custom("company".into());
    let mappings = [("Finance", "admin"), ("Finance, Europe", "read")].map(|(group, role)| {
        OAuth2GroupRoleMapping {
            provider: provider.clone(),
            group: group.into(),
            roles: vec![role.into()],
        }
    });
    for key in ["groups", "roles"] {
        let mapped = |value, split| {
            let claims = parse(json!({(key):value}));
            let names = extract_roles(provider.clone(), &claims, split);
            map_roles_from_claims(provider.clone(), &names, &mappings)
        };
        let scalar = mapped(json!(" Finance, Europe "), false);
        assert_eq!(scalar, ["read"]);
        assert!(!super::super::accounts::has_role(&scalar, "admin"));
        for split in [false, true] {
            assert_eq!(mapped(json!(["Finance, Europe"]), split), scalar);
            assert_eq!(mapped(json!(r#"["Finance, Europe"]"#), split), scalar);
            assert!(mapped(json!("{broken, Finance, Europe"), split).is_empty());
            assert!(mapped(json!(r#""broken, Finance, Europe"#), split).is_empty());
            assert!(mapped(json!("[broken, Finance, Europe"), split).is_empty());
            assert!(mapped(json!(r#"["Finance", "Europe"#), split).is_empty());
        }
        let opted_in = mapped(json!("Finance, Europe"), true);
        assert!(super::super::accounts::has_role(&opted_in, "admin"));
    }
}

#[test]
fn opt_in_trims_and_drops_empty_entries() {
    let claims = parse(json!({"groups":" a, b ,,c , "}));
    assert_eq!(
        super::lenient_string_list("groups", claims.groups.as_ref(), true),
        strings(&["a", "b", "c"])
    );
}
