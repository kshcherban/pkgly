// ABOUTME: Verifies Terraform provider checksum documents, detached OpenPGP signatures, and ZIP archives.
// ABOUTME: Uses the pure-Rust pgp crate without extracting or executing uploaded provider binaries.

use std::{collections::BTreeMap, fmt::Write as _, io::Cursor};

use pgp::{
    composed::{Deserializable, SignedPublicKey, StandaloneSignature},
    types::KeyDetails,
};
use semver::Version;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::types::{
    GpgPublicKey, ProviderPlatform, normalize_sha256_hex, parse_provider_version,
    provider_executable_name,
};

/// Errors produced during provider release integrity and signature verification.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerificationError {
    #[error("invalid SHA256SUMS document: {0}")]
    InvalidShasums(String),
    #[error("invalid provider archive filename: {0}")]
    InvalidFilename(String),
    #[error("invalid provider archive: {0}")]
    InvalidArchive(String),
    #[error("checksum mismatch for {filename}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        filename: String,
        expected: String,
        actual: String,
    },
    #[error("missing checksum entry for {0}")]
    MissingChecksum(String),
    #[error("invalid OpenPGP public key: {0}")]
    InvalidPublicKey(String),
    #[error("invalid detached OpenPGP signature: {0}")]
    InvalidSignature(String),
    #[error("signature verification failed: {0}")]
    SignatureMismatch(String),
}

/// Parsed components of a canonical provider archive filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArchiveFilename {
    pub provider_type: String,
    pub version: Version,
    pub platform: ProviderPlatform,
}

/// Parses `terraform-provider-{type}_{version}_{os}_{arch}.zip`.
pub fn parse_canonical_archive_filename(
    filename: &str,
) -> Result<ParsedArchiveFilename, VerificationError> {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(VerificationError::InvalidFilename(filename.to_string()));
    }
    let Some(stem) = filename
        .strip_prefix("terraform-provider-")
        .and_then(|s| s.strip_suffix(".zip"))
    else {
        return Err(VerificationError::InvalidFilename(filename.to_string()));
    };
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() != 4 {
        return Err(VerificationError::InvalidFilename(filename.to_string()));
    }
    let provider_type = parts[0].to_string();
    if provider_type.is_empty()
        || !provider_type
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(VerificationError::InvalidFilename(filename.to_string()));
    }
    let version = parse_provider_version(parts[1])
        .map_err(|_| VerificationError::InvalidFilename(filename.to_string()))?;
    let platform = ProviderPlatform::new(parts[2], parts[3])
        .map_err(|_| VerificationError::InvalidFilename(filename.to_string()))?;
    Ok(ParsedArchiveFilename {
        provider_type,
        version,
        platform,
    })
}

/// Parses a Terraform `SHA256SUMS` file and rejects malformed, duplicate, or unsafe entries.
pub fn parse_sha256sums(bytes: &[u8]) -> Result<BTreeMap<String, String>, VerificationError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| VerificationError::InvalidShasums("not valid UTF-8".to_string()))?;
    let mut entries = BTreeMap::new();

    for (line_no, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (raw_hash, raw_filename) = split_checksum_line(line).ok_or_else(|| {
            VerificationError::InvalidShasums(format!("malformed line {}", line_no + 1))
        })?;
        let hash = normalize_sha256_hex(raw_hash).ok_or_else(|| {
            VerificationError::InvalidShasums(format!("invalid SHA-256 on line {}", line_no + 1))
        })?;
        let filename = raw_filename.trim_start_matches('*');
        if filename.is_empty()
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains("..")
            || filename.contains('\0')
        {
            return Err(VerificationError::InvalidShasums(format!(
                "invalid filename on line {}",
                line_no + 1
            )));
        }
        if entries.contains_key(filename) {
            return Err(VerificationError::InvalidShasums(format!(
                "duplicate entry for {filename}"
            )));
        }
        entries.insert(filename.to_string(), hash);
    }

    if entries.is_empty() {
        return Err(VerificationError::InvalidShasums(
            "document contains no entries".to_string(),
        ));
    }

    Ok(entries)
}

fn split_checksum_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split_whitespace();
    let hash = parts.next()?;
    let filename = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some((hash, filename))
}

/// Validates ZIP structure, blocks traversal entries, checks the expected executable exists,
/// and returns the lowercase hex SHA-256 digest of the archive bytes.
#[cfg(test)]
pub fn validate_provider_zip(
    bytes: &[u8],
    provider_type: &str,
    version: &Version,
    os: &str,
) -> Result<String, VerificationError> {
    validate_zip_reader(Cursor::new(bytes), provider_type, version, os)?;
    Ok(sha256_hex(bytes))
}

pub(super) fn validate_zip_reader(
    reader: impl std::io::Read + std::io::Seek,
    provider_type: &str,
    version: &Version,
    os: &str,
) -> Result<(), VerificationError> {
    let mut archive = ZipArchive::new(reader)
        .map_err(|err| VerificationError::InvalidArchive(err.to_string()))?;
    let expected_exe = provider_executable_name(provider_type, version, os);
    let mut found_exe = false;

    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|err| VerificationError::InvalidArchive(err.to_string()))?;
        let name = entry.name();
        if name.starts_with('/')
            || name.contains('\\')
            || name.contains('\0')
            || name.split('/').any(|seg| seg == "..")
        {
            return Err(VerificationError::InvalidArchive(format!(
                "illegal entry path `{name}`"
            )));
        }
        let suffix = if os == "windows" { ".exe" } else { "" };
        let protocol_build = name
            .strip_suffix(suffix)
            .and_then(|stem| {
                stem.strip_prefix(expected_exe.strip_suffix(suffix).unwrap_or(&expected_exe))
            })
            .and_then(|rest| rest.strip_prefix("_x"))
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
        if !entry.is_dir() && (name == expected_exe || protocol_build) {
            found_exe = true;
        }
    }

    if !found_exe {
        return Err(VerificationError::InvalidArchive(format!(
            "missing expected executable `{expected_exe}`"
        )));
    }

    Ok(())
}

/// Computes lowercase hex SHA-256 of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Verifies a binary detached OpenPGP signature over `payload` against any of the supplied
/// ASCII-armored public keys. Returns the matching key's uppercase key ID and original armor.
pub fn verify_detached_signature_with_keys(
    payload: &[u8],
    signature_bytes: &[u8],
    armored_public_keys: &[String],
) -> Result<GpgPublicKey, VerificationError> {
    if armored_public_keys.is_empty() {
        return Err(VerificationError::InvalidPublicKey(
            "no public keys supplied".to_string(),
        ));
    }
    let signature = parse_detached_signature(signature_bytes)?;
    let mut last_err = None;
    let mut parsed_any = false;

    for armor in armored_public_keys {
        let (public_key, _headers) =
            match SignedPublicKey::from_armor_single(Cursor::new(armor.as_bytes())) {
                Ok(parsed) => parsed,
                Err(err) => {
                    last_err = Some(VerificationError::InvalidPublicKey(err.to_string()));
                    continue;
                }
            };
        parsed_any = true;
        if let Some(key_id) = verify_with_single_key(&signature, &public_key, payload) {
            return Ok(GpgPublicKey {
                key_id,
                ascii_armor: armor.clone(),
            });
        }
    }

    if !parsed_any {
        return Err(last_err.unwrap_or_else(|| {
            VerificationError::InvalidPublicKey("failed to parse public key".to_string())
        }));
    }

    Err(VerificationError::SignatureMismatch(
        "detached signature did not verify against any provided public key".to_string(),
    ))
}

fn parse_detached_signature(bytes: &[u8]) -> Result<StandaloneSignature, VerificationError> {
    if bytes.is_empty() {
        return Err(VerificationError::InvalidSignature(
            "empty signature".to_string(),
        ));
    }
    StandaloneSignature::from_bytes(bytes)
        .map_err(|err| VerificationError::InvalidSignature(err.to_string()))
}

fn verify_with_single_key(
    signature: &StandaloneSignature,
    public_key: &SignedPublicKey,
    payload: &[u8],
) -> Option<String> {
    if signature.verify(&public_key.primary_key, payload).is_ok() {
        return Some(
            public_key
                .primary_key
                .key_id()
                .to_string()
                .to_ascii_uppercase(),
        );
    }
    for subkey in &public_key.public_subkeys {
        if signature.verify(&subkey.key, payload).is_ok() {
            return Some(subkey.key.key_id().to_string().to_ascii_uppercase());
        }
    }
    None
}
