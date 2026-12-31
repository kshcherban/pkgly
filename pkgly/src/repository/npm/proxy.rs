//! NPM proxy (upstream metadata and tarball cache).
//!
//! This module implements a read-only NPM proxy that:
//! - Proxies package metadata and tarballs from an upstream NPM registry.
//! - Caches responses under the repository storage so repeated installs
//!   do not hit the upstream every time.
//! - Rewrites metadata `dist.tarball` URLs so clients download tarballs
//!   from Pkgly rather than directly from the upstream.
//! - Keeps the shared package catalog up to date via the `ProxyIndexing`
//!   interface so proxied packages participate in global search.

use std::sync::{Arc, LazyLock};

use chrono::Utc;
use http::{StatusCode, header::CONTENT_TYPE};
use nr_core::{
    database::entities::{
        package_file::DBPackageFile,
        project::versions::DBProjectVersion,
        repository::{DBRepository, DBRepositoryConfig},
    },
    repository::{
        Visibility,
        config::RepositoryConfigType,
        project::{ProxyArtifactKey, ProxyArtifactMeta},
        proxy_url::ProxyURL,
    },
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, FileType, Storage, StorageFile, StorageFileMeta};
use parking_lot::{RwLock, RwLockReadGuard};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use super::{
    NPMRegistryError,
    configs::{NPMRegistryConfig, NPMRegistryConfigType, NpmProxyConfig, NpmProxyRoute},
};
use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryAuthConfigType, RepositoryFactoryError,
        RepositoryRequest,
        proxy::{
            base_proxy::{evict_proxy_cache_entry, record_proxy_cache_hit},
            release_age::ReleaseAgePolicy,
        },
        proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing, ProxyIndexingError},
        utils::can_read_repository,
    },
    utils::{
        ResponseBuilder,
        upstream::{OutOfScope, ScopedClients, sanitize_url_for_logging},
    },
};

/// Inner state for the NPM proxy repository.
///
/// This type holds configuration, routing and client state. It is wrapped
/// in an [`Arc`] by [`NpmProxyRegistry`] and should not be used directly
/// by callers.
pub struct NpmProxyInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub routes: RwLock<Vec<NpmProxyRoute>>,
    pub clients: ScopedClients,
    scope: RwLock<ProxyScope>,
    pub active: bool,
    pub indexer: Arc<dyn ProxyIndexing>,
    pub release_age: RwLock<Option<ReleaseAgePolicy>>,
}

#[derive(Debug, Clone)]
pub struct NpmProxyRegistry(pub Arc<NpmProxyInner>);

impl std::fmt::Debug for NpmProxyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NpmProxyInner")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("visibility", &self.visibility.read())
            .field("active", &self.active)
            .field("release_age", &self.release_age.read())
            .finish()
    }
}

static DEFAULT_ROUTE: LazyLock<NpmProxyRoute> = LazyLock::new(|| NpmProxyRoute {
    url: ProxyURL::try_from(String::from("https://registry.npmjs.org"))
        .unwrap_or_else(|_| panic!("valid npm default route")),
    name: Some("npmjs".to_string()),
});

fn normalize_routes(routes: Vec<NpmProxyRoute>) -> Vec<NpmProxyRoute> {
    if routes.is_empty() {
        vec![DEFAULT_ROUTE.clone()]
    } else {
        routes
    }
}

async fn serve_cached_response(
    parts: &http::request::Parts,
    storage: &DynStorage,
    repository_id: Uuid,
    path: &StoragePath,
    cache_path: &StoragePath,
    is_metadata: bool,
    policy: Option<&ReleaseAgePolicy>,
) -> Result<Option<RepoResponse>, NPMRegistryError> {
    let legacy_metadata_path = is_metadata.then_some(path);
    let Some(file) =
        open_cached_file(storage, repository_id, cache_path, legacy_metadata_path).await?
    else {
        return Ok(None);
    };
    if !is_metadata {
        return Ok(Some(file.into()));
    }
    if let Some(response) = render_metadata(parts, path, file, policy).await? {
        return Ok(Some(response));
    }

    Ok(
        open_cached_file(storage, repository_id, cache_path, legacy_metadata_path)
            .await?
            .map(Into::into),
    )
}

fn cached_file_candidates(
    cache_path: &StoragePath,
    legacy_metadata_path: Option<&StoragePath>,
) -> Vec<StoragePath> {
    let mut candidates = vec![cache_path.clone()];
    if let Some(path) = legacy_metadata_path {
        candidates.push(if path.to_string().is_empty() {
            StoragePath::from("metadata/root.json")
        } else {
            StoragePath::from(format!("metadata/{path}"))
        });
        candidates.push(path.clone());
    }
    candidates
}

fn is_blocked_cache_path(error: &nr_storage::StorageError) -> bool {
    // An older metadata file can occupy the parent of a version cache path.
    matches!(
        error,
        nr_storage::StorageError::LocalStorageError(
            nr_storage::local::error::LocalStorageError::IOError(error),
        ) if error.kind() == std::io::ErrorKind::NotADirectory
    )
}

async fn open_cached_file(
    storage: &DynStorage,
    repository_id: Uuid,
    cache_path: &StoragePath,
    legacy_metadata_path: Option<&StoragePath>,
) -> Result<Option<StorageFile>, NPMRegistryError> {
    for candidate in cached_file_candidates(cache_path, legacy_metadata_path) {
        match storage.open_file(repository_id, &candidate).await {
            Ok(Some(file @ StorageFile::File { .. })) => return Ok(Some(file)),
            Ok(_) => {}
            Err(error) if is_blocked_cache_path(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

async fn cached_file_information(
    storage: &DynStorage,
    repository_id: Uuid,
    cache_path: &StoragePath,
    legacy_metadata_path: Option<&StoragePath>,
) -> Result<Option<StorageFileMeta<FileType>>, NPMRegistryError> {
    for candidate in cached_file_candidates(cache_path, legacy_metadata_path) {
        match storage
            .get_file_information(repository_id, &candidate)
            .await
        {
            Ok(Some(metadata)) if matches!(metadata.file_type(), FileType::File(_)) => {
                return Ok(Some(metadata));
            }
            Ok(_) => {}
            Err(error) if is_blocked_cache_path(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

/// Outcome of looking up a tarball in the cache and upstream.
enum TarballLookup {
    /// The tarball is cached at this path.
    Cached(StoragePath),
    /// The release age policy refuses the request with this response.
    Blocked(RepoResponse),
    /// No upstream serves the tarball.
    Missing,
}

fn file_not_found() -> RepoResponse {
    RepoResponse::basic_text_response(StatusCode::NOT_FOUND, "File not found")
}

impl NpmProxyRegistry {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: NpmProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let clients = ScopedClients::build("Pkgly NPM Proxy").map_err(|err| {
            RepositoryFactoryError::InvalidConfig(
                NPMRegistryConfigType::get_type_static(),
                err.to_string(),
            )
        })?;
        let routes = normalize_routes(config.routes);
        let scope = ProxyScope::new(&routes, &config.trusted_tarball_origins);
        let indexer: Arc<dyn ProxyIndexing> =
            Arc::new(DatabaseProxyIndexer::new(site.clone(), repository.id));
        Ok(Self(Arc::new(NpmProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site: site.clone(),
            routes: RwLock::new(routes),
            clients,
            scope: RwLock::new(scope),
            active: repository.active,
            indexer,
            release_age: RwLock::new(ReleaseAgePolicy::from_config(&config.release_age)),
        })))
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
    fn routes(&self) -> RwLockReadGuard<'_, Vec<NpmProxyRoute>> {
        self.0.routes.read()
    }

    fn scope(&self) -> ProxyScope {
        self.0.scope.read().clone()
    }

    /// Sends a request to a configured route. Redirects may leave the
    /// repository scope only for a public destination.
    async fn send_to_route(
        &self,
        method: http::Method,
        url: &Url,
    ) -> Result<reqwest::Response, crate::utils::upstream::UpstreamError> {
        self.0
            .clients
            .send(
                method,
                url.clone(),
                &self.scope().all,
                OutOfScope::PublicOnly,
            )
            .await
    }

    fn indexer(&self) -> &Arc<dyn ProxyIndexing> {
        &self.0.indexer
    }

    fn release_age_policy(&self) -> Option<ReleaseAgePolicy> {
        self.0.release_age.read().clone()
    }

    /// Returns the cached packument for `package`, fetching it upstream if needed.
    async fn package_document_bytes(
        &self,
        package: &str,
    ) -> Result<Option<Vec<u8>>, NPMRegistryError> {
        let path = StoragePath::from(package);
        let cache_path = metadata_cache_path_for_npm_proxy(&path);
        let mut file =
            open_cached_file(&self.storage(), self.0.id, &cache_path, Some(&path)).await?;
        if file.is_none() && self.download_and_cache(&path, None).await? {
            file = open_cached_file(&self.storage(), self.0.id, &cache_path, None).await?;
        }
        let Some(StorageFile::File { meta, content }) = file else {
            return Ok(None);
        };
        Ok(Some(
            content
                .read_to_vec(meta.file_type.file_size as usize)
                .await?,
        ))
    }

    /// Enforces the release age policy on tarball and single-version requests.
    ///
    /// Returns a response when the request is fully handled here (blocked, or a
    /// version document served from the filtered packument) and `None` when the
    /// normal proxy flow may continue.
    async fn enforce_release_age(
        &self,
        parts: &http::request::Parts,
        path: &StoragePath,
        policy: &ReleaseAgePolicy,
        include_body: bool,
    ) -> Result<Option<RepoResponse>, NPMRegistryError> {
        let now = Utc::now();
        if let Some(key) = cache_path_for_npm_proxy(path)
            .as_ref()
            .and_then(npm_proxy_key_from_cache_path)
        {
            let version = key.version.unwrap_or_default();
            if !policy.applies_to(&key.package_key) {
                return Ok(None);
            }
            let allowed = self
                .package_document_bytes(&key.package_key)
                .await?
                .is_some_and(|bytes| release_age::version_allowed(&bytes, &version, policy, now));
            return Ok((!allowed).then(|| blocked_response(&key.package_key, &version)));
        }
        let Ok(super::types::request::GetPath::VersionInfo { name, version }) =
            super::types::request::GetPath::try_from(path.clone())
        else {
            return Ok(None);
        };
        // Registry endpoints such as `-/ping` are not packages.
        if name.starts_with('-') || !policy.applies_to(&name) {
            return Ok(None);
        }
        let Some(bytes) = self.package_document_bytes(&name).await? else {
            return Ok(Some(blocked_response(&name, &version)));
        };
        let mut document: Value = serde_json::from_slice(&bytes)?;
        release_age::filter_package_document(&mut document, policy, now);
        let Some(mut manifest) = release_age::select_version(&document, &version) else {
            return Ok(Some(blocked_response(&name, &version)));
        };
        if let Some(base) = metadata_base_url(parts, path) {
            rewrite_manifest_tarball(&mut manifest, &base, Some(&name));
        }
        let body = if include_body {
            serde_json::to_vec(&manifest)?
        } else {
            Vec::new()
        };
        Ok(Some(RepoResponse::Other(
            ResponseBuilder::ok()
                .header(CONTENT_TYPE, "application/json")
                .body(body),
        )))
    }

    /// Returns the packument for `package` when it can be obtained. Failures
    /// are logged and reported as `None`; callers only use the document as a
    /// hint for where the tarball lives.
    async fn package_document_hint(&self, package: &str) -> Option<Vec<u8>> {
        match self.package_document_bytes(package).await {
            Ok(document) => document,
            Err(error) => {
                warn!(package, %error, "Failed to load npm packument for tarball lookup");
                None
            }
        }
    }

    /// Look up a checksum for a direct cache-path request without fetching metadata upstream.
    async fn cached_declaration(&self, path: &StoragePath) -> Option<tarball::DeclaredTarball> {
        let (package, file) = npm_package_components(path)?;
        let request = TarballRequest::parse(&StoragePath::from(format!("{package}/-/{file}")))?;
        let package = StoragePath::from(package);
        let metadata = metadata_cache_path_for_npm_proxy(&package);
        let (reader, meta) =
            open_cached_file(&self.storage(), self.0.id, &metadata, Some(&package))
                .await
                .ok()??
                .file()?;
        let bytes = reader
            .read_to_vec(meta.file_type.file_size as usize)
            .await
            .ok()?;
        tarball::declared_tarball(&bytes, &request)
    }

    /// Reconcile older packument-derived rows without requesting anything upstream.
    pub(crate) async fn reindex_tarball(&self, version: &DBProjectVersion) -> anyhow::Result<bool> {
        let Some(mut meta) = version.extra.proxy_artifact() else {
            return Ok(false);
        };
        let path = StoragePath::from_untrusted(&meta.cache_path)?;
        let storage = self.storage();
        if cached_file_information(&storage, self.id(), &path, None)
            .await?
            .is_none()
        {
            // Keep the original version metadata. Only prune the derived file listing.
            sqlx::query(
                "DELETE FROM package_files f USING project_versions v
                 WHERE f.project_version_id=v.id AND v.id=$1 AND f.repository_id=$2 AND v.updated_at=$3",
            )
            .bind(version.id)
            .bind(self.id())
            .bind(version.updated_at)
            .execute(&self.0.site.database)
            .await?;
            return Ok(false);
        }
        if meta.content_digest.is_none() {
            let (reader, _) = storage
                .open_file(self.id(), &path)
                .await?
                .and_then(StorageFile::file)
                .ok_or_else(|| anyhow::anyhow!("Missing cached npm archive {path}"))?;
            let archive = crate::repository::hosted::HostedFile::read(reader).await?;
            meta.content_digest = Some(format!("sha256:{}", archive.sha256));
            meta.size = Some(archive.size);
            if meta.upstream_digest.is_none() {
                meta.upstream_digest = self
                    .cached_declaration(&path)
                    .await
                    .and_then(|entry| entry.digest);
            }
            self.indexer().record_cached_artifact(meta).await?;
        } else {
            DBPackageFile::upsert_from_project_version(&self.0.site.database, version).await?;
        }
        Ok(true)
    }

    /// Downloads `url` into `cache_path` and records it in the catalog.
    /// Returns `false` when the upstream did not serve the tarball.
    ///
    /// Redirects (for example to presigned object storage URLs) are followed
    /// by the shared upstream client, which checks every hop against the
    /// egress policy. Only the original `url` is logged, cached or indexed.
    async fn fetch_tarball(
        &self,
        candidate: &TarballCandidate,
        declaration: Option<&tarball::DeclaredTarball>,
        cache_path: &StoragePath,
    ) -> Result<bool, NPMRegistryError> {
        let url = &candidate.url;
        let logged_url = sanitize_url_for_logging(url);
        let response = match self
            .0
            .clients
            .get(url.clone(), &self.scope().all, candidate.outside_scope)
            .await
        {
            Ok(response) => response,
            Err(error) => {
                let blocked = crate::utils::egress::is_egress_blocked(&error);
                warn!(url = %logged_url, blocked_by_egress = blocked, %error, "Failed to reach npm proxy upstream");
                return Ok(false);
            }
        };
        if !response.status().is_success() {
            if !response.status().is_client_error() {
                warn!(status = ?response.status(), url = %logged_url, "Upstream proxy error for npm");
            }
            return Ok(false);
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| NPMRegistryError::ProxyFetch {
                url: logged_url.clone(),
                error: error.without_url().to_string(),
            })?;
        match self
            .storage()
            .save_file(self.0.id, FileContent::Bytes(bytes.clone()), cache_path)
            .await
        {
            Ok(_) => {}
            Err(nr_storage::StorageError::PathCollision(_)) => {
                debug!(url = %logged_url, ?cache_path, "Skipping cache write for existing npm resource");
                return Ok(true);
            }
            Err(other) => return Err(other.into()),
        }
        if let Err(error) = record_npm_proxy_cache_hit(
            self.indexer().as_ref(),
            cache_path,
            &bytes,
            Some(url),
            declaration,
        )
        .await
        {
            warn!(url = %logged_url, %error, "Failed to index cached npm tarball");
        }
        debug!(url = %logged_url, "Cached npm proxy tarball");
        Ok(true)
    }

    /// Finds the cached tarball for `request`, downloading it when needed.
    ///
    /// The release age policy is checked against the real package name before
    /// anything is served, cached or fetched.
    async fn locate_tarball(
        &self,
        request: &TarballRequest,
        policy: Option<&ReleaseAgePolicy>,
    ) -> Result<TarballLookup, NPMRegistryError> {
        let mut document = None;
        if let Some(policy) = policy.filter(|policy| policy.applies_to(&request.package)) {
            document = self.package_document_bytes(&request.package).await?;
            let allowed = match (document.as_deref(), request.version.as_deref()) {
                (Some(bytes), Some(version)) => {
                    release_age::version_allowed(bytes, version, policy, Utc::now())
                }
                _ => false,
            };
            if !allowed {
                let version = request.version.as_deref().unwrap_or(&request.file);
                return Ok(TarballLookup::Blocked(blocked_response(
                    &request.package,
                    version,
                )));
            }
        }

        let storage = self.storage();
        for candidate in request.cache_candidates() {
            if cached_file_information(&storage, self.0.id, &candidate, None)
                .await?
                .is_some()
            {
                return Ok(TarballLookup::Cached(candidate));
            }
        }

        if document.is_none() {
            document = self.package_document_hint(&request.package).await;
        }
        let declaration = document
            .as_deref()
            .and_then(|bytes| tarball::declared_tarball(bytes, request));
        let declared = declaration.as_ref().and_then(|entry| entry.url.as_ref());
        let routes = self.routes().clone();
        let scope = self.scope();
        let cache_path = request.cache_path();
        if let Some(declared) = declared.filter(|url| !scope.all.contains(url)) {
            debug!(
                package = %request.package,
                url = %sanitize_url_for_logging(declared),
                "Ignoring declared npm tarball URL outside the repository scope"
            );
        }
        for candidate in tarball::upstream_tarball_candidates(&routes, &scope, request, declared) {
            if self
                .fetch_tarball(&candidate, declaration.as_ref(), &cache_path)
                .await?
            {
                return Ok(TarballLookup::Cached(cache_path));
            }
        }
        Ok(TarballLookup::Missing)
    }

    /// Serves a tarball request (`GET` when `include_body`, otherwise `HEAD`).
    async fn serve_tarball(
        &self,
        request: &TarballRequest,
        policy: Option<&ReleaseAgePolicy>,
        include_body: bool,
    ) -> Result<RepoResponse, NPMRegistryError> {
        let cache_path = match self.locate_tarball(request, policy).await? {
            TarballLookup::Cached(cache_path) => cache_path,
            TarballLookup::Blocked(response) => return Ok(response),
            TarballLookup::Missing => return Ok(file_not_found()),
        };
        let storage = self.storage();
        let response = if include_body {
            open_cached_file(&storage, self.0.id, &cache_path, None)
                .await?
                .map(Into::into)
        } else {
            cached_file_information(&storage, self.0.id, &cache_path, None)
                .await?
                .map(Into::into)
        };
        Ok(response.unwrap_or_else(file_not_found))
    }

    pub async fn handle_external_eviction(
        &self,
        path: &StoragePath,
    ) -> Result<(), NPMRegistryError> {
        let canonical = cache_path_for_npm_proxy(path).unwrap_or_else(|| path.clone());
        evict_npm_proxy_cache_entry(self.indexer().as_ref(), &canonical).await?;
        Ok(())
    }

    async fn download_and_cache(
        &self,
        path: &StoragePath,
        query: Option<&str>,
    ) -> Result<bool, NPMRegistryError> {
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
            match self.send_to_route(http::Method::GET, &url).await {
                Ok(response) => {
                    if response.status().is_success() {
                        let bytes =
                            response
                                .bytes()
                                .await
                                .map_err(|err| NPMRegistryError::ProxyFetch {
                                    url: sanitize_url_for_logging(&url),
                                    // The error's own URL is the final redirect
                                    // target, which may be presigned.
                                    error: err.without_url().to_string(),
                                })?;
                        let tarball_cache_path = cache_path_for_npm_proxy(path);
                        let cache_path = tarball_cache_path
                            .clone()
                            .unwrap_or_else(|| metadata_cache_path_for_npm_proxy(path));
                        match self
                            .storage()
                            .save_file(self.0.id, FileContent::Bytes(bytes.clone()), &cache_path)
                            .await
                        {
                            Ok(_) => {}
                            Err(nr_storage::StorageError::PathCollision(_)) => {
                                debug!(%url, ?cache_path, "Skipping cache write for existing npm resource");
                                return Ok(true);
                            }
                            Err(other) => return Err(other.into()),
                        }

                        // A packument lists available versions. Only stored tarballs belong in the catalog.
                        if tarball_cache_path.is_some() {
                            let declaration = self.cached_declaration(&cache_path).await;
                            if let Err(error) = record_npm_proxy_cache_hit(
                                self.indexer().as_ref(),
                                &cache_path,
                                &bytes,
                                Some(&url),
                                declaration.as_ref(),
                            )
                            .await
                            {
                                warn!(%url, %error, "Failed to index cached npm proxy resource");
                            }
                        }
                        debug!(%url, "Cached npm proxy resource");
                        return Ok(true);
                    }
                    if response.status().is_client_error() {
                        continue;
                    }
                    warn!(
                        status = ?response.status(),
                        %url,
                        "Upstream proxy error for npm"
                    );
                }
                Err(err) => {
                    warn!(%url, error = %err, "Failed to reach npm proxy upstream");
                }
            }
        }
        Ok(false)
    }

    async fn proxy_passthrough(
        &self,
        path: &StoragePath,
        query: Option<&str>,
        include_body: bool,
    ) -> Result<Option<RepoResponse>, NPMRegistryError> {
        use http::header::{CONTENT_LENGTH, CONTENT_TYPE};

        let routes = {
            let guard = self.routes();
            guard.clone()
        };
        for route in routes.iter() {
            let Some(url) = build_url(&route.url, path.clone(), query) else {
                continue;
            };
            if !include_body {
                match self.send_to_route(http::Method::HEAD, &url).await {
                    Ok(response) if response.status().is_success() => {
                        return Ok(Some(build_head_response(response)));
                    }
                    Ok(response) if response.status() == StatusCode::METHOD_NOT_ALLOWED => {
                        // fall through to GET request below
                    }
                    Ok(response) => {
                        if response.status().is_client_error() {
                            continue;
                        }
                        warn!(
                            status = ?response.status(),
                            %url,
                            "Upstream head error for npm proxy"
                        );
                        continue;
                    }
                    Err(err) => {
                        warn!(%url, error = %err, "Failed head request for npm proxy");
                        continue;
                    }
                }
            }

            match self.send_to_route(http::Method::GET, &url).await {
                Ok(response) => {
                    if response.status().is_success() {
                        if include_body {
                            let status = response.status();
                            let headers = response.headers().clone();
                            let body = response.bytes().await.map_err(|err| {
                                NPMRegistryError::ProxyFetch {
                                    url: url.to_string(),
                                    error: err.to_string(),
                                }
                            })?;
                            if path.is_directory() && query.is_none() && status == StatusCode::OK {
                                cache_registry_root(&self.storage(), self.0.id, path, &body).await;
                            }
                            let mut builder = ResponseBuilder::default().status(status);
                            if let Some(content_type) = headers.get(CONTENT_TYPE) {
                                builder = builder.header(CONTENT_TYPE, content_type.clone());
                            }
                            builder = builder.header(CONTENT_LENGTH, body.len().to_string());
                            return Ok(Some(RepoResponse::Other(builder.body(body.to_vec()))));
                        } else {
                            return Ok(Some(build_head_response(response)));
                        }
                    }
                    if response.status().is_client_error() {
                        continue;
                    }
                    warn!(
                        status = ?response.status(),
                        %url,
                        "Upstream error for npm proxy"
                    );
                }
                Err(err) => {
                    warn!(%url, error = %err, "Failed to reach npm proxy upstream");
                }
            }
        }
        Ok(None)
    }

    async fn serve_registry_root(
        &self,
        path: &StoragePath,
        query: Option<&str>,
        include_body: bool,
    ) -> Result<RepoResponse, NPMRegistryError> {
        if let Some(response) = self.proxy_passthrough(path, query, include_body).await? {
            return Ok(response);
        }
        serve_cached_registry_root(&self.storage(), self.0.id, path, include_body).await
    }
}

const FALLBACK_REGISTRY_ROOT: &[u8] = br#"{"db_name":"registry"}"#;

fn fallback_registry_root(include_body: bool) -> RepoResponse {
    let builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, "application/json")
        .header(
            http::header::CONTENT_LENGTH,
            FALLBACK_REGISTRY_ROOT.len().to_string(),
        );
    let response = if include_body {
        builder.body(FALLBACK_REGISTRY_ROOT.to_vec())
    } else {
        builder.empty()
    };
    RepoResponse::Other(response)
}

async fn cache_registry_root(
    storage: &DynStorage,
    repository_id: Uuid,
    path: &StoragePath,
    body: &[u8],
) {
    if serde_json::from_slice::<Value>(body).is_err() {
        return;
    }
    let cache_path = metadata_cache_path_for_npm_proxy(path);
    match storage
        .save_file(
            repository_id,
            FileContent::Content(body.to_vec()),
            &cache_path,
        )
        .await
    {
        Ok(_) | Err(nr_storage::StorageError::PathCollision(_)) => {}
        Err(error) => warn!(%error, "Failed to cache npm proxy registry root"),
    }
}

async fn serve_cached_registry_root(
    storage: &DynStorage,
    repository_id: Uuid,
    path: &StoragePath,
    include_body: bool,
) -> Result<RepoResponse, NPMRegistryError> {
    let cache_path = metadata_cache_path_for_npm_proxy(path);
    if include_body {
        if let Some(file) =
            open_cached_file(storage, repository_id, &cache_path, Some(path)).await?
        {
            return Ok(file.into());
        }
    } else if let Some(meta) =
        cached_file_information(storage, repository_id, &cache_path, Some(path)).await?
    {
        return Ok(meta.into());
    }
    Ok(fallback_registry_root(include_body))
}

impl Repository for NpmProxyRegistry {
    type Error = NPMRegistryError;

    fn get_storage(&self) -> DynStorage {
        self.storage()
    }

    fn get_type(&self) -> &'static str {
        "npm"
    }

    fn full_type(&self) -> &'static str {
        "npm/proxy"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            NPMRegistryConfigType::get_type_static(),
            RepositoryAuthConfigType::get_type_static(),
        ]
    }

    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn id(&self) -> Uuid {
        self.0.id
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
        // The stored value is the tagged `NPMRegistryConfig`, not the inner proxy config.
        let config = DBRepositoryConfig::<NPMRegistryConfig>::get_config(
            self.0.id,
            NPMRegistryConfigType::get_type_static(),
            self.site().as_ref(),
        )
        .await?
        .map(|cfg| cfg.value.0);
        let config = match config {
            Some(NPMRegistryConfig::Proxy(config)) => config,
            _ => NpmProxyConfig::default(),
        };
        let routes = normalize_routes(config.routes);
        *self.0.release_age.write() = ReleaseAgePolicy::from_config(&config.release_age);
        *self.0.scope.write() = ProxyScope::new(&routes, &config.trusted_tarball_origins);
        *self.0.routes.write() = routes;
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
            } else if super::tags::parse_tag_path(&request.path.to_string()).is_some() {
                super::tags::can_read_tags(
                    &request.authentication,
                    false,
                    this.visibility(),
                    this.id(),
                    &this.site(),
                )
                .await?
            } else {
                can_read_repository(
                    &request.authentication,
                    this.visibility(),
                    this.id(),
                    this.site().as_ref(),
                )
                .await?
            };
            if !can_read {
                return Ok(RepoResponse::unauthorized());
            }

            // `vite/-/vite-1.0.0.tgz/` names the same resource as the path
            // without the slash, so it gets the same release age decision.
            let path = canonical_request_path(&request.path);

            let tarball_cache_path = cache_path_for_npm_proxy(&path);
            let cache_path = tarball_cache_path
                .clone()
                .unwrap_or_else(|| metadata_cache_path_for_npm_proxy(&path));
            let is_metadata = tarball_cache_path.is_none();
            let storage = this.storage();
            let policy = this.release_age_policy();

            // Only the registry root is left as a directory here.
            if path.is_directory() {
                return this
                    .serve_registry_root(&path, query.as_deref(), true)
                    .await;
            }

            if let Some(tarball) = TarballRequest::parse(&path) {
                return this.serve_tarball(&tarball, policy.as_ref(), true).await;
            }

            if let Some(policy) = policy.as_ref()
                && let Some(response) = this
                    .enforce_release_age(request.as_ref(), &path, policy, true)
                    .await?
            {
                return Ok(response);
            }

            if let Some(response) = serve_cached_response(
                request.as_ref(),
                &storage,
                this.id(),
                &path,
                &cache_path,
                is_metadata,
                policy.as_ref(),
            )
            .await?
            {
                return Ok(response);
            }

            if this.download_and_cache(&path, query.as_deref()).await? {
                if let Some(response) = serve_cached_response(
                    request.as_ref(),
                    &storage,
                    this.id(),
                    &path,
                    &cache_path,
                    is_metadata,
                    policy.as_ref(),
                )
                .await?
                {
                    return Ok(response);
                }
            }

            // Passthrough bodies are not filtered, so skip them while a policy is active.
            if policy.is_none()
                && let Some(response) = this
                    .proxy_passthrough(&path, query.as_deref(), true)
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
            } else if super::tags::parse_tag_path(&request.path.to_string()).is_some() {
                super::tags::can_read_tags(
                    &request.authentication,
                    false,
                    this.visibility(),
                    this.id(),
                    &this.site(),
                )
                .await?
            } else {
                can_read_repository(
                    &request.authentication,
                    this.visibility(),
                    this.id(),
                    this.site().as_ref(),
                )
                .await?
            };
            if !can_read {
                return Ok(RepoResponse::unauthorized());
            }

            let path = canonical_request_path(&request.path);

            let tarball_cache_path = cache_path_for_npm_proxy(&path);
            let is_metadata = tarball_cache_path.is_none();
            let cache_path =
                tarball_cache_path.unwrap_or_else(|| metadata_cache_path_for_npm_proxy(&path));

            // Only the registry root is left as a directory here.
            if path.is_directory() {
                return this
                    .serve_registry_root(&path, query.as_deref(), false)
                    .await;
            }

            let policy = this.release_age_policy();
            if let Some(tarball) = TarballRequest::parse(&path) {
                return this.serve_tarball(&tarball, policy.as_ref(), false).await;
            }

            if let Some(policy) = policy.as_ref()
                && let Some(response) = this
                    .enforce_release_age(request.as_ref(), &path, policy, false)
                    .await?
            {
                return Ok(response);
            }

            let storage = this.storage();
            if let Some(meta) = cached_file_information(
                &storage,
                this.id(),
                &cache_path,
                is_metadata.then_some(&path),
            )
            .await?
            {
                return Ok(meta.into());
            }

            if this.download_and_cache(&path, query.as_deref()).await? {
                if let Some(meta) =
                    cached_file_information(&storage, this.id(), &cache_path, None).await?
                {
                    return Ok(meta.into());
                }
            }

            // As in GET: passthrough responses are not filtered, so they are
            // skipped while a policy is active.
            if policy.is_none()
                && let Some(response) = this
                    .proxy_passthrough(&path, query.as_deref(), false)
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

/// Drops the trailing slash from every request path except the registry root.
///
/// A trailing slash marks a [`StoragePath`] as a directory, and directory
/// requests are passed straight to the upstream. The upstream URL builder
/// ignores that slash, so `<pkg>/-/<file>.tgz/` would otherwise fetch the same
/// tarball as the canonical path while skipping the release age policy.
fn canonical_request_path(path: &StoragePath) -> StoragePath {
    let text = path.to_string();
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() {
        path.clone()
    } else {
        StoragePath::from(trimmed)
    }
}

fn cache_path_for_npm_proxy(path: &StoragePath) -> Option<StoragePath> {
    if path.is_directory() {
        return None;
    }
    // Tarball requests are cached under the real package name, whatever
    // upstream path prefix an older client URL may still carry.
    if let Some(request) = TarballRequest::parse(path) {
        return Some(request.cache_path());
    }
    let first = path.clone().into_iter().next()?;
    (first == "packages").then(|| path.clone())
}

fn metadata_cache_path_for_npm_proxy(path: &StoragePath) -> StoragePath {
    let key = match super::types::request::GetPath::try_from(path.clone()) {
        Ok(super::types::request::GetPath::RegistryBase) => "root".to_owned(),
        Ok(super::types::request::GetPath::GetPackageInfo { name }) => format!("packages/{name}"),
        Ok(super::types::request::GetPath::VersionInfo { name, version }) => {
            format!("versions/{name}/{version}")
        }
        _ => format!("routes/{path}"),
    };
    StoragePath::from(format!("metadata-v2/{key}/document.json"))
}

#[cfg(test)]
mod tests;

mod release_age;
mod tarball;

use tarball::{ProxyScope, TarballCandidate, TarballRequest, rewrite_manifest_tarball};

fn npm_package_components(path: &StoragePath) -> Option<(String, String)> {
    let components: Vec<String> = path.clone().into_iter().map(String::from).collect();
    if components.len() < 3 || components.first().map(String::as_str) != Some("packages") {
        return None;
    }
    let file_name = components.last()?.clone();
    let package_components = &components[1..components.len() - 1];
    if package_components.is_empty() {
        return None;
    }
    let package_name = package_components.join("/");
    Some((package_name, file_name))
}

fn npm_proxy_meta_from_cache_path(
    path: &StoragePath,
    bytes: &[u8],
    upstream_url: Option<&Url>,
    declaration: Option<&tarball::DeclaredTarball>,
) -> Option<ProxyArtifactMeta> {
    let (package_name, file_name) = npm_package_components(path)?;
    let version = declaration
        .map(|entry| entry.version.clone())
        .or_else(|| super::utils::extract_version_from_file(&file_name, &package_name))?;
    let mut builder =
        ProxyArtifactMeta::builder(package_name.clone(), package_name.clone(), path.to_string())
            .version(version)
            .size(bytes.len() as u64)
            .fetched_at(Utc::now());
    if let Some(url) = upstream_url {
        builder = builder.upstream_url(url.to_string());
    }
    if let Some(digest) = declaration.and_then(|entry| entry.digest.as_ref()) {
        builder = builder.upstream_digest(digest.clone());
    }
    let mut meta = builder.build();
    meta.content_digest = Some(format!("sha256:{:x}", Sha256::digest(bytes)));
    Some(meta)
}

pub(super) fn npm_proxy_key_from_cache_path(path: &StoragePath) -> Option<ProxyArtifactKey> {
    let (package_name, file_name) = npm_package_components(path)?;
    let version = super::utils::extract_version_from_file(&file_name, &package_name)?;
    Some(ProxyArtifactKey {
        package_key: package_name,
        version: Some(version),
        cache_path: Some(path.to_string()),
    })
}

async fn record_npm_proxy_cache_hit(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
    bytes: &[u8],
    upstream_url: Option<&Url>,
    declaration: Option<&tarball::DeclaredTarball>,
) -> Result<(), ProxyIndexingError> {
    let meta = npm_proxy_meta_from_cache_path(path, bytes, upstream_url, declaration);
    record_proxy_cache_hit(indexer, meta).await
}

pub(super) async fn evict_npm_proxy_cache_entry(
    indexer: &dyn ProxyIndexing,
    path: &StoragePath,
) -> Result<(), ProxyIndexingError> {
    let key = npm_proxy_key_from_cache_path(path);
    evict_proxy_cache_entry(indexer, key).await
}

/// Renders a cached metadata document: rewrites tarball URLs to this proxy and
/// applies the release age policy. Returns `None` to serve the file unchanged.
async fn render_metadata(
    parts: &http::request::Parts,
    requested_path: &StoragePath,
    file: StorageFile,
    policy: Option<&ReleaseAgePolicy>,
) -> Result<Option<RepoResponse>, NPMRegistryError> {
    let StorageFile::File { meta, content } = file else {
        return Ok(None);
    };
    let base = metadata_base_url(parts, requested_path);
    if base.is_none() && policy.is_none() {
        return Ok(None);
    }

    let size_hint = meta.file_type.file_size as usize;
    let bytes = content.read_to_vec(size_hint).await?;
    let mut value: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) if policy.is_some() && is_package_document_path(requested_path) => {
            return Ok(Some(RepoResponse::basic_text_response(
                StatusCode::BAD_GATEWAY,
                "Upstream npm metadata is not valid JSON",
            )));
        }
        Err(_) => return Ok(None),
    };

    if let Some(base) = base.as_ref() {
        let package_name = value.get("name").and_then(Value::as_str).map(str::to_owned);
        rewrite_manifest_tarball(&mut value, base, None);
        if let Some(versions) = value.get_mut("versions").and_then(Value::as_object_mut) {
            for version in versions.values_mut() {
                rewrite_manifest_tarball(version, base, package_name.as_deref());
            }
        }
    }
    if let Some(policy) = policy {
        let removed = release_age::filter_package_document(&mut value, policy, Utc::now());
        if removed > 0 {
            debug!(path = %requested_path, removed, "Hid npm versions newer than minimum release age");
        }
    }

    let body = serde_json::to_vec(&value)?;
    let mut builder = ResponseBuilder::ok();
    if let Some(mime) = meta.file_type.mime_type.as_ref() {
        builder = builder.header(CONTENT_TYPE, mime.0.to_string());
    } else {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    Ok(Some(RepoResponse::Other(builder.body(body))))
}

fn is_package_document_path(path: &StoragePath) -> bool {
    matches!(
        super::types::request::GetPath::try_from(path.clone()),
        Ok(super::types::request::GetPath::GetPackageInfo { .. })
    )
}

fn blocked_response(package: &str, version: &str) -> RepoResponse {
    RepoResponse::basic_text_response(
        StatusCode::NOT_FOUND,
        format!(
            "{package}@{version} is not available: it is newer than this proxy's minimum release age"
        ),
    )
}

/// Base URL of this repository as seen by the client, used for tarball rewrites.
fn metadata_base_url(parts: &http::request::Parts, requested_path: &StoragePath) -> Option<Url> {
    let host = parts
        .headers
        .get(http::header::HOST)
        .and_then(|h| h.to_str().ok());
    let host = host?;
    let scheme = parts
        .headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| matches!(*value, "http" | "https"))
        .or_else(|| parts.uri.scheme_str())
        .unwrap_or("http");

    // Yarn Classic percent-encodes the slash in scoped package metadata paths.
    let mut base_path = repository_base_path(parts.uri.path(), requested_path)?;
    if !base_path.ends_with('/') {
        base_path.push('/');
    }
    Url::parse(&format!("{}://{}{}", scheme, host, base_path)).ok()
}

pub(super) fn repository_base_path(
    full_path: &str,
    requested_path: &StoragePath,
) -> Option<String> {
    let mut suffixes = vec![format!("/{requested_path}")];
    let components: Vec<String> = requested_path
        .clone()
        .into_iter()
        .map(String::from)
        .collect();
    if let [scope, package, rest @ ..] = components.as_slice()
        && scope.starts_with('@')
    {
        let rest = rest
            .iter()
            .map(|part| format!("/{part}"))
            .collect::<String>();
        suffixes.push(format!("/{scope}%2f{package}{rest}"));
        if let Some(scope) = scope.strip_prefix('@') {
            suffixes.push(format!("/%40{scope}%2f{package}{rest}"));
            suffixes.push(format!("/%40{scope}/{package}{rest}"));
        }
    }

    let base_path = suffixes
        .into_iter()
        .find_map(|suffix| strip_suffix_ignore_ascii_case(full_path, &suffix))?;

    // Axum strips `/repositories` before invoking the nested repository router.
    // Return the canonical public endpoint so clients receive the same base they configure.
    if base_path == "/repositories" || base_path.starts_with("/repositories/") {
        Some(base_path.to_string())
    } else {
        Some(format!(
            "/repositories/{}",
            base_path.trim_start_matches('/')
        ))
    }
}

fn strip_suffix_ignore_ascii_case<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let start = value.len().checked_sub(suffix.len())?;
    let prefix = value.get(..start)?;
    value
        .get(start..)?
        .eq_ignore_ascii_case(suffix)
        .then_some(prefix)
}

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

fn build_url(base: &ProxyURL, path: StoragePath, query: Option<&str>) -> Option<url::Url> {
    match base.add_storage_path(path) {
        Ok(mut url) => {
            url.set_query(query);
            Some(url)
        }
        Err(err) => {
            warn!(error = %err, "Invalid proxy URL");
            None
        }
    }
}
