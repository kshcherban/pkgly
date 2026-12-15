use super::*;
use crate::repository::{
    RepositoryAuthConfig, RepositoryAuthentication, RepositoryRequest, RepositoryRequestBody,
    repo_tracing::RepositoryRequestTracing,
};
use std::io::{Cursor, Write};

async fn fixture(format: &str) -> (TestDb, TempDir, Pkgly, DynRepository, UserSafeData) {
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
    let Authentication::AuthToken(_, user) = sample_auth(db.pool()).await else {
        panic!("missing user")
    };
    (db, root, site, repo, user)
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
        "SELECT v.extra->'extra'->>'sha256',v.extra->'extra'->>'size',f.content_digest,f.size_bytes
                 FROM project_versions v JOIN package_files f ON f.project_version_id=v.id
                 WHERE v.repository_id=$1 AND f.path=v.path";
    let hash = format!("{:x}", Sha256::digest(bytes));
    let expected = (
        hash.clone(),
        bytes.len().to_string(),
        format!("sha256:{hash}"),
        bytes.len() as i64,
    );
    for pass in 0..3 {
        if pass == 1 {
            sqlx::query("UPDATE project_versions SET extra=extra #- '{extra,size}' #- '{extra,sha256}' WHERE repository_id=$1")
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
    let (_db, _root, site, repo, user) = fixture("python").await;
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
    let (_db, _root, site, repo, user) = fixture("npm").await;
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
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn nuget_hashes_nupkg_instead_of_nuspec() -> Result<()> {
    let _guard = DB_TEST_LOCK.lock().await;
    let (_db, _root, site, repo, user) = fixture("nuget").await;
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
    let (_db, _root, site, repo, user) = fixture("python").await;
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
