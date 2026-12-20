// ABOUTME: Defines validated Terraform provider coordinates and protocol payload types.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use semver::Version;
use serde::{Deserialize, Serialize};

/// Error returned when validating Terraform provider coordinates or versions.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerraformTypeError {
    #[error("invalid provider hostname: {0}")]
    InvalidHostname(String),
    #[error("invalid provider namespace: {0}")]
    InvalidNamespace(String),
    #[error("invalid provider type: {0}")]
    InvalidProviderType(String),
    #[error("invalid provider version: {0}")]
    InvalidVersion(String),
    #[error("invalid provider platform: {0}")]
    InvalidPlatform(String),
    #[error("invalid SHA-256 digest: {0}")]
    InvalidHash(String),
}

/// Normalizes and validates a DNS hostname for a Terraform registry or mirror.
/// Rejects schemes, paths, ports, credentials, empty labels, and traversal characters.
pub fn normalize_hostname(raw: &str) -> Result<String, TerraformTypeError> {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(TerraformTypeError::InvalidHostname(raw.to_string()));
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('@')
        || trimmed.contains('%')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains(' ')
        || trimmed.contains("..")
    {
        return Err(TerraformTypeError::InvalidHostname(raw.to_string()));
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(TerraformTypeError::InvalidHostname(raw.to_string()));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(TerraformTypeError::InvalidHostname(raw.to_string()));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(TerraformTypeError::InvalidHostname(raw.to_string()));
        }
    }
    Ok(trimmed)
}

fn validate_provider_segment(raw: &str) -> Option<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 64 {
        return None;
    }
    if normalized.starts_with('-') || normalized.ends_with('-') {
        return None;
    }
    if !normalized
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(normalized)
}

fn validate_platform_segment(raw: &str) -> Option<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 32 {
        return None;
    }
    if !normalized
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    Some(normalized)
}

/// Parses a Terraform semantic version without a leading `v` prefix.
pub fn parse_provider_version(raw: &str) -> Result<Version, TerraformTypeError> {
    if raw.is_empty() || raw.starts_with('v') || raw.starts_with('V') {
        return Err(TerraformTypeError::InvalidVersion(raw.to_string()));
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains('%') || raw.contains("..") {
        return Err(TerraformTypeError::InvalidVersion(raw.to_string()));
    }
    Version::parse(raw).map_err(|_| TerraformTypeError::InvalidVersion(raw.to_string()))
}

/// Validated Terraform provider source address (`hostname/namespace/type`).
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct ProviderAddress {
    pub hostname: String,
    pub namespace: String,
    #[serde(rename = "type")]
    pub provider_type: String,
}

impl ProviderAddress {
    /// Creates a normalized, validated provider address.
    pub fn new(
        hostname: &str,
        namespace: &str,
        provider_type: &str,
    ) -> Result<Self, TerraformTypeError> {
        let hostname = normalize_hostname(hostname)?;
        let namespace = validate_provider_segment(namespace)
            .ok_or_else(|| TerraformTypeError::InvalidNamespace(namespace.to_string()))?;
        let provider_type = validate_provider_segment(provider_type)
            .ok_or_else(|| TerraformTypeError::InvalidProviderType(provider_type.to_string()))?;
        Ok(Self {
            hostname,
            namespace,
            provider_type,
        })
    }

    /// Returns the canonical project key (`{hostname}/{namespace}/{type}`).
    pub fn project_key(&self) -> String {
        format!(
            "{}/{}/{}",
            self.hostname, self.namespace, self.provider_type
        )
    }
}

/// Validated operating system and CPU architecture pair.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct ProviderPlatform {
    pub os: String,
    pub arch: String,
}

impl ProviderPlatform {
    /// Creates a normalized, validated provider platform.
    pub fn new(os: &str, arch: &str) -> Result<Self, TerraformTypeError> {
        let os = validate_platform_segment(os)
            .ok_or_else(|| TerraformTypeError::InvalidPlatform(format!("{os}_{arch}")))?;
        let arch = validate_platform_segment(arch)
            .ok_or_else(|| TerraformTypeError::InvalidPlatform(format!("{os}_{arch}")))?;
        Ok(Self { os, arch })
    }

    /// Returns `{os}_{arch}`.
    pub fn key(&self) -> String {
        build_platform(&self.os, &self.arch)
    }
}

/// Returns the canonical platform identifier (`{os}_{arch}`).
pub fn build_platform(os: &str, arch: &str) -> String {
    format!("{os}_{arch}")
}

/// Returns the canonical provider archive filename.
pub fn provider_filename(provider: &str, version: &Version, platform: &str) -> String {
    format!("terraform-provider-{provider}_{version}_{platform}.zip")
}

/// Returns the expected executable filename inside a provider ZIP archive.
pub fn provider_executable_name(provider: &str, version: &Version, os: &str) -> String {
    if os.eq_ignore_ascii_case("windows") {
        format!("terraform-provider-{provider}_v{version}.exe")
    } else {
        format!("terraform-provider-{provider}_v{version}")
    }
}

/// Validates a 64-character hex SHA-256 string and returns a mirror `zh:` hash.
pub fn mirror_hash(sha256: &str) -> Option<String> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("zh:{}", sha256.to_ascii_lowercase()))
}

/// Validates and normalizes a lowercase 64-character hex SHA-256 string.
pub fn normalize_sha256_hex(raw: &str) -> Option<String> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

/// Public GPG key entry returned by the Terraform Provider Registry protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GpgPublicKey {
    pub key_id: String,
    pub ascii_armor: String,
}

/// Wrapper for signing keys in registry download responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegistrySigningKeys {
    pub gpg_public_keys: Vec<GpgPublicKey>,
}

/// Per-platform archive metadata persisted inside a provider release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderPlatformMetadata {
    pub os: String,
    pub arch: String,
    pub filename: String,
    pub shasum: String,
    pub size: u64,
}

/// Persisted release metadata stored in `release.json` and `VersionData::extra`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderReleaseMetadata {
    pub address: ProviderAddress,
    pub version: String,
    pub protocols: Vec<String>,
    pub platforms: BTreeMap<String, ProviderPlatformMetadata>,
    pub signing_keys: Vec<GpgPublicKey>,
}

/// Summary of a provider version with supported protocols and platforms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderVersion {
    pub version: String,
    pub protocols: Vec<String>,
    pub platforms: Vec<ProviderPlatform>,
}

/// Response payload for Terraform Network Mirror `index.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorIndex {
    pub versions: BTreeMap<String, BTreeMap<String, String>>,
}

/// Response payload for Terraform Network Mirror `{version}.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorVersion {
    pub archives: BTreeMap<String, MirrorArchive>,
}

/// Single platform archive entry inside a mirror version response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorArchive {
    pub url: String,
    pub hashes: Vec<String>,
}

/// Response payload for Terraform Registry `versions` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryVersionsResponse {
    pub versions: Vec<ProviderVersion>,
}

/// Response payload for Terraform Registry `download/{os}/{arch}` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryDownloadResponse {
    pub protocols: Vec<String>,
    pub os: String,
    pub arch: String,
    pub filename: String,
    pub download_url: String,
    pub shasum: String,
    pub shasums_url: String,
    pub shasums_signature_url: String,
    pub signing_keys: RegistrySigningKeys,
}
