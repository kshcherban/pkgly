// ABOUTME: End-to-end repository tests for Ansible Galaxy hosted and proxy handling.
// ABOUTME: Covers multipart publish shapes, metadata/downloads, roles, caching, and authorization.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::Write;

use base64::Engine as _;
use flate2::{Compression, write::GzEncoder};
use nr_core::{
    database::entities::{storage::NewDBStorage, user::UserSafeData},
    repository::config::RepositoryConfigType,
    storage::{StorageName, StoragePath},
};
use nr_storage::{FileContent, Storage, StorageFile, collect_directory_stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

use super::*;
use crate::{
    app::config::{Mode, SecuritySettings, SiteSetting},
    repository::{
        NewRepository, RepositoryAuthConfigType,
        ansible::{
            AnsibleRepositoryConfigType, archive::validate_collection_archive,
            paths::parse_ansible_request,
        },
    },
};

const BASE: &str = "http://pkgly.test";
const STORAGE: &str = "ansible-storage";

struct TestSetup {
    _db: TestDb,
    _root: tempfile::TempDir,
    site: Pkgly,
    storage_id: Uuid,
    auth: RepositoryAuthentication,
}

async fn setup(proxy_url: Option<&str>) -> TestSetup {
    setup_with_app_url(proxy_url, BASE).await
}

async fn setup_with_app_url(proxy_url: Option<&str>, app_url: &str) -> TestSetup {
    let routes: Vec<String> = proxy_url.into_iter().map(str::to_owned).collect();
    setup_with_proxy_routes(&routes, app_url).await
}

async fn setup_with_proxy_routes(proxy_urls: &[String], app_url: &str) -> TestSetup {
    setup_with_proxy_routes_and_ttl(proxy_urls, app_url, 3600).await
}

async fn setup_with_proxy_routes_and_ttl(
    proxy_urls: &[String],
    app_url: &str,
    metadata_cache_ttl: u64,
) -> TestSetup {
    let db = fresh_db().await;
    let root = tempfile::tempdir().expect("tempdir");
    let storage = NewDBStorage::new(
        "Local".into(),
        StorageName::new(STORAGE.into()).unwrap(),
        json!({"type": "Local", "settings": {"path": root.path().join("files")}}),
    )
    .insert(&db.pool)
    .await
    .unwrap()
    .unwrap();
    NewRepository {
        name: "hosted".into(),
        uuid: Uuid::new_v4(),
        repository_type: "ansible".into(),
        configs: ahash::HashMap::from_iter([
            (
                AnsibleRepositoryConfigType::get_type_static().into(),
                json!({"type":"Hosted","config":{}}),
            ),
            (
                RepositoryAuthConfigType::get_type_static().into(),
                json!({"enabled":false}),
            ),
        ]),
    }
    .insert(storage.id, &db.pool)
    .await
    .unwrap();
    let private_id = NewRepository {
        name: "private".into(),
        uuid: Uuid::new_v4(),
        repository_type: "ansible".into(),
        configs: ahash::HashMap::from_iter([
            (
                AnsibleRepositoryConfigType::get_type_static().into(),
                json!({"type":"Hosted","config":{}}),
            ),
            (
                RepositoryAuthConfigType::get_type_static().into(),
                json!({"enabled":false}),
            ),
        ]),
    }
    .insert(storage.id, &db.pool)
    .await
    .unwrap();
    NewRepository {
        name: "overwrite".into(),
        uuid: Uuid::new_v4(),
        repository_type: "ansible".into(),
        configs: ahash::HashMap::from_iter([
            (
                AnsibleRepositoryConfigType::get_type_static().into(),
                json!({"type":"Hosted","config":{"overwrite":true}}),
            ),
            (
                RepositoryAuthConfigType::get_type_static().into(),
                json!({"enabled":false}),
            ),
        ]),
    }
    .insert(storage.id, &db.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE repositories SET visibility='Private' WHERE id=$1")
        .bind(private_id.id)
        .execute(&db.pool)
        .await
        .unwrap();
    if !proxy_urls.is_empty() {
        let routes: Vec<Value> = proxy_urls
            .iter()
            .enumerate()
            .map(|(index, url)| json!({"url": url, "name": format!("route{index}")}))
            .collect();
        NewRepository {
            name: "proxy".into(),
            uuid: Uuid::new_v4(),
            repository_type: "ansible".into(),
            configs: ahash::HashMap::from_iter([
                (
                    AnsibleRepositoryConfigType::get_type_static().into(),
                    json!({
                        "type":"Proxy",
                        "config":{
                            "routes":routes,
                            "metadata_cache_ttl":metadata_cache_ttl
                        }
                    }),
                ),
                (
                    RepositoryAuthConfigType::get_type_static().into(),
                    json!({"enabled":false}),
                ),
            ]),
        }
        .insert(storage.id, &db.pool)
        .await
        .unwrap();
    }
    let site = Pkgly::new(
        Mode::Debug,
        SiteSetting {
            app_url: Some(format!("{}/", app_url.trim_end_matches('/'))),
            ..Default::default()
        },
        SecuritySettings::default(),
        SessionManagerConfig {
            database_location: root.path().join("sessions.redb"),
            ..Default::default()
        },
        crate::repository::StagingConfig {
            staging_dir: root.path().join("staging"),
            ..Default::default()
        },
        None,
        DatabaseConfig {
            user: "postgres".into(),
            password: "password".into(),
            database: "postgres".into(),
            host: "127.0.0.1".into(),
            port: Some(db.port),
        },
        Some(root.path().join("files")),
    )
    .await
    .unwrap();
    let user: UserSafeData = sqlx::query_as(
        "INSERT INTO users (name,username,email,active,admin,system_manager,default_repository_actions) \
         VALUES ('Ansible Admin','ansible_admin','ansible@example.invalid',true,true,true,ARRAY['Read','Write','Edit']::text[]) RETURNING *",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let auth = RepositoryAuthentication::Basic(None, user);
    TestSetup {
        _db: db,
        _root: root,
        site,
        storage_id: storage.id,
        auth,
    }
}

async fn send_inner(
    site: &Pkgly,
    repo: &str,
    method: Method,
    path: &str,
    query: Option<&str>,
    auth: RepositoryAuthentication,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Response {
    let uri = match query {
        Some(query) => format!("/repositories/{STORAGE}/{repo}/{path}?{query}"),
        None => format!("/repositories/{STORAGE}/{repo}/{path}"),
    };
    let mut builder = http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "pkgly.test");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(Body::from(body)).expect("request builds");
    handle_repo_request_core(
        site.clone(),
        RepoRequestPath {
            storage: STORAGE.into(),
            repository: repo.into(),
            path: Some(StoragePath::from(path)),
            docker_scope: None,
        },
        None,
        auth,
        request,
    )
    .await
    .expect("request handled")
}

async fn send(
    site: &Pkgly,
    repo: &str,
    method: Method,
    path: &str,
    query: Option<&str>,
    auth: RepositoryAuthentication,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Response {
    Box::pin(send_inner(
        site, repo, method, path, query, auth, headers, body,
    ))
    .await
}

async fn response_bytes(response: Response) -> Vec<u8> {
    http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn tar_bytes(build: impl FnOnce(&mut Builder<Vec<u8>>)) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    build(&mut builder);
    gzip(&builder.into_inner().unwrap())
}

fn append(builder: &mut Builder<Vec<u8>>, path: &str, content: &[u8]) {
    let mut header = Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder.append_data(&mut header, path, content).unwrap();
}

fn append_raw_tar(out: &mut Vec<u8>, name: &str, content: &[u8]) {
    let mut header = Header::new_gnu();
    let bytes = name.as_bytes();
    header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(content);
    let padding = (512 - content.len() % 512) % 512;
    out.extend(std::iter::repeat_n(0u8, padding));
}

fn collection_bytes(namespace: &str, name: &str, version: &str, dependencies: Value) -> Vec<u8> {
    let manifest = serde_json::to_vec(&json!({
        "collection_info": {
            "namespace": namespace,
            "name": name,
            "version": version,
            "authors": ["Pkgly"],
            "tags": ["test"],
            "description": "integration fixture",
            "dependencies": dependencies
        },
        "format": 1
    }))
    .unwrap();
    let files_json = serde_json::to_vec(&json!({"files": [], "format": 1})).unwrap();
    tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
        append(builder, "FILES.json", &files_json);
        append(builder, "plugins/modules/demo.py", b"# demo\n");
    })
}

fn role_bytes(namespace: &str, name: &str) -> Vec<u8> {
    tar_bytes(|builder| {
        append(
            builder,
            &format!("{namespace}.{name}/meta/main.yml"),
            b"galaxy_info:\n  description: role fixture\ndependencies: []\n",
        );
        append(
            builder,
            &format!("{namespace}.{name}/tasks/main.yml"),
            b"- ansible.builtin.debug:\n    msg: hello\n",
        );
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn multipart_body(
    boundary: &str,
    archive: &[u8],
    sha256: Option<&str>,
    base64_encoded: bool,
) -> Vec<u8> {
    let mut body = Vec::new();
    if let Some(sha) = sha256 {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"sha256\"\r\n\r\n{sha}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.tar.gz\"\r\nContent-Type: application/octet-stream\r\n"
        )
        .as_bytes(),
    );
    if base64_encoded {
        body.extend_from_slice(b"Content-Transfer-Encoding: base64\r\n\r\n");
        let encoded = base64::engine::general_purpose::STANDARD.encode(archive);
        for chunk in encoded.as_bytes().chunks(76) {
            body.extend_from_slice(chunk);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    } else {
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(archive);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    }
    body
}

fn relative_path_from_url(url: &str, repo: &str) -> String {
    let parsed = url::Url::parse(url).expect("valid local URL");
    let prefix = format!("/repositories/{STORAGE}/{repo}/");
    parsed
        .path()
        .strip_prefix(&prefix)
        .expect("local URL has repository prefix")
        .to_string()
}

async fn publish_collection(
    setup: &TestSetup,
    repo: &str,
    bytes: &[u8],
    sha256: Option<&str>,
    base64_encoded: bool,
) -> Response {
    let boundary = "pkgly-ansible-boundary";
    let body = multipart_body(boundary, bytes, sha256, base64_encoded);
    send(
        &setup.site,
        repo,
        Method::POST,
        "api/v3/artifacts/collections/",
        None,
        setup.auth.clone(),
        &[(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )],
        body,
    )
    .await
}

async fn json_body(response: Response) -> Value {
    let bytes = response_bytes(response).await;
    serde_json::from_slice(&bytes).expect("JSON body")
}

#[tokio::test]
async fn hosted_collection_publish_poll_and_install_metadata_flow() {
    let mut setup = setup(None).await;
    let _ = setup.storage_id;
    let _guard = DB_LOCK.lock().await;
    let dep = collection_bytes("acme", "dep", "1.0.0", json!({}));
    let dep_sha = sha256_hex(&dep);
    let response = publish_collection(&setup, "hosted", &dep, Some(&dep_sha), true).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = json_body(response).await;
    let task_url = body["task"].as_str().expect("task URL");
    assert!(
        task_url.starts_with(BASE),
        "task URL is absolute local: {task_url}"
    );
    assert!(
        task_url.contains("/api/v3/imports/collections/"),
        "task URL uses canonical imports path: {task_url}"
    );
    let task_path = relative_path_from_url(task_url, "hosted");
    let task = send(
        &setup.site,
        "hosted",
        Method::GET,
        &task_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(task.status(), StatusCode::OK);
    let task_json = json_body(task).await;
    assert_eq!(task_json["state"], "completed");
    assert!(task_json["finished_at"].is_string());

    let top = collection_bytes("acme", "top", "1.0.0", json!({"acme.dep": ">=1.0.0"}));
    let response = publish_collection(&setup, "hosted", &top, None, false).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let info = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v3/collections/acme/top/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(info.status(), StatusCode::OK);
    let info = json_body(info).await;
    assert_eq!(info["namespace"], "acme");
    assert_eq!(info["name"], "top");
    assert!(info["created_at"].is_string());
    assert!(info["updated_at"].is_string());

    let versions = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v3/collections/acme/top/versions/",
        Some("limit=1"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(versions.status(), StatusCode::OK);
    let versions = json_body(versions).await;
    assert_eq!(versions["data"].as_array().unwrap().len(), 1);
    assert_eq!(versions["meta"]["count"], 1);
    assert!(
        versions["links"]["first"]
            .as_str()
            .unwrap()
            .contains("limit=1")
    );

    let version = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v3/collections/acme/top/versions/1.0.0/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(version.status(), StatusCode::OK);
    let version = json_body(version).await;
    assert_eq!(version["metadata"]["dependencies"]["acme.dep"], ">=1.0.0");
    assert_eq!(version["artifact"]["sha256"], sha256_hex(&top));
    let download_url = version["download_url"].as_str().unwrap();
    assert!(download_url.starts_with(
        "http://pkgly.test/repositories/ansible-storage/hosted/api/v3/collections/artifacts/"
    ));
    let download_path = relative_path_from_url(download_url, "hosted");
    let download = send(
        &setup.site,
        "hosted",
        Method::GET,
        &download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(response_bytes(download).await, top);

    let unknown = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v3/collections/acme/top/versions/9.9.9/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let duplicate = publish_collection(&setup, "hosted", &top, None, false).await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    let bad_hash = publish_collection(
        &setup,
        "hosted",
        &collection_bytes("acme", "bad", "1.0.0", json!({})),
        Some(&"0".repeat(64)),
        false,
    )
    .await;
    assert_eq!(bad_hash.status(), StatusCode::BAD_REQUEST);

    let mut raw_traversal = Vec::new();
    append_raw_tar(
        &mut raw_traversal,
        "MANIFEST.json",
        &serde_json::to_vec(&json!({
            "collection_info":{"namespace":"acme","name":"evil","version":"1.0.0","dependencies":{}}
        }))
        .unwrap(),
    );
    append_raw_tar(&mut raw_traversal, "../escape.txt", b"escape");
    let traversal = publish_collection(&setup, "hosted", &gzip(&raw_traversal), None, false).await;
    assert_eq!(traversal.status(), StatusCode::BAD_REQUEST);

    let malformed = publish_collection(&setup, "hosted", b"not-a-tar", None, false).await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);

    let admin_auth = setup.auth.clone();
    setup.auth = RepositoryAuthentication::NoIdentification;
    let unauthorized = publish_collection(
        &setup,
        "hosted",
        &collection_bytes("acme", "unauth", "1.0.0", json!({})),
        None,
        false,
    )
    .await;
    setup.auth = admin_auth;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let private = send(
        &setup.site,
        "private",
        Method::GET,
        "api/v3/collections/acme/top/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(private.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn hosted_roles_and_collections_keep_separate_identities_and_deletions() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let role = role_bytes("acme", "demo");
    let upload = send(
        &setup.site,
        "hosted",
        Method::PUT,
        "roles/acme/demo/1.0.0.tar.gz",
        None,
        setup.auth.clone(),
        &[],
        role.clone(),
    )
    .await;
    assert_eq!(upload.status(), StatusCode::CREATED);

    let search = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&name=demo"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(search.status(), StatusCode::OK);
    let search = json_body(search).await;
    assert!(search["results"][0].get("github_user").is_none());
    assert!(search["results"][0].get("github_repo").is_none());
    let role_id = search["results"][0]["id"].as_str().unwrap().to_string();
    assert!(!role_id.is_empty());
    let repeat = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&name=demo"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(json_body(repeat).await["results"][0]["id"], role_id);

    let versions = send(
        &setup.site,
        "hosted",
        Method::GET,
        &format!("api/v1/roles/{role_id}/versions/"),
        Some("page_size=50"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(versions.status(), StatusCode::OK);
    let versions = json_body(versions).await;
    let role_version = &versions["results"][0];
    assert_eq!(role_version["name"], "1.0.0");
    assert!(versions["next_link"].is_null());
    let role_download_url = role_version["download_url"].as_str().unwrap();
    assert!(role_download_url.starts_with(BASE));
    let role_download_path = relative_path_from_url(role_download_url, "hosted");
    let role_download = send(
        &setup.site,
        "hosted",
        Method::GET,
        &role_download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(role_download.status(), StatusCode::OK);
    assert_eq!(response_bytes(role_download).await, role);

    let collection = collection_bytes("acme", "demo", "1.0.0", json!({}));
    let publish = publish_collection(&setup, "hosted", &collection, None, false).await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);
    let collection_version = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v3/collections/acme/demo/versions/1.0.0/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(collection_version.status(), StatusCode::OK);

    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "hosted".to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    let project_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM projects WHERE repository_id=$1 AND key IN ('role:acme.demo','collection:acme.demo')",
    )
    .bind(repository.id())
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(project_count, 2);
    let deletion = crate::app::api::repository::packages::delete_cached_package_paths(
        &setup.site,
        repository,
        &["roles/acme/demo/1.0.0.tar.gz".to_string()],
        crate::app::webhooks::PackageWebhookActor {
            user_id: None,
            username: Some("test".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(deletion.deleted, 1);
    let role_after = send(
        &setup.site,
        "hosted",
        Method::GET,
        &role_download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(role_after.status(), StatusCode::NOT_FOUND);
    let collection_path = format!("api/v3/collections/artifacts/acme/demo/{}.tar.gz", "1.0.0");
    let collection_after = send(
        &setup.site,
        "hosted",
        Method::GET,
        &collection_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(collection_after.status(), StatusCode::OK);
    assert_eq!(response_bytes(collection_after).await, collection);

    let unknown_role = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/00000000-0000-0000-0000-000000000000/versions/",
        Some("page_size=50"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(unknown_role.status(), StatusCode::NOT_FOUND);
    assert!(parse_ansible_request("api/v3/collections/acme/demo/").is_ok());
    assert!(validate_collection_archive(std::path::Path::new("/dev/null")).is_err());
}

async fn hosted_version_path(
    setup: &TestSetup,
    namespace: &str,
    name: &str,
    version: &str,
) -> String {
    hosted_version_path_for(setup, "overwrite", namespace, name, version).await
}

async fn hosted_version_path_for(
    setup: &TestSetup,
    repository_name: &str,
    namespace: &str,
    name: &str,
    version: &str,
) -> String {
    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), repository_name.to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    sqlx::query_scalar(
        "SELECT v.path FROM project_versions v JOIN projects p ON p.id=v.project_id \
         WHERE v.repository_id=$1 AND p.key=$2 AND v.version=$3",
    )
    .bind(repository.id())
    .bind(format!("collection:{namespace}.{name}"))
    .bind(version)
    .fetch_one(&setup._db.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn hosted_overwrite_publishes_fresh_revision_and_cleans_old_path() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let first = collection_bytes("acme", "revision", "1.0.0", json!({}));
    let response = publish_collection(&setup, "overwrite", &first, None, false).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let old_path = hosted_version_path(&setup, "acme", "revision", "1.0.0").await;
    assert_eq!(
        old_path,
        "collections/acme/revision/acme-revision-1.0.0.tar.gz"
    );

    let second = collection_bytes(
        "acme",
        "revision",
        "1.0.0",
        json!({"acme.extra": ">=1.0.0"}),
    );
    let response = publish_collection(&setup, "overwrite", &second, None, false).await;
    assert_eq!(response.status(), StatusCode::OK);
    let new_path = hosted_version_path(&setup, "acme", "revision", "1.0.0").await;
    assert_ne!(new_path, old_path);
    assert!(new_path.starts_with("collections/acme/revision/revisions/"));
    assert!(new_path.ends_with("/acme-revision-1.0.0.tar.gz"));

    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "overwrite".to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !repository
            .get_storage()
            .file_exists(repository.id(), &StoragePath::from(old_path.as_str()))
            .await
            .unwrap()
    );
    assert!(
        repository
            .get_storage()
            .file_exists(repository.id(), &StoragePath::from(new_path.as_str()))
            .await
            .unwrap()
    );
    let active_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM package_files WHERE repository_id=$1 AND deleted_at IS NULL \
         AND project_version_id IN (SELECT id FROM project_versions WHERE repository_id=$1)",
    )
    .bind(repository.id())
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(active_rows, 1);
    let total_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM package_files WHERE repository_id=$1")
            .bind(repository.id())
            .fetch_one(&setup._db.pool)
            .await
            .unwrap();
    assert_eq!(total_rows, 1);

    let download_path = "api/v3/collections/artifacts/acme/revision/1.0.0.tar.gz";
    let download = send(
        &setup.site,
        "overwrite",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(response_bytes(download).await, second);
}

#[tokio::test]
async fn hosted_overwrite_rollback_at_commit_preserves_old_archive() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let first = collection_bytes("acme", "revision", "1.0.0", json!({}));
    let response = publish_collection(&setup, "overwrite", &first, None, false).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let old_path = hosted_version_path(&setup, "acme", "revision", "1.0.0").await;

    sqlx::query(
        "CREATE OR REPLACE FUNCTION pkgly_test_fail_ansible_revision() RETURNS trigger \
         LANGUAGE plpgsql AS $$ BEGIN \
           IF NEW.version = '1.0.0' \
              AND NEW.extra->'extra'->>'kind' = 'collection' \
              AND NEW.extra->'extra'->>'name' = 'revision' THEN \
             RAISE EXCEPTION 'forced revision commit failure'; \
           END IF; \
           RETURN NEW; \
         END $$",
    )
    .execute(&setup._db.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE CONSTRAINT TRIGGER pkgly_test_fail_ansible_revision_trigger \
         AFTER UPDATE ON project_versions DEFERRABLE INITIALLY DEFERRED \
         FOR EACH ROW EXECUTE FUNCTION pkgly_test_fail_ansible_revision()",
    )
    .execute(&setup._db.pool)
    .await
    .unwrap();

    let second = collection_bytes(
        "acme",
        "revision",
        "1.0.0",
        json!({"acme.extra": ">=1.0.0"}),
    );
    let response = publish_collection(&setup, "overwrite", &second, None, false).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let after_path = hosted_version_path(&setup, "acme", "revision", "1.0.0").await;
    assert_eq!(after_path, old_path);

    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "overwrite".to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    let active_revision_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM package_files WHERE repository_id=$1 AND deleted_at IS NULL \
         AND STRPOS(path, '/revisions/') > 0",
    )
    .bind(repository.id())
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(active_revision_rows, 0);
    assert!(
        repository
            .get_storage()
            .file_exists(repository.id(), &StoragePath::from(old_path.as_str()))
            .await
            .unwrap()
    );
    let download_path = "api/v3/collections/artifacts/acme/revision/1.0.0.tar.gz";
    let download = send(
        &setup.site,
        "overwrite",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(response_bytes(download).await, first);
}

#[tokio::test]
async fn proxy_retries_after_failed_indexing_and_serves_real_archive() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let upstream = format!("{origin}/repositories/{STORAGE}/hosted");
    let setup = setup_with_app_url(Some(&upstream), &origin).await;
    let _guard = DB_LOCK.lock().await;
    let archive = collection_bytes("acme", "retry", "1.0.0", json!({}));
    let publish = publish_collection(&setup, "hosted", &archive, None, false).await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);

    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    sqlx::query(
        "CREATE OR REPLACE FUNCTION pkgly_test_fail_ansible_proxy_index() RETURNS trigger \
         LANGUAGE plpgsql AS $$ BEGIN \
           IF NEW.version = '1.0.0' \
              AND NEW.extra->'extra'->>'kind' = 'collection' \
              AND NEW.extra->'extra'->>'name' = 'retry' THEN \
             RAISE EXCEPTION 'forced proxy index failure'; \
           END IF; \
           RETURN NEW; \
         END $$",
    )
    .execute(&setup._db.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE CONSTRAINT TRIGGER pkgly_test_fail_ansible_proxy_index_trigger \
         AFTER INSERT OR UPDATE ON project_versions DEFERRABLE INITIALLY DEFERRED \
         FOR EACH ROW EXECUTE FUNCTION pkgly_test_fail_ansible_proxy_index()",
    )
    .execute(&setup._db.pool)
    .await
    .unwrap();

    let download_path = "api/v3/collections/artifacts/acme/retry/1.0.0.tar.gz";
    let first = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let mut tasks = Vec::new();
    for _ in 0..3 {
        let site = setup.site.clone();
        tasks.push(tokio::spawn(async move {
            send(
                &site,
                "proxy",
                Method::GET,
                download_path,
                None,
                RepositoryAuthentication::NoIdentification,
                &[],
                Vec::new(),
            )
            .await
            .status()
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    let proxy_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "proxy".to_string()));
    let proxy_repo = setup
        .site
        .get_repository_from_names(&proxy_names)
        .await
        .unwrap()
        .unwrap();
    let cache_path = "ansible-proxy-cache/collections/acme/retry/acme-retry-1.0.0.tar.gz";
    assert!(
        proxy_repo
            .get_storage()
            .file_exists(proxy_repo.id(), &StoragePath::from(cache_path))
            .await
            .unwrap()
    );
    let indexed_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM package_files \
         WHERE repository_id=$1 AND deleted_at IS NULL \
           AND LOWER(path)=LOWER($2)",
    )
    .bind(proxy_repo.id())
    .bind(cache_path)
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(indexed_before, 0);
    let versions_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_versions WHERE repository_id=$1")
            .bind(proxy_repo.id())
            .fetch_one(&setup._db.pool)
            .await
            .unwrap();
    assert_eq!(versions_before, 0);

    sqlx::query("DROP TRIGGER pkgly_test_fail_ansible_proxy_index_trigger ON project_versions")
        .execute(&setup._db.pool)
        .await
        .unwrap();

    let second = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(response_bytes(second).await, archive);
    let indexed_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM package_files \
         WHERE repository_id=$1 AND deleted_at IS NULL \
           AND LOWER(path)=LOWER($2)",
    )
    .bind(proxy_repo.id())
    .bind(cache_path)
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(indexed_after, 1);
    let versions_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_versions WHERE repository_id=$1")
            .bind(proxy_repo.id())
            .fetch_one(&setup._db.pool)
            .await
            .unwrap();
    assert_eq!(versions_after, 1);

    let mut reads = Vec::new();
    for _ in 0..3 {
        let site = setup.site.clone();
        reads.push(tokio::spawn(async move {
            let response = send(
                &site,
                "proxy",
                Method::GET,
                download_path,
                None,
                RepositoryAuthentication::NoIdentification,
                &[],
                Vec::new(),
            )
            .await;
            let status = response.status();
            let bytes = response_bytes(response).await;
            (status, bytes)
        }));
    }
    for task in reads {
        let (status, bytes) = task.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, archive);
    }

    sqlx::query("DELETE FROM package_files WHERE repository_id=$1")
        .bind(proxy_repo.id())
        .execute(&setup._db.pool)
        .await
        .unwrap();
    let repaired_index = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(repaired_index.status(), StatusCode::OK);
    assert_eq!(response_bytes(repaired_index).await, archive);
    let indexed_repaired: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM package_files WHERE repository_id=$1 AND deleted_at IS NULL",
    )
    .bind(proxy_repo.id())
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(indexed_repaired, 1);

    proxy_repo
        .get_storage()
        .save_file(
            proxy_repo.id(),
            FileContent::Content(b"truncated".to_vec()),
            &StoragePath::from(cache_path),
        )
        .await
        .unwrap();
    let repaired_file = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(repaired_file.status(), StatusCode::OK);
    assert_eq!(response_bytes(repaired_file).await, archive);
    let StorageFile::File { content, .. } = proxy_repo
        .get_storage()
        .open_file(proxy_repo.id(), &StoragePath::from(cache_path))
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected repaired cache object");
    };
    assert_eq!(content.read_to_vec(archive.len()).await.unwrap(), archive);
    upstream_task.abort();
}
#[tokio::test]
async fn proxy_rejects_artifact_on_other_route_than_supplying_metadata() {
    let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_a = format!("http://{}", listener_a.local_addr().unwrap());
    let origin_b = format!("http://{}", listener_b.local_addr().unwrap());
    let routes = vec![
        format!("{origin_a}/repositories/{STORAGE}/hosted"),
        format!("{origin_b}/repositories/{STORAGE}/hosted"),
    ];
    let setup = setup_with_proxy_routes(&routes, &origin_b).await;
    let _guard = DB_LOCK.lock().await;
    let archive = collection_bytes("acme", "twoorigin", "1.0.0", json!({}));
    let publish = publish_collection(&setup, "hosted", &archive, None, false).await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);

    let app_a = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let app_b = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let task_a = tokio::spawn(async move {
        let _ = axum::serve(listener_a, app_a).await;
    });
    let task_b = tokio::spawn(async move {
        let _ = axum::serve(listener_b, app_b).await;
    });

    let download_path = "api/v3/collections/artifacts/acme/twoorigin/1.0.0.tar.gz";
    let response = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    let proxy_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "proxy".to_string()));
    let proxy_repo = setup
        .site
        .get_repository_from_names(&proxy_names)
        .await
        .unwrap()
        .unwrap();
    let cache_path = "ansible-proxy-cache/collections/acme/twoorigin/acme-twoorigin-1.0.0.tar.gz";
    assert!(
        !proxy_repo
            .get_storage()
            .file_exists(proxy_repo.id(), &StoragePath::from(cache_path))
            .await
            .unwrap()
    );
    let indexed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM package_files WHERE repository_id=$1")
            .bind(proxy_repo.id())
            .fetch_one(&setup._db.pool)
            .await
            .unwrap();
    assert_eq!(indexed, 0);
    task_a.abort();
    task_b.abort();
}

#[tokio::test]
async fn proxy_falls_back_past_empty_hosted_route_with_real_router() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let empty_route = format!("{origin}/repositories/{STORAGE}/overwrite");
    let hosted_route = format!("{origin}/repositories/{STORAGE}/hosted");
    let setup = setup_with_proxy_routes(&[empty_route, hosted_route], &origin).await;
    let _guard = DB_LOCK.lock().await;
    let archive = collection_bytes("acme", "fallback", "1.0.0", json!({}));
    let publish = publish_collection(&setup, "hosted", &archive, None, false).await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);

    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let download_path = "api/v3/collections/artifacts/acme/fallback/1.0.0.tar.gz";
    let response = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_bytes(response).await, archive);

    let proxy_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "proxy".to_string()));
    let proxy_repo = setup
        .site
        .get_repository_from_names(&proxy_names)
        .await
        .unwrap()
        .unwrap();
    let cache_path = "ansible-proxy-cache/collections/acme/fallback/acme-fallback-1.0.0.tar.gz";
    assert!(
        proxy_repo
            .get_storage()
            .file_exists(proxy_repo.id(), &StoragePath::from(cache_path))
            .await
            .unwrap()
    );
    task.abort();
}

#[tokio::test]
async fn hosted_first_publish_does_not_overwrite_existing_storage_object() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "hosted".to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    let canonical = "collections/acme/occupied/acme-occupied-1.0.0.tar.gz";
    repository
        .get_storage()
        .save_file(
            repository.id(),
            FileContent::Content(b"prior-state-bytes".to_vec()),
            &StoragePath::from(canonical),
        )
        .await
        .unwrap();

    let archive = collection_bytes("acme", "occupied", "1.0.0", json!({}));
    let response = publish_collection(&setup, "hosted", &archive, None, false).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let path = hosted_version_path_for(&setup, "hosted", "acme", "occupied", "1.0.0").await;
    assert_ne!(path, canonical);
    assert!(path.starts_with("collections/acme/occupied/revisions/"));
    let StorageFile::File { content, .. } = repository
        .get_storage()
        .open_file(repository.id(), &StoragePath::from(canonical))
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected prior object");
    };
    assert_eq!(content.read_to_vec(17).await.unwrap(), b"prior-state-bytes");

    let download_path = "api/v3/collections/artifacts/acme/occupied/1.0.0.tar.gz";
    let download = send(
        &setup.site,
        "hosted",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(response_bytes(download).await, archive);
}
#[tokio::test]
async fn hosted_and_proxy_collection_pagination_links_are_root_relative() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let upstream = format!("{origin}/repositories/{STORAGE}/hosted");
    let setup = setup_with_app_url(Some(&upstream), &origin).await;
    let _guard = DB_LOCK.lock().await;
    for version in ["1.0.0", "1.0.1", "1.0.2"] {
        let archive = collection_bytes("acme", "paged", version, json!({}));
        let response = publish_collection(&setup, "hosted", &archive, None, false).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }
    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fn follow_link(link: &str, repo: &str) -> (String, Option<String>) {
        let prefix = format!("/repositories/{STORAGE}/{repo}/");
        let rest = link
            .strip_prefix(&prefix)
            .unwrap_or_else(|| panic!("expected root-relative local link, got {link}"));
        match rest.split_once('?') {
            Some((path, query)) => (path.to_string(), Some(query.to_string())),
            None => (rest.to_string(), None),
        }
    }

    for repo in ["hosted", "proxy"] {
        let path = "api/v3/collections/acme/paged/versions/";
        let first = send(
            &setup.site,
            repo,
            Method::GET,
            path,
            Some("limit=2"),
            RepositoryAuthentication::NoIdentification,
            &[],
            Vec::new(),
        )
        .await;
        assert_eq!(first.status(), StatusCode::OK);
        let first = json_body(first).await;
        let first_versions: Vec<&str> = first["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["version"].as_str().unwrap())
            .collect();
        assert_eq!(first_versions, vec!["1.0.2", "1.0.1"]);
        assert_eq!(
            first["links"]["first"],
            format!("/repositories/{STORAGE}/{repo}/{path}?limit=2&offset=0")
        );
        let next = first["links"]["next"].as_str().unwrap().to_string();
        assert_eq!(
            next,
            format!("/repositories/{STORAGE}/{repo}/{path}?limit=2&offset=2")
        );
        let (next_path, next_query) = follow_link(&next, repo);
        let second = send(
            &setup.site,
            repo,
            Method::GET,
            &next_path,
            next_query.as_deref(),
            RepositoryAuthentication::NoIdentification,
            &[],
            Vec::new(),
        )
        .await;
        assert_eq!(second.status(), StatusCode::OK);
        let second = json_body(second).await;
        let second_versions: Vec<&str> = second["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["version"].as_str().unwrap())
            .collect();
        assert_eq!(second_versions, vec!["1.0.0"]);
        assert_eq!(
            second["links"]["previous"],
            format!("/repositories/{STORAGE}/{repo}/{path}?limit=2&offset=0")
        );
        assert!(second["links"]["next"].is_null());
    }
    task.abort();
}
async fn streamed_role_put(
    setup: &TestSetup,
    path: &str,
    limit: crate::app::config::MaxUpload,
    chunks: Vec<Vec<u8>>,
) -> Response {
    let stream = futures::stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<_, std::io::Error>(bytes::Bytes::from(chunk))),
    );
    let mut request = http::Request::builder()
        .method(Method::PUT)
        .uri(format!("/repositories/{STORAGE}/hosted/{path}"))
        .header("host", "pkgly.test")
        .body(Body::from_stream(stream))
        .expect("request builds");
    request.extensions_mut().insert(limit);
    handle_repo_request_core(
        setup.site.clone(),
        RepoRequestPath {
            storage: STORAGE.into(),
            repository: "hosted".into(),
            path: Some(StoragePath::from(path)),
            docker_scope: None,
        },
        None,
        setup.auth.clone(),
        request,
    )
    .await
    .expect("request handled")
}

#[tokio::test]
async fn streamed_role_put_enforces_small_max_upload_without_content_length() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let role = role_bytes("acme", "limited");
    assert!(role.len() > 64);
    let path = "roles/acme/limited/1.0.0.tar.gz";
    let split = role.len() / 2;
    let chunks = vec![role[..split].to_vec(), role[split..].to_vec()];
    let response = streamed_role_put(
        &setup,
        path,
        crate::app::config::MaxUpload::from(64usize),
        chunks,
    )
    .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let hosted_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "hosted".to_string()));
    let repository = setup
        .site
        .get_repository_from_names(&hosted_names)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !repository
            .get_storage()
            .file_exists(repository.id(), &StoragePath::from(path))
            .await
            .unwrap()
    );
    let versions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_versions WHERE repository_id=$1")
            .bind(repository.id())
            .fetch_one(&setup._db.pool)
            .await
            .unwrap();
    assert_eq!(versions, 0);

    let split = role.len() / 2;
    let chunks = vec![role[..split].to_vec(), role[split..].to_vec()];
    let response = streamed_role_put(
        &setup,
        path,
        crate::app::config::MaxUpload::from(role.len() + 1024),
        chunks,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let download = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/artifacts/acme/limited/1.0.0.tar.gz",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(response_bytes(download).await, role);
}
#[tokio::test]
async fn proxy_role_search_falls_through_empty_route_and_rewrites_pagination_locally() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let empty_route = format!("{origin}/repositories/{STORAGE}/overwrite");
    let hosted_route = format!("{origin}/repositories/{STORAGE}/hosted");
    let setup = setup_with_proxy_routes(&[empty_route, hosted_route], &origin).await;
    let _guard = DB_LOCK.lock().await;
    for name in ["alpha", "beta"] {
        let response = send(
            &setup.site,
            "hosted",
            Method::PUT,
            &format!("roles/acme/{name}/1.0.0.tar.gz"),
            None,
            setup.auth.clone(),
            &[],
            role_bytes("acme", name),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let first = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&page_size=1"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first = json_body(first).await;
    assert_eq!(first["results"].as_array().unwrap().len(), 1);
    assert_eq!(first["results"][0]["name"], "alpha");
    assert!(first["results"][0].get("github_user").is_none());
    let next = first["next_link"].as_str().unwrap().to_string();
    assert_eq!(
        next,
        "/repositories/ansible-storage/proxy/api/v1/roles/?owner__username=acme&page=2&page_size=1"
    );
    let (next_path, next_query) = next
        .strip_prefix("/repositories/ansible-storage/proxy/")
        .map(|rest| match rest.split_once('?') {
            Some((path, query)) => (path.to_string(), Some(query.to_string())),
            None => (rest.to_string(), None),
        })
        .expect("local root-relative role search link");
    let second = send(
        &setup.site,
        "proxy",
        Method::GET,
        &next_path,
        next_query.as_deref(),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    let second = json_body(second).await;
    assert_eq!(second["results"].as_array().unwrap().len(), 1);
    assert_eq!(second["results"][0]["name"], "beta");
    assert_eq!(
        second["previous_link"],
        "/repositories/ansible-storage/proxy/api/v1/roles/?owner__username=acme&page=1&page_size=1"
    );
    assert!(second["next_link"].is_null());

    let versions = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/acme.alpha/versions/",
        Some("page_size=50"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(versions.status(), StatusCode::OK);
    let versions = json_body(versions).await;
    assert_eq!(versions["results"][0]["name"], "1.0.0");
    assert_eq!(
        versions["results"][0]["download_url"],
        format!(
            "{origin}/repositories/{STORAGE}/proxy/api/v1/roles/artifacts/acme/alpha/1.0.0.tar.gz"
        )
    );
    task.abort();
}
#[tokio::test]
async fn proxy_rejects_changed_repair_for_active_cache_digest() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let upstream = format!("{origin}/repositories/{STORAGE}/overwrite");
    let setup = setup_with_app_url(Some(&upstream), &origin).await;
    let _guard = DB_LOCK.lock().await;
    let first_archive = collection_bytes("acme", "repair", "1.0.0", json!({}));
    let publish = publish_collection(&setup, "overwrite", &first_archive, None, false).await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);
    let first_sha = sha256_hex(&first_archive);
    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let download_path = "api/v3/collections/artifacts/acme/repair/1.0.0.tar.gz";
    let warm = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(warm.status(), StatusCode::OK);
    assert_eq!(response_bytes(warm).await, first_archive);

    let changed_archive =
        collection_bytes("acme", "repair", "1.0.0", json!({"acme.extra": ">=1.0.0"}));
    let changed_sha = sha256_hex(&changed_archive);
    assert_ne!(changed_sha, first_sha);
    let overwrite = publish_collection(&setup, "overwrite", &changed_archive, None, false).await;
    assert_eq!(overwrite.status(), StatusCode::OK);

    let proxy_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "proxy".to_string()));
    let proxy_repo = setup
        .site
        .get_repository_from_names(&proxy_names)
        .await
        .unwrap()
        .unwrap();
    if let Some(stream) = proxy_repo
        .get_storage()
        .stream_directory(
            proxy_repo.id(),
            &StoragePath::from("ansible-proxy-cache/metadata/"),
        )
        .await
        .unwrap()
    {
        let entries = collect_directory_stream(stream).await.unwrap();
        for entry in entries {
            proxy_repo
                .get_storage()
                .delete_file(
                    proxy_repo.id(),
                    &StoragePath::from(format!("ansible-proxy-cache/metadata/{}", entry.name())),
                )
                .await
                .unwrap();
        }
    }

    let cache_path = "ansible-proxy-cache/collections/acme/repair/acme-repair-1.0.0.tar.gz";
    proxy_repo
        .get_storage()
        .save_file(
            proxy_repo.id(),
            FileContent::Content(b"corrupt".to_vec()),
            &StoragePath::from(cache_path),
        )
        .await
        .unwrap();

    let rejected = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::BAD_GATEWAY);
    let StorageFile::File { content, .. } = proxy_repo
        .get_storage()
        .open_file(proxy_repo.id(), &StoragePath::from(cache_path))
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected corrupt cache object to remain");
    };
    assert_eq!(content.read_to_vec(7).await.unwrap(), b"corrupt");
    let committed_digest: String = sqlx::query_scalar(
        "SELECT content_digest FROM package_files \
         WHERE repository_id=$1 AND deleted_at IS NULL AND LOWER(path)=LOWER($2)",
    )
    .bind(proxy_repo.id())
    .bind(cache_path)
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(committed_digest, format!("sha256:{first_sha}"));

    sqlx::query("UPDATE package_files SET content_digest=NULL WHERE repository_id=$1")
        .bind(proxy_repo.id())
        .execute(&setup._db.pool)
        .await
        .unwrap();
    let retried = send(
        &setup.site,
        "proxy",
        Method::GET,
        download_path,
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(retried.status(), StatusCode::OK);
    assert_eq!(response_bytes(retried).await, changed_archive);
    let repaired_digest: String = sqlx::query_scalar(
        "SELECT content_digest FROM package_files \
         WHERE repository_id=$1 AND deleted_at IS NULL AND LOWER(path)=LOWER($2)",
    )
    .bind(proxy_repo.id())
    .bind(cache_path)
    .fetch_one(&setup._db.pool)
    .await
    .unwrap();
    assert_eq!(repaired_digest, format!("sha256:{changed_sha}"));
    task.abort();
}

#[tokio::test]
async fn hosted_publish_accepts_case_insensitive_multipart_content_type() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    let archive = collection_bytes("acme", "mixedcase", "1.0.0", json!({}));
    let boundary = "mixedcaseboundary";
    let body = multipart_body(boundary, &archive, None, false);
    let content_type = format!("Multipart/Form-Data; boundary={boundary}");
    let response = send(
        &setup.site,
        "hosted",
        Method::POST,
        "api/v3/artifacts/collections/",
        None,
        setup.auth.clone(),
        &[("content-type", &content_type)],
        body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn hosted_role_search_filters_exact_owner_and_name_without_wildcard_collisions() {
    let setup = setup(None).await;
    let _guard = DB_LOCK.lock().await;
    for (owner, name, version) in [
        ("acme_ops", "web_app", "1.0.0"),
        ("acme_ops", "web_app", "1.1.0"),
        ("acmexops", "webxapp", "1.0.0"),
        ("acme_ops", "db_app", "2.0.0"),
    ] {
        let response = send(
            &setup.site,
            "hosted",
            Method::PUT,
            &format!("roles/{owner}/{name}/{version}.tar.gz"),
            None,
            setup.auth.clone(),
            &[],
            role_bytes(owner, name),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    let by_owner = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=ACME_OPS"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(by_owner.status(), StatusCode::OK);
    let by_owner = json_body(by_owner).await;
    let results = by_owner["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["name"], "db_app");
    assert_eq!(results[1]["name"], "web_app");
    assert_eq!(
        results[1]["summary_fields"]["versions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let exact = send(
        &setup.site,
        "hosted",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme_ops&name=web_app"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(exact.status(), StatusCode::OK);
    let exact = json_body(exact).await;
    let exact_results = exact["results"].as_array().unwrap();
    assert_eq!(exact_results.len(), 1);
    assert_eq!(exact_results[0]["username"], "acme_ops");
    assert_eq!(exact_results[0]["name"], "web_app");
}

#[tokio::test]
async fn proxy_multi_route_keeps_stale_cache_when_primary_errors_and_secondary_misses() {
    let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_addr = primary_listener.local_addr().unwrap();
    let primary_origin = format!("http://{primary_addr}");

    let secondary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secondary_addr = secondary_listener.local_addr().unwrap();
    let secondary_origin = format!("http://{secondary_addr}");

    let route1 = format!("{primary_origin}/repositories/{STORAGE}/hosted");
    let route2 = format!("{secondary_origin}/repositories/{STORAGE}/overwrite");
    let setup = setup_with_proxy_routes_and_ttl(&[route1, route2], &primary_origin, 0).await;
    let _guard = DB_LOCK.lock().await;

    let archive = collection_bytes("acme", "stale", "1.0.0", json!({}));
    let boundary = "staleboundary";
    let body = multipart_body(boundary, &archive, None, false);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let publish = send(
        &setup.site,
        "hosted",
        Method::POST,
        "api/v3/artifacts/collections/",
        None,
        setup.auth.clone(),
        &[("content-type", &content_type)],
        body,
    )
    .await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);
    let role_put = send(
        &setup.site,
        "hosted",
        Method::PUT,
        "roles/acme/stalerole/1.0.0.tar.gz",
        None,
        setup.auth.clone(),
        &[],
        role_bytes("acme", "stalerole"),
    )
    .await;
    assert_eq!(role_put.status(), StatusCode::CREATED);

    let primary_app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let secondary_app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let primary_task = tokio::spawn(async move {
        let _ = axum::serve(primary_listener, primary_app).await;
    });
    let secondary_task = tokio::spawn(async move {
        let _ = axum::serve(secondary_listener, secondary_app).await;
    });

    // Warm metadata caches via route 1 (with TTL=0 so subsequent requests treat them as stale).
    assert_eq!(
        send(
            &setup.site,
            "proxy",
            Method::GET,
            "api/v3/collections/acme/stale/",
            None,
            RepositoryAuthentication::NoIdentification,
            &[],
            Vec::new(),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(
            &setup.site,
            "proxy",
            Method::GET,
            "api/v1/roles/",
            Some("owner__username=acme&name=stalerole"),
            RepositoryAuthentication::NoIdentification,
            &[],
            Vec::new(),
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Take primary route offline while secondary route stays up and returns 404 / empty results.
    primary_task.abort();
    let _ = primary_task.await;

    let stale_info = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/acme/stale/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(stale_info.status(), StatusCode::OK);
    let stale_info = json_body(stale_info).await;
    assert_eq!(stale_info["highest_version"]["version"], "1.0.0");

    let stale_roles = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&name=stalerole"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(stale_roles.status(), StatusCode::OK);
    let stale_roles = json_body(stale_roles).await;
    assert_eq!(stale_roles["results"].as_array().unwrap().len(), 1);
    assert_eq!(stale_roles["results"][0]["id"], "acme.stalerole");

    secondary_task.abort();
}

#[tokio::test]
async fn proxy_serves_cached_collection_and_role_when_upstream_is_unavailable() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let upstream_route = format!("{origin}/repositories/{STORAGE}/hosted");
    let setup = setup_with_proxy_routes_and_ttl(&[upstream_route], &origin, 0).await;
    let _guard = DB_LOCK.lock().await;

    let collection_archive =
        collection_bytes("acme", "offline", "1.0.0", json!({"acme.dep": ">=1.0.0"}));
    let boundary = "offlineboundary";
    let body = multipart_body(boundary, &collection_archive, None, false);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let publish = send(
        &setup.site,
        "hosted",
        Method::POST,
        "api/v3/artifacts/collections/",
        None,
        setup.auth.clone(),
        &[("content-type", &content_type)],
        body,
    )
    .await;
    assert_eq!(publish.status(), StatusCode::ACCEPTED);

    let role_archive = role_bytes("acme", "offline_role");
    let role_put = send(
        &setup.site,
        "hosted",
        Method::PUT,
        "roles/acme/offline_role/1.0.0.tar.gz",
        None,
        setup.auth.clone(),
        &[],
        role_archive.clone(),
    )
    .await;
    assert_eq!(role_put.status(), StatusCode::CREATED);

    let app = crate::app::routes::build_app_router(
        setup.site.clone(),
        crate::app::config::MaxUpload::default(),
        false,
    );
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Download both collection and role artifacts through proxy so both are cached.
    let dl_col = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/artifacts/acme/offline/1.0.0.tar.gz",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(dl_col.status(), StatusCode::OK);
    assert_eq!(response_bytes(dl_col).await, collection_archive);

    let dl_role = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/artifacts/acme/offline_role/1.0.0.tar.gz",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(dl_role.status(), StatusCode::OK);
    assert_eq!(response_bytes(dl_role).await, role_archive);

    // Take upstream completely offline AND wipe all metadata cache files so fallback must use cached catalog.
    upstream_task.abort();
    let _ = upstream_task.await;
    let proxy_names =
        crate::app::RepositoryStorageName::from((STORAGE.to_string(), "proxy".to_string()));
    let proxy_repo = setup
        .site
        .get_repository_from_names(&proxy_names)
        .await
        .unwrap()
        .unwrap();
    if let Some(stream) = proxy_repo
        .get_storage()
        .stream_directory(
            proxy_repo.id(),
            &StoragePath::from("ansible-proxy-cache/metadata/"),
        )
        .await
        .unwrap()
    {
        let entries = collect_directory_stream(stream).await.unwrap();
        for entry in entries {
            proxy_repo
                .get_storage()
                .delete_file(
                    proxy_repo.id(),
                    &StoragePath::from(format!("ansible-proxy-cache/metadata/{}", entry.name())),
                )
                .await
                .unwrap();
        }
    }

    // Collection discovery/info/versions/version/artifact all succeed offline.
    let col_info = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/acme/offline/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(col_info.status(), StatusCode::OK);
    let col_info = json_body(col_info).await;
    assert_eq!(col_info["highest_version"]["version"], "1.0.0");

    let col_versions = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/acme/offline/versions/",
        Some("limit=50"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(col_versions.status(), StatusCode::OK);
    let col_versions = json_body(col_versions).await;
    assert_eq!(col_versions["data"][0]["version"], "1.0.0");

    let col_version = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/acme/offline/versions/1.0.0/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(col_version.status(), StatusCode::OK);
    let col_version = json_body(col_version).await;
    assert_eq!(
        col_version["metadata"]["dependencies"]["acme.dep"],
        ">=1.0.0"
    );
    assert_eq!(
        col_version["download_url"],
        format!(
            "{origin}/repositories/{STORAGE}/proxy/api/v3/collections/artifacts/acme/offline/1.0.0.tar.gz"
        )
    );

    let offline_col_dl = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/artifacts/acme/offline/1.0.0.tar.gz",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(offline_col_dl.status(), StatusCode::OK);
    assert_eq!(response_bytes(offline_col_dl).await, collection_archive);

    // Role search/versions/artifact all succeed offline.
    let role_search = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&name=offline_role"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(role_search.status(), StatusCode::OK);
    let role_search = json_body(role_search).await;
    assert_eq!(role_search["results"][0]["id"], "acme.offline_role");

    let role_versions = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/acme.offline_role/versions/",
        Some("page_size=50"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(role_versions.status(), StatusCode::OK);
    let role_versions = json_body(role_versions).await;
    assert_eq!(role_versions["results"][0]["name"], "1.0.0");
    assert_eq!(
        role_versions["results"][0]["download_url"],
        format!(
            "{origin}/repositories/{STORAGE}/proxy/api/v1/roles/artifacts/acme/offline_role/1.0.0.tar.gz"
        )
    );

    let offline_role_dl = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/artifacts/acme/offline_role/1.0.0.tar.gz",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(offline_role_dl.status(), StatusCode::OK);
    assert_eq!(response_bytes(offline_role_dl).await, role_archive);

    // Uncached collection and role still report upstream unavailable instead of false 404/empty.
    let missing_col = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v3/collections/acme/uncached/",
        None,
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(missing_col.status(), StatusCode::SERVICE_UNAVAILABLE);

    let missing_role = send(
        &setup.site,
        "proxy",
        Method::GET,
        "api/v1/roles/",
        Some("owner__username=acme&name=uncached_role"),
        RepositoryAuthentication::NoIdentification,
        &[],
        Vec::new(),
    )
    .await;
    assert_eq!(missing_role.status(), StatusCode::SERVICE_UNAVAILABLE);
}
