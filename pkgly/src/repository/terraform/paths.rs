// ABOUTME: Parses Terraform mirror and registry paths and constructs storage keys.
// ABOUTME: Rejects path traversal, encoded separators, and invalid coordinates.

use semver::Version;

use super::types::{
    ProviderAddress, ProviderPlatform, TerraformTypeError, build_platform, normalize_hostname,
    parse_provider_version, provider_filename,
};

/// Parsed Terraform repository request path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerraformRequest {
    MirrorIndex(ProviderAddress),
    MirrorVersion(ProviderAddress, Version),
    MirrorDownload(ProviderAddress, Version, ProviderPlatform),
    RegistryVersions {
        namespace: String,
        provider_type: String,
    },
    RegistryDownload {
        namespace: String,
        provider_type: String,
        version: Version,
        platform: ProviderPlatform,
    },
    RegistryArchive {
        namespace: String,
        provider_type: String,
        version: Version,
        platform: ProviderPlatform,
    },
    RegistryShasums {
        namespace: String,
        provider_type: String,
        version: Version,
    },
    RegistrySignature {
        namespace: String,
        provider_type: String,
        version: Version,
    },
    Upload,
}

/// Errors returned while parsing a Terraform request path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerraformPathError {
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error(transparent)]
    InvalidCoordinate(#[from] TerraformTypeError),
}

fn reject_unsafe_raw_path(raw: &str) -> Result<(), TerraformPathError> {
    let lower = raw.to_ascii_lowercase();
    if raw.contains('\\')
        || raw.contains('\0')
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%2e%2e")
    {
        return Err(TerraformPathError::InvalidPath(
            "path contains forbidden characters or encoded separators".to_string(),
        ));
    }
    Ok(())
}

/// Parses a repository-relative Terraform HTTP path into a typed request.
pub fn parse_terraform_request(raw_path: &str) -> Result<TerraformRequest, TerraformPathError> {
    reject_unsafe_raw_path(raw_path)?;
    let trimmed = raw_path.trim_matches('/');
    if trimmed.is_empty() {
        return Err(TerraformPathError::NotFound("empty path".to_string()));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(TerraformPathError::InvalidPath(
            "path contains traversal or empty segment".to_string(),
        ));
    }

    if segments == ["upload"] {
        return Ok(TerraformRequest::Upload);
    }

    if segments.starts_with(&["v1", "providers"]) {
        return parse_registry_request(&segments[2..]);
    }

    parse_mirror_request(&segments)
}

fn parse_registry_request(segments: &[&str]) -> Result<TerraformRequest, TerraformPathError> {
    match segments {
        [namespace, provider_type, "versions"] => {
            let addr = ProviderAddress::new("local", namespace, provider_type)?;
            Ok(TerraformRequest::RegistryVersions {
                namespace: addr.namespace,
                provider_type: addr.provider_type,
            })
        }
        [namespace, provider_type, version_str, "download", os, arch] => {
            let addr = ProviderAddress::new("local", namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            let platform = ProviderPlatform::new(os, arch)?;
            Ok(TerraformRequest::RegistryDownload {
                namespace: addr.namespace,
                provider_type: addr.provider_type,
                version,
                platform,
            })
        }
        [namespace, provider_type, version_str, "archives", os, arch] => {
            let addr = ProviderAddress::new("local", namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            let platform = ProviderPlatform::new(os, arch)?;
            Ok(TerraformRequest::RegistryArchive {
                namespace: addr.namespace,
                provider_type: addr.provider_type,
                version,
                platform,
            })
        }
        [namespace, provider_type, version_str, "SHA256SUMS"] => {
            let addr = ProviderAddress::new("local", namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            Ok(TerraformRequest::RegistryShasums {
                namespace: addr.namespace,
                provider_type: addr.provider_type,
                version,
            })
        }
        [namespace, provider_type, version_str, "SHA256SUMS.sig"] => {
            let addr = ProviderAddress::new("local", namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            Ok(TerraformRequest::RegistrySignature {
                namespace: addr.namespace,
                provider_type: addr.provider_type,
                version,
            })
        }
        _ => Err(TerraformPathError::NotFound(
            "unknown Terraform registry endpoint".to_string(),
        )),
    }
}

fn parse_mirror_request(segments: &[&str]) -> Result<TerraformRequest, TerraformPathError> {
    match segments {
        [hostname, namespace, provider_type, "index.json"] => {
            let addr = ProviderAddress::new(hostname, namespace, provider_type)?;
            Ok(TerraformRequest::MirrorIndex(addr))
        }
        [hostname, namespace, provider_type, file] if file.ends_with(".json") => {
            let version_str = file.trim_end_matches(".json");
            let addr = ProviderAddress::new(hostname, namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            Ok(TerraformRequest::MirrorVersion(addr, version))
        }
        [
            hostname,
            namespace,
            provider_type,
            version_str,
            "download",
            os,
            arch,
        ] => {
            let addr = ProviderAddress::new(hostname, namespace, provider_type)?;
            let version = parse_provider_version(version_str)?;
            let platform = ProviderPlatform::new(os, arch)?;
            Ok(TerraformRequest::MirrorDownload(addr, version, platform))
        }
        _ => Err(TerraformPathError::NotFound(
            "unknown Terraform mirror endpoint".to_string(),
        )),
    }
}

/// Returns `providers/{hostname}/{namespace}/{type}/{version}`.
pub fn provider_release_dir(address: &ProviderAddress, version: &Version) -> String {
    format!(
        "providers/{}/{}/{}/{}",
        address.hostname, address.namespace, address.provider_type, version
    )
}

/// Returns the storage path for a provider ZIP archive.
pub fn provider_archive_storage_path(
    address: &ProviderAddress,
    version: &Version,
    os: &str,
    arch: &str,
) -> String {
    let platform = build_platform(os, arch);
    let filename = provider_filename(&address.provider_type, version, &platform);
    format!("{}/{filename}", provider_release_dir(address, version))
}

/// Returns the storage path for `SHA256SUMS`.
pub fn provider_shasums_path(address: &ProviderAddress, version: &Version) -> String {
    format!("{}/SHA256SUMS", provider_release_dir(address, version))
}

/// Returns the storage path for `SHA256SUMS.sig`.
pub fn provider_signature_path(address: &ProviderAddress, version: &Version) -> String {
    format!("{}/SHA256SUMS.sig", provider_release_dir(address, version))
}

/// Returns the storage path for `signing-key.asc`.
pub fn provider_signing_key_path(address: &ProviderAddress, version: &Version) -> String {
    format!("{}/signing-key.asc", provider_release_dir(address, version))
}

/// Returns the storage path for persisted `release.json`.
pub fn provider_metadata_storage_path(address: &ProviderAddress, version: &Version) -> String {
    format!("{}/release.json", provider_release_dir(address, version))
}

/// Returns the proxy cache path for upstream service discovery metadata.
pub fn proxy_cache_discovery_path(hostname: &str) -> String {
    let host = normalize_hostname(hostname).unwrap_or_else(|_| hostname.to_ascii_lowercase());
    format!("terraform-proxy-cache/{host}/discovery.json")
}

/// Returns the proxy cache path for upstream provider versions list.
pub fn proxy_cache_versions_path(address: &ProviderAddress) -> String {
    format!(
        "terraform-proxy-cache/{}/{}/{}/versions.json",
        address.hostname, address.namespace, address.provider_type
    )
}

/// Returns the proxy cache path for upstream platform package metadata.
pub fn proxy_cache_package_path(
    address: &ProviderAddress,
    version: &Version,
    os: &str,
    arch: &str,
) -> String {
    let platform = build_platform(os, arch);
    format!(
        "terraform-proxy-cache/{}/{}/{}/{}/{platform}.json",
        address.hostname, address.namespace, address.provider_type, version
    )
}

/// Extracts `(hostname, namespace, type, version)` from a `providers/...` release path.
pub fn parse_provider_release_from_storage_path(path: &str) -> Option<(ProviderAddress, Version)> {
    let trimmed = path.trim_matches('/');
    let mut parts = trimmed.split('/');
    if parts.next()? != "providers" {
        return None;
    }
    let hostname = parts.next()?;
    let namespace = parts.next()?;
    let provider_type = parts.next()?;
    let version_str = parts.next()?;
    let address = ProviderAddress::new(hostname, namespace, provider_type).ok()?;
    let version = parse_provider_version(version_str).ok()?;
    Some((address, version))
}
