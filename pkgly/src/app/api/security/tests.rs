// ABOUTME: Tests security administration authorization and settings endpoints.
// ABOUTME: Exercises manager permissions using real database-backed users.
#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use crate::app::authentication::{AuthenticationRaw, session::Session};
use crate::app::config::{Mode, OAuth2ProviderKind, PasswordRules, SecuritySettings, SiteSetting};
use crate::test_support::DB_TEST_LOCK;
use axum::body::Body;
use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use nr_core::{
    database::{DatabaseConfig, entities::user::NewUserRequest, migration::run_migrations},
    user::{Email, Username},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use testcontainers::{Container, clients::Cli, images::generic::GenericImage};
use tower::ServiceExt;

struct TestDb {
    pool: PgPool,
    port: u16,
    _container: Container<'static, GenericImage>,
    _docker: &'static Cli,
}

impl TestDb {
    fn pool(&self) -> &PgPool {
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

    for _ in 0..60 {
        if let Ok(pool) = PgPoolOptions::new().max_connections(4).connect(&url).await {
            return TestDb {
                pool,
                port,
                _container: container,
                _docker: docker,
            };
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    panic!("postgres container did not become ready");
}

async fn fresh_db() -> TestDb {
    let db = start_postgres().await;
    run_migrations(db.pool()).await.expect("run migrations");
    db
}

async fn build_site(db: &TestDb, root: &std::path::Path, security: SecuritySettings) -> Pkgly {
    Pkgly::new(
        Mode::Debug,
        SiteSetting::default(),
        security,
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

fn sample_user(system_manager: bool) -> NewUserRequest {
    let suffix = if system_manager { "manager" } else { "regular" };
    NewUserRequest {
        name: "Test User".into(),
        username: Username::new(format!("test_{suffix}")).expect("username"),
        email: Some(Email::new(format!("{suffix}@example.com")).expect("email")),
        password: None,
        permissions: None,
    }
}

async fn insert_user(pool: &PgPool, system_manager: bool) -> i32 {
    let user = sample_user(system_manager)
        .insert(pool)
        .await
        .expect("insert user");
    sqlx::query("UPDATE users SET system_manager = $1 WHERE id = $2")
        .bind(system_manager)
        .bind(user.id)
        .execute(pool)
        .await
        .expect("update user permissions");
    user.id
}

fn sample_session(user_id: i32) -> Session {
    let fixed_time =
        chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00+00:00").expect("time");
    Session {
        user_id,
        session_id: format!("session-{user_id}"),
        user_agent: "test".into(),
        ip_address: "127.0.0.1".into(),
        expires: fixed_time,
        created: fixed_time,
    }
}

fn request_with_auth(method: Method, uri: &str, user_id: i32, body: Body) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(body)
        .expect("request");
    request
        .extensions_mut()
        .insert(AuthenticationRaw::Session(sample_session(user_id)));
    request
}

async fn body_json(response: Response) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json body")
}

fn custom_password_rules() -> PasswordRules {
    PasswordRules {
        min_length: 12,
        require_uppercase: true,
        require_lowercase: false,
        require_number: true,
        require_symbol: false,
    }
}

#[test]
fn merge_google_settings_keeps_existing_secret_when_omitted() {
    let current = OAuth2GoogleConfig {
        client_id: "google-client".into(),
        client_secret: "super-secret".into(),
        scopes: vec!["openid".into(), "email".into()],
        redirect_path: None,
        split_scalar_claims_on_comma: false,
    };
    let request = Some(OAuth2ProviderSettingsRequest {
        client_id: "google-client".into(),
        client_secret: None,
        scopes: vec!["openid".into(), "email".into()],
        redirect_path: None,
        split_scalar_claims_on_comma: false,
    });

    let merged = merge_google_settings(Some(&current), request).expect("merge success");
    let new_config = merged.expect("google config");

    assert_eq!(new_config.client_id, "google-client");
    assert_eq!(new_config.client_secret, "super-secret");
    assert_eq!(
        new_config.scopes,
        vec!["openid".to_string(), "email".to_string()]
    );
}

#[test]
fn merge_google_settings_requires_secret_initially() {
    let request = Some(OAuth2ProviderSettingsRequest {
        client_id: "google-client".into(),
        client_secret: None,
        scopes: vec!["openid".into()],
        redirect_path: None,
        split_scalar_claims_on_comma: false,
    });

    let merged = merge_google_settings(None, request);

    assert!(merged.is_err());
}

#[test]
fn merge_oauth2_settings_sanitizes_paths_and_mappings() {
    let current = OAuth2Settings {
        enabled: false,
        login_path: "/api/user/oauth2/login".into(),
        callback_path: "/api/user/oauth2/callback".into(),
        redirect_base_url: None,
        auto_create_users: false,
        google: Some(OAuth2GoogleConfig {
            client_id: "google-client".into(),
            client_secret: "secret".into(),
            scopes: vec!["openid".into()],
            redirect_path: None,
            split_scalar_claims_on_comma: false,
        }),
        microsoft: None,
        jumpcloud: None,
        generic_providers: Default::default(),
        casbin: None,
        group_role_mappings: vec![],
    };

    let request = OAuth2SettingsRequest {
        enabled: true,
        login_path: "oauth/login".into(),
        callback_path: "/oauth/callback".into(),
        redirect_base_url: Some("  ".into()),
        auto_create_users: true,
        google: Some(OAuth2ProviderSettingsRequest {
            client_id: "google-client".into(),
            client_secret: None,
            scopes: vec!["OpenID".into(), "email".into(), "".into()],
            redirect_path: Some("callback".into()),
            split_scalar_claims_on_comma: false,
        }),
        microsoft: None,
        jumpcloud: None,
        generic_providers: Default::default(),
        casbin: None,
        group_role_mappings: vec![
            OAuth2GroupRoleMapping {
                provider: OAuth2ProviderKind::Google,
                group: "engineering".into(),
                roles: vec!["admin".into(), "admin".into(), " ".into()],
            },
            OAuth2GroupRoleMapping {
                provider: OAuth2ProviderKind::Google,
                group: "   ".into(),
                roles: vec!["ignored".into()],
            },
        ],
    };

    let merged =
        merge_oauth2_settings(Some(&current), request).expect("settings should merge safely");

    assert_eq!(merged.login_path, "/oauth/login");
    assert_eq!(merged.callback_path, "/oauth/callback");
    assert!(merged.redirect_base_url.is_none());
    assert!(merged.google.is_some());
    assert_eq!(merged.group_role_mappings.len(), 1);
    let mapping = &merged.group_role_mappings[0];
    assert_eq!(mapping.group, "engineering");
    assert_eq!(mapping.roles, vec!["admin"]);
    assert_eq!(
        merged
            .google
            .as_ref()
            .and_then(|cfg| cfg.redirect_path.clone())
            .as_deref(),
        Some("callback")
    );
    assert_eq!(
        merged.google.as_ref().map(|cfg| cfg.scopes.clone()),
        Some(vec!["OpenID".into(), "email".into()])
    );
}

fn jumpcloud_request(secret: Option<&str>) -> OAuth2JumpCloudSettingsRequest {
    OAuth2JumpCloudSettingsRequest {
        client_id: " jc-client ".into(),
        client_secret: secret.map(str::to_string),
        scopes: vec![],
        redirect_path: Some(" ".into()),
        split_scalar_claims_on_comma: false,
        token_endpoint_auth_method: None,
    }
}

#[test]
fn merge_jumpcloud_settings_applies_defaults_and_requires_a_secret_initially() {
    assert!(merge_jumpcloud_settings(None, None).unwrap().is_none());
    assert!(merge_jumpcloud_settings(None, Some(jumpcloud_request(None))).is_err());
    assert!(merge_jumpcloud_settings(None, Some(jumpcloud_request(Some("  ")))).is_err());

    let merged = merge_jumpcloud_settings(None, Some(jumpcloud_request(Some(" s3cret "))))
        .unwrap()
        .unwrap();
    assert_eq!(merged.client_id, "jc-client");
    assert_eq!(merged.client_secret, "s3cret");
    assert_eq!(merged.scopes, vec!["openid", "profile", "email"]);
    assert_eq!(merged.redirect_path, None);
    assert_eq!(merged.token_endpoint_auth_method, "client_secret_basic");
}

#[test]
fn merge_jumpcloud_settings_keeps_the_saved_secret_and_honors_the_auth_method() {
    let current = OAuth2JumpCloudConfig {
        client_id: "jc-client".into(),
        client_secret: "saved".into(),
        ..Default::default()
    };
    let mut request = jumpcloud_request(None);
    request.split_scalar_claims_on_comma = true;
    request.token_endpoint_auth_method = Some("client_secret_post".into());
    let merged = merge_jumpcloud_settings(Some(&current), Some(request))
        .unwrap()
        .unwrap();
    assert_eq!(merged.client_secret, "saved");
    assert!(merged.split_scalar_claims_on_comma);
    assert_eq!(merged.token_endpoint_auth_method, "client_secret_post");
}

fn settings_request_with(
    jumpcloud: Option<OAuth2JumpCloudSettingsRequest>,
    generic_id: Option<&str>,
) -> OAuth2SettingsRequest {
    serde_json::from_value(json!({
        "enabled": true,
        "login_path": "/api/user/oauth2/login",
        "callback_path": "/api/user/oauth2/callback",
        "auto_create_users": false,
        "generic_providers": generic_id.map(|id| vec![json!({
            "id": id, "display_name": "Other", "enabled": false
        })]),
        "group_role_mappings": [
            {"provider": "jumpcloud", "group": "pkgly-users", "roles": ["viewer"]}
        ],
        "jumpcloud": jumpcloud.map(|jc| json!({
            "client_id": jc.client_id, "client_secret": jc.client_secret
        })),
    }))
    .unwrap()
}

#[test]
fn merge_oauth2_settings_accepts_builtin_jumpcloud_and_its_role_mappings() {
    let request = settings_request_with(Some(jumpcloud_request(Some("secret"))), None);
    let merged = merge_oauth2_settings(None, request).unwrap();
    assert_eq!(merged.jumpcloud.as_ref().unwrap().client_id, "jc-client");
    assert_eq!(merged.group_role_mappings.len(), 1);
    let response = serde_json::to_value(build_oauth2_response(&merged)).unwrap();
    assert_eq!(response["jumpcloud"]["client_id"], "jc-client");
    assert_eq!(response["jumpcloud"]["client_secret_configured"], true);
    assert_eq!(
        response["jumpcloud"]["token_endpoint_auth_method"],
        "client_secret_basic"
    );
    assert!(response["jumpcloud"].get("client_secret").is_none());
}

#[test]
fn merge_oauth2_settings_rejects_builtin_jumpcloud_next_to_a_custom_jumpcloud() {
    let request = settings_request_with(Some(jumpcloud_request(Some("secret"))), Some("jumpcloud"));
    assert!(merge_oauth2_settings(None, request).is_err());
}

#[test]
fn merge_oauth2_settings_keeps_a_custom_jumpcloud_provider_working() {
    let request = settings_request_with(None, Some("jumpcloud"));
    let merged = merge_oauth2_settings(None, request).unwrap();
    assert!(merged.jumpcloud.is_none());
    assert_eq!(merged.generic_providers[0].id, "jumpcloud");
    let response = serde_json::to_value(build_oauth2_response(&merged)).unwrap();
    assert!(response.get("jumpcloud").is_none());
}

#[test]
fn sanitize_sso_settings_trims_and_validates_providers() {
    let settings = SsoSettings {
        enabled: true,
        login_path: "sso/login".into(),
        login_button_text: "   ".into(),
        provider_login_url: Some(" https://login.example.com ".into()),
        provider_redirect_param: Some(" redirect ".into()),
        auto_create_users: true,
        providers: vec![OidcProviderConfig {
            name: " cloudflare ".into(),
            issuer: " https://issuer.example.com/ ".into(),
            audience: " pkgly ".into(),
            jwks_url: Some(" https://issuer.example.com/certs ".into()),
            token_source: TokenSource::Header {
                name: " Cf-Access-Jwt-Assertion ".into(),
                prefix: Some("Bearer ".into()),
            },
            subject_claim: Some(" preferred_username ".into()),
            email_claim: None,
            display_name_claim: Some(" name ".into()),
            role_claims: vec![" roles ".into()],
        }],
        role_claims: vec![" roles ".into(), "".into()],
    };

    let sanitized = sanitize_sso_settings(settings).expect("valid config");
    assert_eq!(sanitized.login_path, "/sso/login");
    assert_eq!(sanitized.login_button_text, "Sign in with SSO");
    assert_eq!(
        sanitized.provider_login_url.as_deref(),
        Some("https://login.example.com")
    );
    assert_eq!(
        sanitized.provider_redirect_param.as_deref(),
        Some("redirect")
    );
    assert_eq!(sanitized.providers.len(), 1);
    let provider = &sanitized.providers[0];
    assert_eq!(provider.name, "cloudflare");
    assert_eq!(provider.issuer, "https://issuer.example.com");
    assert_eq!(provider.audience, "pkgly");
    assert_eq!(
        provider.jwks_url.as_deref(),
        Some("https://issuer.example.com/certs")
    );
    assert_eq!(sanitized.role_claims, vec!["roles"]);
}

#[test]
fn sanitize_sso_settings_rejects_invalid_provider() {
    let settings = SsoSettings {
        enabled: true,
        login_path: "/api/user/sso/login".into(),
        login_button_text: "SSO".into(),
        provider_login_url: None,
        provider_redirect_param: None,
        auto_create_users: false,
        providers: vec![OidcProviderConfig {
            name: "".into(),
            issuer: "".into(),
            audience: "".into(),
            jwks_url: None,
            token_source: TokenSource::Cookie { name: "".into() },
            subject_claim: None,
            email_claim: None,
            display_name_claim: None,
            role_claims: vec![],
        }],
        role_claims: vec![],
    };

    let result = sanitize_sso_settings(settings);
    assert!(result.is_err());
}

#[tokio::test]
async fn get_password_rules_requires_system_manager() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let user_id = insert_user(db.pool(), false).await;

    let response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::GET,
            "/security/password-rules",
            user_id,
            Body::empty(),
        ))
        .await
        .expect("route");

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    site.close().await;
}

#[tokio::test]
async fn get_password_rules_returns_configured_rules() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let rules = custom_password_rules();
    let security = SecuritySettings {
        password_rules: Some(rules),
        ..Default::default()
    };
    let site = build_site(&db, root.path(), security).await;
    let user_id = insert_user(db.pool(), true).await;

    let response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::GET,
            "/security/password-rules",
            user_id,
            Body::empty(),
        ))
        .await
        .expect("route");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        json!({
            "min_length": 12,
            "require_uppercase": true,
            "require_lowercase": false,
            "require_number": true,
            "require_symbol": false
        })
    );
    site.close().await;
}

#[tokio::test]
async fn update_password_rules_persists_and_reflects_in_info() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let rules = custom_password_rules();
    let user_id = insert_user(db.pool(), true).await;
    let body = Body::from(serde_json::to_vec(&Some(rules)).expect("request body"));

    let response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::PUT,
            "/security/password-rules",
            user_id,
            body,
        ))
        .await
        .expect("route");

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let stored: Value = sqlx::query_scalar("SELECT value FROM application_settings WHERE key = $1")
        .bind("security.password_rules")
        .fetch_one(db.pool())
        .await
        .expect("stored password rules");
    assert_eq!(
        stored,
        json!({
            "min_length": 12,
            "require_uppercase": true,
            "require_lowercase": false,
            "require_number": true,
            "require_symbol": false
        })
    );

    let info_response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/info")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(info_response.status(), StatusCode::OK);
    let instance = body_json(info_response).await;
    assert_eq!(
        instance["password_rules"],
        json!({
            "min_length": 12,
            "require_uppercase": true,
            "require_lowercase": false,
            "require_number": true,
            "require_symbol": false
        })
    );
    site.close().await;
}

#[tokio::test]
async fn update_password_rules_rejects_empty_ruleset() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let empty_rules = PasswordRules {
        min_length: 0,
        require_uppercase: false,
        require_lowercase: false,
        require_number: false,
        require_symbol: false,
    };
    let user_id = insert_user(db.pool(), true).await;
    let body = Body::from(serde_json::to_vec(&Some(empty_rules)).expect("request body"));

    let response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::PUT,
            "/security/password-rules",
            user_id,
            body,
        ))
        .await
        .expect("route");

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let stored: Option<Value> =
        sqlx::query_scalar("SELECT value FROM application_settings WHERE key = $1")
            .bind("security.password_rules")
            .fetch_optional(db.pool())
            .await
            .expect("stored password rules query");
    assert!(stored.is_none());
    site.close().await;
}

#[tokio::test]
async fn update_password_rules_allows_null_to_disable() {
    let _guard = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let user_id = insert_user(db.pool(), true).await;
    let body =
        Body::from(serde_json::to_vec(&Option::<PasswordRules>::None).expect("request body"));

    let response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::PUT,
            "/security/password-rules",
            user_id,
            body,
        ))
        .await
        .expect("route");

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let stored: Value = sqlx::query_scalar("SELECT value FROM application_settings WHERE key = $1")
        .bind("security.password_rules")
        .fetch_one(db.pool())
        .await
        .expect("stored password rules");
    assert_eq!(stored, Value::Null);

    let get_response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(request_with_auth(
            Method::GET,
            "/security/password-rules",
            user_id,
            Body::empty(),
        ))
        .await
        .expect("route");
    assert_eq!(get_response.status(), StatusCode::OK);
    assert_eq!(body_json(get_response).await, Value::Null);

    let info_response = crate::app::api::api_routes()
        .with_state(site.clone())
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/info")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(info_response.status(), StatusCode::OK);
    assert_eq!(
        body_json(info_response).await["password_rules"],
        Value::Null
    );

    let reloaded_root = tempfile::tempdir().expect("tempdir");
    let reloaded_site = build_site(&db, reloaded_root.path(), SecuritySettings::default()).await;
    let reloaded_response = crate::app::api::api_routes()
        .with_state(reloaded_site.clone())
        .oneshot(request_with_auth(
            Method::GET,
            "/security/password-rules",
            user_id,
            Body::empty(),
        ))
        .await
        .expect("route");
    assert_eq!(reloaded_response.status(), StatusCode::OK);
    assert_eq!(body_json(reloaded_response).await, Value::Null);

    site.close().await;
    reloaded_site.close().await;
}

#[test]
fn password_rules_enforces_min_length() {
    let rules = PasswordRules {
        min_length: 8,
        require_uppercase: false,
        require_lowercase: false,
        require_number: false,
        require_symbol: false,
    };

    assert!(rules.validate("12345678"));
    assert!(!rules.validate("1234567"));
    assert!(!rules.validate(""));
}

#[test]
fn password_rules_enforces_uppercase() {
    let rules = PasswordRules {
        min_length: 1,
        require_uppercase: true,
        require_lowercase: false,
        require_number: false,
        require_symbol: false,
    };

    assert!(rules.validate("Abc"));
    assert!(!rules.validate("abc"));
}

#[test]
fn password_rules_enforces_lowercase() {
    let rules = PasswordRules {
        min_length: 1,
        require_uppercase: false,
        require_lowercase: true,
        require_number: false,
        require_symbol: false,
    };

    assert!(rules.validate("aBC"));
    assert!(!rules.validate("ABC"));
}

#[test]
fn password_rules_enforces_number() {
    let rules = PasswordRules {
        min_length: 1,
        require_uppercase: false,
        require_lowercase: false,
        require_number: true,
        require_symbol: false,
    };

    assert!(rules.validate("a1"));
    assert!(!rules.validate("ab"));
}

#[test]
fn password_rules_enforces_symbol() {
    let rules = PasswordRules {
        min_length: 1,
        require_uppercase: false,
        require_lowercase: false,
        require_number: false,
        require_symbol: true,
    };

    assert!(rules.validate("a!"));
    assert!(!rules.validate("ab"));
}

#[test]
fn password_rules_enforces_all_flags() {
    let rules = PasswordRules {
        min_length: 4,
        require_uppercase: true,
        require_lowercase: true,
        require_number: true,
        require_symbol: true,
    };

    assert!(rules.validate("Ab1!"));
    assert!(rules.validate("Longer1!"));
    assert!(!rules.validate("short"));
    assert!(!rules.validate("NoNumbers!"));
}

#[test]
fn password_rules_accepts_any_when_no_constraints() {
    let rules = PasswordRules {
        min_length: 0,
        require_uppercase: false,
        require_lowercase: false,
        require_number: false,
        require_symbol: false,
    };

    assert!(rules.validate(""));
    assert!(rules.validate("anything"));
}

#[test]
fn generic_oidc_admin_preserves_masks_and_removes_secrets() {
    let current: OAuth2Settings = serde_json::from_value(json!({"generic_providers":[{
        "id":"company", "display_name":"Company", "issuer":"https://id.example", "client_id":"pkgly", "client_secret":"secret",
        "endpoints":{"authorization_url":"https://id.example/auth","token_url":"https://id.example/token","jwks_url":"https://keys.example/jwks"}
    }]})).unwrap();
    let base = json!({"enabled":false,"login_path":"/api/user/oauth2/login","callback_path":"/api/user/oauth2/callback","auto_create_users":false});
    let omitted: OAuth2SettingsRequest = serde_json::from_value(base.clone()).unwrap();
    let retained = merge_oauth2_settings(Some(&current), omitted).unwrap();
    assert_eq!(retained.generic_providers[0].client_secret, "secret");
    let response = serde_json::to_value(build_oauth2_response(&retained)).unwrap();
    assert_eq!(
        response["generic_providers"][0]["client_secret_configured"],
        true
    );
    assert!(response.get("providers").is_none());
    assert!(
        response["generic_providers"][0]
            .get("client_secret")
            .is_none()
    );
    let mut update = base.clone();
    let mut provider = serde_json::to_value(&current.generic_providers[0]).unwrap();
    provider.as_object_mut().unwrap().remove("client_secret");
    update["generic_providers"] = json!([provider.clone()]);
    let merged = merge_oauth2_settings(
        Some(&current),
        serde_json::from_value(update.clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(merged.generic_providers[0].client_secret, "secret");
    update["generic_providers"][0]["client_secret"] = serde_json::Value::Null;
    assert_eq!(
        merge_oauth2_settings(
            Some(&current),
            serde_json::from_value(update.clone()).unwrap()
        )
        .unwrap()
        .generic_providers[0]
            .client_secret,
        "secret"
    );
    update["generic_providers"][0]["client_secret"] = json!("replacement");
    assert_eq!(
        merge_oauth2_settings(
            Some(&current),
            serde_json::from_value(update.clone()).unwrap()
        )
        .unwrap()
        .generic_providers[0]
            .client_secret,
        "replacement"
    );
    update["generic_providers"][0]["client_secret"] = json!("");
    assert!(
        merge_oauth2_settings(
            Some(&current),
            serde_json::from_value(update.clone()).unwrap()
        )
        .is_err()
    );
    update["generic_providers"][0]["client_secret"] = serde_json::Value::Null;
    update["generic_providers"][0]["id"] = "new-id".into();
    assert!(
        merge_oauth2_settings(
            Some(&current),
            serde_json::from_value(update.clone()).unwrap()
        )
        .is_err()
    );
    update["generic_providers"] = json!([]);
    assert!(
        merge_oauth2_settings(Some(&current), serde_json::from_value(update).unwrap())
            .unwrap()
            .generic_providers
            .is_empty()
    );
}

#[test]
fn generic_oidc_requires_explicit_secret_for_credential_binding_changes() {
    let provider = json!({
        "id": "company", "display_name": "Company", "issuer": "https://id.example",
        "client_id": "pkgly", "client_secret": "stored",
        "endpoints": {
            "authorization_url": "https://id.example/auth",
            "token_url": "https://id.example/token",
            "jwks_url": "https://id.example/keys"
        }
    });
    let current: OAuth2Settings = serde_json::from_value(json!({
        "generic_providers": [provider.clone()]
    }))
    .unwrap();
    for (field, value) in [
        ("/issuer", "https://issuer.example"),
        ("/client_id", "new-client"),
        ("/endpoints/token_url", "https://id.example/token-v2"),
        ("/endpoints/token_url", "https://tokens.example/token"),
    ] {
        for enabled in [true, false] {
            let mut changed = provider.clone();
            *changed.pointer_mut(field).unwrap() = json!(value);
            changed["enabled"] = json!(enabled);
            changed.as_object_mut().unwrap().remove("client_secret");

            let merge = |request: Value| {
                let request = serde_json::from_value(json!([request])).unwrap();
                merge_generic_settings(Some(&current), Some(request))
            };
            let error = merge(changed.clone()).unwrap_err();
            assert!(error.contains("Re-enter"), "{field}: {error}");
            changed["client_secret"] = Value::Null;
            assert!(merge(changed.clone()).is_err(), "{field}");
            changed["client_secret"] = json!("stored");
            assert_eq!(merge(changed).unwrap()[0].client_secret, "stored");
        }
    }

    let mut changed = provider;
    changed["endpoints"]["authorization_url"] = json!("https://id.example/new-auth");
    changed["endpoints"]["jwks_url"] = json!("https://id.example/new-keys");
    changed["client_secret"] = Value::Null;
    let request = serde_json::from_value(json!([changed])).unwrap();
    let merged = merge_generic_settings(Some(&current), Some(request)).unwrap();
    assert_eq!(merged[0].client_secret, "stored");
}

#[test]
fn generic_oidc_admin_preserves_trusted_audiences_exactly() {
    let current: OAuth2Settings = serde_json::from_value(json!({"generic_providers":[{
        "id":"company", "display_name":"Company", "issuer":"https://id.example", "client_id":"pkgly",
        "client_secret":"secret", "trusted_audiences":["project-id"],
        "endpoints":{"authorization_url":"https://id.example/auth","token_url":"https://id.example/token","jwks_url":"https://keys.example/jwks"}
    }]})).unwrap();
    let base = json!({"enabled":true,"login_path":"/api/user/oauth2/login","callback_path":"/api/user/oauth2/callback","auto_create_users":false});
    let mut provider = serde_json::to_value(&current.generic_providers[0]).unwrap();
    provider.as_object_mut().unwrap().remove("client_secret");
    let merge = |provider: Value| {
        let mut payload = base.clone();
        payload["generic_providers"] = json!([provider]);
        merge_oauth2_settings(Some(&current), serde_json::from_value(payload).unwrap()).unwrap()
    };

    // An omitted or explicitly empty list clears the saved entries.
    let mut omitted = provider.clone();
    omitted.as_object_mut().unwrap().remove("trusted_audiences");
    let mut empty = provider.clone();
    empty["trusted_audiences"] = json!([]);
    for cleared in [omitted, empty] {
        let merged = merge(cleared);
        assert!(merged.generic_providers[0].trusted_audiences.is_empty());
        let stored = serde_json::to_value(&merged.generic_providers[0]).unwrap();
        assert!(stored.get("trusted_audiences").is_none());
        let response = serde_json::to_value(build_oauth2_response(&merged)).unwrap();
        assert_eq!(
            response["generic_providers"][0]["trusted_audiences"],
            json!([])
        );
    }

    // Entries reach storage byte for byte, including spaces and commas.
    let exact = json!(["https://sso.example.com/a,b", " project-id "]);
    let mut preserved = provider.clone();
    preserved["trusted_audiences"] = exact.clone();
    let merged = merge(preserved);
    assert_eq!(
        merged.generic_providers[0].trusted_audiences,
        vec!["https://sso.example.com/a,b", " project-id "]
    );
    let stored = serde_json::to_value(&merged.generic_providers[0]).unwrap();
    assert_eq!(stored["trusted_audiences"], exact);
    let response = serde_json::to_value(build_oauth2_response(&merged)).unwrap();
    assert_eq!(response["generic_providers"][0]["trusted_audiences"], exact);

    // Blank entries are rejected instead of silently trimmed or dropped.
    for blank in [json!([""]), json!(["  "]), json!(["project-id", ""])] {
        let mut invalid = provider.clone();
        invalid["trusted_audiences"] = blank.clone();
        let mut payload = base.clone();
        payload["generic_providers"] = json!([invalid]);
        let error = merge_oauth2_settings(Some(&current), serde_json::from_value(payload).unwrap())
            .unwrap_err();
        assert!(error.contains("blank"), "{blank}: {error}");
    }

    // Retaining the saved secret keeps the allowlist intact.
    let mut retained = provider;
    retained["trusted_audiences"] = json!(["project-id", "application-id"]);
    let merged = merge(retained);
    assert_eq!(merged.generic_providers[0].client_secret, "secret");
    assert_eq!(
        merged.generic_providers[0].trusted_audiences,
        vec!["project-id", "application-id"]
    );
}

#[tokio::test]
async fn oauth2_admin_persists_trusted_audiences_across_restarts() {
    let _lock = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let manager_id = insert_user(db.pool(), true).await;

    let payload = |trusted: Value, secret: Value| {
        json!({
            "enabled": false,
            "login_path": "/api/user/oauth2/login",
            "callback_path": "/api/user/oauth2/callback",
            "auto_create_users": false,
            "generic_providers": [{
                "id": "zitadel",
                "display_name": "Zitadel",
                "enabled": false,
                "issuer": "https://zitadel.example",
                "client_id": "pkgly-client",
                "client_secret": secret,
                "scopes": ["openid"],
                "trusted_audiences": trusted,
                "endpoints": {
                    "authorization_url": "https://zitadel.example/oauth/v2/authorize",
                    "token_url": "https://zitadel.example/oauth/v2/token",
                    "jwks_url": "https://zitadel.example/oauth/v2/keys"
                }
            }]
        })
    };
    let put = |payload: Value| {
        request_with_auth(
            Method::PUT,
            "/oauth2",
            manager_id,
            Body::from(payload.to_string()),
        )
    };

    let router = security_routes().with_state(site.clone());
    let saved = router
        .clone()
        .oneshot(put(payload(
            json!(["https://sso.example.com/a,b", "project-id"]),
            json!("zitadel-secret"),
        )))
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::NO_CONTENT);
    drop(router);
    site.close().await;

    // A restarted server serves the saved allowlist.
    let restarted = build_site(&db, root.path(), SecuritySettings::default()).await;
    let router = security_routes().with_state(restarted.clone());
    let get = || request_with_auth(Method::GET, "/oauth2", manager_id, Body::empty());
    let settings = body_json(router.clone().oneshot(get()).await.unwrap()).await;
    assert_eq!(
        settings["generic_providers"][0]["trusted_audiences"],
        json!(["https://sso.example.com/a,b", "project-id"])
    );
    assert_eq!(
        settings["generic_providers"][0]["client_secret_configured"],
        true
    );

    // A blank secret field keeps the saved secret and allowlist.
    let retained = router
        .clone()
        .oneshot(put(payload(
            json!(["https://sso.example.com/a,b", "project-id"]),
            Value::Null,
        )))
        .await
        .unwrap();
    assert_eq!(retained.status(), StatusCode::NO_CONTENT);
    let settings = body_json(router.clone().oneshot(get()).await.unwrap()).await;
    assert_eq!(
        settings["generic_providers"][0]["client_secret_configured"],
        true
    );
    assert_eq!(
        settings["generic_providers"][0]["trusted_audiences"],
        json!(["https://sso.example.com/a,b", "project-id"])
    );

    // An explicit empty list clears the allowlist.
    let cleared = router
        .clone()
        .oneshot(put(payload(json!([]), Value::Null)))
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::NO_CONTENT);
    let settings = body_json(router.oneshot(get()).await.unwrap()).await;
    assert_eq!(
        settings["generic_providers"][0]["trusted_audiences"],
        json!([])
    );
    let stored =
        serde_json::to_value(&restarted.oauth2_settings_raw().unwrap().generic_providers[0])
            .unwrap();
    assert!(stored.get("trusted_audiences").is_none());
    restarted.close().await;
}

#[test]
fn generic_oidc_admin_rejects_dangling_role_mappings() {
    let current: OAuth2Settings = serde_json::from_value(json!({
        "generic_providers":[{"id":"company", "enabled":false}]
    }))
    .unwrap();
    let mut payload = json!({"enabled":false, "generic_providers":[], "login_path":"/api/user/oauth2/login", "callback_path":"/api/user/oauth2/callback", "auto_create_users":false, "group_role_mappings":[
        {"provider":"company", "group":"staff", "roles":["read"]}
    ]});
    assert!(
        merge_oauth2_settings(
            Some(&current),
            serde_json::from_value(payload.clone()).unwrap()
        )
        .is_err()
    );
    payload["group_role_mappings"] = json!([]);
    assert!(
        merge_oauth2_settings(Some(&current), serde_json::from_value(payload).unwrap()).is_ok()
    );
}

#[tokio::test]
async fn oidc_discovery_prefill_requires_an_admin_session_and_does_not_save() {
    let _lock = DB_TEST_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = build_site(&db, root.path(), SecuritySettings::default()).await;
    let manager_id = insert_user(db.pool(), true).await;
    let admin_id = insert_user(db.pool(), false).await;
    sqlx::query("UPDATE users SET admin = true WHERE id = $1")
        .bind(admin_id)
        .execute(db.pool())
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let metadata = json!({
        "issuer": issuer,
        "authorization_endpoint": "https://issuer.example/authorize",
        "token_endpoint": "https://token.example/token",
        "jwks_uri": "https://keys.example/jwks",
        "response_types_supported": ["code"],
        "id_token_signing_alg_values_supported": ["RS256"]
    });
    let metadata_router = axum::Router::new().route(
        "/.well-known/openid-configuration",
        axum::routing::get(move || async move { Json(metadata) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, metadata_router).await.unwrap() });
    let router = security_routes().with_state(site.clone());
    let request = |user_id| {
        request_with_auth(
            Method::POST,
            "/oauth2/discover",
            user_id,
            Body::from(
                json!({"issuer": issuer, "token_endpoint_auth_method": "client_secret_basic"})
                    .to_string(),
            ),
        )
    };

    let denied = router.clone().oneshot(request(manager_id)).await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let discovered = router.oneshot(request(admin_id)).await.unwrap();
    assert_eq!(discovered.status(), StatusCode::OK);
    assert_eq!(
        body_json(discovered).await,
        json!({
            "authorization_url": "https://issuer.example/authorize",
            "token_url": "https://token.example/token",
            "jwks_url": "https://keys.example/jwks"
        })
    );
    assert!(site.oauth2_settings_raw().is_none());
    server.abort();
}

#[test]
fn generic_provider_response_preserves_configuration_and_masks_secret() {
    for secret in ["", "private-client-secret"] {
        let provider = OAuth2GenericConfig {
            id: "partner".into(),
            display_name: "Partner login".into(),
            enabled: false,
            issuer: "https://id.example/tenant".into(),
            client_id: "pkgly".into(),
            trusted_audiences: vec!["project-id".into(), "application-id".into()],
            client_secret: secret.into(),
            scopes: vec!["openid".into(), "groups".into()],
            redirect_path: Some("/api/user/oauth2/callback".into()),
            split_scalar_claims_on_comma: false,
            endpoints: Some(OAuth2GenericEndpoints {
                authorization_url: "https://id.example/authorize".into(),
                token_url: "https://id.example/token".into(),
                jwks_url: "https://id.example/keys".into(),
            }),
            token_endpoint_auth_method: "client_secret_post".into(),
            ..Default::default()
        };
        let response = serde_json::to_value(build_generic_provider_response(&provider)).unwrap();
        let mut expected = serde_json::to_value(&provider).unwrap();
        expected.as_object_mut().unwrap().remove("client_secret");
        expected["client_secret_configured"] = json!(!secret.is_empty());
        assert_eq!(response, expected);
        assert!(response.get("client_secret").is_none());
    }
}

#[test]
fn scalar_claim_opt_in_survives_generic_settings_round_trip() {
    let mut provider = json!({"id":"company","enabled":false,"client_id":"pkgly"});
    let legacy: OAuth2GenericConfig = serde_json::from_value(provider.clone()).unwrap();
    assert!(!legacy.split_scalar_claims_on_comma);
    provider["split_scalar_claims_on_comma"] = json!(true);
    let request = serde_json::from_value(json!([provider])).unwrap();
    let merged = merge_generic_settings(None, Some(request)).unwrap();
    let stored = serde_json::to_value(&merged[0]).unwrap();
    let restored = serde_json::from_value(stored).unwrap();
    assert!(build_generic_provider_response(&restored).split_scalar_claims_on_comma);
}
