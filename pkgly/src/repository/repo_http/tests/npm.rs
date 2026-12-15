#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use super::*;
use crate::repository::{NewRepository, RepositoryAuthConfigType, npm::NPMRegistryConfigType};
use nr_core::database::entities::user::{
    UserSafeData,
    auth_token::{AuthToken, NewAuthToken},
};
use nr_core::user::scopes::NRScope;
use serde_json::json;

async fn npm_site(db: &TestDb, root: &std::path::Path) -> Pkgly {
    npm_site_with_upstream(db, root, "http://127.0.0.1:9").await
}

async fn npm_site_with_upstream(db: &TestDb, root: &std::path::Path, upstream: &str) -> Pkgly {
    npm_site_with_proxy_config(db, root, json!({"routes":[{"url":upstream}]})).await
}

async fn npm_site_with_proxy_config(
    db: &TestDb,
    root: &std::path::Path,
    proxy_config: serde_json::Value,
) -> Pkgly {
    let storage = NewDBStorage::new(
        "Local".into(),
        StorageName::new("npm-test".into()).unwrap(),
        json!({"type":"Local","settings":{"path":root.join("files")}}),
    )
    .insert(&db.pool)
    .await
    .unwrap()
    .unwrap();
    for (name, visibility, enabled) in [
        ("public", "Public", false),
        ("protected", "Public", true),
        ("private", "Private", false),
        ("hidden", "Hidden", false),
        ("proxy-protected", "Public", true),
        ("proxy-private", "Private", false),
    ] {
        let id = NewRepository {
            name: name.into(),
            uuid: Uuid::new_v4(),
            repository_type: "npm".into(),
            configs: ahash::HashMap::from_iter([
                (
                    NPMRegistryConfigType::get_type_static().into(),
                    if name.starts_with("proxy-") {
                        json!({"type":"Proxy","config":proxy_config.clone()})
                    } else {
                        json!({"type":"Hosted"})
                    },
                ),
                (
                    RepositoryAuthConfigType::get_type_static().into(),
                    json!({"enabled":enabled}),
                ),
            ]),
        }
        .insert(storage.id, &db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE repositories SET visibility = $2 WHERE id = $1")
            .bind(id.id)
            .bind(visibility)
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO projects (repository_id, key, name, path, npm_dist_tags) VALUES ($1, 'demo', 'demo', 'demo', '{}')")
            .bind(id.id).execute(&db.pool).await.unwrap();
    }
    let target: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='private'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    for (name, enabled, publish_to) in [
        ("virtual", false, Some(target)),
        ("virtual-protected", true, Some(target)),
        ("virtual-private", false, Some(target)),
        ("virtual-no-target", false, None),
    ] {
        NewRepository { name:name.into(), uuid:Uuid::new_v4(), repository_type:"npm".into(),
            configs:ahash::HashMap::from_iter([
                (NPMRegistryConfigType::get_type_static().into(), json!({"type":"Virtual","config":{
                    "member_repositories":[{"repository_id":target,"repository_name":"private"}],"publish_to":publish_to}})),
                (RepositoryAuthConfigType::get_type_static().into(), json!({"enabled":enabled})),
            ])}.insert(storage.id,&db.pool).await.unwrap();
    }
    sqlx::query("UPDATE repositories SET visibility='Private' WHERE name='virtual-private'")
        .execute(&db.pool)
        .await
        .unwrap();
    Pkgly::new(
        Mode::Debug,
        SiteSetting::default(),
        SecuritySettings::default(),
        SessionManagerConfig {
            database_location: root.join("sessions.redb"),
            ..Default::default()
        },
        StagingConfig {
            staging_dir: root.join("staging"),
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
        Some(root.join("files")),
    )
    .await
    .unwrap()
}

async fn npm_user(pool: &PgPool, name: &str, actions: Vec<RepositoryActions>) -> UserSafeData {
    NewUserRequest {
        name: name.into(),
        username: Username::new(name.into()).unwrap(),
        email: None,
        password: None,
        permissions: Some(InitialUserPermissions {
            default_repository_actions: actions,
            ..Default::default()
        }),
    }
    .insert(pool)
    .await
    .unwrap()
    .into()
}

async fn token_auth(
    pool: &PgPool,
    user: UserSafeData,
    scopes: Vec<NRScope>,
) -> RepositoryAuthentication {
    let (_, raw) = NewAuthToken {
        user_id: user.id,
        scopes,
        source: "test".into(),
        ..Default::default()
    }
    .insert(pool)
    .await
    .unwrap();
    let token = AuthToken::get_by_token(&raw, pool).await.unwrap().unwrap();
    RepositoryAuthentication::AuthToken(token, user)
}

async fn npm_request(
    site: &Pkgly,
    repo: &str,
    path: &str,
    method: Method,
    auth: RepositoryAuthentication,
) -> Response {
    let request = http::Request::builder()
        .method(method)
        .uri(format!("/repositories/npm-test/{repo}/{path}"))
        .header(
            "npm-command",
            if path == "demo-publish" {
                "publish"
            } else {
                "deprecate"
            },
        )
        .body(Body::from("{}"))
        .unwrap();
    handle_repo_request_core(
        site.clone(),
        RepoRequestPath {
            storage: "npm-test".into(),
            repository: repo.into(),
            path: Some(StoragePath::from(path)),
            docker_scope: None,
        },
        None,
        auth,
        request,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn npm_existing_reads_keep_upstream_authorization_policy() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let no_read = npm_user(&db.pool, "npm-existing-reader", vec![]).await;
    let reader = npm_user(
        &db.pool,
        "npm-existing-proxy-reader",
        vec![RepositoryActions::Read],
    )
    .await;
    let identities = [
        RepositoryAuthentication::Basic(None, no_read.clone()),
        token_auth(&db.pool, no_read, vec![NRScope::WriteRepository]).await,
    ];
    let proxy_identities = [
        (
            token_auth(&db.pool, reader.clone(), vec![NRScope::ReadRepository]).await,
            true,
        ),
        (
            token_auth(&db.pool, reader, vec![NRScope::WriteRepository]).await,
            false,
        ),
    ];
    for path in ["demo", "demo/1.0.0", "demo/-/demo-1.0.0.tgz"] {
        for method in [Method::GET, Method::HEAD] {
            for auth in &identities {
                let response =
                    npm_request(&site, "protected", path, method.clone(), auth.clone()).await;
                assert!(
                    !matches!(response.status().as_u16(), 401 | 403),
                    "authenticated hosted {method} {path}: {}",
                    response.status()
                );
            }
            for repo in ["private", "hidden"] {
                let response = npm_request(
                    &site,
                    repo,
                    path,
                    method.clone(),
                    RepositoryAuthentication::NoIdentification,
                )
                .await;
                assert!(
                    !matches!(response.status().as_u16(), 401 | 403),
                    "existing hosted {repo} {method} {path}: {}",
                    response.status()
                );
            }
            for (auth, allowed) in &proxy_identities {
                let response =
                    npm_request(&site, "proxy-private", path, method.clone(), auth.clone()).await;
                assert_eq!(
                    !matches!(response.status().as_u16(), 401 | 403),
                    *allowed,
                    "upstream proxy read {method} {path}: {}",
                    response.status()
                );
            }
        }
    }
}

#[tokio::test]
async fn npm_protected_tag_reads_require_user_permission_and_token_scope() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let reader = npm_user(&db.pool, "npm-tag-reader", vec![RepositoryActions::Read]).await;
    let denied = npm_user(&db.pool, "npm-tag-denied", vec![]).await;
    let allowed = [
        RepositoryAuthentication::Basic(None, reader.clone()),
        token_auth(&db.pool, reader.clone(), vec![NRScope::ReadRepository]).await,
    ];
    let rejected = [
        RepositoryAuthentication::NoIdentification,
        RepositoryAuthentication::Basic(None, denied.clone()),
        token_auth(&db.pool, reader, vec![NRScope::WriteRepository]).await,
        token_auth(&db.pool, denied, vec![NRScope::ReadRepository]).await,
    ];
    for repo in [
        "protected",
        "private",
        "hidden",
        "proxy-private",
        "virtual-private",
    ] {
        for path in ["-/package/demo/dist-tags", "-/package/demo/dist-tags/beta"] {
            for method in [Method::GET, Method::HEAD] {
                for auth in &rejected {
                    let response =
                        npm_request(&site, repo, path, method.clone(), auth.clone()).await;
                    assert!(
                        matches!(response.status().as_u16(), 401 | 403),
                        "{repo} {method} {path}: {}",
                        response.status()
                    );
                }
                for auth in &allowed {
                    let response =
                        npm_request(&site, repo, path, method.clone(), auth.clone()).await;
                    assert!(
                        !matches!(response.status().as_u16(), 401 | 403),
                        "authorized {repo} {method} {path}: {}",
                        response.status()
                    );
                }
            }
        }
    }
    for method in [Method::GET, Method::HEAD] {
        assert_eq!(
            npm_request(
                &site,
                "public",
                "-/package/demo/dist-tags",
                method,
                RepositoryAuthentication::NoIdentification
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn npm_tag_changes_require_write_without_requiring_read_permission() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let writer = npm_user(&db.pool, "npm-tag-writer", vec![RepositoryActions::Write]).await;
    let auth = token_auth(&db.pool, writer, vec![NRScope::WriteRepository]).await;
    sqlx::query("INSERT INTO project_versions (project_id,repository_id,version,release_type,path,extra) SELECT id,repository_id,'1.0.0','stable','demo/1.0.0','{\"extra\":{}}' FROM projects WHERE key='demo'").execute(&db.pool).await.unwrap();
    for (method, body) in [(Method::PUT, "\"1.0.0\""), (Method::DELETE, "")] {
        let request = http::Request::builder()
            .method(method.clone())
            .uri("/repositories/npm-test/protected/-/package/demo/dist-tags/beta")
            .body(Body::from(body))
            .unwrap();
        let response = handle_repo_request_core(
            site.clone(),
            RepoRequestPath {
                storage: "npm-test".into(),
                repository: "protected".into(),
                path: Some(StoragePath::from("-/package/demo/dist-tags/beta")),
                docker_scope: None,
            },
            None,
            auth.clone(),
            request,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "{method}");
    }
}

#[tokio::test]
async fn npm_public_proxy_and_virtual_reads_allow_anonymous_access_when_auth_enabled() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    for repo in ["proxy-protected", "virtual-protected"] {
        for path in [
            "demo",
            "demo/1.0.0",
            "demo/-/demo-1.0.0.tgz",
            "-/package/demo/dist-tags",
        ] {
            for method in [Method::GET, Method::HEAD] {
                let response = npm_request(
                    &site,
                    repo,
                    path,
                    method.clone(),
                    RepositoryAuthentication::NoIdentification,
                )
                .await;
                assert!(
                    !matches!(response.status().as_u16(), 401 | 403),
                    "{repo} {method} {path}: {}",
                    response.status()
                );
            }
        }
    }
}

#[tokio::test]
async fn npm_all_write_operations_require_user_permission_and_token_scope() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let writer = npm_user(&db.pool, "npm-writer", vec![RepositoryActions::Write]).await;
    let reader = npm_user(&db.pool, "npm-write-denied", vec![RepositoryActions::Read]).await;
    let denied = [
        RepositoryAuthentication::NoIdentification,
        RepositoryAuthentication::Basic(None, reader.clone()),
        token_auth(&db.pool, writer, vec![NRScope::ReadRepository]).await,
        token_auth(&db.pool, reader, vec![NRScope::WriteRepository]).await,
    ];
    for (method, path) in [
        (Method::PUT, "demo"),
        (Method::PUT, "demo-publish"),
        (Method::PUT, "-/package/demo/dist-tags/beta"),
        (Method::DELETE, "-/package/demo/dist-tags/beta"),
    ] {
        for auth in &denied {
            let response = npm_request(&site, "public", path, method.clone(), auth.clone()).await;
            assert!(
                matches!(response.status().as_u16(), 401 | 403),
                "{method} {path}: {}",
                response.status()
            );
        }
    }
    let tags: Vec<serde_json::Value> = sqlx::query_scalar("SELECT npm_dist_tags FROM projects")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert!(tags.iter().all(|tags| *tags == json!({})));
}

#[tokio::test]
async fn npm_audit_records_operation_names_for_success_and_denial() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    for (method, path, command, action) in [
        (
            Method::GET,
            "-/package/demo/dist-tags",
            "",
            "package.dist_tag.list",
        ),
        (
            Method::PUT,
            "-/package/demo/dist-tags/beta",
            "",
            "package.dist_tag.set",
        ),
        (
            Method::DELETE,
            "-/package/demo/dist-tags/beta",
            "",
            "package.dist_tag.delete",
        ),
        (
            Method::PUT,
            "demo",
            "deprecate",
            "package.deprecation.update",
        ),
        (
            Method::PUT,
            "demo",
            "undeprecate",
            "package.deprecation.update",
        ),
        (Method::PUT, "demo", "publish", "package.upload"),
    ] {
        for repo in ["public", "protected"] {
            let ctx = AccessLogContext::default();
            let mut request = http::Request::builder()
                .method(method.clone())
                .uri(format!("/repositories/npm-test/{repo}/{path}"))
                .header("npm-command", command)
                .body(Body::empty())
                .unwrap();
            request.extensions_mut().insert(ctx.clone());
            handle_repo_request_core(
                site.clone(),
                RepoRequestPath {
                    storage: "npm-test".into(),
                    repository: repo.into(),
                    path: Some(StoragePath::from(path)),
                    docker_scope: None,
                },
                None,
                RepositoryAuthentication::NoIdentification,
                request,
            )
            .await
            .unwrap();
            assert_eq!(
                ctx.snapshot().audit_action.as_deref(),
                Some(action),
                "{repo} {method} {path}"
            );
        }
    }
}

#[tokio::test]
async fn npm_path_index_preserves_other_repository_uniqueness() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let _ = site;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='public'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar("SELECT id FROM projects WHERE repository_id=$1")
        .bind(repo)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET repository_type='maven' WHERE id=$1")
        .bind(repo)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO project_versions (project_id,repository_id,version,release_type,path) VALUES ($1,$2,'1.0.0','stable','artifact/UPPER')")
        .bind(project).bind(repo).execute(&db.pool).await.unwrap();
    let duplicate = sqlx::query("INSERT INTO project_versions (project_id,repository_id,version,release_type,path) VALUES ($1,$2,'2.0.0','stable','artifact/upper')")
        .bind(project).bind(repo).execute(&db.pool).await;
    assert!(
        duplicate.is_err(),
        "non-npm paths retain case-insensitive uniqueness"
    );
}

mod logging;

#[tokio::test]
async fn npm_virtual_tag_changes_require_target_write_permission() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let user = npm_user(&db.pool, "npm-virtual-reader", vec![]).await;
    let virtual_id: Uuid =
        sqlx::query_scalar("SELECT id FROM repositories WHERE name='virtual-protected'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let target: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='private'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    NewUserRepositoryPermissions {
        user_id: user.id,
        repository_id: virtual_id,
        actions: vec![RepositoryActions::Read, RepositoryActions::Write],
    }
    .insert(&db.pool)
    .await
    .unwrap();
    let auth = token_auth(
        &db.pool,
        user.clone(),
        vec![NRScope::ReadRepository, NRScope::WriteRepository],
    )
    .await;
    assert_eq!(
        npm_request(
            &site,
            "virtual-protected",
            "-/package/demo/dist-tags",
            Method::GET,
            auth.clone()
        )
        .await
        .status(),
        StatusCode::OK
    );
    for method in [Method::PUT, Method::DELETE] {
        assert_eq!(
            npm_request(
                &site,
                "virtual-protected",
                "-/package/demo/dist-tags/beta",
                method,
                auth.clone()
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    NewUserRepositoryPermissions {
        user_id: user.id,
        repository_id: target,
        actions: vec![RepositoryActions::Write],
    }
    .insert(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        npm_request(
            &site,
            "virtual-protected",
            "-/package/demo/dist-tags/beta",
            Method::PUT,
            auth.clone()
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let Some(DynRepository::NPM(crate::repository::npm::NPMRegistry::Virtual(virtual_repo))) =
        site.get_repository(virtual_id)
    else {
        panic!("virtual repository")
    };
    *virtual_repo.0.publish_to.write() = None;
    assert_eq!(
        npm_request(
            &site,
            "virtual-protected",
            "-/package/demo/dist-tags/beta",
            Method::PUT,
            auth.clone()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    *virtual_repo.0.publish_to.write() = Some(Uuid::new_v4());
    assert_eq!(
        npm_request(
            &site,
            "virtual-protected",
            "-/package/demo/dist-tags/beta",
            Method::PUT,
            auth
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn npm_default_proxy_indexer_preserves_other_formats_path_policy() {
    use crate::repository::proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing};
    use nr_core::repository::project::ProxyArtifactMeta;
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='public'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET repository_type='maven' WHERE id=$1")
        .bind(repo)
        .execute(&db.pool)
        .await
        .unwrap();
    DatabaseProxyIndexer::new(site, repo)
        .record_cached_artifact(
            ProxyArtifactMeta::builder("demo", "demo", "Artifacts/Demo-1.0.0.jar")
                .version("1.0.0")
                .build(),
        )
        .await
        .unwrap();
    let path: String =
        sqlx::query_scalar("SELECT path FROM project_versions WHERE repository_id=$1")
            .bind(repo)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(path, "artifacts/demo-1.0.0.jar");
}

#[tokio::test]
async fn npm_invalid_credentials_still_record_the_requested_audit_action() {
    use crate::app::authentication::AuthenticationRaw;
    use tower::ServiceExt;
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    for (method, path, command, action) in [
        (
            Method::GET,
            "-/package/%40scope%2Fdemo/dist-tags",
            "",
            "package.dist_tag.list",
        ),
        (
            Method::PUT,
            "-/package/demo/dist-tags/Beta",
            "",
            "package.dist_tag.set",
        ),
        (
            Method::DELETE,
            "-/package/demo/dist-tags/Beta",
            "",
            "package.dist_tag.delete",
        ),
        (
            Method::PUT,
            "demo",
            "deprecate",
            "package.deprecation.update",
        ),
    ] {
        let ctx = AccessLogContext::default();
        let mut request = http::Request::builder()
            .method(method)
            .uri(format!("/npm-test/protected/{path}"))
            .header("npm-command", command)
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ctx.clone());
        request
            .extensions_mut()
            .insert(AuthenticationRaw::AuthToken(
                "invalid-npm-test-token".into(),
            ));
        let response = repository_router()
            .with_state(site.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(ctx.snapshot().audit_action.as_deref(), Some(action));
    }
}

#[tokio::test]
async fn shared_directory_lookups_keep_other_formats_case_insensitive() {
    use nr_core::database::entities::project::{
        DBProject, ProjectDBType, versions::DBProjectVersion,
    };
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let _site = npm_site(&db, root.path()).await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='public'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    for format in ["maven", "nuget", "ruby"] {
        sqlx::query("UPDATE repositories SET repository_type=$2 WHERE id=$1")
            .bind(repo)
            .bind(format)
            .execute(&db.pool)
            .await
            .unwrap();
        let id: Uuid = sqlx::query_scalar("INSERT INTO project_versions (project_id,repository_id,version,release_type,path) SELECT id,repository_id,'1.0.0','stable','Org/Demo/1.0.0' FROM projects WHERE repository_id=$1 RETURNING id").bind(repo).fetch_one(&db.pool).await.unwrap();
        for path in ["org/demo/1.0.0", "ORG/DEMO/1.0.0", "Org/Demo/1.0.0"] {
            assert_eq!(
                DBProjectVersion::find_by_version_directory(path, repo, &db.pool)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                id,
                "{format}"
            );
            let ids = DBProjectVersion::find_ids_by_version_dir(path, repo, &db.pool)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ids.version_id, id, "{format}");
            assert_eq!(
                DBProject::find_by_version_directory(path, repo, &db.pool)
                    .await
                    .unwrap()
                    .unwrap()
                    .id,
                ids.project_id,
                "{format}"
            );
        }
        let collision = sqlx::query("INSERT INTO project_versions (project_id,repository_id,version,release_type,path) SELECT id,repository_id,'2.0.0','stable','org/demo/1.0.0' FROM projects WHERE repository_id=$1").bind(repo).execute(&db.pool).await.unwrap_err();
        assert_eq!(
            collision.as_database_error().unwrap().code().as_deref(),
            Some("23505"),
            "{format}"
        );
        sqlx::query("DELETE FROM project_versions WHERE id=$1")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();
    }
}

mod prerelease;

/// Counts catalog rows per `(project key, path)` for a repository.
async fn catalog_rows(pool: &PgPool, repository: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT p.key, pv.version, pv.path FROM project_versions pv \
         JOIN projects p ON p.id = pv.project_id \
         WHERE pv.repository_id = $1 ORDER BY pv.path, p.key",
    )
    .bind(repository)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn proxy_indexer_recording_is_idempotent_for_an_existing_cache_path() {
    use crate::repository::proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing};
    use nr_core::repository::project::ProxyArtifactMeta;
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let site = npm_site(&db, root.path()).await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='proxy-protected'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let indexer = DatabaseProxyIndexer::new(site, repo);
    let path = "packages/javascript/eslint/eslint-8.57.0.tgz";
    let meta = |key: &str| {
        ProxyArtifactMeta::builder(key, key, path)
            .version("8.57.0")
            .build()
    };

    // The packument cataloged the tarball under the real package name...
    indexer
        .record_cached_artifact(meta("eslint"))
        .await
        .unwrap();
    // ...recording the same artifact again replaces the row...
    indexer
        .record_cached_artifact(meta("eslint"))
        .await
        .unwrap();
    assert_eq!(
        catalog_rows(&db.pool, repo).await,
        [("eslint".into(), "8.57.0".into(), path.into())]
    );

    // ...and so does another project claiming the same cache path. This is the
    // sequence that used to fail with a 23505 unique violation on
    // idx_project_versions_repository_path_lower.
    indexer
        .record_cached_artifact(meta("javascript/eslint"))
        .await
        .unwrap();
    assert_eq!(
        catalog_rows(&db.pool, repo).await,
        [("javascript/eslint".into(), "8.57.0".into(), path.into())]
    );

    // Paths are unique case-insensitively.
    indexer
        .record_cached_artifact(
            ProxyArtifactMeta::builder("eslint", "eslint", path.to_uppercase())
                .version("8.57.0")
                .build(),
        )
        .await
        .unwrap();
    assert_eq!(
        catalog_rows(&db.pool, repo).await,
        [("eslint".into(), "8.57.0".into(), path.into())]
    );
}

/// Fake upstream modelled on a registry that serves rebuilt packages from a
/// sibling path prefix and answers tarball downloads with a redirect to a
/// presigned object storage URL on another origin.
struct FakeNpmUpstream {
    registry: std::net::SocketAddr,
    object_hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    object_queries: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

const FAKE_TARBALL: &[u8] = b"fake npm tarball bytes";

async fn fake_npm_upstream() -> FakeNpmUpstream {
    use axum::{Router, extract::Path, response::IntoResponse, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let object_hits = Arc::new(AtomicUsize::new(0));
    let object_queries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (hits, queries) = (Arc::clone(&object_hits), Arc::clone(&object_queries));
    let objects = Router::new().fallback(move |uri: http::Uri| {
        let (hits, queries) = (Arc::clone(&hits), Arc::clone(&queries));
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            queries
                .lock()
                .unwrap()
                .push(uri.query().unwrap_or_default().to_owned());
            FAKE_TARBALL
        }
    });
    let objects_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let objects_address = objects_listener.local_addr().unwrap();
    // Stands in for public object storage (R2, S3): outside the repository
    // scope, reachable because it is a public destination.
    crate::utils::egress::test_public::mark(objects_address);
    tokio::spawn(async move {
        let _ = axum::serve(objects_listener, objects).await;
    });

    let registry_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let registry_address = registry_listener.local_addr().unwrap();
    let old = "2020-01-01T00:00:00.000Z";
    let fresh = chrono::Utc::now().to_rfc3339();
    let packument = |name: &str, file: &str| {
        let tarball = |version: &str| {
            json!({ "name": name, "version": version, "dist": { "unpackedSize": 99999, "integrity": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", "tarball": format!(
                "http://{registry_address}/javascript-upstream/{name}/-/{file}-{version}.tgz"
            )}})
        };
        json!({
            "name": name,
            "dist-tags": { "latest": "9.0.0" },
            "time": { "8.4.1": old, "9.0.0": fresh },
            "versions": { "8.4.1": tarball("8.4.1"), "9.0.0": tarball("9.0.0") }
        })
    };
    let vite = packument("vite", "vite");
    let scoped = packument("@aws-sdk/client-s3", "client-s3");
    let redirect = move |file: String| async move {
        (
            StatusCode::FOUND,
            [(
                http::header::LOCATION,
                format!("http://{objects_address}/bucket/{file}?X-Amz-Signature=presigned-secret"),
            )],
        )
            .into_response()
    };
    let registry = Router::new()
        .route(
            "/javascript/vite",
            get(move || async move { axum::Json(vite) }),
        )
        .route(
            "/javascript/@aws-sdk/client-s3",
            get(move || async move { axum::Json(scoped) }),
        )
        .route(
            "/javascript-upstream/vite/-/{file}",
            get(move |Path(file): Path<String>| redirect(file)),
        )
        // The conventional location on the route, which is what the proxy
        // requests: the declared `javascript-upstream/` URL is outside it.
        .route(
            "/javascript/vite/-/{file}",
            get(move |Path(file): Path<String>| redirect(file)),
        )
        .route(
            "/javascript/@aws-sdk/client-s3/-/{file}",
            get(move |Path(file): Path<String>| redirect(file)),
        )
        .route(
            "/javascript-upstream/@aws-sdk/client-s3/-/{file}",
            get(move |Path(file): Path<String>| redirect(file)),
        );
    tokio::spawn(async move {
        let _ = axum::serve(registry_listener, registry).await;
    });
    FakeNpmUpstream {
        registry: registry_address,
        object_hits,
        object_queries,
    }
}

async fn proxy_get(site: &Pkgly, method: Method, path: &str) -> (StatusCode, Vec<u8>) {
    let request = http::Request::builder()
        .method(method)
        .uri(format!("/repositories/npm-test/proxy-protected/{path}"))
        .header(http::header::HOST, "pkgly.test")
        .body(Body::empty())
        .unwrap();
    let response = handle_repo_request_core(
        site.clone(),
        RepoRequestPath {
            storage: "npm-test".into(),
            repository: "proxy-protected".into(),
            path: Some(StoragePath::from(path)),
            docker_scope: None,
        },
        None,
        RepositoryAuthentication::NoIdentification,
        request,
    )
    .await
    .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, body.to_vec())
}

#[tokio::test]
async fn npm_proxy_serves_standard_tarball_urls_for_prefixed_redirecting_upstreams() {
    use std::sync::atomic::Ordering;
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let upstream = fake_npm_upstream().await;
    let site = npm_site_with_proxy_config(
        &db,
        root.path(),
        json!({
            "routes": [{ "url": format!("http://{}/javascript", upstream.registry) }],
            "minimum_release_age_hours": 72
        }),
    )
    .await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='proxy-protected'")
        .fetch_one(&db.pool)
        .await
        .unwrap();

    // First download of a version, with nothing cached yet: this answered 500
    // (duplicate key on the catalog) before the fix.
    let (status, body) = proxy_get(&site, Method::GET, "vite/-/vite-8.4.1.tgz").await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, FAKE_TARBALL);
    assert_eq!(upstream.object_hits.load(Ordering::SeqCst), 1);

    // Repeat downloads, HEAD and the legacy prefixed URL are served from cache.
    for (method, path) in [
        (Method::GET, "vite/-/vite-8.4.1.tgz"),
        (Method::HEAD, "vite/-/vite-8.4.1.tgz"),
        (Method::GET, "javascript-upstream/vite/-/vite-8.4.1.tgz"),
        (Method::GET, "javascript/vite/-/vite-8.4.1.tgz"),
    ] {
        let (status, body) = proxy_get(&site, method.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}");
        if method == Method::GET {
            assert_eq!(body, FAKE_TARBALL, "{path}");
        }
    }
    assert_eq!(upstream.object_hits.load(Ordering::SeqCst), 1);

    // Scoped packages work the same way.
    let (status, body) = proxy_get(
        &site,
        Method::GET,
        "@aws-sdk/client-s3/-/client-s3-8.4.1.tgz",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, FAKE_TARBALL);

    // The packument only ever advertises standard client URLs, and hides the
    // version that is newer than the minimum release age.
    let (status, body) = proxy_get(&site, Method::GET, "vite").await;
    assert_eq!(status, StatusCode::OK);
    let packument: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        packument["versions"]["8.4.1"]["dist"]["tarball"],
        "http://pkgly.test/repositories/npm-test/proxy-protected/vite/-/vite-8.4.1.tgz"
    );
    assert!(packument["versions"].get("9.0.0").is_none());

    // The release age check names the real package, for standard and legacy URLs.
    for path in [
        "vite/-/vite-9.0.0.tgz",
        "javascript-upstream/vite/-/vite-9.0.0.tgz",
        "@aws-sdk/client-s3/-/client-s3-9.0.0.tgz",
    ] {
        let (status, body) = proxy_get(&site, Method::GET, path).await;
        let body = String::from_utf8_lossy(&body);
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(body.contains("@9.0.0 is not available"), "{path}: {body}");
        assert!(!body.contains("javascript"), "{path}: {body}");
    }
    // A version the upstream does not know is refused the same clean way.
    let (status, _) = proxy_get(&site, Method::GET, "vite/-/vite-1.2.3.tgz").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(upstream.object_hits.load(Ordering::SeqCst), 2);

    // One catalog row per cached tarball, under the real package name, and the
    // presigned redirect target is not what gets recorded.
    let rows = catalog_rows(&db.pool, repo).await;
    assert_eq!(rows.len(), 2);
    let cached: Vec<_> = rows
        .iter()
        .filter(|(_, version, _)| version == "8.4.1")
        .cloned()
        .collect();
    assert_eq!(
        cached,
        [
            (
                "@aws-sdk/client-s3".to_owned(),
                "8.4.1".to_owned(),
                "packages/@aws-sdk/client-s3/client-s3-8.4.1.tgz".to_owned()
            ),
            (
                "vite".to_owned(),
                "8.4.1".to_owned(),
                "packages/vite/vite-8.4.1.tgz".to_owned()
            ),
        ]
    );
    assert!(rows.iter().all(|(key, _, _)| !key.contains("javascript")));
    let leaked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_versions WHERE repository_id = $1 AND extra::text LIKE '%presigned-secret%'",
    )
    .bind(repo)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0);
    assert!(
        upstream
            .object_queries
            .lock()
            .unwrap()
            .iter()
            .all(|query| query == "X-Amz-Signature=presigned-secret")
    );
}

/// A trailing slash used to turn the request into a "directory" that was
/// passed straight to the upstream, skipping the release age policy.
#[tokio::test]
async fn npm_proxy_enforces_release_age_on_trailing_slash_paths() {
    use std::sync::atomic::Ordering;
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let upstream = fake_npm_upstream().await;
    let site = npm_site_with_proxy_config(
        &db,
        root.path(),
        json!({
            "routes": [{ "url": format!("http://{}/javascript", upstream.registry) }],
            "minimum_release_age_hours": 72
        }),
    )
    .await;

    // Too new: refused for both path forms and both methods, and the bytes
    // are never requested from object storage.
    for method in [Method::GET, Method::HEAD] {
        for path in [
            "vite/-/vite-9.0.0.tgz/",
            "vite/-/vite-9.0.0.tgz",
            "vite/-/vite-9.0.0.tgz//",
            "javascript-upstream/vite/-/vite-9.0.0.tgz/",
            "@aws-sdk/client-s3/-/client-s3-9.0.0.tgz/",
            "vite/9.0.0/",
        ] {
            let (status, body) = proxy_get(&site, method.clone(), path).await;
            let body = String::from_utf8_lossy(&body);
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
            if method == Method::GET {
                assert!(body.contains("@9.0.0 is not available"), "{path}: {body}");
            }
        }
    }
    assert_eq!(upstream.object_hits.load(Ordering::SeqCst), 0);

    // Old enough: served for both path forms and both methods.
    for method in [Method::HEAD, Method::GET] {
        for path in ["vite/-/vite-8.4.1.tgz/", "vite/-/vite-8.4.1.tgz"] {
            let (status, body) = proxy_get(&site, method.clone(), path).await;
            assert_eq!(status, StatusCode::OK, "{method} {path}");
            if method == Method::GET {
                assert_eq!(body, FAKE_TARBALL, "{path}");
            }
        }
    }

    // Metadata with a trailing slash is filtered like the canonical path.
    for path in ["vite/", "vite"] {
        let (status, body) = proxy_get(&site, Method::GET, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let packument: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(packument["versions"].get("8.4.1").is_some(), "{path}");
        assert!(packument["versions"].get("9.0.0").is_none(), "{path}");
    }
    let (status, _) = proxy_get(&site, Method::GET, "vite/8.4.1/").await;
    assert_eq!(status, StatusCode::OK);
}

/// Upstream for the repository scope tests. All servers are on loopback,
/// which the test egress policy allows instance-wide, like an internal service
/// that an operator allowed for a different integration.
struct ScopeUpstream {
    registry: std::net::SocketAddr,
    cdn: std::net::SocketAddr,
    /// Requests that reached the internal service or a non-trusted CDN path.
    forbidden_hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

async fn scope_upstream() -> ScopeUpstream {
    use axum::{Router, response::IntoResponse};
    use std::sync::{Arc, Mutex};

    async fn bind() -> (tokio::net::TcpListener, std::net::SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }
    fn serve(listener: tokio::net::TcpListener, app: Router) {
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
    }
    let redirect = |location: String| {
        (StatusCode::FOUND, [(http::header::LOCATION, location)]).into_response()
    };
    let forbidden_hits = Arc::new(Mutex::new(Vec::new()));

    // An internal service: must never be contacted by this repository.
    let (internal_listener, internal) = bind().await;
    let hits = Arc::clone(&forbidden_hits);
    serve(
        internal_listener,
        Router::new().fallback(move |uri: http::Uri| {
            let hits = Arc::clone(&hits);
            async move {
                hits.lock().unwrap().push(format!("internal{}", uri.path()));
                FAKE_TARBALL
            }
        }),
    );

    // A CDN whose `/blobs/` prefix the repository trusts.
    let (cdn_listener, cdn) = bind().await;
    let hits = Arc::clone(&forbidden_hits);
    serve(
        cdn_listener,
        Router::new().fallback(move |uri: http::Uri| {
            let hits = Arc::clone(&hits);
            async move {
                match uri.path() {
                    "/blobs/cdnpkg-1.0.0.tgz" => FAKE_TARBALL.into_response(),
                    "/blobs/bounce-1.0.0.tgz" => {
                        redirect(format!("http://{internal}/secret/bounce-1.0.0.tgz"))
                    }
                    path => {
                        hits.lock().unwrap().push(format!("cdn{path}"));
                        FAKE_TARBALL.into_response()
                    }
                }
            }
        }),
    );

    let (registry_listener, registry) = bind().await;
    let packument = |name: &str, tarball: String| {
        json!({
            "name": name,
            "time": { "1.0.0": "2020-01-01T00:00:00.000Z" },
            "versions": { "1.0.0": { "name": name, "version": "1.0.0", "dist": { "tarball": tarball } } }
        })
    };
    let documents: std::collections::HashMap<String, serde_json::Value> = [
        // Metadata points straight at the internal service.
        ("evil", format!("http://{internal}/secret/evil-1.0.0.tgz")),
        // Metadata points at the trusted CDN prefix.
        ("cdnpkg", format!("http://{cdn}/blobs/cdnpkg-1.0.0.tgz")),
        // Trusted CDN host, path outside the trusted prefix.
        ("outside", format!("http://{cdn}/private/outside-1.0.0.tgz")),
        // Trusted CDN URL that redirects to the internal service.
        ("bounce", format!("http://{cdn}/blobs/bounce-1.0.0.tgz")),
        // Served by the route itself, which redirects to the internal service.
        (
            "routebounce",
            format!("http://{registry}/npm/routebounce/-/routebounce-1.0.0.tgz"),
        ),
    ]
    .into_iter()
    .map(|(name, tarball)| (format!("/npm/{name}"), packument(name, tarball)))
    .collect();
    serve(
        registry_listener,
        Router::new().fallback(move |uri: http::Uri| {
            let document = documents.get(uri.path()).cloned();
            async move {
                match (document, uri.path()) {
                    (Some(document), _) => axum::Json(document).into_response(),
                    (None, "/npm/routebounce/-/routebounce-1.0.0.tgz") => {
                        redirect(format!("http://{internal}/secret/routebounce-1.0.0.tgz"))
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    ScopeUpstream {
        registry,
        cdn,
        forbidden_hits,
    }
}

fn files_named(root: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.to_string_lossy().contains(needle) {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test]
async fn npm_proxy_only_fetches_tarballs_inside_the_repository_scope() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let upstream = scope_upstream().await;
    let site = npm_site_with_proxy_config(
        &db,
        root.path(),
        json!({
            "routes": [{ "url": format!("http://{}/npm", upstream.registry) }],
            "trusted_tarball_origins": [format!("http://{}/blobs/", upstream.cdn)]
        }),
    )
    .await;

    // An explicitly trusted origin and path prefix works.
    let (status, body) = proxy_get(&site, Method::GET, "cdnpkg/-/cdnpkg-1.0.0.tgz").await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, FAKE_TARBALL);

    // Everything else is refused, for GET and HEAD, and stays refused.
    for _ in 0..2 {
        for method in [Method::GET, Method::HEAD] {
            for package in ["evil", "outside", "bounce", "routebounce"] {
                let path = format!("{package}/-/{package}-1.0.0.tgz");
                let (status, body) = proxy_get(&site, method.clone(), &path).await;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{method} {path}: {}",
                    String::from_utf8_lossy(&body)
                );
            }
        }
    }

    // The forbidden destinations were never contacted and nothing was cached.
    let hits = upstream.forbidden_hits.lock().unwrap().clone();
    assert!(hits.is_empty(), "{hits:?}");
    for package in ["evil", "outside", "bounce", "routebounce"] {
        let cached = files_named(root.path(), &format!("{package}-1.0.0.tgz"));
        assert!(cached.is_empty(), "{cached:?}");
    }
    let cached = files_named(root.path(), "cdnpkg-1.0.0.tgz");
    assert!(
        cached
            .iter()
            .any(|path| path.ends_with("packages/cdnpkg/cdnpkg-1.0.0.tgz")),
        "{cached:?}"
    );
}

#[test]
fn npm_proxy_config_trusted_tarball_origins_are_optional() {
    use crate::repository::npm::NPMRegistryConfig;
    let legacy: NPMRegistryConfig = serde_json::from_value(json!({
        "type": "Proxy",
        "config": { "routes": [{ "url": "https://registry.npmjs.org" }] }
    }))
    .unwrap();
    let NPMRegistryConfig::Proxy(legacy) = legacy else {
        panic!("expected proxy config");
    };
    assert!(legacy.trusted_tarball_origins.is_empty());
    assert!(
        serde_json::to_value(&legacy)
            .unwrap()
            .get("trusted_tarball_origins")
            .is_none(),
        "an empty list is not written back"
    );

    let config: NPMRegistryConfig = serde_json::from_value(json!({
        "type": "Proxy",
        "config": {
            "routes": [{ "url": "https://registry.example.com/npm" }],
            "trusted_tarball_origins": ["https://cdn.example.com/blobs/"]
        }
    }))
    .unwrap();
    let NPMRegistryConfig::Proxy(config) = config else {
        panic!("expected proxy config");
    };
    assert_eq!(
        config.trusted_tarball_origins[0].as_str(),
        "https://cdn.example.com/blobs"
    );
}

#[tokio::test]
async fn npm_proxy_catalog_only_lists_downloaded_archives() -> anyhow::Result<()> {
    use crate::repository::proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing};
    use nr_core::repository::project::ProxyArtifactMeta;
    use sha2::{Digest, Sha256};
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir()?;
    let upstream = fake_npm_upstream().await;
    let site = npm_site_with_upstream(
        &db,
        root.path(),
        &format!("http://{}/javascript", upstream.registry),
    )
    .await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='proxy-protected'")
        .fetch_one(&db.pool)
        .await?;
    let (status, body) = proxy_get(&site, Method::GET, "vite").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body)?["versions"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert!(catalog_rows(&db.pool, repo).await.is_empty());
    let query = "SELECT size_bytes,content_digest,upstream_digest FROM package_files WHERE repository_id=$1";
    assert!(
        sqlx::query(query)
            .bind(repo)
            .fetch_all(&db.pool)
            .await?
            .is_empty()
    );
    assert_eq!(
        proxy_get(&site, Method::GET, "vite/-/vite-8.4.1.tgz")
            .await
            .1,
        FAKE_TARBALL
    );
    let expected = (
        FAKE_TARBALL.len() as i64,
        format!("sha256:{:x}", Sha256::digest(FAKE_TARBALL)),
        format!("sha256:{}", "00".repeat(32)),
    );
    let indexer = DatabaseProxyIndexer::new(site.clone(), repo);
    for pass in 0..3 {
        if pass == 1 {
            indexer
                .record_cached_artifact(
                    ProxyArtifactMeta::builder("vite", "vite", "packages/vite/vite-8.4.1.tgz")
                        .version("8.4.1")
                        .size(99999)
                        .upstream_digest(" ")
                        .build(),
                )
                .await?;
        }
        if pass == 2 {
            crate::search::reindex::reindex_repository(
                site.clone(),
                repo,
                crate::search::reindex::ReindexKind::NpmProxy,
            )
            .await?;
        }
        let rows: Vec<(i64, String, String)> =
            sqlx::query_as(query).bind(repo).fetch_all(&db.pool).await?;
        assert_eq!(
            rows.as_slice(),
            std::slice::from_ref(&expected),
            "pass {pass}"
        );
    }
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn npm_proxy_catalog_reindex_checks_legacy_rows_against_storage() -> anyhow::Result<()> {
    use crate::repository::proxy_indexing::{DatabaseProxyIndexer, ProxyIndexing};
    use nr_core::repository::project::ProxyArtifactMeta;
    use nr_storage::{FileContent, Storage};
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir()?;
    let site = npm_site(&db, root.path()).await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='proxy-protected'")
        .fetch_one(&db.pool)
        .await?;
    let indexer = DatabaseProxyIndexer::new(site.clone(), repo);
    for version in ["1.0.0", "2.0.0"] {
        indexer
            .record_cached_artifact(
                ProxyArtifactMeta::builder(
                    "demo",
                    "demo",
                    format!("packages/demo/demo-{version}.tgz"),
                )
                .version(version)
                .size(10000)
                .build(),
            )
            .await?;
    }
    let storage = site.get_repository(repo).unwrap().get_storage();
    let packument = json!({"versions": {"1.0.0": {"dist": {"shasum":"A".repeat(40)}}}});
    storage
        .save_file(
            repo,
            FileContent::Content(serde_json::to_vec(&packument)?),
            &StoragePath::from("metadata-v2/packages/demo/document.json"),
        )
        .await?;
    storage
        .save_file(
            repo,
            FileContent::Content(b"abc".to_vec()),
            &StoragePath::from("packages/demo/demo-1.0.0.tgz"),
        )
        .await?;
    for _ in 0..2 {
        let count = crate::search::reindex::reindex_repository(
            site.clone(),
            repo,
            crate::search::reindex::ReindexKind::NpmProxy,
        )
        .await?;
        assert_eq!(count, 1);
        let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT size_bytes,content_digest,upstream_digest FROM package_files WHERE repository_id=$1").bind(repo).fetch_all(&db.pool).await?;
        assert_eq!(
            rows,
            vec![(
                3,
                "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
                format!("sha1:{}", "a".repeat(40))
            )]
        );
    }
    site.close().await;
    Ok(())
}

#[tokio::test]
async fn npm_proxy_catalog_upsert_preserves_digests_when_blank() -> anyhow::Result<()> {
    use nr_core::database::entities::package_file::{DBPackageFile, PackageFileUpsertInput};
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir()?;
    let site = npm_site(&db, root.path()).await;
    let repo: Uuid = sqlx::query_scalar("SELECT id FROM repositories WHERE name='proxy-protected'")
        .fetch_one(&db.pool)
        .await?;
    let mut input = PackageFileUpsertInput {
        repository_id: repo,
        project_id: None,
        project_version_id: None,
        package: "demo".into(),
        name: "1.0.0".into(),
        path: "packages/demo/demo-1.0.0.tgz".into(),
        size_bytes: 123,
        referenced_size_bytes: None,
        content_digest: Some("sha256:abc".into()),
        upstream_digest: Some("sha1:def".into()),
        modified_at: chrono::Utc::now().fixed_offset(),
    };
    let first = DBPackageFile::upsert_file_row(&db.pool, input.clone()).await?;
    input.content_digest = None;
    input.upstream_digest = Some(" ".into());
    input.size_bytes = 0;
    let after = DBPackageFile::upsert_file_row(&db.pool, input).await?;
    assert_eq!(after.size_bytes, first.size_bytes);
    assert_eq!(after.content_digest, first.content_digest);
    assert_eq!(after.upstream_digest, first.upstream_digest);
    site.close().await;
    Ok(())
}
