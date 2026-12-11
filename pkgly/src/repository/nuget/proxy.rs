use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use chrono::Utc;
use http::StatusCode;
use nr_core::{
    database::entities::repository::DBRepository,
    repository::{Visibility, config::RepositoryConfigType, proxy_url::ProxyURL},
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, Storage};
use parking_lot::RwLock;
use serde_json::Value;
use tokio::sync::RwLock as AsyncRwLock;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use super::{
    NugetError, NugetProxyConfig,
    utils::{
        REPOSITORY_TYPE_ID, base_repository_path, can_read_with_auth, external_repository_base,
        json_response, parse_flatcontainer_index_versions, parse_published_package,
        read_storage_bytes, registration_index_path, rewrite_upstream_urls, save_json_cache,
        save_text_cache, service_index, upsert_proxy_metadata,
    },
};
use crate::utils::upstream::{OutOfScope, ScopedClients, UrlScope};
use crate::{
    app::Pkgly,
    repository::{
        RepoResponse, Repository, RepositoryAuthConfigType, RepositoryFactoryError,
        RepositoryRequest, proxy::release_age::ReleaseAgePolicy,
    },
};

mod release_age;

use release_age::{PublishTimes, UnlistedVersion};

/// How long upstream publish times are reused before being fetched again.
const PUBLISH_TIMES_TTL: Duration = Duration::from_secs(600);

/// How long a catalog leaf's `created` time is remembered. It never changes.
const CATALOG_CREATED_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Catalog leaves fetched per package each time its publish times are
/// refreshed. Unlisted versions beyond the budget stay blocked until a later
/// refresh, when the earlier lookups are served from cache.
const MAX_CATALOG_LOOKUPS: usize = 16;

#[derive(Debug, Clone)]
struct ProxyResources {
    flatcontainer_base: String,
    /// Registration hive served to clients and used for publish times: the
    /// SemVer 2.0 hive (`RegistrationsBaseUrl/3.6.0`) when the upstream has
    /// one, so it lists the same versions as the flat container.
    registration_base: String,
    /// First `RegistrationsBaseUrl`, when it differs from `registration_base`.
    /// Documents cached by older releases link to pages of this hive.
    legacy_registration_base: Option<String>,
    /// Prefix of catalog leaf URLs (`Catalog/3.0.0` without `index.json`).
    catalog_base: Option<String>,
    publish_base: Option<String>,
}

impl ProxyResources {
    /// Upstream locations of a registration document, preferred hive first.
    fn registration_urls(&self, relative: &str) -> Result<Vec<Url>, NugetError> {
        std::iter::once(&self.registration_base)
            .chain(&self.legacy_registration_base)
            .map(|base| Url::parse(&format!("{base}/{relative}")).map_err(NugetError::from))
            .collect()
    }
}

#[derive(Debug)]
pub struct NugetProxyInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub active: bool,
    pub upstream_url: ProxyURL,
    pub clients: ScopedClients,
    /// The origin of the configured upstream service index.
    scope: UrlScope,
    resources: AsyncRwLock<Option<ProxyResources>>,
    release_age: RwLock<Option<ReleaseAgePolicy>>,
    publish_times: moka::future::Cache<String, Arc<PublishTimes>>,
    /// Catalog leaf URL -> real `created` time of an unlisted version.
    catalog_created: moka::future::Cache<String, String>,
}

#[derive(Debug, Clone)]
pub struct NugetProxy(pub Arc<NugetProxyInner>);

impl NugetProxy {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: NugetProxyConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let invalid = |message: String| {
            RepositoryFactoryError::InvalidConfig(
                super::NugetRepositoryConfigType::get_type_static(),
                message,
            )
        };
        let clients =
            ScopedClients::build("Pkgly NuGet Proxy").map_err(|err| invalid(err.to_string()))?;
        let scope = Url::parse(config.upstream_url.as_str())
            .map(|url| UrlScope::origin_of(&url))
            .map_err(|err| invalid(err.to_string()))?;
        Ok(Self(Arc::new(NugetProxyInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site,
            active: repository.active,
            upstream_url: config.upstream_url,
            clients,
            scope,
            resources: AsyncRwLock::new(None),
            release_age: RwLock::new(ReleaseAgePolicy::from_config(&config.release_age)),
            publish_times: moka::future::Cache::builder()
                .max_capacity(10_000)
                .time_to_live(PUBLISH_TIMES_TTL)
                .build(),
            catalog_created: moka::future::Cache::builder()
                .max_capacity(10_000)
                .time_to_live(CATALOG_CREATED_TTL)
                .build(),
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

    fn base_path(&self) -> String {
        let storage = self
            .storage()
            .storage_config()
            .storage_config
            .storage_name
            .clone();
        base_repository_path(&storage, &self.0.name)
    }

    /// Sends a GET to the upstream feed.
    ///
    /// Every URL the proxy requests after the service index is taken from
    /// upstream documents: resource bases from the service index, pages and
    /// catalog leaves from registration documents, and redirect targets. A
    /// destination on the configured upstream's own origin is held to the
    /// normal egress policy. Any other destination must be a public one: the
    /// instance's private egress exceptions are not available to hosts that
    /// only upstream metadata named.
    async fn upstream_get(
        &self,
        url: Url,
    ) -> Result<reqwest::Response, crate::utils::upstream::UpstreamError> {
        self.0
            .clients
            .get(url, &self.0.scope, OutOfScope::PublicOnly)
            .await
    }

    fn upstream_service_index_url(&self) -> Result<Url, NugetError> {
        let upstream = self.0.upstream_url.as_str();
        if upstream.ends_with("/index.json") {
            return Url::parse(upstream).map_err(NugetError::from);
        }
        let mut url = Url::parse(upstream).map_err(NugetError::from)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| NugetError::InvalidPackage("Invalid upstream URL".into()))?;
            segments.push("v3");
            segments.push("index.json");
        }
        Ok(url)
    }

    async fn discover_resources(&self) -> Result<ProxyResources, NugetError> {
        let cached_resources = self.0.resources.read().await.clone();
        if let Some(cached) = cached_resources {
            return Ok(cached);
        }

        let service_index_url = self.upstream_service_index_url()?;
        let response = self.upstream_get(service_index_url).await?;
        if !response.status().is_success() {
            return Err(NugetError::InvalidPackage(format!(
                "NuGet upstream service index returned {}",
                response.status()
            )));
        }
        let value: Value = response.json().await?;
        let Some(resources) = value.get("resources").and_then(Value::as_array) else {
            return Err(NugetError::InvalidPackage(
                "NuGet upstream service index missing resources".into(),
            ));
        };

        let mut flatcontainer_base = None;
        let mut registration_base = None;
        let mut semver2_registration_base = None;
        let mut publish_base = None;
        let mut catalog_base = None;
        for resource in resources {
            let Some(resource_type) = resource.get("@type") else {
                continue;
            };
            let Some(resource_id) = resource.get("@id").and_then(Value::as_str) else {
                continue;
            };
            let matches_type = |needle: &str| match resource_type {
                Value::String(value) => value.contains(needle),
                Value::Array(values) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|value| value.contains(needle)),
                _ => false,
            };
            if flatcontainer_base.is_none() && matches_type("PackageBaseAddress") {
                flatcontainer_base = Some(resource_id.trim_end_matches('/').to_string());
            }
            if semver2_registration_base.is_none() && matches_type("RegistrationsBaseUrl/3.6.0") {
                semver2_registration_base = Some(resource_id.trim_end_matches('/').to_string());
            }
            if registration_base.is_none() && matches_type("RegistrationsBaseUrl") {
                registration_base = Some(resource_id.trim_end_matches('/').to_string());
            }
            if publish_base.is_none() && matches_type("PackagePublish") {
                publish_base = Some(resource_id.trim_end_matches('/').to_string());
            }
            if catalog_base.is_none() && matches_type("Catalog/3.0.0") {
                catalog_base = resource_id
                    .strip_suffix("index.json")
                    .filter(|base| base.ends_with('/'))
                    .map(str::to_owned);
            }
        }

        let first_registration_base = registration_base.ok_or_else(|| {
            NugetError::InvalidPackage("NuGet upstream missing RegistrationsBaseUrl".into())
        })?;
        let registration_base =
            semver2_registration_base.unwrap_or_else(|| first_registration_base.clone());
        let resources = ProxyResources {
            flatcontainer_base: flatcontainer_base.ok_or_else(|| {
                NugetError::InvalidPackage("NuGet upstream missing PackageBaseAddress".into())
            })?,
            legacy_registration_base: Some(first_registration_base)
                .filter(|legacy| *legacy != registration_base),
            registration_base,
            catalog_base,
            publish_base,
        };
        *self.0.resources.write().await = Some(resources.clone());
        Ok(resources)
    }

    /// Loads a JSON document from cache or upstream. `Err(response)` carries
    /// a ready error response (not found, upstream failure).
    ///
    /// `upstream_urls` are tried in order; a later one is only used when the
    /// earlier ones answer `404`.
    async fn load_json(
        &self,
        upstream_urls: Vec<Url>,
        cache_path: &StoragePath,
        local_base: &str,
        rewrite_registration: bool,
    ) -> Result<Result<Value, RepoResponse>, NugetError> {
        if let Some(bytes) =
            super::utils::read_storage_bytes(&self.storage(), self.id(), cache_path).await?
        {
            return Ok(Ok(serde_json::from_slice(&bytes)?));
        }

        let mut found = None;
        for upstream_url in upstream_urls {
            let response = self.upstream_get(upstream_url.clone()).await?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            if !response.status().is_success() {
                warn!(status = %response.status(), url = %upstream_url, "NuGet proxy upstream request failed");
                return Ok(Err(RepoResponse::basic_text_response(
                    StatusCode::BAD_GATEWAY,
                    "Upstream NuGet request failed",
                )));
            }
            found = Some(response);
            break;
        }
        let Some(response) = found else {
            return Ok(Err(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Package not found",
            )));
        };

        // nuget.org serves its SemVer 2.0 registration hive gzip-encoded.
        let bytes = response.bytes().await?;
        let mut value: Value = serde_json::from_slice(&release_age::decode_body(&bytes)?)?;
        if rewrite_registration {
            let resources = self.discover_resources().await?;
            for registration_base in std::iter::once(&resources.registration_base)
                .chain(&resources.legacy_registration_base)
            {
                rewrite_upstream_urls(
                    &mut value,
                    registration_base,
                    &resources.flatcontainer_base,
                    resources.publish_base.as_deref(),
                    local_base,
                );
            }
        }
        save_json_cache(&self.storage(), self.id(), cache_path, &value).await?;
        Ok(Ok(value))
    }

    /// Loads a JSON document and applies `filter` before responding.
    /// `filter` returns `false` when the whole document must be hidden.
    async fn fetch_json(
        &self,
        upstream_urls: Vec<Url>,
        cache_path: &StoragePath,
        method: http::Method,
        local_base: &str,
        rewrite_registration: bool,
        filter: impl FnOnce(&mut Value) -> bool,
    ) -> Result<RepoResponse, NugetError> {
        let mut value = match self
            .load_json(upstream_urls, cache_path, local_base, rewrite_registration)
            .await?
        {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        if !filter(&mut value) {
            return Ok(blocked_response());
        }
        Ok(RepoResponse::Other(json_response(&method, &value)))
    }

    /// Serves a registration index or page document, hiding versions the
    /// release age policy does not allow.
    async fn fetch_registration(
        &self,
        package_id: &str,
        upstream_urls: Vec<Url>,
        cache_path: &StoragePath,
        method: http::Method,
        local_base: &str,
    ) -> Result<RepoResponse, NugetError> {
        let times = self.policy_and_times(package_id).await?;
        let is_page = cache_path.to_string().contains("/page/");
        self.fetch_json(
            upstream_urls,
            cache_path,
            method,
            local_base,
            true,
            |value| {
                let Some((policy, times)) = times else {
                    return true;
                };
                let removed = release_age::filter_registration(value, &times, &policy, Utc::now());
                debug!(
                    package = package_id,
                    removed, "Applied NuGet minimum release age"
                );
                // A page with no eligible version left is not served at all.
                !(is_page && release_age::registration_is_empty(value))
            },
        )
        .await
    }

    fn release_age_policy(&self, package_id: &str) -> Option<ReleaseAgePolicy> {
        self.0
            .release_age
            .read()
            .clone()
            .filter(|policy| policy.applies_to(package_id))
    }

    /// The policy that applies to `package_id` together with its publish
    /// times, or `None` when the package is not subject to a policy.
    async fn policy_and_times(
        &self,
        package_id: &str,
    ) -> Result<Option<(ReleaseAgePolicy, Arc<PublishTimes>)>, NugetError> {
        let Some(policy) = self.release_age_policy(package_id) else {
            return Ok(None);
        };
        let times = self.publish_times(package_id, &policy).await?;
        Ok(Some((policy, times)))
    }

    /// Upstream publish times for `package_id`, cached for [`PUBLISH_TIMES_TTL`].
    ///
    /// The policy fails closed: when the times cannot be established the
    /// request is refused with `502` and a message that says why, instead of
    /// serving unverified versions or an opaque internal error.
    async fn publish_times(
        &self,
        package_id: &str,
        policy: &ReleaseAgePolicy,
    ) -> Result<Arc<PublishTimes>, NugetError> {
        let key = package_id.to_ascii_lowercase();
        if let Some(times) = self.0.publish_times.get(&key).await {
            return Ok(times);
        }
        let times = match self.fetch_publish_times(&key, policy).await {
            Ok(times) => Arc::new(times),
            Err(error) => {
                warn!(package = %key, %error, "Could not establish NuGet publish times");
                return Err(NugetError::Upstream(RELEASE_AGE_UNVERIFIED.to_owned()));
            }
        };
        self.0.publish_times.insert(key, times.clone()).await;
        Ok(times)
    }

    async fn fetch_publish_times(
        &self,
        lower_id: &str,
        policy: &ReleaseAgePolicy,
    ) -> Result<PublishTimes, NugetError> {
        let resources = self.discover_resources().await?;
        let base = &resources.registration_base;
        let mut times = PublishTimes::new();
        let mut unlisted = Vec::new();
        let index_url = Url::parse(&format!("{base}/{lower_id}/index.json"))?;
        let Some(index) = self.fetch_registration_document(index_url).await? else {
            return Ok(times);
        };
        for page in release_age::collect_publish_times(&index, &mut times, &mut unlisted) {
            // Only follow pages inside the same registration hive. The check
            // runs on the parsed URL so `..` segments cannot escape the hive.
            let page = Url::parse(&page)?;
            if !page.as_str().starts_with(&format!("{base}/")) {
                warn!(%page, "Ignoring NuGet registration page outside the upstream hive");
                continue;
            }
            if let Some(page) = self.fetch_registration_document(page).await? {
                release_age::collect_publish_times(&page, &mut times, &mut unlisted);
            }
        }
        self.resolve_unlisted(
            &mut times,
            unlisted,
            policy,
            resources.catalog_base.as_deref(),
        )
        .await;
        Ok(times)
    }

    /// Establishes a publish time for unlisted versions, whose registration
    /// entry only carries nuget.org's 1900 placeholder.
    ///
    /// A version whose catalog entry was committed before the policy cutoff is
    /// old enough without any lookup. Otherwise the real `created` time is
    /// read from the catalog leaf. Versions that cannot be resolved are left
    /// out of `times`, which blocks them.
    async fn resolve_unlisted(
        &self,
        times: &mut PublishTimes,
        unlisted: Vec<UnlistedVersion>,
        policy: &ReleaseAgePolicy,
        catalog_base: Option<&str>,
    ) {
        let now = Utc::now();
        let mut budget = MAX_CATALOG_LOOKUPS;
        // Newest versions first: they are the ones most likely to be requested.
        for entry in unlisted.into_iter().rev() {
            if let Some(not_after) = entry
                .not_after
                .filter(|not_after| policy.allows_timestamp(Some(not_after), now))
            {
                times.insert(entry.version, not_after);
                continue;
            }
            let Some(catalog_entry) = entry.catalog_entry else {
                continue;
            };
            if let Some(created) = self
                .catalog_created(&catalog_entry, catalog_base, &mut budget)
                .await
            {
                times.insert(entry.version, created);
            }
        }
    }

    /// Real creation time of an unlisted version, from its catalog leaf.
    /// Returns `None` (blocking the version) when it cannot be obtained.
    async fn catalog_created(
        &self,
        catalog_entry: &str,
        catalog_base: Option<&str>,
        budget: &mut usize,
    ) -> Option<String> {
        if let Some(created) = self.0.catalog_created.get(catalog_entry).await {
            return Some(created);
        }
        // Only the catalog the upstream service index advertises is trusted.
        // The check runs on the parsed URL so `..` segments cannot escape it.
        let url = Url::parse(catalog_entry).ok()?;
        if !catalog_base.is_some_and(|base| url.as_str().starts_with(base)) {
            warn!(%catalog_entry, "Ignoring NuGet catalog entry outside the upstream catalog");
            return None;
        }
        if *budget == 0 {
            debug!(%catalog_entry, "NuGet catalog lookup budget exhausted; version stays blocked");
            return None;
        }
        *budget -= 1;
        let leaf = match self.fetch_registration_document(url).await {
            Ok(leaf) => leaf?,
            Err(error) => {
                warn!(%catalog_entry, %error, "NuGet catalog lookup failed; version stays blocked");
                return None;
            }
        };
        let created = release_age::catalog_created(&leaf)?;
        self.0
            .catalog_created
            .insert(catalog_entry.to_owned(), created.clone())
            .await;
        Some(created)
    }

    async fn fetch_registration_document(&self, url: Url) -> Result<Option<Value>, NugetError> {
        let response = self.upstream_get(url.clone()).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            warn!(status = %response.status(), %url, "NuGet registration request failed");
            return Err(NugetError::Upstream(format!(
                "Could not verify package publish times: upstream returned {}",
                response.status()
            )));
        }
        let bytes = response.bytes().await?;
        let decoded = release_age::decode_body(&bytes)?;
        Ok(Some(serde_json::from_slice(&decoded)?))
    }

    /// Returns a blocking response when `version` of `package_id` is too new.
    async fn check_version_age(
        &self,
        package_id: &str,
        version: &str,
    ) -> Result<Option<RepoResponse>, NugetError> {
        let Some((policy, times)) = self.policy_and_times(package_id).await? else {
            return Ok(None);
        };
        if release_age::version_allowed(&times, version, &policy, Utc::now()) {
            return Ok(None);
        }
        Ok(Some(blocked_response()))
    }

    async fn fetch_binary(
        &self,
        upstream_url: Url,
        cache_path: &StoragePath,
    ) -> Result<RepoResponse, NugetError> {
        if self.storage().file_exists(self.id(), cache_path).await? {
            if let Some(bytes) = read_storage_bytes(&self.storage(), self.id(), cache_path).await? {
                self.index_cached_package(cache_path, bytes.into(), Some(&upstream_url))
                    .await;
            }
            return Ok(self
                .storage()
                .open_file(self.id(), cache_path)
                .await?
                .into());
        }
        let response = self.upstream_get(upstream_url.clone()).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Package not found",
            ));
        }
        if !response.status().is_success() {
            warn!(status = %response.status(), url = %upstream_url, "NuGet proxy upstream binary request failed");
            return Ok(RepoResponse::basic_text_response(
                StatusCode::BAD_GATEWAY,
                "Upstream NuGet request failed",
            ));
        }
        let bytes = response.bytes().await?;
        self.storage()
            .save_file(self.id(), FileContent::Content(bytes.to_vec()), cache_path)
            .await?;
        self.index_cached_package(cache_path, bytes.clone(), Some(&upstream_url))
            .await;
        Ok(self
            .storage()
            .open_file(self.id(), cache_path)
            .await?
            .into())
    }

    async fn index_cached_package(
        &self,
        cache_path: &StoragePath,
        bytes: Bytes,
        upstream_url: Option<&Url>,
    ) {
        let package = match parse_published_package(bytes.clone()) {
            Ok(package) => package,
            Err(err) => {
                warn!(?err, path = %cache_path, "Failed to parse cached NuGet package for indexing");
                return;
            }
        };

        let upstream_url_str = upstream_url.map(Url::as_str);
        if let Err(err) = upsert_proxy_metadata(
            &self.site(),
            self.id(),
            &package,
            cache_path,
            upstream_url_str,
            bytes.len() as u64,
        )
        .await
        {
            warn!(?err, path = %cache_path, "Failed to upsert NuGet proxy metadata");
        }
    }

    async fn fetch_nuspec(
        &self,
        upstream_url: Url,
        cache_path: &StoragePath,
        method: http::Method,
    ) -> Result<RepoResponse, NugetError> {
        if let Some(bytes) =
            super::utils::read_storage_bytes(&self.storage(), self.id(), cache_path).await?
        {
            let xml = String::from_utf8(bytes)?;
            return Ok(RepoResponse::Other(super::utils::xml_response(
                &method, xml,
            )));
        }
        let response = self.upstream_get(upstream_url.clone()).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Package not found",
            ));
        }
        if !response.status().is_success() {
            warn!(status = %response.status(), url = %upstream_url, "NuGet proxy upstream nuspec request failed");
            return Ok(RepoResponse::basic_text_response(
                StatusCode::BAD_GATEWAY,
                "Upstream NuGet request failed",
            ));
        }
        let text = response.text().await?;
        save_text_cache(&self.storage(), self.id(), cache_path, text.clone()).await?;
        Ok(RepoResponse::Other(super::utils::xml_response(
            &method, text,
        )))
    }

    async fn handle_read(&self, request: RepositoryRequest) -> Result<RepoResponse, NugetError> {
        let authentication = request.authentication.clone();
        let can_read =
            can_read_with_auth(&authentication, self.visibility(), self.id(), &self.site()).await?;
        if !can_read {
            return Ok(RepoResponse::unauthorized());
        }

        // A trailing slash names the same resource, so it is routed, checked
        // against the release age policy and cached exactly like the path
        // without it.
        let path = request.path.to_string();
        let path = path.trim_end_matches('/');
        let cache_path = StoragePath::from(path);
        let method = request.parts.method.clone();
        let local_base =
            external_repository_base(&self.site(), Some(&request.parts), &self.base_path());
        if path.is_empty()
            || path == "v3"
            || path == "v3/"
            || path == "v3/index.json"
            || path == "index.json"
        {
            let body = service_index(&local_base, false);
            return Ok(RepoResponse::Other(json_response(&method, &body)));
        }

        let parts: Vec<_> = path.split('/').collect();
        let resources = self.discover_resources().await?;
        if parts.len() >= 4
            && parts[0] == "v3"
            && parts[1] == "flatcontainer"
            && parts[3] == "index.json"
        {
            let upstream = Url::parse(&format!(
                "{}/{}/index.json",
                resources.flatcontainer_base, parts[2]
            ))?;
            let times = self.policy_and_times(parts[2]).await?;
            return self
                .fetch_json(
                    vec![upstream],
                    &cache_path,
                    method.clone(),
                    &local_base,
                    false,
                    |value| {
                        if let Some((policy, times)) = times {
                            let removed = release_age::filter_flatcontainer_index(
                                value,
                                &times,
                                &policy,
                                Utc::now(),
                            );
                            debug!(
                                package = parts[2],
                                removed, "Applied NuGet minimum release age"
                            );
                        }
                        true
                    },
                )
                .await;
        }
        if parts.len() == 5
            && parts[0] == "v3"
            && parts[1] == "flatcontainer"
            && parts[4].ends_with(".nupkg")
        {
            if let Some(blocked) = self.check_version_age(parts[2], parts[3]).await? {
                return Ok(blocked);
            }
            let upstream = Url::parse(&format!(
                "{}/{}/{}/{}",
                resources.flatcontainer_base, parts[2], parts[3], parts[4]
            ))?;
            return self.fetch_binary(upstream, &cache_path).await;
        }
        if parts.len() == 5
            && parts[0] == "v3"
            && parts[1] == "flatcontainer"
            && parts[4].ends_with(".nuspec")
        {
            if let Some(blocked) = self.check_version_age(parts[2], parts[3]).await? {
                return Ok(blocked);
            }
            let upstream = Url::parse(&format!(
                "{}/{}/{}/{}",
                resources.flatcontainer_base, parts[2], parts[3], parts[4]
            ))?;
            return self
                .fetch_nuspec(upstream, &cache_path, method.clone())
                .await;
        }
        if parts.len() == 4
            && parts[0] == "v3"
            && parts[1] == "registration"
            && parts[3] == "index.json"
        {
            let upstream = resources.registration_urls(&format!("{}/index.json", parts[2]))?;
            return self
                .fetch_registration(parts[2], upstream, &cache_path, method, &local_base)
                .await;
        }
        // Pages of packages with many versions are not inlined in the index:
        // `v3/registration/<id>/page/<lower>/<upper>.json`.
        if parts.len() == 6
            && parts[0] == "v3"
            && parts[1] == "registration"
            && parts[3] == "page"
            && parts[5].ends_with(".json")
        {
            let upstream = resources
                .registration_urls(&format!("{}/page/{}/{}", parts[2], parts[4], parts[5]))?;
            return self
                .fetch_registration(parts[2], upstream, &cache_path, method, &local_base)
                .await;
        }
        if parts.len() == 4
            && parts[0] == "v3"
            && parts[1] == "registration"
            && parts[3].ends_with(".json")
        {
            let version = parts[3].trim_end_matches(".json");
            if let Some(blocked) = self.check_version_age(parts[2], version).await? {
                return Ok(blocked);
            }
            let upstream = resources.registration_urls(&format!("{}/{}", parts[2], parts[3]))?;
            return self
                .fetch_json(upstream, &cache_path, method, &local_base, true, |_| true)
                .await;
        }

        let _ = parse_flatcontainer_index_versions(&Value::Null);
        let _ = registration_index_path(parts.get(2).copied().unwrap_or_default());
        Ok(RepoResponse::basic_text_response(
            StatusCode::NOT_FOUND,
            format!("Unsupported NuGet path: {path}"),
        ))
    }
}

/// Body of the `502` returned when publish times cannot be established.
const RELEASE_AGE_UNVERIFIED: &str = "Minimum release age could not be verified: the upstream NuGet registration is unavailable. \
     The request was refused rather than served unverified; try again later.";

fn blocked_response() -> RepoResponse {
    RepoResponse::basic_text_response(
        StatusCode::NOT_FOUND,
        "Package version is not available: it is newer than this proxy's minimum release age",
    )
}

impl Repository for NugetProxy {
    type Error = NugetError;

    fn get_storage(&self) -> DynStorage {
        self.storage()
    }

    fn get_type(&self) -> &'static str {
        REPOSITORY_TYPE_ID
    }

    fn full_type(&self) -> &'static str {
        "nuget/proxy"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            super::NugetRepositoryConfigType::get_type_static(),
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
        let config = nr_core::database::entities::repository::DBRepositoryConfig::<
            super::NugetRepositoryConfig,
        >::get_config(
            self.id(),
            super::NugetRepositoryConfigType::get_type_static(),
            self.site().as_ref(),
        )
        .await?
        .map(|cfg| cfg.value.0);
        // Only the release age policy is hot-reloaded; upstream changes need a restart.
        let policy = match config {
            Some(super::NugetRepositoryConfig::Proxy(config)) => {
                ReleaseAgePolicy::from_config(&config.release_age)
            }
            _ => None,
        };
        *self.0.release_age.write() = policy;
        self.0.publish_times.invalidate_all();
        Ok(())
    }

    fn handle_get(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move { this.handle_read(request).await }
    }

    fn handle_head(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move { this.handle_read(request).await }
    }
}
