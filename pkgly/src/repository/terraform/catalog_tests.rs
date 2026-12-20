use std::collections::BTreeMap;

use chrono::Utc;
use nr_core::{
    repository::project::{ReleaseType, VersionData},
    storage::StoragePath,
};
use nr_storage::{FileContent, Storage};
use semver::Version;
use uuid::Uuid;

use crate::repository::{
    terraform::{
        catalog::{
            build_package_file_input, load_release_metadata_from_storage, merge_platform_metadata,
            parse_release_metadata_from_version_data, remove_platform_metadata,
            save_release_metadata_to_storage,
        },
        paths::provider_archive_storage_path,
        types::{GpgPublicKey, ProviderAddress, ProviderPlatformMetadata, ProviderReleaseMetadata},
    },
    test_helpers::test_storage,
};

fn sample_release() -> ProviderReleaseMetadata {
    let address =
        ProviderAddress::new("registry.terraform.io", "hashicorp", "null").expect("valid address");
    let mut platforms = BTreeMap::new();
    platforms.insert(
        "linux_amd64".to_string(),
        ProviderPlatformMetadata {
            os: "linux".to_string(),
            arch: "amd64".to_string(),
            filename: "terraform-provider-null_3.2.3_linux_amd64.zip".to_string(),
            shasum: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            size: 100,
        },
    );
    ProviderReleaseMetadata {
        address,
        version: "3.2.3".to_string(),
        protocols: vec!["5.0".to_string()],
        platforms,
        signing_keys: vec![GpgPublicKey {
            key_id: "34365D9472D7468F".to_string(),
            ascii_armor: "armor".to_string(),
        }],
    }
}

#[test]
fn merge_and_remove_platform_preserves_siblings() {
    let mut release = sample_release();
    let darwin = ProviderPlatformMetadata {
        os: "darwin".to_string(),
        arch: "arm64".to_string(),
        filename: "terraform-provider-null_3.2.3_darwin_arm64.zip".to_string(),
        shasum: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
        size: 200,
    };

    merge_platform_metadata(&mut release, darwin).expect("merge new platform");
    assert_eq!(release.platforms.len(), 2);
    assert!(release.platforms.contains_key("linux_amd64"));
    assert!(release.platforms.contains_key("darwin_arm64"));

    // Conflicting checksum for an existing platform must be rejected.
    let conflicting = ProviderPlatformMetadata {
        os: "linux".to_string(),
        arch: "amd64".to_string(),
        filename: "terraform-provider-null_3.2.3_linux_amd64.zip".to_string(),
        shasum: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".to_string(),
        size: 100,
    };
    assert!(merge_platform_metadata(&mut release, conflicting).is_err());

    // Removing one platform preserves the sibling.
    let remaining = remove_platform_metadata(&mut release, "linux_amd64");
    assert_eq!(remaining, 1);
    assert!(release.platforms.contains_key("darwin_arm64"));

    let remaining = remove_platform_metadata(&mut release, "darwin_arm64");
    assert_eq!(remaining, 0);
}

#[test]
fn package_file_input_and_version_data_round_trip() {
    let release = sample_release();
    let extra_value = serde_json::to_value(&release).expect("serialize release");
    let data = VersionData {
        extra: Some(extra_value),
        ..Default::default()
    };
    let parsed =
        parse_release_metadata_from_version_data(&data).expect("parse release from version data");
    assert_eq!(parsed, release);

    let repo_id = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let version_id = Uuid::new_v4();
    let version = Version::parse("3.2.3").expect("valid version");
    let platform = release.platforms.get("linux_amd64").expect("linux");
    let now = Utc::now().fixed_offset();

    let input = build_package_file_input(
        repo_id,
        project_id,
        version_id,
        &release.address,
        &version,
        platform,
        now,
    );
    assert_eq!(input.package, "registry.terraform.io/hashicorp/null");
    assert_eq!(
        input.path,
        provider_archive_storage_path(&release.address, &version, "linux", "amd64")
    );
    assert_eq!(
        input.content_digest.as_deref(),
        Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(input.size_bytes, 100);
    assert_eq!(
        ReleaseType::release_type_from_version(&release.version),
        ReleaseType::Stable
    );
}

#[tokio::test]
async fn storage_round_trips_release_metadata_and_removes_files() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let release = sample_release();
    let version = Version::parse("3.2.3").expect("valid version");

    save_release_metadata_to_storage(&storage, repo_id, &release)
        .await
        .expect("save release.json");

    let loaded = load_release_metadata_from_storage(&storage, repo_id, &release.address, &version)
        .await
        .expect("load release.json")
        .expect("release metadata present");
    assert_eq!(loaded, release);

    // Ensure non-empty file in same directory can coexist.
    let archive_path = StoragePath::from(provider_archive_storage_path(
        &release.address,
        &version,
        "linux",
        "amd64",
    ));
    storage
        .save_file(
            repo_id,
            FileContent::Content(b"zipbytes".to_vec()),
            &archive_path,
        )
        .await
        .expect("save dummy archive");
    assert!(
        storage
            .file_exists(repo_id, &archive_path)
            .await
            .expect("exists")
    );
}

#[test]
fn upstream_package_links_resolve_against_package_document() {
    let mut meta = super::registry::build_provider_download_response(
        &sample_release(),
        "linux",
        "amd64",
        None,
        None,
        None,
    )
    .unwrap();
    let base = url::Url::parse(
        "https://example.org/v1/providers/hashicorp/null/3.2.3/download/linux/amd64",
    )
    .unwrap();
    super::proxy::resolve_package_links(&base, &mut meta).unwrap();
    assert_eq!(
        meta.download_url,
        "https://example.org/v1/providers/hashicorp/null/3.2.3/archives/linux/amd64"
    );
    assert_eq!(
        meta.shasums_url,
        "https://example.org/v1/providers/hashicorp/null/3.2.3/SHA256SUMS"
    );
    assert_eq!(
        meta.shasums_signature_url,
        format!("{}.sig", meta.shasums_url)
    );
}

#[tokio::test]
async fn staged_archive_is_bounded_and_hashes_all_chunks() {
    use super::staging::StagedArchive;
    let mut archive = StagedArchive::create().unwrap();
    archive.write(b"ab", 3).await.unwrap();
    archive.write(b"c", 3).await.unwrap();
    assert!(archive.write(b"d", 3).await.is_err());
    archive.finish().await.unwrap();
    assert_eq!(archive.digest(), super::signing::sha256_hex(b"abc"));
    assert_eq!(std::fs::read(archive.path()).unwrap(), b"abc");
}

use crate::repository::NewRepository;
use nr_core::{database::entities::storage::NewDBStorage, storage::StorageName};
use sqlx::{PgPool, postgres::PgPoolOptions};
use testcontainers::{Container, clients::Cli, images::generic::GenericImage};
struct TestDb {
    pool: PgPool,
    _container: Container<'static, GenericImage>,
    _docker: &'static Cli,
}

impl TestDb {
    fn pool(&self) -> &PgPool {
        &self.pool
    }
}

async fn start_postgres() -> TestDb {
    let docker: &'static Cli = Box::leak(Box::new(Cli::default()));
    let image = GenericImage::new("postgres", "18-alpine")
        .with_env_var("POSTGRES_PASSWORD", "password")
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_DB", "postgres");
    let container = docker.run(image);
    let port = container.get_host_port_ipv4(5432);
    let url = format!("postgres://postgres:password@127.0.0.1:{port}/postgres");

    let mut last_err: Option<anyhow::Error> = None;
    for _ in 0..30 {
        match PgPoolOptions::new().max_connections(4).connect(&url).await {
            Ok(pool) => {
                return TestDb {
                    pool,
                    _container: container,
                    _docker: docker,
                };
            }
            Err(err) => {
                last_err = Some(err.into());
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            }
        }
    }

    panic!(
        "postgres container did not become ready: {}",
        last_err.unwrap_or_else(|| anyhow::anyhow!("unknown error"))
    );
}

async fn fresh_pool() -> TestDb {
    let db = start_postgres().await;
    nr_core::database::migration::run_migrations(db.pool())
        .await
        .expect("run migrations");
    db
}

async fn insert_storage(pool: &PgPool) -> Uuid {
    let storage_name = StorageName::new("primary".to_string()).expect("storage name");
    let storage = NewDBStorage::new(
        "Local".into(),
        storage_name,
        serde_json::json!({ "path": "/tmp" }),
    );
    storage
        .insert(pool)
        .await
        .expect("insert storage")
        .expect("storage row")
        .id
}

async fn insert_repository(pool: &PgPool, storage_id: Uuid) -> Uuid {
    let repo = NewRepository {
        name: "terraform-test".into(),
        uuid: Uuid::new_v4(),
        repository_type: "terraform".into(),
        configs: ahash::HashMap::with_hasher(Default::default()),
    };
    repo.insert(storage_id, pool).await.expect("insert repo").id
}

#[tokio::test]
async fn catalog_failure_rolls_back_and_retry_creates_only_real_files() {
    let db = fresh_pool().await;
    let pool = db.pool();
    let repo = insert_repository(pool, insert_storage(pool).await).await;
    let storage = test_storage().await;
    let mut release = sample_release();
    let mut other = release.platforms["linux_amd64"].clone();
    other.arch = "arm64".into();
    other.filename = other.filename.replace("amd64", "arm64");
    merge_platform_metadata(&mut release, other).unwrap();
    sqlx::query(
        "ALTER TABLE package_files ADD CONSTRAINT reject_arm CHECK (name NOT LIKE '%arm64%')",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        super::catalog::record_hosted_release(&mut tx, &storage, repo, &release, None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let count = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM project_versions WHERE repository_id=$1")
            .bind(repo)
            .fetch_one(pool)
    };
    assert_eq!(count().await.unwrap(), 0);
    sqlx::query("ALTER TABLE package_files DROP CONSTRAINT reject_arm")
        .execute(pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    super::catalog::record_hosted_release(&mut tx, &storage, repo, &release, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count().await.unwrap(), 1);
    let paths =
        sqlx::query_scalar::<_, String>("SELECT path FROM package_files WHERE repository_id=$1")
            .bind(repo)
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().all(|p| p.ends_with(".zip")));
}

#[test]
fn offline_fallback_distinguishes_integrity_from_outages() {
    use super::{TerraformRepositoryError::*, proxy::transient};
    assert!(transient(&Unavailable("unreachable".into())));
    assert!(transient(&GatewayTimeout("timeout".into())));
    assert!(!transient(&IntegrityFailed("changed".into())));
    assert!(!transient(&NotFound("missing".into())));
}

#[tokio::test]
async fn parallel_platform_updates_preserve_siblings_after_reindex() {
    use super::catalog::*;
    let db = fresh_pool().await;
    let pool = db.pool();
    let repo = insert_repository(pool, insert_storage(pool).await).await;
    let storage = test_storage().await;
    let release = sample_release();
    let v = Version::parse(&release.version).unwrap();
    let add = |arch: &str| {
        let mut platform = release.platforms["linux_amd64"].clone();
        platform.arch = arch.to_owned();
        platform.filename = platform.filename.replace("amd64", arch);
        record_proxy_platform(
            pool,
            &storage,
            repo,
            &release.address,
            &v,
            &release.protocols,
            &release.signing_keys,
            platform,
        )
    };
    tokio::try_join!(add("amd64"), add("arm64")).unwrap();
    let rows = list_provider_versions(pool, repo, &release.address)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        reindex_terraform_version(pool, &storage, &rows[0])
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        load_release_metadata_from_storage(&storage, repo, &release.address, &v)
            .await
            .unwrap()
            .unwrap()
            .platforms
            .len(),
        2
    );
}

#[tokio::test]
async fn ticket_rechecks_revoked_tokens_expiry_and_atomic_consumption() {
    use super::tickets::*;
    let db = fresh_pool().await;
    let pool = db.pool();
    let repo = insert_repository(pool, insert_storage(pool).await).await;
    sqlx::query("INSERT INTO users (id,name,username,email,active,password,admin,user_manager,system_manager,default_repository_actions) VALUES (1,'Publisher','publisher','test@example.org',true,'',true,true,true,ARRAY[]::text[])")
        .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO user_auth_tokens(id,user_id,token,active,source) VALUES (1,1,$1,true,'test')",
    )
    .bind(Uuid::new_v4().to_string())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_auth_token_scopes(user_auth_token_id,scope) VALUES (1,'ReadRepository')",
    )
    .execute(pool)
    .await
    .unwrap();
    let path = "registry.terraform.io/hashicorp/null/3.2.3/download/linux/amd64";
    let token = mint_ticket(pool, repo, Some(1), Some(1), path)
        .await
        .unwrap();
    assert!(
        validate_and_maybe_consume_ticket(pool, repo, "other", &token, true)
            .await
            .unwrap()
            .is_none()
    );
    let head = validate_and_maybe_consume_ticket(pool, repo, path, &token, false)
        .await
        .unwrap()
        .unwrap();
    assert!(recheck_ticket_permissions(pool, &head).await.unwrap());
    sqlx::query("UPDATE users SET active=false WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    assert!(!recheck_ticket_permissions(pool, &head).await.unwrap());
    sqlx::query("UPDATE users SET active=true WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE user_auth_tokens SET active=false WHERE id=1")
        .execute(pool)
        .await
        .unwrap();
    assert!(!recheck_ticket_permissions(pool, &head).await.unwrap());
    let get = || validate_and_maybe_consume_ticket(pool, repo, path, &token, true);
    let (a, b) = tokio::try_join!(get(), get()).unwrap();
    assert_ne!(a.is_some(), b.is_some());
    let expired = mint_ticket(pool, repo, Some(1), None, path).await.unwrap();
    sqlx::query("UPDATE terraform_download_tickets SET expires_at=now()-INTERVAL '1 second'")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        validate_and_maybe_consume_ticket(pool, repo, path, &expired, true)
            .await
            .unwrap()
            .is_none()
    );
}
