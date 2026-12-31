// ABOUTME: Persists and queries Ansible role and collection catalog records.
// ABOUTME: Keeps role and collection project keys, paths, and package_files rows separate.

use nr_core::{
    database::entities::{
        package_file::{DBPackageFile, PackageFileUpsertInput},
        project::{
            DBProject,
            versions::{DBProjectVersion, NewVersion},
        },
    },
    repository::project::{ReleaseType, VersionData},
};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

use super::types::{AnsibleArtifactMetadata, AnsibleKind, CollectionCoordinate, RoleCoordinate};

#[derive(Debug, thiserror::Error)]
pub enum AnsibleCatalogError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
    #[error("artifact version already exists")]
    Conflict,
}

#[derive(Debug, Clone)]
pub struct LoadedVersion {
    pub project: DBProject,
    pub version: DBProjectVersion,
    pub metadata: AnsibleArtifactMetadata,
}

#[derive(Debug)]
pub enum RecordOutcome {
    Created(DBProjectVersion),
    Updated(DBProjectVersion),
}

#[derive(Debug)]
pub struct RecordedArtifact {
    pub outcome: RecordOutcome,
    pub previous_path: Option<String>,
}

pub fn parse_version_metadata(version: &DBProjectVersion) -> Option<AnsibleArtifactMetadata> {
    version
        .extra
        .extra
        .as_ref()
        .and_then(|value| serde_json::from_value::<AnsibleArtifactMetadata>(value.clone()).ok())
}

fn project_descriptor(metadata: &AnsibleArtifactMetadata) -> (String, String, String) {
    let namespace = metadata.namespace();
    let name = metadata.name();
    match metadata.kind() {
        AnsibleKind::Collection => {
            let coord = CollectionCoordinate {
                namespace: namespace.to_string(),
                name: name.to_string(),
            };
            (
                coord.project_key(),
                coord.project_path(),
                format!("{namespace}.{name}"),
            )
        }
        AnsibleKind::Role => {
            let coord = RoleCoordinate {
                namespace: namespace.to_string(),
                name: name.to_string(),
            };
            (
                coord.project_key(),
                coord.project_path(),
                format!("{namespace}.{name}"),
            )
        }
    }
}

fn build_package_input(
    repository_id: Uuid,
    project_id: Uuid,
    version_id: Uuid,
    metadata: &AnsibleArtifactMetadata,
    version_path: &str,
    modified_at: chrono::DateTime<chrono::FixedOffset>,
) -> PackageFileUpsertInput {
    PackageFileUpsertInput {
        repository_id,
        project_id: Some(project_id),
        project_version_id: Some(version_id),
        package: metadata.project_key(),
        name: metadata.filename().to_string(),
        path: version_path.to_string(),
        size_bytes: i64::try_from(metadata.size()).unwrap_or(i64::MAX),
        referenced_size_bytes: None,
        content_digest: Some(format!("sha256:{}", metadata.sha256())),
        upstream_digest: None,
        modified_at,
    }
}

async fn lock_project(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{repository_id}:{key}"))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Starts a transaction holding the advisory lock for one artifact project.
pub async fn begin_project_transaction(
    database: &PgPool,
    repository_id: Uuid,
    key: &str,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = database.begin().await?;
    lock_project(&mut tx, repository_id, key).await?;
    Ok(tx)
}

/// Takes the shared advisory lock matching hosted/proxy artifact writers.
pub async fn lock_project_shared(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(format!("{repository_id}:{key}"))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Checks whether a version already exists while holding the project lock.
pub async fn artifact_exists_in(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    key: &str,
    version: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects p JOIN project_versions v ON v.project_id=p.id \
         WHERE p.repository_id=$1 AND LOWER(p.key)=LOWER($2) AND v.version=$3)",
    )
    .bind(repository_id)
    .bind(key)
    .bind(version)
    .fetch_one(&mut *tx)
    .await
}

/// Inserts or updates a hosted/proxied role or collection version inside an existing locked transaction.
pub async fn record_artifact_in(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    metadata: &AnsibleArtifactMetadata,
    version_path: &str,
    publisher: Option<i32>,
    overwrite: bool,
    description: Option<&str>,
) -> Result<RecordOutcome, AnsibleCatalogError> {
    record_artifact_in_detailed(
        tx,
        repository_id,
        metadata,
        version_path,
        publisher,
        overwrite,
        description,
    )
    .await
    .map(|recorded| recorded.outcome)
}

/// Inserts or updates an artifact and reports the previous path when it changed.
pub async fn record_artifact_in_detailed(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    metadata: &AnsibleArtifactMetadata,
    version_path: &str,
    publisher: Option<i32>,
    overwrite: bool,
    description: Option<&str>,
) -> Result<RecordedArtifact, AnsibleCatalogError> {
    let (key, project_path, project_name) = project_descriptor(metadata);

    let existing_project: Option<DBProject> = sqlx::query_as(
        "SELECT * FROM projects WHERE repository_id=$1 AND LOWER(key)=LOWER($2) FOR UPDATE",
    )
    .bind(repository_id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await?;
    let project = match existing_project {
        Some(project) => {
            if description.is_some() {
                sqlx::query(
                    "UPDATE projects SET description=COALESCE($2, description), updated_at=NOW() WHERE id=$1",
                )
                .bind(project.id)
                .bind(description)
                .execute(&mut *tx)
                .await?;
            }
            project
        }
        None => {
            sqlx::query_as(
                "INSERT INTO projects (repository_id, scope, key, name, description, path) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING *",
            )
            .bind(repository_id)
            .bind(metadata.kind().as_str())
            .bind(&key)
            .bind(&project_name)
            .bind(description)
            .bind(&project_path)
            .fetch_one(&mut *tx)
            .await?
        }
    };

    let existing_version: Option<DBProjectVersion> = sqlx::query_as(
        "SELECT * FROM project_versions WHERE project_id=$1 AND version=$2 FOR UPDATE",
    )
    .bind(project.id)
    .bind(metadata.version())
    .fetch_optional(&mut *tx)
    .await?;

    let extra = VersionData {
        extra: Some(serde_json::to_value(metadata)?),
        ..Default::default()
    };

    let previous_path = existing_version
        .as_ref()
        .map(|row| row.path.clone())
        .filter(|path| path != version_path);
    let (outcome_version, outcome) = match existing_version {
        Some(row) => {
            if !overwrite {
                return Err(AnsibleCatalogError::Conflict);
            }
            let updated: DBProjectVersion = sqlx::query_as(
                "UPDATE project_versions SET path=$2, extra=$3, publisher=$4, updated_at=NOW() \
                 WHERE id=$1 RETURNING *",
            )
            .bind(row.id)
            .bind(version_path)
            .bind(Json(extra))
            .bind(publisher)
            .fetch_one(&mut *tx)
            .await?;
            (updated.clone(), RecordOutcome::Updated(updated))
        }
        None => {
            let inserted = NewVersion {
                project_id: project.id,
                repository_id,
                version: metadata.version().to_string(),
                release_type: ReleaseType::release_type_from_version(metadata.version()),
                version_path: version_path.to_string(),
                publisher,
                version_page: None,
                extra,
            }
            .insert_version_row(&mut *tx)
            .await?;
            (inserted.clone(), RecordOutcome::Created(inserted))
        }
    };

    let modified_at = outcome_version.updated_at;
    let input = build_package_input(
        repository_id,
        project.id,
        outcome_version.id,
        metadata,
        version_path,
        modified_at,
    );
    DBPackageFile::upsert_file_row(&mut *tx, input).await?;
    if previous_path.is_some() {
        sqlx::query(
            "DELETE FROM package_files \
             WHERE project_version_id=$1 \
             AND LOWER(RTRIM(path, '/')) <> LOWER(RTRIM($2, '/'))",
        )
        .bind(outcome_version.id)
        .bind(version_path)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE projects SET updated_at=NOW() WHERE id=$1")
        .bind(project.id)
        .execute(&mut *tx)
        .await?;
    Ok(RecordedArtifact {
        outcome,
        previous_path,
    })
}

/// Inserts or updates a hosted/proxied role or collection version atomically.
pub async fn record_artifact(
    database: &PgPool,
    repository_id: Uuid,
    metadata: &AnsibleArtifactMetadata,
    version_path: &str,
    publisher: Option<i32>,
    overwrite: bool,
    description: Option<&str>,
) -> Result<RecordOutcome, AnsibleCatalogError> {
    record_artifact_detailed(
        database,
        repository_id,
        metadata,
        version_path,
        publisher,
        overwrite,
        description,
    )
    .await
    .map(|recorded| recorded.outcome)
}

/// Atomically records an artifact and reports a previous path that needs cleanup.
pub async fn record_artifact_detailed(
    database: &PgPool,
    repository_id: Uuid,
    metadata: &AnsibleArtifactMetadata,
    version_path: &str,
    publisher: Option<i32>,
    overwrite: bool,
    description: Option<&str>,
) -> Result<RecordedArtifact, AnsibleCatalogError> {
    let key = metadata.project_key();
    let mut tx = begin_project_transaction(database, repository_id, &key).await?;
    let recorded = record_artifact_in_detailed(
        &mut tx,
        repository_id,
        metadata,
        version_path,
        publisher,
        overwrite,
        description,
    )
    .await?;
    tx.commit().await?;
    Ok(recorded)
}

/// Rebuilds the package_files row for an Ansible version using stored metadata.
pub async fn reindex_ansible_version(
    database: &PgPool,
    repository_id: Uuid,
    version: &DBProjectVersion,
) -> Result<usize, AnsibleCatalogError> {
    let Some(metadata) = parse_version_metadata(version) else {
        return Ok(0);
    };
    let Some(project) =
        sqlx::query_as::<_, DBProject>("SELECT * FROM projects WHERE id=$1 AND repository_id=$2")
            .bind(version.project_id)
            .bind(repository_id)
            .fetch_optional(database)
            .await?
    else {
        return Ok(0);
    };
    let input = build_package_input(
        repository_id,
        project.id,
        version.id,
        &metadata,
        &version.path,
        version.updated_at,
    );
    DBPackageFile::upsert_file_row(database, input).await?;
    sqlx::query(
        "DELETE FROM package_files \
         WHERE repository_id=$1 AND project_version_id=$2 \
         AND LOWER(RTRIM(path, '/')) <> LOWER(RTRIM($3, '/'))",
    )
    .bind(repository_id)
    .bind(version.id)
    .bind(&version.path)
    .execute(database)
    .await?;
    Ok(1)
}

/// Finds a project by its collection or role key.
pub async fn find_project_by_key(
    database: &PgPool,
    repository_id: Uuid,
    key: &str,
) -> Result<Option<DBProject>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM projects WHERE repository_id=$1 AND LOWER(key)=LOWER($2)")
        .bind(repository_id)
        .bind(key)
        .fetch_optional(database)
        .await
}

/// Loads a project owned by a role or collection in the repository.
pub async fn find_artifact_version(
    database: &PgPool,
    repository_id: Uuid,
    kind: AnsibleKind,
    namespace: &str,
    name: &str,
    version: &str,
) -> Result<Option<LoadedVersion>, AnsibleCatalogError> {
    let key = match kind {
        AnsibleKind::Collection => format!("collection:{namespace}.{name}"),
        AnsibleKind::Role => format!("role:{namespace}.{name}"),
    };
    let Some(project) = find_project_by_key(database, repository_id, &key).await? else {
        return Ok(None);
    };
    let Some(version) =
        DBProjectVersion::find_by_version_and_project(version, project.id, database).await?
    else {
        return Ok(None);
    };
    let Some(metadata) = parse_version_metadata(&version) else {
        return Ok(None);
    };
    Ok(Some(LoadedVersion {
        project,
        version,
        metadata,
    }))
}

/// Loads an artifact version inside a transaction holding the project advisory lock.
pub async fn find_artifact_version_in(
    tx: &mut sqlx::PgConnection,
    repository_id: Uuid,
    kind: AnsibleKind,
    namespace: &str,
    name: &str,
    version: &str,
) -> Result<Option<LoadedVersion>, AnsibleCatalogError> {
    let key = match kind {
        AnsibleKind::Collection => format!("collection:{namespace}.{name}"),
        AnsibleKind::Role => format!("role:{namespace}.{name}"),
    };
    let project: Option<DBProject> =
        sqlx::query_as("SELECT * FROM projects WHERE repository_id=$1 AND LOWER(key)=LOWER($2)")
            .bind(repository_id)
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(project) = project else {
        return Ok(None);
    };
    let version: Option<DBProjectVersion> =
        sqlx::query_as("SELECT * FROM project_versions WHERE project_id=$1 AND version=$2")
            .bind(project.id)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(version) = version else {
        return Ok(None);
    };
    let Some(metadata) = parse_version_metadata(&version) else {
        return Ok(None);
    };
    Ok(Some(LoadedVersion {
        project,
        version,
        metadata,
    }))
}

/// Finds a collection version by its catalog row id within a repository.
pub async fn find_collection_version_by_id(
    database: &PgPool,
    repository_id: Uuid,
    version_id: Uuid,
) -> Result<Option<LoadedVersion>, AnsibleCatalogError> {
    let row: Option<DBProjectVersion> = sqlx::query_as(
        "SELECT v.* FROM project_versions v JOIN projects p ON p.id=v.project_id \
         WHERE v.repository_id=$1 AND v.id=$2 AND p.scope='collection'",
    )
    .bind(repository_id)
    .bind(version_id)
    .fetch_optional(database)
    .await?;
    let Some(version) = row else {
        return Ok(None);
    };
    let Some(project) =
        sqlx::query_as::<_, DBProject>("SELECT * FROM projects WHERE id=$1 AND repository_id=$2")
            .bind(version.project_id)
            .bind(repository_id)
            .fetch_optional(database)
            .await?
    else {
        return Ok(None);
    };
    let Some(metadata) = parse_version_metadata(&version) else {
        return Ok(None);
    };
    Ok(Some(LoadedVersion {
        project,
        version,
        metadata,
    }))
}

/// Lists every committed version for a project with parsed Ansible metadata.
pub async fn list_project_versions(
    database: &PgPool,
    project: &DBProject,
) -> Result<Vec<LoadedVersion>, sqlx::Error> {
    let rows: Vec<DBProjectVersion> = sqlx::query_as(
        "SELECT * FROM project_versions WHERE project_id=$1 ORDER BY created_at DESC, id DESC",
    )
    .bind(project.id)
    .fetch_all(database)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|version| {
            let metadata = parse_version_metadata(&version)?;
            Some(LoadedVersion {
                project: project.clone(),
                version,
                metadata,
            })
        })
        .collect())
}

/// Finds a role project by its stable local id within a repository.
pub async fn find_role_project_by_id(
    database: &PgPool,
    repository_id: Uuid,
    project_id: Uuid,
) -> Result<Option<DBProject>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM projects WHERE repository_id=$1 AND id=$2 AND scope='role'")
        .bind(repository_id)
        .bind(project_id)
        .fetch_optional(database)
        .await
}

/// Lists matching role projects in a repository together with their committed versions.
pub async fn list_role_projects_with_versions(
    database: &PgPool,
    repository_id: Uuid,
    owner_filter: Option<&str>,
    name_filter: Option<&str>,
) -> Result<Vec<(DBProject, Vec<LoadedVersion>)>, sqlx::Error> {
    let projects: Vec<DBProject> = sqlx::query_as(
        "SELECT * FROM projects \
         WHERE repository_id = $1 AND scope = 'role' \
           AND ($2::text IS NULL OR SPLIT_PART(SUBSTRING(LOWER(key COLLATE \"C\") FROM 6), '.', 1) = LOWER($2 COLLATE \"C\")) \
           AND ($3::text IS NULL OR SPLIT_PART(SUBSTRING(LOWER(key COLLATE \"C\") FROM 6), '.', 2) = LOWER($3 COLLATE \"C\")) \
         ORDER BY LOWER(key COLLATE \"C\")",
    )
    .bind(repository_id)
    .bind(owner_filter)
    .bind(name_filter)
    .fetch_all(database)
    .await?;
    if projects.is_empty() {
        return Ok(Vec::new());
    }

    let project_ids: Vec<Uuid> = projects.iter().map(|project| project.id).collect();
    let rows: Vec<DBProjectVersion> = sqlx::query_as(
        "SELECT * FROM project_versions \
         WHERE project_id = ANY($1) \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(&project_ids)
    .fetch_all(database)
    .await?;

    let mut versions_by_project: std::collections::HashMap<Uuid, Vec<DBProjectVersion>> =
        std::collections::HashMap::with_capacity(projects.len());
    for row in rows {
        versions_by_project
            .entry(row.project_id)
            .or_default()
            .push(row);
    }

    let mut entries = Vec::with_capacity(projects.len());
    for project in projects {
        let Some(project_rows) = versions_by_project.remove(&project.id) else {
            continue;
        };
        let versions: Vec<LoadedVersion> = project_rows
            .into_iter()
            .filter_map(|version| {
                let metadata = parse_version_metadata(&version)?;
                Some(LoadedVersion {
                    project: project.clone(),
                    version,
                    metadata,
                })
            })
            .collect();
        if !versions.is_empty() {
            entries.push((project, versions));
        }
    }
    Ok(entries)
}

/// Parses the role identity from a role project key.
pub fn role_identity(key: &str) -> Option<RoleCoordinate> {
    let rest = key.strip_prefix("role:")?;
    let (namespace, name) = rest.split_once('.')?;
    RoleCoordinate::new(namespace, name).ok()
}

/// Finds a role project by its raw role id route parameter.
pub async fn find_role_by_route_id(
    database: &PgPool,
    repository_id: Uuid,
    role_id: &str,
) -> Result<Option<DBProject>, sqlx::Error> {
    if let Ok(project_id) = Uuid::parse_str(role_id) {
        if let Some(project) = find_role_project_by_id(database, repository_id, project_id).await? {
            return Ok(Some(project));
        }
        return Ok(None);
    }
    let Some(coord) = role_identity(&format!("role:{role_id}")) else {
        return Ok(None);
    };
    find_project_by_key(database, repository_id, &coord.project_key()).await
}

/// Parses role coordinate from a project key requiring the role prefix.
pub fn role_coordinate_from_project(project: &DBProject) -> Option<RoleCoordinate> {
    role_identity(&project.key)
}
