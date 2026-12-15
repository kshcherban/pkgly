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
    npm_archive: Option<Value>,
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
    let aliases = if matches!(repo, DynRepository::Python(_)) {
        python_aliases(&repo).await?
    } else {
        Default::default()
    };
    let mut versions = sqlx::query_as::<_, Version>(
        "SELECT v.id, v.path, p.key, v.extra->'npm_archive' AS npm_archive, v.version, COALESCE(v.extra->'extra','null'::jsonb) AS metadata
         FROM project_versions v JOIN projects p ON p.id=v.project_id
         WHERE v.repository_id=$1 ORDER BY v.id",
    )
    .bind(repository)
    .fetch(&site.database);
    let mut failures = 0;
    let mut processed = 0;
    while let Some(version) = versions.try_next().await? {
        match scan(&site.database, &repo, &version, &aliases).await {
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

type Aliases = std::collections::HashMap<String, Vec<String>>;

// Legacy version paths were normalized even when the storage directory was not.
// List the repository root once, including spellings absent from the database.
async fn python_aliases(repo: &DynRepository) -> Result<Aliases> {
    let mut aliases = Aliases::new();
    if let Some(stream) = repo
        .get_storage()
        .stream_directory(repo.id(), &StoragePath::default())
        .await?
    {
        for entry in nr_storage::collect_directory_stream(stream).await? {
            if matches!(entry.file_type(), FileType::Directory(_)) {
                let key = crate::repository::python::utils::normalize_package_name(entry.name());
                aliases
                    .entry(key)
                    .or_default()
                    .push(entry.name().to_owned());
            }
        }
    }
    Ok(aliases)
}

async fn python_files(
    repo: &DynRepository,
    version: &Version,
    aliases: &Aliases,
) -> Result<Vec<(StoragePath, bool)>> {
    let primary = version.metadata["filename"]
        .as_str()
        .context("Missing Python filename")?;
    let mut directories =
        std::collections::BTreeSet::from([version.path.trim_end_matches('/').to_owned()]);
    for alias in aliases.get(&version.key).into_iter().flatten() {
        directories.insert(format!("{alias}/{}", version.version));
    }
    let mut files = Vec::new();
    let storage = repo.get_storage();
    for directory in directories {
        let path = StoragePath::from_untrusted(&format!("{directory}/"))?;
        let Some(entries) = storage.stream_directory(repo.id(), &path).await? else {
            continue;
        };
        for entry in nr_storage::collect_directory_stream(entries).await? {
            if matches!(entry.file_type(), FileType::File(_)) && !should_ignore(entry.name()) {
                files.push((path.clone().push(entry.name()), entry.name() == primary));
            }
        }
    }
    ensure!(
        files.iter().filter(|(_, is_primary)| *is_primary).count() == 1,
        "Missing or ambiguous Python archive {primary}"
    );
    Ok(files)
}

async fn scan(
    pool: &PgPool,
    repo: &DynRepository,
    version: &Version,
    aliases: &Aliases,
) -> Result<usize> {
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
        DynRepository::Python(_) => files = python_files(repo, version, aliases).await?,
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
    let python = matches!(repo, DynRepository::Python(_));
    let path = if python { &filename } else { &version.path };
    let npm = matches!(repo, DynRepository::NPM(_));
    let metadata = if npm {
        version.npm_archive.as_ref()
    } else {
        primary.then_some(&version.metadata)
    };
    if (!npm || metadata.is_some())
        && metadata.is_none_or(|m| {
            !m["size"].is_null() && m["sha256"].as_str().is_some_and(|s| !s.trim().is_empty())
        })
    {
        let complete: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM package_files WHERE project_version_id=$1
             AND path=$2 AND deleted_at IS NULL AND COALESCE(content_digest,'')<>'' AND size_bytes>0)
             AND NOT EXISTS(SELECT 1 FROM package_files WHERE project_version_id=$1
             AND path=$3 AND path<>$2)",
        )
        .bind(version.id)
        .bind(path)
        .bind(&version.path)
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
    save_missing(pool, version, path, name, primary, npm, &archive).await?;
    Ok(true)
}

async fn update_metadata(
    tx: &mut sqlx::PgConnection,
    version: &Version,
    path: &str,
    npm: bool,
    archive: &HostedFile,
) -> Result<()> {
    let original = &version.metadata;
    ensure!(
        original.is_object() || original.is_null(),
        "Invalid version metadata"
    );
    let mut metadata = original.clone();
    let mut directory = version.path.as_str();
    let mut measured = None;
    if npm {
        if version.npm_archive.is_some() {
            return Ok(());
        }
        let values = serde_json::json!({"size":archive.size,"sha256":archive.sha256});
        // Only the complete pair written by the previous implementation is recognizable.
        if metadata["size"] == values["size"]
            && metadata["sha256"] == values["sha256"]
            && let Some(fields) = metadata.as_object_mut()
        {
            fields.remove("size");
            fields.remove("sha256");
        }
        measured = Some(values);
    } else {
        archive.fill_missing(&mut metadata);
        if path != version.path {
            directory = path
                .rsplit_once('/')
                .context("Missing release directory")?
                .0;
        }
    }
    if measured.is_some() || metadata != *original || directory != version.path {
        let result = sqlx::query(
            "UPDATE project_versions SET path=$4,
            extra=jsonb_set(extra,'{extra}',$2) || CASE WHEN $5::jsonb IS NULL THEN '{}'::jsonb
            ELSE jsonb_build_object('npm_archive',$5::jsonb) END
            WHERE id=$1 AND COALESCE(extra->'extra','null'::jsonb)=$3
              AND ($5::jsonb IS NULL OR extra->'npm_archive' IS NULL)",
        )
        .bind(version.id)
        .bind(metadata)
        .bind(original)
        .bind(directory)
        .bind(measured)
        .execute(tx)
        .await?;
        ensure!(
            result.rows_affected() == 1,
            "Version changed during scan, retry"
        );
    }
    Ok(())
}

async fn save_missing(
    pool: &PgPool,
    version: &Version,
    path: &str,
    name: &str,
    primary: bool,
    npm: bool,
    archive: &HostedFile,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let id = version.id;
    if primary {
        update_metadata(&mut tx, version, path, npm, archive).await?;
    }
    if path != version.path {
        // Reindexing before backfill can already have created the archive row.
        sqlx::query(
            "DELETE FROM package_files WHERE project_version_id=$1 AND name=$2 AND path=$3
            AND EXISTS(SELECT 1 FROM package_files WHERE project_version_id=$1 AND path=$4)",
        )
        .bind(id)
        .bind(name)
        .bind(&version.path)
        .bind(path)
        .execute(&mut *tx)
        .await?;
        // Preserve measured values while repairing old folder and alias paths.
        sqlx::query(
            "UPDATE package_files SET path=$3 WHERE project_version_id=$1 AND name=$2
            AND path<>$3",
        )
        .bind(id)
        .bind(name)
        .bind(path)
        .execute(&mut *tx)
        .await?;
    }
    // Replace publisher claims imported by the old generic extractor, but
    // retain unrelated nonempty catalog values during a backfill.
    let claims = (npm && version.npm_archive.is_none()).then_some(&version.metadata);
    sqlx::query(
        "INSERT INTO package_files AS f
         (repository_id, project_id, project_version_id, package, name, path, size_bytes, content_digest, modified_at)
         SELECT v.repository_id, p.id, v.id, p.key, $2, $3, $4, $5, v.updated_at
         FROM project_versions v JOIN projects p ON p.id=v.project_id WHERE v.id=$1
         ON CONFLICT (repository_id,path_ci) DO UPDATE SET
            size_bytes=CASE WHEN f.size_bytes=0 OR f.size_bytes::text=($6::jsonb->>'size')
                THEN excluded.size_bytes ELSE f.size_bytes END,
            content_digest=CASE WHEN COALESCE(f.content_digest,'')=''
                OR lower(f.content_digest)=lower($6->>'sha256')
                OR f.content_digest='sha256:' || lower($6->>'sha256')
                THEN excluded.content_digest ELSE f.content_digest END,
            updated_at=NOW()
         WHERE f.project_version_id=$1 AND ($6 IS NOT NULL OR (f.size_bytes=0 AND excluded.size_bytes>0)
            OR COALESCE(f.content_digest,'')='')"
    )
    .bind(id)
    .bind(name)
    .bind(path)
    .bind(i64::try_from(archive.size)?)
    .bind(format!("sha256:{}",archive.sha256))
    .bind(claims)
    .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
