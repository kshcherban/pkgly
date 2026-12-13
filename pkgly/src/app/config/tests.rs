// ABOUTME: Tests validation and normalization of application configuration values.
// ABOUTME: Covers trusted site URL requirements used by security-sensitive links.
use super::{ConfigError, normalize_app_url};

#[test]
fn normalizes_site_url_path() {
    assert_eq!(
        normalize_app_url("https://panel.example/pkgly").unwrap(),
        "https://panel.example/pkgly/"
    );
}

#[test]
fn rejects_untrusted_site_url_shapes() {
    for value in [
        "javascript:alert(1)",
        "https://user:pass@panel.example/",
        "https://panel.example/?redirect=evil",
        "https://panel.example/#fragment",
    ] {
        assert!(matches!(
            normalize_app_url(value),
            Err(ConfigError::InvalidAppUrl(_))
        ));
    }
}

#[test]
fn generic_oidc_configuration_preserves_builtins_and_custom_ids() {
    let settings: super::OAuth2Settings = serde_json::from_value(serde_json::json!({
        "google": {"client_id": "google-client", "client_secret": "google-secret"},
        "generic_providers": [{"id": "company-sso", "display_name": "Company", "issuer": "https://id.example/team",
            "client_id": "pkgly", "client_secret": "secret", "endpoints":{"authorization_url":"https://id.example/auth","token_url":"https://id.example/token","jwks_url":"https://keys.example/jwks"}}]
    })).unwrap();
    settings.validate_providers().unwrap();
    assert!(settings.google.is_some());
    assert_eq!(settings.generic_providers[0].id, "company-sso");
    let kind: super::OAuth2ProviderKind = serde_json::from_str("\"company-sso\"").unwrap();
    assert_eq!(kind.to_string(), "company-sso");
    assert_eq!(serde_json::to_string(&kind).unwrap(), "\"company-sso\"");
    assert!(
        super::OAuth2Settings::default()
            .generic_providers
            .is_empty()
    );
}

#[test]
fn generic_oidc_configuration_rejects_invalid_contracts() {
    let valid = serde_json::json!({"id": "company-sso", "display_name": "Company", "issuer": "https://id.example",
        "client_id": "pkgly", "client_secret": "secret", "endpoints":{"authorization_url":"https://id.example/auth","token_url":"https://id.example/token","jwks_url":"https://keys.example/jwks"}});
    for (field, value) in [
        ("id", "Google"),
        ("id", "entra_id"),
        ("id", "../sso"),
        ("id", ""),
        ("issuer", "http://id.example"),
        ("issuer", "https://user:pass@id.example"),
        ("id_token_signing_alg", "HS256"),
        ("token_endpoint_auth_method", "none"),
    ] {
        let mut provider = valid.clone();
        provider[field] = value.into();
        let parsed = serde_json::from_value::<super::OAuth2Settings>(
            serde_json::json!({"generic_providers": [provider]}),
        );
        assert!(
            parsed.is_err() || parsed.unwrap().validate_providers().is_err(),
            "{field}: {value}"
        );
    }
    for providers in [
        serde_json::json!([valid.clone(), valid.clone()]),
        serde_json::json!([{ "endpoints": {"authorization_url":"https://id.example/auth"},
            "id":"other", "issuer":"https://id.example", "client_id":"pkgly", "client_secret":"secret"}]),
        serde_json::json!([{ "id":"other", "issuer":"https://id.example", "client_id":"pkgly", "client_secret":"secret", "scopes":["email"]}]),
    ] {
        let parsed = serde_json::from_value::<super::OAuth2Settings>(
            serde_json::json!({"generic_providers":providers}),
        );
        assert!(parsed.is_err() || parsed.unwrap().validate_providers().is_err());
    }
}

#[test]
fn generic_oidc_role_mappings_require_configured_custom_provider_ids() {
    use super::OAuth2Settings;
    let mut settings: OAuth2Settings = serde_json::from_value(serde_json::json!({
        "generic_providers": [{"id":"company", "enabled":false}],
        "group_role_mappings": [
            {"provider":"company", "group":"staff", "roles":["read"]},
            {"provider":"google", "group":"existing", "roles":["read"]}
        ]
    }))
    .unwrap();
    assert!(settings.validate_providers().is_ok());
    settings.generic_providers.clear();
    assert!(settings.validate_providers().is_err());
    settings.group_role_mappings.remove(0);
    assert!(settings.validate_providers().is_ok());
}

#[test]
fn enabled_generic_oidc_provider_requires_saved_endpoints() {
    let mut provider: super::OAuth2GenericConfig = serde_json::from_value(serde_json::json!({
        "id": "company", "display_name": "Company", "issuer": "https://id.example",
        "client_id": "pkgly", "client_secret": "secret"
    }))
    .unwrap();
    assert_eq!(
        provider.validate().unwrap_err(),
        "OIDC authorization, token, and signing key URLs are required"
    );
    provider.enabled = false;
    assert!(provider.validate().is_ok());
}

#[test]
fn generic_oidc_rejects_blank_trusted_audiences() {
    let mut provider: super::OAuth2GenericConfig = serde_json::from_value(serde_json::json!({
        "id": "company", "display_name": "Company", "issuer": "https://id.example",
        "client_id": "pkgly", "client_secret": "secret",
        "endpoints": {
            "authorization_url": "https://id.example/authorize",
            "token_url": "https://id.example/token",
            "jwks_url": "https://id.example/keys"
        }
    }))
    .unwrap();
    for audiences in [vec![""], vec!["  "], vec!["project-id", ""]] {
        provider.trusted_audiences = audiences.into_iter().map(String::from).collect();
        assert_eq!(
            provider.validate().unwrap_err(),
            "Trusted audiences cannot be blank"
        );
    }

    // Values are kept exactly as configured, without trimming.
    provider.trusted_audiences = vec![" project-id ".into(), "https://sso.example.com/a,b".into()];
    assert!(provider.validate().is_ok());
    assert_eq!(provider.trusted_audiences[0], " project-id ");
}

#[test]
fn generic_oidc_configuration_uses_generic_providers() {
    let source = r#"
[security.oauth2]
enabled = true

[[security.oauth2.generic_providers]]
id = "company"
display_name = "Company"
issuer = "https://id.example"
client_id = "pkgly"
client_secret = "fixture"
trusted_audiences = ["project-id", "https://sso.example.com/a,b"]

[security.oauth2.generic_providers.endpoints]
authorization_url = "https://id.example/authorize"
token_url = "https://id.example/token"
jwks_url = "https://id.example/keys"
"#;
    let document: toml::Value = toml::from_str(source).unwrap();
    let mut settings: super::OAuth2Settings =
        document["security"]["oauth2"].clone().try_into().unwrap();
    settings.validate_providers().unwrap();
    assert_eq!(settings.generic_providers[0].id, "company");
    assert_eq!(
        settings.generic_providers[0].trusted_audiences,
        vec!["project-id", "https://sso.example.com/a,b"]
    );
    let serialized = serde_json::to_value(&settings).unwrap();
    assert!(serialized.get("providers").is_none());
    assert_eq!(serialized["generic_providers"][0]["id"], "company");
    assert_eq!(
        serialized["generic_providers"][0]["trusted_audiences"],
        serde_json::json!(["project-id", "https://sso.example.com/a,b"])
    );
    let encoded = toml::to_string(&settings).unwrap();
    assert!(encoded.contains("[[generic_providers]]"));
    assert!(encoded.contains("[generic_providers.endpoints]"));

    // Empty allowlists stay out of stored config to keep login fingerprints stable.
    settings.generic_providers[0].trusted_audiences.clear();
    let serialized = serde_json::to_value(&settings).unwrap();
    assert!(
        serialized["generic_providers"][0]
            .get("trusted_audiences")
            .is_none()
    );
}

#[test]
fn provider_kind_parsing_keeps_builtin_aliases_and_custom_ids() {
    use super::OAuth2ProviderKind as Kind;
    use std::str::FromStr;

    assert_eq!(Kind::from_str("google"), Ok(Kind::Google));
    assert_eq!(Kind::from_str("Google"), Ok(Kind::Google));
    for alias in ["microsoft", "azure", "azure_ad", "entra", "entra_id"] {
        assert_eq!(Kind::from_str(alias), Ok(Kind::Microsoft), "{alias}");
    }
    assert_eq!(
        Kind::from_str("company-sso"),
        Ok(Kind::Custom("company-sso".into()))
    );
    assert!(Kind::from_str("Bad Id!").is_err());
    assert!(Kind::from_str("").is_err());
}

#[test]
fn jumpcloud_is_a_custom_provider_id_not_a_reserved_kind() {
    use super::OAuth2ProviderKind as Kind;
    use std::str::FromStr;

    // JumpCloud is configured as a generic OIDC provider. Existing deployments that
    // already use the id `jumpcloud` must keep resolving to the same custom kind,
    // otherwise stored login state, identity links, and role mappings stop matching.
    let kind = Kind::from_str("jumpcloud").unwrap();
    assert_eq!(kind, Kind::Custom("jumpcloud".into()));
    assert_eq!(kind.to_string(), "jumpcloud");
    assert_eq!(serde_json::to_string(&kind).unwrap(), "\"jumpcloud\"");
    assert!(super::valid_custom_provider_id("jumpcloud"));
}

#[test]
fn existing_jumpcloud_custom_provider_and_role_mappings_still_validate() {
    let mut settings: super::OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true,
        "generic_providers": [{
            "id": "jumpcloud", "display_name": "JumpCloud",
            "issuer": "https://oauth.id.jumpcloud.com/",
            "client_id": "pkgly", "client_secret": "secret",
            "scopes": ["openid", "profile", "email"],
            "token_endpoint_auth_method": "client_secret_post",
            "endpoints": {
                "authorization_url": "https://oauth.id.jumpcloud.com/oauth2/auth",
                "token_url": "https://oauth.id.jumpcloud.com/oauth2/token",
                "jwks_url": "https://oauth.id.jumpcloud.com/.well-known/jwks.json"
            }
        }],
        "group_role_mappings": [
            {"provider": "jumpcloud", "group": "pkgly-users", "roles": ["viewer"]}
        ]
    }))
    .unwrap();
    settings.validate_providers().unwrap();
    assert_eq!(
        settings.group_role_mappings[0].provider,
        super::OAuth2ProviderKind::Custom("jumpcloud".into())
    );

    // A mapping that points at a missing jumpcloud provider is still rejected.
    settings.generic_providers.clear();
    assert!(settings.validate_providers().is_err());
}

fn jumpcloud_builtin_settings() -> super::OAuth2Settings {
    serde_json::from_value(serde_json::json!({
        "enabled": true,
        "jumpcloud": {"client_id": "pkgly", "client_secret": "secret"},
        "group_role_mappings": [
            {"provider": "jumpcloud", "group": "pkgly-users", "roles": ["viewer"]}
        ]
    }))
    .unwrap()
}

#[test]
fn builtin_jumpcloud_defaults_to_the_documented_issuer_and_scopes() {
    let settings = jumpcloud_builtin_settings();
    settings.validate_providers().unwrap();
    let jumpcloud = settings.jumpcloud.as_ref().unwrap();
    assert_eq!(jumpcloud.scopes, vec!["openid", "profile", "email"]);
    assert_eq!(jumpcloud.token_endpoint_auth_method, "client_secret_basic");

    let effective = settings.effective_generic_providers();
    assert_eq!(effective.len(), 1);
    let provider = &effective[0];
    assert_eq!(provider.id, "jumpcloud");
    assert_eq!(provider.display_name, "JumpCloud");
    assert_eq!(provider.issuer, "https://oauth.id.jumpcloud.com/");
    assert!(provider.trusted_audiences.is_empty());
    let endpoints = provider.endpoints.as_ref().unwrap();
    assert_eq!(
        endpoints.authorization_url,
        "https://oauth.id.jumpcloud.com/oauth2/auth"
    );
    assert_eq!(
        endpoints.token_url,
        "https://oauth.id.jumpcloud.com/oauth2/token"
    );
    assert_eq!(
        endpoints.jwks_url,
        "https://oauth.id.jumpcloud.com/.well-known/jwks.json"
    );
    provider.validate().unwrap();
}

#[test]
fn builtin_jumpcloud_without_credentials_is_not_registered() {
    let settings: super::OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true, "jumpcloud": {}
    }))
    .unwrap();
    assert!(settings.effective_generic_providers().is_empty());
}

#[test]
fn builtin_jumpcloud_is_listed_before_custom_providers() {
    let mut settings = jumpcloud_builtin_settings();
    settings.group_role_mappings.clear();
    settings.generic_providers = vec![super::OAuth2GenericConfig {
        id: "company".into(),
        ..Default::default()
    }];
    let ids: Vec<_> = settings
        .effective_generic_providers()
        .into_iter()
        .map(|provider| provider.id)
        .collect();
    assert_eq!(ids, vec!["jumpcloud", "company"]);
}

#[test]
fn builtin_jumpcloud_rejects_a_custom_provider_with_the_same_id() {
    let mut settings = jumpcloud_builtin_settings();
    settings.generic_providers = vec![super::OAuth2GenericConfig {
        id: "jumpcloud".into(),
        enabled: false,
        ..Default::default()
    }];
    let error = settings.validate_providers().unwrap_err();
    assert!(error.contains("jumpcloud"), "{error}");
}

#[test]
fn builtin_jumpcloud_rejects_unsupported_client_authentication() {
    let mut settings = jumpcloud_builtin_settings();
    settings
        .jumpcloud
        .as_mut()
        .unwrap()
        .token_endpoint_auth_method = "none".into();
    assert!(settings.validate_providers().is_err());
}

#[test]
fn existing_configs_without_a_jumpcloud_block_are_unchanged() {
    // A stored custom `jumpcloud` provider must keep deserializing and validating
    // exactly as before, and the new built-in block must default to absent.
    let settings: super::OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true,
        "generic_providers": [{
            "id": "jumpcloud", "display_name": "Our JumpCloud",
            "issuer": "https://oauth.id.jumpcloud.com/",
            "client_id": "pkgly", "client_secret": "secret",
            "endpoints": {
                "authorization_url": "https://oauth.id.jumpcloud.com/oauth2/auth",
                "token_url": "https://oauth.id.jumpcloud.com/oauth2/token",
                "jwks_url": "https://oauth.id.jumpcloud.com/.well-known/jwks.json"
            }
        }],
        "group_role_mappings": [
            {"provider": "jumpcloud", "group": "pkgly-users", "roles": ["viewer"]}
        ]
    }))
    .unwrap();
    assert!(settings.jumpcloud.is_none());
    settings.validate_providers().unwrap();
    let effective = settings.effective_generic_providers();
    assert_eq!(effective.len(), 1);
    assert_eq!(effective[0].display_name, "Our JumpCloud");
    assert!(serde_json::to_value(&settings).unwrap()["jumpcloud"].is_null());
}
