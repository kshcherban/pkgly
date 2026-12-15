// ABOUTME: Persists cached proxy artifacts in the project and package catalogs.
// ABOUTME: Tracks Docker object references alongside manifest catalog updates.
use async_trait::async_trait;
use nr_core::{
    database::entities::project::{DBProject, NewProject, ProjectDBType, versions::NewVersion},
    repository::project::{ProxyArtifactKey, ProxyArtifactMeta, ReleaseType, VersionData},
};
use sqlx::PgPool;
use thiserror::Error;
use tracing::{debug, instrument, warn};
use uuid::Uuid;

use crate::{app::Pkgly, utils::ResponseBuilder};

#[derive(Debug, Error)]
pub enum ProxyIndexingError {
    #[error("proxy metadata missing version for package {package}")]
    MissingVersion { package: String },
    #[error("proxy metadata missing package key")]
    MissingPackageKey,
    #[error("proxy metadata missing cache path")]
    MissingCachePath,
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait ProxyIndexing: Send + Sync {
    async fn record_cached_artifact(
        &self,
        meta: ProxyArtifactMeta,
    ) -> Result<(), ProxyIndexingError>;

    async fn evict_cached_artifact(&self, key: ProxyArtifactKey) -> Result<(), ProxyIndexingError>;
}

#[derive(Clone)]
pub struct DatabaseProxyIndexer {
    site: Pkgly,
    repository_id: Uuid,
}

impl DatabaseProxyIndexer {
    pub fn new(site: Pkgly, repository_id: Uuid) -> Self {
        Self {
            site,
            repository_id,
        }
    }
}

/// Returns `true` when `error` is a PostgreSQL unique constraint violation.
pub(crate) fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|database| database.is_unique_violation())
}

async fn ensure_project(
    db: &PgPool,
    repository_id: Uuid,
    meta: &ProxyArtifactMeta,
) -> Result<DBProject, ProxyIndexingError> {
    if let Some(project) =
        DBProject::find_by_project_key(&meta.package_key, repository_id, db).await?
    {
        return Ok(project);
    }

    let new_project = NewProject {
        scope: None,
        project_key: meta.package_key.clone(),
        name: meta.package_name.clone(),
        description: None,
        repository: repository_id,
        storage_path: format!("{}/", meta.package_key),
    };
    let project = new_project.insert(db).await?;
    Ok(project)
}

fn normalize_version_path(path: &str, package_key: &str, version: &str) -> String {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        return format!("{package_key}/{version}");
    }
    trimmed.to_lowercase()
}

/// Removes every catalog row that would collide with the artifact being
/// recorded: the same project/version, and any row in the repository that
/// already claims the same cache path (possibly under another project).
///
/// `project_versions` has a unique index on `(repository_id, LOWER(path))`,
/// so both kinds of rows must be gone before the insert.
async fn delete_conflicting_versions(
    db: &PgPool,
    repository_id: Uuid,
    project_id: Uuid,
    version: &str,
    version_path: &str,
) -> Result<(), ProxyIndexingError> {
    sqlx::query(
        r#"
        DELETE FROM project_versions
        WHERE repository_id = $1
          AND ((project_id = $2 AND version = $3) OR LOWER(path) = $4)
        "#,
    )
    .bind(repository_id)
    .bind(project_id)
    .bind(version)
    .bind(version_path.to_lowercase())
    .execute(db)
    .await?;
    Ok(())
}

async fn delete_version_by_path(
    db: &PgPool,
    repository_id: Uuid,
    path: &str,
) -> Result<u64, ProxyIndexingError> {
    let normalized = path.trim().trim_matches('/').to_lowercase();
    if normalized.is_empty() {
        return Ok(0);
    }
    let outcome = sqlx::query(
        r#"
        DELETE FROM project_versions
        WHERE repository_id = $1
          AND LOWER(path) = $2
        "#,
    )
    .bind(repository_id)
    .bind(normalized)
    .execute(db)
    .await?;
    Ok(outcome.rows_affected())
}

/// Update the same cached file in place. Deleting its version would cascade to
/// package_files before the catalog upsert has a chance to retain its digests.
async fn update_cached_version(
    db: &PgPool,
    project_id: Uuid,
    version: &str,
    path: &str,
    meta: &ProxyArtifactMeta,
) -> Result<bool, ProxyIndexingError> {
    use nr_core::database::entities::{
        package_file::DBPackageFile, project::versions::DBProjectVersion,
    };

    let mut patch = serde_json::to_value(meta)?;
    for key in ["content_digest", "upstream_digest"] {
        if patch[key]
            .as_str()
            .is_some_and(|value| value.trim().is_empty())
        {
            patch[key] = serde_json::Value::Null;
        }
    }
    let updated = sqlx::query_as::<_, DBProjectVersion>(
        "UPDATE project_versions SET
            extra = jsonb_set(extra, '{extra}', (extra->'extra') || jsonb_strip_nulls(
                CASE WHEN extra->'extra'->>'content_digest' IS NOT NULL AND $4::jsonb->>'content_digest' IS NULL
                     THEN $4::jsonb - 'size' ELSE $4::jsonb END)),
            updated_at = NOW()
         WHERE project_id=$1 AND version=$2 AND LOWER(path)=$3
           AND extra->'extra'->>'type'='proxy_artifact'
         RETURNING *",
    )
    .bind(project_id)
    .bind(version)
    .bind(path)
    .bind(patch)
    .fetch_optional(db)
    .await?;
    if let Some(updated) = updated {
        DBPackageFile::upsert_from_project_version(db, &updated).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Records a cached proxy artifact in the catalog.
///
/// The operation is idempotent: recording the same artifact again, or an
/// artifact whose cache path is already claimed by another project/version in
/// the repository, replaces the existing row instead of failing on the
/// `(repository_id, LOWER(path))` unique index. A unique violation caused by a
/// concurrent request recording the same artifact is treated as success.
async fn record_cached_artifact_in(
    db: &PgPool,
    repository_id: Uuid,
    meta: &ProxyArtifactMeta,
) -> Result<(), ProxyIndexingError> {
    let version = meta
        .version
        .clone()
        .ok_or_else(|| ProxyIndexingError::MissingVersion {
            package: meta.package_name.clone(),
        })?;
    if meta.package_key.trim().is_empty() {
        return Err(ProxyIndexingError::MissingPackageKey);
    }
    if meta.cache_path.trim().is_empty() {
        return Err(ProxyIndexingError::MissingCachePath);
    }

    if let Some(references) = &meta.docker_references {
        nr_core::database::entities::docker_object::DBDockerObject::upsert(
            db,
            repository_id,
            &meta.cache_path,
            meta.size.unwrap_or_default(),
            references,
        )
        .await?;
    }
    let project = ensure_project(db, repository_id, meta).await?;

    let version_path = normalize_version_path(&meta.cache_path, &meta.package_key, &version);
    if update_cached_version(db, project.id, &version, &version_path, meta).await? {
        return Ok(());
    }
    let mut version_data = VersionData::default();
    version_data.set_proxy_artifact(meta)?;
    delete_conflicting_versions(db, repository_id, project.id, &version, &version_path).await?;

    let new_version = NewVersion {
        project_id: project.id,
        repository_id,
        version: version.clone(),
        release_type: ReleaseType::release_type_from_version(&version),
        version_path,
        publisher: None,
        version_page: None,
        extra: version_data,
    };
    match new_version.insert(db).await {
        Ok(_) => Ok(()),
        Err(error) if is_unique_violation(&error) => {
            // A concurrent request recorded the same cache path between the
            // delete and the insert; its row describes the same artifact.
            debug!(
                %repository_id,
                package = %meta.package_key,
                %version,
                "Proxy artifact was already recorded by a concurrent request"
            );
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

#[async_trait]
impl ProxyIndexing for DatabaseProxyIndexer {
    #[instrument(skip(self), fields(repository_id = %self.repository_id))]
    async fn record_cached_artifact(
        &self,
        meta: ProxyArtifactMeta,
    ) -> Result<(), ProxyIndexingError> {
        record_cached_artifact_in(&self.site.database, self.repository_id, &meta).await
    }

    #[instrument(skip(self), fields(repository_id = %self.repository_id))]
    async fn evict_cached_artifact(&self, key: ProxyArtifactKey) -> Result<(), ProxyIndexingError> {
        if key.package_key.trim().is_empty() {
            return Err(ProxyIndexingError::MissingPackageKey);
        }
        let project = match DBProject::find_by_project_key(
            &key.package_key,
            self.repository_id,
            &self.site.database,
        )
        .await?
        {
            Some(project) => project,
            None => return Ok(()),
        };

        if let Some(version) = key.version.as_ref() {
            sqlx::query(
                r#"
                DELETE FROM project_versions
                WHERE repository_id = $1
                  AND project_id = $2
                  AND version = $3
                "#,
            )
            .bind(self.repository_id)
            .bind(project.id)
            .bind(version)
            .execute(&self.site.database)
            .await?;
        } else if let Some(path) = key.cache_path.as_ref() {
            let removed =
                delete_version_by_path(&self.site.database, self.repository_id, path).await?;
            if removed == 0 {
                warn!(
                    repository_id = %self.repository_id,
                    package = %key.package_key,
                    path,
                    "Proxy eviction had no matching catalog rows"
                );
            }
        }
        Ok(())
    }
}

impl crate::utils::IntoErrorResponse for ProxyIndexingError {
    fn into_response_boxed(self: Box<Self>) -> axum::response::Response {
        ResponseBuilder::internal_server_error().body(format!("Proxy indexing error: {}", self))
    }
}
