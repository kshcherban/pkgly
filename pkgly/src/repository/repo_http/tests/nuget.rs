// ABOUTME: Tests the NuGet proxy end to end against a fake upstream feed.
// ABOUTME: Covers registration pages, the release age policy and unlisted versions.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use std::{
    collections::HashMap,
    io::Write,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use super::*;
use crate::repository::{
    NewRepository, RepositoryAuthConfigType, nuget::NugetRepositoryConfigType,
};
use axum::{Router, extract::State, response::IntoResponse};
use serde_json::{Value, json};

const OLD: &str = "2020-01-01T00:00:00+00:00";
const SENTINEL: &str = "1900-01-01T00:00:00+00:00";
const OLD_COMMIT: &str = "2020.06.01.00.00.00";

/// Documents served by the fake feed, keyed by request path, and the paths
/// that were requested.
#[derive(Default)]
struct FakeFeed {
    documents: HashMap<String, Value>,
    requests: Mutex<Vec<String>>,
}

impl FakeFeed {
    fn requested(&self, prefix: &str) -> Vec<String> {
        let mut paths: Vec<String> = self
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.starts_with(prefix))
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}

fn gzip(value: &Value) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(value.to_string().as_bytes()).unwrap();
    encoder.finish().unwrap()
}

async fn serve_feed(State(feed): State<Arc<FakeFeed>>, uri: http::Uri) -> axum::response::Response {
    let path = uri.path().to_owned();
    feed.requests.lock().unwrap().push(path.clone());
    if path.starts_with("/reg2/broken/") {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match feed.documents.get(&path) {
        // Like nuget.org, the SemVer 2.0 hive is always gzip-encoded.
        Some(document) if path.starts_with("/reg2/") => {
            ([(http::header::CONTENT_ENCODING, "gzip")], gzip(document)).into_response()
        }
        Some(document) => axum::Json(document.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A registration leaf. `commit` is the catalog commit stamp of its entry.
fn leaf(base: &str, hive: &str, version: &str, published: &str, commit: &str) -> Value {
    json!({
        "@id": format!("{base}/{hive}/demo/{version}.json"),
        "catalogEntry": {
            "@id": format!("{base}/catalog/data/{commit}/demo.{version}.json"),
            "id": "Demo",
            "version": version,
            "listed": published != SENTINEL,
            "published": published,
        },
        "packageContent": format!("{base}/flat/demo/{version}/demo.{version}.nupkg"),
        "registration": format!("{base}/{hive}/demo/index.json"),
    })
}

fn page(base: &str, hive: &str, leaves: Vec<Value>) -> (String, Value) {
    let version = |leaf: &Value| leaf["catalogEntry"]["version"].as_str().unwrap().to_owned();
    let (lower, upper) = (version(&leaves[0]), version(&leaves[leaves.len() - 1]));
    let path = format!("/{hive}/demo/page/{lower}/{upper}.json");
    let document = json!({
        "@id": format!("{base}{path}"),
        "count": leaves.len(),
        "lower": lower,
        "upper": upper,
        "parent": format!("{base}/{hive}/demo/index.json"),
        "items": leaves,
    });
    (path, document)
}

/// Builds the fake feed. Versions of `demo`, with a 72 hour policy:
///
/// - `1.0.0` listed, old: served.
/// - `1.1.0` unlisted, catalog entry committed long ago: served, no lookup.
/// - `1.2.0` unlisted recently, really created long ago: served after a lookup.
/// - `2.0.0` listed, old: served.
/// - `2.1.0` published and unlisted inside the window: blocked.
/// - `2.2.0` listed, fresh: blocked.
/// - `3.0.0` listed, fresh, alone on its page: blocked, page dropped.
async fn fake_feed() -> (SocketAddr, Arc<FakeFeed>) {
    fake_feed_with_catalog(None).await
}

/// Like [`fake_feed`], with the catalog (service index resource and every
/// `catalogEntry.@id`) moved to `catalog_origin` when given.
async fn fake_feed_with_catalog(catalog_origin: Option<SocketAddr>) -> (SocketAddr, Arc<FakeFeed>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let fresh = chrono::Utc::now().to_rfc3339();
    let recent_commit = chrono::Utc::now().format("%Y.%m.%d.%H.%M.%S").to_string();
    let mut documents = HashMap::new();

    documents.insert(
        "/v3/index.json".to_owned(),
        json!({ "version": "3.0.0", "resources": [
            { "@id": format!("{base}/flat/"), "@type": "PackageBaseAddress/3.0.0" },
            { "@id": format!("{base}/reg1/"), "@type": "RegistrationsBaseUrl" },
            { "@id": format!("{base}/reg2/"), "@type": "RegistrationsBaseUrl/3.6.0" },
            { "@id": format!("{base}/catalog/index.json"), "@type": "Catalog/3.0.0" },
        ]}),
    );
    documents.insert(
        "/flat/demo/index.json".to_owned(),
        json!({ "versions": ["1.0.0", "1.1.0", "1.2.0", "2.0.0", "2.1.0", "2.2.0", "3.0.0"] }),
    );
    documents.insert(
        "/flat/broken/index.json".to_owned(),
        json!({ "versions": ["1.0.0"] }),
    );

    let pages = vec![
        page(
            &base,
            "reg2",
            vec![
                leaf(&base, "reg2", "1.0.0", OLD, OLD_COMMIT),
                leaf(&base, "reg2", "1.1.0", SENTINEL, OLD_COMMIT),
                leaf(&base, "reg2", "1.2.0", SENTINEL, &recent_commit),
            ],
        ),
        page(
            &base,
            "reg2",
            vec![
                leaf(&base, "reg2", "2.0.0", OLD, OLD_COMMIT),
                leaf(&base, "reg2", "2.1.0", SENTINEL, &recent_commit),
                leaf(&base, "reg2", "2.2.0", &fresh, &recent_commit),
            ],
        ),
        page(
            &base,
            "reg2",
            vec![leaf(&base, "reg2", "3.0.0", &fresh, &recent_commit)],
        ),
    ];
    let stubs: Vec<Value> = pages
        .iter()
        .map(|(_, document)| {
            let mut stub = document.clone();
            stub.as_object_mut().unwrap().remove("items");
            stub.as_object_mut().unwrap().remove("parent");
            stub
        })
        .collect();
    documents.insert(
        "/reg2/demo/index.json".to_owned(),
        json!({ "count": stubs.len(), "items": stubs }),
    );
    for (path, document) in pages {
        for item in document["items"].as_array().unwrap() {
            let version = item["catalogEntry"]["version"].as_str().unwrap();
            documents.insert(format!("/reg2/demo/{version}.json"), item.clone());
        }
        documents.insert(path, document);
    }
    for (version, created) in [("1.2.0", OLD.to_owned()), ("2.1.0", fresh.clone())] {
        documents.insert(
            format!("/catalog/data/{recent_commit}/demo.{version}.json"),
            json!({ "created": created, "published": "1900-01-01T00:00:00Z", "listed": false }),
        );
    }
    // Only the legacy hive has this page: an index cached by an older release
    // may still link to it.
    let (legacy_path, legacy_page) = page(
        &base,
        "reg1",
        vec![leaf(&base, "reg1", "0.5.0", OLD, OLD_COMMIT)],
    );
    documents.insert(legacy_path.replace("/demo/", "/legacy/"), legacy_page);

    if let Some(origin) = catalog_origin {
        for document in documents.values_mut() {
            let moved = document.to_string().replace(
                &format!("{base}/catalog/"),
                &format!("http://{origin}/catalog/"),
            );
            *document = serde_json::from_str(&moved).unwrap();
        }
    }
    let feed = Arc::new(FakeFeed {
        documents,
        requests: Mutex::default(),
    });
    let app = Router::new()
        .fallback(serve_feed)
        .with_state(Arc::clone(&feed));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, feed)
}

async fn nuget_proxy_site(db: &TestDb, root: &std::path::Path, upstream: SocketAddr) -> Pkgly {
    let storage = NewDBStorage::new(
        "Local".into(),
        StorageName::new("nuget-test".into()).unwrap(),
        json!({"type":"Local","settings":{"path":root.join("files")}}),
    )
    .insert(&db.pool)
    .await
    .unwrap()
    .unwrap();
    NewRepository {
        name: "proxy".into(),
        uuid: Uuid::new_v4(),
        repository_type: "nuget".into(),
        configs: ahash::HashMap::from_iter([
            (
                NugetRepositoryConfigType::get_type_static().into(),
                json!({"type":"Proxy","config":{
                    "upstream_url": format!("http://{upstream}/v3/index.json"),
                    "minimum_release_age_hours": 72,
                    "release_age_exclusions": ["legacy"]
                }}),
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

async fn nuget_get(site: &Pkgly, path: &str) -> (StatusCode, String) {
    let request = http::Request::builder()
        .method(Method::GET)
        .uri(format!("/repositories/nuget-test/proxy/{path}"))
        .header(http::header::HOST, "pkgly.test")
        .body(Body::empty())
        .unwrap();
    let response = handle_repo_request_core(
        site.clone(),
        RepoRequestPath {
            storage: "nuget-test".into(),
            repository: "proxy".into(),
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
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn nuget_json(site: &Pkgly, path: &str) -> Value {
    let (status, body) = nuget_get(site, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn versions(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|leaf| leaf["catalogEntry"]["version"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn nuget_proxy_serves_filtered_registration_pages_and_blocks_recently_unlisted_versions() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let (upstream, feed) = fake_feed().await;
    let site = nuget_proxy_site(&db, root.path(), upstream).await;
    let blocked = "newer than this proxy's minimum release age";

    // The index advertises only pages with something left, with bounds and
    // counts that do not name hidden versions.
    let index = nuget_json(&site, "v3/registration/demo/index.json").await;
    assert_eq!(index["count"], 2);
    let pages = index["items"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(
        (&pages[0]["lower"], &pages[0]["upper"], &pages[0]["count"]),
        (&json!("1.0.0"), &json!("1.2.0"), &json!(3))
    );
    assert_eq!(
        (&pages[1]["lower"], &pages[1]["upper"], &pages[1]["count"]),
        (&json!("2.0.0"), &json!("2.0.0"), &json!(1))
    );

    // Page URLs point back at this proxy and resolve (they used to answer
    // `404 Unsupported NuGet path`).
    let mut served = Vec::new();
    for stub in pages {
        let id = stub["@id"].as_str().unwrap();
        let (_, path) = id
            .split_once("/repositories/nuget-test/proxy/")
            .unwrap_or_else(|| panic!("page URL is not local: {id}"));
        assert!(path.starts_with("v3/registration/demo/page/"), "{path}");
        served.push(nuget_json(&site, path).await);
    }
    assert_eq!(versions(&served[0]), ["1.0.0", "1.1.0", "1.2.0"]);
    assert_eq!(versions(&served[1]), ["2.0.0"]);
    assert_eq!(served[1]["count"], 1);
    assert_eq!(served[1]["lower"], "2.0.0");
    assert_eq!(served[1]["upper"], "2.0.0");
    let content = served[1]["items"][0]["packageContent"].as_str().unwrap();
    assert!(
        content.ends_with(
            "/repositories/nuget-test/proxy/v3/flatcontainer/demo/2.0.0/demo.2.0.0.nupkg"
        ),
        "{content}"
    );
    let text = served[1].to_string();
    assert!(
        !text.contains("/reg2/") && !text.contains("/flat/"),
        "{text}"
    );

    // A page with nothing eligible left is refused, not served empty.
    let (status, body) = nuget_get(&site, "v3/registration/demo/page/3.0.0/3.0.0.json").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains(blocked), "{body}");

    // Flat container and direct downloads agree with the registration.
    let flat = nuget_json(&site, "v3/flatcontainer/demo/index.json").await;
    assert_eq!(
        flat["versions"],
        json!(["1.0.0", "1.1.0", "1.2.0", "2.0.0"])
    );
    for path in [
        // Published and unlisted inside the window: the 1900 placeholder must
        // not make it look old.
        "v3/flatcontainer/demo/2.1.0/demo.2.1.0.nupkg",
        "v3/flatcontainer/demo/2.1.0/demo.nuspec",
        "v3/registration/demo/2.1.0.json",
        "v3/flatcontainer/demo/2.2.0/demo.2.2.0.nupkg",
        "v3/registration/demo/3.0.0.json",
    ] {
        let (status, body) = nuget_get(&site, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(body.contains(blocked), "{path}: {body}");
    }
    // A trailing slash is the same resource: same decision, not a way around.
    for path in [
        "v3/flatcontainer/demo/2.1.0/demo.2.1.0.nupkg/",
        "v3/flatcontainer/demo/2.2.0/demo.nuspec/",
        "v3/registration/demo/2.2.0.json/",
        "v3/registration/demo/page/3.0.0/3.0.0.json/",
    ] {
        let (status, body) = nuget_get(&site, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(body.contains(blocked), "{path}: {body}");
    }
    let flat = nuget_json(&site, "v3/flatcontainer/demo/index.json/").await;
    assert_eq!(
        flat["versions"],
        json!(["1.0.0", "1.1.0", "1.2.0", "2.0.0"])
    );
    let index = nuget_json(&site, "v3/registration/demo/index.json/").await;
    assert_eq!(index["count"], 2);

    let leaf = nuget_json(&site, "v3/registration/demo/1.2.0.json").await;
    assert_eq!(leaf["catalogEntry"]["version"], "1.2.0");

    // Catalog lookups happen only for unlisted versions whose catalog entry
    // is too recent to prove their age, and only once each.
    let lookups = feed.requested("/catalog/");
    assert_eq!(lookups.len(), 2, "{lookups:?}");
    assert!(
        lookups
            .iter()
            .any(|path| path.ends_with("/demo.1.2.0.json"))
    );
    assert!(
        lookups
            .iter()
            .any(|path| path.ends_with("/demo.2.1.0.json"))
    );
    let total = feed
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|path| path.starts_with("/catalog/"))
        .count();
    assert_eq!(total, 2);
    // Registration documents come from the SemVer 2.0 hive.
    assert!(feed.requested("/reg1/demo/").is_empty());
}

#[tokio::test]
async fn nuget_proxy_reports_unverifiable_release_age_as_bad_gateway_and_reads_the_legacy_hive() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();
    let (upstream, feed) = fake_feed().await;
    let site = nuget_proxy_site(&db, root.path(), upstream).await;

    // The upstream registration is failing: fail closed, but say so.
    for path in [
        "v3/flatcontainer/broken/index.json",
        "v3/flatcontainer/broken/1.0.0/broken.1.0.0.nupkg",
        "v3/registration/broken/index.json",
    ] {
        let (status, body) = nuget_get(&site, path).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{path}: {body}");
        assert!(
            body.contains("Minimum release age could not be verified"),
            "{path}: {body}"
        );
    }

    // A page that only exists in the first RegistrationsBaseUrl hive is still
    // reachable (package excluded from the policy, so it is served as-is).
    let page = nuget_json(&site, "v3/registration/legacy/page/0.5.0/0.5.0.json").await;
    assert_eq!(versions(&page), ["0.5.0"]);
    assert_eq!(
        feed.requested("/reg"),
        [
            "/reg1/legacy/page/0.5.0/0.5.0.json",
            "/reg2/broken/index.json",
            "/reg2/legacy/page/0.5.0/0.5.0.json",
        ]
    );
}

/// The service index and registration documents are upstream metadata. A
/// resource they place on another host is only fetched if that host is public:
/// a private destination allowed by the instance-wide egress policy (here a
/// second loopback server) is outside this repository's scope.
#[tokio::test]
async fn nuget_proxy_does_not_follow_metadata_to_private_hosts_outside_the_upstream_origin() {
    let _guard = DB_LOCK.lock().await;
    let db = fresh_db().await;
    let root = tempfile::tempdir().unwrap();

    let hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&hits);
    let internal_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal = internal_listener.local_addr().unwrap();
    let app = Router::new().fallback(move |uri: http::Uri| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(uri.path().to_owned());
            axum::Json(json!({ "created": OLD }))
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(internal_listener, app).await;
    });

    let (upstream, _feed) = fake_feed_with_catalog(Some(internal)).await;
    let site = nuget_proxy_site(&db, root.path(), upstream).await;

    // 1.2.0 needs a catalog lookup to prove its age. The catalog is on the
    // internal host, so the lookup is refused and the version stays blocked.
    let flat = nuget_json(&site, "v3/flatcontainer/demo/index.json").await;
    assert_eq!(flat["versions"], json!(["1.0.0", "1.1.0", "2.0.0"]));
    let (status, body) = nuget_get(&site, "v3/flatcontainer/demo/1.2.0/demo.1.2.0.nupkg").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("minimum release age"), "{body}");

    let hits = hits.lock().unwrap().clone();
    assert!(hits.is_empty(), "internal host was contacted: {hits:?}");
}
