// ABOUTME: Defines Terraform repository configuration types and validation rules.
// ABOUTME: Supports hosted hostname configuration and validated HTTPS proxy routes.

use ahash::{HashSet, HashSetExt};
use nr_core::repository::{
    config::{ConfigDescription, RepositoryConfigError, RepositoryConfigType},
    proxy_url::ProxyURL,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::normalize_hostname;

/// Default official Terraform registry hostname.
pub const DEFAULT_REGISTRY_HOSTNAME: &str = "registry.terraform.io";
/// Default official Terraform registry URL.
pub const DEFAULT_REGISTRY_URL: &str = "https://registry.terraform.io";
/// Default metadata cache TTL in seconds (1 hour).
pub const DEFAULT_METADATA_CACHE_TTL: u64 = 3600;

/// Tagged configuration for a Terraform repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "config")]
pub enum TerraformRepositoryConfig {
    Hosted(TerraformHostedConfig),
    Proxy(TerraformProxyConfig),
}

impl Default for TerraformRepositoryConfig {
    fn default() -> Self {
        Self::Hosted(TerraformHostedConfig::default())
    }
}

/// Configuration for a hosted Terraform provider repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
pub struct TerraformHostedConfig {
    /// Provider source hostname advertised in mirror and discovery endpoints.
    #[serde(default)]
    pub hostname: Option<String>,
}

impl TerraformHostedConfig {
    /// Resolves the normalized hostname from explicit config or falls back to `app_url`.
    pub fn resolved_hostname(&self, app_url: Option<&str>) -> Option<String> {
        if let Some(raw) = self.hostname.as_deref()
            && !raw.trim().is_empty()
        {
            return normalize_hostname(raw).ok();
        }
        let app_url = app_url?.trim();
        if app_url.is_empty() {
            return None;
        }
        let parsed = url::Url::parse(app_url).ok()?;
        normalize_hostname(parsed.host_str()?).ok()
    }
}

/// Configuration for a Terraform proxy repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerraformProxyConfig {
    #[serde(default)]
    pub routes: Vec<TerraformProxyRoute>,
    #[serde(default)]
    pub metadata_cache_ttl: Option<u64>,
}

impl Default for TerraformProxyConfig {
    fn default() -> Self {
        let routes = ProxyURL::try_from(DEFAULT_REGISTRY_URL.to_string())
            .map(|url| {
                vec![TerraformProxyRoute {
                    hostname: DEFAULT_REGISTRY_HOSTNAME.to_string(),
                    url,
                }]
            })
            .unwrap_or_default();
        Self {
            routes,
            metadata_cache_ttl: Some(DEFAULT_METADATA_CACHE_TTL),
        }
    }
}

impl TerraformProxyConfig {
    /// Returns the configured route matching an exact normalized hostname.
    pub fn route_for_hostname(&self, hostname: &str) -> Option<&TerraformProxyRoute> {
        let target = normalize_hostname(hostname).ok()?;
        self.routes
            .iter()
            .find(|route| normalize_hostname(&route.hostname).ok().as_deref() == Some(&target))
    }

    /// Returns the metadata cache TTL in seconds.
    pub fn metadata_cache_ttl_secs(&self) -> u64 {
        self.metadata_cache_ttl
            .unwrap_or(DEFAULT_METADATA_CACHE_TTL)
    }
}

/// Upstream registry route mapping a provider hostname to an HTTPS registry base URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerraformProxyRoute {
    pub hostname: String,
    pub url: ProxyURL,
}

/// Repository config type registration for Terraform repositories.
#[derive(Debug, Clone, Default)]
pub struct TerraformRepositoryConfigType;

impl RepositoryConfigType for TerraformRepositoryConfigType {
    fn get_type(&self) -> &'static str {
        "terraform"
    }

    fn get_type_static() -> &'static str
    where
        Self: Sized,
    {
        "terraform"
    }

    fn schema(&self) -> Option<schemars::Schema> {
        Some(schema_for!(TerraformRepositoryConfig))
    }

    fn validate_config(&self, config: Value) -> Result<(), RepositoryConfigError> {
        let parsed: TerraformRepositoryConfig =
            serde_json::from_value(config).map_err(RepositoryConfigError::SerdeError)?;

        match parsed {
            TerraformRepositoryConfig::Hosted(hosted) => validate_hosted_config(&hosted),
            TerraformRepositoryConfig::Proxy(proxy) => validate_proxy_config(&proxy),
        }
    }

    fn validate_change(&self, _old: Value, new: Value) -> Result<(), RepositoryConfigError> {
        self.validate_config(new)
    }

    fn default(&self) -> Result<Value, RepositoryConfigError> {
        Ok(serde_json::to_value(TerraformRepositoryConfig::default())?)
    }

    fn get_description(&self) -> ConfigDescription {
        ConfigDescription {
            name: "Terraform Repository Config",
            description: Some("Configures a hosted or proxy Terraform provider repository."),
            documentation_link: Some("https://pkgly.kingtux.dev/repositoryTypes/terraform/"),
            ..Default::default()
        }
    }
}

fn validate_hosted_config(config: &TerraformHostedConfig) -> Result<(), RepositoryConfigError> {
    if let Some(hostname) = config.hostname.as_deref()
        && !hostname.trim().is_empty()
    {
        normalize_hostname(hostname).map_err(|_| {
            RepositoryConfigError::InvalidConfig(
                "Terraform hosted hostname must be a valid DNS hostname without scheme or path",
            )
        })?;
    }
    Ok(())
}

fn validate_proxy_config(config: &TerraformProxyConfig) -> Result<(), RepositoryConfigError> {
    if config.routes.is_empty() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Terraform proxy configuration must have at least one route",
        ));
    }

    let mut seen_hostnames = HashSet::new();
    for route in &config.routes {
        let normalized_host = normalize_hostname(&route.hostname).map_err(|_| {
            RepositoryConfigError::InvalidConfig(
                "Terraform proxy route hostname must be a valid DNS hostname",
            )
        })?;
        if !seen_hostnames.insert(normalized_host) {
            return Err(RepositoryConfigError::InvalidConfig(
                "Terraform proxy routes must have unique hostnames",
            ));
        }
        validate_route_url(&route.url)?;
    }

    crate::utils::egress::validate_proxy_urls(config.routes.iter().map(|route| &route.url))
        .map_err(|_| {
            RepositoryConfigError::InvalidConfig("Proxy route URL is blocked by egress policy")
        })?;

    Ok(())
}

fn validate_route_url(proxy_url: &ProxyURL) -> Result<(), RepositoryConfigError> {
    let raw = proxy_url.as_str();
    let parsed = url::Url::parse(raw).map_err(|_| {
        RepositoryConfigError::InvalidConfig("Terraform proxy route has invalid URL format")
    })?;
    if parsed.scheme() != "https" {
        return Err(RepositoryConfigError::InvalidConfig(
            "Terraform proxy route URLs must use HTTPS",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Terraform proxy route URL must include a host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Terraform proxy route URLs must not contain embedded credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Terraform proxy route URLs must not contain query strings or fragments",
        ));
    }
    Ok(())
}
