// ABOUTME: Forwards Go module and checksum database requests to upstream proxies.
// ABOUTME: Caches and indexes artifacts fetched through Go proxy repositories.

use chrono::Utc;
use http::{
    StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nr_core::{
    database::entities::repository::DBRepository,
    repository::{
        Visibility,
        config::RepositoryConfigType,
        project::{ProxyArtifactKey, ProxyArtifactMeta},
        proxy_url::ProxyURL,
    },
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, Storage};
use parking_lot::RwLock;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use super::{
    configs::{GoProxyConfig, GoProxyRoute, GoRepositoryConfigType},
    utils::{GoModuleRequest, GoRequestType, encode_proxy_case},
};

use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryFactoryError, RepositoryHandlerError,
        RepositoryRequest,
        proxy::base_proxy::{evict_proxy_cache_entry, record_proxy_cache_hit},
        proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing, ProxyIndexingError},
        utils::can_read_repository_with_auth,
    },
    repository::{RepositoryAuthConfigType, go::GoRepositoryError},
};

// Default Go proxy route
static DEFAULT_GO_PROXY_ROUTE: LazyLock<GoProxyRoute> = LazyLock::new(|| GoProxyRoute {
    url: ProxyURL::try_from(String::from("https://proxy.golang.org"))
        .unwrap_or_else(|_| panic!("valid Go proxy default route")),
    name: Some("Go Official Proxy".to_string()),
    priority: Some(0),
});

const DEFAULT_SUMDB_BASE_URL: &str = "https://sum.golang.org";
const SUMDB_CACHE_PREFIX: &str = "sumdb-cache";

struct GoCacheContext<'a> {
    id: Uuid,
    storage: &'a DynStorage,
    routes: &'a [GoProxyRoute],
    client: &'a reqwest::Client,
    cache_ttl: u64,
    indexer: &'a dyn ProxyIndexing,
}

struct CachedEntry {
    content: Vec<u8>,
    is_fresh: bool,
    from_legacy_key: Option<String>,
}

fn is_immutable_request(request_type: &GoRequestType) -> bool {
    matches!(
        request_type,
        GoRequestType::VersionInfo
            | GoRequestType::GoMod
            | GoRequestType::ModuleZip
            | GoRequestType::GoModWithoutVersion
    )
}

fn is_cache_valid_at(cache_time: u64, cache_ttl: u64) -> bool {
    let current_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    current_time.saturating_sub(cache_time) < cache_ttl
}

fn is_immutable_sumdb_request(request_type: &GoRequestType, sumdb_path: &str) -> bool {
    match request_type {
        GoRequestType::SumdbLookup => true,
        GoRequestType::SumdbTile => {
            let segments: Vec<&str> = sumdb_path.split('/').collect();
            !segments
                .iter()
                .take(segments.len().saturating_sub(1))
                .any(|seg| seg.ends_with(".p"))
        }
        _ => false,
    }
}

fn sumdb_default_content_type(request_type: &GoRequestType) -> &'static str {
    match request_type {
        GoRequestType::SumdbTile => "application/octet-stream",
        _ => "text/plain; charset=utf-8",
    }
}

fn invalid_request_error(message: impl Into<String>) -> RepositoryHandlerError {
    RepositoryHandlerError::Other(Box::new(
        crate::utils::bad_request::BadRequestErrors::Other(message.into()),
    ))
}

fn validate_sumdb_cache_path(sumdb_path: &str) -> Result<StoragePath, RepositoryHandlerError> {
    if sumdb_path.is_empty()
        || sumdb_path.starts_with('/')
        || sumdb_path.ends_with('/')
        || sumdb_path.contains(['\\', '\0', '?', '#', ':'])
    {
        return Err(invalid_request_error(format!(
            "Invalid sumdb path: {sumdb_path}"
        )));
    }

    let lower = sumdb_path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(invalid_request_error(format!(
            "Invalid encoded sumdb path: {sumdb_path}"
        )));
    }

    if !(sumdb_path.starts_with("lookup/") || sumdb_path.starts_with("tile/")) {
        return Err(invalid_request_error(format!(
            "Unsupported sumdb cache prefix: {sumdb_path}"
        )));
    }

    let segments: Vec<&str> = sumdb_path.split('/').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|seg| seg.is_empty() || *seg == "." || *seg == "..")
    {
        return Err(invalid_request_error(format!(
            "Invalid sumdb path segment: {sumdb_path}"
        )));
    }

    Ok(StoragePath::from(format!(
        "{SUMDB_CACHE_PREFIX}/{sumdb_path}"
    )))
}

fn legacy_cache_key(request: &GoModuleRequest) -> Option<String> {
    let version = request
        .version
        .as_ref()
        .map(|version| encode_proxy_case(version.as_str()));
    match &request.request_type {
        GoRequestType::ListVersions => Some(format!("list:{}", request.module_path.as_str())),
        GoRequestType::VersionInfo => Some(format!(
            "info:{}:{}",
            request.module_path.as_str(),
            version.as_deref()?
        )),
        GoRequestType::GoMod => Some(format!(
            "mod:{}:{}",
            request.module_path.as_str(),
            version.as_deref()?
        )),
        GoRequestType::ModuleZip => Some(format!(
            "zip:{}:{}",
            request.module_path.as_str(),
            version.as_deref()?
        )),
        GoRequestType::Latest => Some(format!("latest:{}", request.module_path.as_str())),
        GoRequestType::GoModWithoutVersion => {
            Some(format!("mod-no-version:{}", request.module_path.as_str()))
        }
        GoRequestType::SumdbSupported | GoRequestType::SumdbLookup | GoRequestType::SumdbTile => {
            None
        }
    }
}

fn build_proxy_url(
    base_url: &str,
    request: &GoModuleRequest,
) -> Result<String, RepositoryHandlerError> {
    let module_path = encode_proxy_case(request.module_path.as_str());
    let version = request
        .version
        .as_ref()
        .map(|version| encode_proxy_case(version.as_str()));

    let url_path = match &request.request_type {
        GoRequestType::ListVersions => format!("{}/@v/list", module_path),
        GoRequestType::VersionInfo => {
            let version = version.as_deref().ok_or_else(|| {
                invalid_request_error("Version required for version info request")
            })?;
            format!("{}/@v/{}.info", module_path, version)
        }
        GoRequestType::GoMod => {
            let version = version
                .as_deref()
                .ok_or_else(|| invalid_request_error("Version required for go.mod request"))?;
            format!("{}/@v/{}.mod", module_path, version)
        }
        GoRequestType::ModuleZip => {
            let version = version
                .as_deref()
                .ok_or_else(|| invalid_request_error("Version required for module zip request"))?;
            format!("{}/@v/{}.zip", module_path, version)
        }
        GoRequestType::Latest => format!("{}/@latest", module_path),
        GoRequestType::GoModWithoutVersion => format!("{}/@latest/go.mod", module_path),
        GoRequestType::SumdbSupported | GoRequestType::SumdbLookup | GoRequestType::SumdbTile => {
            return Err(invalid_request_error(
                "Sumdb requests should be handled separately",
            ));
        }
    };

    let full_url = if base_url.ends_with('/') {
        format!("{base_url}{url_path}")
    } else {
        format!("{base_url}/{url_path}")
    };

    Url::parse(&full_url).map_err(|e| invalid_request_error(format!("Invalid proxy URL: {e}")))?;
    Ok(full_url)
}

async fn get_cached_content_from(
    storage: &DynStorage,
    repo_id: Uuid,
    cache_key: &str,
) -> Result<Option<(Vec<u8>, u64)>, RepositoryHandlerError> {
    let cache_path = StoragePath::from(format!("go-proxy-cache/{cache_key}"));

    match storage.open_file(repo_id, &cache_path).await {
        Ok(Some(nr_storage::StorageFile::File { meta, content })) => {
            let size_hint = usize::try_from(meta.file_type.file_size).unwrap_or(0);
            match content.read_to_vec(size_hint).await {
                Ok(bytes) if bytes.len() >= 8 => {
                    let cache_time = u64::from_be_bytes([
                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6],
                        bytes[7],
                    ]);
                    Ok(Some((bytes[8..].to_vec(), cache_time)))
                }
                Ok(_) => {
                    debug!(cache_key = %cache_key, "Ignoring truncated cache entry");
                    Ok(None)
                }
                Err(e) => {
                    warn!(cache_key = %cache_key, error = %e, "Failed to read cache file content");
                    Ok(None)
                }
            }
        }
        Ok(Some(_)) | Ok(None) => {
            debug!(cache_key = %cache_key, "No cache entry found or not a file");
            Ok(None)
        }
        Err(e) => {
            warn!(cache_key = %cache_key, error = %e, "Error opening cache file");
            Ok(None)
        }
    }
}

async fn cache_content_with(
    ctx: &GoCacheContext<'_>,
    cache_key: &str,
    content: &[u8],
) -> Result<(), RepositoryHandlerError> {
    let cache_path = StoragePath::from(format!("go-proxy-cache/{cache_key}"));
    let current_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut cached_content = Vec::with_capacity(8 + content.len());
    cached_content.extend_from_slice(&current_time.to_be_bytes());
    cached_content.extend_from_slice(content);

    ctx.storage
        .save_file(ctx.id, FileContent::Content(cached_content), &cache_path)
        .await
        .map_err(|e| RepositoryHandlerError::Other(Box::new(e)))?;

    record_go_proxy_cache_hit(ctx.indexer, &cache_path, content.len() as u64)
        .await
        .map_err(|err| RepositoryHandlerError::Other(Box::new(GoRepositoryError::from(err))))?;

    debug!(cache_key = %cache_key, "Cached content");
    Ok(())
}

async fn remove_cache_entry_from(storage: &DynStorage, repo_id: Uuid, cache_key: &str) {
    let cache_path = StoragePath::from(format!("go-proxy-cache/{cache_key}"));
    match storage.delete_file(repo_id, &cache_path).await {
        Ok(true) => debug!(cache_key = %cache_key, "Removed cache entry"),
        Ok(false) => {}
        Err(err) => warn!(cache_key = %cache_key, error = %err, "Failed to remove cache entry"),
    }
}

async fn fetch_cached_entry(
    ctx: &GoCacheContext<'_>,
    request: &GoModuleRequest,
    cache_key: &str,
) -> Result<Option<CachedEntry>, RepositoryHandlerError> {
    let immutable = is_immutable_request(&request.request_type);
    if let Some((content, cache_time)) =
        get_cached_content_from(ctx.storage, ctx.id, cache_key).await?
    {
        let is_fresh = immutable || is_cache_valid_at(cache_time, ctx.cache_ttl);
        return Ok(Some(CachedEntry {
            content,
            is_fresh,
            from_legacy_key: None,
        }));
    }

    if let Some(legacy_key) = legacy_cache_key(request)
        && let Some((content, cache_time)) =
            get_cached_content_from(ctx.storage, ctx.id, &legacy_key).await?
    {
        let is_fresh = immutable || is_cache_valid_at(cache_time, ctx.cache_ttl);
        if is_fresh {
            debug!(
                cache_key = %cache_key,
                legacy_key = %legacy_key,
                "Migrating legacy cache entry to structured layout"
            );
            if let Err(err) = cache_content_with(ctx, cache_key, &content).await {
                warn!(
                    cache_key = %cache_key,
                    error = %err,
                    "Failed to migrate legacy cache entry"
                );
            } else {
                remove_cache_entry_from(ctx.storage, ctx.id, &legacy_key).await;
            }
        }
        return Ok(Some(CachedEntry {
            content,
            is_fresh,
            from_legacy_key: (!is_fresh).then_some(legacy_key),
        }));
    }

    Ok(None)
}

async fn proxy_from_route_with(
    client: &reqwest::Client,
    route: &GoProxyRoute,
    request: &GoModuleRequest,
) -> Result<Option<Vec<u8>>, RepositoryHandlerError> {
    let proxy_url = build_proxy_url(route.url.as_str(), request)?;
    debug!("Proxying Go module request to: {}", proxy_url);

    let response = crate::utils::upstream::send(
        client,
        client.get(&proxy_url).header(
            "Accept",
            "application/json, text/plain, application/zip, */*",
        ),
    )
    .await
    .map_err(|e| invalid_request_error(format!("Failed to fetch from proxy: {e}")))?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }

    if !response.status().is_success() {
        return Err(invalid_request_error(format!(
            "Proxy returned status: {}",
            response.status()
        )));
    }

    let content = response
        .bytes()
        .await
        .map_err(|e| invalid_request_error(format!("Failed to read response body: {e}")))?;
    Ok(Some(content.to_vec()))
}

async fn proxy_head_from_route_with(
    client: &reqwest::Client,
    route: &GoProxyRoute,
    request: &GoModuleRequest,
) -> Result<Option<RepoResponse>, RepositoryHandlerError> {
    let proxy_url = build_proxy_url(route.url.as_str(), request)?;
    debug!("Proxying Go module HEAD request to: {}", proxy_url);

    let response = crate::utils::upstream::send(
        client,
        client.head(&proxy_url).header(
            "Accept",
            "application/json, text/plain, application/zip, */*",
        ),
    )
    .await
    .map_err(|e| invalid_request_error(format!("Failed to fetch HEAD from proxy: {e}")))?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }

    if !response.status().is_success() {
        return Err(invalid_request_error(format!(
            "Proxy HEAD returned status: {}",
            response.status()
        )));
    }

    let mut builder = http::Response::builder().status(response.status());
    use http::header;
    for header_name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(value) = response.headers().get(&header_name) {
            builder = builder.header(header_name, value);
        }
    }

    let response = builder.body(axum::body::Body::empty()).unwrap_or_default();
    Ok(Some(response.into()))
}

async fn proxy_from_upstream_with(
    ctx: &GoCacheContext<'_>,
    request: &GoModuleRequest,
) -> Result<Option<Vec<u8>>, RepositoryHandlerError> {
    let cache_key = request.cache_key()?;
    let cached = fetch_cached_entry(ctx, request, &cache_key).await?;

    if let Some(entry) = cached.as_ref()
        && entry.is_fresh
    {
        debug!(cache_key = %cache_key, "Returning cached content");
        return Ok(Some(entry.content.clone()));
    }

    let mut saw_upstream_error = false;
    for route in ctx.routes {
        match proxy_from_route_with(ctx.client, route, request).await {
            Ok(Some(content)) => {
                debug!(
                    "Successfully proxied from route: {}",
                    route.name.as_deref().unwrap_or("unnamed")
                );
                if let Err(e) = cache_content_with(ctx, &cache_key, &content).await {
                    warn!(cache_key = %cache_key, error = %e, "Failed to cache content");
                } else if let Some(legacy_key) = cached
                    .as_ref()
                    .and_then(|entry| entry.from_legacy_key.as_deref())
                {
                    remove_cache_entry_from(ctx.storage, ctx.id, legacy_key).await;
                }
                return Ok(Some(content));
            }
            Ok(None) => {
                debug!(
                    "Route {} returned no content for {}",
                    route.name.as_deref().unwrap_or("unnamed"),
                    request.module_path.as_str()
                );
            }
            Err(e) => {
                saw_upstream_error = true;
                warn!(
                    "Failed to proxy from route {}: {}",
                    route.name.as_deref().unwrap_or("unnamed"),
                    e
                );
            }
        }
    }

    if saw_upstream_error && let Some(stale) = cached {
        warn!(
            cache_key = %cache_key,
            "All Go proxy routes failed; serving stale cached entry"
        );
        return Ok(Some(stale.content));
    }

    warn!(
        "All routes failed for Go module: {}",
        request.module_path.as_str()
    );
    Ok(None)
}

fn head_response_from_cached(request_type: &GoRequestType, cached_content: &[u8]) -> RepoResponse {
    let content_type = match request_type {
        GoRequestType::VersionInfo | GoRequestType::Latest => "application/json",
        GoRequestType::GoMod | GoRequestType::GoModWithoutVersion | GoRequestType::ListVersions => {
            "text/plain; charset=utf-8"
        }
        _ => "application/octet-stream",
    };

    http::Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, cached_content.len().to_string())
        .body(axum::body::Body::empty())
        .unwrap_or_default()
        .into()
}

async fn proxy_head_with(
    ctx: &GoCacheContext<'_>,
    request: &GoModuleRequest,
) -> Result<RepoResponse, RepositoryHandlerError> {
    let cache_key = request.cache_key()?;
    let cached = fetch_cached_entry(ctx, request, &cache_key).await?;

    if let Some(entry) = cached.as_ref()
        && entry.is_fresh
    {
        return Ok(head_response_from_cached(
            &request.request_type,
            &entry.content,
        ));
    }

    let mut saw_upstream_error = false;
    for route in ctx.routes {
        match proxy_head_from_route_with(ctx.client, route, request).await {
            Ok(Some(headers)) => {
                debug!(
                    "Successfully proxied HEAD from route: {}",
                    route.name.as_deref().unwrap_or("unnamed")
                );
                return Ok(headers);
            }
            Ok(None) => {
                debug!(
                    "Route {} returned no content for HEAD request",
                    route.name.as_deref().unwrap_or("unnamed")
                );
            }
            Err(e) => {
                saw_upstream_error = true;
                warn!(
                    "Failed to proxy HEAD from route {}: {}",
                    route.name.as_deref().unwrap_or("unnamed"),
                    e
                );
            }
        }
    }

    if saw_upstream_error && let Some(stale) = cached {
        warn!(
            cache_key = %cache_key,
            "All Go proxy routes failed for HEAD; serving stale cached entry"
        );
        return Ok(head_response_from_cached(
            &request.request_type,
            &stale.content,
        ));
    }

    Ok(RepoResponse::basic_text_response(
        StatusCode::NOT_FOUND,
        "Module not found",
    ))
}

async fn read_sumdb_cache(
    repo_id: Uuid,
    storage: &DynStorage,
    cache_path: &StoragePath,
) -> Option<Vec<u8>> {
    match storage.open_file(repo_id, cache_path).await {
        Ok(Some(nr_storage::StorageFile::File { meta, content })) => {
            let size_hint = usize::try_from(meta.file_type.file_size).unwrap_or(0);
            match content.read_to_vec(size_hint).await {
                Ok(bytes) => Some(bytes),
                Err(err) => {
                    warn!(path = %cache_path, error = %err, "Failed to read cached sumdb entry");
                    None
                }
            }
        }
        Ok(Some(_)) | Ok(None) => None,
        Err(err) => {
            warn!(path = %cache_path, error = %err, "Failed to open cached sumdb entry");
            None
        }
    }
}

fn cached_sumdb_response(request_type: &GoRequestType, body: Vec<u8>) -> RepoResponse {
    let builder = crate::utils::ResponseBuilder::default()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, sumdb_default_content_type(request_type))
        .header(CONTENT_LENGTH, body.len().to_string());
    RepoResponse::Other(builder.body(body))
}

async fn proxy_sumdb_with(
    repo_id: Uuid,
    storage: &DynStorage,
    client: &reqwest::Client,
    request: &GoModuleRequest,
    base_url: &str,
) -> Result<RepoResponse, RepositoryHandlerError> {
    let sumdb_path = request
        .sumdb_path
        .as_deref()
        .ok_or_else(|| invalid_request_error("Missing sumdb path for request"))?;
    let cache_path = validate_sumdb_cache_path(sumdb_path)?;
    let immutable = is_immutable_sumdb_request(&request.request_type, sumdb_path);
    let cached = read_sumdb_cache(repo_id, storage, &cache_path).await;

    if immutable && let Some(bytes) = cached {
        debug!(path = %cache_path, "Serving cached immutable sumdb entry");
        return Ok(cached_sumdb_response(&request.request_type, bytes));
    }

    let url = format!("{}/{}", base_url.trim_end_matches('/'), sumdb_path);
    debug!("Proxying sumdb request to: {}", url);

    let response = match crate::utils::upstream::send(
        client,
        client.get(&url).header("Accept", "text/plain, */*"),
    )
    .await
    {
        Ok(response) => response,
        Err(e) => {
            if let Some(bytes) = cached {
                warn!(path = %cache_path, error = %e, "Sumdb upstream unreachable; serving cached entry");
                return Ok(cached_sumdb_response(&request.request_type, bytes));
            }
            return Err(invalid_request_error(format!(
                "Failed to reach sumdb upstream: {e}"
            )));
        }
    };

    let status = response.status();
    let headers = response.headers().clone();
    let body_vec = match response.bytes().await {
        Ok(bytes) => bytes.to_vec(),
        Err(e) => {
            if let Some(bytes) = cached {
                warn!(path = %cache_path, error = %e, "Failed to read sumdb response body; serving cached entry");
                return Ok(cached_sumdb_response(&request.request_type, bytes));
            }
            return Err(invalid_request_error(format!(
                "Failed to read sumdb response body: {e}"
            )));
        }
    };

    if status.is_server_error()
        && let Some(bytes) = cached
    {
        warn!(path = %cache_path, %status, "Sumdb upstream returned error; serving cached entry");
        return Ok(cached_sumdb_response(&request.request_type, bytes));
    }

    if status.is_success()
        && let Err(err) = storage
            .save_file(repo_id, FileContent::Content(body_vec.clone()), &cache_path)
            .await
    {
        warn!(path = %cache_path, error = %err, "Failed to cache sumdb response");
    }

    let mut builder = crate::utils::ResponseBuilder::default().status(status);
    if let Some(content_type) = headers.get(CONTENT_TYPE) {
        builder = builder.header(CONTENT_TYPE, content_type.clone());
    } else {
        builder = builder.header(
            CONTENT_TYPE,
            sumdb_default_content_type(&request.request_type),
        );
    }
    builder = builder.header(CONTENT_LENGTH, body_vec.len().to_string());

    Ok(RepoResponse::Other(builder.body(body_vec)))
}

fn normalize_routes(routes: Vec<GoProxyRoute>) -> Vec<GoProxyRoute> {
    if routes.is_empty() {
        vec![DEFAULT_GO_PROXY_ROUTE.clone()]
    } else {
        let mut sorted_routes = routes;
        sorted_routes.sort_by_key(|route| -route.priority()); // Higher priority first
        sorted_routes
    }
}

pub struct GoProxyInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub routes: RwLock<Vec<GoProxyRoute>>,
    pub client: reqwest::Client,
    pub active: bool,
    pub storage_name: String,
    pub cache_ttl: u64,
    pub indexer: Arc<dyn ProxyIndexing>,
}

#[derive(Debug, Clone)]
pub struct GoProxy(pub Arc<GoProxyInner>);

impl std::fmt::Debug for GoProxyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoProxyInner")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("visibility", &self.visibility.read())
            .field("active", &self.active)
            .field("cache_ttl", &self.cache_ttl)
            .finish()
    }
}

impl GoProxy {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: GoProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let client = crate::utils::upstream::client_builder()
            .user_agent("Pkgly Go Proxy/1.0")
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| {
                RepositoryFactoryError::InvalidConfig(
                    GoRepositoryConfigType::get_type_static(),
                    err.to_string(),
                )
            })?;

        let storage_name = storage.storage_config().storage_config.storage_name.clone();
        let cache_ttl = config.go_module_cache_ttl.unwrap_or(3600); // Default 1 hour

        let indexer: Arc<dyn ProxyIndexing> =
            Arc::new(DatabaseProxyIndexer::new(site.clone(), repository.id));
        Ok(Self(Arc::new(GoProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site: site.clone(),
            routes: RwLock::new(normalize_routes(config.routes)),
            client,
            active: repository.active,
            storage_name,
            cache_ttl,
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

    fn is_active(&self) -> bool {
        self.0.active
    }

    fn routes(&self) -> Vec<GoProxyRoute> {
        self.0.routes.read().clone()
    }

    fn indexer(&self) -> &Arc<dyn ProxyIndexing> {
        &self.0.indexer
    }

    pub async fn handle_external_eviction(
        &self,
        path: &StoragePath,
    ) -> Result<(), GoRepositoryError> {
        evict_go_proxy_cache_entry(self.indexer().as_ref(), path).await?;
        Ok(())
    }

    async fn proxy_sumdb_request(
        &self,
        request: &GoModuleRequest,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let storage = self.storage();
        proxy_sumdb_with(
            self.id(),
            &storage,
            &self.0.client,
            request,
            DEFAULT_SUMDB_BASE_URL,
        )
        .await
    }

    async fn proxy_from_upstream(
        &self,
        request: &GoModuleRequest,
    ) -> Result<Option<Vec<u8>>, RepositoryHandlerError> {
        let storage = self.storage();
        let routes = self.routes();
        let ctx = GoCacheContext {
            id: self.id(),
            storage: &storage,
            routes: &routes,
            client: &self.0.client,
            cache_ttl: self.0.cache_ttl,
            indexer: self.indexer().as_ref(),
        };
        proxy_from_upstream_with(&ctx, request).await
    }

    async fn proxy_head(
        &self,
        request: &GoModuleRequest,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let storage = self.storage();
        let routes = self.routes();
        let ctx = GoCacheContext {
            id: self.id(),
            storage: &storage,
            routes: &routes,
            client: &self.0.client,
            cache_ttl: self.0.cache_ttl,
            indexer: self.indexer().as_ref(),
        };
        proxy_head_with(&ctx, request).await
    }
}

impl Repository for GoProxy {
    type Error = crate::repository::RepositoryHandlerError;

    fn get_storage(&self) -> DynStorage {
        self.storage()
    }

    fn get_type(&self) -> &'static str {
        "go"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            GoRepositoryConfigType::get_type_static(),
            RepositoryAuthConfigType::get_type_static(),
        ]
    }

    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn id(&self) -> uuid::Uuid {
        self.id()
    }

    fn visibility(&self) -> nr_core::repository::Visibility {
        self.visibility()
    }

    fn is_active(&self) -> bool {
        self.is_active()
    }

    fn site(&self) -> Pkgly {
        self.site()
    }

    fn handle_head<'a>(
        &'a self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let visibility = self.visibility();
        let site = self.site();
        let repository_id = self.id();
        let this = self.clone();
        async move {
            if !can_read_repository_with_auth(
                &request.authentication,
                visibility,
                repository_id,
                site.as_ref(),
                &request.auth_config,
            )
            .await?
            {
                return Ok(RepoResponse::basic_text_response(
                    http::StatusCode::UNAUTHORIZED,
                    "Missing permission to read repository",
                ));
            }

            // Parse the Go module request
            let module_request =
                GoModuleRequest::from_path(&request.path.to_string()).map_err(|e| {
                    crate::repository::RepositoryHandlerError::Other(Box::new(
                        crate::utils::bad_request::BadRequestErrors::Other(format!(
                            "Invalid Go module path: {}",
                            e
                        )),
                    ))
                })?;

            debug!(
                "Handling Go proxy HEAD request: {:?} for module: {}",
                module_request.request_type,
                module_request.module_path.as_str()
            );

            // For HEAD requests, we want to check if the content exists without downloading it
            match module_request.request_type {
                GoRequestType::SumdbSupported => {
                    let response = http::Response::builder()
                        .status(http::StatusCode::OK)
                        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                        .header(CONTENT_LENGTH, "4") // "true"
                        .body(axum::body::Body::empty())
                        .unwrap_or_default();
                    Ok(response.into())
                }
                GoRequestType::SumdbLookup | GoRequestType::SumdbTile => {
                    use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
                    let response = http::Response::builder()
                        .status(http::StatusCode::NOT_IMPLEMENTED)
                        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                        .header(CONTENT_LENGTH, "30") // "sumdb not implemented"
                        .body(axum::body::Body::empty())
                        .unwrap_or_default();
                    Ok(response.into())
                }
                _ => this.proxy_head(&module_request).await,
            }
        }
    }

    fn handle_get<'a>(
        &'a self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let visibility = self.visibility();
        let site = self.site();
        let repository_id = self.id();
        let this = self.clone();
        async move {
            if !can_read_repository_with_auth(
                &request.authentication,
                visibility,
                repository_id,
                site.as_ref(),
                &request.auth_config,
            )
            .await?
            {
                return Ok(RepoResponse::basic_text_response(
                    http::StatusCode::UNAUTHORIZED,
                    "Missing permission to read repository",
                ));
            }

            // Parse the Go module request
            let module_request =
                GoModuleRequest::from_path(&request.path.to_string()).map_err(|e| {
                    crate::repository::RepositoryHandlerError::Other(Box::new(
                        crate::utils::bad_request::BadRequestErrors::Other(format!(
                            "Invalid Go module path: {}",
                            e
                        )),
                    ))
                })?;

            debug!(
                "Handling Go proxy request: {:?} for module: {}",
                module_request.request_type,
                module_request.module_path.as_str()
            );

            // Handle sumdb requests separately
            match module_request.request_type {
                GoRequestType::SumdbSupported => {
                    return Ok(RepoResponse::basic_text_response(
                        http::StatusCode::OK,
                        "true",
                    ));
                }
                GoRequestType::SumdbLookup | GoRequestType::SumdbTile => {
                    return this.proxy_sumdb_request(&module_request).await;
                }
                _ => {
                    // Continue with normal processing
                }
            }

            // Try to proxy from upstream
            match this.proxy_from_upstream(&module_request).await {
                Ok(Some(content)) => {
                    // Handle different content types
                    match module_request.request_type {
                        GoRequestType::ModuleZip => {
                            // Binary data for zip files - create binary response
                            use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
                            let content_length = content.len().to_string();
                            let response = http::Response::builder()
                                .status(http::StatusCode::OK)
                                .header(CONTENT_TYPE, "application/zip")
                                .header(CONTENT_LENGTH, content_length)
                                .body(axum::body::Body::from(content))
                                .unwrap_or_default();
                            Ok(response.into())
                        }
                        GoRequestType::VersionInfo => {
                            // Convert binary to string for JSON
                            let content_str = String::from_utf8(content).map_err(|e| {
                                crate::repository::RepositoryHandlerError::Other(Box::new(
                                    crate::utils::bad_request::BadRequestErrors::Other(format!(
                                        "Invalid UTF-8 in JSON response: {}",
                                        e
                                    )),
                                ))
                            })?;
                            Ok(RepoResponse::basic_text_response(
                                http::StatusCode::OK,
                                content_str,
                            ))
                        }
                        _ => {
                            // Text data for other types
                            let content_str = String::from_utf8(content).map_err(|e| {
                                crate::repository::RepositoryHandlerError::Other(Box::new(
                                    crate::utils::bad_request::BadRequestErrors::Other(format!(
                                        "Invalid UTF-8 in response: {}",
                                        e
                                    )),
                                ))
                            })?;
                            Ok(RepoResponse::basic_text_response(
                                http::StatusCode::OK,
                                content_str,
                            ))
                        }
                    }
                }
                Ok(None) => Ok(RepoResponse::basic_text_response(
                    http::StatusCode::NOT_FOUND,
                    "Module not found",
                )),
                Err(e) => Err(e),
            }
        }
    }

    #[allow(refining_impl_trait)]
    fn resolve_project_and_version_for_path(
        &self,
        _storage_path: &nr_core::storage::StoragePath,
    ) -> impl std::future::Future<
        Output = Result<nr_core::repository::project::ProjectResolution, Self::Error>,
    > + Send
    + '_ {
        // Go modules don't follow the same project/version pattern as other repositories
        async move {
            Ok(nr_core::repository::project::ProjectResolution {
                project_id: None,
                version_id: None,
            })
        }
    }
}

fn go_proxy_components(path: &StoragePath) -> Option<(String, String)> {
    let components: Vec<String> = path.clone().into_iter().map(String::from).collect();
    if components.len() < 4 || components.first().map(String::as_str) != Some("go-proxy-cache") {
        return None;
    }
    let version_idx = components.iter().position(|segment| segment == "@v")?;
    if version_idx <= 1 || version_idx + 1 >= components.len() {
        return None;
    }
    let module = components[1..version_idx].join("/");
    if module.is_empty() {
        return None;
    }
    let file_name = components.last()?.clone();
    Some((module, file_name))
}

const GO_PROXY_SUFFIXES: [&str; 3] = [".zip", ".mod", ".info"];

fn go_proxy_version_from_filename(file_name: &str) -> Option<String> {
    for suffix in GO_PROXY_SUFFIXES {
        if let Some(stripped) = file_name.strip_suffix(suffix) {
            if stripped.is_empty() {
                return None;
            }
            return Some(stripped.to_string());
        }
    }
    None
}

pub(super) fn go_proxy_meta_from_cache_path(
    path: &StoragePath,
    size: u64,
) -> Option<ProxyArtifactMeta> {
    let (module, file_name) = go_proxy_components(path)?;
    if !file_name.ends_with(".zip") {
        return None;
    }
    let version = go_proxy_version_from_filename(&file_name)?;
    Some(
        ProxyArtifactMeta::builder(module.clone(), module, path.to_string())
            .version(version)
            .size(size)
            .fetched_at(Utc::now())
            .build(),
    )
}

pub(super) fn go_proxy_key_from_cache_path(path: &StoragePath) -> Option<ProxyArtifactKey> {
    let (module, file_name) = go_proxy_components(path)?;
    let version = go_proxy_version_from_filename(&file_name)?;
    Some(ProxyArtifactKey {
        package_key: module,
        version: Some(version),
        cache_path: Some(path.to_string()),
    })
}

pub(super) async fn record_go_proxy_cache_hit(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
    size: u64,
) -> Result<(), ProxyIndexingError> {
    let meta = go_proxy_meta_from_cache_path(path, size);
    record_proxy_cache_hit(indexer, meta).await
}

pub(super) async fn evict_go_proxy_cache_entry(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
) -> Result<(), ProxyIndexingError> {
    let key = go_proxy_key_from_cache_path(path);
    evict_proxy_cache_entry(indexer, key).await
}

#[cfg(test)]
mod tests;
