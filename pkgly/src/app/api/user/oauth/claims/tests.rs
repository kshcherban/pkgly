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

fn strings(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|value| value.to_string()).collect())
}

#[test]
fn missing_claims_are_none() {
    let claims = parse(json!({}));
    assert_eq!(claims.groups, None);
    assert_eq!(claims.roles, None);
}

#[test]
fn null_claims_are_none() {
    let claims = parse(json!({ "groups": null, "roles": null }));
    assert_eq!(claims.groups, None);
    assert_eq!(claims.roles, None);
}

#[test]
fn list_of_strings_is_kept_in_order() {
    let claims = parse(json!({ "groups": ["b", "a"], "roles": ["admin"] }));
    assert_eq!(claims.groups, strings(&["b", "a"]));
    assert_eq!(claims.roles, strings(&["admin"]));
}

#[test]
fn single_string_becomes_one_element() {
    let claims = parse(json!({ "groups": "engineering-all" }));
    assert_eq!(claims.groups, strings(&["engineering-all"]));
}

#[test]
fn single_string_with_spaces_is_not_split_on_whitespace() {
    let claims = parse(json!({ "groups": "Engineering Team" }));
    assert_eq!(claims.groups, strings(&["Engineering Team"]));
}

#[test]
fn json_array_string_is_parsed() {
    let claims = parse(json!({ "groups": "[\"pkgly-users\"]", "roles": "[\"a\", \"b\"]" }));
    assert_eq!(claims.groups, strings(&["pkgly-users"]));
    assert_eq!(claims.roles, strings(&["a", "b"]));
}

#[test]
fn json_array_string_ignores_unusable_elements() {
    let claims = parse(json!({ "groups": "[\"a\", 1, null, \"\", \"b\"]" }));
    assert_eq!(claims.groups, strings(&["a", "b"]));
}

#[test]
fn comma_separated_string_is_split_and_trimmed() {
    let claims = parse(json!({ "groups": " a, b ,,c ,  " }));
    assert_eq!(claims.groups, strings(&["a", "b", "c"]));
}

#[test]
fn malformed_json_array_string_falls_back_to_comma_split() {
    let claims = parse(json!({ "groups": "[a,b" }));
    assert_eq!(claims.groups, strings(&["[a", "b"]));
}

#[test]
fn empty_and_blank_strings_yield_empty_list() {
    let claims = parse(json!({ "groups": "", "roles": "   " }));
    assert_eq!(claims.groups, strings(&[]));
    assert_eq!(claims.roles, strings(&[]));
}

#[test]
fn list_drops_empty_and_non_string_elements() {
    let claims =
        parse(json!({ "groups": ["a", "", "  ", 7, null, true, ["x"], {"k": "v"}, " b "] }));
    assert_eq!(claims.groups, strings(&["a", "b"]));
}

#[test]
fn list_elements_are_not_comma_split() {
    let claims = parse(json!({ "groups": ["CN=ops,OU=teams"] }));
    assert_eq!(claims.groups, strings(&["CN=ops,OU=teams"]));
}

#[test]
fn odd_top_level_types_never_fail_the_login() {
    for odd in [json!(42), json!(true), json!({ "a": "b" }), json!(1.5)] {
        let claims = parse(json!({ "groups": odd.clone(), "roles": odd }));
        assert_eq!(claims.groups, None);
        assert_eq!(claims.roles, None);
    }
}

#[test]
fn other_claims_still_parse_with_odd_groups() {
    let claims = parse(json!({ "email": "a@example.com", "groups": 5 }));
    assert_eq!(claims.email.as_deref(), Some("a@example.com"));
    assert_eq!(claims.sub, "user-1");
}
