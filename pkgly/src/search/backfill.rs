//! Explicit storage scan for hosted archives whose catalog metadata is incomplete.
use anyhow::{Context, Result, bail, ensure};
use futures::TryStreamExt;
use nr_core::storage::StoragePath;
use nr_storage::{FileType, Storage, StorageFile};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    app::Pkgly,
    repository::{
        DynRepository, Repository,
        hosted::HostedFile,
        npm::NPMRegistry,
        nuget::{NugetRepository, flatcontainer_package_path},
        python::{PythonRepository, hosted::should_ignore},
    },
};

#[derive(sqlx::FromRow)]
struct Version {
    id: Uuid,
    path: String,
    key: String,
    name: String,
    version: String,
    metadata: Value,
}

pub(crate) async fn run(site: &Pkgly, repository: Uuid) -> Result<()> {
    let repo = site
        .get_repository(repository)
        .context("Repository is not loaded")?;
    ensure!(
        matches!(
            repo,
            DynRepository::NPM(NPMRegistry::Hosted(_))
                | DynRepository::Python(PythonRepository::Hosted(_))
                | DynRepository::Nuget(NugetRepository::Hosted(_))
        ),
        "Expected a hosted npm, Python or NuGet repository"
    );
    let mut versions = sqlx::query_as::<_, Version>(
        "SELECT v.id, v.path, p.key, p.name, v.version, COALESCE(v.extra->'extra','null'::jsonb) AS metadata
         FROM project_versions v JOIN projects p ON p.id=v.project_id
         WHERE v.repository_id=$1 ORDER BY v.id",
    )
    .bind(repository)
    .fetch(&site.database);
    let mut failures = 0;
    let mut processed = 0;
    while let Some(version) = versions.try_next().await? {
        match scan(&site.database, &repo, &version).await {
            Ok(count) => processed += count,
            Err(error) => {
                failures += 1;
                eprintln!("{} ({}): {error:#}", version.path, version.id);
            }
        }
    }
    println!("Processed {processed} archive(s) for {repository}.");
    ensure!(
        failures == 0,
        "{failures} version(s) failed. Correct the errors and rerun."
    );
    Ok(())
}

async fn scan(pool: &PgPool, repo: &DynRepository, version: &Version) -> Result<usize> {
    let dir = StoragePath::from(version.path.as_str());
    let mut files = Vec::new();
    match repo {
        DynRepository::NPM(_) => {
            let name = version.key.rsplit('/').next().context("Missing npm name")?;
            files.push((dir.push(&format!("{name}-{}.tgz", version.version)), true));
        }
        DynRepository::Nuget(_) => files.push((
            flatcontainer_package_path(&version.key, &version.version),
            true,
        )),
        DynRepository::Python(_) => {
            let primary = version.metadata["filename"]
                .as_str()
                .context("Missing Python filename")?;
            // Legacy uploads used the original spelling on disk and a normalized project key in SQL.
            let path = StoragePath::from(format!("{}/{}/", version.name, version.version));
            let storage = repo.get_storage();
            let Some(entries) = storage.stream_directory(repo.id(), &path).await? else {
                bail!("Missing Python directory {path}");
            };
            for entry in nr_storage::collect_directory_stream(entries).await? {
                if matches!(entry.file_type(), FileType::File(_)) && !should_ignore(entry.name()) {
                    files.push((path.clone().push(entry.name()), entry.name() == primary));
                }
            }
            ensure!(
                files.iter().any(|(_, primary)| *primary),
                "Missing Python archive {primary}"
            );
        }
        _ => bail!("Unsupported repository"),
    }
    let mut count = 0;
    for (file, primary) in files {
        count += usize::from(process(pool, repo, version, file, primary).await?);
    }
    Ok(count)
}

async fn process(
    pool: &PgPool,
    repo: &DynRepository,
    version: &Version,
    file: StoragePath,
    primary: bool,
) -> Result<bool> {
    file.validate()?;
    let filename = file.to_string();
    let path = if primary {
        version.path.clone()
    } else {
        format!(
            "{}/{}",
            version.path,
            filename.rsplit('/').next().context("Missing filename")?
        )
    };
    let metadata = primary.then_some(&version.metadata);
    if metadata.is_none_or(|m| {
        !m["size"].is_null() && m["sha256"].as_str().is_some_and(|s| !s.trim().is_empty())
    }) {
        let complete: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM package_files WHERE project_version_id=$1
             AND path_ci=lower($2) AND COALESCE(content_digest,'')<>'' AND size_bytes>0)",
        )
        .bind(version.id)
        .bind(&path)
        .fetch_one(pool)
        .await?;
        if complete {
            return Ok(false);
        }
    }
    let (reader, _) = repo
        .get_storage()
        .open_file(repo.id(), &file)
        .await?
        .and_then(StorageFile::file)
        .with_context(|| format!("Missing archive {file}"))?;
    let archive = HostedFile::read(reader).await?;
    let name = if matches!(repo, DynRepository::Python(_)) {
        filename.rsplit('/').next().context("Missing filename")?
    } else {
        &version.version
    };
    save_missing(pool, version.id, &path, name, metadata, &archive).await?;
    Ok(true)
}

async fn save_missing(
    pool: &PgPool,
    id: Uuid,
    path: &str,
    name: &str,
    original: Option<&Value>,
    archive: &HostedFile,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    if let Some(original) = original {
        ensure!(
            original.is_object() || original.is_null(),
            "Invalid version metadata"
        );
        let mut metadata = original.clone();
        archive.fill_missing(&mut metadata);
        if metadata != *original {
            let result = sqlx::query(
                "UPDATE project_versions SET extra=jsonb_set(extra,'{extra}',$2)
                 WHERE id=$1 AND COALESCE(extra->'extra','null'::jsonb)=$3",
            )
            .bind(id)
            .bind(metadata)
            .bind(original)
            .execute(&mut *tx)
            .await?;
            ensure!(
                result.rows_affected() == 1,
                "Version changed during scan, retry"
            );
        }
    }
    sqlx::query(
        "INSERT INTO package_files AS f
         (repository_id, project_id, project_version_id, package, name, path, size_bytes, content_digest, modified_at)
         SELECT v.repository_id, p.id, v.id, p.key, $2, $3, $4, $5, v.updated_at
         FROM project_versions v JOIN projects p ON p.id=v.project_id WHERE v.id=$1
         ON CONFLICT (repository_id,path_ci) DO UPDATE SET
            size_bytes=CASE WHEN f.size_bytes=0 THEN excluded.size_bytes ELSE f.size_bytes END,
            content_digest=COALESCE(NULLIF(f.content_digest,''),excluded.content_digest),
            updated_at=NOW()
         WHERE f.project_version_id=$1 AND ((f.size_bytes=0 AND excluded.size_bytes>0) OR COALESCE(f.content_digest,'')='')"
    ).bind(id).bind(name).bind(path).bind(i64::try_from(archive.size)?)
        .bind(format!("sha256:{}",archive.sha256)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
