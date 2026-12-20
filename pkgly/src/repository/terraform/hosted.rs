// ABOUTME: Hosts signed Terraform provider releases published via multipart upload.
// ABOUTME: Serves network mirror and direct provider registry endpoints with optional download tickets.

use std::{collections::BTreeMap, sync::Arc};

use super::staging::{MAX_ARCHIVE_BYTES, StagedArchive, stage_error};
use axum::body::Body;

use http::{
    HeaderValue, StatusCode,
    header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG},
};
use nr_core::{
    database::entities::repository::DBRepository,
    repository::{Visibility, config::RepositoryConfigType},
    storage::StoragePath,
    user::permissions::RepositoryActions,
};
use nr_storage::{DynStorage, FileContent, FileType, Storage, StorageFile};
use parking_lot::RwLock;
use semver::Version;
use serde_json::json;

use tracing::warn;
use uuid::Uuid;

use crate::{
    app::{
        Pkgly,
        webhooks::{self, PackageWebhookActor, WebhookEventType},
    },
    repository::{
        RepoResponse, Repository, RepositoryAuthConfigType, RepositoryFactoryError,
        RepositoryHandlerError, RepositoryRequest, utils::can_read_repository_with_auth,
    },
    utils::ResponseBuilder,
};

use super::{
    TerraformRepositoryError,
    catalog::{
        list_provider_versions, load_release_metadata, parse_release_metadata_from_version_data,
        record_hosted_release,
    },
    configs::{TerraformHostedConfig, TerraformRepositoryConfigType},
    mirror::{
        build_mirror_archive_url, mirror_version_from_release, registry_versions_to_mirror_index,
    },
    paths::{
        TerraformRequest, parse_terraform_request, provider_archive_storage_path,
        provider_metadata_storage_path, provider_shasums_path, provider_signature_path,
        provider_signing_key_path,
    },
    registry::build_provider_download_response,
    signing::{
        parse_canonical_archive_filename, parse_sha256sums, validate_zip_reader,
        verify_detached_signature_with_keys,
    },
    tickets::{ValidatedTicket, mint_ticket_if_private},
    types::{
        ProviderAddress, ProviderPlatform, ProviderPlatformMetadata, ProviderReleaseMetadata,
        ProviderVersion, RegistryVersionsResponse, build_platform, parse_provider_version,
    },
};

const PRIVATE_NO_STORE: &str = "private, no-store";

#[derive(Debug)]
pub struct TerraformHostedInner {
    pub id: Uuid,
    pub name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub active: bool,
    pub config: RwLock<TerraformHostedConfig>,
}

/// Hosted Terraform provider repository implementation.
#[derive(Debug, Clone)]
pub struct TerraformHosted(pub Arc<TerraformHostedInner>);

struct UploadedArchive {
    filename: String,
    bytes: StagedArchive,
}

struct ParsedUpload {
    namespace: String,
    provider_type: String,
    version: Version,
    protocols: Vec<String>,
    archives: Vec<UploadedArchive>,
    shasums: Vec<u8>,
    signature: Vec<u8>,
    public_key: String,
}

impl TerraformHosted {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: TerraformHostedConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        Ok(Self(Arc::new(TerraformHostedInner {
            id: repository.id,
            name: repository.name.to_string(),
            visibility: RwLock::new(repository.visibility),
            storage,
            site,
            active: repository.active,
            config: RwLock::new(config),
        })))
    }

    pub fn is_active_repo(&self) -> bool {
        self.0.active
    }

    pub fn hostname(&self) -> Option<String> {
        let app_url = self.0.site.instance.lock().app_url.clone();
        let fallback = if app_url.is_empty() {
            None
        } else {
            Some(app_url)
        };
        self.0.config.read().resolved_hostname(fallback.as_deref())
    }

    fn require_hostname(&self) -> Result<String, TerraformRepositoryError> {
        self.hostname().ok_or_else(|| {
            TerraformRepositoryError::InvalidRequest(
                "Terraform hosted repository hostname is not configured and site.app_url is unset"
                    .to_string(),
            )
        })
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
                self.serve_archive(&addr, &version, &platform, head_only)
                    .await
            }
            TerraformRequest::RegistryVersions {
                namespace,
                provider_type,
            } => {
                self.serve_registry_versions(&namespace, &provider_type, head_only)
                    .await
            }
            TerraformRequest::RegistryDownload {
                namespace,
                provider_type,
                version,
                platform,
            } => {
                self.serve_registry_download(
                    &authentication,
                    &auth_config,
                    &namespace,
                    &provider_type,
                    &version,
                    &platform,
                    head_only,
                )
                .await
            }
            TerraformRequest::RegistryArchive {
                namespace,
                provider_type,
                version,
                platform,
            } => {
                let addr = self.hosted_address(&namespace, &provider_type)?;
                self.serve_archive(&addr, &version, &platform, head_only)
                    .await
            }
            TerraformRequest::RegistryShasums {
                namespace,
                provider_type,
                version,
            } => {
                let addr = self.hosted_address(&namespace, &provider_type)?;
                if load_release_metadata(
                    &self.0.site.database,
                    &self.0.storage,
                    self.id(),
                    &addr,
                    &version,
                )
                .await?
                .is_none()
                {
                    return Ok(RepoResponse::basic_text_response(
                        StatusCode::NOT_FOUND,
                        "Provider release not found",
                    ));
                }
                let path = StoragePath::from(provider_shasums_path(&addr, &version));
                self.serve_stored_file(&path, "text/plain; charset=utf-8", head_only)
                    .await
            }
            TerraformRequest::RegistrySignature {
                namespace,
                provider_type,
                version,
            } => {
                let addr = self.hosted_address(&namespace, &provider_type)?;
                if load_release_metadata(
                    &self.0.site.database,
                    &self.0.storage,
                    self.id(),
                    &addr,
                    &version,
                )
                .await?
                .is_none()
                {
                    return Ok(RepoResponse::basic_text_response(
                        StatusCode::NOT_FOUND,
                        "Provider release not found",
                    ));
                }
                let path = StoragePath::from(provider_signature_path(&addr, &version));
                self.serve_stored_file(&path, "application/octet-stream", head_only)
                    .await
            }
            TerraformRequest::Upload => Ok(RepoResponse::unsupported_method_response(
                parts.method,
                self.full_type(),
            )),
        }
    }

    fn hosted_address(
        &self,
        namespace: &str,
        provider_type: &str,
    ) -> Result<ProviderAddress, RepositoryHandlerError> {
        let host = self.require_hostname()?;
        ProviderAddress::new(&host, namespace, provider_type)
            .map_err(|err| TerraformRepositoryError::from(err).into())
    }

    fn ensure_matching_mirror_host(
        &self,
        address: &ProviderAddress,
    ) -> Result<(), RepositoryHandlerError> {
        let host = self.require_hostname()?;
        if address.hostname != host {
            return Err(TerraformRepositoryError::NotFound(format!(
                "provider hostname {} is not served by this repository",
                address.hostname
            ))
            .into());
        }
        Ok(())
    }

    async fn serve_mirror_index(
        &self,
        address: &ProviderAddress,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        self.ensure_matching_mirror_host(address)?;
        let rows = list_provider_versions(&self.0.site.database, self.id(), address)
            .await
            .map_err(TerraformRepositoryError::from)?;
        if rows.is_empty() {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider not found",
            ));
        }
        let version_refs: Vec<&str> = rows.iter().map(|row| row.version.as_str()).collect();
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
        self.ensure_matching_mirror_host(address)?;
        let Some(release) = load_release_metadata(
            &self.0.site.database,
            &self.0.storage,
            self.id(),
            address,
            version,
        )
        .await?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider version not found",
            ));
        };

        let mut tickets_by_platform = BTreeMap::new();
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
                    tickets_by_platform.insert(platform_key.clone(), ticket);
                }
            }
        }

        let version_str = version.to_string();
        let mirror_version = mirror_version_from_release(&release, &|os, arch| {
            let key = build_platform(os, arch);
            let ticket = tickets_by_platform.get(&key).map(String::as_str);
            build_mirror_archive_url(&version_str, os, arch, ticket)
        })
        .ok_or_else(|| {
            TerraformRepositoryError::IntegrityFailed(
                "release metadata contains invalid archive checksum".to_string(),
            )
        })?;

        json_response(&mirror_version, has_tickets, head_only)
    }

    async fn serve_registry_versions(
        &self,
        namespace: &str,
        provider_type: &str,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let addr = self.hosted_address(namespace, provider_type)?;
        let rows = list_provider_versions(&self.0.site.database, self.id(), &addr)
            .await
            .map_err(TerraformRepositoryError::from)?;
        if rows.is_empty() {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider not found",
            ));
        }

        let mut versions = Vec::new();
        for row in &rows {
            if let Some(release) = parse_release_metadata_from_version_data(&row.extra.0) {
                let platforms = release
                    .platforms
                    .values()
                    .map(|p| ProviderPlatform {
                        os: p.os.clone(),
                        arch: p.arch.clone(),
                    })
                    .collect();
                versions.push(ProviderVersion {
                    version: release.version,
                    protocols: release.protocols,
                    platforms,
                });
            }
        }

        json_response(&RegistryVersionsResponse { versions }, false, head_only)
    }

    async fn serve_registry_download(
        &self,
        authentication: &crate::repository::RepositoryAuthentication,
        auth_config: &crate::repository::RepositoryAuthConfig,
        namespace: &str,
        provider_type: &str,
        version: &Version,
        platform: &ProviderPlatform,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let addr = self.hosted_address(namespace, provider_type)?;
        let Some(release) = load_release_metadata(
            &self.0.site.database,
            &self.0.storage,
            self.id(),
            &addr,
            version,
        )
        .await?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider version not found",
            ));
        };

        let key = platform.key();
        if !release.platforms.contains_key(&key) {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider platform not found",
            ));
        }

        let archive_path = format!(
            "v1/providers/{namespace}/{provider_type}/{version}/archives/{}/{}",
            platform.os, platform.arch
        );
        let shasums_path = format!("v1/providers/{namespace}/{provider_type}/{version}/SHA256SUMS");
        let sig_path = format!("v1/providers/{namespace}/{provider_type}/{version}/SHA256SUMS.sig");

        let archive_ticket = mint_ticket_if_private(
            &self.0.site.database,
            self.id(),
            super::tickets::requires_ticket(self.visibility(), auth_config.enabled),
            authentication,
            &archive_path,
        )
        .await
        .map_err(TerraformRepositoryError::from)?;
        let shasums_ticket = mint_ticket_if_private(
            &self.0.site.database,
            self.id(),
            super::tickets::requires_ticket(self.visibility(), auth_config.enabled),
            authentication,
            &shasums_path,
        )
        .await
        .map_err(TerraformRepositoryError::from)?;
        let sig_ticket = mint_ticket_if_private(
            &self.0.site.database,
            self.id(),
            super::tickets::requires_ticket(self.visibility(), auth_config.enabled),
            authentication,
            &sig_path,
        )
        .await
        .map_err(TerraformRepositoryError::from)?;

        let has_tickets =
            archive_ticket.is_some() || shasums_ticket.is_some() || sig_ticket.is_some();

        let payload = build_provider_download_response(
            &release,
            &platform.os,
            &platform.arch,
            archive_ticket.as_deref(),
            shasums_ticket.as_deref(),
            sig_ticket.as_deref(),
        )
        .ok_or_else(|| {
            TerraformRepositoryError::NotFound("Provider platform not found".to_string())
        })?;

        json_response(&payload, has_tickets, head_only)
    }

    async fn serve_archive(
        &self,
        address: &ProviderAddress,
        version: &Version,
        platform: &ProviderPlatform,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        self.ensure_matching_mirror_host(address)?;
        if load_release_metadata(
            &self.0.site.database,
            &self.0.storage,
            self.id(),
            address,
            version,
        )
        .await?
        .is_none_or(|release| !release.platforms.contains_key(&platform.key()))
        {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Provider archive not found",
            ));
        }
        let storage_path = StoragePath::from(provider_archive_storage_path(
            address,
            version,
            &platform.os,
            &platform.arch,
        ));
        self.serve_stored_file(&storage_path, "application/zip", head_only)
            .await
    }

    async fn serve_stored_file(
        &self,
        storage_path: &StoragePath,
        content_type: &str,
        head_only: bool,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        if head_only {
            let Some(meta) = self
                .0
                .storage
                .get_file_information(self.id(), storage_path)
                .await
                .map_err(TerraformRepositoryError::from)?
            else {
                return Ok(RepoResponse::basic_text_response(
                    StatusCode::NOT_FOUND,
                    "File not found",
                ));
            };
            let FileType::File(file_meta) = meta.file_type() else {
                return Ok(RepoResponse::basic_text_response(
                    StatusCode::NOT_FOUND,
                    "File not found",
                ));
            };
            let mut builder = ResponseBuilder::ok()
                .header(CONTENT_TYPE, content_type)
                .header(CONTENT_LENGTH, file_meta.file_size.to_string());
            if let Some(sha) = &file_meta.file_hash.sha2_256 {
                builder = builder.header(ETAG, sha.clone());
            }
            return Ok(RepoResponse::Other(builder.body(Body::empty())));
        }

        let Some(StorageFile::File { meta, content }) = self
            .0
            .storage
            .open_file(self.id(), storage_path)
            .await
            .map_err(TerraformRepositoryError::from)?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "File not found",
            ));
        };
        let file_size = usize::try_from(meta.file_type.file_size).unwrap_or(0);
        let mut builder = ResponseBuilder::ok()
            .header(CONTENT_TYPE, content_type)
            .header(CONTENT_LENGTH, meta.file_type.file_size.to_string());
        if let Some(sha) = &meta.file_type.file_hash.sha2_256 {
            builder = builder.header(ETAG, sha.clone());
        }
        Ok(RepoResponse::Other(
            builder.body(Body::new(content.into_body(file_size))),
        ))
    }

    async fn handle_upload(
        &self,
        request: RepositoryRequest,
    ) -> Result<RepoResponse, RepositoryHandlerError> {
        let Some(user) = request
            .authentication
            .get_user_if_has_action(RepositoryActions::Write, self.id(), self.site().as_ref())
            .await?
        else {
            return Ok(RepoResponse::unauthorized());
        };
        let publisher_id = user.id;
        let hostname = self.require_hostname()?;
        let upload = parse_upload_multipart(request).await?;
        let address = ProviderAddress::new(&hostname, &upload.namespace, &upload.provider_type)
            .map_err(TerraformRepositoryError::from)?;

        let release = verify_upload(&address, &upload)?;
        self.persist_verified_release(&address, &upload, &release, publisher_id)
            .await?;

        let response = ResponseBuilder::created().json(&json!({
            "hostname": address.hostname,
            "namespace": address.namespace,
            "type": address.provider_type,
            "version": release.version,
            "platforms": release.platforms.keys().collect::<Vec<_>>(),
        }));
        Ok(RepoResponse::Other(response))
    }

    async fn persist_verified_release(
        &self,
        address: &ProviderAddress,
        upload: &ParsedUpload,
        release: &ProviderReleaseMetadata,
        publisher_id: i32,
    ) -> Result<(), RepositoryHandlerError> {
        let mut tx = super::catalog::lock_provider(&self.0.site.database, self.id(), address)
            .await
            .map_err(TerraformRepositoryError::from)?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM projects p JOIN project_versions v ON p.id=v.project_id
             WHERE p.repository_id=$1 AND p.key=$2 AND v.version=$3)",
        )
        .bind(self.id())
        .bind(address.project_key())
        .bind(&release.version)
        .fetch_one(&mut *tx)
        .await
        .map_err(TerraformRepositoryError::from)?;
        if exists {
            return Err(TerraformRepositoryError::Conflict(format!(
                "{} {}",
                address.project_key(),
                release.version
            ))
            .into());
        }
        let mut written_paths: Vec<StoragePath> = Vec::new();
        let write_result = async {
            for archive in &upload.archives {
                let parsed = parse_canonical_archive_filename(&archive.filename)
                    .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;
                let path = StoragePath::from(provider_archive_storage_path(
                    address,
                    &upload.version,
                    &parsed.platform.os,
                    &parsed.platform.arch,
                ));
                self.0
                    .storage
                    .save_file(self.id(), FileContent::Path(archive.bytes.path()), &path)
                    .await
                    .map_err(TerraformRepositoryError::from)?;
                written_paths.push(path);
            }

            for (path_str, content) in [
                (
                    provider_shasums_path(address, &upload.version),
                    upload.shasums.clone(),
                ),
                (
                    provider_signature_path(address, &upload.version),
                    upload.signature.clone(),
                ),
                (
                    provider_signing_key_path(address, &upload.version),
                    upload.public_key.as_bytes().to_vec(),
                ),
            ] {
                let path = StoragePath::from(path_str);
                self.0
                    .storage
                    .save_file(self.id(), FileContent::Content(content), &path)
                    .await
                    .map_err(TerraformRepositoryError::from)?;
                written_paths.push(path);
            }

            let meta_path =
                StoragePath::from(provider_metadata_storage_path(address, &upload.version));
            written_paths.push(meta_path);

            record_hosted_release(
                &mut tx,
                &self.0.storage,
                self.id(),
                release,
                Some(publisher_id),
            )
            .await?;
            Ok::<(), TerraformRepositoryError>(())
        }
        .await;

        if let Err(err) = write_result {
            for path in &written_paths {
                if let Err(error) = self.0.storage.delete_file(self.id(), path).await {
                    warn!(?error, %path, "Failed to clean up Terraform upload");
                }
            }
            return Err(err.into());
        }

        tx.commit().await.map_err(TerraformRepositoryError::from)?;
        if let Some(first_platform) = release.platforms.values().next() {
            let webhook_path = provider_archive_storage_path(
                address,
                &upload.version,
                &first_platform.os,
                &first_platform.arch,
            );
            if let Err(err) = webhooks::enqueue_package_path_event(
                &self.site(),
                self.id(),
                WebhookEventType::PackagePublished,
                webhook_path,
                PackageWebhookActor {
                    user_id: Some(publisher_id),
                    username: None,
                },
                false,
            )
            .await
            {
                warn!(error = %err, "Failed to enqueue Terraform publish webhook");
            }
        }

        Ok(())
    }
}

fn verify_upload(
    address: &ProviderAddress,
    upload: &ParsedUpload,
) -> Result<ProviderReleaseMetadata, TerraformRepositoryError> {
    let gpg_key = verify_detached_signature_with_keys(
        &upload.shasums,
        &upload.signature,
        std::slice::from_ref(&upload.public_key),
    )
    .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;

    let checksums = parse_sha256sums(&upload.shasums)
        .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;

    let mut platforms = BTreeMap::new();
    for archive in &upload.archives {
        let parsed = parse_canonical_archive_filename(&archive.filename)
            .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;
        if parsed.provider_type != address.provider_type || parsed.version != upload.version {
            return Err(TerraformRepositoryError::InvalidRequest(format!(
                "archive filename `{}` does not match provider `{}` version `{}`",
                archive.filename, address.provider_type, upload.version
            )));
        }
        let key = parsed.platform.key();
        if platforms.contains_key(&key) {
            return Err(TerraformRepositoryError::InvalidRequest(format!(
                "duplicate platform `{key}` in upload"
            )));
        }
        let expected_sha = checksums.get(&archive.filename).ok_or_else(|| {
            TerraformRepositoryError::InvalidRequest(format!(
                "SHA256SUMS is missing entry for `{}`",
                archive.filename
            ))
        })?;
        let actual_sha = archive.bytes.digest();
        validate_zip_reader(
            std::fs::File::open(archive.bytes.path()).map_err(stage_error)?,
            &address.provider_type,
            &upload.version,
            &parsed.platform.os,
        )
        .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;
        if &actual_sha != expected_sha {
            return Err(TerraformRepositoryError::InvalidRequest(format!(
                "SHA-256 mismatch for `{}`: expected {expected_sha}, got {actual_sha}",
                archive.filename
            )));
        }
        platforms.insert(
            key,
            ProviderPlatformMetadata {
                os: parsed.platform.os,
                arch: parsed.platform.arch,
                filename: archive.filename.clone(),
                shasum: actual_sha,
                size: archive.bytes.size,
            },
        );
    }

    Ok(ProviderReleaseMetadata {
        address: address.clone(),
        version: upload.version.to_string(),
        protocols: upload.protocols.clone(),
        platforms,
        signing_keys: vec![gpg_key],
    })
}

async fn parse_upload_multipart(
    request: RepositoryRequest,
) -> Result<ParsedUpload, RepositoryHandlerError> {
    let content_type = request
        .parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            TerraformRepositoryError::InvalidRequest("missing Content-Type".to_string())
        })?;
    if !content_type.starts_with("multipart/form-data") {
        return Err(TerraformRepositoryError::InvalidRequest(
            "expected multipart/form-data".to_string(),
        )
        .into());
    }
    let boundary = multer::parse_boundary(content_type).map_err(|err| {
        TerraformRepositoryError::InvalidRequest(format!("invalid boundary: {err}"))
    })?;
    use crate::app::config::MaxUpload;
    let limit = request
        .parts
        .extensions
        .get::<MaxUpload>()
        .copied()
        .unwrap_or_default()
        .byte_limit()
        .map_or(u64::MAX, |bytes| bytes as u64);
    let constraints = multer::Constraints::new().size_limit(
        multer::SizeLimit::new()
            .whole_stream(limit)
            .per_field(4 * 1024 * 1024)
            .for_field("archives", MAX_ARCHIVE_BYTES),
    );
    let mut multipart =
        multer::Multipart::with_constraints(request.body.into_byte_stream(), boundary, constraints);

    let mut namespace = None;
    let mut provider_type = None;
    let mut version_raw = None;
    let mut protocols_raw = None;
    let mut archives = Vec::new();
    let mut shasums = None;
    let mut signature = None;
    let mut public_key = None;

    while let Some(field) = multipart.next_field().await.map_err(|err| {
        TerraformRepositoryError::InvalidRequest(format!("multipart error: {err}"))
    })? {
        match field.name() {
            Some("namespace") => namespace = Some(field_text(field, "namespace").await?),
            Some("type") => provider_type = Some(field_text(field, "type").await?),
            Some("version") => version_raw = Some(field_text(field, "version").await?),
            Some("protocols") => protocols_raw = Some(field_text(field, "protocols").await?),
            Some("public_key") => public_key = Some(field_text(field, "public_key").await?),
            Some("shasums") => shasums = Some(field_bytes(field, "shasums").await?),
            Some("signature") => signature = Some(field_bytes(field, "signature").await?),
            Some("archives") => {
                let filename = field.file_name().map(str::to_string).ok_or_else(|| {
                    TerraformRepositoryError::InvalidRequest(
                        "archive upload field is missing filename".to_string(),
                    )
                })?;
                let mut field = field;
                let mut bytes = StagedArchive::create()?;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?
                {
                    bytes.write(&chunk, MAX_ARCHIVE_BYTES).await?;
                }
                bytes.finish().await?;
                archives.push(UploadedArchive { filename, bytes });
            }
            _ => {}
        }
    }

    let version_str = required_field(version_raw, "version")?;
    let version = parse_provider_version(&version_str).map_err(TerraformRepositoryError::from)?;
    let protocols: Vec<String> = required_field(protocols_raw, "protocols")?
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if protocols.is_empty() {
        return Err(TerraformRepositoryError::InvalidRequest(
            "protocols must contain at least one plugin protocol version".to_string(),
        )
        .into());
    }
    if archives.is_empty() {
        return Err(TerraformRepositoryError::InvalidRequest(
            "at least one archive file is required".to_string(),
        )
        .into());
    }

    Ok(ParsedUpload {
        namespace: required_field(namespace, "namespace")?,
        provider_type: required_field(provider_type, "type")?,
        version,
        protocols,
        archives,
        shasums: required_field(shasums, "shasums")?,
        signature: required_field(signature, "signature")?,
        public_key: required_field(public_key, "public_key")?,
    })
}

async fn field_text(
    field: multer::Field<'_>,
    name: &str,
) -> Result<String, TerraformRepositoryError> {
    field
        .text()
        .await
        .map(|s| s.trim().to_string())
        .map_err(|err| TerraformRepositoryError::InvalidRequest(format!("invalid {name}: {err}")))
}

async fn field_bytes(
    field: multer::Field<'_>,
    name: &str,
) -> Result<Vec<u8>, TerraformRepositoryError> {
    field
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|err| TerraformRepositoryError::InvalidRequest(format!("invalid {name}: {err}")))
}

fn required_field<T>(value: Option<T>, name: &str) -> Result<T, TerraformRepositoryError> {
    value.ok_or_else(|| {
        TerraformRepositoryError::InvalidRequest(format!("missing required field `{name}`"))
    })
}

pub(crate) fn json_response<T: serde::Serialize>(
    value: &T,
    private_no_store: bool,
    head_only: bool,
) -> Result<RepoResponse, RepositoryHandlerError> {
    let body = serde_json::to_vec(value).map_err(TerraformRepositoryError::from)?;
    let mut builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, body.len().to_string());
    if private_no_store {
        builder = builder.header(CACHE_CONTROL, HeaderValue::from_static(PRIVATE_NO_STORE));
    }
    let response = if head_only {
        builder.body(Body::empty())
    } else {
        builder.body(body)
    };
    Ok(RepoResponse::Other(response))
}

impl Repository for TerraformHosted {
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

    fn handle_post<'a>(
        &'a self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        async move {
            if request.path.to_string().trim_matches('/') == "upload" {
                return this.handle_upload(request).await;
            }
            Ok(RepoResponse::unsupported_method_response(
                request.parts.method,
                this.full_type(),
            ))
        }
    }
}
