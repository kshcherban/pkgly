// ABOUTME: Parses Ansible Galaxy v1 and v3 repository request paths and pagination queries.
// ABOUTME: Rejects traversal, encoded separators, and unsupported paths.

use super::types::{
    AnsibleTypeError, CollectionCoordinate, RoleCoordinate, parse_collection_filename,
    parse_collection_version, parse_role_version,
};

/// Parsed repository-relative Ansible request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnsibleRequest {
    Discovery,
    CollectionPublish,
    CollectionImportTask {
        task_id: String,
    },
    CollectionInfo {
        coord: CollectionCoordinate,
    },
    CollectionVersions {
        coord: CollectionCoordinate,
    },
    CollectionVersion {
        coord: CollectionCoordinate,
        version: String,
    },
    CollectionArtifact {
        coord: CollectionCoordinate,
        version: String,
    },
    RoleSearch,
    RoleVersions {
        role_id: String,
    },
    RoleArtifact {
        coord: RoleCoordinate,
        version: String,
    },
    RoleUpload {
        coord: RoleCoordinate,
        version: String,
    },
}

/// Errors returned while parsing Ansible request paths.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnsiblePathError {
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error(transparent)]
    InvalidCoordinate(#[from] AnsibleTypeError),
}

/// Pagination query accepted by v3 collection version listings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CollectionVersionQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

impl CollectionVersionQuery {
    pub fn parse(raw: Option<&str>) -> Result<Self, AnsiblePathError> {
        let mut query = Self::default();
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            match key.as_ref() {
                "limit" => query.limit = Some(parse_usize(&value, "limit")?),
                "offset" => query.offset = Some(parse_usize(&value, "offset")?),
                _ => {}
            }
        }
        Ok(query)
    }

    pub fn canonical_query_string(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(limit) = self.limit {
            serializer.append_pair("limit", &limit.to_string());
        }
        if let Some(offset) = self.offset {
            serializer.append_pair("offset", &offset.to_string());
        }
        serializer.finish()
    }
}

/// Pagination query accepted by v1 role listings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleVersionQuery {
    pub page: Option<usize>,
    pub page_size: Option<usize>,
}

impl RoleVersionQuery {
    pub fn parse(raw: Option<&str>) -> Result<Self, AnsiblePathError> {
        let mut query = Self::default();
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            match key.as_ref() {
                "page" => query.page = Some(parse_usize(&value, "page")?),
                "page_size" => query.page_size = Some(parse_usize(&value, "page_size")?),
                _ => {}
            }
        }
        Ok(query)
    }

    pub fn canonical_query_string(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(page) = self.page {
            serializer.append_pair("page", &page.to_string());
        }
        if let Some(page_size) = self.page_size {
            serializer.append_pair("page_size", &page_size.to_string());
        }
        serializer.finish()
    }
}

/// Role search query accepted by v1 `roles/`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleSearchQuery {
    pub owner_username: Option<String>,
    pub name: Option<String>,
    pub page: Option<usize>,
    pub page_size: Option<usize>,
}

impl RoleSearchQuery {
    pub fn parse(raw: Option<&str>) -> Result<Self, AnsiblePathError> {
        let mut query = Self::default();
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            match key.as_ref() {
                "owner__username" => query.owner_username = Some(value.into_owned()),
                "name" => query.name = Some(value.into_owned()),
                "page" => query.page = Some(parse_usize(&value, "page")?),
                "page_size" => query.page_size = Some(parse_usize(&value, "page_size")?),
                _ => {}
            }
        }
        Ok(query)
    }

    pub fn canonical_query_string(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(owner) = &self.owner_username {
            serializer.append_pair("owner__username", owner);
        }
        if let Some(name) = &self.name {
            serializer.append_pair("name", name);
        }
        if let Some(page) = self.page {
            serializer.append_pair("page", &page.to_string());
        }
        if let Some(page_size) = self.page_size {
            serializer.append_pair("page_size", &page_size.to_string());
        }
        serializer.finish()
    }
}

fn parse_usize(value: &str, name: &str) -> Result<usize, AnsiblePathError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 12 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AnsiblePathError::InvalidPath(format!(
            "invalid {name} query parameter"
        )));
    }
    trimmed
        .parse::<usize>()
        .map_err(|_| AnsiblePathError::InvalidPath(format!("invalid {name} query parameter")))
}

fn reject_unsafe_raw_path(raw: &str) -> Result<(), AnsiblePathError> {
    let lower = raw.to_ascii_lowercase();
    if raw.contains('\\')
        || raw.contains('\0')
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%2e%2e")
    {
        return Err(AnsiblePathError::InvalidPath(
            "path contains forbidden characters or encoded separators".to_string(),
        ));
    }
    Ok(())
}

/// Parses a repository-relative path into a typed Ansible request.
pub fn parse_ansible_request(raw_path: &str) -> Result<AnsibleRequest, AnsiblePathError> {
    reject_unsafe_raw_path(raw_path)?;
    let trimmed = raw_path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(AnsibleRequest::Discovery);
    }
    let mut segments: Vec<&str> = trimmed.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(AnsiblePathError::InvalidPath(
            "path contains traversal or empty segment".to_string(),
        ));
    }
    if segments.first() == Some(&"api") {
        segments.remove(0);
    }
    if segments.is_empty() {
        return Ok(AnsibleRequest::Discovery);
    }

    match segments.as_slice() {
        ["v3", "artifacts", "collections"] => Ok(AnsibleRequest::CollectionPublish),
        ["v3", "imports", "collections", task_id] => {
            validate_role_id(task_id)?;
            Ok(AnsibleRequest::CollectionImportTask {
                task_id: (*task_id).to_string(),
            })
        }
        ["v3", "collections", "artifacts", filename] => {
            let (coord, version) = parse_collection_filename(filename).ok_or_else(|| {
                AnsiblePathError::InvalidPath("invalid collection artifact filename".to_string())
            })?;
            Ok(AnsibleRequest::CollectionArtifact { coord, version })
        }
        ["v3", "collections", namespace, name] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            Ok(AnsibleRequest::CollectionInfo { coord })
        }
        ["v3", "collections", namespace, name, "versions"] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            Ok(AnsibleRequest::CollectionVersions { coord })
        }
        ["v3", "collections", namespace, name, "versions", version] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            let version = parse_collection_version(version)?.to_string();
            Ok(AnsibleRequest::CollectionVersion { coord, version })
        }
        ["v3", "collections", "artifacts", namespace, name, file] if file.ends_with(".tar.gz") => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            let version = parse_collection_version(file.trim_end_matches(".tar.gz"))?.to_string();
            Ok(AnsibleRequest::CollectionArtifact { coord, version })
        }
        [
            "v3",
            "plugin",
            "ansible",
            "content",
            "published",
            "collections",
            "index",
            namespace,
            name,
        ] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            Ok(AnsibleRequest::CollectionInfo { coord })
        }
        [
            "v3",
            "plugin",
            "ansible",
            "content",
            "published",
            "collections",
            "index",
            namespace,
            name,
            "versions",
        ] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            Ok(AnsibleRequest::CollectionVersions { coord })
        }
        [
            "v3",
            "plugin",
            "ansible",
            "content",
            "published",
            "collections",
            "index",
            namespace,
            name,
            "versions",
            version,
        ] => {
            let coord = CollectionCoordinate::new(namespace, name)?;
            let version = parse_collection_version(version)?.to_string();
            Ok(AnsibleRequest::CollectionVersion { coord, version })
        }
        [
            "v3",
            "plugin",
            "ansible",
            "content",
            "published",
            "collections",
            "artifacts",
            filename,
        ] => {
            let (coord, version) = parse_collection_filename(filename).ok_or_else(|| {
                AnsiblePathError::InvalidPath("invalid collection artifact filename".to_string())
            })?;
            Ok(AnsibleRequest::CollectionArtifact { coord, version })
        }
        ["v1", "roles"] => Ok(AnsibleRequest::RoleSearch),
        ["v1", "roles", role_id, "versions"] => {
            validate_role_id(role_id)?;
            Ok(AnsibleRequest::RoleVersions {
                role_id: (*role_id).to_string(),
            })
        }
        ["v1", "roles", "artifacts", namespace, name, file] if file.ends_with(".tar.gz") => {
            let coord = RoleCoordinate::new(namespace, name)?;
            let version = parse_role_version(file.trim_end_matches(".tar.gz"))?;
            Ok(AnsibleRequest::RoleArtifact { coord, version })
        }
        ["roles", namespace, name, file] if file.ends_with(".tar.gz") => {
            let coord = RoleCoordinate::new(namespace, name)?;
            let version = parse_role_version(file.trim_end_matches(".tar.gz"))?;
            Ok(AnsibleRequest::RoleUpload { coord, version })
        }
        _ => Err(AnsiblePathError::NotFound(
            "unknown Ansible Galaxy endpoint".to_string(),
        )),
    }
}

fn validate_role_id(role_id: &str) -> Result<(), AnsiblePathError> {
    if role_id.is_empty()
        || role_id.len() > 160
        || role_id == "."
        || role_id == ".."
        || role_id.contains("..")
        || role_id.contains('%')
        || !role_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(AnsiblePathError::InvalidPath(
            "invalid role identifier".to_string(),
        ));
    }
    Ok(())
}
