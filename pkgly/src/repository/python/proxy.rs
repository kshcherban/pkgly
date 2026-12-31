// ABOUTME: Proxies Python package indexes and caches distribution files.
// ABOUTME: Streams upstream project indexes to virtual repositories for merging.
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use chrono::Utc;
use futures::StreamExt;
use http::{StatusCode, request::Parts};
use nr_core::{
    database::entities::repository::{DBRepository, DBRepositoryConfig},
    repository::{
        Visibility,
        config::RepositoryConfigType,
        project::{ProxyArtifactKey, ProxyArtifactMeta},
        proxy_url::ProxyURL,
    },
    storage::StoragePath,
    utils::base64_utils,
};
use nr_storage::{DynStorage, FileContent, FileType, Storage, StorageFile, meta::RepositoryMeta};
use parking_lot::{RwLock, RwLockReadGuard};
use regex::Regex;
use serde_json::{Value, json};
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use super::{
    PythonRepositoryError, VirtualRepositoryBasePath,
    configs::{PythonProxyConfig, PythonProxyRoute, PythonRepositoryConfigType},
    utils::{html_escape, normalize_package_name},
};

const SIMPLE_INDEX_CACHE_PREFIX: &str = ".simple-index-cache";
const SIMPLE_INDEX_HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";
const SIMPLE_INDEX_JSON_CONTENT_TYPE: &str = "application/vnd.pypi.simple.v1+json";
const MAX_SIMPLE_INDEX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const META_UPSTREAM_URL: &str = "upstream_url";
const META_CONTENT_TYPE: &str = "content_type";

#[derive(Debug, Clone, PartialEq, Eq)]
enum SimpleIndexKind {
    Root,
    Package(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimpleIndexFormat {
    Html,
    Json,
}

impl SimpleIndexFormat {
    fn from_content_type(content_type: Option<&str>) -> Option<Self> {
        let media_type = content_type?.split(';').next()?.trim().to_ascii_lowercase();
        if media_type == "text/html" || media_type == "application/vnd.pypi.simple.v1+html" {
            Some(Self::Html)
        } else if media_type == SIMPLE_INDEX_JSON_CONTENT_TYPE || media_type == "application/json" {
            Some(Self::Json)
        } else {
            None
        }
    }

    fn preferred_from_accept(accept: Option<&str>) -> Self {
        let Some(accept) = accept else {
            return Self::Html;
        };
        let mut json_q: Option<f32> = None;
        let mut html_q: Option<f32> = None;
        for part in accept.split(',') {
            let mut segments = part.split(';').map(str::trim);
            let Some(media_type) = segments.next() else {
                continue;
            };
            let q = segments
                .find_map(|param| {
                    let (k, v) = param.split_once('=')?;
                    if k.trim().eq_ignore_ascii_case("q") {
                        v.trim().parse::<f32>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(1.0);
            if media_type.eq_ignore_ascii_case(SIMPLE_INDEX_JSON_CONTENT_TYPE) {
                json_q = Some(json_q.map_or(q, |prev| prev.max(q)));
            } else if media_type.eq_ignore_ascii_case("text/html")
                || media_type.eq_ignore_ascii_case("application/vnd.pypi.simple.v1+html")
            {
                html_q = Some(html_q.map_or(q, |prev| prev.max(q)));
            }
        }
        match (json_q, html_q) {
            (Some(jq), Some(hq)) if jq > hq => Self::Json,
            (Some(jq), None) if jq > 0.0 => Self::Json,
            _ => Self::Html,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Json => "json",
        }
    }

    fn default_content_type(self) -> &'static str {
        match self {
            Self::Html => SIMPLE_INDEX_HTML_CONTENT_TYPE,
            Self::Json => SIMPLE_INDEX_JSON_CONTENT_TYPE,
        }
    }
}

/// Final upstream URL used to resolve links in a streamed project index.
#[derive(Clone)]
pub(super) struct UpstreamProjectIndex(pub Url);

static DEFAULT_ROUTE: LazyLock<PythonProxyRoute> = LazyLock::new(|| PythonProxyRoute {
    url: ProxyURL::try_from(String::from("https://pypi.org/simple"))
        .unwrap_or_else(|_| panic!("valid PyPI default route")),
    name: Some("PyPI".to_string()),
});

fn normalize_routes(routes: Vec<PythonProxyRoute>) -> Vec<PythonProxyRoute> {
    if routes.is_empty() {
        vec![DEFAULT_ROUTE.clone()]
    } else {
        routes
    }
}
use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryAuthConfigType, RepositoryFactoryError,
        RepositoryRequest,
        proxy::base_proxy::{evict_proxy_cache_entry, record_proxy_cache_hit},
        proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing, ProxyIndexingError},
        utils::can_read_repository_with_auth,
    },
    utils::ResponseBuilder,
};

pub struct PythonProxyInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub routes: RwLock<Vec<PythonProxyRoute>>,
    pub client: reqwest::Client,
    pub active: bool,
    pub storage_name: String,
    pub indexer: Arc<dyn ProxyIndexing>,
}

impl std::fmt::Debug for PythonProxyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PythonProxyInner")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("visibility", &self.visibility.read())
            .field("storage_name", &self.storage_name)
            .field("active", &self.active)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct PythonProxy(pub Arc<PythonProxyInner>);

impl PythonProxy {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: PythonProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let client = crate::utils::upstream::client_builder()
            .user_agent("Pkgly Python Proxy")
            .build()
            .map_err(|err| {
                RepositoryFactoryError::InvalidConfig(
                    PythonRepositoryConfigType::get_type_static(),
                    err.to_string(),
                )
            })?;
        let storage_name = storage.storage_config().storage_config.storage_name.clone();
        let indexer: Arc<dyn ProxyIndexing> =
            Arc::new(DatabaseProxyIndexer::new(site.clone(), repository.id));
        Ok(Self(Arc::new(PythonProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site,
            routes: RwLock::new(normalize_routes(config.routes)),
            client,
            active: repository.active,
            storage_name,
            indexer,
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
    fn routes(&self) -> RwLockReadGuard<'_, Vec<PythonProxyRoute>> {
        self.0.routes.read()
    }
    fn storage_name(&self) -> &str {
        &self.0.storage_name
    }
    fn repository_slug(&self) -> &str {
        &self.0.name
    }
    fn base_repository_path(&self) -> String {
        format!(
            "/repositories/{}/{}",
            self.storage_name(),
            self.repository_slug()
        )
    }
    fn indexer(&self) -> &Arc<dyn ProxyIndexing> {
        &self.0.indexer
    }

    pub async fn handle_external_eviction(
        &self,
        path: &StoragePath,
    ) -> Result<(), PythonRepositoryError> {
        evict_python_proxy_cache_entry(self.indexer().as_ref(), path).await?;
        Ok(())
    }

    async fn download_and_cache(
        &self,
        path: &StoragePath,
        query: Option<&str>,
    ) -> Result<bool, PythonRepositoryError> {
        if path.is_directory() {
            return Ok(false);
        }
        let routes = {
            let guard = self.routes();
            guard.clone()
        };
        for route in routes.iter() {
            let Some(url) = build_url(&route.url, path.clone(), query) else {
                continue;
            };
            match crate::utils::upstream::send(&self.0.client, self.0.client.get(url.clone())).await
            {
                Ok(response) => {
                    if response.status().is_success() {
                        let bytes = response.bytes().await.map_err(|err| {
                            PythonRepositoryError::Other(Box::new(
                                crate::error::OtherInternalError::new(err),
                            ))
                        })?;
                        self.storage()
                            .save_file(self.id(), FileContent::Bytes(bytes.clone()), path)
                            .await?;

                        let canonical_path =
                            if let Some(cache_path) = cache_path_for_python_proxy(path) {
                                if cache_path != *path {
                                    if let Err(err) = self
                                        .storage()
                                        .save_file(
                                            self.id(),
                                            FileContent::Bytes(bytes.clone()),
                                            &cache_path,
                                        )
                                        .await
                                    {
                                        warn!(
                                            ?err,
                                            ?cache_path,
                                            "Failed to persist python proxy cache entry"
                                        );
                                    }
                                }
                                cache_path
                            } else {
                                path.clone()
                            };

                        record_python_proxy_cache_hit(
                            self.indexer().as_ref(),
                            &canonical_path,
                            bytes.len() as u64,
                            Some(&url),
                        )
                        .await?;
                        debug!(%url, "Cached python proxy resource");
                        return Ok(true);
                    }
                    if response.status().is_client_error() {
                        continue;
                    }
                    warn!(
                        status = ?response.status(),
                        %url,
                        "Upstream returned error while proxying python resource"
                    );
                }
                Err(err) => {
                    warn!(%url, error = %err, "Failed to reach python proxy upstream");
                }
            }
        }
        Ok(false)
    }

    async fn proxy_passthrough(
        &self,
        path: &StoragePath,
        base_path: &str,
        query: Option<&str>,
        accept: Option<&str>,
        include_body: bool,
        virtual_index: bool,
    ) -> Result<Option<RepoResponse>, PythonRepositoryError> {
        use http::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};

        let routes = {
            let guard = self.routes();
            guard.clone()
        };
        let index_kind = parse_simple_index_kind(path);
        let mut upstream_failed = false;
        for route in routes.iter() {
            let Some(url) = build_url(&route.url, path.clone(), query) else {
                upstream_failed = true;
                continue;
            };
            if !include_body {
                match crate::utils::upstream::send(&self.0.client, self.0.client.head(url.clone()))
                    .await
                {
                    Ok(response) if response.status().is_success() => {
                        return Ok(Some(build_head_response(response)));
                    }
                    Ok(response) if response.status() == StatusCode::METHOD_NOT_ALLOWED => {
                        // fall through to GET below
                    }
                    Ok(response) => {
                        if response.status().is_server_error() {
                            upstream_failed = true;
                        } else if response.status().is_client_error() {
                            continue;
                        }
                        warn!(
                            status = ?response.status(),
                            %url,
                            "Upstream head error for python proxy"
                        );
                        continue;
                    }
                    Err(err) => {
                        upstream_failed = true;
                        warn!(%url, error = %err, "Failed head request for python proxy");
                        continue;
                    }
                }
            }

            let mut upstream_request = self.0.client.get(url.clone());
            if virtual_index {
                upstream_request = upstream_request
                    .header(ACCEPT, "application/vnd.pypi.simple.v1+html, text/html");
            } else if let Some(accept) = accept {
                upstream_request = upstream_request.header(ACCEPT, accept);
            }
            match crate::utils::upstream::send(&self.0.client, upstream_request).await {
                Ok(response) => {
                    if virtual_index && response.status() == StatusCode::OK {
                        let media_type = response
                            .headers()
                            .get(CONTENT_TYPE)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.split(';').next())
                            .map(str::trim);
                        if media_type.is_none_or(|value| {
                            value.eq_ignore_ascii_case("text/html")
                                || value.eq_ignore_ascii_case("application/vnd.pypi.simple.v1+html")
                        }) {
                            let upstream_url = response.url().clone();
                            let upstream = UpstreamProjectIndex(upstream_url.clone());
                            let content_type = response
                                .headers()
                                .get(CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            let body = if let Some(kind) = index_kind.clone() {
                                stream_and_cache_virtual_index(
                                    response,
                                    self.storage(),
                                    self.id(),
                                    kind,
                                    upstream_url,
                                    content_type,
                                )
                            } else {
                                axum::body::Body::from_stream(response.bytes_stream())
                            };
                            return Ok(Some(RepoResponse::Other(
                                ResponseBuilder::ok().extension(upstream).body(body),
                            )));
                        }
                        upstream_failed = true;
                        warn!(
                            ?media_type,
                            "Unexpected media type for upstream Python project index"
                        );
                        continue;
                    }
                    if virtual_index && response.status() != StatusCode::NOT_FOUND {
                        upstream_failed = true;
                        warn!(status = %response.status(), "Failed to fetch upstream Python project index");
                        continue;
                    }
                    if response.status().is_success() {
                        if include_body {
                            let status = response.status();
                            let headers = response.headers().clone();
                            let body = response.bytes().await.map_err(|err| {
                                PythonRepositoryError::Other(Box::new(
                                    crate::error::OtherInternalError::new(err),
                                ))
                            })?;
                            let content_type_str =
                                headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
                            if let (Some(kind), Some(format)) = (
                                index_kind.as_ref(),
                                SimpleIndexFormat::from_content_type(content_type_str),
                            ) {
                                save_cached_simple_index(
                                    &self.storage(),
                                    self.id(),
                                    kind,
                                    format,
                                    body.clone(),
                                    &url,
                                    content_type_str,
                                )
                                .await;
                            }
                            let mut builder = ResponseBuilder::default().status(status);
                            if let Some(content_type) = headers.get(CONTENT_TYPE) {
                                builder = builder.header(CONTENT_TYPE, content_type.clone());
                            }
                            let body_vec = rewrite_index_body(
                                &body,
                                SimpleIndexFormat::from_content_type(content_type_str),
                                base_path,
                                &url,
                            );
                            builder = builder.header(CONTENT_LENGTH, body_vec.len().to_string());
                            return Ok(Some(RepoResponse::Other(builder.body(body_vec))));
                        } else {
                            return Ok(Some(build_head_response(response)));
                        }
                    }
                    if response.status().is_server_error() {
                        upstream_failed = true;
                    } else if response.status().is_client_error() {
                        continue;
                    }
                    warn!(
                        status = ?response.status(),
                        %url,
                        "Upstream error for python proxy"
                    );
                }
                Err(err) => {
                    upstream_failed = true;
                    warn!(%url, error = %err, "Failed to reach python proxy upstream");
                }
            }
        }
        if upstream_failed {
            if let Some(fallback) = fallback_simple_index(
                &self.storage(),
                self.id(),
                path,
                base_path,
                accept,
                include_body,
                virtual_index,
            )
            .await?
            {
                return Ok(Some(fallback));
            }
        }
        if virtual_index && upstream_failed {
            return Ok(Some(RepoResponse::basic_text_response(
                StatusCode::BAD_GATEWAY,
                "Upstream Python project index unavailable",
            )));
        }
        Ok(None)
    }
}

impl Repository for PythonProxy {
    type Error = PythonRepositoryError;

    fn get_storage(&self) -> DynStorage {
        self.storage()
    }

    fn get_type(&self) -> &'static str {
        "python"
    }

    fn full_type(&self) -> &'static str {
        "python/proxy"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            PythonRepositoryConfigType::get_type_static(),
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

    async fn reload(&self) -> Result<(), RepositoryFactoryError> {
        let config = DBRepositoryConfig::<PythonProxyConfig>::get_config(
            self.id(),
            PythonRepositoryConfigType::get_type_static(),
            self.site().as_ref(),
        )
        .await?
        .map(|cfg| cfg.value.0)
        .unwrap_or_default();
        let mut routes = self.0.routes.write();
        *routes = normalize_routes(config.routes);
        Ok(())
    }

    fn handle_get(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move {
            let query = request.parts.uri.query().map(|q| q.to_string());
            let can_read = if request.authentication.is_virtual_repository() {
                true
            } else {
                can_read_repository_with_auth(
                    &request.authentication,
                    this.visibility(),
                    this.id(),
                    this.site().as_ref(),
                    &request.auth_config,
                )
                .await?
            };
            if !can_read {
                return Ok(RepoResponse::unauthorized());
            }

            let base_path = request_repository_base(&request.parts, this.base_repository_path());
            let accept = request
                .parts
                .headers
                .get(http::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let virtual_index = request
                .parts
                .extensions
                .get::<VirtualRepositoryBasePath>()
                .is_some();
            let path = request.path;

            if path.is_directory() {
                if let Some(response) = this
                    .proxy_passthrough(
                        &path,
                        &base_path,
                        query.as_deref(),
                        accept.as_deref(),
                        true,
                        virtual_index,
                    )
                    .await?
                {
                    return Ok(response);
                }
                return Ok(RepoResponse::basic_text_response(
                    StatusCode::NOT_FOUND,
                    "Directory not found",
                ));
            }

            let cache_path = cache_path_for_python_proxy(&path);

            if let Some(file) = this.storage().open_file(this.id(), &path).await? {
                return Ok(file.into());
            }

            if let Some(cache_path) = &cache_path {
                if let Some(file) = this.storage().open_file(this.id(), cache_path).await? {
                    return Ok(file.into());
                }
            }

            if this.download_and_cache(&path, query.as_deref()).await? {
                if let Some(file) = this.storage().open_file(this.id(), &path).await? {
                    return Ok(file.into());
                }
                if let Some(cache_path) = &cache_path {
                    if let Some(file) = this.storage().open_file(this.id(), cache_path).await? {
                        return Ok(file.into());
                    }
                }
            }

            if let Some(response) = this
                .proxy_passthrough(
                    &path,
                    &base_path,
                    query.as_deref(),
                    accept.as_deref(),
                    true,
                    false,
                )
                .await?
            {
                return Ok(response);
            }

            Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "File not found",
            ))
        }
    }

    fn handle_head(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move {
            let query = request.parts.uri.query().map(|q| q.to_string());
            let can_read = if request.authentication.is_virtual_repository() {
                true
            } else {
                can_read_repository_with_auth(
                    &request.authentication,
                    this.visibility(),
                    this.id(),
                    this.site().as_ref(),
                    &request.auth_config,
                )
                .await?
            };
            if !can_read {
                return Ok(RepoResponse::unauthorized());
            }

            let base_path = request_repository_base(&request.parts, this.base_repository_path());
            let accept = request
                .parts
                .headers
                .get(http::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let path = request.path;

            if path.is_directory() {
                if let Some(response) = this
                    .proxy_passthrough(
                        &path,
                        &base_path,
                        query.as_deref(),
                        accept.as_deref(),
                        false,
                        false,
                    )
                    .await?
                {
                    return Ok(response);
                }
                return Ok(RepoResponse::basic_text_response(
                    StatusCode::NOT_FOUND,
                    "Directory not found",
                ));
            }

            let cache_path = cache_path_for_python_proxy(&path);

            if let Some(meta) = this
                .storage()
                .get_file_information(this.id(), &path)
                .await?
            {
                return Ok(meta.into());
            }

            if let Some(cache_path) = &cache_path {
                if let Some(meta) = this
                    .storage()
                    .get_file_information(this.id(), cache_path)
                    .await?
                {
                    return Ok(meta.into());
                }
            }

            if this.download_and_cache(&path, query.as_deref()).await? {
                if let Some(meta) = this
                    .storage()
                    .get_file_information(this.id(), &path)
                    .await?
                {
                    return Ok(meta.into());
                }
                if let Some(cache_path) = &cache_path {
                    if let Some(meta) = this
                        .storage()
                        .get_file_information(this.id(), cache_path)
                        .await?
                    {
                        return Ok(meta.into());
                    }
                }
            }

            if let Some(response) = this
                .proxy_passthrough(
                    &path,
                    &base_path,
                    query.as_deref(),
                    accept.as_deref(),
                    false,
                    false,
                )
                .await?
            {
                return Ok(response);
            }

            Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "File not found",
            ))
        }
    }
}

const PYTHON_PROXY_SUFFIXES: [&str; 7] = [
    ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tar", ".zip", ".whl",
];

fn strip_python_suffix(file_name: &str) -> &str {
    for suffix in PYTHON_PROXY_SUFFIXES {
        if file_name.ends_with(suffix) {
            return &file_name[..file_name.len() - suffix.len()];
        }
    }
    file_name
}

fn python_proxy_name_version(file_name: &str) -> Option<(String, String)> {
    let stem = strip_python_suffix(file_name);
    let mut search = stem.match_indices('-').collect::<Vec<_>>();
    search.sort_by_key(|(idx, _)| *idx);
    for (idx, _) in search {
        if idx + 1 >= stem.len() {
            continue;
        }
        let remainder = &stem[idx + 1..];
        let trimmed = if remainder.starts_with(['v', 'V']) {
            &remainder[1..]
        } else {
            remainder
        };
        if trimmed.is_empty()
            || !trimmed
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
        {
            continue;
        }
        let version_end = trimmed.find('-').unwrap_or(trimmed.len());
        if version_end == 0 {
            continue;
        }
        let version = trimmed[..version_end].to_string();
        let name = stem[..idx].to_string();
        if name.is_empty() || version.is_empty() {
            continue;
        }
        return Some((name, version));
    }
    None
}

fn storage_file_name(path: &StoragePath) -> Option<String> {
    path.clone().into_iter().last().map(String::from)
}

fn canonical_cache_path(path: &StoragePath) -> String {
    path.to_string()
}

pub(super) fn python_proxy_meta_from_cache_path(
    path: &StoragePath,
    size: u64,
    upstream_url: Option<&Url>,
) -> Option<ProxyArtifactMeta> {
    let file_name = storage_file_name(path)?;
    let (package_name, version) = python_proxy_name_version(&file_name)?;
    let mut builder = ProxyArtifactMeta::builder(
        package_name.clone(),
        normalize_package_name(&package_name),
        canonical_cache_path(path),
    )
    .version(version)
    .size(size)
    .fetched_at(Utc::now());
    if let Some(url) = upstream_url {
        builder = builder.upstream_url(url.to_string());
    }
    Some(builder.build())
}

pub(super) fn python_proxy_key_from_cache_path(path: &StoragePath) -> Option<ProxyArtifactKey> {
    let file_name = storage_file_name(path)?;
    let (package_name, version) = python_proxy_name_version(&file_name)?;
    Some(ProxyArtifactKey {
        package_key: normalize_package_name(&package_name),
        version: Some(version),
        cache_path: Some(canonical_cache_path(path)),
    })
}

pub(super) async fn record_python_proxy_cache_hit(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
    size: u64,
    upstream_url: Option<&Url>,
) -> Result<(), ProxyIndexingError> {
    let meta = python_proxy_meta_from_cache_path(path, size, upstream_url);
    record_proxy_cache_hit(indexer, meta).await
}

pub(super) async fn evict_python_proxy_cache_entry(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
) -> Result<(), ProxyIndexingError> {
    let key = python_proxy_key_from_cache_path(path);
    evict_proxy_cache_entry(indexer, key).await
}

fn cache_path_for_python_proxy(path: &StoragePath) -> Option<StoragePath> {
    if path.is_directory() {
        return None;
    }
    let components: Vec<String> = path
        .clone()
        .into_iter()
        .map(|component| component.to_string())
        .collect();
    if components.is_empty() {
        return None;
    }
    if matches!(components.first().map(String::as_str), Some("packages")) {
        return Some(path.clone());
    }
    if components.len() >= 3 && matches!(components.first().map(String::as_str), Some("simple")) {
        let package = components.get(1)?.clone();
        let file_name = components.last()?.clone();
        let normalized = normalize_package_name(&package);
        return Some(StoragePath::from(format!(
            "packages/{}/{}",
            normalized, file_name
        )));
    }
    None
}

fn parse_simple_index_kind(path: &StoragePath) -> Option<SimpleIndexKind> {
    if !path.is_directory() {
        return None;
    }
    let components: Vec<String> = path
        .clone()
        .into_iter()
        .map(|component| component.to_string())
        .filter(|component| !component.is_empty())
        .collect();
    match components.as_slice() {
        [first] if first == "simple" => Some(SimpleIndexKind::Root),
        [first, package] if first == "simple" => Some(SimpleIndexKind::Package(package.clone())),
        _ => None,
    }
}

fn simple_index_cache_path(kind: &SimpleIndexKind, format: SimpleIndexFormat) -> StoragePath {
    let ext = format.extension();
    match kind {
        SimpleIndexKind::Root => {
            StoragePath::from(format!("{SIMPLE_INDEX_CACHE_PREFIX}/root.{ext}"))
        }
        SimpleIndexKind::Package(package) => {
            let normalized = normalize_package_name(package);
            StoragePath::from(format!(
                "{SIMPLE_INDEX_CACHE_PREFIX}/packages/{normalized}.{ext}"
            ))
        }
    }
}

fn is_python_distribution_file(file_name: &str) -> bool {
    PYTHON_PROXY_SUFFIXES
        .iter()
        .any(|suffix| file_name.ends_with(suffix))
}

fn base64_to_hex(base64_hash: &str) -> Option<String> {
    let bytes = base64_utils::decode(base64_hash).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn rewrite_index_body(
    raw: &[u8],
    format: Option<SimpleIndexFormat>,
    base_path: &str,
    upstream_url: &Url,
) -> Vec<u8> {
    let rewritten = match format {
        Some(SimpleIndexFormat::Html) => rewrite_simple_html(raw, base_path, upstream_url),
        Some(SimpleIndexFormat::Json) => rewrite_simple_json(raw, base_path, upstream_url),
        None => None,
    };
    rewritten.unwrap_or_else(|| raw.to_vec())
}

fn stream_and_cache_virtual_index(
    response: reqwest::Response,
    storage: DynStorage,
    repository_id: Uuid,
    kind: SimpleIndexKind,
    upstream_url: Url,
    content_type: Option<String>,
) -> axum::body::Body {
    struct StreamCacheState<S> {
        stream: S,
        storage: DynStorage,
        repository_id: Uuid,
        kind: SimpleIndexKind,
        upstream_url: Url,
        content_type: Option<String>,
        buf: Vec<u8>,
        overflow: bool,
        finished: bool,
    }

    let state = StreamCacheState {
        stream: response.bytes_stream(),
        storage,
        repository_id,
        kind,
        upstream_url,
        content_type,
        buf: Vec::new(),
        overflow: false,
        finished: false,
    };

    let body_stream = futures::stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        match state.stream.next().await {
            Some(Ok(chunk)) => {
                if !state.overflow {
                    if state.buf.len().saturating_add(chunk.len()) <= MAX_SIMPLE_INDEX_CACHE_BYTES {
                        state.buf.extend_from_slice(&chunk);
                    } else {
                        state.overflow = true;
                        state.buf.clear();
                    }
                }
                Some((Ok::<Bytes, reqwest::Error>(chunk), state))
            }
            Some(Err(err)) => {
                state.finished = true;
                Some((Err(err), state))
            }
            None => {
                state.finished = true;
                if !state.overflow && !state.buf.is_empty() {
                    save_cached_simple_index(
                        &state.storage,
                        state.repository_id,
                        &state.kind,
                        SimpleIndexFormat::Html,
                        Bytes::from(std::mem::take(&mut state.buf)),
                        &state.upstream_url,
                        state.content_type.as_deref(),
                    )
                    .await;
                }
                None
            }
        }
    });

    axum::body::Body::from_stream(body_stream)
}

async fn save_cached_simple_index(
    storage: &DynStorage,
    repository_id: Uuid,
    kind: &SimpleIndexKind,
    format: SimpleIndexFormat,
    body: Bytes,
    upstream_url: &Url,
    content_type: Option<&str>,
) {
    let cache_path = simple_index_cache_path(kind, format);
    if let Err(err) = storage
        .save_file(repository_id, FileContent::Bytes(body), &cache_path)
        .await
    {
        warn!(?err, ?cache_path, "Failed to cache python simple index");
        return;
    }

    let mut meta = RepositoryMeta::default();
    meta.insert(META_UPSTREAM_URL, upstream_url.to_string());
    meta.insert(
        META_CONTENT_TYPE,
        content_type.unwrap_or_else(|| format.default_content_type()),
    );
    if let Err(err) = storage
        .put_repository_meta(repository_id, &cache_path, meta)
        .await
    {
        warn!(
            ?err,
            ?cache_path,
            "Failed to persist python simple index metadata"
        );
    }
}

async fn load_cached_simple_index(
    storage: &DynStorage,
    repository_id: Uuid,
    kind: &SimpleIndexKind,
    format: SimpleIndexFormat,
    base_path: &str,
    include_body: bool,
    virtual_index: bool,
) -> Result<Option<RepoResponse>, PythonRepositoryError> {
    use http::header::{CONTENT_LENGTH, CONTENT_TYPE};

    let cache_path = simple_index_cache_path(kind, format);
    let Some(StorageFile::File { meta, content }) =
        storage.open_file(repository_id, &cache_path).await?
    else {
        return Ok(None);
    };

    let size_hint = usize::try_from(meta.file_type().file_size).unwrap_or(0);
    let raw = content.read_to_vec(size_hint).await.map_err(|err| {
        PythonRepositoryError::Other(Box::new(crate::error::OtherInternalError::new(err)))
    })?;

    let repo_meta = storage
        .get_repository_meta(repository_id, &cache_path)
        .await
        .ok()
        .flatten();
    let content_type = repo_meta
        .as_ref()
        .and_then(|m| m.get(META_CONTENT_TYPE))
        .unwrap_or_else(|| format.default_content_type())
        .to_string();
    let upstream_url = repo_meta
        .as_ref()
        .and_then(|m| m.get(META_UPSTREAM_URL))
        .and_then(|value| Url::parse(value).ok());

    if virtual_index {
        let mut builder = ResponseBuilder::ok()
            .header(CONTENT_TYPE, content_type)
            .header(CONTENT_LENGTH, raw.len().to_string());
        if let Some(url) = upstream_url {
            builder = builder.extension(UpstreamProjectIndex(url));
        }
        let response = if include_body {
            builder.body(raw)
        } else {
            builder.empty()
        };
        return Ok(Some(RepoResponse::Other(response)));
    }

    let body = match upstream_url {
        Some(ref url) => rewrite_index_body(&raw, Some(format), base_path, url),
        None => raw,
    };
    let builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, body.len().to_string());
    let response = if include_body {
        builder.body(body)
    } else {
        builder.empty()
    };
    Ok(Some(RepoResponse::Other(response)))
}

async fn synthesize_root_simple_index(
    storage: &DynStorage,
    repository_id: Uuid,
    format: SimpleIndexFormat,
) -> Result<Option<Vec<u8>>, PythonRepositoryError> {
    let Some(entries) = storage
        .stream_directory(repository_id, &StoragePath::from("packages/"))
        .await?
    else {
        return Ok(None);
    };
    let items = nr_storage::collect_directory_stream(entries).await?;
    let mut packages = BTreeSet::new();
    for item in items {
        let name = item.name();
        if item.file_type().is_directory() && !name.starts_with('.') {
            packages.insert(name.to_string());
        }
    }
    if packages.is_empty() {
        return Ok(None);
    }

    let body = match format {
        SimpleIndexFormat::Html => {
            let mut html = String::from(
                "<!DOCTYPE html>\n<html>\n  <head>\n    <meta charset=\"utf-8\">\n    <meta name=\"pypi:repository-version\" content=\"1.1\">\n    <title>Simple index</title>\n  </head>\n  <body>\n",
            );
            for package in packages {
                let escaped = html_escape(&package);
                html.push_str(&format!("    <a href=\"{escaped}/\">{escaped}</a><br/>\n"));
            }
            html.push_str("  </body>\n</html>\n");
            html.into_bytes()
        }
        SimpleIndexFormat::Json => {
            let projects: Vec<Value> = packages
                .into_iter()
                .map(|name| json!({ "name": name }))
                .collect();
            let payload = json!({
                "meta": { "api-version": "1.1" },
                "projects": projects,
            });
            serde_json::to_vec(&payload)?
        }
    };
    Ok(Some(body))
}

async fn synthesize_package_simple_index(
    storage: &DynStorage,
    repository_id: Uuid,
    package: &str,
    format: SimpleIndexFormat,
) -> Result<Option<Vec<u8>>, PythonRepositoryError> {
    let normalized = normalize_package_name(package);
    let package_dir = StoragePath::from(format!("packages/{normalized}/"));
    let Some(entries) = storage
        .stream_directory(repository_id, &package_dir)
        .await?
    else {
        return Ok(None);
    };
    let items = nr_storage::collect_directory_stream(entries).await?;
    let mut files: Vec<(String, Option<String>)> = items
        .iter()
        .filter_map(|item| {
            let FileType::File(file_meta) = item.file_type() else {
                return None;
            };
            let name = item.name();
            if name.starts_with('.')
                || name.ends_with(".nr-meta")
                || !is_python_distribution_file(name)
            {
                return None;
            }
            let sha256 = file_meta
                .file_hash
                .sha2_256
                .as_deref()
                .and_then(base64_to_hex);
            Some((name.to_string(), sha256))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    if files.is_empty() {
        return Ok(None);
    }

    let body = match format {
        SimpleIndexFormat::Html => {
            let escaped_pkg = html_escape(&normalized);
            let mut html = format!(
                "<!DOCTYPE html>\n<html>\n  <head>\n    <meta charset=\"utf-8\">\n    <meta name=\"pypi:repository-version\" content=\"1.1\">\n    <title>Links for {escaped_pkg}</title>\n  </head>\n  <body>\n    <h1>Links for {escaped_pkg}</h1>\n"
            );
            for (file_name, sha256) in files {
                let mut href = format!("../../packages/{normalized}/{file_name}");
                if let Some(hex) = sha256 {
                    href.push_str("#sha256=");
                    href.push_str(&hex);
                }
                html.push_str(&format!(
                    "    <a href=\"{}\">{}</a><br/>\n",
                    html_escape(&href),
                    html_escape(&file_name)
                ));
            }
            html.push_str("  </body>\n</html>\n");
            html.into_bytes()
        }
        SimpleIndexFormat::Json => {
            let json_files: Vec<Value> = files
                .into_iter()
                .map(|(file_name, sha256)| {
                    let hashes = match sha256 {
                        Some(hex) => json!({ "sha256": hex }),
                        None => json!({}),
                    };
                    json!({
                        "filename": file_name,
                        "url": format!("../../packages/{normalized}/{file_name}"),
                        "hashes": hashes,
                    })
                })
                .collect();
            let payload = json!({
                "meta": { "api-version": "1.1" },
                "name": normalized,
                "files": json_files,
            });
            serde_json::to_vec(&payload)?
        }
    };
    Ok(Some(body))
}

async fn fallback_simple_index(
    storage: &DynStorage,
    repository_id: Uuid,
    path: &StoragePath,
    base_path: &str,
    accept: Option<&str>,
    include_body: bool,
    virtual_index: bool,
) -> Result<Option<RepoResponse>, PythonRepositoryError> {
    use http::header::{CONTENT_LENGTH, CONTENT_TYPE};

    let Some(kind) = parse_simple_index_kind(path) else {
        return Ok(None);
    };
    let format = if virtual_index {
        SimpleIndexFormat::Html
    } else {
        SimpleIndexFormat::preferred_from_accept(accept)
    };

    if let Some(cached) = load_cached_simple_index(
        storage,
        repository_id,
        &kind,
        format,
        base_path,
        include_body,
        virtual_index,
    )
    .await?
    {
        return Ok(Some(cached));
    }

    let synthesized = match &kind {
        SimpleIndexKind::Root => {
            synthesize_root_simple_index(storage, repository_id, format).await?
        }
        SimpleIndexKind::Package(pkg) => {
            synthesize_package_simple_index(storage, repository_id, pkg, format).await?
        }
    };

    let Some(body) = synthesized else {
        return Ok(None);
    };
    let builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, format.default_content_type())
        .header(CONTENT_LENGTH, body.len().to_string());
    let response = if include_body {
        builder.body(body)
    } else {
        builder.empty()
    };
    Ok(Some(RepoResponse::Other(response)))
}

#[cfg(test)]
mod tests;

fn build_head_response(response: reqwest::Response) -> RepoResponse {
    use http::header::{CONTENT_LENGTH, CONTENT_TYPE};

    let status = response.status();
    let headers = response.headers().clone();
    let mut builder = ResponseBuilder::default().status(status);
    if let Some(content_type) = headers.get(CONTENT_TYPE) {
        builder = builder.header(CONTENT_TYPE, content_type.clone());
    }
    if let Some(content_length) = headers.get(CONTENT_LENGTH) {
        builder = builder.header(CONTENT_LENGTH, content_length.clone());
    }
    RepoResponse::Other(builder.empty())
}

fn rewrite_simple_html(body: &[u8], base_path: &str, upstream_base: &Url) -> Option<Vec<u8>> {
    let html = std::str::from_utf8(body).ok()?;
    let normalized_base = normalize_base_path(base_path);
    let rewritten = HREF_REGEX.replace_all(html, |caps: &regex::Captures<'_>| {
        let original = &caps[1];
        match resolve_upstream_link(original, upstream_base) {
            Some(resolved) => format!("href=\"{}\"", build_local_url(&resolved, &normalized_base)),
            None => caps[0].to_string(),
        }
    });
    let rewritten = replace_absolute_urls(&rewritten, &normalized_base, upstream_base);
    Some(rewritten.into_bytes())
}

fn rewrite_simple_json(body: &[u8], base_path: &str, upstream_base: &Url) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(body).ok()?;
    let normalized_base = normalize_base_path(base_path);
    rewrite_json_value(&mut value, &normalized_base, upstream_base);
    serde_json::to_vec(&value).ok()
}

fn rewrite_json_value(value: &mut Value, normalized_base: &str, upstream_base: &Url) {
    let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) else {
        return;
    };
    for file in files {
        let Some(url_field) = file.get_mut("url") else {
            continue;
        };
        let Some(raw) = url_field.as_str() else {
            continue;
        };
        if let Some(resolved) = resolve_upstream_link(raw, upstream_base) {
            *url_field = Value::String(build_local_url(&resolved, normalized_base));
        } else if let Some(rewritten) = rewrite_known_host_url(raw, normalized_base, upstream_base)
        {
            *url_field = Value::String(rewritten);
        }
    }
}

fn normalize_base_path(base_path: &str) -> String {
    if base_path.ends_with('/') {
        base_path.to_string()
    } else {
        format!("{}/", base_path)
    }
}

fn request_repository_base(parts: &Parts, proxy_repository_base: String) -> String {
    parts
        .extensions
        .get::<VirtualRepositoryBasePath>()
        .map_or(proxy_repository_base, |base| base.0.clone())
}

fn resolve_upstream_link(original: &str, upstream_base: &Url) -> Option<Url> {
    if let Ok(parsed) = Url::parse(original) {
        let host = parsed.host_str()?;
        if is_allowed_host(host, upstream_base) {
            return Some(parsed);
        }
        return None;
    }
    upstream_base.join(original).ok()
}

fn rewrite_known_host_url(
    original: &str,
    normalized_base: &str,
    upstream_base: &Url,
) -> Option<String> {
    let parsed = Url::parse(original).ok()?;
    let host = parsed.host_str()?;
    if !is_allowed_host(host, upstream_base) {
        return None;
    }
    Some(build_local_url(&parsed, normalized_base))
}

fn build_local_url(resolved: &Url, normalized_base: &str) -> String {
    let mut path = normalized_base.to_string();
    path.push_str(resolved.path().trim_start_matches('/'));
    if let Some(query) = resolved.query() {
        path.push('?');
        path.push_str(query);
    }
    if let Some(fragment) = resolved.fragment() {
        path.push('#');
        path.push_str(fragment);
    }
    path
}

pub(super) fn rewrite_virtual_index_href(
    href: &str,
    repository_base: &str,
    upstream: &Url,
) -> Option<String> {
    let resolved = resolve_upstream_link(href, upstream)?;
    Some(build_local_url(&resolved, repository_base))
}

fn replace_absolute_urls(input: &str, normalized_base: &str, upstream_base: &Url) -> String {
    let mut output = input.to_string();
    output = output
        .replace("https://files.pythonhosted.org/", normalized_base)
        .replace("http://files.pythonhosted.org/", normalized_base);

    if let Some(host) = upstream_base.host_str() {
        let https = format!("https://{host}/");
        let http = format!("http://{host}/");
        output = output.replace(&https, normalized_base);
        output = output.replace(&http, normalized_base);
    }
    output
}

fn is_allowed_host(host: &str, upstream_base: &Url) -> bool {
    let upstream_host = upstream_base.host_str().unwrap_or_default();
    host == upstream_host || host.ends_with("pythonhosted.org")
}

fn build_url(base: &ProxyURL, path: StoragePath, query: Option<&str>) -> Option<Url> {
    let mut upstream = Url::parse(base.as_ref()).ok()?;
    let path_string = path.to_string();
    let mut segments: Vec<&str> = path_string
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.first().map(|s| *s) == Some("simple")
        && segments.get(1).map(|s| *s) == Some("packages")
    {
        segments.remove(0);
    }
    if segments.first().map(|s| *s) == Some("packages") {
        if upstream.host_str() == Some("pypi.org") {
            if let Err(err) = upstream.set_host(Some("files.pythonhosted.org")) {
                warn!(?err, "Failed to set upstream host for python proxy");
                return None;
            }
            upstream.set_path("");
        }
    }
    {
        let mut path_segments = match upstream.path_segments_mut() {
            Ok(segments_mut) => segments_mut,
            Err(_) => {
                warn!("Upstream URL cannot be a base");
                return None;
            }
        };
        path_segments.clear();
        for segment in &segments {
            path_segments.push(segment);
        }
    }
    if path_string.ends_with('/') {
        let mut current = upstream.path().to_string();
        if !current.ends_with('/') {
            current.push('/');
            upstream.set_path(&current);
        }
    }
    upstream.set_query(query);
    Some(upstream)
}
static HREF_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"href="([^"]+)""#).unwrap_or_else(|e| panic!("Invalid Regex: {}", e))
});
