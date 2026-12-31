// ABOUTME: Stages and validates bounded Ansible role and collection tar.gz archives.
// ABOUTME: Inspects archive entries in memory without extracting files to disk.

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use flate2::read::GzDecoder;
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tar::EntryType;
use tokio::io::AsyncWriteExt;

use super::types::{CollectionCoordinate, parse_collection_version};

/// Maximum compressed artifact size accepted by hosted uploads and proxy caching.
pub const MAX_ARTIFACT_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum total uncompressed bytes inspected in an archive.
pub const MAX_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum number of archive entries.
pub const MAX_ENTRIES: usize = 32768;
/// Maximum MANIFEST.json or meta/main.yml size read into memory.
pub const MAX_METADATA_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum PAX global header metadata size accepted.
pub const MAX_PAX_HEADER_BYTES: u64 = 64 * 1024;

/// Errors returned while validating an uploaded or cached archive.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("archive is malformed: {0}")]
    Malformed(String),
    #[error("archive exceeds configured limits: {0}")]
    TooLarge(String),
    #[error("archive contains an unsafe path: {0}")]
    UnsafePath(String),
    #[error("archive metadata is invalid: {0}")]
    InvalidMetadata(String),
    #[error("archive I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Parsed collection artifact metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCollectionArchive {
    pub namespace: String,
    pub name: String,
    pub version: Version,
    pub collection_info: Value,
    pub manifest_sha256: String,
    pub filename: String,
}

/// Parsed role metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRoleArchive {
    pub description: Option<String>,
    pub dependencies: Option<Value>,
}

/// Temporary bounded archive spool with incremental SHA-256 measurement.
pub struct StagedArchive {
    file: tokio::fs::File,
    path: tempfile::TempPath,
    hasher: Sha256,
    pub size: u64,
}

impl StagedArchive {
    pub fn create() -> Result<Self, ArchiveError> {
        let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
        Ok(Self {
            file: tokio::fs::File::from_std(file),
            path,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    pub async fn write(&mut self, data: &[u8], limit: u64) -> Result<(), ArchiveError> {
        if data.len() as u64 > limit.saturating_sub(self.size) {
            return Err(ArchiveError::TooLarge(
                "archive exceeds maximum compressed size".to_string(),
            ));
        }
        self.file.write_all(data).await?;
        self.hasher.update(data);
        self.size += data.len() as u64;
        Ok(())
    }

    pub async fn finish(&mut self) -> Result<(), ArchiveError> {
        self.file.flush().await?;
        Ok(())
    }

    pub fn digest(&self) -> String {
        format!("{:x}", self.hasher.clone().finalize())
    }

    pub fn path(&self) -> PathBuf {
        self.path.to_path_buf()
    }
}

struct CountingReader<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read = self.read.saturating_add(count as u64);
        if self.read > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive exceeds maximum uncompressed size",
            ));
        }
        Ok(count)
    }
}

fn validate_entry_path(raw: &str) -> Result<Vec<String>, ArchiveError> {
    if raw.contains('\\') || raw.contains('\0') || raw.starts_with('/') {
        return Err(ArchiveError::UnsafePath(raw.to_string()));
    }
    let mut trimmed = raw.trim_end_matches('/');
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.is_empty() || trimmed == "." {
        return Ok(Vec::new());
    }
    let mut components = Vec::new();
    for component in trimmed.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(ArchiveError::UnsafePath(raw.to_string()));
        }
        components.push(component.to_string());
    }
    Ok(components)
}

fn validate_symlink_target(entry_path: &[String], target: &str) -> Result<(), ArchiveError> {
    if target.is_empty()
        || target.contains('\\')
        || target.contains('\0')
        || target.starts_with('/')
    {
        return Err(ArchiveError::UnsafePath(format!(
            "unsafe symlink target `{target}` in `{}`",
            entry_path.join("/")
        )));
    }
    let mut stack: Vec<&str> = entry_path[..entry_path.len().saturating_sub(1)]
        .iter()
        .map(String::as_str)
        .collect();
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(ArchiveError::UnsafePath(format!(
                        "symlink target `{target}` escapes archive root"
                    )));
                }
            }
            other => stack.push(other),
        }
    }
    Ok(())
}

fn validate_pax_global_header(
    entry: &mut tar::Entry<'_, CountingReader<GzDecoder<File>>>,
) -> Result<(), ArchiveError> {
    if entry.header().size().unwrap_or(0) > MAX_PAX_HEADER_BYTES {
        return Err(ArchiveError::TooLarge(
            "PAX global header is too large".to_string(),
        ));
    }
    let extensions = entry
        .pax_extensions()
        .map_err(|err| ArchiveError::Malformed(format!("malformed PAX global header: {err}")))?
        .ok_or_else(|| {
            ArchiveError::Malformed("PAX global header has no extensions".to_string())
        })?;
    for extension in extensions {
        let extension = extension
            .map_err(|err| ArchiveError::Malformed(format!("malformed PAX record: {err}")))?;
        let key = extension
            .key()
            .map_err(|_| ArchiveError::Malformed("non-UTF-8 PAX key".to_string()))?;
        if key != "comment" {
            return Err(ArchiveError::UnsafePath(format!(
                "unsupported PAX global header key `{key}`"
            )));
        }
        extension
            .value()
            .map_err(|_| ArchiveError::Malformed("non-UTF-8 PAX comment".to_string()))?;
    }
    Ok(())
}

fn iter_archive(
    path: &Path,
    mut callback: impl FnMut(
        &str,
        &[String],
        &mut tar::Entry<'_, CountingReader<GzDecoder<File>>>,
    ) -> Result<(), ArchiveError>,
) -> Result<(), ArchiveError> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > MAX_ARTIFACT_BYTES {
        return Err(ArchiveError::TooLarge(
            "archive exceeds maximum compressed size".to_string(),
        ));
    }
    let file = File::open(path)?;
    let decoder = GzDecoder::new(file);
    let counter = CountingReader {
        inner: decoder,
        read: 0,
        limit: MAX_UNCOMPRESSED_BYTES,
    };
    let mut archive = tar::Archive::new(counter);
    let entries = archive
        .entries()
        .map_err(|err| ArchiveError::Malformed(err.to_string()))?;
    let mut total_size: u64 = 0;
    let mut entry_count = 0usize;
    for entry in entries {
        let mut entry = entry.map_err(|err| ArchiveError::Malformed(err.to_string()))?;
        entry_count += 1;
        if entry_count > MAX_ENTRIES {
            return Err(ArchiveError::TooLarge(
                "archive contains too many entries".to_string(),
            ));
        }
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|err| ArchiveError::Malformed(err.to_string()))?;
        let raw_path = raw_path
            .to_str()
            .ok_or_else(|| ArchiveError::UnsafePath("non-UTF-8 archive path".to_string()))?
            .to_string();
        let components = validate_entry_path(&raw_path)?;
        if components.is_empty() {
            if entry_type.is_dir() {
                continue;
            }
            return Err(ArchiveError::UnsafePath(
                "empty archive entry path".to_string(),
            ));
        }
        let size = entry.header().size().unwrap_or(0);
        total_size = total_size
            .checked_add(size)
            .ok_or_else(|| ArchiveError::TooLarge("archive size overflow".to_string()))?;
        if total_size > MAX_UNCOMPRESSED_BYTES {
            return Err(ArchiveError::TooLarge(
                "archive exceeds maximum uncompressed size".to_string(),
            ));
        }
        match entry_type {
            EntryType::Regular | EntryType::Directory => {}
            EntryType::Symlink => {
                let target = entry
                    .link_name()
                    .map_err(|err| ArchiveError::Malformed(err.to_string()))?
                    .and_then(|value| value.to_str().map(ToOwned::to_owned))
                    .ok_or_else(|| {
                        ArchiveError::UnsafePath("symlink missing UTF-8 target".to_string())
                    })?;
                validate_symlink_target(&components, &target)?;
            }
            EntryType::XGlobalHeader => {
                validate_pax_global_header(&mut entry)?;
                continue;
            }
            other => {
                return Err(ArchiveError::UnsafePath(format!(
                    "unsupported archive entry type `{other:?}` for `{raw_path}`"
                )));
            }
        }
        callback(&raw_path, &components, &mut entry)?;
    }
    Ok(())
}

fn read_entry_bounded(
    entry: &mut tar::Entry<'_, CountingReader<GzDecoder<File>>>,
    max: u64,
) -> Result<Vec<u8>, ArchiveError> {
    if entry.header().size().unwrap_or(0) > max {
        return Err(ArchiveError::TooLarge(
            "archive metadata file is too large".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = entry.take(max + 1);
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(ArchiveError::TooLarge(
            "archive metadata file is too large".to_string(),
        ));
    }
    Ok(bytes)
}

/// Validates a collection archive on the blocking pool and parses its `MANIFEST.json`.
pub async fn validate_collection_archive_async(
    path: PathBuf,
) -> Result<ParsedCollectionArchive, ArchiveError> {
    tokio::task::spawn_blocking(move || validate_collection_archive(&path))
        .await
        .map_err(|err| ArchiveError::Malformed(format!("archive validation task failed: {err}")))?
}

/// Validates a collection archive and parses its `MANIFEST.json`.
pub fn validate_collection_archive(path: &Path) -> Result<ParsedCollectionArchive, ArchiveError> {
    let mut manifest: Option<Vec<u8>> = None;
    let mut files_json: Option<Vec<u8>> = None;
    let mut manifest_entries = 0usize;
    let mut files_entries = 0usize;
    iter_archive(path, |raw_path, components, entry| {
        let is_metadata_name = components
            .last()
            .is_some_and(|name| name == "MANIFEST.json" || name == "FILES.json");
        if !is_metadata_name {
            return Ok(());
        }
        let root_name = components[components.len() - 1].as_str();
        if components.len() != 1 {
            return Err(ArchiveError::InvalidMetadata(format!(
                "collection archive {root_name} must be at the archive root"
            )));
        }
        let counter = if root_name == "MANIFEST.json" {
            &mut manifest_entries
        } else {
            &mut files_entries
        };
        *counter += 1;
        if *counter > 1 {
            return Err(ArchiveError::InvalidMetadata(format!(
                "collection archive contains duplicate {root_name}"
            )));
        }
        // Galaxy clients use tar.getmember() with exact root member names.
        if raw_path != root_name || !entry.header().entry_type().is_file() {
            return Err(ArchiveError::InvalidMetadata(format!(
                "collection archive {root_name} must be an exact root regular file"
            )));
        }
        let bytes = read_entry_bounded(entry, MAX_METADATA_FILE_BYTES)?;
        if root_name == "MANIFEST.json" {
            manifest = Some(bytes);
        } else {
            files_json = Some(bytes);
        }
        Ok(())
    })?;

    let Some(manifest_bytes) = manifest else {
        return Err(ArchiveError::InvalidMetadata(
            "collection archive is missing exact root MANIFEST.json".to_string(),
        ));
    };
    let Some(files_json_bytes) = files_json else {
        return Err(ArchiveError::InvalidMetadata(
            "collection archive is missing exact root FILES.json".to_string(),
        ));
    };
    let files_json: Value = serde_json::from_slice(&files_json_bytes).map_err(|err| {
        ArchiveError::InvalidMetadata(format!("invalid collection FILES.json: {err}"))
    })?;
    if !files_json.is_object() {
        return Err(ArchiveError::InvalidMetadata(
            "collection FILES.json must be an object".to_string(),
        ));
    }
    if !files_json
        .get("files")
        .is_some_and(serde_json::Value::is_array)
    {
        return Err(ArchiveError::InvalidMetadata(
            "collection FILES.json must contain a files array".to_string(),
        ));
    }
    let manifest: Value = serde_json::from_slice(&manifest_bytes).map_err(|err| {
        ArchiveError::InvalidMetadata(format!("invalid collection MANIFEST.json: {err}"))
    })?;
    let mut collection_info = manifest.get("collection_info").cloned().ok_or_else(|| {
        ArchiveError::InvalidMetadata("MANIFEST.json is missing collection_info".to_string())
    })?;
    let info = collection_info.as_object_mut().ok_or_else(|| {
        ArchiveError::InvalidMetadata("collection_info must be an object".to_string())
    })?;
    let namespace = info
        .get("namespace")
        .and_then(Value::as_str)
        .ok_or_else(|| ArchiveError::InvalidMetadata("missing namespace".to_string()))?;
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ArchiveError::InvalidMetadata("missing collection name".to_string()))?;
    let version_raw = info
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| ArchiveError::InvalidMetadata("missing version".to_string()))?;
    let coord = CollectionCoordinate::new(namespace, name)
        .map_err(|err| ArchiveError::InvalidMetadata(err.to_string()))?;
    let version = parse_collection_version(version_raw)
        .map_err(|err| ArchiveError::InvalidMetadata(err.to_string()))?;
    match info.get("dependencies") {
        Some(Value::Object(_)) | None => {
            if !info.contains_key("dependencies") {
                info.insert(
                    "dependencies".to_string(),
                    Value::Object(Default::default()),
                );
            }
        }
        Some(_) => {
            return Err(ArchiveError::InvalidMetadata(
                "collection dependencies must be an object".to_string(),
            ));
        }
    }
    info.insert(
        "namespace".to_string(),
        Value::String(coord.namespace.clone()),
    );
    info.insert("name".to_string(), Value::String(coord.name.clone()));
    info.insert("version".to_string(), Value::String(version.to_string()));
    let manifest_sha256 = format!("{:x}", Sha256::digest(&manifest_bytes));
    let filename = coord.filename(&version.to_string());
    Ok(ParsedCollectionArchive {
        namespace: coord.namespace,
        name: coord.name,
        version,
        collection_info,
        manifest_sha256,
        filename,
    })
}

/// Validates a role archive on the blocking pool and parses `meta/main.yml`.
pub async fn validate_role_archive_async(path: PathBuf) -> Result<ParsedRoleArchive, ArchiveError> {
    tokio::task::spawn_blocking(move || validate_role_archive(&path))
        .await
        .map_err(|err| ArchiveError::Malformed(format!("archive validation task failed: {err}")))?
}

/// Validates a role archive and parses `meta/main.yml` or `meta/main.yaml`.
pub fn validate_role_archive(path: &Path) -> Result<ParsedRoleArchive, ArchiveError> {
    let mut candidate: Option<(usize, Vec<u8>)> = None;
    iter_archive(path, |_raw_path, components, entry| {
        if components.len() < 2 {
            return Ok(());
        }
        let is_meta_main = components[components.len() - 2] == "meta"
            && matches!(
                components.last().map(String::as_str),
                Some("main.yml" | "main.yaml")
            );
        if is_meta_main && components.len() <= 3 && entry.header().entry_type().is_file() {
            let depth = components.len();
            let bytes = read_entry_bounded(entry, MAX_METADATA_FILE_BYTES)?;
            if candidate.as_ref().is_none_or(|(best, _)| depth < *best) {
                candidate = Some((depth, bytes));
            }
        }
        Ok(())
    })?;

    let Some((_, meta_bytes)) = candidate else {
        return Err(ArchiveError::InvalidMetadata(
            "role archive is missing meta/main.yml".to_string(),
        ));
    };
    let yaml: serde_yaml::Value = serde_yaml::from_slice(&meta_bytes).map_err(|err| {
        ArchiveError::InvalidMetadata(format!("invalid role meta/main.yml: {err}"))
    })?;
    if !yaml.is_mapping() {
        return Err(ArchiveError::InvalidMetadata(
            "role meta/main.yml must be a mapping".to_string(),
        ));
    }
    let description = yaml
        .get("galaxy_info")
        .and_then(|value| value.get("description"))
        .and_then(serde_yaml::Value::as_str)
        .map(ToOwned::to_owned);
    let dependencies = yaml
        .get("dependencies")
        .and_then(|value| serde_json::to_value(value).ok());
    Ok(ParsedRoleArchive {
        description,
        dependencies,
    })
}
