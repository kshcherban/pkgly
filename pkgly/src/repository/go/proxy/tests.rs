#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;

#[test]
fn test_normalize_routes() {
    let empty_routes: Vec<GoProxyRoute> = vec![];
    let normalized = normalize_routes(empty_routes);
    assert_eq!(normalized.len(), 1);
    assert_eq!(normalized[0].name.as_deref(), Some("Go Official Proxy"));

    let custom_routes = vec![
        GoProxyRoute {
            url: ProxyURL::try_from("https://custom1.example.com".to_string()).unwrap(),
            name: Some("Custom1".to_string()),
            priority: Some(10),
        },
        GoProxyRoute {
            url: ProxyURL::try_from("https://custom2.example.com".to_string()).unwrap(),
            name: Some("Custom2".to_string()),
            priority: Some(5),
        },
    ];

    let normalized = normalize_routes(custom_routes);
    assert_eq!(normalized.len(), 2);
    assert_eq!(normalized[0].priority(), 10); // Higher priority first
    assert_eq!(normalized[1].priority(), 5);
}

fn go_zip_path() -> StoragePath {
    StoragePath::from("go-proxy-cache/github.com/example/module/@v/v1.2.3.zip")
}

#[test]
fn go_proxy_meta_from_cache_path_parses_versioned_zip() {
    let path = go_zip_path();
    let meta = super::go_proxy_meta_from_cache_path(&path, 8192).expect("metadata");
    assert_eq!(meta.package_name, "github.com/example/module");
    assert_eq!(meta.package_key, "github.com/example/module");
    assert_eq!(meta.version.as_deref(), Some("v1.2.3"));
    assert_eq!(meta.cache_path, path.to_string());
    assert_eq!(meta.size, Some(8192));
}

#[test]
fn go_proxy_key_from_cache_path_handles_mod_file() {
    let path = StoragePath::from("go-proxy-cache/github.com/example/mod/@v/v2.0.0.mod");
    let key = super::go_proxy_key_from_cache_path(&path).expect("key");
    assert_eq!(key.package_key, "github.com/example/mod");
    assert_eq!(key.version.as_deref(), Some("v2.0.0"));
}

use std::sync::{
    Once,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::to_bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use nr_core::repository::project::{ProxyArtifactKey, ProxyArtifactMeta};
use tokio::net::TcpListener;

use crate::repository::{
    proxy_indexing::{ProxyIndexing, ProxyIndexingError},
    test_helpers::test_storage,
};

#[derive(Default)]
struct NoopIndexer;

#[async_trait]
impl ProxyIndexing for NoopIndexer {
    async fn record_cached_artifact(
        &self,
        _meta: ProxyArtifactMeta,
    ) -> Result<(), ProxyIndexingError> {
        Ok(())
    }

    async fn evict_cached_artifact(
        &self,
        _key: ProxyArtifactKey,
    ) -> Result<(), ProxyIndexingError> {
        Ok(())
    }
}

fn allow_loopback_egress() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let mut settings = crate::app::config::EgressSettings::default();
        settings.allowed_cidrs.push("127.0.0.0/8".into());
        crate::utils::egress::install(&settings).expect("install loopback egress policy");
    });
}

fn test_client() -> reqwest::Client {
    allow_loopback_egress();
    crate::utils::upstream::client_builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("build test client")
}

async fn write_cache_entry(
    storage: &DynStorage,
    repo_id: Uuid,
    cache_key: &str,
    content: &[u8],
    timestamp: u64,
) {
    let cache_path = StoragePath::from(format!("go-proxy-cache/{cache_key}"));
    let mut payload = Vec::with_capacity(8 + content.len());
    payload.extend_from_slice(&timestamp.to_be_bytes());
    payload.extend_from_slice(content);
    storage
        .save_file(repo_id, FileContent::Content(payload), &cache_path)
        .await
        .expect("seed cache entry");
}

async fn read_cache_entry(storage: &DynStorage, repo_id: Uuid, cache_key: &str) -> Option<Vec<u8>> {
    let cache_path = StoragePath::from(format!("go-proxy-cache/{cache_key}"));
    match storage.open_file(repo_id, &cache_path).await.ok()? {
        Some(nr_storage::StorageFile::File { meta, content }) => {
            let bytes = content
                .read_to_vec(usize::try_from(meta.file_type.file_size).unwrap_or(0))
                .await
                .ok()?;
            Some(bytes.get(8..)?.to_vec())
        }
        _ => None,
    }
}

async fn read_raw_file(storage: &DynStorage, repo_id: Uuid, path: &str) -> Option<Vec<u8>> {
    let storage_path = StoragePath::from(path);
    match storage.open_file(repo_id, &storage_path).await.ok()? {
        Some(nr_storage::StorageFile::File { meta, content }) => content
            .read_to_vec(usize::try_from(meta.file_type.file_size).unwrap_or(0))
            .await
            .ok(),
        _ => None,
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn route_for(url: &str, name: &str, priority: i32) -> GoProxyRoute {
    GoProxyRoute {
        url: ProxyURL::try_from(url.to_string()).expect("valid route URL"),
        name: Some(name.to_string()),
        priority: Some(priority),
    }
}

async fn spawn_mock_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

async fn unreachable_base_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    format!("http://{addr}")
}

async fn response_parts(response: RepoResponse) -> (StatusCode, HeaderMap, Vec<u8>) {
    let res = response.into_response_default();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read response body")
        .to_vec();
    (status, headers, bytes)
}

#[derive(Clone)]
struct MockState {
    hits: Arc<AtomicUsize>,
    status: StatusCode,
    body: Vec<u8>,
}

async fn handle_mock(State(state): State<MockState>) -> impl IntoResponse {
    state.hits.fetch_add(1, Ordering::SeqCst);
    (state.status, state.body)
}

#[tokio::test]
async fn immutable_artifacts_served_from_cache_past_ttl_without_hitting_upstream() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let hits = Arc::new(AtomicUsize::new(0));
    let state = MockState {
        hits: hits.clone(),
        status: StatusCode::INTERNAL_SERVER_ERROR,
        body: b"should not be fetched".to_vec(),
    };
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(state)).await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 0,
        indexer: &indexer,
    };

    let cases = [
        (
            "github.com/example/mod/@v/v1.0.0.zip",
            b"zip-bytes".as_slice(),
        ),
        (
            "github.com/example/mod/@v/v1.0.0.mod",
            b"module github.com/example/mod\n".as_slice(),
        ),
        (
            "github.com/example/mod/@v/v1.0.0.info",
            br#"{"Version":"v1.0.0"}"#.as_slice(),
        ),
        (
            "github.com/example/mod/go.mod",
            b"module github.com/example/mod\n".as_slice(),
        ),
    ];

    let ancient_timestamp = 1;
    for (path, expected) in cases {
        let req = GoModuleRequest::from_path(path).expect("valid request");
        let cache_key = req.cache_key().expect("cache key");
        write_cache_entry(&storage, repo_id, &cache_key, expected, ancient_timestamp).await;

        let result = proxy_from_upstream_with(&ctx, &req)
            .await
            .expect("proxy result");
        assert_eq!(result.as_deref(), Some(expected), "path={path}");
        assert_eq!(
            read_cache_entry(&storage, repo_id, &cache_key)
                .await
                .as_deref(),
            Some(expected),
            "cache file must remain intact for {path}"
        );
    }

    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mutable_list_and_latest_serve_fresh_cache_without_hitting_upstream() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let hits = Arc::new(AtomicUsize::new(0));
    let state = MockState {
        hits: hits.clone(),
        status: StatusCode::OK,
        body: b"v9.9.9\n".to_vec(),
    };
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(state)).await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 3600,
        indexer: &indexer,
    };

    for (path, expected) in [
        ("github.com/example/mod/@v/list", b"v1.0.0\n".as_slice()),
        (
            "github.com/example/mod/@latest",
            br#"{"Version":"v1.0.0"}"#.as_slice(),
        ),
    ] {
        let req = GoModuleRequest::from_path(path).expect("valid request");
        let cache_key = req.cache_key().expect("cache key");
        write_cache_entry(&storage, repo_id, &cache_key, expected, now_secs()).await;

        let got = proxy_from_upstream_with(&ctx, &req)
            .await
            .expect("proxy result");
        assert_eq!(got.as_deref(), Some(expected));
    }

    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mutable_list_refreshes_when_stale_and_upstream_succeeds() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let hits = Arc::new(AtomicUsize::new(0));
    let state = MockState {
        hits: hits.clone(),
        status: StatusCode::OK,
        body: b"v1.0.0\nv1.1.0\n".to_vec(),
    };
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(state)).await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(b"v1.0.0\nv1.1.0\n".as_slice()));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(b"v1.0.0\nv1.1.0\n".as_slice())
    );
}

#[tokio::test]
async fn mutable_list_falls_back_to_stale_cache_on_upstream_500_without_deleting() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let hits = Arc::new(AtomicUsize::new(0));
    let state = MockState {
        hits: hits.clone(),
        status: StatusCode::INTERNAL_SERVER_ERROR,
        body: b"upstream down".to_vec(),
    };
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(state)).await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(b"v1.0.0\n".as_slice()));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(b"v1.0.0\n".as_slice())
    );
}

#[tokio::test]
async fn mutable_latest_falls_back_to_stale_cache_on_connect_error_without_deleting() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let offline = unreachable_base_url().await;
    let routes = vec![route_for(&offline, "offline", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@latest").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    let stale = br#"{"Version":"v1.2.3"}"#;
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        stale,
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(stale.as_slice()));
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(stale.as_slice())
    );
}

#[tokio::test]
async fn mutable_stale_cache_survives_all_routes_404_and_returns_none() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let state = MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::NOT_FOUND,
        body: b"not found".to_vec(),
    };
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(state)).await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert!(got.is_none());
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(b"v1.0.0\n".as_slice()),
        "stale cache must not be deleted on 404"
    );
}

#[tokio::test]
async fn mutable_multi_route_falls_back_to_stale_when_one_404_and_one_503() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let not_found_server =
        spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
            hits: Arc::new(AtomicUsize::new(0)),
            status: StatusCode::NOT_FOUND,
            body: Vec::new(),
        }))
        .await;
    let failing_server =
        spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
            hits: Arc::new(AtomicUsize::new(0)),
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: Vec::new(),
        }))
        .await;
    let routes = vec![
        route_for(&not_found_server, "r1", 10),
        route_for(&failing_server, "r2", 5),
    ];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(b"v1.0.0\n".as_slice()));
}

#[tokio::test]
async fn mutable_miss_returns_none_when_upstream_fails() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let offline = unreachable_base_url().await;
    let routes = vec![route_for(&offline, "offline", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert!(got.is_none());
}

#[tokio::test]
async fn legacy_stale_mutable_entry_falls_back_without_deleting_legacy_key() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let offline = unreachable_base_url().await;
    let routes = vec![route_for(&offline, "offline", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let legacy_key = legacy_cache_key(&req).expect("legacy key");
    write_cache_entry(
        &storage,
        repo_id,
        &legacy_key,
        b"v0.9.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(b"v0.9.0\n".as_slice()));
    assert_eq!(
        read_cache_entry(&storage, repo_id, &legacy_key)
            .await
            .as_deref(),
        Some(b"v0.9.0\n".as_slice())
    );
}

#[tokio::test]
async fn legacy_stale_mutable_entry_migrates_and_removes_on_upstream_success() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::OK,
        body: b"v1.0.0\n".to_vec(),
    }))
    .await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid request");
    let cache_key = req.cache_key().expect("cache key");
    let legacy_key = legacy_cache_key(&req).expect("legacy key");
    write_cache_entry(
        &storage,
        repo_id,
        &legacy_key,
        b"v0.9.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let got = proxy_from_upstream_with(&ctx, &req)
        .await
        .expect("proxy result");
    assert_eq!(got.as_deref(), Some(b"v1.0.0\n".as_slice()));
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(b"v1.0.0\n".as_slice())
    );
    assert!(
        read_cache_entry(&storage, repo_id, &legacy_key)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn head_immutable_artifact_served_from_cache_past_ttl() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let hits = Arc::new(AtomicUsize::new(0));
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: hits.clone(),
        status: StatusCode::INTERNAL_SERVER_ERROR,
        body: Vec::new(),
    }))
    .await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 0,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/v1.0.0.zip").expect("valid");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(&storage, repo_id, &cache_key, b"0123456789", 1).await;

    let (status, headers, body) =
        response_parts(proxy_head_with(&ctx, &req).await.expect("head response")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
        Some("10")
    );
    assert!(body.is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn head_mutable_stale_falls_back_to_cache_on_upstream_failure() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::SERVICE_UNAVAILABLE,
        body: Vec::new(),
    }))
    .await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let (status, headers, _) =
        response_parts(proxy_head_with(&ctx, &req).await.expect("head response")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
        Some("7")
    );
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        read_cache_entry(&storage, repo_id, &cache_key)
            .await
            .as_deref(),
        Some(b"v1.0.0\n".as_slice())
    );
}

#[tokio::test]
async fn head_mutable_stale_uses_upstream_headers_when_upstream_succeeds() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::OK,
        body: b"v1.0.0\nv2.0.0\n".to_vec(),
    }))
    .await;
    let routes = vec![route_for(&server, "upstream", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid");
    let cache_key = req.cache_key().expect("cache key");
    write_cache_entry(
        &storage,
        repo_id,
        &cache_key,
        b"v1.0.0\n",
        now_secs().saturating_sub(120),
    )
    .await;

    let (status, headers, _) =
        response_parts(proxy_head_with(&ctx, &req).await.expect("head response")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
        Some("14")
    );
}

#[tokio::test]
async fn head_missing_entry_returns_not_found_when_upstream_fails() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let indexer = NoopIndexer;
    let offline = unreachable_base_url().await;
    let routes = vec![route_for(&offline, "offline", 0)];
    let ctx = GoCacheContext {
        id: repo_id,
        storage: &storage,
        routes: &routes,
        client: &client,
        cache_ttl: 60,
        indexer: &indexer,
    };

    let req = GoModuleRequest::from_path("github.com/example/mod/@v/list").expect("valid");
    let (status, _, _) =
        response_parts(proxy_head_with(&ctx, &req).await.expect("head response")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn validate_sumdb_cache_path_accepts_valid_and_rejects_traversal() {
    let valid = [
        (
            "lookup/github.com/example/mod@v1.2.3",
            "sumdb-cache/lookup/github.com/example/mod@v1.2.3",
        ),
        (
            "lookup/github.com/!azure/mod@v1.0.0",
            "sumdb-cache/lookup/github.com/!azure/mod@v1.0.0",
        ),
        ("tile/8/0/000", "sumdb-cache/tile/8/0/000"),
        (
            "tile/8/0/x001/234.p/56",
            "sumdb-cache/tile/8/0/x001/234.p/56",
        ),
    ];
    for (input, expected) in valid {
        let path = validate_sumdb_cache_path(input).expect("should be valid");
        assert_eq!(path.to_string(), expected);
    }

    let invalid = [
        "",
        "lookup/",
        "tile/",
        "supported",
        "other/foo",
        "lookup/../etc/passwd",
        "tile/8/./000",
        "lookup/a//b",
        "lookup/a\\b",
        "lookup/a\0b",
        "lookup/a?x=1",
        "lookup/a#frag",
        "lookup/a:b",
        "lookup/%2e%2e/secret",
        "lookup/a%2Fb",
        "lookup/a%5cb",
        "lookup/trailing/",
        "/lookup/leading",
    ];
    for input in invalid {
        assert!(
            validate_sumdb_cache_path(input).is_err(),
            "expected invalid sumdb path: {input:?}"
        );
    }
}

#[test]
fn is_immutable_sumdb_request_distinguishes_full_and_partial_tiles() {
    assert!(is_immutable_sumdb_request(
        &GoRequestType::SumdbLookup,
        "lookup/github.com/example/mod@v1.0.0"
    ));
    assert!(is_immutable_sumdb_request(
        &GoRequestType::SumdbLookup,
        "lookup/github.com/example.p/mod@v1.0.0"
    ));
    assert!(is_immutable_sumdb_request(
        &GoRequestType::SumdbTile,
        "tile/8/0/000"
    ));
    assert!(!is_immutable_sumdb_request(
        &GoRequestType::SumdbTile,
        "tile/8/0/000.p/12"
    ));
    assert!(!is_immutable_sumdb_request(
        &GoRequestType::SumdbTile,
        "tile/8/data/x001/234.p/56"
    ));
}

#[tokio::test]
async fn sumdb_lookup_cached_and_served_offline() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let hits = Arc::new(AtomicUsize::new(0));
    let body = b"123\ngithub.com/example/mod v1.0.0 h1:abc\n".to_vec();
    let server = spawn_mock_server(Router::new().route(
        "/lookup/github.com/example/mod@v1.0.0",
        get(handle_mock).with_state(MockState {
            hits: hits.clone(),
            status: StatusCode::OK,
            body: body.clone(),
        }),
    ))
    .await;

    let req =
        GoModuleRequest::from_path("sumdb/sum.golang.org/lookup/github.com/example/mod@v1.0.0")
            .expect("valid sumdb request");

    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server)
            .await
            .expect("first sumdb lookup"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, body);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        read_raw_file(
            &storage,
            repo_id,
            "sumdb-cache/lookup/github.com/example/mod@v1.0.0"
        )
        .await,
        Some(body.clone())
    );

    // Offline second request succeeds from cache without hitting upstream.
    let offline = unreachable_base_url().await;
    let (status, headers, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &offline)
            .await
            .expect("offline sumdb lookup"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(got, body);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sumdb_full_tile_cached_and_served_offline() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let hits = Arc::new(AtomicUsize::new(0));
    let tile_bytes = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let server = spawn_mock_server(Router::new().route(
        "/tile/8/0/000",
        get(handle_mock).with_state(MockState {
            hits: hits.clone(),
            status: StatusCode::OK,
            body: tile_bytes.clone(),
        }),
    ))
    .await;

    let req = GoModuleRequest::from_path("sumdb/sum.golang.org/tile/8/0/000")
        .expect("valid sumdb tile request");

    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server)
            .await
            .expect("first tile"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, tile_bytes);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Healthy server is not even contacted for already-cached full tile.
    let (status, headers, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server)
            .await
            .expect("cached tile"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(got, tile_bytes);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sumdb_partial_tile_revalidates_and_falls_back_to_cache_on_error() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let req = GoModuleRequest::from_path("sumdb/sum.golang.org/tile/8/0/000.p/10")
        .expect("valid partial tile");

    let server_v1 = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::OK,
        body: b"partial-v1".to_vec(),
    }))
    .await;
    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server_v1)
            .await
            .expect("first partial tile"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, b"partial-v1");

    // Revalidates and replaces cache when upstream succeeds.
    let server_v2 = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::OK,
        body: b"partial-v2".to_vec(),
    }))
    .await;
    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server_v2)
            .await
            .expect("second partial tile"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, b"partial-v2");

    // Falls back to cached v2 on upstream 503.
    let server_503 = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: Arc::new(AtomicUsize::new(0)),
        status: StatusCode::SERVICE_UNAVAILABLE,
        body: b"down".to_vec(),
    }))
    .await;
    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server_503)
            .await
            .expect("fallback on 503"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, b"partial-v2");

    // Falls back to cached v2 on connection error.
    let offline = unreachable_base_url().await;
    let (status, _, got) = response_parts(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &offline)
            .await
            .expect("fallback on offline"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, b"partial-v2");
}

#[tokio::test]
async fn sumdb_does_not_cache_non_success_responses() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();

    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
            hits: Arc::new(AtomicUsize::new(0)),
            status,
            body: b"error".to_vec(),
        }))
        .await;
        let code = status.as_u16();
        let path = format!("sumdb/sum.golang.org/lookup/github.com/example/err-{code}");
        let req = GoModuleRequest::from_path(&path).expect("valid request");
        let (got_status, _, _) = response_parts(
            proxy_sumdb_with(repo_id, &storage, &client, &req, &server)
                .await
                .expect("sumdb response"),
        )
        .await;
        assert_eq!(got_status, status);
        assert!(
            read_raw_file(
                &storage,
                repo_id,
                &format!("sumdb-cache/lookup/github.com/example/err-{code}")
            )
            .await
            .is_none()
        );
    }
}

#[tokio::test]
async fn sumdb_rejects_traversal_before_upstream_or_storage() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let client = test_client();
    let hits = Arc::new(AtomicUsize::new(0));
    let server = spawn_mock_server(Router::new().fallback(handle_mock).with_state(MockState {
        hits: hits.clone(),
        status: StatusCode::OK,
        body: b"secret".to_vec(),
    }))
    .await;

    let req = GoModuleRequest {
        module_path: crate::repository::go::types::GoModulePath::new("sumdb.request")
            .expect("dummy module"),
        version: None,
        request_type: GoRequestType::SumdbLookup,
        sumdb_path: Some("lookup/../etc/passwd".to_string()),
    };

    assert!(
        proxy_sumdb_with(repo_id, &storage, &client, &req, &server)
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
