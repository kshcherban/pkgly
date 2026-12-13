// ABOUTME: Exercises OAuth claim handling and local account resolution.
// ABOUTME: Checks role mapping and verified identity requirements.
#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;

#[test]
fn extract_roles_combines_roles_and_groups() {
    let claims = IdTokenClaims {
        iss: "https://accounts.google.com".into(),
        sub: "user-1".to_string(),
        email: Some("user@example.com".to_string()),
        email_verified: None,
        preferred_username: None,
        name: None,
        given_name: None,
        roles: Some(serde_json::json!(["admin", "admin"])),
        groups: Some(serde_json::json!(["team-a"])),
    };

    let roles = extract_roles(OAuth2ProviderKind::Microsoft, &claims, false);
    assert_eq!(roles, vec!["admin", "team-a"]);
}

#[test]
fn extract_roles_adds_google_fallback_when_missing() {
    let claims = IdTokenClaims {
        iss: "https://accounts.google.com".into(),
        sub: "user-2".to_string(),
        email: Some("user@example.com".to_string()),
        email_verified: Some(true),
        preferred_username: None,
        name: None,
        given_name: None,
        roles: None,
        groups: None,
    };

    let roles = extract_roles(OAuth2ProviderKind::Google, &claims, false);
    assert_eq!(roles, vec!["group:user@example.com".to_string()]);
}

#[test]
fn extract_roles_skips_google_email_fallback_when_unverified() {
    let claims = IdTokenClaims {
        iss: "https://accounts.google.com".into(),
        sub: "user-3".to_string(),
        email: Some("user@example.com".to_string()),
        email_verified: Some(false),
        preferred_username: None,
        name: None,
        given_name: None,
        roles: None,
        groups: None,
    };

    let roles = extract_roles(OAuth2ProviderKind::Google, &claims, false);
    assert!(roles.is_empty());
}

#[test]
fn map_roles_from_claims_matches_configured_groups() {
    let claims = vec!["GROUP-Admins".to_string(), "team-engineering".to_string()];
    let mappings = vec![
        OAuth2GroupRoleMapping {
            provider: OAuth2ProviderKind::Microsoft,
            group: "group-admins".to_string(),
            roles: vec!["admin".to_string()],
        },
        OAuth2GroupRoleMapping {
            provider: OAuth2ProviderKind::Google,
            group: "team-engineering".to_string(),
            roles: vec!["engineering".to_string()],
        },
    ];

    let result = map_roles_from_claims(OAuth2ProviderKind::Microsoft, &claims, &mappings);
    assert_eq!(result, vec!["admin".to_string()]);
}

#[test]
fn oauth_denied_redirect_sets_location_header() {
    let response = super::oauth_denied_redirect("invalid_state");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok());
    assert_eq!(location, Some("/oauth/denied?reason=invalid_state"));
}

#[tokio::test]
async fn oauth_identity_requires_verified_link_to_existing_account() {
    use crate::app::api::user::tests::{fresh_db, insert_user};
    use tracing::instrument::WithSubscriber;
    let _guard = crate::test_support::DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let pool = db.pool();
    insert_user(
        pool,
        "Previously registered",
        "member",
        "member@example.org",
    )
    .await;
    let mut claims: IdTokenClaims = serde_json::from_value(serde_json::json!({
        "iss":"https://accounts.google.com", "sub":"stable-member-id", "preferred_username":"member", "email":"member@example.org"
    }))
    .unwrap();
    let rbac = OAuth2Rbac::from_config(&crate::app::config::OAuth2CasbinConfig {
        policy: "g, member@example.org, readonly\ng, other@example.org, admin".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Mutex::new(log.reopen().unwrap()))
            .finish(),
    );
    let resolve = |claims: IdTokenClaims| {
        let rbac = &rbac;
        async move { accounts::authorize(pool, &claims, false, Some(rbac), &[]).await }
            .with_subscriber(subscriber.clone())
    };
    let denied = resolve(claims.clone()).await.unwrap_err();
    assert_eq!(
        denied.headers()[LOCATION],
        "/oauth/denied?reason=unverified_email"
    );

    claims.email_verified = Some(true);
    let member = resolve(claims.clone()).await.unwrap();
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT admin FROM users WHERE id = $1")
            .bind(member.id)
            .fetch_one(pool)
            .await
            .unwrap()
    );
    claims.email_verified = Some(false);
    claims.email = Some("other@example.org".into());
    claims.preferred_username = None;
    let returning = resolve(claims.clone()).await.unwrap();
    assert_eq!(member.id, returning.id);
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT admin FROM users WHERE id = $1")
            .bind(member.id)
            .fetch_one(pool)
            .await
            .unwrap()
    );

    let mut other_claims = claims.clone();
    other_claims.iss = "https://another-issuer.example".into();
    let separate_issuer = accounts::authorize(pool, &other_claims, true, Some(&rbac), &[])
        .await
        .unwrap_err();
    assert_eq!(
        separate_issuer.headers()[LOCATION],
        "/oauth/denied?reason=unverified_email"
    );

    claims.sub = "different-subject".into();
    claims.email_verified = Some(true);
    claims.email = Some("member@example.org".into());
    let denied = resolve(claims).await.unwrap_err();
    assert_eq!(
        denied.headers()[LOCATION],
        "/oauth/denied?reason=identity_conflict"
    );
    let output = std::fs::read_to_string(log.path()).unwrap();
    let events: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (reason, subject, user_id) in [
        ("unverified_email", "stable-member-id", None),
        ("identity_conflict", "different-subject", Some(member.id)),
    ] {
        assert!(
            events.iter().any(|event| {
                let fields = &event["fields"];
                event["level"] == "WARN"
                    && fields["reason"] == reason
                    && fields["issuer"] == "https://accounts.google.com"
                    && fields["subject"] == subject
                    && fields["user_id"] == serde_json::json!(user_id)
            }),
            "missing denial log for {reason}"
        );
    }
}

#[tokio::test]
async fn oauth_provisioning_commits_only_an_authorized_identity() {
    use crate::app::api::user::tests::{fresh_db, insert_user};
    let _guard = crate::test_support::DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let pool = db.pool();
    let existing = insert_user(pool, "Member", "member", "old@example.org").await;
    let claims = serde_json::from_value(serde_json::json!({
        "iss":"https://accounts.google.com", "sub":"new-member-id", "preferred_username":"member", "email":"new@example.org",
        "email_verified":true
    }))
    .unwrap();
    let rbac = OAuth2Rbac::from_config(&Default::default()).await.unwrap();
    let denied = accounts::authorize(pool, &claims, true, Some(&rbac), &[])
        .await
        .unwrap_err();
    assert_eq!(denied.headers()[LOCATION], "/oauth/denied?reason=no_roles");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 1);

    let mapped = vec!["readonly".to_string()];
    let attempt = || accounts::authorize(pool, &claims, true, Some(&rbac), &mapped);
    let (first, second) = tokio::join!(attempt(), attempt());
    let created = first.unwrap();
    assert_ne!(created.id, existing.id);
    assert_eq!(created.id, second.unwrap().id);
    assert_eq!(created.email.unwrap().to_string(), "new@example.org");
}

#[test]
fn generic_oidc_principal_uses_standard_claims_and_never_assumes_verified_email() {
    for verified in [None, Some(false), Some(true)] {
        let claims: IdTokenClaims = serde_json::from_value(serde_json::json!({
            "iss":"https://issuer.example","sub":"opaque-id", "preferred_username":"User.Name", "email":"user@example.com",
            "email_verified":verified, "name":"Display Name"
        }))
        .unwrap();
        let principal = build_principal(&claims);
        assert_eq!(principal.username, "user_name");
        assert_eq!(principal.email_verified, verified == Some(true));
        assert_eq!(principal.display_name, "Display Name");
        assert_eq!(principal.email.as_deref(), Some("user@example.com"));
        assert!(extract_roles("company-sso".parse().unwrap(), &claims, false).is_empty());
    }
}

mod database;
mod zitadel;

#[test]
fn generic_oidc_persisted_state_expiry_and_legacy_rows() {
    let legacy = PersistedOAuthState {
        provider: "google".into(),
        pkce_verifier: "saved".into(),
        redirect: None,
        created_at: Utc::now(),
        nonce: None,
        callback_uri: None,
        config_fingerprint: None,
    };
    assert!(!legacy.is_expired());
    assert_eq!(
        legacy.into_export().unwrap().provider,
        OAuth2ProviderKind::Google
    );
    let expired = PersistedOAuthState {
        provider: "company".into(),
        pkce_verifier: "saved".into(),
        redirect: None,
        created_at: Utc::now() - Duration::seconds(301),
        nonce: Some("nonce".into()),
        callback_uri: None,
        config_fingerprint: None,
    };
    assert!(expired.is_expired());
}
