// ABOUTME: Implements hosted Ansible Galaxy role uploads and collection publishing.
// ABOUTME: Serves v1 roles and v3 collections with validation, cataloging, and local URL generation.

use std::sync::Arc;

use base64::Engine as _;
use futures::StreamExt;
use http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use nr_core::{
    database::entities::repository::DBRepository,
    repository::{Visibility, config::RepositoryConfigType},
    storage::StoragePath,
    user::permissions::RepositoryActions,
};
use nr_storage::{DynStorage, FileContent, Storage};
use parking_lot::RwLock;
use serde_json::json;
use tracing::warn;
use uuid::Uuid;

use super::{
    AnsibleRepositoryError,
    archive::{
        MAX_ARTIFACT_BYTES, StagedArchive, validate_collection_archive_async,
        validate_role_archive_async,
    },
    catalog::{self, RecordOutcome},
    configs::{AnsibleHostedConfig, AnsibleRepositoryConfigType},
    paths::{
        AnsiblePathError, AnsibleRequest, CollectionVersionQuery, RoleSearchQuery,
        RoleVersionQuery, parse_ansible_request,
    },
    responses,
    types::{
        AnsibleArtifactMetadata, AnsibleKind, CollectionCoordinate, external_repository_base,
        normalize_sha256,
    },
};
use crate::{
    app::{
        Pkgly,
        config::MaxUpload,
        webhooks::{self, PackageWebhookActor, WebhookEventType},
    },
    repository::{
        RepoResponse, Repository, RepositoryAuthConfig, RepositoryAuthConfigType,
        RepositoryFactoryError, RepositoryHandlerError, RepositoryRequest,
        utils::can_read_repository_with_auth,
    },
    utils::ResponseBuilder,
};

#[derive(Debug)]
pub struct AnsibleHostedInner {
    pub id: Uuid,
    pub name: String,
    pub storage_name: String,
    pub visibility: RwLock<Visibility>,
    pub storage: DynStorage,
    pub site: Pkgly,
    pub active: bool,
    pub config: RwLock<AnsibleHostedConfig>,
}

/// Hosted Ansible Galaxy repository implementation.
#[derive(Debug, Clone)]
pub struct AnsibleHosted(pub Arc<AnsibleHostedInner>);

impl AnsibleHosted {
    pub async fn load(
        site: Pkgly,
        storage: DynStorage,
        repository: DBRepository,
        config: AnsibleHostedConfig,
    ) -> Result<Self, RepositoryFactoryError> {
        let storage_name = storage.storage_config().storage_config.storage_name.clone();
        Ok(Self(Arc::new(AnsibleHostedInner {
            id: repository.id,
            name: repository.name.to_string(),
            storage_name,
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

    fn id(&self) -> Uuid {
        self.0.id
    }

    fn site(&self) -> Pkgly {
        self.0.site.clone()
    }

    fn visibility(&self) -> Visibility {
        *self.0.visibility.read()
    }

    fn overwrite(&self) -> bool {
        self.0.config.read().overwrite
    }

    fn base_url(&self, headers: &HeaderMap) -> String {
        external_repository_base(&self.site(), headers, &self.0.storage_name, &self.0.name)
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
                self.serve_collection_info(&base, &coord, head_only).await
            }
            AnsibleRequest::CollectionVersions { coord } => {
                let query = CollectionVersionQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                self.serve_collection_versions(&base, &coord, &query, head_only)
                    .await
            }
            AnsibleRequest::CollectionVersion { coord, version } => {
                self.serve_collection_version(&base, &coord, &version, head_only)
                    .await
            }
            AnsibleRequest::CollectionArtifact { coord, version } => {
                self.serve_artifact(
                    AnsibleKind::Collection,
                    &coord.namespace,
                    &coord.name,
                    &version,
                    head_only,
                )
                .await
            }
            AnsibleRequest::CollectionImportTask { task_id } => {
                self.serve_collection_task(&task_id, head_only).await
            }
            AnsibleRequest::RoleSearch => {
                let query = RoleSearchQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                self.serve_role_search(&base, &query, head_only).await
            }
            AnsibleRequest::RoleVersions { role_id } => {
                let query = RoleVersionQuery::parse(request.parts.uri.query())
                    .map_err(Self::map_path_error)?;
                self.serve_role_versions(&base, &role_id, &query, head_only)
                    .await
            }
            AnsibleRequest::RoleArtifact { coord, version } => {
                self.serve_artifact(
                    AnsibleKind::Role,
                    &coord.namespace,
                    &coord.name,
                    &version,
                    head_only,
                )
                .await
            }
            AnsibleRequest::CollectionPublish | AnsibleRequest::RoleUpload { .. } => Ok(
                RepoResponse::unsupported_method_response(request.parts.method, self.full_type()),
            ),
        }
    }

    async fn serve_collection_info(
        &self,
        base: &str,
        coord: &CollectionCoordinate,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(project) =
            catalog::find_project_by_key(&self.0.site.database, self.id(), &coord.project_key())
                .await?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection not found",
            ));
        };
        let versions = catalog::list_project_versions(&self.0.site.database, &project).await?;
        if versions.is_empty() {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection not found",
            ));
        }
        let value = responses::collection_info_json(base, coord, &project, &versions);
        Ok(responses::json_response(&value, head_only))
    }

    async fn serve_collection_versions(
        &self,
        base: &str,
        coord: &CollectionCoordinate,
        query: &CollectionVersionQuery,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(project) =
            catalog::find_project_by_key(&self.0.site.database, self.id(), &coord.project_key())
                .await?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection not found",
            ));
        };
        let mut versions = catalog::list_project_versions(&self.0.site.database, &project).await?;
        versions.sort_by(|a, b| {
            let left = super::types::parse_collection_version(a.metadata.version()).ok();
            let right = super::types::parse_collection_version(b.metadata.version()).ok();
            right.cmp(&left)
        });
        let limit = query.limit.unwrap_or(100);
        let offset = query.offset.unwrap_or(0);
        let value = responses::collection_versions_json(base, coord, &versions, limit, offset);
        Ok(responses::json_response(&value, head_only))
    }

    async fn serve_collection_version(
        &self,
        base: &str,
        coord: &CollectionCoordinate,
        version: &str,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(loaded) = catalog::find_artifact_version(
            &self.0.site.database,
            self.id(),
            AnsibleKind::Collection,
            &coord.namespace,
            &coord.name,
            version,
        )
        .await
        .map_err(map_catalog_error)?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection version not found",
            ));
        };
        let value = responses::collection_version_json(
            base,
            coord,
            &loaded.project,
            &loaded.version,
            &loaded.metadata,
        );
        Ok(responses::json_response(&value, head_only))
    }

    async fn serve_collection_task(
        &self,
        task_id: &str,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Ok(task_id) = Uuid::parse_str(task_id) else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection import task not found",
            ));
        };
        let Some(loaded) =
            catalog::find_collection_version_by_id(&self.0.site.database, self.id(), task_id)
                .await
                .map_err(map_catalog_error)?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Collection import task not found",
            ));
        };
        let value = responses::collection_task_json(&loaded.version);
        Ok(responses::json_response(&value, head_only))
    }

    async fn serve_role_search(
        &self,
        base: &str,
        query: &RoleSearchQuery,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let projects = catalog::list_role_projects(&self.0.site.database, self.id()).await?;
        let owner_filter = query
            .owner_username
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase);
        let name_filter = query
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase);
        let mut entries = Vec::new();
        for project in projects {
            let Some(coord) = catalog::role_coordinate_from_project(&project) else {
                continue;
            };
            if owner_filter
                .as_deref()
                .is_some_and(|owner| owner != coord.namespace)
            {
                continue;
            }
            if name_filter
                .as_deref()
                .is_some_and(|name| name != coord.name)
            {
                continue;
            }
            let versions = catalog::list_project_versions(&self.0.site.database, &project).await?;
            if versions.is_empty() {
                continue;
            }
            entries.push((project, versions));
        }
        Ok(responses::json_response(
            &responses::role_search_json(base, &entries, query),
            head_only,
        ))
    }

    async fn serve_role_versions(
        &self,
        base: &str,
        role_id: &str,
        query: &RoleVersionQuery,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(project) =
            catalog::find_role_by_route_id(&self.0.site.database, self.id(), role_id).await?
        else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Role not found",
            ));
        };
        let Some(coord) = catalog::role_coordinate_from_project(&project) else {
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Role not found",
            ));
        };
        let versions = catalog::list_project_versions(&self.0.site.database, &project).await?;
        Ok(responses::json_response(
            &responses::role_versions_json(base, role_id, &coord, &versions, query),
            head_only,
        ))
    }

    async fn serve_artifact(
        &self,
        kind: AnsibleKind,
        namespace: &str,
        name: &str,
        version: &str,
        head_only: bool,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let key = match kind {
            AnsibleKind::Collection => format!("collection:{namespace}.{name}"),
            AnsibleKind::Role => format!("role:{namespace}.{name}"),
        };
        let mut tx = self.0.site.database.begin().await?;
        catalog::lock_project_shared(&mut tx, self.id(), &key).await?;
        let loaded =
            catalog::find_artifact_version_in(&mut tx, self.id(), kind, namespace, name, version)
                .await
                .map_err(map_catalog_error)?;
        let Some(loaded) = loaded else {
            tx.rollback().await?;
            return Ok(RepoResponse::basic_text_response(
                StatusCode::NOT_FOUND,
                "Artifact not found",
            ));
        };
        let path = StoragePath::from(loaded.version.path.as_str());
        if !responses::validate_artifact_path(&path) {
            tx.rollback().await?;
            return Err(AnsibleRepositoryError::InvalidRequest(
                "stored artifact path is invalid".to_string(),
            ));
        }
        let file = self.0.storage.open_file(self.id(), &path).await?;
        tx.rollback().await?;
        Ok(responses::stored_file_response(file, head_only)?)
    }

    async fn cleanup_hosted_replacement_if_unreferenced(
        &self,
        metadata: &AnsibleArtifactMetadata,
        storage_path: &str,
        previous_path: Option<&str>,
    ) {
        let mut check_tx = match catalog::begin_project_transaction(
            &self.0.site.database,
            self.id(),
            &metadata.project_key(),
        )
        .await
        {
            Ok(tx) => tx,
            Err(err) => {
                warn!(
                    error = %err,
                    path = storage_path,
                    "Failed to lock project while verifying Ansible replacement commit"
                );
                return;
            }
        };
        match catalog::find_artifact_version_in(
            &mut check_tx,
            self.id(),
            metadata.kind(),
            metadata.namespace(),
            metadata.name(),
            metadata.version(),
        )
        .await
        {
            Ok(Some(loaded)) if loaded.version.path == storage_path => {
                // The commit succeeded (possibly after an ambiguous I/O error).
                // The old object is no longer referenced and can be retired now.
                if let Some(previous_path) = previous_path
                    && previous_path != storage_path
                    && let Err(err) = self
                        .0
                        .storage
                        .delete_file(self.id(), &StoragePath::from(previous_path))
                        .await
                {
                    warn!(
                        error = %err,
                        path = previous_path,
                        "Failed to retire replaced Ansible artifact"
                    );
                }
                let _ = check_tx.rollback().await;
            }
            Ok(_) => {
                if let Err(err) = self
                    .0
                    .storage
                    .delete_file(self.id(), &StoragePath::from(storage_path))
                    .await
                {
                    warn!(
                        error = %err,
                        path = storage_path,
                        "Failed to clean up rolled back Ansible replacement"
                    );
                }
                let _ = check_tx.rollback().await;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    path = storage_path,
                    "Failed to verify Ansible replacement commit; leaving staged path"
                );
                let _ = check_tx.rollback().await;
            }
        }
    }

    async fn persist_artifact(
        &self,
        metadata: &AnsibleArtifactMetadata,
        staged: &StagedArchive,
        canonical_path: &str,
        publisher: Option<i32>,
        description: Option<&str>,
    ) -> Result<(RecordOutcome, String), AnsibleRepositoryError> {
        let mut tx = catalog::begin_project_transaction(
            &self.0.site.database,
            self.id(),
            &metadata.project_key(),
        )
        .await?;
        let existed = catalog::artifact_exists_in(
            &mut tx,
            self.id(),
            &metadata.project_key(),
            metadata.version(),
        )
        .await?;
        if existed && !self.overwrite() {
            return Err(AnsibleRepositoryError::Conflict(format!(
                "{}.{} version {} already exists",
                metadata.namespace(),
                metadata.name(),
                metadata.version()
            )));
        }
        let canonical_storage_path = StoragePath::from(canonical_path);
        let canonical_occupied = !existed
            && self
                .0
                .storage
                .file_exists(self.id(), &canonical_storage_path)
                .await?;
        let storage_path = if existed || canonical_occupied {
            fresh_overwrite_path(canonical_path)
        } else {
            canonical_path.to_string()
        };
        if let Err(err) = super::save_file_hidden_then_move(
            &self.0.storage,
            self.id(),
            FileContent::Path(staged.path()),
            &storage_path,
        )
        .await
        {
            let _ = tx.rollback().await;
            self.cleanup_hosted_replacement_if_unreferenced(metadata, &storage_path, None)
                .await;
            return Err(err);
        }
        let recorded = match catalog::record_artifact_in_detailed(
            &mut tx,
            self.id(),
            metadata,
            &storage_path,
            publisher,
            self.overwrite(),
            description,
        )
        .await
        {
            Ok(recorded) => recorded,
            Err(err) => {
                let _ = tx.rollback().await;
                self.cleanup_hosted_replacement_if_unreferenced(metadata, &storage_path, None)
                    .await;
                return Err(map_catalog_error(err));
            }
        };
        if let Err(err) = tx.commit().await {
            self.cleanup_hosted_replacement_if_unreferenced(
                metadata,
                &storage_path,
                recorded.previous_path.as_deref(),
            )
            .await;
            return Err(err.into());
        }
        if let Some(previous_path) = recorded.previous_path.as_deref()
            && let Err(err) = self
                .0
                .storage
                .delete_file(self.id(), &StoragePath::from(previous_path))
                .await
        {
            warn!(
                error = %err,
                path = previous_path,
                "Failed to delete legacy Ansible artifact path"
            );
        }
        Ok((recorded.outcome, storage_path))
    }

    async fn handle_collection_publish(
        &self,
        request: RepositoryRequest,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(user) = request
            .authentication
            .get_user_if_has_action(RepositoryActions::Write, self.id(), self.site().as_ref())
            .await?
        else {
            return Ok(RepoResponse::unauthorized());
        };
        let publisher_id = user.id;
        let content_type = request
            .parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                AnsibleRepositoryError::InvalidRequest("missing Content-Type".to_string())
            })?;
        if !content_type.starts_with("multipart/form-data") {
            return Err(AnsibleRepositoryError::InvalidRequest(
                "expected multipart/form-data".to_string(),
            ));
        }
        let boundary = multer::parse_boundary(content_type)
            .map_err(|err| AnsibleRepositoryError::InvalidRequest(err.to_string()))?;
        let max_upload = configured_upload_limit(
            &request.parts.extensions,
            MAX_ARTIFACT_BYTES.saturating_mul(2),
        );
        let constraints = multer::Constraints::new()
            .size_limit(multer::SizeLimit::new().whole_stream(max_upload));
        let mut multipart = multer::Multipart::with_constraints(
            request.body.into_byte_stream(),
            boundary,
            constraints,
        );
        let mut staged: Option<StagedArchive> = None;
        let mut expected_sha: Option<String> = None;
        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|err| multer_error(err))?
        {
            match field.name() {
                Some("sha256") => {
                    let value = read_field_text(field, 256).await?;
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        expected_sha = Some(normalize_sha256(trimmed).ok_or_else(|| {
                            AnsibleRepositoryError::InvalidRequest(
                                "invalid sha256 field".to_string(),
                            )
                        })?);
                    }
                }
                Some("file") => {
                    let is_base64 = field
                        .headers()
                        .get("content-transfer-encoding")
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|value| value.trim().eq_ignore_ascii_case("base64"));
                    let mut archive = StagedArchive::create()?;
                    if is_base64 {
                        write_base64_field(field, &mut archive).await?;
                    } else {
                        write_binary_field(field, &mut archive).await?;
                    }
                    archive.finish().await?;
                    staged = Some(archive);
                }
                _ => {}
            }
        }
        let staged = staged.ok_or_else(|| {
            AnsibleRepositoryError::InvalidRequest(
                "missing collection archive file field".to_string(),
            )
        })?;
        let actual_sha = staged.digest();
        if expected_sha
            .as_deref()
            .is_some_and(|expected| expected != actual_sha)
        {
            return Err(AnsibleRepositoryError::InvalidRequest(
                "sha256 does not match collection archive".to_string(),
            ));
        }
        let parsed = validate_collection_archive_async(staged.path())
            .await
            .map_err(map_archive_error)?;
        let coord = CollectionCoordinate {
            namespace: parsed.namespace.clone(),
            name: parsed.name.clone(),
        };
        let version = parsed.version.to_string();
        let metadata = AnsibleArtifactMetadata::Collection {
            namespace: coord.namespace.clone(),
            name: coord.name.clone(),
            version: version.clone(),
            filename: parsed.filename.clone(),
            sha256: actual_sha,
            size: staged.size,
            metadata_sha256: Some(parsed.manifest_sha256.clone()),
            collection_info: parsed.collection_info.clone(),
        };
        let storage_path = coord.storage_path(&version);
        let description = responses::collection_description(&metadata);
        let (outcome, actual_path) = self
            .persist_artifact(
                &metadata,
                &staged,
                &storage_path,
                Some(publisher_id),
                description.as_deref(),
            )
            .await?;
        if let Err(err) = webhooks::enqueue_package_path_event(
            &self.site(),
            self.id(),
            WebhookEventType::PackagePublished,
            actual_path,
            PackageWebhookActor {
                user_id: Some(publisher_id),
                username: None,
            },
            false,
        )
        .await
        {
            warn!(error = %err, "Failed to enqueue Ansible collection publish webhook");
        }
        let status = match &outcome {
            RecordOutcome::Created(_) => StatusCode::ACCEPTED,
            RecordOutcome::Updated(_) => StatusCode::OK,
        };
        let version_id = match outcome {
            RecordOutcome::Created(version) | RecordOutcome::Updated(version) => version.id,
        };
        let task_url = format!(
            "{}/api/v3/imports/collections/{}/",
            self.base_url(&request.parts.headers),
            version_id
        );
        Ok(RepoResponse::Other(
            ResponseBuilder::default()
                .status(status)
                .json(&json!({"task": task_url})),
        ))
    }

    async fn handle_role_upload(
        &self,
        request: RepositoryRequest,
    ) -> Result<RepoResponse, AnsibleRepositoryError> {
        let Some(user) = request
            .authentication
            .get_user_if_has_action(RepositoryActions::Write, self.id(), self.site().as_ref())
            .await?
        else {
            return Ok(RepoResponse::unauthorized());
        };
        let publisher_id = user.id;
        let parsed =
            parse_ansible_request(&request.path.to_string()).map_err(Self::map_path_error)?;
        let AnsibleRequest::RoleUpload { coord, version } = parsed else {
            return Ok(RepoResponse::unsupported_method_response(
                request.parts.method,
                self.full_type(),
            ));
        };
        let upload_limit = configured_upload_limit(&request.parts.extensions, MAX_ARTIFACT_BYTES)
            .min(MAX_ARTIFACT_BYTES);
        let mut staged = StagedArchive::create()?;
        let mut stream = request.body.into_byte_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(map_handler_error)?;
            staged.write(&chunk, upload_limit).await?;
        }
        staged.finish().await?;
        let parsed_archive = validate_role_archive_async(staged.path())
            .await
            .map_err(map_archive_error)?;
        let sha256 = staged.digest();
        let filename = coord.filename(&version);
        let metadata = AnsibleArtifactMetadata::Role {
            namespace: coord.namespace.clone(),
            name: coord.name.clone(),
            version: version.clone(),
            filename,
            sha256,
            size: staged.size,
            description: parsed_archive.description.clone(),
            dependencies: parsed_archive.dependencies.clone(),
        };
        let storage_path = coord.storage_path(&version);
        let (outcome, actual_path) = self
            .persist_artifact(
                &metadata,
                &staged,
                &storage_path,
                Some(publisher_id),
                parsed_archive.description.as_deref(),
            )
            .await?;
        if let Err(err) = webhooks::enqueue_package_path_event(
            &self.site(),
            self.id(),
            WebhookEventType::PackagePublished,
            actual_path,
            PackageWebhookActor {
                user_id: Some(publisher_id),
                username: None,
            },
            false,
        )
        .await
        {
            warn!(error = %err, "Failed to enqueue Ansible role publish webhook");
        }
        let status = match outcome {
            RecordOutcome::Created(_) => StatusCode::CREATED,
            RecordOutcome::Updated(_) => StatusCode::OK,
        };
        Ok(RepoResponse::Other(
            ResponseBuilder::default().status(status).json(&json!({
                "namespace": coord.namespace,
                "name": coord.name,
                "version": version,
            })),
        ))
    }
}

pub(super) fn configured_upload_limit(extensions: &http::Extensions, fallback: u64) -> u64 {
    extensions
        .get::<MaxUpload>()
        .copied()
        .unwrap_or_default()
        .byte_limit()
        .map_or(fallback, |bytes| u64::try_from(bytes).unwrap_or(fallback))
}

pub(super) fn fresh_overwrite_path(canonical_path: &str) -> String {
    let (directory, filename) = canonical_path
        .rsplit_once('/')
        .unwrap_or((".", canonical_path));
    let revision = Uuid::new_v4().simple();
    if directory == "." {
        format!("revisions/{revision}/{filename}")
    } else {
        format!("{directory}/revisions/{revision}/{filename}")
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

fn multer_error(error: multer::Error) -> AnsibleRepositoryError {
    match error {
        multer::Error::FieldSizeExceeded { .. } | multer::Error::StreamSizeExceeded { .. } => {
            AnsibleRepositoryError::PayloadTooLarge(error.to_string())
        }
        other => AnsibleRepositoryError::InvalidRequest(format!("multipart error: {other}")),
    }
}

async fn read_field_text(
    mut field: multer::Field<'_>,
    limit: usize,
) -> Result<String, AnsibleRepositoryError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|err| AnsibleRepositoryError::InvalidRequest(err.to_string()))?
    {
        if bytes.len() + chunk.len() > limit {
            return Err(AnsibleRepositoryError::InvalidRequest(
                "multipart text field is too large".to_string(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|err| AnsibleRepositoryError::InvalidRequest(err.to_string()))
}

async fn write_binary_field(
    mut field: multer::Field<'_>,
    staged: &mut StagedArchive,
) -> Result<(), AnsibleRepositoryError> {
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|err| AnsibleRepositoryError::InvalidRequest(err.to_string()))?
    {
        staged
            .write(&chunk, MAX_ARTIFACT_BYTES)
            .await
            .map_err(map_archive_error)?;
    }
    Ok(())
}

async fn decode_base64_chunk(
    pending: &mut Vec<u8>,
    staged: &mut StagedArchive,
) -> Result<(), AnsibleRepositoryError> {
    let usable = pending.len() / 4 * 4;
    if usable == 0 {
        return Ok(());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&pending[..usable])
        .map_err(|err| {
            AnsibleRepositoryError::InvalidRequest(format!("invalid base64 upload content: {err}"))
        })?;
    pending.drain(..usable);
    staged
        .write(&decoded, MAX_ARTIFACT_BYTES)
        .await
        .map_err(map_archive_error)
}

async fn write_base64_field(
    mut field: multer::Field<'_>,
    staged: &mut StagedArchive,
) -> Result<(), AnsibleRepositoryError> {
    let mut pending: Vec<u8> = Vec::with_capacity(8192);
    let mut raw_chars: u64 = 0;
    let max_chars = (MAX_ARTIFACT_BYTES / 3)
        .saturating_mul(4)
        .saturating_add(4096);
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|err| AnsibleRepositoryError::InvalidRequest(err.to_string()))?
    {
        for byte in chunk.iter().copied() {
            if byte.is_ascii_whitespace() {
                continue;
            }
            raw_chars += 1;
            if raw_chars > max_chars {
                return Err(AnsibleRepositoryError::PayloadTooLarge(
                    "base64 upload exceeds archive limit".to_string(),
                ));
            }
            pending.push(byte);
            if pending.len() >= 8192 {
                decode_base64_chunk(&mut pending, staged).await?;
            }
        }
    }
    if !pending.is_empty() {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&pending)
            .map_err(|err| {
                AnsibleRepositoryError::InvalidRequest(format!(
                    "invalid base64 upload content: {err}"
                ))
            })?;
        staged
            .write(&decoded, MAX_ARTIFACT_BYTES)
            .await
            .map_err(map_archive_error)?;
    }
    Ok(())
}

impl Repository for AnsibleHosted {
    type Error = RepositoryHandlerError;

    fn get_storage(&self) -> DynStorage {
        self.0.storage.clone()
    }

    fn get_type(&self) -> &'static str {
        "ansible"
    }

    fn full_type(&self) -> &'static str {
        "ansible/hosted"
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
            let parsed =
                parse_ansible_request(&request.path.to_string()).map_err(Self::map_path_error)?;
            let response = match parsed {
                AnsibleRequest::CollectionPublish => {
                    this.handle_collection_publish(request).await?
                }
                _ => RepoResponse::unsupported_method_response(
                    request.parts.method,
                    this.full_type(),
                ),
            };
            Ok(response)
        })
    }

    fn handle_put(
        &self,
        request: RepositoryRequest,
    ) -> impl std::future::Future<Output = Result<RepoResponse, Self::Error>> + Send {
        let this = self.clone();
        Box::pin(async move {
            let parsed =
                parse_ansible_request(&request.path.to_string()).map_err(Self::map_path_error)?;
            let response = match parsed {
                AnsibleRequest::RoleUpload { .. } => this.handle_role_upload(request).await?,
                _ => RepoResponse::unsupported_method_response(
                    request.parts.method,
                    this.full_type(),
                ),
            };
            Ok(response)
        })
    }
}
