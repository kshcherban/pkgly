// ABOUTME: Defines Ansible Galaxy repository configuration types and validation.
// ABOUTME: Supports hosted overwrite policy and validated upstream Galaxy proxy routes.

use nr_core::repository::{
    config::{ConfigDescription, RepositoryConfigError, RepositoryConfigType},
    proxy_url::ProxyURL,
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default official Galaxy API base URL.
pub const DEFAULT_GALAXY_URL: &str = "https://galaxy.ansible.com/api/";
/// Default metadata cache TTL in seconds (1 hour).
pub const DEFAULT_METADATA_CACHE_TTL: u64 = 3600;

/// Tagged configuration for an Ansible repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "config")]
pub enum AnsibleRepositoryConfig {
    Hosted(AnsibleHostedConfig),
    Proxy(AnsibleProxyConfig),
}

impl Default for AnsibleRepositoryConfig {
    fn default() -> Self {
        Self::Hosted(AnsibleHostedConfig::default())
    }
}

/// Configuration for a hosted Ansible Galaxy repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
pub struct AnsibleHostedConfig {
    /// Replace an existing role or collection version when true.
    #[serde(default)]
    pub overwrite: bool,
}

/// Configuration for an Ansible Galaxy proxy repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnsibleProxyConfig {
    #[serde(default = "default_proxy_routes")]
    pub routes: Vec<AnsibleProxyRoute>,
    #[serde(default)]
    pub metadata_cache_ttl: Option<u64>,
}

fn default_proxy_routes() -> Vec<AnsibleProxyRoute> {
    ProxyURL::try_from(DEFAULT_GALAXY_URL.to_string())
        .map(|url| {
            vec![AnsibleProxyRoute {
                url,
                name: Some("Ansible Galaxy".to_string()),
            }]
        })
        .unwrap_or_default()
}

impl Default for AnsibleProxyConfig {
    fn default() -> Self {
        Self {
            routes: default_proxy_routes(),
            metadata_cache_ttl: Some(DEFAULT_METADATA_CACHE_TTL),
        }
    }
}

impl AnsibleProxyConfig {
    /// Returns the configured metadata cache TTL in seconds.
    pub fn metadata_cache_ttl_secs(&self) -> u64 {
        self.metadata_cache_ttl
            .unwrap_or(DEFAULT_METADATA_CACHE_TTL)
    }
}

/// Upstream Galaxy route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnsibleProxyRoute {
    pub url: ProxyURL,
    #[serde(default)]
    pub name: Option<String>,
}

/// Repository config type registration for Ansible repositories.
#[derive(Debug, Clone, Default)]
pub struct AnsibleRepositoryConfigType;

impl RepositoryConfigType for AnsibleRepositoryConfigType {
    fn get_type(&self) -> &'static str {
        "ansible"
    }

    fn get_type_static() -> &'static str
    where
        Self: Sized,
    {
        "ansible"
    }

    fn schema(&self) -> Option<schemars::Schema> {
        Some(schema_for!(AnsibleRepositoryConfig))
    }

    fn validate_config(&self, config: Value) -> Result<(), RepositoryConfigError> {
        let parsed: AnsibleRepositoryConfig =
            serde_json::from_value(config).map_err(RepositoryConfigError::SerdeError)?;
        match parsed {
            AnsibleRepositoryConfig::Hosted(_) => Ok(()),
            AnsibleRepositoryConfig::Proxy(proxy) => validate_proxy_config(&proxy),
        }
    }

    fn validate_change(&self, _old: Value, new: Value) -> Result<(), RepositoryConfigError> {
        self.validate_config(new)
    }

    fn default(&self) -> Result<Value, RepositoryConfigError> {
        Ok(serde_json::to_value(AnsibleRepositoryConfig::default())?)
    }

    fn get_description(&self) -> ConfigDescription {
        ConfigDescription {
            name: "Ansible Repository Config",
            description: Some(
                "Configures a hosted or proxy Ansible Galaxy repository for roles and collections.",
            ),
            documentation_link: Some("https://pkgly.kingtux.dev/repositoryTypes/ansible/"),
            ..Default::default()
        }
    }
}

fn validate_proxy_config(config: &AnsibleProxyConfig) -> Result<(), RepositoryConfigError> {
    if config.routes.is_empty() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Ansible proxy configuration must have at least one route",
        ));
    }

    for route in &config.routes {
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
        RepositoryConfigError::InvalidConfig("Ansible proxy route has invalid URL format")
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(RepositoryConfigError::InvalidConfig(
            "Ansible proxy route URLs must use http or https",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Ansible proxy route URL must include a host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Ansible proxy route URLs must not contain embedded credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(RepositoryConfigError::InvalidConfig(
            "Ansible proxy route URLs must not contain query strings or fragments",
        ));
    }
    Ok(())
}
