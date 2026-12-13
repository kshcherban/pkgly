use axum::{
    Json,
    extract::State,
    response::Response,
    routing::{get, post},
};
use nr_core::user::permissions::HasPermissions;
use tracing::{error, instrument};
use utoipa::{OpenApi, ToSchema};

use crate::{
    app::{
        Pkgly,
        authentication::oauth::{discover_oidc_endpoints, normalize_scopes},
        authentication::{Authentication, OnlySessionAllowedAuthentication},
        config::{
            OAuth2CasbinConfig, OAuth2GenericConfig, OAuth2GenericEndpoints, OAuth2GoogleConfig,
            OAuth2GroupRoleMapping, OAuth2JumpCloudConfig, OAuth2MicrosoftConfig, OAuth2Settings,
            OidcProviderConfig, PasswordRules, SsoSettings, TokenSource, validate_oidc_issuer,
        },
    },
    error::InternalError,
    utils::ResponseBuilder,
};
use http::HeaderName;

use serde::{Deserialize, Serialize};

#[derive(OpenApi)]
#[openapi(
    paths(
        get_sso_settings,
        update_sso_settings,
        get_oauth2_settings,
        discover_oauth2_endpoints,
        update_oauth2_settings,
        get_password_rules,
        update_password_rules,
    ),
    components(schemas(SsoSettings, OAuth2Settings, PasswordRules))
)]
pub struct SecurityAPI;

pub fn security_routes() -> axum::Router<Pkgly> {
    axum::Router::new()
        .route("/sso", get(get_sso_settings).put(update_sso_settings))
        .route(
            "/oauth2",
            get(get_oauth2_settings).put(update_oauth2_settings),
        )
        .route("/oauth2/discover", post(discover_oauth2_endpoints))
        .route(
            "/password-rules",
            get(get_password_rules).put(update_password_rules),
        )
}

#[derive(Debug, Serialize, ToSchema)]
struct OAuth2ProviderSettingsResponse {
    client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    redirect_path: Option<String>,
    split_scalar_claims_on_comma: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tenant_id: Option<String>,
    scopes: Vec<String>,
    client_secret_configured: bool,
}

#[derive(Debug, Serialize, ToSchema)]
struct OAuth2JumpCloudSettingsResponse {
    client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    redirect_path: Option<String>,
    split_scalar_claims_on_comma: bool,
    scopes: Vec<String>,
    token_endpoint_auth_method: String,
    client_secret_configured: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct OidcDiscoveryRequest {
    issuer: String,
    token_endpoint_auth_method: String,
}

#[derive(Debug, Serialize, ToSchema)]
struct GenericProviderResponse {
    id: String,
    display_name: String,
    enabled: bool,
    issuer: String,
    client_id: String,
    trusted_audiences: Vec<String>,
    scopes: Vec<String>,
    redirect_path: Option<String>,
    split_scalar_claims_on_comma: bool,
    endpoints: Option<OAuth2GenericEndpoints>,
    token_endpoint_auth_method: String,
    id_token_signing_alg: String,
    client_secret_configured: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct GenericProviderRequest {
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(flatten)]
    config: OAuth2GenericConfig,
}

#[derive(Debug, Serialize, ToSchema)]
struct OAuth2SettingsResponse {
    enabled: bool,
    login_path: String,
    callback_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    redirect_base_url: Option<String>,
    auto_create_users: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    google: Option<OAuth2ProviderSettingsResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    microsoft: Option<OAuth2ProviderSettingsResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jumpcloud: Option<OAuth2JumpCloudSettingsResponse>,
    generic_providers: Vec<GenericProviderResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    casbin: Option<OAuth2CasbinConfig>,
    #[serde(default)]
    group_role_mappings: Vec<OAuth2GroupRoleMapping>,
    #[serde(default)]
    available_roles: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
struct OAuth2ProviderSettingsRequest {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    redirect_path: Option<String>,
    #[serde(default)]
    split_scalar_claims_on_comma: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct OAuth2MicrosoftSettingsRequest {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    tenant_id: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    redirect_path: Option<String>,
    #[serde(default)]
    split_scalar_claims_on_comma: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
struct OAuth2JumpCloudSettingsRequest {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    redirect_path: Option<String>,
    #[serde(default)]
    split_scalar_claims_on_comma: bool,
    /// `client_secret_basic` (default) or `client_secret_post`.
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OAuth2SettingsRequest {
    enabled: bool,
    login_path: String,
    callback_path: String,
    #[serde(default)]
    redirect_base_url: Option<String>,
    auto_create_users: bool,
    #[serde(default)]
    google: Option<OAuth2ProviderSettingsRequest>,
    #[serde(default)]
    microsoft: Option<OAuth2MicrosoftSettingsRequest>,
    #[serde(default)]
    jumpcloud: Option<OAuth2JumpCloudSettingsRequest>,
    #[serde(default)]
    generic_providers: Option<Vec<GenericProviderRequest>>,
    #[serde(default)]
    casbin: Option<OAuth2CasbinConfig>,
    #[serde(default)]
    group_role_mappings: Vec<OAuth2GroupRoleMapping>,
}

fn sanitize_optional(value: Option<String>) -> Option<String> {
    value.and_then(|val| {
        let trimmed = val.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

fn sanitize_relative_path(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn sanitize_scopes(scopes: Vec<String>) -> Vec<String> {
    let cleaned: Vec<String> = scopes
        .into_iter()
        .map(|scope| scope.trim().to_string())
        .filter(|scope| !scope.is_empty())
        .collect();
    normalize_scopes(&cleaned)
}

fn collect_available_roles(policy: &str) -> Vec<String> {
    let mut roles = Vec::new();
    for line in policy.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut segments = trimmed.split(',').map(|segment| segment.trim());
        let Some(rule_type) = segments.next() else {
            continue;
        };
        if rule_type != "p" {
            continue;
        }
        if let Some(role) = segments.next() {
            if !role.is_empty() {
                roles.push(role.to_string());
            }
        }
    }
    roles.sort();
    roles.dedup();
    roles
}

fn sanitize_casbin_config(mut cfg: OAuth2CasbinConfig) -> OAuth2CasbinConfig {
    let defaults = OAuth2CasbinConfig::default();
    let model = {
        let trimmed = cfg.model.trim();
        if trimmed.is_empty() {
            defaults.model.clone()
        } else {
            trimmed.to_string()
        }
    };
    let policy = {
        let trimmed = cfg.policy.trim();
        if trimmed.is_empty() {
            defaults.policy.clone()
        } else {
            trimmed.to_string()
        }
    };
    cfg.model = model;
    cfg.policy = policy;
    cfg
}

fn build_generic_provider_response(cfg: &OAuth2GenericConfig) -> GenericProviderResponse {
    GenericProviderResponse {
        id: cfg.id.clone(),
        display_name: cfg.display_name.clone(),
        enabled: cfg.enabled,
        issuer: cfg.issuer.clone(),
        client_id: cfg.client_id.clone(),
        trusted_audiences: cfg.trusted_audiences.clone(),
        scopes: cfg.scopes.clone(),
        redirect_path: cfg.redirect_path.clone(),
        split_scalar_claims_on_comma: cfg.split_scalar_claims_on_comma,
        endpoints: cfg.endpoints.clone(),
        token_endpoint_auth_method: cfg.token_endpoint_auth_method.clone(),
        id_token_signing_alg: cfg.id_token_signing_alg.clone(),
        client_secret_configured: !cfg.client_secret.is_empty(),
    }
}

fn build_oauth2_response(settings: &OAuth2Settings) -> OAuth2SettingsResponse {
    let google = settings
        .google
        .as_ref()
        .map(|cfg| OAuth2ProviderSettingsResponse {
            client_id: cfg.client_id.clone(),
            redirect_path: cfg.redirect_path.clone(),
            split_scalar_claims_on_comma: cfg.split_scalar_claims_on_comma,
            tenant_id: None,
            scopes: cfg.scopes.clone(),
            client_secret_configured: !cfg.client_secret.is_empty(),
        });
    let microsoft = settings
        .microsoft
        .as_ref()
        .map(|cfg| OAuth2ProviderSettingsResponse {
            client_id: cfg.client_id.clone(),
            redirect_path: cfg.redirect_path.clone(),
            split_scalar_claims_on_comma: cfg.split_scalar_claims_on_comma,
            tenant_id: cfg.tenant_id.clone(),
            scopes: cfg.scopes.clone(),
            client_secret_configured: !cfg.client_secret.is_empty(),
        });
    let jumpcloud = settings
        .jumpcloud
        .as_ref()
        .map(|cfg| OAuth2JumpCloudSettingsResponse {
            client_id: cfg.client_id.clone(),
            redirect_path: cfg.redirect_path.clone(),
            split_scalar_claims_on_comma: cfg.split_scalar_claims_on_comma,
            scopes: cfg.scopes.clone(),
            token_endpoint_auth_method: cfg.token_endpoint_auth_method.clone(),
            client_secret_configured: !cfg.client_secret.is_empty(),
        });

    let generic_providers = settings
        .generic_providers
        .iter()
        .map(build_generic_provider_response)
        .collect();

    OAuth2SettingsResponse {
        enabled: settings.enabled,
        login_path: settings.login_path.clone(),
        callback_path: settings.callback_path.clone(),
        redirect_base_url: settings.redirect_base_url.clone(),
        auto_create_users: settings.auto_create_users,
        google,
        microsoft,
        jumpcloud,
        generic_providers,
        casbin: settings.casbin.clone(),
        group_role_mappings: settings.group_role_mappings.clone(),
        available_roles: settings
            .casbin
            .as_ref()
            .map(|cfg| collect_available_roles(&cfg.policy))
            .unwrap_or_default(),
    }
}

fn merge_oauth2_settings(
    current: Option<&OAuth2Settings>,
    request: OAuth2SettingsRequest,
) -> Result<OAuth2Settings, String> {
    let login_path = sanitize_relative_path(&request.login_path, "/api/user/oauth2/login");
    let callback_path = sanitize_relative_path(&request.callback_path, "/api/user/oauth2/callback");

    let google =
        merge_google_settings(current.and_then(|cfg| cfg.google.as_ref()), request.google)?;
    let microsoft = merge_microsoft_settings(
        current.and_then(|cfg| cfg.microsoft.as_ref()),
        request.microsoft,
    )?;
    let jumpcloud = merge_jumpcloud_settings(
        current.and_then(|cfg| cfg.jumpcloud.as_ref()),
        request.jumpcloud,
    )?;

    let mut casbin = match request.casbin {
        Some(cfg) => Some(sanitize_casbin_config(cfg)),
        None => current.and_then(|cfg| cfg.casbin.clone()),
    };
    if request.enabled && casbin.is_none() {
        casbin = Some(OAuth2CasbinConfig::default());
    }

    let group_role_mappings = request
        .group_role_mappings
        .into_iter()
        .filter_map(|mapping| {
            let OAuth2GroupRoleMapping {
                provider,
                group,
                mut roles,
            } = mapping;
            let group_trimmed = group.trim();
            if group_trimmed.is_empty() {
                return None;
            }
            roles = roles
                .into_iter()
                .map(|role| role.trim().to_string())
                .filter(|role| !role.is_empty())
                .collect();
            if roles.is_empty() {
                return None;
            }
            roles.sort();
            roles.dedup();
            Some(OAuth2GroupRoleMapping {
                provider,
                group: group_trimmed.to_string(),
                roles,
            })
        })
        .collect();

    let settings = OAuth2Settings {
        enabled: request.enabled,
        login_path,
        callback_path,
        redirect_base_url: sanitize_optional(request.redirect_base_url),
        auto_create_users: request.auto_create_users,
        google,
        microsoft,
        jumpcloud,
        generic_providers: merge_generic_settings(current, request.generic_providers)?,
        casbin,
        group_role_mappings,
    };
    settings.validate_providers()?;
    Ok(settings)
}

fn sanitize_header_name(header: &str) -> Result<String, String> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    HeaderName::from_bytes(trimmed.as_bytes())
        .map(|_| trimmed.to_string())
        .map_err(|_| format!("Invalid header name: {trimmed}"))
}

fn sanitize_provider(mut provider: OidcProviderConfig) -> Result<OidcProviderConfig, String> {
    provider.name = provider.name.trim().to_string();
    provider.issuer = provider.issuer.trim().trim_end_matches('/').to_string();
    provider.audience = provider.audience.trim().to_string();
    provider.jwks_url = sanitize_optional(provider.jwks_url.take());
    provider.subject_claim = sanitize_optional(provider.subject_claim.take());
    provider.email_claim = sanitize_optional(provider.email_claim.take());
    provider.display_name_claim = sanitize_optional(provider.display_name_claim.take());
    provider.role_claims = provider
        .role_claims
        .into_iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();

    provider.token_source = match provider.token_source {
        TokenSource::Header { name, prefix } => TokenSource::Header {
            name: sanitize_header_name(&name)?,
            prefix: prefix.and_then(|value| sanitize_optional(Some(value))),
        },
        TokenSource::Cookie { name } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err("Cookie name cannot be empty".into());
            }
            TokenSource::Cookie {
                name: trimmed.to_string(),
            }
        }
    };

    if provider.issuer.is_empty() {
        return Err("Provider issuer is required".into());
    }
    if provider.audience.is_empty() {
        return Err("Provider audience is required".into());
    }
    if provider.name.is_empty() {
        return Err("Provider name is required".into());
    }

    Ok(provider)
}

fn sanitize_sso_settings(mut settings: SsoSettings) -> Result<SsoSettings, String> {
    settings.login_path = sanitize_relative_path(&settings.login_path, "/api/user/sso/login");
    settings.login_button_text = {
        let trimmed = settings.login_button_text.trim();
        if trimmed.is_empty() {
            "Sign in with SSO".to_string()
        } else {
            trimmed.to_string()
        }
    };

    settings.provider_login_url = sanitize_optional(settings.provider_login_url.take());
    settings.provider_redirect_param = sanitize_optional(settings.provider_redirect_param.take());

    let mut providers = Vec::new();
    for provider in settings.providers.into_iter() {
        let sanitized = sanitize_provider(provider)?;
        providers.push(sanitized);
    }
    settings.providers = providers;
    settings.role_claims = settings
        .role_claims
        .into_iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    Ok(settings)
}

fn merge_google_settings(
    current: Option<&OAuth2GoogleConfig>,
    request: Option<OAuth2ProviderSettingsRequest>,
) -> Result<Option<OAuth2GoogleConfig>, String> {
    let Some(req) = request else {
        return Ok(None);
    };

    let client_id = req.client_id.trim();
    if client_id.is_empty() {
        return Err("Google client ID is required".into());
    }

    let secret = match req.client_secret {
        Some(secret) => {
            let trimmed = secret.trim();
            if trimmed.is_empty() {
                return Err("Google client secret cannot be empty".into());
            }
            trimmed.to_string()
        }
        None => current
            .map(|cfg| cfg.client_secret.clone())
            .ok_or_else(|| "Provide a Google client secret".to_string())?,
    };

    Ok(Some(OAuth2GoogleConfig {
        client_id: client_id.to_string(),
        client_secret: secret,
        scopes: sanitize_scopes(req.scopes),
        redirect_path: sanitize_optional(req.redirect_path),
        split_scalar_claims_on_comma: req.split_scalar_claims_on_comma,
    }))
}

fn merge_microsoft_settings(
    current: Option<&OAuth2MicrosoftConfig>,
    request: Option<OAuth2MicrosoftSettingsRequest>,
) -> Result<Option<OAuth2MicrosoftConfig>, String> {
    let Some(req) = request else {
        return Ok(None);
    };

    let client_id = req.client_id.trim();
    if client_id.is_empty() {
        return Err("Microsoft client ID is required".into());
    }

    let secret = match req.client_secret {
        Some(secret) => {
            let trimmed = secret.trim();
            if trimmed.is_empty() {
                return Err("Microsoft client secret cannot be empty".into());
            }
            trimmed.to_string()
        }
        None => current
            .map(|cfg| cfg.client_secret.clone())
            .ok_or_else(|| "Provide a Microsoft client secret".to_string())?,
    };

    Ok(Some(OAuth2MicrosoftConfig {
        client_id: client_id.to_string(),
        client_secret: secret,
        tenant_id: sanitize_optional(req.tenant_id),
        scopes: sanitize_scopes(req.scopes),
        redirect_path: sanitize_optional(req.redirect_path),
        split_scalar_claims_on_comma: req.split_scalar_claims_on_comma,
    }))
}

fn merge_jumpcloud_settings(
    current: Option<&OAuth2JumpCloudConfig>,
    request: Option<OAuth2JumpCloudSettingsRequest>,
) -> Result<Option<OAuth2JumpCloudConfig>, String> {
    let Some(req) = request else {
        return Ok(None);
    };

    let client_id = req.client_id.trim();
    if client_id.is_empty() {
        return Err("JumpCloud client ID is required".into());
    }

    let secret = match req.client_secret {
        Some(secret) => {
            let trimmed = secret.trim();
            if trimmed.is_empty() {
                return Err("JumpCloud client secret cannot be empty".into());
            }
            trimmed.to_string()
        }
        None => current
            .map(|cfg| cfg.client_secret.clone())
            .ok_or_else(|| "Provide a JumpCloud client secret".to_string())?,
    };

    Ok(Some(OAuth2JumpCloudConfig {
        client_id: client_id.to_string(),
        client_secret: secret,
        scopes: sanitize_scopes(req.scopes),
        redirect_path: sanitize_optional(req.redirect_path),
        split_scalar_claims_on_comma: req.split_scalar_claims_on_comma,
        token_endpoint_auth_method: sanitize_optional(req.token_endpoint_auth_method)
            .unwrap_or_else(|| OAuth2JumpCloudConfig::default().token_endpoint_auth_method),
    }))
}

#[utoipa::path(
    get,
    path = "/sso",
    tag = "security",
    responses((status = 200, description = "Current SSO configuration", body = SsoSettings)),
    security(("session" = []))
)]
#[instrument(skip(auth, site), fields(project_module = "Security"))]
pub async fn get_sso_settings(
    auth: Authentication,
    State(site): State<Pkgly>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    let security = site.security_settings();
    let settings = security.sso.unwrap_or_else(SsoSettings::default);
    Ok(ResponseBuilder::ok().json(&settings))
}

#[utoipa::path(
    put,
    path = "/sso",
    tag = "security",
    request_body = SsoSettings,
    responses((status = 204, description = "SSO configuration updated")),
    security(("session" = []))
)]
#[instrument(skip(auth, site, settings), fields(project_module = "Security"))]
pub async fn update_sso_settings(
    auth: Authentication,
    State(site): State<Pkgly>,
    Json(settings): Json<SsoSettings>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    let sanitized = match sanitize_sso_settings(settings) {
        Ok(settings) => settings,
        Err(message) => return Ok(ResponseBuilder::bad_request().body(message)),
    };

    if let Err(err) = site.update_sso_settings(Some(sanitized)).await {
        error!(%err, "Failed to update SSO configuration");
        return Ok(
            ResponseBuilder::internal_server_error().body("Failed to update SSO configuration")
        );
    }

    Ok(ResponseBuilder::no_content().empty())
}

#[cfg(test)]
mod tests;

#[utoipa::path(
    get,
    path = "/oauth2",
    tag = "security",
    responses((status = 200, description = "Current OAuth2 configuration", body = OAuth2SettingsResponse)),
    security(("session" = []))
)]
#[instrument(skip(auth, site), fields(project_module = "Security"))]
pub async fn get_oauth2_settings(
    auth: Authentication,
    State(site): State<Pkgly>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    let security = site.security_settings();
    let settings = security.oauth2.unwrap_or_else(OAuth2Settings::default);
    let response = build_oauth2_response(&settings);
    Ok(ResponseBuilder::ok().json(&response))
}

/// Return discovered URLs for an administrator to review before saving.
#[utoipa::path(
    post,
    path = "/oauth2/discover",
    tag = "security",
    request_body = OidcDiscoveryRequest,
    responses(
        (status = 200, description = "Discovered provider endpoints", body = OAuth2GenericEndpoints),
        (status = 400, description = "Invalid issuer or client authentication method"),
        (status = 403, description = "Administrator session required"),
        (status = 502, description = "Could not use issuer metadata"),
    ),
    security(("session" = []))
)]
#[instrument(skip(auth, request), fields(project_module = "Security"))]
async fn discover_oauth2_endpoints(
    auth: OnlySessionAllowedAuthentication,
    Json(request): Json<OidcDiscoveryRequest>,
) -> Response {
    if !auth.admin {
        return ResponseBuilder::forbidden().body("Administrator permissions required");
    }

    let issuer = request.issuer.trim();
    if let Err(message) = validate_oidc_issuer(issuer) {
        return ResponseBuilder::bad_request().body(message);
    }
    let auth_method = request.token_endpoint_auth_method.as_str();
    if !matches!(auth_method, "client_secret_basic" | "client_secret_post") {
        return ResponseBuilder::bad_request()
            .body("Unsupported OIDC client authentication method");
    }

    match discover_oidc_endpoints(issuer, auth_method).await {
        Ok(endpoints) => ResponseBuilder::ok().json(&endpoints),
        Err(message) => ResponseBuilder::default()
            .status(http::StatusCode::BAD_GATEWAY)
            .body(message),
    }
}

#[utoipa::path(
    put,
    path = "/oauth2",
    tag = "security",
    request_body = OAuth2SettingsRequest,
    responses((status = 204, description = "OAuth2 configuration updated")),
    security(("session" = []))
)]
#[instrument(skip(auth, site, settings), fields(project_module = "Security"))]
pub async fn update_oauth2_settings(
    auth: Authentication,
    State(site): State<Pkgly>,
    Json(settings): Json<OAuth2SettingsRequest>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    let current = site.oauth2_settings_raw();
    let merged = match merge_oauth2_settings(current.as_ref(), settings) {
        Ok(settings) => settings,
        Err(err) => {
            error!(%err, "Invalid OAuth2 configuration submitted");
            return Ok(ResponseBuilder::bad_request().body(err));
        }
    };

    if let Err(err) = site.update_oauth2_settings(Some(merged)).await {
        error!(%err, "Failed to update OAuth2 configuration");
        return Ok(
            ResponseBuilder::internal_server_error().body("Failed to update OAuth2 configuration")
        );
    }

    Ok(ResponseBuilder::no_content().empty())
}

#[utoipa::path(
    get,
    path = "/password-rules",
    tag = "security",
    responses(
        (status = 200, description = "Current password rules configuration", body = Option<PasswordRules>)
    ),
    security(("session" = []))
)]
#[instrument(skip(auth, site), fields(project_module = "Security"))]
pub async fn get_password_rules(
    auth: Authentication,
    State(site): State<Pkgly>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    let rules = site.security_settings().password_rules;
    Ok(ResponseBuilder::ok().json(&rules))
}

#[utoipa::path(
    put,
    path = "/password-rules",
    tag = "security",
    request_body = Option<PasswordRules>,
    responses(
        (status = 204, description = "Password rules updated"),
        (status = 400, description = "Invalid rules configuration"),
        (status = 403, description = "Administrator permissions required"),
        (status = 500, description = "Failed to update password rules")
    ),
    security(("session" = []))
)]
#[instrument(skip(auth, site), fields(project_module = "Security"))]
pub async fn update_password_rules(
    auth: Authentication,
    State(site): State<Pkgly>,
    Json(rules): Json<Option<PasswordRules>>,
) -> Result<Response, InternalError> {
    if !auth.is_admin_or_system_manager() {
        return Ok(ResponseBuilder::forbidden().body("Administrator permissions required"));
    }

    if let Some(ref rules) = rules {
        if rules.min_length == 0
            && !rules.require_uppercase
            && !rules.require_lowercase
            && !rules.require_number
            && !rules.require_symbol
        {
            return Ok(ResponseBuilder::bad_request()
                .body("Password rules must have at least one constraint"));
        }
    }

    if let Err(err) = site.update_password_rules(rules).await {
        error!(%err, "Failed to update password rules");
        return Ok(ResponseBuilder::internal_server_error().body("Failed to update password rules"));
    }

    Ok(ResponseBuilder::no_content().empty())
}

fn merge_generic_settings(
    current: Option<&OAuth2Settings>,
    request: Option<Vec<GenericProviderRequest>>,
) -> Result<Vec<OAuth2GenericConfig>, String> {
    let Some(request) = request else {
        return Ok(current
            .map(|cfg| cfg.generic_providers.clone())
            .unwrap_or_default());
    };
    request
        .into_iter()
        .map(|req| {
            let mut config = req.config;
            let saved = current
                .and_then(|cfg| cfg.generic_providers.iter().find(|old| old.id == config.id))
                .filter(|old| !old.client_secret.is_empty());
            config.client_secret = match (req.client_secret, saved) {
                (Some(secret), _) if secret.trim().is_empty() => {
                    return Err("OIDC client secret cannot be empty".into());
                }
                (Some(secret), _) => secret,
                (None, Some(old))
                    if generic_credential_binding(old) != generic_credential_binding(&config) =>
                {
                    return Err(
                        "Re-enter the OIDC client secret when the token URL, issuer, or client ID changes."
                            .into(),
                    );
                }
                (None, Some(old)) => old.client_secret.clone(),
                (None, None) => String::new(),
            };
            config.validate()?;
            Ok(config)
        })
        .collect()
}

fn generic_credential_binding(config: &OAuth2GenericConfig) -> (&str, &str, Option<&str>) {
    let token_url = config
        .endpoints
        .as_ref()
        .map(|endpoints| endpoints.token_url.as_str());
    (&config.issuer, &config.client_id, token_url)
}
