// ABOUTME: Proxies Terraform provider network mirror requests to configured HTTPS registries.
// ABOUTME: Verifies upstream OpenPGP signatures and SHA-256 digests before caching archives locally.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::staging::{MAX_ARCHIVE_BYTES, StagedArchive};
use axum::body::Body;
use dashmap::DashMap;
use futures::{StreamExt, stream};
use http::{
    StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG},
};
use nr_core::{
    database::entities::repository::DBRepository,
    repository::{Visibility, config::RepositoryConfigType},
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, FileType, Storage, StorageFile};
use parking_lot::RwLock;
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryAuthConfigType, RepositoryFactoryError,
        RepositoryHandlerError, RepositoryRequest, utils::can_read_repository_with_auth,
    },
    utils::{
        ResponseBuilder,
        upstream::{OutOfScope, ScopedClients, UpstreamError, UrlScope},
    },
};

use super::{
    TerraformRepositoryError,
    catalog::{
        list_provider_versions, load_release_metadata_from_storage,
        parse_release_metadata_from_version_data, record_proxy_platform,
    },
    configs::{TerraformProxyConfig, TerraformRepositoryConfigType},
    hosted::json_response,
    mirror::{
        build_mirror_archive_url, mirror_version_from_release, registry_versions_to_mirror_index,
    },
    paths::{
        TerraformRequest, parse_terraform_request, provider_archive_storage_path,
        provider_shasums_path, provider_signature_path, provider_signing_key_path,
        proxy_cache_discovery_path, proxy_cache_package_path, proxy_cache_versions_path,
    },
    signing::{parse_sha256sums, verify_detached_signature_with_keys},
    tickets::{ValidatedTicket, mint_ticket_if_private},
    types::{
        GpgPublicKey, ProviderAddress, ProviderPlatform, ProviderPlatformMetadata,
        ProviderReleaseMetadata, RegistryDownloadResponse, RegistryVersionsResponse,
        build_platform, normalize_sha256_hex,
    },
};

const MAX_CONCURRENT_PLATFORM_FETCHES: usize = 4;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct DiscoveryDocument {
    #[serde(rename = "providers.v1")]
    providers_v1: String,
}

type VerifiedSums = (Vec<u8>, Vec<u8>, GpgPublicKey);
type SumsKey = (Url, Url, Vec<String>);

pub(super) fn sums_cache_key(
    meta: &RegistryDownloadResponse,
    base: &Url,
) -> Result<SumsKey, TerraformRepositoryError> {
    Ok((
        resolve_https_url(base, &meta.shasums_url)?,
        resolve_https_url(base, &meta.shasums_signature_url)?,
        meta.signing_keys
            .gpg_public_keys
            .iter()
            .map(|k| k.ascii_armor.clone())
            .collect(),
    ))
}

#[derive(Debug)]
pub struct TerraformProxyInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub active: bool,
    pub config: RwLock<TerraformProxyConfig>,
    pub clients: ScopedClients,
    verified_sums: moka::future::Cache<SumsKey, VerifiedSums>,
    pub download_locks: DashMap<String, Arc<Mutex<()>>>,
}

/// Proxy Terraform provider repository implementation.
#[derive(Debug, Clone)]
pub struct TerraformProxy(pub Arc<TerraformProxyInner>);

impl TerraformProxy {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: TerraformProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let clients = ScopedClients::build("Pkgly Terraform Proxy/1.0").map_err(|err| {
            RepositoryFactoryError::InvalidConfig(
                TerraformRepositoryConfigType::get_type_static(),
                err.to_string(),
            )
        })?;
        Ok(Self(Arc::new(TerraformProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site,
            active: repository.active,
            // Bridge version lookup and archive requests without retaining large manifests.
            verified_sums: moka::future::Cache::builder()
                .max_capacity(8 * 1024 * 1024)
                .weigher(|key: &SumsKey, value: &VerifiedSums| {
                    (key.0.as_str().len()
                        + key.1.as_str().len()
                        + key.2.iter().map(String::len).sum::<usize>()
                        + value.0.len()
                        + value.1.len()
                        + value.2.ascii_armor.len()) as u32
                })
                .time_to_live(Duration::from_secs(
                    config.metadata_cache_ttl_secs().min(60),
                ))
                .build(),
            config: RwLock::new(config),
            clients,
            download_locks: DashMap::new(),
        })))
    }

    fn download_lock(&self, key: &str) -> Arc<Mutex<()>> {
        self.0
            .download_locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn resolve_route(
        &self,
        hostname: &str,
    ) -> Result<(Url, UrlScope, u64), TerraformRepositoryError> {
        let cfg = self.0.config.read();
        let route = cfg.route_for_hostname(hostname).ok_or_else(|| {
            TerraformRepositoryError::NotFound(format!(
                "no Terraform proxy route configured for hostname `{hostname}`"
            ))
        })?;
        let base_url = Url::parse(route.url.as_str()).map_err(|err| {
            TerraformRepositoryError::BadGateway(format!("invalid route URL: {err}"))
        })?;
        if base_url.scheme() != "https" {
            return Err(TerraformRepositoryError::BadGateway(
                "upstream Terraform registry URL must use HTTPS".to_string(),
            ));
        }
        let scope = UrlScope::origin_of(&base_url);
        let ttl = cfg.metadata_cache_ttl_secs();
        Ok((base_url, scope, ttl))
    }

    async fn authorize_read(
        &self,
        has_ticket: bool,
        authentication: &crate::repository::RepositoryAuthentication,
        auth_config: &crate::repository::RepositoryAuthConfig,
    ) -> Result<bool, RepositoryHandlerError> {
        if has_ticket {
            return Ok(true);
        }
        Ok(can_read_repository_with_auth(
            authentication,
            self.visibility(),
            self.id(),
            self.site().as_ref(),
            auth_config,
        )
        .await?)
    }

    async fn handle_read(
        &self,
        request: RepositoryRequest,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let RepositoryRequest {
            parts,
            path,
            authentication,
            auth_config,
            ..
        } = request;
        let has_ticket = parts.extensions.get::<ValidatedTicket>().is_some();
        if !self
            .authorize_read(has_ticket, &authentication, &auth_config)
            .await?
        {
            return Ok(RepoResponse::unauthorized());
        }
        let parsed = match parse_terraform_request(&path.to_string()) {
            Ok(req) => req,
            Err(err) => return Err(TerraformRepositoryError::from(err).into()),
        };

        match parsed {
            TerraformRequest::MirrorIndex(addr) => self.serve_mirror_index(&addr, head_only).await,
            TerraformRequest::MirrorVersion(addr, version) => {
                self.serve_mirror_version(&authentication, &auth_config, &addr, &version, head_only)
                    .await
            }
            TerraformRequest::MirrorDownload(addr, version, platform) => {
                self.serve_mirror_download(&addr, &version, &platform, head_only)
                    .await
            }
            _ => Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Terraform proxy repositories only support the network mirror protocol",
            )),
        }
    }

    async fn read_cache(&self, key: &str, ttl_secs: u64) -> Option<(Vec<u8>, bool)> {
        let path = StoragePath::from(key);
        let Ok(Some(StorageFile::File { meta, content })) =
            self.0.storage.open_file(self.id(), &path).await
        else {
            return None;
        };
        let size_hint = usize::try_from(meta.file_type.file_size).unwrap_or(0);
        let bytes = content.read_to_vec(size_hint).await.ok()?;
        if bytes.len() < 8 {
            return None;
        }
        let ts = u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let is_fresh = now.saturating_sub(ts) < ttl_secs;
        Some((bytes[8..].to_vec(), is_fresh))
    }

    async fn write_cache(&self, key: &str, data: &[u8]) {
        let path = StoragePath::from(key);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut buf = Vec::with_capacity(8 + data.len());
        buf.extend_from_slice(&now.to_be_bytes());
        buf.extend_from_slice(data);
        if let Err(err) = self
            .0
            .storage
            .save_file(self.id(), FileContent::Content(buf), &path)
            .await
        {
            warn!(cache_key = %key, error = %err, "Failed to write Terraform proxy cache");
        }
    }

    async fn fetch_url_bytes(
        &self,
        url: Url,
        scope: &UrlScope,
    ) -> Result<(StatusCode, Vec<u8>, Url), TerraformRepositoryError> {
        if url.scheme() != "https" {
            return Err(TerraformRepositoryError::BadGateway(
                "refusing non-HTTPS upstream URL".to_string(),
            ));
        }
        let response = self
            .0
            .clients
            .get(url, scope, OutOfScope::PublicOnly)
            .await
            .map_err(map_upstream_error)?;
        let status = response.status();
        let effective = response.url().clone();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| {
                TerraformRepositoryError::Unavailable("interrupted metadata response".into())
            })?;
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err(TerraformRepositoryError::BadGateway(
                    "provider metadata too large".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((status, bytes, effective))
    }

    async fn fetch_cached_json<T: for<'de> Deserialize<'de> + Serialize>(
        &self,
        cache_key: &str,
        url: Url,
        scope: &UrlScope,
        ttl_secs: u64,
        force_refresh: bool,
        normalize: fn(&Url, &mut T) -> Result<(), TerraformRepositoryError>,
    ) -> Result<T, TerraformRepositoryError> {
        let cached = self.read_cache(cache_key, ttl_secs).await;
        if !force_refresh
            && let Some((bytes, true)) = &cached
            && let Ok(parsed) = serde_json::from_slice::<T>(bytes)
        {
            return Ok(parsed);
        }

        let outcome = self.fetch_url_bytes(url, scope).await;
        let (parsed, should_write) =
            handle_cached_json_outcome(cache_key, outcome, cached.as_ref(), normalize)?;
        if should_write {
            self.write_cache(cache_key, &serde_json::to_vec(&parsed)?)
                .await;
        }
        Ok(parsed)
    }

    async fn discover_providers_url(
        &self,
        hostname: &str,
        base_url: &Url,
        scope: &UrlScope,
        ttl_secs: u64,
    ) -> Result<Url, TerraformRepositoryError> {
        let discovery_url = base_url
            .join("/.well-known/terraform.json")
            .map_err(|err| TerraformRepositoryError::BadGateway(err.to_string()))?;
        let cache_key = proxy_cache_discovery_path(hostname);
        let doc: DiscoveryDocument = self
            .fetch_cached_json(&cache_key, discovery_url, scope, ttl_secs, false, |_, _| {
                Ok(())
            })
            .await?;
        let resolved = base_url
            .join(&doc.providers_v1)
            .map_err(|err| TerraformRepositoryError::BadGateway(err.to_string()))?;
        if resolved.scheme() != "https" {
            return Err(TerraformRepositoryError::BadGateway(
                "upstream providers.v1 discovery URL must use HTTPS".to_string(),
            ));
        }
        Ok(ensure_trailing_slash(resolved))
    }

    async fn fetch_versions(
        &self,
        address: &ProviderAddress,
        providers_url: &Url,
        scope: &UrlScope,
        ttl_secs: u64,
    ) -> Result<RegistryVersionsResponse, TerraformRepositoryError> {
        let versions_url = providers_url
            .join(&format!(
                "{}/{}/versions",
                address.namespace, address.provider_type
            ))
            .map_err(|err| TerraformRepositoryError::BadGateway(err.to_string()))?;
        let cache_key = proxy_cache_versions_path(address);
        self.fetch_cached_json(&cache_key, versions_url, scope, ttl_secs, false, |_, _| {
            Ok(())
        })
        .await
    }

    async fn fetch_package_metadata(
        &self,
        address: &ProviderAddress,
        version: &Version,
        platform: &ProviderPlatform,
        providers_url: &Url,
        scope: &UrlScope,
        ttl_secs: u64,
        force_refresh: bool,
    ) -> Result<RegistryDownloadResponse, TerraformRepositoryError> {
        let pkg_url = providers_url
            .join(&format!(
                "{}/{}/{version}/download/{}/{}",
                address.namespace, address.provider_type, platform.os, platform.arch
            ))
            .map_err(|err| TerraformRepositoryError::BadGateway(err.to_string()))?;
        let cache_key = proxy_cache_package_path(address, version, &platform.os, &platform.arch);
        self.fetch_cached_json(
            &format!("{cache_key}.resolved"),
            pkg_url,
            scope,
            ttl_secs,
            force_refresh,
            resolve_package_links,
        )
        .await
    }

    async fn fetch_upstream_index_versions(
        &self,
        address: &ProviderAddress,
        base_url: &Url,
        scope: &UrlScope,
        ttl: u64,
    ) -> Result<Vec<String>, TerraformRepositoryError> {
        let providers_url = self
            .discover_providers_url(&address.hostname, base_url, scope, ttl)
            .await?;
        let versions_doc = self
            .fetch_versions(address, &providers_url, scope, ttl)
            .await?;
        Ok(versions_doc
            .versions
            .into_iter()
            .map(|entry| entry.version)
            .collect())
    }

    async fn serve_mirror_index(
        &self,
        address: &ProviderAddress,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let (base_url, scope, ttl) = self.resolve_route(&address.hostname)?;
        let versions = match self
            .fetch_upstream_index_versions(address, &base_url, &scope, ttl)
            .await
        {
            Ok(versions) => versions,
            Err(err) if can_fallback_to_cache(&err) => {
                let cached = list_cached_provider_versions(
                    &self.0.site.database,
                    &self.0.storage,
                    self.id(),
                    address,
                )
                .await;
                if cached.is_empty() {
                    return Err(err.into());
                }
                warn!(
                    provider = %address.project_key(),
                    error = %err,
                    count = cached.len(),
                    "Serving cached Terraform provider index after upstream error"
                );
                cached
            }
            Err(err) => return Err(err.into()),
        };
        let version_refs: Vec<&str> = versions.iter().map(String::as_str).collect();
        let index = registry_versions_to_mirror_index(version_refs);
        json_response(&index, false, head_only)
    }

    async fn serve_mirror_version(
        &self,
        authentication: &crate::repository::RepositoryAuthentication,
        auth_config: &crate::repository::RepositoryAuthConfig,
        address: &ProviderAddress,
        version: &Version,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let release = self.resolve_verified_release(address, version).await?;

        let mut tickets = BTreeMap::new();
        let mut has_tickets = false;
        if super::tickets::requires_ticket(self.visibility(), auth_config.enabled) {
            for (platform_key, platform) in &release.platforms {
                let artifact_path = format!(
                    "{}/{}/{}/{}/download/{}/{}",
                    address.hostname,
                    address.namespace,
                    address.provider_type,
                    version,
                    platform.os,
                    platform.arch
                );
                if let Some(ticket) = mint_ticket_if_private(
                    &self.0.site.database,
                    self.id(),
                    super::tickets::requires_ticket(self.visibility(), auth_config.enabled),
                    authentication,
                    &artifact_path,
                )
                .await
                .map_err(TerraformRepositoryError::from)?
                {
                    has_tickets = true;
                    tickets.insert(platform_key.clone(), ticket);
                }
            }
        }

        let version_str = version.to_string();
        let mirror_version = mirror_version_from_release(&release, &|os, arch| {
            let key = build_platform(os, arch);
            build_mirror_archive_url(
                &version_str,
                os,
                arch,
                tickets.get(&key).map(String::as_str),
            )
        })
        .ok_or_else(|| {
            TerraformRepositoryError::IntegrityFailed(
                "verified release metadata contains invalid hash".to_string(),
            )
        })?;

        json_response(&mirror_version, has_tickets, head_only)
    }

    async fn resolve_verified_release(
        &self,
        address: &ProviderAddress,
        version: &Version,
    ) -> Result<ProviderReleaseMetadata, TerraformRepositoryError> {
        let (base_url, scope, ttl) = self.resolve_route(&address.hostname)?;
        let cache_key = format!(
            "terraform-proxy-cache/{}/{version}/verified.json",
            address.project_key()
        );
        let cached = self
            .read_cache(&cache_key, ttl)
            .await
            .and_then(|(bytes, fresh)| {
                serde_json::from_slice::<ProviderReleaseMetadata>(&bytes)
                    .ok()
                    .map(|release| (release, fresh))
            });
        if let Some((release, true)) = &cached {
            return Ok(release.clone());
        }
        let persisted =
            load_release_metadata_from_storage(&self.0.storage, self.id(), address, version)
                .await?;
        let result = self
            .refresh_verified_release(address, version, base_url, scope, ttl, persisted.as_ref())
            .await;
        match result {
            Ok(release) => {
                self.write_cache(&cache_key, &serde_json::to_vec(&release)?)
                    .await;
                Ok(release)
            }
            Err(err) => {
                select_release_fallback(address, version, err, cached.map(|(r, _)| r), persisted)
            }
        }
    }

    async fn refresh_verified_release(
        &self,
        address: &ProviderAddress,
        version: &Version,
        base_url: Url,
        scope: UrlScope,
        ttl: u64,
        persisted: Option<&ProviderReleaseMetadata>,
    ) -> Result<ProviderReleaseMetadata, TerraformRepositoryError> {
        let providers_url = self
            .discover_providers_url(&address.hostname, &base_url, &scope, ttl)
            .await?;
        let versions_doc = self
            .fetch_versions(address, &providers_url, &scope, ttl)
            .await?;

        let version_str = version.to_string();
        let Some(entry) = versions_doc
            .versions
            .iter()
            .find(|v| v.version == version_str)
        else {
            return Err(TerraformRepositoryError::NotFound(format!(
                "provider {} version {version_str} not found",
                address.project_key()
            )));
        };

        let this = self.clone();
        let results: Vec<
            Result<(ProviderPlatform, RegistryDownloadResponse), TerraformRepositoryError>,
        > = stream::iter(entry.platforms.clone())
            .map(|platform| {
                let this = this.clone();
                let address = address.clone();
                let version = version.clone();
                let providers_url = providers_url.clone();
                let scope = scope.clone();
                async move {
                    let meta = this
                        .fetch_package_metadata(
                            &address,
                            &version,
                            &platform,
                            &providers_url,
                            &scope,
                            ttl,
                            false,
                        )
                        .await?;
                    Ok((platform, meta))
                }
            })
            .buffer_unordered(MAX_CONCURRENT_PLATFORM_FETCHES)
            .collect()
            .await;

        let mut platforms = BTreeMap::new();
        let mut signing_keys: Vec<GpgPublicKey> = Vec::new();
        let mut verified_checksums: Option<(BTreeMap<String, String>, GpgPublicKey)> = None;

        for result in results {
            let (platform, meta) = result?;
            let (checksums, verified_key) = match &verified_checksums {
                Some(existing) => existing.clone(),
                None => {
                    let (sums_bytes, _, key) = self
                        .verify_upstream_sums(&meta, &providers_url, &scope)
                        .await?;
                    let sums = parse_sha256sums(&sums_bytes).map_err(|err| {
                        TerraformRepositoryError::IntegrityFailed(err.to_string())
                    })?;
                    verified_checksums = Some((sums.clone(), key.clone()));
                    signing_keys.push(key.clone());
                    (sums, key)
                }
            };
            let _ = verified_key;
            let expected_sum = checksums.get(&meta.filename).ok_or_else(|| {
                TerraformRepositoryError::IntegrityFailed(format!(
                    "SHA256SUMS missing entry for `{}`",
                    meta.filename
                ))
            })?;
            let meta_sum = normalize_sha256_hex(&meta.shasum).ok_or_else(|| {
                TerraformRepositoryError::IntegrityFailed(format!(
                    "invalid shasum for `{}`",
                    meta.filename
                ))
            })?;
            if &meta_sum != expected_sum {
                return Err(TerraformRepositoryError::IntegrityFailed(format!(
                    "upstream shasum mismatch for `{}`",
                    meta.filename
                )));
            }
            let key = platform.key();
            platforms.insert(
                key,
                ProviderPlatformMetadata {
                    os: platform.os,
                    arch: platform.arch,
                    filename: meta.filename,
                    shasum: meta_sum,
                    size: 0,
                },
            );
        }

        if let Some(existing) = &persisted {
            for (key, new_meta) in &platforms {
                if let Some(old_meta) = existing.platforms.get(key)
                    && old_meta.shasum != new_meta.shasum
                {
                    return Err(TerraformRepositoryError::IntegrityFailed(format!(
                        "upstream checksum changed for cached provider {} {version_str} {key}",
                        address.project_key()
                    )));
                }
            }
        }

        let release = ProviderReleaseMetadata {
            address: address.clone(),
            version: version_str,
            protocols: entry.protocols.clone(),
            platforms,
            signing_keys,
        };
        Ok(release)
    }

    async fn verify_upstream_sums(
        &self,
        meta: &RegistryDownloadResponse,
        providers_url: &Url,
        scope: &UrlScope,
    ) -> Result<VerifiedSums, TerraformRepositoryError> {
        let key = sums_cache_key(meta, providers_url)?;
        if let Some(verified) = self.0.verified_sums.get(&key).await {
            return Ok(verified);
        }
        let sums_url = key.0.clone();
        let sig_url = key.1.clone();
        let (sums_status, sums_bytes, _) = self.fetch_url_bytes(sums_url, scope).await?;
        if !sums_status.is_success() {
            return Err(status_error(sums_status));
        }
        let (sig_status, sig_bytes, _) = self.fetch_url_bytes(sig_url, scope).await?;
        if !sig_status.is_success() {
            return Err(status_error(sig_status));
        }

        let verified_key = verify_detached_signature_with_keys(&sums_bytes, &sig_bytes, &key.2)
            .map_err(|err| TerraformRepositoryError::IntegrityFailed(err.to_string()))?;

        let verified = (sums_bytes, sig_bytes, verified_key);
        self.0.verified_sums.insert(key, verified.clone()).await;
        Ok(verified)
    }

    async fn serve_mirror_download(
        &self,
        address: &ProviderAddress,
        version: &Version,
        platform: &ProviderPlatform,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        self.resolve_route(&address.hostname)?;
        let archive_path = StoragePath::from(provider_archive_storage_path(
            address,
            version,
            &platform.os,
            &platform.arch,
        ));
        let lock_key = format!("{}/{}/{}", address.project_key(), version, platform.key());
        let lock = self.download_lock(&lock_key);
        let _guard = lock.lock().await;

        // Wait for any in-flight save before reading the ZIP and its release metadata.
        if let DynStorage::Local(local) = &self.0.storage {
            if let Some(file) = local
                .open_content(self.id(), &archive_path)
                .await
                .map_err(nr_storage::StorageError::from)
                .map_err(TerraformRepositoryError::from)?
                && let Some(release) =
                    load_release_metadata_from_storage(&self.0.storage, self.id(), address, version)
                        .await?
                && let Some(meta) = release.platforms.get(&platform.key())
            {
                return Ok(RepoResponse::Other(
                    super::staging::local_response(file, meta, head_only).await?,
                ));
            }
        } else if let Some(resp) = self
            .try_serve_cached_archive(&archive_path, head_only)
            .await?
        {
            return Ok(resp);
        }

        let archive = self
            .download_and_cache_archive(address, version, platform, &archive_path)
            .await?;
        Ok(RepoResponse::Other(archive.into_response(head_only).await?))
    }

    async fn download_and_cache_archive(
        &self,
        address: &ProviderAddress,
        version: &Version,
        platform: &ProviderPlatform,
        archive_path: &StoragePath,
    ) -> Result<StagedArchive, TerraformRepositoryError> {
        let (base_url, scope, ttl) = self.resolve_route(&address.hostname)?;
        let providers_url = self
            .discover_providers_url(&address.hostname, &base_url, &scope, ttl)
            .await?;

        let mut meta = self
            .fetch_package_metadata(
                address,
                version,
                platform,
                &providers_url,
                &scope,
                ttl,
                false,
            )
            .await?;
        let (sums_bytes, sig_bytes, verified_key) = self
            .verify_upstream_sums(&meta, &providers_url, &scope)
            .await?;
        let checksums = parse_sha256sums(&sums_bytes)
            .map_err(|err| TerraformRepositoryError::IntegrityFailed(err.to_string()))?;
        let expected_sha = checksums
            .get(&meta.filename)
            .ok_or_else(|| {
                TerraformRepositoryError::IntegrityFailed(format!(
                    "SHA256SUMS missing entry for `{}`",
                    meta.filename
                ))
            })?
            .clone();

        if normalize_sha256_hex(&meta.shasum).as_ref() != Some(&expected_sha)
            || meta.os != platform.os
            || meta.arch != platform.arch
        {
            return Err(TerraformRepositoryError::IntegrityFailed(
                "Upstream package does not match signed platform metadata".into(),
            ));
        }
        let dl_url = resolve_https_url(&providers_url, &meta.download_url)?;
        let (status, zip_bytes) = self
            .stream_and_verify_download(dl_url, &scope, &expected_sha)
            .await?;

        let zip_bytes = if matches!(
            status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE
        ) {
            debug!(
                provider = %address.project_key(),
                %version,
                platform = %platform.key(),
                %status,
                "Refreshing expired upstream Terraform download URL once"
            );
            meta = self
                .fetch_package_metadata(
                    address,
                    version,
                    platform,
                    &providers_url,
                    &scope,
                    ttl,
                    true,
                )
                .await?;
            let retry_url = resolve_https_url(&providers_url, &meta.download_url)?;
            let (retry_status, bytes) = self
                .stream_and_verify_download(retry_url, &scope, &expected_sha)
                .await?;
            if !retry_status.is_success() {
                return Err(TerraformRepositoryError::BadGateway(format!(
                    "upstream archive download returned {retry_status}"
                )));
            }
            bytes
        } else if !status.is_success() {
            return Err(TerraformRepositoryError::BadGateway(format!(
                "upstream archive download returned {status}"
            )));
        } else {
            zip_bytes
        };

        let size = zip_bytes.size;
        self.0
            .storage
            .save_file(self.id(), FileContent::Path(zip_bytes.path()), archive_path)
            .await?;
        let _ = self
            .0
            .storage
            .save_file(
                self.id(),
                FileContent::Content(sums_bytes),
                &StoragePath::from(provider_shasums_path(address, version)),
            )
            .await;
        let _ = self
            .0
            .storage
            .save_file(
                self.id(),
                FileContent::Content(sig_bytes),
                &StoragePath::from(provider_signature_path(address, version)),
            )
            .await;
        let _ = self
            .0
            .storage
            .save_file(
                self.id(),
                FileContent::Content(verified_key.ascii_armor.as_bytes().to_vec()),
                &StoragePath::from(provider_signing_key_path(address, version)),
            )
            .await;

        let platform_meta = ProviderPlatformMetadata {
            os: platform.os.clone(),
            arch: platform.arch.clone(),
            filename: meta.filename,
            shasum: expected_sha,
            size,
        };
        record_proxy_platform(
            &self.0.site.database,
            &self.0.storage,
            self.id(),
            address,
            version,
            &meta.protocols,
            &[verified_key],
            platform_meta,
        )
        .await?;

        Ok(zip_bytes)
    }

    async fn stream_and_verify_download(
        &self,
        url: Url,
        scope: &UrlScope,
        expected_sha256: &str,
    ) -> Result<(StatusCode, StagedArchive), TerraformRepositoryError> {
        if url.scheme() != "https" {
            return Err(TerraformRepositoryError::BadGateway(
                "refusing non-HTTPS archive download URL".to_string(),
            ));
        }
        let response = self
            .0
            .clients
            .get(url, scope, OutOfScope::PublicOnly)
            .await
            .map_err(map_upstream_error)?;
        let status = response.status();
        if !status.is_success() {
            return Ok((status, StagedArchive::create()?));
        }

        let mut buf = StagedArchive::create()?;
        let mut body_stream = response.bytes_stream();
        while let Some(chunk) = body_stream.next().await {
            let chunk =
                chunk.map_err(|err| TerraformRepositoryError::BadGateway(err.to_string()))?;
            buf.write(&chunk, MAX_ARCHIVE_BYTES).await.map_err(|_| {
                TerraformRepositoryError::BadGateway("could not stage upstream archive".into())
            })?;
        }
        buf.finish().await?;
        let actual_sha = buf.digest();
        if actual_sha != expected_sha256 {
            return Err(TerraformRepositoryError::IntegrityFailed(format!(
                "downloaded archive SHA-256 mismatch: expected {expected_sha256}, got {actual_sha}"
            )));
        }
        Ok((status, buf))
    }

    async fn try_serve_cached_archive(
        &self,
        storage_path: &StoragePath,
        head_only: bool,
    ) -> Result<Option<RepoResponse>, RepositoryHandlerError> {
        if head_only {
            let Some(meta) = self
                .0
                .storage
                .get_file_information(self.id(), storage_path)
                .await
                .map_err(TerraformRepositoryError::from)?
            else {
                return Ok(None);
            };
            let FileType::File(file_meta) = meta.file_type() else {
                return Ok(None);
            };
            let mut builder = ResponseBuilder::ok()
                .header(CONTENT_TYPE, "application/zip")
                .header(CONTENT_LENGTH, file_meta.file_size.to_string());
            if let Some(sha) = &file_meta.file_hash.sha2_256 {
                builder = builder.header(ETAG, sha.clone());
            }
            return Ok(Some(RepoResponse::Other(builder.body(Body::empty()))));
        }

        let Some(StorageFile::File { meta, content }) = self
            .0
            .storage
            .open_file(self.id(), storage_path)
            .await
            .map_err(TerraformRepositoryError::from)?
        else {
            return Ok(None);
        };
        let file_size = usize::try_from(meta.file_type.file_size).unwrap_or(0);
        let mut builder = ResponseBuilder::ok()
            .header(CONTENT_TYPE, "application/zip")
            .header(CONTENT_LENGTH, meta.file_type.file_size.to_string());
        if let Some(sha) = &meta.file_type.file_hash.sha2_256 {
            builder = builder.header(ETAG, sha.clone());
        }
        Ok(Some(RepoResponse::Other(
            builder.body(Body::new(content.into_body(file_size))),
        )))
    }
}

fn ensure_trailing_slash(mut url: Url) -> Url {
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    url
}

fn resolve_https_url(base: &Url, target: &str) -> Result<Url, TerraformRepositoryError> {
    let url = base.join(target).map_err(|err| {
        TerraformRepositoryError::BadGateway(format!("invalid upstream URL: {err}"))
    })?;
    if url.scheme() != "https" {
        return Err(TerraformRepositoryError::BadGateway(
            "upstream URL must use HTTPS".to_string(),
        ));
    }
    Ok(url)
}

pub(super) fn resolve_package_links(
    base: &Url,
    meta: &mut RegistryDownloadResponse,
) -> Result<(), TerraformRepositoryError> {
    for link in [
        &mut meta.download_url,
        &mut meta.shasums_url,
        &mut meta.shasums_signature_url,
    ] {
        *link = resolve_https_url(base, link)?.into();
    }
    Ok(())
}

fn transient_status(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
}

fn status_error(status: StatusCode) -> TerraformRepositoryError {
    let message = format!("upstream returned {status}");
    if transient_status(status) {
        TerraformRepositoryError::Unavailable(message)
    } else {
        TerraformRepositoryError::BadGateway(message)
    }
}

pub(super) fn transient(err: &TerraformRepositoryError) -> bool {
    matches!(
        err,
        TerraformRepositoryError::Unavailable(_) | TerraformRepositoryError::GatewayTimeout(_)
    )
}

pub(super) fn can_fallback_to_cache(err: &TerraformRepositoryError) -> bool {
    transient(err) || matches!(err, TerraformRepositoryError::BadGateway(_))
}

fn parse_cached_json<T: for<'de> Deserialize<'de>>(cached: Option<&(Vec<u8>, bool)>) -> Option<T> {
    cached.and_then(|(bytes, _)| serde_json::from_slice::<T>(bytes).ok())
}

pub(super) fn handle_cached_json_outcome<T: for<'de> Deserialize<'de>>(
    cache_key: &str,
    outcome: Result<(StatusCode, Vec<u8>, Url), TerraformRepositoryError>,
    cached: Option<&(Vec<u8>, bool)>,
    normalize: fn(&Url, &mut T) -> Result<(), TerraformRepositoryError>,
) -> Result<(T, bool), TerraformRepositoryError> {
    let err = match outcome {
        Ok((status, bytes, effective)) if status.is_success() => {
            match serde_json::from_slice::<T>(&bytes) {
                Ok(mut parsed) => {
                    normalize(&effective, &mut parsed)?;
                    return Ok((parsed, true));
                }
                Err(parse_err) => TerraformRepositoryError::BadGateway(format!(
                    "invalid upstream JSON: {parse_err}"
                )),
            }
        }
        Ok((StatusCode::NOT_FOUND, _, _)) => {
            return Err(TerraformRepositoryError::NotFound(
                "upstream resource not found".to_string(),
            ));
        }
        Ok((status, _, _)) => status_error(status),
        Err(err) => err,
    };
    if can_fallback_to_cache(&err)
        && let Some(fallback) = parse_cached_json::<T>(cached)
    {
        warn!(cache_key = %cache_key, error = %err, "Serving stale Terraform metadata after upstream error");
        return Ok((fallback, false));
    }
    Err(err)
}

pub(super) fn select_release_fallback(
    address: &ProviderAddress,
    version: &Version,
    err: TerraformRepositoryError,
    cached: Option<ProviderReleaseMetadata>,
    persisted: Option<ProviderReleaseMetadata>,
) -> Result<ProviderReleaseMetadata, TerraformRepositoryError> {
    if can_fallback_to_cache(&err)
        && let Some(fallback) = cached.or(persisted)
    {
        warn!(
            provider = %address.project_key(),
            %version,
            error = %err,
            "Serving cached Terraform release metadata after upstream error"
        );
        return Ok(fallback);
    }
    Err(err)
}

async fn release_has_cached_archive(
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
    release: &ProviderReleaseMetadata,
) -> bool {
    for platform in release.platforms.values() {
        let path = StoragePath::from(provider_archive_storage_path(
            address,
            version,
            &platform.os,
            &platform.arch,
        ));
        if storage
            .file_exists(repository_id, &path)
            .await
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub(super) async fn list_cached_versions_from_storage(
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
) -> Vec<String> {
    let provider_dir = StoragePath::from(format!("providers/{}", address.project_key()));
    let Ok(Some(StorageFile::Directory { files, .. })) =
        storage.open_file(repository_id, &provider_dir).await
    else {
        return Vec::new();
    };
    let mut versions = BTreeSet::new();
    for entry in files {
        if !matches!(entry.file_type, FileType::Directory(_)) {
            continue;
        }
        let Ok(version) = Version::parse(&entry.name) else {
            continue;
        };
        let Ok(Some(release)) =
            load_release_metadata_from_storage(storage, repository_id, address, &version).await
        else {
            continue;
        };
        if release_has_cached_archive(storage, repository_id, address, &version, &release).await {
            versions.insert(version.to_string());
        }
    }
    versions.into_iter().collect()
}

async fn list_cached_provider_versions(
    database: &sqlx::PgPool,
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
) -> Vec<String> {
    let mut versions = BTreeSet::new();
    match list_provider_versions(database, repository_id, address).await {
        Ok(rows) => {
            for row in rows {
                let Ok(version) = Version::parse(&row.version) else {
                    continue;
                };
                let release = match parse_release_metadata_from_version_data(&row.extra.0) {
                    Some(meta) => Some(meta),
                    None => load_release_metadata_from_storage(
                        storage,
                        repository_id,
                        address,
                        &version,
                    )
                    .await
                    .ok()
                    .flatten(),
                };
                if let Some(release) = release
                    && release_has_cached_archive(
                        storage,
                        repository_id,
                        address,
                        &version,
                        &release,
                    )
                    .await
                {
                    versions.insert(version.to_string());
                }
            }
        }
        Err(err) => {
            warn!(
                repository_id = %repository_id,
                provider = %address.project_key(),
                error = %err,
                "Failed to list cached Terraform provider versions from database"
            );
        }
    }
    if versions.is_empty() {
        versions.extend(list_cached_versions_from_storage(storage, repository_id, address).await);
    }
    versions.into_iter().collect()
}

fn map_upstream_error(err: UpstreamError) -> TerraformRepositoryError {
    if err.is_timeout() {
        TerraformRepositoryError::GatewayTimeout(err.to_string())
    } else if err.is_connect() || err.is_body() {
        TerraformRepositoryError::Unavailable(err.to_string())
    } else {
        TerraformRepositoryError::BadGateway(err.to_string())
    }
}

impl Repository for TerraformProxy {
    type Error = RepositoryHandlerError;

    fn get_storage(&self) -> DynStorage {
        self.0.storage.clone()
    }

    fn get_type(&self) -> &'static str {
        "terraform"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            TerraformRepositoryConfigType::get_type_static(),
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
        *self.0.visibility.read()
    }

    fn is_active(&self) -> bool {
        self.0.active
    }

    fn site(&self) -> Pkgly {
        self.0.site.clone()
    }

    fn handle_get<'a>(
        &'a self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move { this.handle_read(request, false).await }
    }

    fn handle_head<'a>(
        &'a self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move { this.handle_read(request, true).await }
    }
}
