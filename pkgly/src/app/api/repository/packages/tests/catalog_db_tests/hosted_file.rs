use super::*;
use crate::repository::{
    RepositoryAuthConfig, RepositoryAuthentication, RepositoryRequest, RepositoryRequestBody,
    repo_tracing::RepositoryRequestTracing,
};
use std::io::{Cursor, Write};

async fn fixture(
    format: &str,
) -> (
    TestDb,
    TempDir,
    Pkgly,
    DynRepository,
    UserSafeData,
    Authentication,
) {
    let db = fresh_pool().await;
    let root = tempfile::tempdir().unwrap();
    let storage = insert_storage_at(db.pool(), root.path()).await;
    let mut configs = HashMap::default();
    configs.insert(format.into(), json!({"type":"Hosted"}));
    let id = NewRepository {
        name: "hosted".into(),
        uuid: Uuid::new_v4(),
        repository_type: format.into(),
        configs,
    }
    .insert(storage, db.pool())
    .await
    .unwrap()
    .id;
    let site = build_site(&db, root.path()).await;
    let repo = site.get_repository(id).unwrap();
    let auth = sample_auth(db.pool()).await;
    let Authentication::AuthToken(_, user) = auth.clone() else {
        panic!("missing user")
    };
    (db, root, site, repo, user, auth)
}

async fn upload(
    repo: &DynRepository,
    user: &UserSafeData,
    path: &str,
    body: Vec<u8>,
    mime: &str,
) -> http::StatusCode {
    let (parts, _) = http::Request::put("/")
        .header("content-type", mime)
        .header("npm-command", "publish")
        .body(())
        .unwrap()
        .into_parts();
    let request = RepositoryRequest {
        parts,
        body: RepositoryRequestBody::from_bytes(body.into()),
        path: StoragePath::from(path),
        authentication: RepositoryAuthentication::Basic(None, user.clone()),
        auth_config: RepositoryAuthConfig::default(),
        trace: RepositoryRequestTracing::new(repo, &tracing::Span::none(), Default::default()),
    };
    repo.handle_put(request)
        .await
        .unwrap()
        .into_response_default()
        .status()
}

async fn check_and_backfill(site: &Pkgly, id: Uuid, bytes: &[u8]) -> Result<()> {
    let pool = &site.database;
    let query =
        "SELECT COALESCE(v.extra->'npm_archive',v.extra->'extra')->>'sha256',COALESCE(v.extra->'npm_archive',v.extra->'extra')->>'size',f.content_digest,f.size_bytes
                 FROM project_versions v JOIN package_files f ON f.project_version_id=v.id
                 WHERE v.repository_id=$1 AND (f.path=v.path OR f.name=v.extra->'extra'->>'filename')";
    let hash = format!("{:x}", Sha256::digest(bytes));
    let expected = (
        hash.clone(),
        bytes.len().to_string(),
        format!("sha256:{hash}"),
        bytes.len() as i64,
    );
    for pass in 0..3 {
        if pass == 1 {
            sqlx::query("UPDATE project_versions SET extra=CASE WHEN extra ? 'npm_archive' THEN extra - 'npm_archive' ELSE extra #- '{extra,size}' #- '{extra,sha256}' END WHERE repository_id=$1")
                .bind(id).execute(pool).await?;
            sqlx::query(
                "UPDATE package_files SET size_bytes=0,content_digest=NULL WHERE repository_id=$1",
            )
            .bind(id)
            .execute(pool)
            .await?;
        }
        if pass > 0 {
            crate::search::backfill::run(site, id).await?;
        }
        let row: (String, String, String, i64) =
            sqlx::query_as(query).bind(id).fetch_one(pool).await?;
        assert_eq!(row, expected, "pass {pass}");
    }
    Ok(())
}

const MULTIPART: &str = "multipart/form-data; boundary=boundary";

#[tokio::test]
async fn python_checks_twine_and_indexes_each_distribution() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, _) = fixture("python").await;
    for hash in ["wrong".into(), format!("{:X}", Sha256::digest(b"wheel"))] {
        let body = format!(
            "--boundary\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\ndemo\r\n--boundary\r\nContent-Disposition: form-data; name=\"version\"\r\n\r\n1.0\r\n--boundary\r\nContent-Disposition: form-data; name=\"content\"; filename=\"demo.whl\"\r\n\r\nwheel\r\n--boundary\r\nContent-Disposition: form-data; name=\"sha256_digest\"\r\n\r\n{hash}\r\n--boundary--\r\n"
        );
        let status = upload(&repo, &user, "", body.into_bytes(), MULTIPART).await;
        if hash == "wrong" {
            assert_eq!(status, 400);
            assert!(
                !repo
                    .get_storage()
                    .file_exists(repo.id(), &StoragePath::from("demo/1.0/demo.whl"))
                    .await?
            );
        } else {
            assert!(status.is_success());
        }
    }
    assert!(
        upload(
            &repo,
            &user,
            "demo/1.0/demo.tar.gz",
            b"source".to_vec(),
            "application/octet-stream"
        )
        .await
        .is_success()
    );
    check_and_backfill(&site, repo.id(), b"wheel").await?;
    let row: (i64, String) = sqlx::query_as(
        "SELECT size_bytes, content_digest FROM package_files WHERE name='demo.tar.gz'",
    )
    .fetch_one(&site.database)
    .await?;
    assert_eq!(row, (6, format!("sha256:{:x}", Sha256::digest(b"source"))));
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn npm_hashes_decoded_attachment_instead_of_manifest_claims() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, _) = fixture("npm").await;
    let body = json!({"name":"demo","versions":{"1.0.0":{
        "name":"demo","version":"1.0.0","_id":"demo@1.0.0","_nodeVersion":"22","_npmVersion":"11",
        "size":123,"sha256":"wrong","dist":{"shasum":"wrong","integrity":"wrong",
        "tarball":"https://example.org/repositories/primary/hosted/demo/-/demo-1.0.0.tgz"}
    }},"_attachments":{"demo-1.0.0.tgz":{"content_type":"application/octet-stream","data":"YWJj","length":9}}});
    assert!(
        upload(
            &repo,
            &user,
            "demo",
            serde_json::to_vec(&body)?,
            "application/json"
        )
        .await
        .is_success()
    );
    check_and_backfill(&site, repo.id(), b"abc").await?;
    let query = "SELECT extra->'extra' FROM project_versions";
    let manifest: serde_json::Value = sqlx::query_scalar(query).fetch_one(&site.database).await?;
    assert_eq!(manifest["size"], 123);
    assert_eq!(manifest["sha256"], "wrong");
    sqlx::query("UPDATE project_versions SET extra=extra-'npm_archive'")
        .execute(&site.database)
        .await?;
    sqlx::query("UPDATE package_files SET size_bytes=42, content_digest='sha256:keep'")
        .execute(&site.database)
        .await?;
    crate::search::backfill::run(&site, repo.id()).await?;
    let kept: (i64, String) = sqlx::query_as("SELECT size_bytes,content_digest FROM package_files")
        .fetch_one(&site.database)
        .await?;
    assert_eq!(kept, (42, "sha256:keep".into()));
    sqlx::query("UPDATE project_versions SET extra=extra-'npm_archive'")
        .execute(&site.database)
        .await?;
    sqlx::query("UPDATE package_files SET size_bytes=123, content_digest='wrong'")
        .execute(&site.database)
        .await?;
    crate::search::backfill::run(&site, repo.id()).await?;
    let catalog: (i64, String) =
        sqlx::query_as("SELECT size_bytes,content_digest FROM package_files")
            .fetch_one(&site.database)
            .await?;
    assert_eq!(catalog, (3, format!("sha256:{:x}", Sha256::digest(b"abc"))));
    sqlx::query("UPDATE project_versions SET extra=jsonb_set(extra-'npm_archive','{extra}',(extra->'extra') || (extra->'npm_archive'))").execute(&site.database).await?;
    for _ in 0..2 {
        crate::search::backfill::run(&site, repo.id()).await?;
        let migrated: serde_json::Value =
            sqlx::query_scalar(query).fetch_one(&site.database).await?;
        assert!(migrated.get("size").is_none() && migrated.get("sha256").is_none());
        assert_eq!(migrated["dist"], manifest["dist"]);
    }
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn nuget_hashes_nupkg_instead_of_nuspec() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, _) = fixture("nuget").await;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("Demo.nuspec", zip::write::SimpleFileOptions::default())?;
    zip.write_all(b"<package><metadata><id>Demo</id><version>1.0.0</version><authors>Test</authors><description>demo</description></metadata></package>")?;
    let bytes = zip.finish()?.into_inner();
    let mut body = b"--boundary\r\nContent-Disposition: form-data; name=\"package\"; filename=\"demo.nupkg\"\r\n\r\n".to_vec();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(b"\r\n--boundary--\r\n");
    assert!(upload(&repo, &user, "", body, MULTIPART).await.is_success());
    check_and_backfill(&site, repo.id(), &bytes).await?;
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn partial_backfill_preserves_values_and_replacement_refreshes_them() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, _) = fixture("python").await;
    let path = "Demo_Pkg/1.0/demo.whl";
    for bytes in [b"initial".as_slice(), b"replacement"] {
        assert!(
            upload(
                &repo,
                &user,
                path,
                bytes.to_vec(),
                "application/octet-stream"
            )
            .await
            .is_success()
        );
    }
    let pool = &site.database;
    let expected = format!("{:x}", Sha256::digest(b"replacement"));
    let query = "SELECT v.extra->'extra'->>'sha256',v.extra->'extra'->>'size', f.content_digest,f.size_bytes
                 FROM project_versions v JOIN package_files f ON f.project_version_id=v.id";
    let row: (String, String, String, i64) = sqlx::query_as(query).fetch_one(pool).await?;
    assert_eq!(
        row,
        (
            expected.clone(),
            "11".into(),
            format!("sha256:{expected}"),
            11
        )
    );
    sqlx::query("UPDATE project_versions SET extra=jsonb_set(extra #- '{extra,sha256}', '{extra,size}', '42')").execute(pool).await?;
    sqlx::query("UPDATE package_files SET content_digest='sha256:keep', size_bytes=0")
        .execute(pool)
        .await?;
    crate::search::backfill::run(&site, repo.id()).await?;
    let row: (String, String, String, i64) = sqlx::query_as(query).fetch_one(pool).await?;
    assert_eq!(row, (expected, "42".into(), "sha256:keep".into(), 11));
    site.close().await;
    Ok(())
}

async fn get_python(repo: &DynRepository, user: &UserSafeData, path: &str) -> Vec<u8> {
    let (parts, _) = http::Request::get(format!("/{path}"))
        .body(())
        .unwrap()
        .into_parts();
    let response = repo
        .handle_get(RepositoryRequest {
            parts,
            body: RepositoryRequestBody::from_bytes(Default::default()),
            path: StoragePath::from(path),
            authentication: RepositoryAuthentication::Basic(None, user.clone()),
            auth_config: RepositoryAuthConfig::default(),
            trace: RepositoryRequestTracing::new(repo, &tracing::Span::none(), Default::default()),
        })
        .await
        .unwrap()
        .into_response_default();
    assert_eq!(response.status(), 200);
    axum::body::to_bytes(response.into_body(), 10240)
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn deleting_either_python_distribution_keeps_the_other_until_last_delete() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, auth) = fixture("python").await;
    let wheel = "demo.whl";
    let source = "demo.tar.gz";
    for (first, last) in [(wheel, source), (source, wheel)] {
        for name in [wheel, source] {
            assert!(
                upload(
                    &repo,
                    &user,
                    &format!("demo/1.0/{name}"),
                    name.as_bytes().to_vec(),
                    "application/octet-stream"
                )
                .await
                .is_success()
            );
        }
        // An unindexed file must not trigger the generic release deletion fallback.
        repo.get_storage()
            .save_file(
                repo.id(),
                FileContent::from(b"extra".as_slice()),
                &StoragePath::from("demo/1.0/other"),
            )
            .await?;
        delete_cached_packages(
            State(site.clone()),
            auth.clone(),
            Path(repo.id()),
            Json(PackageDeleteRequest {
                paths: vec!["demo/1.0/other".into()],
            }),
        )
        .await
        .unwrap();
        // A stale Packages tab must not recursively remove the release.
        delete_cached_packages(
            State(site.clone()),
            auth.clone(),
            Path(repo.id()),
            Json(PackageDeleteRequest {
                paths: vec!["demo/1.0".into()],
            }),
        )
        .await
        .unwrap();
        for name in [first, last] {
            let path: String = sqlx::query_scalar(
                "SELECT path FROM package_files WHERE name=$1 AND deleted_at IS NULL",
            )
            .bind(name)
            .fetch_one(&site.database)
            .await?;
            assert_eq!(path, format!("demo/1.0/{name}"));
            let res = delete_cached_packages(
                State(site.clone()),
                auth.clone(),
                Path(repo.id()),
                Json(PackageDeleteRequest { paths: vec![path] }),
            )
            .await
            .unwrap();
            assert_eq!(res.status(), 200);
            if name == first {
                let row:(String,String,String,i64)=sqlx::query_as("SELECT f.name,v.extra->'extra'->>'filename',v.extra->'extra'->>'sha256',(v.extra->'extra'->>'size')::bigint FROM project_versions v JOIN package_files f ON f.project_version_id=v.id WHERE f.deleted_at IS NULL").fetch_one(&site.database).await?;
                assert_eq!(
                    row,
                    (
                        last.into(),
                        last.into(),
                        format!("{:x}", Sha256::digest(last)),
                        last.len() as i64
                    )
                );
                assert_eq!(
                    get_python(&repo, &user, &format!("demo/1.0/{last}")).await,
                    last.as_bytes()
                );
                let html = String::from_utf8(get_python(&repo, &user, "simple/demo/").await)?;
                assert!(html.contains(last) && !html.contains(first));
            }
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM project_versions")
                .fetch_one(&site.database)
                .await?,
            0
        );
    }
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn python_backfill_repairs_legacy_directories_across_aliases() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user, _) = fixture("python").await;
    let paths = [
        "Demo_Pkg/1.0/a.whl",
        "demo-pkg/2.0/b.whl",
        "demo.pkg/3.0/c.whl",
        "demo-pkg/1.0/d.tar.gz",
    ];
    for path in paths {
        assert!(
            upload(
                &repo,
                &user,
                path,
                b"abc".to_vec(),
                "application/octet-stream"
            )
            .await
            .is_success()
        );
    }
    let actual: Vec<String> = sqlx::query_scalar("SELECT path FROM package_files ORDER BY name")
        .fetch_all(&site.database)
        .await?;
    assert_eq!(actual, paths);
    sqlx::query("UPDATE project_versions SET path='demo-pkg/'||version, extra=extra #- '{extra,size}' #- '{extra,sha256}'").execute(&site.database).await?;
    sqlx::query("UPDATE package_files f SET path=CASE WHEN f.name='d.tar.gz' THEN v.path||'/'||f.name ELSE v.path END FROM project_versions v WHERE v.id=f.project_version_id").execute(&site.database).await?;
    // Simulate reindexing before the legacy folder row was migrated.
    sqlx::query("INSERT INTO package_files (repository_id,project_id,project_version_id,package,name,path,size_bytes,content_digest,modified_at)
    SELECT repository_id,project_id,project_version_id,package,name,path||'/'||name,size_bytes,content_digest,modified_at FROM package_files WHERE name='b.whl'").execute(&site.database).await?;
    for _ in 0..2 {
        crate::search::backfill::run(&site, repo.id()).await?;
        let actual: Vec<String> =
            sqlx::query_scalar("SELECT path FROM package_files ORDER BY name")
                .fetch_all(&site.database)
                .await?;
        assert_eq!(actual, paths);
        let html = String::from_utf8(get_python(&repo, &user, "simple/demo-pkg/").await)?;
        for path in paths {
            assert!(html.contains(path), "{html}");
        }
    }
    site.close().await;
    Ok(())
}
