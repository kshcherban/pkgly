// ABOUTME: Defines validated Ansible Galaxy coordinates, artifact metadata, and local URL helpers.
// ABOUTME: Keeps role and collection identities and storage paths separate.

use http::HeaderMap;
use schemars::JsonSchema;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::Pkgly;

/// Ansible artifact family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnsibleKind {
    Collection,
    Role,
}

impl AnsibleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Role => "role",
        }
    }
}

/// Errors returned while validating Ansible coordinates or versions.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnsibleTypeError {
    #[error("invalid collection namespace: {0}")]
    InvalidNamespace(String),
    #[error("invalid collection name: {0}")]
    InvalidName(String),
    #[error("invalid role namespace or name: {0}")]
    InvalidRoleName(String),
    #[error("invalid version: {0}")]
    InvalidVersion(String),
    #[error("invalid SHA-256 digest: {0}")]
    InvalidHash(String),
    #[error("unsafe path: {0}")]
    UnsafePath(String),
}

/// Validated collection coordinate (`namespace`, `name`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CollectionCoordinate {
    pub namespace: String,
    pub name: String,
}

impl CollectionCoordinate {
    pub fn new(namespace: &str, name: &str) -> Result<Self, AnsibleTypeError> {
        Ok(Self {
            namespace: validate_collection_segment(namespace, true)
                .ok_or_else(|| AnsibleTypeError::InvalidNamespace(namespace.to_string()))?,
            name: validate_collection_segment(name, false)
                .ok_or_else(|| AnsibleTypeError::InvalidName(name.to_string()))?,
        })
    }

    pub fn project_key(&self) -> String {
        format!("collection:{}.{}", self.namespace, self.name)
    }

    pub fn project_path(&self) -> String {
        format!("collections/{}/{}/", self.namespace, self.name)
    }

    pub fn filename(&self, version: &str) -> String {
        format!("{}-{}-{version}.tar.gz", self.namespace, self.name)
    }

    pub fn storage_path(&self, version: &str) -> String {
        format!(
            "collections/{}/{}/{}",
            self.namespace,
            self.name,
            self.filename(version)
        )
    }
}

/// Validated role coordinate (`namespace`, `name`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoleCoordinate {
    pub namespace: String,
    pub name: String,
}

impl RoleCoordinate {
    pub fn new(namespace: &str, name: &str) -> Result<Self, AnsibleTypeError> {
        Ok(Self {
            namespace: validate_role_segment(namespace)?,
            name: validate_role_segment(name)?,
        })
    }

    pub fn project_key(&self) -> String {
        format!("role:{}.{}", self.namespace, self.name)
    }

    pub fn project_path(&self) -> String {
        format!("roles/{}/{}/", self.namespace, self.name)
    }

    pub fn filename(&self, version: &str) -> String {
        format!("{version}.tar.gz")
    }

    pub fn storage_path(&self, version: &str) -> String {
        format!(
            "roles/{}/{}/{}",
            self.namespace,
            self.name,
            self.filename(version)
        )
    }
}

/// Metadata stored inside `VersionData::extra` for roles and collections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnsibleArtifactMetadata {
    Collection {
        namespace: String,
        name: String,
        version: String,
        filename: String,
        sha256: String,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata_sha256: Option<String>,
        collection_info: Value,
    },
    Role {
        namespace: String,
        name: String,
        version: String,
        filename: String,
        sha256: String,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dependencies: Option<Value>,
    },
}

impl AnsibleArtifactMetadata {
    pub fn kind(&self) -> AnsibleKind {
        match self {
            Self::Collection { .. } => AnsibleKind::Collection,
            Self::Role { .. } => AnsibleKind::Role,
        }
    }

    pub fn namespace(&self) -> &str {
        match self {
            Self::Collection { namespace, .. } | Self::Role { namespace, .. } => namespace,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Collection { name, .. } | Self::Role { name, .. } => name,
        }
    }

    pub fn version(&self) -> &str {
        match self {
            Self::Collection { version, .. } | Self::Role { version, .. } => version,
        }
    }

    pub fn filename(&self) -> &str {
        match self {
            Self::Collection { filename, .. } | Self::Role { filename, .. } => filename,
        }
    }

    pub fn sha256(&self) -> &str {
        match self {
            Self::Collection { sha256, .. } | Self::Role { sha256, .. } => sha256,
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            Self::Collection { size, .. } | Self::Role { size, .. } => *size,
        }
    }

    pub fn project_key(&self) -> String {
        match self {
            Self::Collection {
                namespace, name, ..
            } => format!("collection:{namespace}.{name}"),
            Self::Role {
                namespace, name, ..
            } => format!("role:{namespace}.{name}"),
        }
    }
}

/// Validates a collection namespace or name segment.
pub fn validate_collection_segment(value: &str, namespace: bool) -> Option<String> {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 64 {
        return None;
    }
    if !normalized
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    if normalized.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let _ = namespace;
    Some(normalized)
}

fn validate_role_segment(value: &str) -> Result<String, AnsibleTypeError> {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.len() > 128
        || matches!(normalized.as_str(), "." | "..")
        || normalized.contains('.')
        || !normalized
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(AnsibleTypeError::InvalidRoleName(value.to_string()));
    }
    Ok(normalized)
}

/// Parses a strict semantic collection version without a leading `v`.
pub fn parse_collection_version(raw: &str) -> Result<Version, AnsibleTypeError> {
    if raw.is_empty()
        || raw.starts_with('v')
        || raw.starts_with('V')
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('%')
        || raw.contains("..")
        || raw.chars().any(char::is_whitespace)
    {
        return Err(AnsibleTypeError::InvalidVersion(raw.to_string()));
    }
    Version::parse(raw).map_err(|_| AnsibleTypeError::InvalidVersion(raw.to_string()))
}

/// Validates a role version label (git tag style).
pub fn parse_role_version(raw: &str) -> Result<String, AnsibleTypeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('%')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_whitespace)
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    {
        return Err(AnsibleTypeError::InvalidVersion(raw.to_string()));
    }
    Ok(trimmed.to_string())
}

/// Validates and normalizes a 64-character hex SHA-256 string.
pub fn normalize_sha256(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

const PATH_SEGMENT_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Percent-encodes a single URL path segment.
pub fn encode_segment(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, PATH_SEGMENT_SET).to_string()
}

/// Parses `<namespace>-<name>-<version>.tar.gz` collection artifact filenames.
pub fn parse_collection_filename(filename: &str) -> Option<(CollectionCoordinate, String)> {
    let base = filename.strip_suffix(".tar.gz")?;
    let mut parts = base.splitn(3, '-');
    let namespace = parts.next()?;
    let name = parts.next()?;
    let version = parts.next()?;
    if version.is_empty() {
        return None;
    }
    let coord = CollectionCoordinate::new(namespace, name).ok()?;
    parse_collection_version(version).ok()?;
    Some((coord, version.to_string()))
}

/// Builds the canonical external repository base URL (`https://host/repositories/storage/repo`).
pub fn external_repository_base(
    site: &Pkgly,
    headers: &HeaderMap,
    storage_name: &str,
    repository_name: &str,
) -> String {
    let instance = site.inner.instance.lock();
    let host_header = headers
        .get("x-forwarded-host")
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            headers
                .get(http::header::HOST)
                .and_then(|value| value.to_str().ok())
        });
    let base = if !instance.app_url.trim().is_empty() {
        instance.app_url.trim_end_matches('/').to_string()
    } else if let Some(host) = host_header {
        let scheme = headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_else(|| if instance.is_https { "https" } else { "http" });
        format!("{scheme}://{host}")
    } else {
        let scheme = if instance.is_https { "https" } else { "http" };
        format!("{scheme}://localhost:6742")
    };
    format!(
        "{base}/repositories/{}/{}",
        encode_segment(storage_name),
        encode_segment(repository_name)
    )
}

/// Collection metadata URL.
pub fn collection_url(base: &str, coord: &CollectionCoordinate) -> String {
    format!(
        "{base}/api/v3/collections/{}/{}/",
        encode_segment(&coord.namespace),
        encode_segment(&coord.name)
    )
}

/// Collection versions collection URL.
pub fn collection_versions_url(base: &str, coord: &CollectionCoordinate) -> String {
    format!("{}versions/", collection_url(base, coord))
}

/// Collection version metadata URL.
pub fn collection_version_url(base: &str, coord: &CollectionCoordinate, version: &str) -> String {
    format!(
        "{}versions/{}/",
        collection_url(base, coord),
        encode_segment(version)
    )
}

/// Local collection archive download URL.
pub fn collection_download_url(base: &str, coord: &CollectionCoordinate, version: &str) -> String {
    format!(
        "{base}/api/v3/collections/artifacts/{}/{}/{}.tar.gz",
        encode_segment(&coord.namespace),
        encode_segment(&coord.name),
        encode_segment(version)
    )
}

/// Local role archive download URL.
pub fn role_download_url(base: &str, coord: &RoleCoordinate, version: &str) -> String {
    format!(
        "{base}/api/v1/roles/artifacts/{}/{}/{}.tar.gz",
        encode_segment(&coord.namespace),
        encode_segment(&coord.name),
        encode_segment(version)
    )
}

/// Proxy collection cache path.
pub fn proxy_collection_cache_path(coord: &CollectionCoordinate, version: &str) -> String {
    format!(
        "ansible-proxy-cache/collections/{}/{}/{}",
        coord.namespace,
        coord.name,
        coord.filename(version)
    )
}

/// Proxy role cache path.
pub fn proxy_role_cache_path(coord: &RoleCoordinate, version: &str) -> String {
    format!(
        "ansible-proxy-cache/roles/{}/{}/{}.tar.gz",
        coord.namespace, coord.name, version
    )
}
