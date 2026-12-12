#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;

fn google_settings() -> OAuth2Settings {
    let mut settings = OAuth2Settings::default();
    settings.enabled = true;
    settings.redirect_base_url = Some("https://app.example.com".to_string());
    settings.google = Some(OAuth2GoogleConfig {
        client_id: "client-id".to_string(),
        client_secret: "client-secret".to_string(),
        scopes: vec!["openid".to_string(), "profile".to_string()],
        redirect_path: None,
        split_scalar_claims_on_comma: false,
    });
    settings
}

#[test]
fn normalize_scopes_returns_defaults_when_empty() {
    let scopes = Vec::<String>::new();
    let normalized = normalize_scopes(&scopes);
    assert_eq!(normalized, vec!["openid", "profile", "email"]);
}

#[test]
fn normalize_scopes_deduplicates_and_preserves_order() {
    let scopes = vec![
        "email".to_string(),
        "profile".to_string(),
        "email".to_string(),
        String::new(),
    ];
    let normalized = normalize_scopes(&scopes);
    assert_eq!(normalized, vec!["email", "profile"]);
}

#[tokio::test]
async fn oauth_service_generates_authorization_url() {
    let settings = google_settings();
    let service = OAuth2Service::new(settings.clone())
        .expect("service construction should succeed")
        .expect("service should be available");

    let redirect = service
        .begin_authorization(
            OAuth2ProviderKind::Google,
            settings.redirect_base_url.as_deref(),
            Some("/welcome".to_string()),
        )
        .expect("authorization URL should be generated");

    assert!(
        redirect
            .authorization_url
            .as_str()
            .starts_with("https://accounts.google.com")
    );
    assert!(!redirect.state.is_empty());
}

#[test]
fn oauth_service_rejects_missing_providers() {
    let mut settings = OAuth2Settings::default();
    settings.enabled = true;
    let result = OAuth2Service::new(settings);
    assert!(result.is_err());
}

#[tokio::test]
async fn generic_oidc_authorization_uses_configuration_and_persists_nonce() {
    for id in ["company-sso", "partner-login"] {
        let settings: OAuth2Settings = serde_json::from_value(serde_json::json!({
            "enabled":true, "redirect_base_url":"https://pkgly.example",
            "generic_providers":[{"id":id,"display_name":"Custom login","issuer":"https://id.example/team",
                "client_id":"client", "client_secret":"secret",
                "endpoints":{"authorization_url":"https://id.example/unusual/authorize",
                    "token_url":"https://id.example/unusual/token","jwks_url":"https://id.example/keys"}}]
        })).unwrap();
        let service = OAuth2Service::new(settings).unwrap().unwrap();
        let provider = id.parse().unwrap();
        let redirect = service
            .begin_authorization(provider, None, Some("/browse".into()))
            .unwrap();
        assert_eq!(redirect.authorization_url.path(), "/unusual/authorize");
        let params: std::collections::HashMap<_, _> =
            redirect.authorization_url.query_pairs().collect();
        assert_eq!(params["client_id"], "client");
        assert_eq!(params["code_challenge_method"], "S256");
        let snapshot = service.export_state(&redirect.state).unwrap();
        assert_eq!(snapshot.provider.to_string(), id);
        assert_eq!(snapshot.nonce.as_deref(), Some(params["nonce"].as_ref()));
        assert_eq!(
            snapshot.callback_uri.as_deref(),
            Some("https://pkgly.example/api/user/oauth2/callback")
        );
        assert!(snapshot.config_fingerprint.is_some());
        let info = service.provider_descriptors();
        assert_eq!(info[0].display_name, "Custom login");
    }
}

#[tokio::test]
async fn generic_oidc_disabled_provider_is_not_advertised() {
    let mut settings = google_settings();
    settings.generic_providers =
        serde_json::from_value(serde_json::json!([{"id":"unused", "enabled":false}])).unwrap();
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    assert_eq!(service.provider_descriptors().len(), 1);
    assert!(
        service
            .begin_authorization("unused".parse().unwrap(), None, None)
            .is_err()
    );
}

#[tokio::test]
async fn generic_oidc_rejects_missing_nonce_and_removed_provider_before_exchange() {
    let settings: OAuth2Settings=serde_json::from_value(serde_json::json!({"enabled":true,"redirect_base_url":"https://pkgly.example",
        "generic_providers":[{"id":"company","display_name":"Company","issuer":"https://id.example","client_id":"pkgly","client_secret":"secret",
            "endpoints":{"authorization_url":"https://id.example/auth","token_url":"https://id.example/token","jwks_url":"https://id.example/keys"}}]})).unwrap();
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    let auth = service
        .begin_authorization("company".parse().unwrap(), None, None)
        .unwrap();
    let snapshot = service.export_state(&auth.state).unwrap();
    for missing in [
        "nonce",
        "callback_uri",
        "config_fingerprint",
        "changed_callback",
    ] {
        let mut invalid = snapshot.clone();
        match missing {
            "nonce" => invalid.nonce = None,
            "callback_uri" => invalid.callback_uri = None,
            "config_fingerprint" => invalid.config_fingerprint = None,
            _ => invalid.callback_uri = Some("https://other.example/callback".into()),
        }
        assert!(
            matches!(
                service
                    .exchange_code_with_export(
                        None,
                        AuthorizationCode::new("code".into()),
                        invalid,
                    )
                    .await,
                Err(OAuth2ServiceError::InvalidState)
            ),
            "{missing}"
        );
    }
    let removed = OAuth2Service::new(google_settings()).unwrap().unwrap();
    assert!(matches!(
        removed
            .exchange_code_with_export(None, AuthorizationCode::new("code".into()), snapshot)
            .await,
        Err(OAuth2ServiceError::ProviderNotConfigured(_))
    ));
}

#[tokio::test]
async fn generic_oidc_can_disable_the_last_custom_provider() {
    let settings: OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true, "generic_providers": [{"id":"company", "enabled":false}]
    }))
    .unwrap();
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    assert!(service.provider_descriptors().is_empty());
    assert!(
        service
            .begin_authorization("company".parse().unwrap(), None, None)
            .is_err()
    );
}

#[test]
fn generic_oidc_login_rejects_provider_with_missing_endpoints() {
    let mut settings = google_settings();
    settings.generic_providers = serde_json::from_value(serde_json::json!([{
        "id": "company", "display_name": "Company", "issuer": "https://issuer.example",
        "client_id": "client", "client_secret": "secret"
    }]))
    .unwrap();
    assert!(matches!(
        OAuth2Service::new(settings),
        Err(OAuth2ServiceError::ClientConstruction(_))
    ));
}

#[tokio::test]
async fn builtin_token_verification_rejects_malformed_tokens_and_custom_providers() {
    let service = OAuth2Service::new(google_settings()).unwrap().unwrap();
    let jwks = JwksManager::new(ReqwestJwksFetcher::new().unwrap(), Duration::from_secs(60));
    for provider in [OAuth2ProviderKind::Google, OAuth2ProviderKind::Microsoft] {
        let error = service
            .verify_builtin_token(&provider, "invalid-token", &jwks)
            .await
            .unwrap_err();
        assert_eq!(error, "Invalid builtin identity token");
    }
    let error = service
        .verify_builtin_token(
            &OAuth2ProviderKind::Custom("company".into()),
            "invalid-token",
            &jwks,
        )
        .await
        .unwrap_err();
    assert_eq!(error, "Unexpected generic provider");
}

fn jumpcloud_settings(redirect_path: Option<&str>) -> OAuth2Settings {
    serde_json::from_value(serde_json::json!({
        "enabled": true,
        "redirect_base_url": "https://pkgly.example",
        "jumpcloud": {
            "client_id": "jc-client", "client_secret": "jc-secret",
            "redirect_path": redirect_path
        }
    }))
    .unwrap()
}

#[tokio::test]
async fn builtin_jumpcloud_authorization_uses_fixed_endpoints_and_nonce() {
    let service = OAuth2Service::new(jumpcloud_settings(None))
        .unwrap()
        .unwrap();
    let kind: OAuth2ProviderKind = "jumpcloud".parse().unwrap();
    let redirect = service
        .begin_authorization(kind, Some("https://pkgly.example"), None)
        .unwrap();
    let url = redirect.authorization_url.as_str();
    assert!(
        url.starts_with("https://oauth.id.jumpcloud.com/oauth2/auth?"),
        "{url}"
    );
    assert!(url.contains("client_id=jc-client"));
    assert!(url.contains("scope=openid+profile+email"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("nonce="));
}

#[test]
fn builtin_jumpcloud_is_listed_after_google_and_microsoft_with_its_label() {
    let mut settings = jumpcloud_settings(Some("/jc/callback"));
    settings.google = google_settings().google;
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    let listed: Vec<_> = service
        .provider_descriptors()
        .into_iter()
        .map(|d| (d.provider, d.display_name, d.redirect_path))
        .collect();
    assert_eq!(listed[0].0, "google");
    assert_eq!(
        listed[1],
        (
            "jumpcloud".to_string(),
            "JumpCloud".to_string(),
            Some("/jc/callback".to_string())
        )
    );
}

#[test]
fn builtin_jumpcloud_without_credentials_is_not_a_provider() {
    let mut settings = jumpcloud_settings(None);
    settings.jumpcloud.as_mut().unwrap().client_secret.clear();
    assert!(OAuth2Service::new(settings).is_err());
}

#[test]
fn custom_jumpcloud_provider_still_registers_under_the_same_kind() {
    let settings: OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true, "redirect_base_url": "https://pkgly.example",
        "generic_providers": [{"id": "jumpcloud", "display_name": "JumpCloud (custom)",
            "issuer": "https://oauth.id.jumpcloud.com/", "client_id": "c", "client_secret": "s",
            "endpoints": {"authorization_url": "https://oauth.id.jumpcloud.com/oauth2/auth",
                "token_url": "https://oauth.id.jumpcloud.com/oauth2/token",
                "jwks_url": "https://oauth.id.jumpcloud.com/.well-known/jwks.json"}}]
    }))
    .unwrap();
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    let kind: OAuth2ProviderKind = "jumpcloud".parse().unwrap();
    assert!(service.providers().any(|p| p == kind));
    assert_eq!(
        service.provider_descriptors()[0].display_name,
        "JumpCloud (custom)"
    );
}

#[test]
fn scalar_claim_splitting_defaults_off_and_is_scoped_to_provider() {
    let mut settings = jumpcloud_settings(None);
    assert!(
        !settings
            .jumpcloud
            .as_ref()
            .unwrap()
            .split_scalar_claims_on_comma
    );
    settings
        .jumpcloud
        .as_mut()
        .unwrap()
        .split_scalar_claims_on_comma = true;
    settings.google = google_settings().google;
    let service = OAuth2Service::new(settings).unwrap().unwrap();
    assert!(service.split_scalar_claims_on_comma(&"jumpcloud".parse().unwrap()));
    assert!(!service.split_scalar_claims_on_comma(&OAuth2ProviderKind::Google));
    assert!(!service.split_scalar_claims_on_comma(&OAuth2ProviderKind::Microsoft));
}
