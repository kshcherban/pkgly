// ABOUTME: Manages multi-platform Terraform provider catalog records in PostgreSQL and storage.
// ABOUTME: Preserves sibling platform package_files rows during incremental proxy caching and reindexing.

use chrono::{DateTime, FixedOffset, Utc};
use nr_core::{
    database::entities::{
        package_file::{DBPackageFile, PackageFileUpsertInput},
        project::{
            DBProject, ProjectDBType,
            versions::{DBProjectVersion, NewVersion},
        },
    },
    repository::project::{ReleaseType, VersionData},
    storage::StoragePath,
};
use nr_storage::{DynStorage, FileContent, Storage, StorageFile};
use semver::Version;
use sqlx::PgPool;
use tracing::warn;
use uuid::Uuid;

use super::{
    TerraformRepositoryError,
    paths::{
        parse_provider_release_from_storage_path, provider_archive_storage_path,
        provider_metadata_storage_path, provider_release_dir, provider_shasums_path,
        provider_signature_path, provider_signing_key_path,
    },
    types::{
        ProviderAddress, ProviderPlatformMetadata, ProviderReleaseMetadata, build_platform,
        normalize_sha256_hex, parse_provider_version,
    },
};

/// Merges a newly cached platform into an existing release, rejecting changed checksums.
pub fn merge_platform_metadata(
    release: &mut ProviderReleaseMetadata,
    platform: ProviderPlatformMetadata,
) -> Result<(), TerraformRepositoryError> {
    let key = build_platform(&platform.os, &platform.arch);
    if let Some(existing) = release.platforms.get(&key) {
        let existing_sum = normalize_sha256_hex(&existing.shasum);
        let new_sum = normalize_sha256_hex(&platform.shasum);
        if existing_sum != new_sum {
            return Err(TerraformRepositoryError::IntegrityFailed(format!(
                "checksum changed for cached provider {} {} {key}",
                release.address.project_key(),
                release.version
            )));
        }
    }
    release.platforms.insert(key, platform);
    Ok(())
}

/// Removes a platform from release metadata and returns the remaining platform count.
pub fn remove_platform_metadata(
    release: &mut ProviderReleaseMetadata,
    platform_key: &str,
) -> usize {
    release.platforms.remove(platform_key);
    release.platforms.len()
}

/// Parses `ProviderReleaseMetadata` stored inside `VersionData::extra`.
pub fn parse_release_metadata_from_version_data(
    data: &VersionData,
) -> Option<ProviderReleaseMetadata> {
    let extra = data.extra.as_ref()?;
    serde_json::from_value(extra.clone()).ok()
}

/// Builds a `package_files` upsert input for a single provider platform archive.
pub fn build_package_file_input(
    repository_id: Uuid,
    project_id: Uuid,
    project_version_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
    platform: &ProviderPlatformMetadata,
    modified_at: DateTime<FixedOffset>,
) -> PackageFileUpsertInput {
    let path = provider_archive_storage_path(address, version, &platform.os, &platform.arch);
    let content_digest = normalize_sha256_hex(&platform.shasum).map(|hex| format!("sha256:{hex}"));
    PackageFileUpsertInput {
        repository_id,
        project_id: Some(project_id),
        project_version_id: Some(project_version_id),
        package: address.project_key(),
        name: platform.filename.clone(),
        path,
        size_bytes: platform.size as i64,
        referenced_size_bytes: None,
        content_digest,
        upstream_digest: None,
        modified_at,
    }
}

/// Saves `release.json` to storage for durability across restarts and reindexing.
pub async fn save_release_metadata_to_storage(
    storage: &DynStorage,
    repository_id: Uuid,
    release: &ProviderReleaseMetadata,
) -> Result<(), TerraformRepositoryError> {
    let version = parse_provider_version(&release.version)?;
    let path = StoragePath::from(provider_metadata_storage_path(&release.address, &version));
    let json = serde_json::to_vec_pretty(release)?;
    storage
        .save_file(repository_id, FileContent::Content(json), &path)
        .await?;
    Ok(())
}

/// Loads `release.json` from storage if it exists.
pub async fn load_release_metadata_from_storage(
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
) -> Result<Option<ProviderReleaseMetadata>, TerraformRepositoryError> {
    let path = StoragePath::from(provider_metadata_storage_path(address, version));
    let Some(StorageFile::File { meta, content }) = storage.open_file(repository_id, &path).await?
    else {
        return Ok(None);
    };
    let size_hint = usize::try_from(meta.file_type.file_size).unwrap_or(0);
    let bytes = content
        .read_to_vec(size_hint)
        .await
        .map_err(|err| TerraformRepositoryError::InvalidRequest(err.to_string()))?;
    let parsed: ProviderReleaseMetadata = serde_json::from_slice(&bytes)?;
    Ok(Some(parsed))
}

/// Serializes catalog changes even before the provider's first project row exists.
pub(super) async fn lock_provider(
    pool: &PgPool,
    repo: Uuid,
    address: &ProviderAddress,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{repo}/{}", address.project_key()))
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn ensure_provider_project(
    database: &mut sqlx::PgConnection,
    repository_id: Uuid,
    address: &ProviderAddress,
) -> Result<DBProject, sqlx::Error> {
    let key = address.project_key();
    if let Some(project) =
        sqlx::query_as("SELECT * FROM projects WHERE repository_id=$1 AND key=$2")
            .bind(repository_id)
            .bind(&key)
            .fetch_optional(&mut *database)
            .await?
    {
        return Ok(project);
    }
    sqlx::query_as(
        "INSERT INTO projects(repository_id,key,name,path) VALUES ($1,$2,$2,$3) RETURNING *",
    )
    .bind(repository_id)
    .bind(&key)
    .bind(format!("providers/{key}/"))
    .fetch_one(database)
    .await
}

/// Lists all persisted versions for a provider address.
pub async fn list_provider_versions(
    database: &PgPool,
    repository_id: Uuid,
    address: &ProviderAddress,
) -> Result<Vec<DBProjectVersion>, sqlx::Error> {
    let key = address.project_key();
    let Some(project) = DBProject::find_by_project_key(&key, repository_id, database).await? else {
        return Ok(Vec::new());
    };
    DBProjectVersion::get_all_versions(project.id, database).await
}

/// Loads release metadata from PostgreSQL with fallback to `release.json` in storage.
pub async fn load_release_metadata(
    database: &PgPool,
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
) -> Result<Option<ProviderReleaseMetadata>, TerraformRepositoryError> {
    let Some(project) =
        DBProject::find_by_project_key(&address.project_key(), repository_id, database).await?
    else {
        return Ok(None);
    };
    let Some(row) =
        DBProjectVersion::find_by_version_and_project(&version.to_string(), project.id, database)
            .await?
    else {
        return Ok(None);
    };
    // Only committed versions may expose their storage fallback.
    if let Some(meta) = parse_release_metadata_from_version_data(&row.extra.0) {
        return Ok(Some(meta));
    }
    load_release_metadata_from_storage(storage, repository_id, address, version).await
}

/// Records a complete hosted provider release and creates `package_files` rows for every platform.
pub async fn record_hosted_release(
    database: &mut sqlx::PgConnection,
    storage: &DynStorage,
    repository_id: Uuid,
    release: &ProviderReleaseMetadata,
    publisher_id: Option<i32>,
) -> Result<DBProjectVersion, TerraformRepositoryError> {
    let version = parse_provider_version(&release.version)?;
    let project = ensure_provider_project(database, repository_id, &release.address).await?;
    let extra = VersionData {
        extra: Some(serde_json::to_value(release)?),
        ..Default::default()
    };
    let version_path = provider_release_dir(&release.address, &version);

    let inserted = NewVersion {
        project_id: project.id,
        repository_id,
        version: version.to_string(),
        release_type: ReleaseType::release_type_from_version(&release.version),
        version_path,
        publisher: publisher_id,
        version_page: None,
        extra,
    }
    .insert_version_row(&mut *database)
    .await?;

    save_release_metadata_to_storage(storage, repository_id, release).await?;

    let modified_at = Utc::now().fixed_offset();
    for platform in release.platforms.values() {
        let input = build_package_file_input(
            repository_id,
            project.id,
            inserted.id,
            &release.address,
            &version,
            platform,
            modified_at,
        );
        DBPackageFile::upsert_file_row(&mut *database, input).await?;
    }

    Ok(inserted)
}

/// Incrementally records a cached proxy platform without removing sibling platform rows.
pub async fn record_proxy_platform(
    database: &PgPool,
    storage: &DynStorage,
    repository_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
    protocols: &[String],
    signing_keys: &[super::types::GpgPublicKey],
    platform: ProviderPlatformMetadata,
) -> Result<(), TerraformRepositoryError> {
    let mut tx = lock_provider(database, repository_id, address).await?;
    let project = ensure_provider_project(&mut tx, repository_id, address).await?;
    let version_str = version.to_string();
    let existing_row = sqlx::query_as::<_, DBProjectVersion>(
        "SELECT * FROM project_versions WHERE project_id=$1 AND version=$2 FOR UPDATE",
    )
    .bind(project.id)
    .bind(&version_str)
    .fetch_optional(&mut *tx)
    .await?;

    let mut release = existing_row
        .as_ref()
        .and_then(|row| parse_release_metadata_from_version_data(&row.extra.0))
        .unwrap_or_else(|| ProviderReleaseMetadata {
            address: address.clone(),
            version: version_str.clone(),
            protocols: protocols.to_vec(),
            platforms: Default::default(),
            signing_keys: signing_keys.to_vec(),
        });

    if release.protocols.is_empty() && !protocols.is_empty() {
        release.protocols = protocols.to_vec();
    }
    if release.signing_keys.is_empty() && !signing_keys.is_empty() {
        release.signing_keys = signing_keys.to_vec();
    }
    merge_platform_metadata(&mut release, platform.clone())?;

    let extra = VersionData {
        extra: Some(serde_json::to_value(&release)?),
        ..Default::default()
    };

    let version_id = match existing_row {
        Some(row) => {
            sqlx::query("UPDATE project_versions SET extra = $2, updated_at = NOW() WHERE id = $1")
                .bind(row.id)
                .bind(sqlx::types::Json(extra))
                .execute(&mut *tx)
                .await?;
            row.id
        }
        None => {
            let inserted = NewVersion {
                project_id: project.id,
                repository_id,
                version: version_str,
                release_type: ReleaseType::release_type_from_version(&release.version),
                version_path: provider_release_dir(address, version),
                publisher: None,
                version_page: None,
                extra,
            }
            .insert_version_row(&mut *tx)
            .await?;
            inserted.id
        }
    };

    let input = build_package_file_input(
        repository_id,
        project.id,
        version_id,
        address,
        version,
        &platform,
        Utc::now().fixed_offset(),
    );
    DBPackageFile::upsert_file_row(&mut *tx, input).await?;
    save_release_metadata_to_storage(storage, repository_id, &release).await?;
    tx.commit().await?;
    Ok(())
}

/// Rebuilds all `package_files` rows for a single Terraform `project_versions` record.
pub async fn reindex_terraform_version(
    database: &PgPool,
    storage: &DynStorage,
    version_row: &DBProjectVersion,
) -> Result<usize, TerraformRepositoryError> {
    let release = match parse_release_metadata_from_version_data(&version_row.extra.0) {
        Some(meta) => meta,
        None => {
            let Some((address, version)) =
                parse_provider_release_from_storage_path(&version_row.path)
            else {
                warn!(
                    repository = %version_row.repository_id,
                    version_id = %version_row.id,
                    path = %version_row.path,
                    "Skipping Terraform version row with unparseable path"
                );
                return Ok(0);
            };
            match load_release_metadata_from_storage(
                storage,
                version_row.repository_id,
                &address,
                &version,
            )
            .await?
            {
                Some(meta) => meta,
                None => return Ok(0),
            }
        }
    };

    let version = parse_provider_version(&release.version)?;
    let mut count = 0usize;
    for platform in release.platforms.values() {
        let input = build_package_file_input(
            version_row.repository_id,
            version_row.project_id,
            version_row.id,
            &release.address,
            &version,
            platform,
            version_row.updated_at,
        );
        DBPackageFile::upsert_file_row(database, input).await?;
        count += 1;
    }
    Ok(count)
}

/// Result of deleting a Terraform release or platform artifact.
#[derive(Debug, Default)]
pub struct TerraformDeletionResult {
    pub removed_count: usize,
    pub removed_paths: Vec<String>,
    pub missing: Vec<String>,
}

/// Deletes an entire hosted Terraform release (all platforms, checksums, signature, key, catalog).
pub async fn delete_hosted_release(
    database: &PgPool,
    storage: &DynStorage,
    repository_id: Uuid,
    raw_path: &str,
) -> Result<TerraformDeletionResult, TerraformRepositoryError> {
    let Some((address, version)) = parse_provider_release_from_storage_path(raw_path) else {
        return Ok(TerraformDeletionResult {
            missing: vec![raw_path.to_string()],
            ..Default::default()
        });
    };

    let release =
        load_release_metadata(database, storage, repository_id, &address, &version).await?;
    let mut paths_to_delete = Vec::new();
    if let Some(meta) = &release {
        for platform in meta.platforms.values() {
            paths_to_delete.push(provider_archive_storage_path(
                &address,
                &version,
                &platform.os,
                &platform.arch,
            ));
        }
    }
    for fixed in [
        provider_shasums_path(&address, &version),
        provider_signature_path(&address, &version),
        provider_signing_key_path(&address, &version),
        provider_metadata_storage_path(&address, &version),
    ] {
        paths_to_delete.push(fixed);
    }

    let mut removed_paths = Vec::new();
    for path in &paths_to_delete {
        let storage_path = StoragePath::from(path.as_str());
        if storage
            .delete_file(repository_id, &storage_path)
            .await
            .unwrap_or(false)
        {
            removed_paths.push(path.clone());
        }
    }

    // Attempt to remove release directory if empty.
    let release_dir = StoragePath::from(provider_release_dir(&address, &version));
    let _ = storage.delete_file(repository_id, &release_dir).await;

    let deleted_catalog =
        remove_version_and_empty_project(database, repository_id, &address, &version).await?;
    let removed_count = if removed_paths.is_empty() && !deleted_catalog {
        0
    } else {
        1
    };

    Ok(TerraformDeletionResult {
        removed_count,
        removed_paths,
        missing: if removed_count == 0 {
            vec![raw_path.to_string()]
        } else {
            Vec::new()
        },
    })
}

/// Evicts a single cached proxy platform ZIP and removes the release if no platforms remain.
pub async fn evict_proxy_platform(
    database: &PgPool,
    storage: &DynStorage,
    repository_id: Uuid,
    raw_path: &str,
) -> Result<TerraformDeletionResult, TerraformRepositoryError> {
    let Some((address, version)) = parse_provider_release_from_storage_path(raw_path) else {
        return Ok(TerraformDeletionResult {
            missing: vec![raw_path.to_string()],
            ..Default::default()
        });
    };

    let Some(mut release) =
        load_release_metadata(database, storage, repository_id, &address, &version).await?
    else {
        return Ok(TerraformDeletionResult {
            missing: vec![raw_path.to_string()],
            ..Default::default()
        });
    };

    let target_key = release.platforms.iter().find_map(|(key, meta)| {
        let candidate = provider_archive_storage_path(&address, &version, &meta.os, &meta.arch);
        if candidate.eq_ignore_ascii_case(raw_path.trim_matches('/')) {
            Some((key.clone(), candidate))
        } else {
            None
        }
    });

    let Some((platform_key, archive_path)) = target_key else {
        return delete_hosted_release(database, storage, repository_id, raw_path).await;
    };

    let _ = storage
        .delete_file(repository_id, &StoragePath::from(archive_path.as_str()))
        .await?;
    DBPackageFile::delete_by_path(database, repository_id, &archive_path).await?;

    let remaining = remove_platform_metadata(&mut release, &platform_key);
    if remaining == 0 {
        for fixed in [
            provider_shasums_path(&address, &version),
            provider_signature_path(&address, &version),
            provider_signing_key_path(&address, &version),
            provider_metadata_storage_path(&address, &version),
        ] {
            let _ = storage
                .delete_file(repository_id, &StoragePath::from(fixed.as_str()))
                .await;
        }
        let release_dir = StoragePath::from(provider_release_dir(&address, &version));
        let _ = storage.delete_file(repository_id, &release_dir).await;
        remove_version_and_empty_project(database, repository_id, &address, &version).await?;
    } else {
        save_release_metadata_to_storage(storage, repository_id, &release).await?;
        let key = address.project_key();
        if let Some(project) = DBProject::find_by_project_key(&key, repository_id, database).await?
            && let Some(row) = DBProjectVersion::find_by_version_and_project(
                &version.to_string(),
                project.id,
                database,
            )
            .await?
        {
            let extra = VersionData {
                extra: Some(serde_json::to_value(&release)?),
                ..Default::default()
            };
            sqlx::query("UPDATE project_versions SET extra = $2, updated_at = NOW() WHERE id = $1")
                .bind(row.id)
                .bind(sqlx::types::Json(extra))
                .execute(database)
                .await?;
        }
    }

    Ok(TerraformDeletionResult {
        removed_count: 1,
        removed_paths: vec![archive_path],
        missing: Vec::new(),
    })
}

async fn remove_version_and_empty_project(
    database: &PgPool,
    repository_id: Uuid,
    address: &ProviderAddress,
    version: &Version,
) -> Result<bool, sqlx::Error> {
    let key = address.project_key();
    let Some(project) = DBProject::find_by_project_key(&key, repository_id, database).await? else {
        return Ok(false);
    };
    let version_str = version.to_string();
    let release_prefix = format!(
        "{}/%",
        provider_release_dir(address, version).to_lowercase()
    );
    sqlx::query("DELETE FROM package_files WHERE repository_id = $1 AND LOWER(path) LIKE $2")
        .bind(repository_id)
        .bind(release_prefix)
        .execute(database)
        .await?;

    let deleted =
        sqlx::query("DELETE FROM project_versions WHERE project_id = $1 AND version = $2")
            .bind(project.id)
            .bind(version_str)
            .execute(database)
            .await?
            .rows_affected()
            > 0;

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_versions WHERE project_id = $1")
            .bind(project.id)
            .fetch_one(database)
            .await?;
    if remaining == 0 {
        sqlx::query("DELETE FROM projects WHERE id = $1")
            .bind(project.id)
            .execute(database)
            .await?;
    }

    Ok(deleted)
}
