// ABOUTME: Proxies Ansible Galaxy v1 roles and v3 collections with safe upstream access.
// ABOUTME: Caches metadata by path and query and verifies immutable collection archives.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use base64::Engine as _;
use futures::StreamExt;
use http::{HeaderMap, StatusCode};
use nr_core::{
    database::entities::repository::DBRepository,
    repository::{Visibility, config::RepositoryConfigType},
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, Storage, StorageFile};
use parking_lot::RwLock;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tracing::warn;
use url::Url;
use uuid::Uuid;

use super::{
    AnsibleRepositoryError,
    archive::{
        MAX_ARTIFACT_BYTES, StagedArchive, validate_collection_archive_async,
        validate_role_archive_async,
    },
    catalog,
    configs::{AnsibleProxyConfig, AnsibleRepositoryConfigType},
    paths::{
        AnsiblePathError, AnsibleRequest, CollectionVersionQuery, RoleSearchQuery,
        RoleVersionQuery, parse_ansible_request,
    },
    responses,
    types::{
        AnsibleArtifactMetadata, AnsibleKind, CollectionCoordinate, RoleCoordinate,
        collection_download_url, collection_url, collection_version_url, collection_versions_url,
        external_repository_base, normalize_sha256, parse_role_version, role_download_url,
    },
};
use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryAuthConfig, RepositoryAuthConfigType,
        RepositoryFactoryError, RepositoryHandlerError, RepositoryRequest,
        utils::can_read_repository_with_auth,
    },
    utils::upstream::{OutOfScope, ScopedClients, UpstreamError, UrlScope},
};

const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const OFFICIAL_GALAXY_CDN_ORIGIN: &str =
    "https://ansible-galaxy-ng.s3.dualstack.us-east-1.amazonaws.com/";
const METADATA_CACHE_MAGIC: &[u8; 4] = b"ANMC";

#[derive(Debug, Clone)]
pub(super) struct CachedMetadata {
    pub bytes: Vec<u8>,
    pub effective_url: Option<Url>,
    pub fresh: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MetadataSource {
    pub route_base: Url,
    pub request_url: Url,
    pub effective_url: Url,
}

impl MetadataSource {
    pub(super) fn resolve_download_url(&self, download_url: &str) -> Result<Url, url::ParseError> {
        if self.effective_url != self.request_url {
            self.effective_url.join(download_url)
        } else {
            AnsibleProxy::route_directory_base(&self.route_base).join(download_url)
        }
    }
}

pub struct AnsibleProxyInner {
    pub id: Uuid,
    pub name: String,
    pub storage_name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub active: bool,
    pub config: RwLock<AnsibleProxyConfig>,
    pub clients: ScopedClients,
    download_locks: Vec<Arc<Mutex<()>>>,
}

impl std::fmt::Debug for AnsibleProxyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnsibleProxyInner")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("active", &self.active)
            .finish()
    }
}

/// Proxy Ansible Galaxy repository implementation.
#[derive(Debug, Clone)]
pub struct AnsibleProxy(pub Arc<AnsibleProxyInner>);

impl AnsibleProxy {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        mut config: AnsibleProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        if config.routes.is_empty() {
            config.routes = AnsibleProxyConfig::default().routes;
        }
        let clients = ScopedClients::build("Pkgly Ansible Proxy/1.0").map_err(|err| {
            RepositoryFactoryError::InvalidConfig(
                AnsibleRepositoryConfigType::get_type_static(),
                err.to_string(),
            )
        })?;
        let storage_name = storage.storage_config().storage_config.storage_name.clone();
        Ok(Self(Arc::new(AnsibleProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            storage_name,
            visibility: RwLock::new(repository.visibility),
            storage,
            site,
            active: repository.active,
            config: RwLock::new(config),
            clients,
            download_locks: (0..64).map(|_| Arc::new(Mutex::new(()))).collect(),
        })))
    }

    fn id(&self) -> Uuid {
        self.0.id
    }

    fn storage(&self) -> DynStorage {
        self.0.storage.clone()
    }

    fn site(&self) -> Pkgly {
        self.0.site.clone()
    }

    fn visibility(&self) -> Visibility {
        *self.0.visibility.read()
    }

    fn base_url(&self, headers: &HeaderMap) -> String {
        external_repository_base(&self.site(), headers, &self.0.storage_name, &self.0.name)
    }

    fn config_snapshot(&self) -> AnsibleProxyConfig {
        self.0.config.read().clone()
    }

    fn download_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let digest = Sha256::digest(key.as_bytes());
        let index = usize::from(digest[0]) % self.0.download_locks.len();
        self.0.download_locks[index].clone()
    }

    async fn authorize_read(
        &self,
        authentication: &crate::repository::RepositoryAuthentication,
        auth_config: &RepositoryAuthConfig,
    ) -> Result<bool, RepositoryHandlerError> {
        Ok(can_read_repository_with_auth(
            authentication,
            self.visibility(),
            self.id(),
            self.site().as_ref(),
            auth_config,
        )
        .await?)
    }

    fn map_path_error(error: AnsiblePathError) -> AnsibleRepositoryError {
        match error {
            AnsiblePathError::NotFound(message) => AnsibleRepositoryError::NotFound(message),
            other => AnsibleRepositoryError::InvalidRequest(other.to_string()),
        }
    }

    fn join_upstream(base: &Url, path: &str, query: &str) -> Result<Url, AnsibleRepositoryError> {
        let mut url = base.clone();
        let mut segments: Vec<String> = url
            .path_segments()
            .map(|segments| {
                segments
                    .filter(|segment| !segment.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        segments.extend(
            path.split('/')
                .filter(|segment| !segment.is_empty())
                .map(ToOwned::to_owned),
        );
        let encoded_path = format!(
            "/{}",
            segments
                .iter()
                .map(|segment| super::types::encode_segment(segment))
                .collect::<Vec<_>>()
                .join("/")
        );
        url.set_path(&format!("{encoded_path}/"));
        if !query.is_empty() {
            url.set_query(Some(query));
        } else {
            url.set_query(None);
        }
        url.set_fragment(None);
        Ok(url)
    }

    pub(super) fn route_directory_base(base: &Url) -> Url {
        let mut directory = base.clone();
        if !directory.path().ends_with('/') {
            let path = format!("{}/", directory.path());
            directory.set_path(&path);
        }
        directory
    }

    pub(super) fn metadata_cache_key(base: &Url, path: &str, query: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(base.as_str().as_bytes());
        hasher.update(b"|");
        hasher.update(path.as_bytes());
        hasher.update(b"|");
        hasher.update(query.as_bytes());
        format!("ansible-proxy-cache/metadata/{:x}.json", hasher.finalize())
    }

    async fn read_cache(&self, key: &str, ttl_secs: u64) -> Option<CachedMetadata> {
        let path = StoragePath::from(key);
        let Ok(Some(StorageFile::File { meta, content })) =
            self.0.storage.open_file(self.id(), &path).await
        else {
            return None;
        };
        let size_hint = usize::try_from(meta.file_type.file_size).unwrap_or(0);
        let bytes = content.read_to_vec(size_hint).await.ok()?;
        let (timestamp, payload, effective_url) =
            if bytes.len() >= 4 && &bytes[..4] == METADATA_CACHE_MAGIC {
                if bytes.len() < 16 {
                    return None;
                }
                let timestamp = u64::from_be_bytes(bytes[4..12].try_into().ok()?);
                let url_len = u32::from_be_bytes(bytes[12..16].try_into().ok()?) as usize;
                let data_start = 16usize.checked_add(url_len)?;
                if bytes.len() < data_start {
                    return None;
                }
                let effective_url = std::str::from_utf8(&bytes[16..data_start])
                    .ok()
                    .and_then(|value| Url::parse(value).ok());
                (timestamp, bytes[data_start..].to_vec(), effective_url)
            } else {
                if bytes.len() < 8 {
                    return None;
                }
                let timestamp = u64::from_be_bytes(bytes[..8].try_into().ok()?);
                (timestamp, bytes[8..].to_vec(), None)
            };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let fresh = now.saturating_sub(timestamp) < ttl_secs;
        Some(CachedMetadata {
            bytes: payload,
            effective_url,
            fresh,
        })
    }

    async fn write_cache(&self, key: &str, data: &[u8], effective_url: &Url) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let url = effective_url.as_str().as_bytes();
        let url_len = u32::try_from(url.len()).unwrap_or(u32::MAX);
        let mut buffer = Vec::with_capacity(16 + url.len() + data.len());
        buffer.extend_from_slice(METADATA_CACHE_MAGIC);
        buffer.extend_from_slice(&now.to_be_bytes());
        buffer.extend_from_slice(&url_len.to_be_bytes());
        buffer.extend_from_slice(url);
        buffer.extend_from_slice(data);
        if let Err(err) = super::save_file_hidden_then_move(
            &self.0.storage,
            self.id(),
            FileContent::Content(buffer),
            key,
        )
        .await
        {
            warn!(cache_key = %key, error = %err, "Failed to write Ansible proxy metadata cache");
        }
    }

    async fn fetch_url_bytes(
        &self,
        url: Url,
        scope: &UrlScope,
    ) -> Result<(StatusCode, Vec<u8>, Url), AnsibleRepositoryError> {
        let response = self
            .0
            .clients
            .get(url, scope, OutOfScope::Refuse)
            .await
            .map_err(map_upstream_error)?;
        let status = response.status();
        let effective = response.url().clone();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| {
                AnsibleRepositoryError::Unavailable(format!("upstream metadata read failed: {err}"))
            })?;
            if bytes.len() + chunk.len() > MAX_METADATA_BYTES {
                return Err(AnsibleRepositoryError::BadGateway(
                    "upstream metadata response too large".to_string(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((status, bytes, effective))
    }

    async fn fetch_cached_metadata_with_base(
        &self,
        path: &str,
        query: &str,
    ) -> Result<(Vec<u8>, MetadataSource), AnsibleRepositoryError> {
        let config = self.config_snapshot();
        let ttl = config.metadata_cache_ttl_secs();
        let mut last_error: Option<AnsibleRepositoryError> = None;
        let mut stale: Option<(Vec<u8>, MetadataSource)> = None;
        for route in &config.routes {
            let base = Url::parse(route.url.as_str()).map_err(|err| {
                AnsibleRepositoryError::BadGateway(format!("invalid upstream base URL: {err}"))
            })?;
            let request_url = Self::join_upstream(&base, path, query)?;
            let scope = UrlScope::origin_of(&base);
            let cache_key = Self::metadata_cache_key(&base, path, query);
            let cached = self.read_cache(&cache_key, ttl).await;
            if let Some(cached) = &cached {
                let source = MetadataSource {
                    route_base: base.clone(),
                    request_url: request_url.clone(),
                    effective_url: cached
                        .effective_url
                        .clone()
                        .unwrap_or_else(|| request_url.clone()),
                };
                if cached.fresh {
                    return Ok((cached.bytes.clone(), source));
                }
                stale = Some((cached.bytes.clone(), source));
            }
            match self.fetch_url_bytes(request_url.clone(), &scope).await {
                Ok((status, bytes, effective_url)) if status.is_success() => {
                    self.write_cache(&cache_key, &bytes, &effective_url).await;
                    return Ok((
                        bytes,
                        MetadataSource {
                            route_base: base,
                            request_url,
                            effective_url,
                        },
                    ));
                }
                Ok((StatusCode::NOT_FOUND, _, _)) => {
                    last_error = Some(AnsibleRepositoryError::NotFound(
                        "upstream resource not found".to_string(),
                    ));
                }
                Ok((status, _, _)) => {
                    last_error = Some(status_error(status));
                }
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }
        if let Some((bytes, source)) = stale
            && !matches!(last_error, Some(AnsibleRepositoryError::NotFound(_)))
        {
            return Ok((bytes, source));
        }
        Err(last_error.unwrap_or_else(|| {
            AnsibleRepositoryError::NotFound("upstream resource not found".to_string())
        }))
    }

    async fn fetch_value_with_base(
        &self,
        path: &str,
        query: &str,
    ) -> Result<(Value, MetadataSource), AnsibleRepositoryError> {
        let (bytes, source) = self.fetch_cached_metadata_with_base(path, query).await?;
        let value = serde_json::from_slice(&bytes).map_err(|err| {
            AnsibleRepositoryError::BadGateway(format!("invalid upstream JSON: {err}"))
        })?;
        Ok((value, source))
    }

    async fn fetch_value(&self, path: &str, query: &str) -> Result<Value, AnsibleRepositoryError> {
        self.fetch_value_with_base(path, query)
            .await
            .map(|(value, _)| value)
    }

    async fn fetch_role_search_value(
        &self,
        query: &str,
    ) -> Result<(Value, Url), AnsibleRepositoryError> {
        let config = self.config_snapshot();
        let ttl = config.metadata_cache_ttl_secs();
        let mut last_error: Option<AnsibleRepositoryError> = None;
        let mut stale: Option<(Value, Url)> = None;
        let mut empty_fallback: Option<(Value, Url)> = None;
        for route in &config.routes {
            let base = Url::parse(route.url.as_str()).map_err(|err| {
                AnsibleRepositoryError::BadGateway(format!("invalid upstream base URL: {err}"))
            })?;
            let url = Self::join_upstream(&base, "v1/roles", query)?;
            let scope = UrlScope::origin_of(&base);
            let cache_key = Self::metadata_cache_key(&base, "v1/roles", query);
            let cached_stale = if let Some(cached) = self.read_cache(&cache_key, ttl).await
                && let Ok(value) = serde_json::from_slice::<Value>(&cached.bytes)
            {
                if cached.fresh {
                    if role_search_has_results(&value) {
                        return Ok((value, base));
                    }
                    empty_fallback = Some((value, base));
                    continue;
                }
                Some(value)
            } else {
                None
            };
            match self.fetch_url_bytes(url, &scope).await {
                Ok((status, bytes, effective_url)) if status.is_success() => {
                    let value: Value = serde_json::from_slice(&bytes).map_err(|err| {
                        AnsibleRepositoryError::BadGateway(format!("invalid upstream JSON: {err}"))
                    })?;
                    self.write_cache(&cache_key, &bytes, &effective_url).await;
                    if role_search_has_results(&value) {
                        return Ok((value, base));
                    }
                    empty_fallback = Some((value, base));
                }
                Ok((StatusCode::NOT_FOUND, _, _)) => {
                    if let Some(value) = cached_stale {
                        stale = Some((value, base.clone()));
                    }
                    last_error = Some(AnsibleRepositoryError::NotFound(
                        "upstream resource not found".to_string(),
                    ));
                }
                Ok((status, _, _)) => {
                    if let Some(value) = cached_stale {
                        stale = Some((value, base.clone()));
                    }
                    last_error = Some(status_error(status));
                }
                Err(err) => {
                    if let Some(value) = cached_stale {
                        stale = Some((value, base.clone()));
                    }
                    last_error = Some(err);
                }
            }
        }
        if let Some(fallback) = empty_fallback {
            return Ok(fallback);
        }
        if let Some(stale) = stale
            && !matches!(last_error, Some(AnsibleRepositoryError::NotFound(_)))
        {
            return Ok(stale);
        }
        Err(last_error.unwrap_or_else(|| {
            AnsibleRepositoryError::NotFound("upstream resource not found".to_string())
        }))
    }

    async fn fetch_route_value(
        &self,
        base: &Url,
        path: &str,
        query: &str,
    ) -> Result<(Value, MetadataSource), AnsibleRepositoryError> {
        let config = self.config_snapshot();
        let ttl = config.metadata_cache_ttl_secs();
        let cache_key = Self::metadata_cache_key(base, path, query);
        let request_url = Self::join_upstream(base, path, query)?;
        let cached = self.read_cache(&cache_key, ttl).await;
        if let Some(cached) = &cached {
            let source = MetadataSource {
                route_base: base.clone(),
                request_url: request_url.clone(),
                effective_url: cached
                    .effective_url
                    .clone()
                    .unwrap_or_else(|| request_url.clone()),
            };
            if cached.fresh
                && let Ok(value) = serde_json::from_slice::<Value>(&cached.bytes)
            {
                return Ok((value, source));
            }
        }
        let stale = cached.and_then(|cached| {
            let value = serde_json::from_slice::<Value>(&cached.bytes).ok()?;
            let source = MetadataSource {
                route_base: base.clone(),
                request_url: request_url.clone(),
                effective_url: cached.effective_url.unwrap_or_else(|| request_url.clone()),
            };
            Some((value, source))
        });
        let scope = UrlScope::origin_of(base);
        match self.fetch_url_bytes(request_url.clone(), &scope).await {
            Ok((status, bytes, effective_url)) if status.is_success() => {
                self.write_cache(&cache_key, &bytes, &effective_url).await;
                let value = serde_json::from_slice(&bytes).map_err(|err| {
                    AnsibleRepositoryError::BadGateway(format!("invalid upstream JSON: {err}"))
                })?;
                Ok((
                    value,
                    MetadataSource {
                        route_base: base.clone(),
                        request_url,
                        effective_url,
                    },
                ))
            }
            Ok((StatusCode::NOT_FOUND, _, _)) => Err(AnsibleRepositoryError::NotFound(
                "upstream resource not found".to_string(),
            )),
            Ok((status, _, _)) => {
                let error = status_error(status);
                if let Some(stale) = stale {
                    Ok(stale)
                } else {
                    Err(error)
                }
            }
            Err(err) => {
                if let Some(stale) = stale {
                    Ok(stale)
                } else {
                    Err(err)
                }
            }
        }
    }

    pub(super) fn download_scope_for_url(
        url: &Url,
        metadata_base: &Url,
        allow_github: bool,
    ) -> Result<UrlScope, AnsibleRepositoryError> {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(AnsibleRepositoryError::BadGateway(
                "refusing unsafe upstream artifact URL".to_string(),
            ));
        }
        let mut route_origin = metadata_base.clone();
        route_origin.set_path("/");
        route_origin.set_query(None);
        route_origin.set_fragment(None);
        let mut initial_prefixes = vec![route_origin.clone()];
        if allow_github {
            for host in ["github.com", "codeload.github.com"] {
                if let Ok(origin) = Url::parse(&format!("https://{host}/")) {
                    initial_prefixes.push(origin);
                }
            }
        }
        let initial_scope = UrlScope::new(initial_prefixes.clone());
        if !initial_scope.contains(url) {
            return Err(AnsibleRepositoryError::BadGateway(
                "upstream artifact host is not allowed".to_string(),
            ));
        }
        let mut redirect_prefixes = initial_prefixes;
        let official_galaxy = route_origin.scheme() == "https"
            && route_origin.host_str() == Some("galaxy.ansible.com")
            && route_origin.port_or_known_default() == Some(443);
        if !allow_github && official_galaxy {
            if let Ok(cdn) = Url::parse(OFFICIAL_GALAXY_CDN_ORIGIN) {
                redirect_prefixes.push(cdn);
            }
        }
        Ok(UrlScope::new(redirect_prefixes))
    }

    async fn download_to_stage(
        &self,
        url: Url,
        scope: &UrlScope,
    ) -> Result<StagedArchive, AnsibleRepositoryError> {
        let response = self
            .0
            .clients
            .get(url, scope, OutOfScope::Refuse)
            .await
            .map_err(map_upstream_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(AnsibleRepositoryError::BadGateway(format!(
                "upstream artifact download returned {status}"
            )));
        }
        let mut staged = StagedArchive::create()?;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| {
                AnsibleRepositoryError::Unavailable(format!(
                    "upstream artifact stream failed: {err}"
                ))
            })?;
            staged
                .write(&chunk, MAX_ARTIFACT_BYTES)
                .await
                .map_err(map_archive_error)?;
        }
        staged.finish().await.map_err(map_archive_error)?;
        Ok(staged)
    }

    async fn handle_read(
        &self,
        request: RepositoryRequest,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        if !self
            .authorize_read(&request.authentication, &request.auth_config)
            .await
            .map_err(map_handler_error)?
        {
            return Ok(RepoResponse::unauthorized());
        }
        let base = self.base_url(&request.parts.headers);
        let parsed =
            parse_ansible_request(&request.path.to_string()).map_err(Self::map_path_error)?;
        match parsed {
            AnsibleRequest::Discovery => Ok(responses::discovery_response(head_only)),
            AnsibleRequest::CollectionInfo { coord } => {
                let path = format!("v3/collections/{}/{}", coord.namespace, coord.name);
                let mut value = self.fetch_value(&path, "").await?;
                ensure_upstream_object(&value)?;
                rewrite_collection_info(&base, &coord, &mut value);
                Ok(responses::json_response(&value, head_only))
            }
            AnsibleRequest::CollectionVersions { coord } => {
                let incoming_query = CollectionVersionQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                let query = incoming_query.canonical_query_string();
                let path = format!("v3/collections/{}/{}/versions", coord.namespace, coord.name);
                let mut value = self.fetch_value(&path, &query).await?;
                ensure_upstream_object(&value)?;
                rewrite_collection_versions(&base, &coord, &mut value);
                Ok(responses::json_response(&value, head_only))
            }
            AnsibleRequest::CollectionVersion { coord, version } => {
                let path = format!(
                    "v3/collections/{}/{}/versions/{}",
                    coord.namespace, coord.name, version
                );
                let mut value = self.fetch_value(&path, "").await?;
                ensure_upstream_object(&value)?;
                rewrite_collection_version(&base, &coord, &version, &mut value);
                if let Ok(Some(loaded)) = catalog::find_artifact_version(
                    &self.site().database,
                    self.id(),
                    AnsibleKind::Collection,
                    &coord.namespace,
                    &coord.name,
                    &version,
                )
                .await
                    && let AnsibleArtifactMetadata::Collection {
                        filename,
                        sha256,
                        size,
                        ..
                    } = loaded.metadata
                {
                    value["artifact"] = json!({
                        "filename": filename,
                        "sha256": sha256,
                        "size": size,
                    });
                }
                Ok(responses::json_response(&value, head_only))
            }
            AnsibleRequest::CollectionArtifact { coord, version } => {
                self.serve_collection_artifact(&coord, &version, head_only)
                    .await
            }
            AnsibleRequest::RoleSearch => {
                let incoming_query = RoleSearchQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                let query = incoming_query.canonical_query_string();
                let (mut value, _) = self.fetch_role_search_value(&query).await?;
                ensure_upstream_object(&value)?;
                rewrite_role_search(&base, &mut value, &incoming_query);
                Ok(responses::json_response(&value, head_only))
            }
            AnsibleRequest::RoleVersions { role_id } => {
                let incoming_query = RoleVersionQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                let coord = role_identity_from_id(&role_id).ok_or_else(|| {
                    AnsibleRepositoryError::NotFound("Role not found".to_string())
                })?;
                let query = incoming_query.canonical_query_string();
                let mut value = self
                    .fetch_role_versions_value(&coord, &role_id, &query)
                    .await?;
                ensure_upstream_object(&value)?;
                let mut rewritten_query = incoming_query.clone();
                rewrite_role_versions(&base, &role_id, &coord, &mut value, &mut rewritten_query);
                Ok(responses::json_response(&value, head_only))
            }
            AnsibleRequest::RoleArtifact { coord, version } => {
                self.serve_role_artifact(&coord, &version, head_only).await
            }
            AnsibleRequest::CollectionPublish
            | AnsibleRequest::RoleUpload { .. }
            | AnsibleRequest::CollectionImportTask { .. } => Ok(
                RepoResponse::unsupported_method_response(request.parts.method, self.full_type()),
            ),
        }
    }

    async fn resolve_upstream_role_id(
        &self,
        coord: &RoleCoordinate,
    ) -> Result<(String, Url), AnsibleRepositoryError> {
        let query = RoleSearchQuery {
            owner_username: Some(coord.namespace.clone()),
            name: Some(coord.name.clone()),
            page: None,
            page_size: None,
        }
        .canonical_query_string();
        let (value, source_base) = self.fetch_role_search_value(&query).await?;
        ensure_upstream_object(&value)?;
        let result = value
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| {
                results.iter().find(|item| {
                    let username = item
                        .get("username")
                        .or_else(|| item.get("github_user"))
                        .and_then(Value::as_str);
                    let name = item.get("name").and_then(Value::as_str);
                    username.is_some_and(|value| value.eq_ignore_ascii_case(&coord.namespace))
                        && name.is_some_and(|value| value.eq_ignore_ascii_case(&coord.name))
                })
            })
            .ok_or_else(|| AnsibleRepositoryError::NotFound("Role not found".to_string()))?;
        let id = result
            .get("id")
            .and_then(|value| {
                value
                    .as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| value.as_u64().map(|n| n.to_string()))
            })
            .ok_or_else(|| {
                AnsibleRepositoryError::BadGateway("upstream role is missing id".to_string())
            })?;
        if id.is_empty()
            || id.len() > 160
            || id.contains('/')
            || id.contains('\\')
            || id.contains('%')
            || id.contains("..")
        {
            return Err(AnsibleRepositoryError::BadGateway(
                "upstream role id is invalid".to_string(),
            ));
        }
        Ok((id, source_base))
    }

    async fn fetch_role_versions_value(
        &self,
        coord: &RoleCoordinate,
        local_role_id: &str,
        query: &str,
    ) -> Result<Value, AnsibleRepositoryError> {
        let (upstream_id, source_base) = self.resolve_upstream_role_id(coord).await?;
        let path = format!("v1/roles/{upstream_id}/versions");
        self.fetch_route_value(&source_base, &path, query)
            .await
            .map(|(value, _)| value)
            .map_err(|err| match err {
                AnsibleRepositoryError::NotFound(_) => AnsibleRepositoryError::NotFound(format!(
                    "role {} version list not found",
                    local_role_id
                )),
                other => other,
            })
    }

    async fn cached_artifact_row_in(
        conn: &mut sqlx::PgConnection,
        repository_id: Uuid,
        cache_path: &str,
        project_key: &str,
        version: &str,
    ) -> Result<Option<(i64, Option<String>)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT f.size_bytes, f.content_digest \
             FROM package_files f \
             JOIN project_versions v ON v.id = f.project_version_id \
             JOIN projects p ON p.id = f.project_id \
             WHERE f.repository_id = $1 AND f.deleted_at IS NULL \
               AND LOWER(RTRIM(f.path, '/')) = LOWER(RTRIM($2, '/')) \
               AND LOWER(RTRIM(v.path, '/')) = LOWER(RTRIM(f.path, '/')) \
               AND v.repository_id = $1 AND p.repository_id = $1 \
               AND LOWER(p.key) = LOWER($3) AND v.version = $4 \
             ORDER BY f.id DESC LIMIT 1",
        )
        .bind(repository_id)
        .bind(cache_path)
        .bind(project_key)
        .bind(version)
        .fetch_optional(conn)
        .await
    }

    async fn open_valid_cached_artifact(
        &self,
        cache_path: &str,
        row: (i64, Option<String>),
    ) -> Result<Option<StorageFile>, AnsibleRepositoryError> {
        let (size_bytes, content_digest) = row;
        let Some(expected_size) = u64::try_from(size_bytes).ok() else {
            return Ok(None);
        };
        let storage_path = StoragePath::from(cache_path);
        let Some(StorageFile::File { meta, content }) =
            self.0.storage.open_file(self.id(), &storage_path).await?
        else {
            return Ok(None);
        };
        if meta.file_type.file_size != expected_size {
            return Ok(None);
        }
        let Some(expected_hex) = content_digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
        else {
            return Ok(None);
        };
        if let Some(meta_hash) = meta.file_type.file_hash.sha2_256.as_deref()
            && !sha256_meta_matches(meta_hash, expected_hex)
        {
            return Ok(None);
        }
        Ok(Some(StorageFile::File { meta, content }))
    }

    async fn valid_cached_artifact(
        &self,
        cache_path: &str,
        project_key: &str,
        version: &str,
    ) -> Result<Option<StorageFile>, AnsibleRepositoryError> {
        let mut conn = self.site().database.acquire().await?;
        let row =
            Self::cached_artifact_row_in(&mut *conn, self.id(), cache_path, project_key, version)
                .await?;
        drop(conn);
        let Some(row) = row else {
            return Ok(None);
        };
        self.open_valid_cached_artifact(cache_path, row).await
    }

    async fn publish_proxy_artifact(
        &self,
        metadata: &AnsibleArtifactMetadata,
        staged: &StagedArchive,
        cache_path: &str,
        description: Option<&str>,
    ) -> Result<Option<catalog::RecordedArtifact>, AnsibleRepositoryError> {
        let mut tx = catalog::begin_project_transaction(
            &self.site().database,
            self.id(),
            &metadata.project_key(),
        )
        .await?;
        let existing = Self::cached_artifact_row_in(
            &mut tx,
            self.id(),
            cache_path,
            &metadata.project_key(),
            metadata.version(),
        )
        .await?;
        if let Some(row) = existing {
            let committed_digest = row.1.clone();
            if self
                .open_valid_cached_artifact(cache_path, row)
                .await?
                .is_some()
            {
                tx.rollback().await?;
                return Ok(None);
            }
            if let Some(committed) = committed_digest
                .as_deref()
                .and_then(|digest| digest.strip_prefix("sha256:"))
                && !committed.eq_ignore_ascii_case(metadata.sha256())
            {
                let _ = tx.rollback().await;
                return Err(AnsibleRepositoryError::IntegrityFailed(
                    "cached artifact digest does not match staged upstream archive".to_string(),
                ));
            }
        }
        super::save_file_hidden_then_move(
            &self.0.storage,
            self.id(),
            FileContent::Path(staged.path()),
            cache_path,
        )
        .await?;
        let recorded = match catalog::record_artifact_in_detailed(
            &mut tx,
            self.id(),
            metadata,
            cache_path,
            None,
            true,
            description,
        )
        .await
        {
            Ok(recorded) => recorded,
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(map_catalog_error(err));
            }
        };
        if let Err(err) = tx.commit().await {
            return Err(err.into());
        }
        if let Some(previous_path) = recorded.previous_path.as_deref()
            && previous_path != cache_path
            && let Err(err) = self
                .0
                .storage
                .delete_file(self.id(), &StoragePath::from(previous_path))
                .await
        {
            warn!(
                error = %err,
                path = previous_path,
                "Failed to delete legacy Ansible proxy artifact path"
            );
        }
        Ok(Some(recorded))
    }

    async fn serve_collection_artifact(
        &self,
        coord: &CollectionCoordinate,
        version: &str,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let cache_path = super::types::proxy_collection_cache_path(coord, version);
        let storage_path = StoragePath::from(cache_path.as_str());
        let lock = self.download_lock(&cache_path);
        let _guard = lock.lock().await;
        if let Some(file) = self
            .valid_cached_artifact(&cache_path, &coord.project_key(), version)
            .await?
        {
            return Ok(responses::stored_file_response(Some(file), head_only)?);
        }
        let metadata_path = format!(
            "v3/collections/{}/{}/versions/{}",
            coord.namespace, coord.name, version
        );
        let (metadata, metadata_source) = self.fetch_value_with_base(&metadata_path, "").await?;
        ensure_upstream_object(&metadata)?;
        let expected_sha = metadata
            .get("artifact")
            .and_then(|artifact| artifact.get("sha256"))
            .and_then(Value::as_str)
            .and_then(normalize_sha256)
            .ok_or_else(|| {
                AnsibleRepositoryError::BadGateway(
                    "upstream collection metadata has invalid SHA-256".to_string(),
                )
            })?;
        let download_url = metadata
            .get("download_url")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AnsibleRepositoryError::BadGateway(
                    "upstream collection metadata is missing download_url".to_string(),
                )
            })?;
        let url = metadata_source
            .resolve_download_url(download_url)
            .map_err(|err| {
                AnsibleRepositoryError::BadGateway(format!("invalid download_url: {err}"))
            })?;
        let scope = Self::download_scope_for_url(&url, &metadata_source.route_base, false)?;
        let staged = self.download_to_stage(url, &scope).await?;
        let actual_sha = staged.digest();
        if actual_sha != expected_sha {
            return Err(AnsibleRepositoryError::IntegrityFailed(format!(
                "downloaded collection SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
            )));
        }
        let parsed = validate_collection_archive_async(staged.path())
            .await
            .map_err(map_archive_error)?;
        if parsed.namespace != coord.namespace
            || parsed.name != coord.name
            || parsed.version.to_string() != version
        {
            return Err(AnsibleRepositoryError::IntegrityFailed(
                "collection archive coordinates do not match request".to_string(),
            ));
        }
        let artifact_metadata = AnsibleArtifactMetadata::Collection {
            namespace: coord.namespace.clone(),
            name: coord.name.clone(),
            version: version.to_string(),
            filename: parsed.filename.clone(),
            sha256: actual_sha.clone(),
            size: staged.size,
            metadata_sha256: Some(parsed.manifest_sha256.clone()),
            collection_info: parsed.collection_info.clone(),
        };
        let description = responses::collection_description(&artifact_metadata);
        self.publish_proxy_artifact(
            &artifact_metadata,
            &staged,
            &cache_path,
            description.as_deref(),
        )
        .await?;
        let file = self.0.storage.open_file(self.id(), &storage_path).await?;
        Ok(responses::stored_file_response(file, head_only)?)
    }

    async fn find_role_version_download_url(
        &self,
        coord: &RoleCoordinate,
        version: &str,
    ) -> Result<(String, MetadataSource), AnsibleRepositoryError> {
        let (upstream_id, source_base) = self.resolve_upstream_role_id(coord).await?;
        let mut query = RoleVersionQuery {
            page: Some(1),
            page_size: Some(50),
        };
        for _ in 0..20 {
            let path = format!("v1/roles/{upstream_id}/versions");
            let (value, source) = self
                .fetch_route_value(&source_base, &path, &query.canonical_query_string())
                .await?;
            if let Some(results) = value.get("results").and_then(Value::as_array) {
                for item in results {
                    let version_name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("version").and_then(Value::as_str));
                    if version_name == Some(version)
                        && let Some(url) = item.get("download_url").and_then(Value::as_str)
                    {
                        return Ok((url.to_string(), source));
                    }
                }
            }
            let next = non_null_link(&value, &["next_link", "next"]);
            let Some(next) = next else {
                break;
            };
            let next_query = next.split_once('?').map(|(_, query)| query).unwrap_or("");
            let parsed = RoleVersionQuery::parse(Some(next_query)).map_err(Self::map_path_error)?;
            let Some(next_page) = parsed.page else {
                break;
            };
            if next_page <= query.page.unwrap_or(1) {
                break;
            }
            query = parsed;
        }
        Err(AnsibleRepositoryError::NotFound(format!(
            "role {} version {version} not found",
            coord.project_key()
        )))
    }

    async fn serve_role_artifact(
        &self,
        coord: &RoleCoordinate,
        version: &str,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let cache_path = super::types::proxy_role_cache_path(coord, version);
        let storage_path = StoragePath::from(cache_path.as_str());
        let lock = self.download_lock(&cache_path);
        let _guard = lock.lock().await;
        if let Some(file) = self
            .valid_cached_artifact(&cache_path, &coord.project_key(), version)
            .await?
        {
            return Ok(responses::stored_file_response(Some(file), head_only)?);
        }
        let (download_url, metadata_source) =
            self.find_role_version_download_url(coord, version).await?;
        let url = metadata_source
            .resolve_download_url(&download_url)
            .map_err(|err| {
                AnsibleRepositoryError::BadGateway(format!("invalid role download_url: {err}"))
            })?;
        let scope = Self::download_scope_for_url(&url, &metadata_source.route_base, true)?;
        let staged = self.download_to_stage(url, &scope).await?;
        let parsed = validate_role_archive_async(staged.path())
            .await
            .map_err(map_archive_error)?;
        let sha256 = staged.digest();
        let artifact_metadata = AnsibleArtifactMetadata::Role {
            namespace: coord.namespace.clone(),
            name: coord.name.clone(),
            version: version.to_string(),
            filename: coord.filename(version),
            sha256,
            size: staged.size,
            description: parsed.description.clone(),
            dependencies: parsed.dependencies.clone(),
        };
        self.publish_proxy_artifact(
            &artifact_metadata,
            &staged,
            &cache_path,
            parsed.description.as_deref(),
        )
        .await?;
        let file = self.0.storage.open_file(self.id(), &storage_path).await?;
        Ok(responses::stored_file_response(file, head_only)?)
    }
}

pub(super) fn sha256_meta_matches(meta_hash: &str, expected_hex: &str) -> bool {
    let meta_hash = meta_hash.trim().trim_start_matches("sha256:");
    if meta_hash.len() == expected_hex.len()
        && meta_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return meta_hash.eq_ignore_ascii_case(expected_hex);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(meta_hash)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(meta_hash));
    let Ok(bytes) = decoded else {
        return false;
    };
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex.eq_ignore_ascii_case(expected_hex)
}

fn role_identity_from_id(role_id: &str) -> Option<RoleCoordinate> {
    let (namespace, name) = role_id.split_once('.')?;
    RoleCoordinate::new(namespace, name).ok()
}

pub(super) fn ensure_upstream_object(value: &Value) -> Result<(), AnsibleRepositoryError> {
    if value.is_object() {
        Ok(())
    } else {
        Err(AnsibleRepositoryError::BadGateway(
            "upstream response was not a JSON object".to_string(),
        ))
    }
}

pub(super) fn rewrite_collection_info(base: &str, coord: &CollectionCoordinate, value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert("href".into(), Value::String(collection_url(base, coord)));
        object.insert(
            "versions_url".into(),
            Value::String(collection_versions_url(base, coord)),
        );
        if let Some(highest) = object
            .get_mut("highest_version")
            .and_then(Value::as_object_mut)
            && let Some(version) = highest
                .get("version")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        {
            highest.insert(
                "href".into(),
                Value::String(collection_version_url(base, coord, &version)),
            );
        }
        object.insert("namespace".into(), Value::String(coord.namespace.clone()));
        object.insert("name".into(), Value::String(coord.name.clone()));
    }
}

fn rewrite_collection_pagination_link(
    base: &str,
    coord: &CollectionCoordinate,
    link: Option<&Value>,
) -> Value {
    let Some(raw) = link.and_then(Value::as_str) else {
        return Value::Null;
    };
    let query = raw.split_once('?').map(|(_, query)| query).unwrap_or("");
    let parsed = CollectionVersionQuery::parse(Some(query)).unwrap_or_default();
    let query = parsed.canonical_query_string();
    Value::String(responses::collection_versions_link(base, coord, &query))
}

pub(super) fn rewrite_collection_versions(
    base: &str,
    coord: &CollectionCoordinate,
    value: &mut Value,
) {
    if let Some(data) = value.get_mut("data").and_then(Value::as_array_mut) {
        for item in data {
            if let Some(version) = item
                .get("version")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
            {
                item["href"] = Value::String(collection_version_url(base, coord, &version));
            }
        }
    }
    if let Some(links) = value.get_mut("links").and_then(Value::as_object_mut) {
        for key in ["first", "previous", "next", "last"] {
            let current = links.get(key).cloned();
            links.insert(
                key.to_string(),
                rewrite_collection_pagination_link(base, coord, current.as_ref()),
            );
        }
    }
}

pub(super) fn rewrite_collection_version(
    base: &str,
    coord: &CollectionCoordinate,
    version: &str,
    value: &mut Value,
) {
    if let Some(object) = value.as_object_mut() {
        let metadata_sha = object
            .get("namespace")
            .and_then(Value::as_object)
            .and_then(|namespace| namespace.get("metadata_sha256"))
            .cloned()
            .unwrap_or(Value::Null);
        object.insert(
            "href".into(),
            Value::String(collection_version_url(base, coord, version)),
        );
        object.insert(
            "download_url".into(),
            Value::String(collection_download_url(base, coord, version)),
        );
        object.insert("version".into(), Value::String(version.to_string()));
        object.insert("name".into(), Value::String(coord.name.clone()));
        object.insert(
            "namespace".into(),
            json!({"name": coord.namespace, "metadata_sha256": metadata_sha}),
        );
        if let Some(collection) = object
            .entry("collection")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            collection.insert("name".into(), Value::String(coord.name.clone()));
            collection.insert("href".into(), Value::String(collection_url(base, coord)));
        }
        if let Some(metadata) = object
            .entry("metadata")
            .or_insert_with(|| json!({"dependencies": {}}))
            .as_object_mut()
            && !metadata.contains_key("dependencies")
        {
            metadata.insert("dependencies".into(), json!({}));
        }
        if !object.contains_key("signatures") {
            object.insert("signatures".into(), json!([]));
        }
    }
}

fn role_search_has_results(value: &Value) -> bool {
    value
        .get("results")
        .and_then(Value::as_array)
        .is_some_and(|results| !results.is_empty())
}

fn rewrite_role_search_link(base: &str, raw: Option<&str>, current: &RoleSearchQuery) -> Value {
    let Some(raw) = raw else {
        return Value::Null;
    };
    let query = raw.split_once('?').map(|(_, query)| query).unwrap_or("");
    let mut parsed = RoleSearchQuery::parse(Some(query)).unwrap_or_default();
    if parsed.owner_username.is_none() {
        parsed.owner_username = current.owner_username.clone();
    }
    if parsed.name.is_none() {
        parsed.name = current.name.clone();
    }
    if parsed.page_size.is_none() {
        parsed.page_size = current.page_size;
    }
    let query = parsed.canonical_query_string();
    let path = format!("{}/api/v1/roles/", responses::root_relative_base(base));
    Value::String(if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    })
}

fn non_null_link<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
}

pub(super) fn rewrite_role_search(base: &str, value: &mut Value, current_query: &RoleSearchQuery) {
    if let Some(results) = value.get_mut("results").and_then(Value::as_array_mut) {
        let mut rewritten = Vec::with_capacity(results.len());
        for mut result in results.drain(..) {
            let Some(object) = result.as_object_mut() else {
                continue;
            };
            let username = object
                .get("username")
                .or_else(|| object.get("github_user"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let (Some(username), Some(name)) = (username, name) else {
                continue;
            };
            let Ok(coord) = RoleCoordinate::new(&username, &name) else {
                continue;
            };
            let local_id = format!("{}.{}", coord.namespace, coord.name);
            object.insert("id".into(), Value::String(local_id.clone()));
            object.insert("username".into(), Value::String(coord.namespace.clone()));
            object.insert("name".into(), Value::String(coord.name.clone()));
            object.remove("github_user");
            object.remove("github_repo");
            object.remove("github_branch");
            if let Some(namespace) = object
                .get_mut("summary_fields")
                .and_then(Value::as_object_mut)
                .and_then(|summary| summary.get_mut("namespace"))
                .and_then(Value::as_object_mut)
            {
                namespace.insert("id".into(), Value::String(local_id));
                namespace.insert("name".into(), Value::String(coord.namespace));
            }
            rewritten.push(result);
        }
        *results = rewritten;
    }
    let next_raw = non_null_link(value, &["next_link", "next"]).map(ToOwned::to_owned);
    let previous_raw = non_null_link(value, &["previous_link", "previous"]).map(ToOwned::to_owned);
    let next = rewrite_role_search_link(base, next_raw.as_deref(), current_query);
    let previous = rewrite_role_search_link(base, previous_raw.as_deref(), current_query);
    value["next"] = next.clone();
    value["next_link"] = next;
    value["previous"] = previous.clone();
    value["previous_link"] = previous;
}

pub(super) fn rewrite_role_versions(
    base: &str,
    role_id: &str,
    coord: &RoleCoordinate,
    value: &mut Value,
    current_query: &mut RoleVersionQuery,
) {
    if let Some(results) = value.get_mut("results").and_then(Value::as_array_mut) {
        let mut rewritten = Vec::with_capacity(results.len());
        for mut result in results.drain(..) {
            let Some(object) = result.as_object_mut() else {
                continue;
            };
            let version = object
                .get("name")
                .or_else(|| object.get("version"))
                .and_then(Value::as_str)
                .and_then(|raw| parse_role_version(raw).ok());
            let Some(version) = version else {
                continue;
            };
            object.insert(
                "download_url".into(),
                Value::String(role_download_url(base, coord, &version)),
            );
            rewritten.push(result);
        }
        *results = rewritten;
    }
    let rewrite_link = |raw: Option<&str>| -> Value {
        let Some(raw) = raw else {
            return Value::Null;
        };
        let query = raw.split_once('?').map(|(_, query)| query).unwrap_or("");
        let mut parsed = RoleVersionQuery::parse(Some(query)).unwrap_or_default();
        if parsed.page_size.is_none() {
            parsed.page_size = current_query.page_size;
        }
        if parsed.page.is_none() && parsed.page_size.is_none() {
            return Value::Null;
        }
        Value::String(responses::role_versions_link(base, role_id, &parsed))
    };
    let next = rewrite_link(non_null_link(value, &["next_link", "next"]));
    let previous = rewrite_link(non_null_link(value, &["previous_link", "previous"]));
    value["next"] = next.clone();
    value["next_link"] = next;
    value["previous"] = previous.clone();
    value["previous_link"] = previous;
}

fn status_error(status: StatusCode) -> AnsibleRepositoryError {
    let message = format!("upstream returned {status}");
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        AnsibleRepositoryError::Unavailable(message)
    } else {
        AnsibleRepositoryError::BadGateway(message)
    }
}

fn map_upstream_error(error: UpstreamError) -> AnsibleRepositoryError {
    if error.is_timeout() {
        AnsibleRepositoryError::GatewayTimeout(error.to_string())
    } else if error.is_connect() || error.is_body() {
        AnsibleRepositoryError::Unavailable(error.to_string())
    } else {
        AnsibleRepositoryError::BadGateway(error.to_string())
    }
}

fn map_handler_error(error: RepositoryHandlerError) -> AnsibleRepositoryError {
    AnsibleRepositoryError::Other(Box::new(error))
}

fn map_catalog_error(error: catalog::AnsibleCatalogError) -> AnsibleRepositoryError {
    match error {
        catalog::AnsibleCatalogError::Conflict => {
            AnsibleRepositoryError::Conflict("artifact version already exists".to_string())
        }
        other => {
            AnsibleRepositoryError::Other(Box::new(crate::error::OtherInternalError::new(other)))
        }
    }
}

fn map_archive_error(error: super::archive::ArchiveError) -> AnsibleRepositoryError {
    match error {
        super::archive::ArchiveError::TooLarge(message) => {
            AnsibleRepositoryError::PayloadTooLarge(message)
        }
        super::archive::ArchiveError::Malformed(message)
        | super::archive::ArchiveError::UnsafePath(message)
        | super::archive::ArchiveError::InvalidMetadata(message) => {
            AnsibleRepositoryError::InvalidRequest(message)
        }
        super::archive::ArchiveError::Io(error) => {
            AnsibleRepositoryError::Other(Box::new(crate::error::OtherInternalError::new(error)))
        }
    }
}

impl Repository for AnsibleProxy {
    type Error = RepositoryHandlerError;

    fn get_storage(&self) -> DynStorage {
        self.storage()
    }

    fn get_type(&self) -> &'static str {
        "ansible"
    }

    fn full_type(&self) -> &'static str {
        "ansible/proxy"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            AnsibleRepositoryConfigType::get_type_static(),
            RepositoryAuthConfigType::get_type_static(),
        ]
    }

    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn id(&self) -> Uuid {
        self.id()
    }

    fn visibility(&self) -> Visibility {
        self.visibility()
    }

    fn is_active(&self) -> bool {
        self.0.active
    }

    fn site(&self) -> Pkgly {
        self.site()
    }

    fn handle_get(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        Box::pin(async move { this.handle_read(request, false).await.map_err(Into::into) })
    }

    fn handle_head(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        Box::pin(async move { this.handle_read(request, true).await.map_err(Into::into) })
    }

    fn handle_post(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        Box::pin(async move {
            Ok(RepoResponse::unsupported_method_response(
                request.parts.method,
                this.full_type(),
            ))
        })
    }

    fn handle_put(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        Box::pin(async move {
            Ok(RepoResponse::unsupported_method_response(
                request.parts.method,
                this.full_type(),
            ))
        })
    }
}
