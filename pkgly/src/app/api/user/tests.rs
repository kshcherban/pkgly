// ABOUTME: Tests user account API response behavior and session cookies.
// ABOUTME: Covers login, profile, token, and session edge cases.
#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use axum_extra::extract::cookie::Cookie;
use chrono::{DateTime, FixedOffset};
use http_body_util::BodyExt;
use nr_core::{
    database::{
        DatabaseConfig,
        entities::user::{NewUserRequest, auth_token::AuthToken},
        migration::run_migrations,
    },
    user::{Email, Username, permissions::RepositoryActions, scopes::NRScope},
};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::str::FromStr;
use testcontainers::{Container, clients::Cli, images::generic::GenericImage};

use crate::{app::authentication::OnlySessionAllowedAuthentication, test_support::DB_TEST_LOCK};

fn fixed_time() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2024-01-01T00:00:00+00:00").unwrap()
}

fn sample_user() -> UserSafeData {
    UserSafeData {
        id: 1,
        name: "Test User".into(),
        username: Username::new("test_user".into()).unwrap(),
        email: Some(Email::new("user@example.com".into()).unwrap()),
        require_password_change: false,
        active: true,
        admin: false,
        user_manager: false,
        system_manager: false,
        default_repository_actions: vec![RepositoryActions::Read],
        updated_at: fixed_time(),
        created_at: fixed_time(),
    }
}

fn sample_session() -> Session {
    Session {
        user_id: 1,
        session_id: "session-id".into(),
        user_agent: "agent".into(),
        ip_address: "127.0.0.1".into(),
        expires: fixed_time(),
        created: fixed_time(),
    }
}

fn sample_session_for_user(user_id: i32) -> Session {
    Session {
        user_id,
        ..sample_session()
    }
}

#[test]
fn session_cookie_uses_secure_lax_for_https() {
    let cookie = session_cookie("session-id".to_string(), true);
    let encoded = cookie.encoded().to_string();

    assert!(encoded.contains("HttpOnly"));
    assert!(encoded.contains("Path=/"));
    assert!(encoded.contains("Secure"));
    assert!(encoded.contains("SameSite=Lax"));
}

#[test]
fn session_cookie_uses_lax_without_secure_for_http() {
    let cookie = session_cookie("session-id".to_string(), false);
    let encoded = cookie.encoded().to_string();

    assert!(encoded.contains("HttpOnly"));
    assert!(encoded.contains("Path=/"));
    assert!(!encoded.contains("Secure"));
    assert!(encoded.contains("SameSite=Lax"));
}

#[test]
fn session_removal_cookie_matches_transport_attributes() {
    let https_cookie = session_removal_cookie(true).encoded().to_string();
    assert!(https_cookie.contains("Path=/"));
    assert!(https_cookie.contains("Secure"));
    assert!(https_cookie.contains("SameSite=Lax"));

    let http_cookie = session_removal_cookie(false).encoded().to_string();
    assert!(http_cookie.contains("Path=/"));
    assert!(!http_cookie.contains("Secure"));
    assert!(http_cookie.contains("SameSite=Lax"));
}

fn sample_auth_token() -> AuthToken {
    AuthToken {
        id: 1,
        user_id: 1,
        name: Some("token".into()),
        description: None,
        token: "token".into(),
        active: true,
        source: "test".into(),
        expires_at: None,
        created_at: fixed_time(),
    }
}

fn sample_me_with_session() -> MeWithSession {
    MeWithSession::from((sample_session(), sample_user()))
}

pub(super) struct TestDb {
    pool: PgPool,
    port: u16,
    _container: Container<'static, GenericImage>,
    _docker: &'static Cli,
}

impl TestDb {
    pub(super) fn pool(&self) -> &PgPool {
        &self.pool
    }
}

async fn start_postgres() -> TestDb {
    let docker: &'static Cli = Box::leak(Box::new(Cli::default()));
    let image = GenericImage::new("postgres", "18-alpine")
        .with_env_var("POSTGRES_PASSWORD", "password")
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_DB", "postgres");
    let container = docker.run(image);
    let port = container.get_host_port_ipv4(5432);
    let url = format!("postgres://postgres:password@127.0.0.1:{port}/postgres");

    let mut last_err: Option<anyhow::Error> = None;
    for _ in 0..60 {
        match PgPoolOptions::new().max_connections(4).connect(&url).await {
            Ok(pool) => {
                return TestDb {
                    pool,
                    port,
                    _container: container,
                    _docker: docker,
                };
            }
            Err(err) => {
                last_err = Some(err.into());
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            }
        }
    }

    panic!(
        "postgres container did not become ready: {}",
        last_err.unwrap_or_else(|| anyhow::anyhow!("unknown error"))
    );
}

pub(super) async fn fresh_db() -> TestDb {
    let db = start_postgres().await;
    run_migrations(db.pool()).await.expect("run migrations");
    db
}

async fn test_site(db: &TestDb, root: &std::path::Path) -> Pkgly {
    Pkgly::new(
        crate::app::config::Mode::Debug,
        crate::app::config::SiteSetting::default(),
        crate::app::config::SecuritySettings::default(),
        crate::app::authentication::session::SessionManagerConfig {
            database_location: root.join("sessions.redb"),
            ..Default::default()
        },
        crate::repository::StagingConfig {
            staging_dir: root.join("staging"),
            ..Default::default()
        },
        None,
        DatabaseConfig {
            user: "postgres".into(),
            password: "password".into(),
            database: "postgres".into(),
            host: "127.0.0.1".into(),
            port: Some(db.port),
        },
        Some(root.join("storages")),
    )
    .await
    .expect("create site")
}

pub(super) async fn insert_user(
    pool: &PgPool,
    name: &str,
    username: &str,
    email: &str,
) -> nr_core::database::entities::user::UserSafeData {
    NewUserRequest {
        name: name.to_string(),
        username: Username::new(username.to_string()).expect("username"),
        email: Some(Email::new(email.to_string()).expect("email")),
        password: None,
        permissions: None,
    }
    .insert(pool)
    .await
    .expect("insert user")
    .into()
}

#[tokio::test]
async fn me_returns_bad_request_for_auth_token() {
    let response = me(Authentication::AuthToken(
        sample_auth_token(),
        sample_user(),
    ))
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        std::str::from_utf8(&bytes).unwrap(),
        "Use whoami instead of me for Auth Tokens"
    );
}

#[tokio::test]
async fn login_response_sets_cookie_and_body() {
    let cookie = Cookie::build(("session", "abc123"))
        .secure(true)
        .path("/")
        .build();
    let me = sample_me_with_session();
    let cookie_value = cookie.encoded().to_string();

    let response = login_success_response(cookie.clone(), me.clone());

    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers
            .get(SET_COOKIE)
            .and_then(|value| value.to_str().ok()),
        Some(cookie_value.as_str())
    );
    assert_eq!(
        headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );

    let collected = response.into_body().collect().await.unwrap();
    let body = collected.to_bytes();
    let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload, json!(me));
}

#[tokio::test]
async fn change_email_updates_current_session_user() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = test_site(&db, root.path()).await;
    let user = insert_user(db.pool(), "Test User", "test_user", "user@example.com").await;

    let response = change_email(
        Authentication::Session(sample_session_for_user(user.id), user.clone()),
        axum::extract::State(site.clone()),
        Json(ChangeEmailRequest {
            email: "updated@example.com".into(),
        }),
    )
    .await
    .expect("handler ok");

    assert_eq!(response.status(), StatusCode::OK);
    let payload = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let updated: UserSafeData = serde_json::from_slice(&payload).expect("updated user");
    assert_eq!(updated.email.as_deref(), Some("updated@example.com"));

    let stored = UserSafeData::get_by_id(user.id, db.pool())
        .await
        .expect("lookup")
        .expect("user");
    assert_eq!(stored.email.as_deref(), Some("updated@example.com"));

    site.close().await;
}

#[tokio::test]
async fn change_email_returns_conflict_when_email_is_taken() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = test_site(&db, root.path()).await;
    let user = insert_user(db.pool(), "Test User", "test_user", "user@example.com").await;
    let _other = insert_user(db.pool(), "Other User", "other_user", "taken@example.com").await;

    let response = change_email(
        Authentication::Session(sample_session_for_user(user.id), user),
        axum::extract::State(site.clone()),
        Json(ChangeEmailRequest {
            email: "taken@example.com".into(),
        }),
    )
    .await
    .expect("handler ok");

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let payload: serde_json::Value = serde_json::from_slice(
        &response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes(),
    )
    .expect("json");
    assert_eq!(payload["details"], "email");

    site.close().await;
}

#[tokio::test]
async fn change_email_rejects_auth_token_requests() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = test_site(&db, root.path()).await;

    let response = change_email(
        Authentication::AuthToken(sample_auth_token(), sample_user()),
        axum::extract::State(site.clone()),
        Json(ChangeEmailRequest {
            email: "updated@example.com".into(),
        }),
    )
    .await
    .expect("handler ok");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(
        std::str::from_utf8(&body).expect("utf8"),
        "Must be a session"
    );

    site.close().await;
}

#[test]
fn token_create_request_accepts_missing_and_null_expiration() {
    let missing: tokens::NewAuthTokenRequest =
        serde_json::from_value(json!({ "scopes": ["ReadRepository"] })).expect("missing");
    assert!(missing.expires_in_days.is_none());

    let null: tokens::NewAuthTokenRequest =
        serde_json::from_value(json!({ "expires_in_days": null })).expect("null");
    assert!(null.expires_in_days.is_none());
}

#[test]
fn token_expiration_days_validation_rejects_invalid_values() {
    let now = fixed_time();
    for value in [json!(0), json!(-1), json!(1.5), json!("7"), json!(true)] {
        assert!(tokens::expires_at_from_days(Some(&value), now).is_err());
    }
}

#[test]
fn token_expiration_days_validation_computes_days() {
    let now = fixed_time();
    let expires_at = tokens::expires_at_from_days(Some(&json!(7)), now)
        .expect("valid")
        .expect("expires at");

    assert_eq!(expires_at, now + chrono::Duration::days(7));
    assert_eq!(
        tokens::expires_at_from_days(None, now).expect("missing"),
        None
    );
    assert_eq!(
        tokens::expires_at_from_days(Some(&json!(null)), now).expect("null"),
        None
    );
}

#[tokio::test]
async fn create_token_persists_expiration_and_get_by_id_returns_scopes() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = test_site(&db, root.path()).await;
    let user = insert_user(db.pool(), "Test User", "test_user", "user@example.com").await;

    let response = tokens::create(
        OnlySessionAllowedAuthentication {
            user: user.clone(),
            session: sample_session_for_user(user.id),
        },
        TypedHeader(UserAgent::from_str("test-agent").expect("user agent")),
        axum::extract::State(site.clone()),
        Json(tokens::NewAuthTokenRequest {
            name: Some("CI".into()),
            description: Some("automation".into()),
            expires_in_days: Some(json!(7)),
            scopes: vec![NRScope::ReadRepository],
            repository_scopes: Vec::new(),
        }),
    )
    .await
    .expect("handler ok");

    assert_eq!(response.status(), StatusCode::OK);
    let payload: tokens::NewAuthTokenResponse = serde_json::from_slice(
        &response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes(),
    )
    .expect("new token response");
    assert!(payload.expires_at.is_some());

    let stored = AuthToken::get_by_id_and_user_id(payload.id, user.id, db.pool())
        .await
        .expect("lookup")
        .expect("token");
    assert!(stored.expires_at.is_some());

    let full = AuthTokenFullResponse::find_by_id_and_user_id(payload.id, user.id, db.pool())
        .await
        .expect("full lookup")
        .expect("full token");
    assert_eq!(full.scopes.len(), 1);
    assert_eq!(full.scopes[0].scope, NRScope::ReadRepository);

    let other = insert_user(db.pool(), "Other User", "other_user", "other@example.com").await;
    let not_owned = AuthTokenFullResponse::find_by_id_and_user_id(payload.id, other.id, db.pool())
        .await
        .expect("other lookup");
    assert!(not_owned.is_none());

    site.close().await;
}
