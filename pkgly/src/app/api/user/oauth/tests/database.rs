use super::*;
use crate::app::config::{Mode, OAuth2CasbinConfig, OAuth2Settings, SecuritySettings, SiteSetting};
use nr_core::{
    database::{
        DatabaseConfig,
        entities::user::{NewUserRequest, UserSafeData, UserType},
    },
    user::{Email, Username},
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use testcontainers::{Container, clients::Cli, images::generic::GenericImage};

async fn test_site(port: u16, root: &std::path::Path) -> Pkgly {
    Pkgly::new(
        Mode::Debug,
        SiteSetting::default(),
        SecuritySettings::default(),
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
            port: Some(port),
        },
        Some(root.join("storages")),
    )
    .await
    .unwrap()
}

pub(super) async fn user(site: &Pkgly, username: &str, email: &str) -> i32 {
    NewUserRequest {
        name: username.into(),
        username: Username::new(username.into()).unwrap(),
        email: Some(Email::new(email.into()).unwrap()),
        password: None,
        permissions: None,
    }
    .insert(&site.database)
    .await
    .unwrap()
    .id
}

async fn start_postgres(docker: &Cli) -> (Container<'_, GenericImage>, u16) {
    let container = docker.run(
        GenericImage::new("postgres", "18-alpine")
            .with_env_var("POSTGRES_PASSWORD", "password")
            .with_env_var("POSTGRES_USER", "postgres")
            .with_env_var("POSTGRES_DB", "postgres"),
    );
    let port = container.get_host_port_ipv4(5432);
    let url = format!("postgres://postgres:password@127.0.0.1:{port}/postgres");
    for attempt in 0..60 {
        if PgPoolOptions::new().connect(&url).await.is_ok() {
            break;
        }
        assert!(attempt < 59, "postgres failed to start");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    (container, port)
}

pub(super) struct OAuthTestDb<'a> {
    pub(super) site: Pkgly,
    port: u16,
    _root: tempfile::TempDir,
    _container: Container<'a, GenericImage>,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl<'a> OAuthTestDb<'a> {
    pub(super) async fn start(docker: &'a Cli) -> Self {
        let lock = crate::test_support::DB_TEST_LOCK.lock().await;
        let (container, port) = start_postgres(docker).await;
        let root = tempfile::tempdir().unwrap();
        Self {
            site: test_site(port, root.path()).await,
            port,
            _root: root,
            _container: container,
            _lock: lock,
        }
    }
}

#[tokio::test]
async fn oauth_login_prunes_only_state_older_than_fifteen_minutes() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let settings = serde_json::from_value(json!({
        "enabled": true,
        "redirect_base_url": "https://pkgly.example",
        "google": {"client_id": "fixture", "client_secret": "fixture"}
    }))
    .unwrap();
    site.update_oauth2_settings(Some(settings)).await.unwrap();

    sqlx::query(
        "INSERT INTO oauth2_states (state, provider, pkce_verifier, created_at)
         VALUES ('abandoned', 'google', 'fixture', NOW() - INTERVAL '16 minutes'),
                ('recently-expired', 'google', 'fixture', NOW() - INTERVAL '14 minutes'),
                ('active', 'google', 'fixture', NOW() - INTERVAL '1 minute')",
    )
    .execute(&site.database)
    .await
    .unwrap();

    let response = authorize(
        State(site.clone()),
        Path("google".into()),
        Query(OAuthAuthorizeQuery { redirect: None }),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = url::Url::parse(response.headers()[LOCATION].to_str().unwrap()).unwrap();
    let new_state = location
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1
        .into_owned();
    let mut states = sqlx::query_scalar::<_, String>("SELECT state FROM oauth2_states")
        .fetch_all(&site.database)
        .await
        .unwrap();
    let mut expected = [
        "active".to_owned(),
        "recently-expired".to_owned(),
        new_state,
    ];
    states.sort_unstable();
    expected.sort_unstable();
    assert_eq!(states, expected);
}

type TokenRequest = (
    axum::http::HeaderMap,
    std::collections::HashMap<String, String>,
);

#[derive(Default)]
struct IssuerResponses {
    keys: parking_lot::Mutex<serde_json::Value>,
    token: parking_lot::Mutex<String>,
    requests: parking_lot::Mutex<Vec<TokenRequest>>,
    discovery_requests: AtomicUsize,
    key_requests: AtomicUsize,
}

struct TestIssuer {
    url: String,
    encoding: jsonwebtoken::EncodingKey,
    initial_keys: serde_json::Value,
    responses: Arc<IssuerResponses>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestIssuer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl TestIssuer {
    async fn start() -> Self {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use rsa::{
            RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts,
        };

        let private = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let encoding =
            jsonwebtoken::EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
        let initial_keys = json!({"keys":[{
            "kid":"test-key", "kty":"RSA",
            "n":URL_SAFE_NO_PAD.encode(private.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(private.e().to_bytes_be())
        }]});
        let responses = Arc::new(IssuerResponses::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(discovery_unavailable),
            )
            .route("/arbitrary/keys", axum::routing::get(issuer_keys))
            .route("/arbitrary/token", axum::routing::post(exchange_token))
            .route("/partner/signing-keys", axum::routing::get(issuer_keys))
            .route("/partner/exchange", axum::routing::post(exchange_token))
            .with_state(responses.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            encoding,
            initial_keys,
            responses,
            server,
        }
    }
}

async fn discovery_unavailable(State(responses): State<Arc<IssuerResponses>>) -> StatusCode {
    responses.discovery_requests.fetch_add(1, Ordering::SeqCst);
    StatusCode::SERVICE_UNAVAILABLE
}

async fn issuer_keys(
    State(responses): State<Arc<IssuerResponses>>,
) -> axum::Json<serde_json::Value> {
    responses.key_requests.fetch_add(1, Ordering::SeqCst);
    axum::Json(responses.keys.lock().clone())
}

async fn exchange_token(
    State(responses): State<Arc<IssuerResponses>>,
    headers: axum::http::HeaderMap,
    axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
) -> axum::Json<serde_json::Value> {
    responses.requests.lock().push((headers, form));
    axum::Json(json!({
        "access_token":"test-access", "token_type":"Bearer", "id_token":responses.token.lock().as_str()
    }))
}

impl TestIssuer {
    fn sign_token(
        &self,
        issuer: &str,
        nonce: &str,
        verified: Option<bool>,
        rotate_key: bool,
        groups: &[&str],
    ) {
        self.sign_token_with_audiences(
            issuer,
            nonce,
            verified,
            rotate_key,
            groups,
            json!("pkgly"),
            None,
        );
    }

    fn sign_token_with_audiences(
        &self,
        issuer: &str,
        nonce: &str,
        verified: Option<bool>,
        rotate_key: bool,
        groups: &[&str],
        aud: serde_json::Value,
        azp: Option<&str>,
    ) {
        let now = Utc::now().timestamp();
        let mut claims = json!({
            "iss":issuer, "aud":aud, "sub":"opaque", "iat":now, "exp":now+300,
            "nonce":nonce, "preferred_username":"second", "email":"first@example.com",
            "name":"Standard user", "groups":groups
        });
        if let Some(azp) = azp {
            claims["azp"] = json!(azp);
        }
        if let Some(verified) = verified {
            claims["email_verified"] = json!(verified);
        }
        let kid = if rotate_key {
            "rotated-key"
        } else {
            "test-key"
        };
        let mut keys = self.initial_keys.clone();
        keys["keys"][0]["kid"] = json!(kid);
        *self.responses.keys.lock() = keys;
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(kid.into());
        *self.responses.token.lock() =
            jsonwebtoken::encode(&header, &claims, &self.encoding).unwrap();
    }
}

pub(super) fn generic_settings(issuer: &str) -> OAuth2Settings {
    let mut settings: OAuth2Settings=serde_json::from_value(json!({"enabled":true,"redirect_base_url":"https://pkgly.example","casbin":null,
        "generic_providers":[{"id":"company","display_name":"Company sign-in","issuer":issuer,"client_id":"pkgly","client_secret":"secret",
            "endpoints":{"authorization_url":format!("{issuer}/arbitrary/authorize"),
                "token_url":format!("{issuer}/arbitrary/token"),"jwks_url":format!("{issuer}/arbitrary/keys")}}]})).unwrap();
    let mut partner = settings.generic_providers[0].clone();
    partner.id = "partner-login".into();
    partner.display_name = "Partner account".into();
    partner.issuer = format!("{issuer}/partner");
    partner.endpoints = Some(crate::app::config::OAuth2GenericEndpoints {
        authorization_url: format!("{issuer}/partner/authorize"),
        token_url: format!("{issuer}/partner/exchange"),
        jwks_url: format!("{issuer}/partner/signing-keys"),
    });
    settings.generic_providers.push(partner);
    settings
}

#[tokio::test]
async fn generic_oidc_callback_uses_saved_state_and_resolves_existing_accounts() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    user(site, "second", "second@example.com").await;
    let issuer = TestIssuer::start().await;
    let mut settings = generic_settings(&issuer.url);
    site.update_oauth2_settings(Some(settings.clone()))
        .await
        .unwrap();
    assert_eq!(
        list_providers(State(site.clone())).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        issuer.responses.discovery_requests.load(Ordering::SeqCst),
        0
    );

    for (provider_index, method, verified, expected, restart, rotate_key) in [
        (
            0,
            "client_secret_basic",
            Some(true),
            Some(first),
            true,
            true,
        ),
        (
            0,
            "client_secret_post",
            Some(false),
            Some(first),
            false,
            false,
        ),
        (0, "client_secret_basic", None, Some(first), false, false),
        (0, "client_secret_post", Some(true), None, false, false),
        (
            1,
            "client_secret_post",
            Some(true),
            Some(first),
            true,
            false,
        ),
    ] {
        settings.generic_providers[provider_index].token_endpoint_auth_method = method.into();
        site.update_oauth2_settings(Some(settings.clone()))
            .await
            .unwrap();
        sqlx::query("UPDATE users SET active = $1 WHERE id = $2")
            .bind(expected.is_some())
            .bind(first)
            .execute(&site.database)
            .await
            .unwrap();
        let provider = &settings.generic_providers[provider_index];
        let attempt = CallbackAttempt {
            provider,
            verified,
            expected,
            restart,
            rotate_key,
        };
        check_callback(&db, &issuer, attempt).await;
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&site.database)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

struct CallbackAttempt<'a> {
    provider: &'a crate::app::config::OAuth2GenericConfig,
    verified: Option<bool>,
    expected: Option<i32>,
    restart: bool,
    rotate_key: bool,
}

async fn check_callback(db: &OAuthTestDb<'_>, issuer: &TestIssuer, attempt: CallbackAttempt<'_>) {
    let CallbackAttempt {
        provider,
        verified,
        expected,
        restart,
        rotate_key,
    } = attempt;
    let site = &db.site;
    let provider_id = &provider.id;
    let provider_issuer = &provider.issuer;
    let method = provider.token_endpoint_auth_method.as_str();
    let discovery_before = issuer.responses.discovery_requests.load(Ordering::SeqCst);
    let key_requests_before = issuer.responses.key_requests.load(Ordering::SeqCst);
    let (state, snapshot) = start_login(site, provider_id).await;
    issuer.sign_token(
        provider_issuer,
        snapshot.nonce.as_deref().unwrap(),
        verified,
        rotate_key,
        &[],
    );
    // A new application instance has the database state and an empty memory store.
    let callback_root = tempfile::tempdir().unwrap();
    let callback_site = if restart {
        test_site(db.port, callback_root.path()).await
    } else {
        site.clone()
    };
    let (response, access) = finish_login(callback_site, &state).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        issuer.responses.discovery_requests.load(Ordering::SeqCst),
        discovery_before
    );
    assert_eq!(
        issuer.responses.key_requests.load(Ordering::SeqCst),
        key_requests_before + 1
    );
    assert_login_result(response, access, expected);
    let request = issuer.responses.requests.lock().pop().unwrap();
    assert_token_request(request, method, &snapshot.pkce_verifier);
    assert!(
        load_persisted_oauth_state(site, &state)
            .await
            .unwrap()
            .is_none()
    );
}

pub(super) async fn start_login(site: &Pkgly, provider_id: &str) -> (String, OAuthStateExport) {
    let service = site.oauth2_service().unwrap();
    let auth = service
        .begin_authorization(provider_id.parse().unwrap(), None, Some("/browse".into()))
        .unwrap();
    let snapshot = service.export_state(&auth.state).unwrap();
    persist_oauth_state(site, &auth.state, &snapshot)
        .await
        .unwrap();
    (auth.state, snapshot)
}

pub(super) async fn finish_login(site: Pkgly, state: &str) -> (Response, AccessLogContext) {
    complete_login(site, "code", state).await
}

pub(super) async fn complete_login(
    site: Pkgly,
    code: &str,
    state: &str,
) -> (Response, AccessLogContext) {
    let access = AccessLogContext::default();
    let response = callback(
        State(site),
        Extension(access.clone()),
        ConnectInfo("127.0.0.1:1234".parse().unwrap()),
        None,
        Query(OAuthCallbackQuery {
            code: Some(code.to_owned()),
            state: Some(state.to_owned()),
            error: None,
            error_description: None,
            redirect: None,
        }),
    )
    .await
    .unwrap();
    (response, access)
}

pub(super) fn assert_login_result(
    response: Response,
    access: AccessLogContext,
    expected: Option<i32>,
) {
    if let Some(expected) = expected {
        assert_eq!(response.headers()[LOCATION], "/browse");
        assert!(response.headers().contains_key(SET_COOKIE));
        assert_eq!(access.snapshot().user_id, Some(expected));
    } else {
        assert!(
            response.headers()[LOCATION]
                .to_str()
                .unwrap()
                .contains("inactive")
        );
        assert!(!response.headers().contains_key(SET_COOKIE));
    }
}

fn assert_token_request((headers, form): TokenRequest, method: &str, verifier: &str) {
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(
        form["redirect_uri"],
        "https://pkgly.example/api/user/oauth2/callback"
    );
    assert_eq!(form["code_verifier"], verifier);
    if method == "client_secret_basic" {
        assert!(
            headers[axum::http::header::AUTHORIZATION]
                .to_str()
                .unwrap()
                .starts_with("Basic ")
        );
        assert!(!form.contains_key("client_secret"));
    } else {
        assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
        assert_eq!(form["client_id"], "pkgly");
        assert_eq!(form["client_secret"], "secret");
    }
}

#[tokio::test]
async fn generic_oidc_callback_accepts_zitadel_audiences_only_when_trusted() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    site.update_oauth2_settings(Some(generic_settings(&issuer.url)))
        .await
        .unwrap();

    let (state, snapshot) = start_login(site, "company").await;
    issuer.sign_token_with_audiences(
        &issuer.url,
        snapshot.nonce.as_deref().unwrap(),
        Some(true),
        false,
        &[],
        json!(["pkgly", "project-id", "application-id"]),
        Some("pkgly"),
    );
    let (denied, _) = finish_login(site.clone(), &state).await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert!(!denied.headers().contains_key(SET_COOKIE));

    let mut settings = generic_settings(&issuer.url);
    settings.generic_providers[0].trusted_audiences =
        vec!["project-id".into(), "application-id".into()];
    site.update_oauth2_settings(Some(settings)).await.unwrap();
    let (state, snapshot) = start_login(site, "company").await;
    issuer.sign_token_with_audiences(
        &issuer.url,
        snapshot.nonce.as_deref().unwrap(),
        Some(true),
        false,
        &[],
        json!(["pkgly", "project-id", "application-id"]),
        Some("pkgly"),
    );
    let (allowed, access) = finish_login(site.clone(), &state).await;
    assert_eq!(allowed.status(), StatusCode::SEE_OTHER);
    assert_login_result(allowed, access, Some(first));
}

#[tokio::test]
async fn generic_oidc_callback_rejects_a_signed_token_with_the_wrong_nonce() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    site.update_oauth2_settings(Some(generic_settings(&issuer.url)))
        .await
        .unwrap();
    let (state, snapshot) = start_login(site, "company").await;
    let wrong_nonce = format!("{}-wrong", snapshot.nonce.unwrap());
    issuer.sign_token(&issuer.url, &wrong_nonce, Some(true), false, &[]);

    let (response, _) = finish_login(site.clone(), &state).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!response.headers().contains_key(SET_COOKIE));
    assert_eq!(issuer.responses.key_requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn generic_oidc_callback_rejects_a_repeated_login_attempt() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    site.update_oauth2_settings(Some(generic_settings(&issuer.url)))
        .await
        .unwrap();
    let (state, snapshot) = start_login(site, "company").await;
    issuer.sign_token(
        &issuer.url,
        snapshot.nonce.as_deref().unwrap(),
        Some(true),
        false,
        &[],
    );

    let (response, access) = finish_login(site.clone(), &state).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_login_result(response, access, Some(first));

    let (replayed, _) = finish_login(site.clone(), &state).await;
    assert_eq!(replayed.status(), StatusCode::BAD_REQUEST);
    assert!(!replayed.headers().contains_key(SET_COOKIE));
    assert_eq!(issuer.responses.requests.lock().len(), 1);
}

#[tokio::test]
async fn generic_oidc_callback_denies_a_valid_identity_without_roles() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    let mut settings = generic_settings(&issuer.url);
    settings.casbin = Some(OAuth2CasbinConfig {
        policy: String::new(),
        ..Default::default()
    });
    site.update_oauth2_settings(Some(settings)).await.unwrap();
    let (state, snapshot) = start_login(site, "company").await;
    issuer.sign_token(
        &issuer.url,
        snapshot.nonce.as_deref().unwrap(),
        Some(true),
        false,
        &[],
    );

    let (response, _) = finish_login(site.clone(), &state).await;

    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/oauth/denied?reason=no_roles"
    );
    assert!(!response.headers().contains_key(SET_COOKIE));
}

async fn configure_group_role_test(site: &Pkgly, issuer: &TestIssuer, policy: &str) {
    let mut settings = generic_settings(&issuer.url);
    settings.casbin = Some(OAuth2CasbinConfig {
        policy: policy.into(),
        ..Default::default()
    });
    settings.group_role_mappings = vec![OAuth2GroupRoleMapping {
        provider: "company".parse().unwrap(),
        group: "pkgly-admins".into(),
        roles: vec!["admin".into()],
    }];
    site.update_oauth2_settings(Some(settings)).await.unwrap();
}

async fn login_with_groups(
    site: &Pkgly,
    issuer: &TestIssuer,
    groups: &[&str],
) -> (Response, AccessLogContext) {
    let (state, snapshot) = start_login(site, "company").await;
    issuer.sign_token(
        &issuer.url,
        snapshot.nonce.as_deref().unwrap(),
        Some(true),
        false,
        groups,
    );
    finish_login(site.clone(), &state).await
}

#[tokio::test]
async fn oauth_group_revocation_clears_admin_and_denies_login() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "").await;

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-admins"]).await;
    assert_login_result(response, access, Some(first));
    assert!(
        UserSafeData::get_by_id(first, &site.database)
            .await
            .unwrap()
            .unwrap()
            .admin
    );

    let (denied, _) = login_with_groups(site, &issuer, &[]).await;
    assert_eq!(denied.status(), StatusCode::SEE_OTHER);
    assert!(
        !denied.headers().contains_key(SET_COOKIE),
        "revoked grant issued a session"
    );
    assert_eq!(denied.headers()[LOCATION], "/oauth/denied?reason=no_roles");
    assert!(
        !UserSafeData::get_by_id(first, &site.database)
            .await
            .unwrap()
            .unwrap()
            .admin
    );
}

#[tokio::test]
async fn oauth_group_revocation_preserves_explicit_casbin_grant() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "g, first@example.com, system_manager").await;

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-admins"]).await;
    assert_login_result(response, access, Some(first));
    assert!(
        UserSafeData::get_by_id(first, &site.database)
            .await
            .unwrap()
            .unwrap()
            .admin
    );

    let (response, access) = login_with_groups(site, &issuer, &[]).await;
    assert_login_result(response, access, Some(first));
    let permissions = UserSafeData::get_by_id(first, &site.database)
        .await
        .unwrap()
        .unwrap();
    assert!(!permissions.admin, "the removed group still grants admin");
    assert!(permissions.system_manager, "the explicit grant was lost");
}

#[tokio::test]
async fn oauth_group_revocation_preserves_an_explicit_local_admin_update() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "").await;

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-admins"]).await;
    assert_login_result(response, access, Some(first));
    nr_core::user::permissions::UpdatePermissions {
        admin: Some(true),
        user_manager: None,
        system_manager: None,
        default_repository_actions: None,
        repository_permissions: Default::default(),
    }
    .update_permissions(first, &site.database)
    .await
    .unwrap();

    let (response, _) = login_with_groups(site, &issuer, &[]).await;
    assert!(!response.headers().contains_key(SET_COOKIE));
    assert_eq!(
        response.headers()[LOCATION],
        "/oauth/denied?reason=no_roles"
    );
    assert!(
        UserSafeData::get_by_id(first, &site.database)
            .await
            .unwrap()
            .unwrap()
            .admin
    );
}

async fn stored_user(site: &Pkgly, id: i32) -> UserSafeData {
    UserSafeData::get_by_id(id, &site.database)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn oauth_group_revocation_clears_admin_after_restart() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "").await;

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-admins"]).await;
    assert_login_result(response, access, Some(first));
    assert!(stored_user(site, first).await.admin);

    let root = tempfile::tempdir().unwrap();
    let restarted = test_site(db.port, root.path()).await;
    let (denied, _) = login_with_groups(&restarted, &issuer, &[]).await;
    assert_eq!(denied.status(), StatusCode::SEE_OTHER);
    assert_eq!(denied.headers()[LOCATION], "/oauth/denied?reason=no_roles");
    assert!(!denied.headers().contains_key(SET_COOKIE));
    assert!(!stored_user(&restarted, first).await.admin);
}

#[tokio::test]
async fn oauth_group_revocation_keeps_the_role_from_the_remaining_group() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "").await;
    let mut settings = site.oauth2_settings_raw().unwrap();
    settings.group_role_mappings.push(OAuth2GroupRoleMapping {
        provider: "company".parse().unwrap(),
        group: "pkgly-managers".into(),
        roles: vec!["system_manager".into()],
    });
    site.update_oauth2_settings(Some(settings)).await.unwrap();

    let (response, access) =
        login_with_groups(site, &issuer, &["pkgly-admins", "pkgly-managers"]).await;
    assert_login_result(response, access, Some(first));
    let before = stored_user(site, first).await;
    assert!(before.admin && before.system_manager);

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-managers"]).await;
    assert_login_result(response, access, Some(first));
    let after = stored_user(site, first).await;
    assert!(!after.admin);
    assert!(after.system_manager);
}

#[tokio::test]
async fn oauth_group_revocation_issues_no_session_if_permission_update_fails() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let first = user(site, "first", "first@example.com").await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(site, &issuer, "g, first@example.com, system_manager").await;

    let (response, access) = login_with_groups(site, &issuer, &["pkgly-admins"]).await;
    assert_login_result(response, access, Some(first));
    assert!(stored_user(site, first).await.admin);
    sqlx::query("ALTER TABLE users ADD CONSTRAINT test_keep_admin CHECK (admin)")
        .execute(&site.database)
        .await
        .unwrap();

    let (response, _) = login_with_groups(site, &issuer, &[]).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!response.headers().contains_key(SET_COOKIE));
    let after = stored_user(site, first).await;
    assert!(after.admin);
    assert!(!after.system_manager);
}

#[tokio::test]
async fn oauth_role_upgrade_preserves_existing_flags_without_granting_login() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let migrations = sqlx::migrate::Migrator::new(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../crates/core/migrations"
    )))
    .await
    .unwrap();
    // Seed the account on the last schema before role ownership was tracked.
    migrations
        .undo(&db.site.database, 20261016120000)
        .await
        .unwrap();
    let first = user(&db.site, "first", "first@example.com").await;
    sqlx::query("UPDATE users SET admin = TRUE WHERE id = $1")
        .bind(first)
        .execute(&db.site.database)
        .await
        .unwrap();

    let root = tempfile::tempdir().unwrap();
    let upgraded = test_site(db.port, root.path()).await;
    let issuer = TestIssuer::start().await;
    configure_group_role_test(&upgraded, &issuer, "").await;
    let (denied, _) = login_with_groups(&upgraded, &issuer, &[]).await;
    assert_eq!(denied.status(), StatusCode::SEE_OTHER);
    assert_eq!(denied.headers()[LOCATION], "/oauth/denied?reason=no_roles");
    assert!(!denied.headers().contains_key(SET_COOKIE));
    assert!(stored_user(&upgraded, first).await.admin);
}

#[tokio::test]
async fn oauth_account_creation_rejects_unknown_or_unverified_identities() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let mut claims: IdTokenClaims = serde_json::from_value(json!({
        "iss":"https://issuer.example", "sub":"missing", "email":"missing@example.com", "email_verified":true
    })).unwrap();
    let denied = accounts::authorize(&site.database, &claims, false, None, &[])
        .await
        .unwrap_err();
    assert!(
        denied.headers()[LOCATION]
            .to_str()
            .unwrap()
            .contains("no_account")
    );
    claims.email_verified = Some(false);
    let denied = accounts::authorize(&site.database, &claims, true, None, &[])
        .await
        .unwrap_err();
    assert!(
        denied.headers()[LOCATION]
            .to_str()
            .unwrap()
            .contains("unverified_email")
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&site.database)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn oauth_state_can_be_consumed_only_once() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let settings = generic_settings("https://id.example");
    site.update_oauth2_settings(Some(settings.clone()))
        .await
        .unwrap();
    let service = site.oauth2_service().unwrap();
    let auth = service
        .begin_authorization("company".parse().unwrap(), None, None)
        .unwrap();
    let snapshot = service.export_state(&auth.state).unwrap();
    persist_oauth_state(site, &auth.state, &snapshot)
        .await
        .unwrap();
    let (left, right) = tokio::join!(
        load_persisted_oauth_state(site, &auth.state),
        load_persisted_oauth_state(site, &auth.state)
    );
    assert_eq!(
        usize::from(left.unwrap().is_some()) + usize::from(right.unwrap().is_some()),
        1
    );
}

#[tokio::test]
async fn oauth_callback_rejects_state_after_credentials_change() {
    let settings = generic_settings("https://id.example");
    let service = crate::app::authentication::oauth::OAuth2Service::new(settings.clone())
        .unwrap()
        .unwrap();
    let auth = service
        .begin_authorization("company".parse().unwrap(), None, None)
        .unwrap();
    let snapshot = service.export_state(&auth.state).unwrap();
    let mut changed = settings.clone();
    changed.generic_providers[0].client_secret = "replacement".into();
    let replacement = crate::app::authentication::oauth::OAuth2Service::new(changed.clone())
        .unwrap()
        .unwrap();
    assert!(matches!(
        replacement
            .exchange_code_with_export(None, AuthorizationCode::new("code".into()), snapshot,)
            .await,
        Err(OAuth2ServiceError::InvalidState)
    ));
}

#[tokio::test]
async fn unsuccessful_oauth_settings_updates_preserve_the_active_provider() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let issuer = "https://id.example";
    let settings = generic_settings(issuer);
    site.update_oauth2_settings(Some(settings.clone()))
        .await
        .unwrap();
    let mut changed = settings.clone();
    changed.generic_providers[0].client_secret = "replacement".into();
    sqlx::query("ALTER TABLE application_settings RENAME TO hidden_settings")
        .execute(&site.database)
        .await
        .unwrap();
    assert!(site.update_oauth2_settings(Some(changed)).await.is_err());
    assert_eq!(
        site.oauth2_settings_raw().unwrap().generic_providers[0].client_secret,
        "secret"
    );
    assert_eq!(
        site.oauth2_service().unwrap().provider_descriptors()[0].provider,
        "company"
    );
    sqlx::query("ALTER TABLE hidden_settings RENAME TO application_settings")
        .execute(&site.database)
        .await
        .unwrap();
    let mut invalid = settings.clone();
    invalid.generic_providers[0].issuer = "not a URL".into();
    assert!(site.update_oauth2_settings(Some(invalid)).await.is_err());
    assert_eq!(
        site.oauth2_settings_raw().unwrap().generic_providers[0].issuer,
        issuer
    );
}
