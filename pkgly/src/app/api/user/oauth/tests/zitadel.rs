// ABOUTME: Runs a real Zitadel instance in Docker to exercise the generic OIDC login.
// ABOUTME: Confirms multi-audience ID tokens are denied until an administrator trusts them.
use super::database::{
    OAuthTestDb, assert_login_result, complete_login, generic_settings, start_login, user,
};
use super::*;
use crate::app::config::{OAuth2GenericEndpoints, OAuth2Settings};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Read, process::Command, time::Duration};
use testcontainers::clients::Cli;

const ZITADEL_IMAGE: &str = "ghcr.io/zitadel/zitadel:latest";
const POSTGRES_IMAGE: &str = "postgres:18-alpine";
/// Zitadel rejects any master key that is not exactly 32 bytes.
const MASTER_KEY: &str = "0123456789abcdef0123456789abcdef";
const PASSWORD: &str = "Password1!";
const REDIRECT_URI: &str = "https://pkgly.example/api/user/oauth2/callback";

struct Zitadel {
    network: String,
    db: String,
    container: String,
    issuer: String,
    admin_pat: String,
    login_pat: String,
    client: reqwest::Client,
}

impl Drop for Zitadel {
    fn drop(&mut self) {
        for container in [&self.container, &self.db] {
            let _ = docker(&["rm", "-f", container]);
        }
        let _ = docker(&["network", "rm", &self.network]);
    }
}

struct ZitadelProvider {
    client_id: String,
    client_secret: String,
    project_id: String,
    login_name: String,
    email: String,
}

fn docker(args: &[&str]) -> std::process::Output {
    Command::new("docker")
        .args(args)
        .output()
        .expect("the docker CLI must be available")
}

fn docker_ok(args: &[&str]) -> String {
    let output = docker(args);
    assert!(
        output.status.success(),
        "docker {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Read a file written inside a container through the tar stream from `docker cp`.
fn container_file(container: &str, path: &str) -> String {
    let output = docker(&["cp", &format!("{container}:{path}"), "-"]);
    assert!(
        output.status.success(),
        "docker cp {path} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut archive = tar::Archive::new(std::io::Cursor::new(output.stdout));
    let mut entries = archive.entries().expect("read docker cp archive");
    let mut entry = entries
        .next()
        .expect("docker cp archive entry")
        .expect("docker cp archive entry");
    let mut content = Vec::new();
    entry
        .read_to_end(&mut content)
        .expect("read container file");
    String::from_utf8(content)
        .expect("container file is utf8")
        .trim()
        .to_owned()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind free port")
        .local_addr()
        .expect("free port address")
        .port()
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn api(
    client: &reqwest::Client,
    method: Method,
    url: String,
    token: &str,
    body: Value,
) -> Value {
    // Zitadel answers on the HTTP port before its internal API is reachable, so the
    // first management calls can fail with a connection error.
    let mut last_error = String::new();
    for _ in 0..60 {
        match client
            .request(method.clone(), url.clone())
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
        {
            Ok(response) => {
                let status = response.status();
                let body: Value = match response.json().await {
                    Ok(body) => body,
                    Err(error) => {
                        last_error = error.to_string();
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                if status.is_success() {
                    return body;
                }
                if status != reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    panic!("zitadel request failed: {status} {body}");
                }
                last_error = format!("{status} {body}");
            }
            Err(error) => last_error = error.to_string(),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("zitadel API did not become ready: {last_error}");
}

impl Zitadel {
    /// Start a disposable Zitadel instance with an IAM_OWNER machine user and a login client.
    async fn start() -> Self {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        );
        let network = format!("pkgly-zitadel-network-{suffix}");
        let db = format!("pkgly-zitadel-db-{suffix}");
        let container = format!("pkgly-zitadel-{suffix}");

        docker_ok(&["network", "create", &network]);
        docker_ok(&[
            "run",
            "-d",
            "--name",
            &db,
            "--network",
            &network,
            "-e",
            "POSTGRES_PASSWORD=postgres",
            "-e",
            "POSTGRES_DB=postgres",
            POSTGRES_IMAGE,
        ]);
        let mut db_ready = false;
        for _ in 0..120 {
            if docker(&["exec", &db, "pg_isready", "-U", "postgres"])
                .status
                .success()
            {
                db_ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(db_ready, "the Zitadel database did not become ready");

        let port = free_port();
        let issuer = format!("http://127.0.0.1:{port}");
        let mut env = vec![
            format!("ZITADEL_DATABASE_POSTGRES_HOST={db}"),
            "ZITADEL_DATABASE_POSTGRES_PORT=5432".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_DATABASE=zitadel".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_USER_USERNAME=zitadel".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_USER_PASSWORD=zitadel".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_USER_SSL_MODE=disable".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_ADMIN_USERNAME=postgres".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_ADMIN_PASSWORD=postgres".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_ADMIN_EXISTINGDATABASE=postgres".to_owned(),
            "ZITADEL_DATABASE_POSTGRES_ADMIN_SSL_MODE=disable".to_owned(),
            "ZITADEL_EXTERNALDOMAIN=127.0.0.1".to_owned(),
            format!("ZITADEL_EXTERNALPORT={port}"),
            "ZITADEL_EXTERNALSECURE=false".to_owned(),
            "ZITADEL_TLS_ENABLED=false".to_owned(),
            format!("ZITADEL_MASTERKEY={MASTER_KEY}"),
            "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_USERNAME=pkgly-bot".to_owned(),
            "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_NAME=Pkgly Bot".to_owned(),
            "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_PAT_EXPIRATIONDATE=2030-01-01T00:00:00Z".to_owned(),
            "ZITADEL_FIRSTINSTANCE_PATPATH=/app/pkgly-bot.pat".to_owned(),
            "ZITADEL_FIRSTINSTANCE_ORG_LOGINCLIENT_MACHINE_USERNAME=login-client".to_owned(),
            "ZITADEL_FIRSTINSTANCE_ORG_LOGINCLIENT_MACHINE_NAME=Login Client".to_owned(),
            "ZITADEL_FIRSTINSTANCE_ORG_LOGINCLIENT_PAT_EXPIRATIONDATE=2030-01-01T00:00:00Z"
                .to_owned(),
            "ZITADEL_FIRSTINSTANCE_LOGINCLIENTPATPATH=/app/login-client.pat".to_owned(),
        ];
        let mut args = vec![
            "run".to_owned(),
            "-d".to_owned(),
            "--name".to_owned(),
            container.clone(),
            "--network".to_owned(),
            network.clone(),
            // The image is distroless and runs unprivileged; writing the PATs needs a writable
            // location, so the fixture starts Zitadel as root.
            "--user".to_owned(),
            "0".to_owned(),
            "-p".to_owned(),
            format!("{port}:8080"),
        ];
        for value in env.drain(..) {
            args.push("-e".to_owned());
            args.push(value);
        }
        args.extend(
            [
                ZITADEL_IMAGE,
                "start-from-init",
                "--masterkeyFromEnv",
                "--tlsMode",
                "disabled",
            ]
            .map(str::to_owned),
        );
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        docker_ok(&args);

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("zitadel http client");
        let mut ready = false;
        for _ in 0..300 {
            if let Ok(response) = client
                .get(format!("{issuer}/.well-known/openid-configuration"))
                .send()
                .await
            {
                if response.status().is_success() {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(
            ready,
            "Zitadel did not become ready:\n{}",
            docker_ok(&["logs", "--tail", "40", &container])
        );

        Self {
            admin_pat: container_file(&container, "/app/pkgly-bot.pat"),
            login_pat: container_file(&container, "/app/login-client.pat"),
            network,
            db,
            container,
            issuer,
            client,
        }
    }

    async fn provision(&self) -> ZitadelProvider {
        let suffix = chrono::Utc::now().timestamp_millis();
        let project = api(
            &self.client,
            Method::POST,
            format!("{}/management/v1/projects", self.issuer),
            &self.admin_pat,
            json!({"name": format!("pkgly-{suffix}")}),
        )
        .await;
        let project_id = project["id"].as_str().expect("project id").to_owned();
        let app = api(
            &self.client,
            Method::POST,
            format!(
                "{}/management/v1/projects/{project_id}/apps/oidc",
                self.issuer
            ),
            &self.admin_pat,
            json!({
                "name": "pkgly-web",
                "redirectUris": [REDIRECT_URI],
                "responseTypes": ["OIDC_RESPONSE_TYPE_CODE"],
                "grantTypes": ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE", "OIDC_GRANT_TYPE_REFRESH_TOKEN"],
                "appType": "OIDC_APP_TYPE_WEB",
                "authMethodType": "OIDC_AUTH_METHOD_TYPE_POST",
                "accessTokenType": "OIDC_TOKEN_TYPE_JWT",
                "idTokenUserinfoAssertion": true,
            }),
        )
        .await;
        let login_name = format!("zuser{}", suffix % 1_000_000_000);
        let email = format!("{login_name}@example.com");
        api(
            &self.client,
            Method::POST,
            format!("{}/v2/users/human", self.issuer),
            &self.admin_pat,
            json!({
                "username": login_name,
                "profile": {"givenName": "Pkgly", "familyName": "User", "displayName": "Pkgly User"},
                "email": {"email": email, "isVerified": true},
                "password": {"password": PASSWORD},
            }),
        )
        .await;
        ZitadelProvider {
            client_id: app["clientId"].as_str().expect("client id").to_owned(),
            client_secret: app["clientSecret"]
                .as_str()
                .expect("client secret")
                .to_owned(),
            project_id,
            login_name,
            email,
        }
    }

    /// Complete the Zitadel login for one authorization request and return the code.
    async fn authorization_code(
        &self,
        provider: &ZitadelProvider,
        state: &str,
        nonce: &str,
        code_verifier: &str,
    ) -> String {
        let challenge = pkce_challenge(code_verifier);
        let response = self
            .client
            .get(format!("{}/oauth/v2/authorize", self.issuer))
            .query(&[
                ("client_id", provider.client_id.as_str()),
                ("redirect_uri", REDIRECT_URI),
                ("response_type", "code"),
                ("scope", "openid profile email"),
                ("state", state),
                ("nonce", nonce),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send()
            .await
            .expect("zitadel authorize");
        assert!(
            response.status().is_redirection(),
            "authorize returned {}",
            response.status()
        );
        let location = response
            .headers()
            .get("location")
            .expect("authorize redirect")
            .to_str()
            .expect("authorize redirect header")
            .to_owned();
        let auth_request = url::Url::parse(&format!("{}/", self.issuer))
            .expect("issuer url")
            .join(&location)
            .expect("login ui url")
            .query_pairs()
            .find(|(key, _)| key == "authRequest")
            .expect("authRequest parameter")
            .1
            .into_owned();

        let session = api(
            &self.client,
            Method::POST,
            format!("{}/v2/sessions", self.issuer),
            &self.login_pat,
            json!({"checks": {"user": {"loginName": provider.login_name}}}),
        )
        .await;
        let session_id = session["sessionId"]
            .as_str()
            .expect("session id")
            .to_owned();
        let updated = api(
            &self.client,
            Method::PATCH,
            format!("{}/v2/sessions/{session_id}", self.issuer),
            &self.login_pat,
            json!({
                "sessionToken": session["sessionToken"],
                "checks": {"password": {"password": PASSWORD}},
            }),
        )
        .await;
        let callback = api(
            &self.client,
            Method::POST,
            format!("{}/v2/oidc/auth_requests/{auth_request}", self.issuer),
            &self.login_pat,
            json!({"session": {"sessionId": session_id, "sessionToken": updated["sessionToken"]}}),
        )
        .await;
        let callback_url = url::Url::parse(callback["callbackUrl"].as_str().expect("callback url"))
            .expect("callback url");
        let query = |name: &str| {
            callback_url
                .query_pairs()
                .find(|(key, _)| key == name)
                .expect("callback query parameter")
                .1
                .into_owned()
        };
        assert_eq!(query("state"), state);
        query("code")
    }

    /// Exchange a code directly and return the audiences Zitadel puts in the ID token.
    async fn issued_audiences(
        &self,
        provider: &ZitadelProvider,
        code: &str,
        verifier: &str,
    ) -> Vec<String> {
        let tokens: Value = self
            .client
            .post(format!("{}/oauth/v2/token", self.issuer))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", REDIRECT_URI),
                ("code_verifier", verifier),
                ("client_id", provider.client_id.as_str()),
                ("client_secret", provider.client_secret.as_str()),
            ])
            .send()
            .await
            .expect("zitadel token request")
            .json()
            .await
            .expect("zitadel token response");
        let id_token = tokens["id_token"].as_str().expect("id token");
        let payload = id_token.split('.').nth(1).expect("id token payload");
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(payload)
                .expect("id token payload base64"),
        )
        .expect("id token claims");
        claims["aud"]
            .as_array()
            .expect("id token audience array")
            .iter()
            .map(|audience| audience.as_str().expect("audience string").to_owned())
            .collect()
    }
}

fn zitadel_settings(issuer: &str, provider: &ZitadelProvider) -> OAuth2Settings {
    let mut settings = generic_settings(issuer);
    settings.generic_providers.truncate(1);
    let config = &mut settings.generic_providers[0];
    config.id = "zitadel".into();
    config.display_name = "Zitadel".into();
    config.client_id = provider.client_id.clone();
    config.client_secret = provider.client_secret.clone();
    config.token_endpoint_auth_method = "client_secret_post".into();
    config.endpoints = Some(OAuth2GenericEndpoints {
        authorization_url: format!("{issuer}/oauth/v2/authorize"),
        token_url: format!("{issuer}/oauth/v2/token"),
        jwks_url: format!("{issuer}/oauth/v2/keys"),
    });
    settings
}

#[tokio::test]
async fn real_zitadel_login_requires_trusted_project_audience() {
    let docker = Cli::default();
    let db = OAuthTestDb::start(&docker).await;
    let site = &db.site;
    let zitadel = Zitadel::start().await;
    let provider = zitadel.provision().await;
    let user_id = user(site, "zitadel-user", &provider.email).await;

    let mut settings = zitadel_settings(&zitadel.issuer, &provider);
    site.update_oauth2_settings(Some(settings.clone()))
        .await
        .unwrap();
    assert!(settings.generic_providers[0].trusted_audiences.is_empty());

    // A fresh Zitadel login is denied while the project audience is untrusted.
    let (state, snapshot) = start_login(site, "zitadel").await;
    let code = zitadel
        .authorization_code(
            &provider,
            &state,
            snapshot.nonce.as_deref().expect("login nonce"),
            &snapshot.pkce_verifier,
        )
        .await;
    let (denied, _) = complete_login(site.clone(), &code, &state).await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert!(!denied.headers().contains_key(SET_COOKIE));

    // Read the audiences of a genuine Zitadel ID token for this client.
    let inspect_state = "zitadel-inspect-state";
    let inspect_nonce = "zitadel-inspect-nonce";
    let inspect_verifier = "zitadel-inspect-verifier-0123456789abcdef";
    let code = zitadel
        .authorization_code(&provider, inspect_state, inspect_nonce, inspect_verifier)
        .await;
    let audiences = zitadel
        .issued_audiences(&provider, &code, inspect_verifier)
        .await;
    assert!(
        audiences.contains(&provider.client_id),
        "the client id must be an audience: {audiences:?}"
    );
    assert!(
        audiences.contains(&provider.project_id),
        "Zitadel must emit the project audience this test guards: {audiences:?}"
    );
    let extras: Vec<String> = audiences
        .into_iter()
        .filter(|audience| audience != &provider.client_id)
        .collect();
    assert!(!extras.is_empty());

    // Saving the allowlist permits the same Zitadel login to create a Pkgly session.
    settings.generic_providers[0].trusted_audiences = extras.clone();
    site.update_oauth2_settings(Some(settings)).await.unwrap();
    let (state, snapshot) = start_login(site, "zitadel").await;
    let code = zitadel
        .authorization_code(
            &provider,
            &state,
            snapshot.nonce.as_deref().expect("login nonce"),
            &snapshot.pkce_verifier,
        )
        .await;
    let (allowed, access) = complete_login(site.clone(), &code, &state).await;
    assert_eq!(allowed.status(), StatusCode::SEE_OTHER);
    assert_login_result(allowed, access, Some(user_id));
}
