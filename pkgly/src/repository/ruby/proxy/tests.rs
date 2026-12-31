#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]

use super::*;
use crate::{repository::test_helpers::test_storage, utils::ResponseBuilder};
use axum::{Router, extract::State, http::HeaderMap, routing::get};
use bytes::Bytes;
use http::StatusCode;
use nr_core::{repository::proxy_url::ProxyURL, storage::StoragePath};
use nr_storage::{FileContent, Storage};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use uuid::Uuid;

#[derive(Clone, Default)]
struct UpstreamState {
    counter: Arc<AtomicUsize>,
    last_range: Arc<Mutex<Option<String>>>,
    payload: Bytes,
}

async fn start_upstream_server(state: UpstreamState) -> anyhow::Result<(ProxyURL, JoinHandle<()>)> {
    let app = Router::new().route(
        "/{*path}",
        get(
            |State(state): State<UpstreamState>, headers: HeaderMap| async move {
                state.counter.fetch_add(1, Ordering::SeqCst);
                if let Some(value) = headers
                    .get(http::header::RANGE)
                    .and_then(|v| v.to_str().ok())
                {
                    *state.last_range.lock().await = Some(value.to_string());
                    if let Some(start) = range_start_bytes(value) {
                        let start_u64 = start;
                        let start: usize = start.try_into().unwrap_or(usize::MAX);
                        let slice = state
                            .payload
                            .get(start..)
                            .map(|bytes| Bytes::copy_from_slice(bytes))
                            .unwrap_or_default();
                        let total = state.payload.len();
                        let end = total.saturating_sub(1);
                        let content_range = format!("bytes {start_u64}-{end}/{total}");
                        return ResponseBuilder::default()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(http::header::ACCEPT_RANGES, "bytes")
                            .header(http::header::CONTENT_RANGE, content_range)
                            .body(slice);
                    }
                }
                ResponseBuilder::ok().body(state.payload.clone())
            },
        ),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app.with_state(state)).await {
            eprintln!("upstream server error: {err}");
        }
    });
    let url = ProxyURL::try_from(format!("http://{addr}"))?;
    Ok((url, server))
}

async fn read_cached(storage: &DynStorage, repo_id: Uuid, path: &StoragePath) -> Vec<u8> {
    let file = storage
        .open_file(repo_id, path)
        .await
        .expect("open")
        .expect("exists");
    let nr_storage::StorageFile::File { meta, content } = file else {
        panic!("expected file");
    };
    let nr_storage::FileFileType { file_size, .. } = meta.file_type();
    let len: usize = (*file_size).try_into().expect("usize");
    content.read_to_vec(len).await.expect("read")
}

#[test]
fn ruby_proxy_meta_from_cache_path_extracts_platform_when_present() {
    let path = StoragePath::from("gems/nokogiri-1.15.4-x86_64-linux.gem");
    let meta = ruby_proxy_meta_from_cache_path(&path, 2048).expect("metadata");
    assert_eq!(meta.package_name, "nokogiri");
    assert_eq!(meta.package_key, "nokogiri");
    assert_eq!(meta.version.as_deref(), Some("1.15.4-x86_64-linux"));
    assert_eq!(meta.cache_path, "gems/nokogiri-1.15.4-x86_64-linux.gem");
    assert_eq!(meta.size, Some(2048));
}

#[test]
fn ruby_proxy_meta_from_cache_path_extracts_plain_version() {
    let path = StoragePath::from("gems/rack-3.0.0.gem");
    let meta = ruby_proxy_meta_from_cache_path(&path, 128).expect("metadata");
    assert_eq!(meta.package_name, "rack");
    assert_eq!(meta.package_key, "rack");
    assert_eq!(meta.version.as_deref(), Some("3.0.0"));
}

#[tokio::test]
async fn cache_through_returns_hit_without_contacting_upstream() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("gems/rack-3.0.0.gem");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(Bytes::from_static(b"cached")),
            &path,
        )
        .await
        .expect("seed cache");

    let counter = Arc::new(AtomicUsize::new(0));
    let state = UpstreamState {
        counter: counter.clone(),
        last_range: Arc::new(Mutex::new(None)),
        payload: Bytes::from_static(b"upstream"),
    };
    let (upstream, _server) = start_upstream_server(state).await.expect("upstream");

    let client = reqwest::Client::new();
    let outcome = fetch_and_cache_if_missing(&client, &storage, repo_id, &upstream, &path, None)
        .await
        .expect("cache-through succeeds");
    assert_eq!(outcome, CacheThroughOutcome::Hit);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cache_through_fetches_upstream_on_miss_and_persists() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("info/rack");

    let counter = Arc::new(AtomicUsize::new(0));
    let state = UpstreamState {
        counter: counter.clone(),
        last_range: Arc::new(Mutex::new(None)),
        payload: Bytes::from_static(b"---\n3.0.0|checksum:deadbeef\n"),
    };
    let (upstream, _server) = start_upstream_server(state).await.expect("upstream");

    let client = reqwest::Client::new();
    let outcome = fetch_and_cache_if_missing(&client, &storage, repo_id, &upstream, &path, None)
        .await
        .expect("cache-through succeeds");
    assert!(matches!(outcome, CacheThroughOutcome::Fetched { .. }));
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    let cached = read_cached(&storage, repo_id, &path).await;
    assert_eq!(cached, b"---\n3.0.0|checksum:deadbeef\n");
}

#[tokio::test]
async fn range_fetch_forwards_header_and_appends_when_suffix_matches_cache_size() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("versions");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(Bytes::from_static(b"abc")),
            &path,
        )
        .await
        .expect("seed cache");

    let last_range = Arc::new(Mutex::new(None));
    let state = UpstreamState {
        counter: Arc::new(AtomicUsize::new(0)),
        last_range: last_range.clone(),
        payload: Bytes::from_static(b"abcdef"),
    };
    let (upstream, _server) = start_upstream_server(state).await.expect("upstream");

    let client = reqwest::Client::new();
    let outcome = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=3-",
    )
    .await
    .expect("range succeeds");

    assert_eq!(outcome.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(outcome.body, Bytes::from_static(b"def"));
    assert_eq!(
        last_range.lock().await.as_deref(),
        Some("bytes=3-"),
        "expected Range header to reach upstream"
    );

    let cached = read_cached(&storage, repo_id, &path).await;
    assert_eq!(cached, b"abcdef");
}

#[test]
fn parse_single_byte_range_handles_valid_and_complex_headers() {
    assert_eq!(
        parse_single_byte_range("bytes=0-"),
        Some(ByteRange {
            start: 0,
            end: None
        })
    );
    assert_eq!(
        parse_single_byte_range("bytes=10-25"),
        Some(ByteRange {
            start: 10,
            end: Some(25),
        })
    );
    assert_eq!(
        parse_single_byte_range(" bytes=5 - 9 "),
        Some(ByteRange {
            start: 5,
            end: Some(9),
        })
    );
    assert_eq!(parse_single_byte_range("bytes=-10"), None);
    assert_eq!(parse_single_byte_range("bytes=0-1, 4-5"), None);
    assert_eq!(parse_single_byte_range("items=0-5"), None);
    assert_eq!(parse_single_byte_range("bytes=abc-def"), None);
}

#[tokio::test]
async fn cached_range_outcome_serves_206_416_and_200_correctly() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("versions");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(Bytes::from_static(b"0123456789")),
            &path,
        )
        .await
        .expect("seed cache");

    // Open-ended range bytes=4-
    let partial = cached_range_outcome(&storage, repo_id, &path, "bytes=4-")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(partial.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.body, Bytes::from_static(b"456789"));
    assert_eq!(
        partial
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-9/10")
    );
    assert_eq!(
        partial
            .headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("6")
    );
    assert_eq!(
        partial
            .headers
            .get(http::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert!(partial.headers.get(http::header::ETAG).is_some());

    // Bounded range bytes=2-5 (and clamped end bytes=8-99)
    let bounded = cached_range_outcome(&storage, repo_id, &path, "bytes=2-5")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(bounded.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bounded.body, Bytes::from_static(b"2345"));
    assert_eq!(
        bounded
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 2-5/10")
    );

    let clamped = cached_range_outcome(&storage, repo_id, &path, "bytes=8-99")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(clamped.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(clamped.body, Bytes::from_static(b"89"));
    assert_eq!(
        clamped
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 8-9/10")
    );

    // start == file_size -> 416 Range Not Satisfiable (Bundler "no new data")
    let eof = cached_range_outcome(&storage, repo_id, &path, "bytes=10-")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(eof.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(eof.body.is_empty());
    assert_eq!(
        eof.headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes */10")
    );

    // start > file_size or end < start -> 416
    let past_eof = cached_range_outcome(&storage, repo_id, &path, "bytes=20-")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(past_eof.status, StatusCode::RANGE_NOT_SATISFIABLE);

    let inverted = cached_range_outcome(&storage, repo_id, &path, "bytes=6-3")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(inverted.status, StatusCode::RANGE_NOT_SATISFIABLE);

    // Complex / unparseable range -> 200 OK full cached file
    let complex = cached_range_outcome(&storage, repo_id, &path, "bytes=0-1, 4-5")
        .await
        .expect("no error")
        .expect("cached");
    assert_eq!(complex.status, StatusCode::OK);
    assert_eq!(complex.body, Bytes::from_static(b"0123456789"));
    assert_eq!(
        complex
            .headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("10")
    );

    // Missing file -> None
    let missing = cached_range_outcome(
        &storage,
        repo_id,
        &StoragePath::from("info/missing"),
        "bytes=0-",
    )
    .await
    .expect("no error");
    assert!(missing.is_none());
}

#[tokio::test]
async fn range_fetch_falls_back_to_cache_on_upstream_5xx() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("versions");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(Bytes::from_static(b"abc\ndef\n")),
            &path,
        )
        .await
        .expect("seed cache");

    let app = Router::new().route(
        "/{*path}",
        get(|| async {
            ResponseBuilder::default()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .empty()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let upstream = ProxyURL::try_from(format!("http://{addr}")).expect("url");

    let client = reqwest::Client::new();
    let partial = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=4-",
    )
    .await
    .expect("fallback succeeds");
    assert_eq!(partial.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.body, Bytes::from_static(b"def\n"));
    assert_eq!(
        partial
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-7/8")
    );

    let eof = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=8-",
    )
    .await
    .expect("eof fallback succeeds");
    assert_eq!(eof.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        eof.headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes */8")
    );
}

#[tokio::test]
async fn range_fetch_preserves_5xx_when_not_cached() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("info/uncached");

    let app = Router::new().route(
        "/{*path}",
        get(|| async {
            ResponseBuilder::default()
                .status(StatusCode::BAD_GATEWAY)
                .body("upstream down")
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let upstream = ProxyURL::try_from(format!("http://{addr}")).expect("url");

    let client = reqwest::Client::new();
    let outcome = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=0-",
    )
    .await
    .expect("returns upstream status");
    assert_eq!(outcome.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn range_fetch_falls_back_to_cache_on_transport_error() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("versions");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(Bytes::from_static(b"hello")),
            &path,
        )
        .await
        .expect("seed cache");

    // Bind and immediately drop so the port refuses connections.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let upstream = ProxyURL::try_from(format!("http://{addr}")).expect("url");

    let client = reqwest::Client::new();
    let outcome = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=2-",
    )
    .await
    .expect("fallback succeeds");
    assert_eq!(outcome.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(outcome.body, Bytes::from_static(b"llo"));
    assert_eq!(
        outcome
            .headers
            .get(http::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 2-4/5")
    );
}

#[tokio::test]
async fn range_fetch_returns_error_on_transport_failure_when_not_cached() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let path = StoragePath::from("info/missing");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let upstream = ProxyURL::try_from(format!("http://{addr}")).expect("url");

    let client = reqwest::Client::new();
    let result = fetch_range_and_maybe_append(
        &client, &storage, repo_id, &upstream, &path, None, "bytes=0-",
    )
    .await;
    assert!(result.is_err());
}
