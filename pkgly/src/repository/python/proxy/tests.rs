#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use url::Url;

#[test]
fn cache_path_for_simple_package() {
    let path = StoragePath::from("simple/Example_Pkg/example-1.0.0.whl");
    let cache = cache_path_for_python_proxy(&path).expect("cache path");
    assert_eq!(cache.to_string(), "packages/example-pkg/example-1.0.0.whl");
}

#[test]
fn cache_path_for_directory_returns_none() {
    let path = StoragePath::from("simple/example/");
    assert!(cache_path_for_python_proxy(&path).is_none());
}

#[test]
fn cache_path_preserves_existing_packages_path() {
    let path = StoragePath::from("packages/example/example-1.0.0.whl");
    let cache = cache_path_for_python_proxy(&path).expect("cache path");
    assert_eq!(cache.to_string(), "packages/example/example-1.0.0.whl");
}

#[test]
fn normalize_routes_injects_default_when_empty() {
    let routes = normalize_routes(Vec::new());
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0], DEFAULT_ROUTE.clone());
}

#[test]
fn normalize_routes_retains_existing_entries() {
    let custom = PythonProxyRoute {
        url: ProxyURL::try_from(String::from("https://internal.example/simple"))
            .expect("valid url"),
        name: Some("Internal".to_string()),
    };
    let routes = normalize_routes(vec![custom.clone()]);
    assert_eq!(routes, vec![custom]);
}

#[test]
fn request_repository_base_uses_virtual_context_independent_of_uri() {
    for repository in ["test-storage/python-virtual", "TEST-STORAGE/Python-Virtual"] {
        for package in ["demo", "demo/", "d%65mo", "d%65mo/"] {
            for route_prefix in ["/repositories", "/storages", ""] {
                let uri = format!("{route_prefix}/{repository}/simple/{package}");
                let (mut parts, ()) = http::Request::get(&uri)
                    .body(())
                    .expect("request")
                    .into_parts();
                parts.extensions.insert(VirtualRepositoryBasePath(
                    "/repositories/test-storage/python-virtual".to_string(),
                ));

                assert_eq!(
                    request_repository_base(
                        &parts,
                        "/repositories/test-storage/python-proxy".to_string()
                    ),
                    "/repositories/test-storage/python-virtual",
                    "virtual repository base for {uri}"
                );
            }
        }
    }
}

#[test]
fn request_repository_base_uses_proxy_identity_without_virtual_context() {
    for repository in ["test-storage/python-proxy", "TEST-STORAGE/Python-Proxy"] {
        for package in ["demo", "demo/", "d%65mo", "d%65mo/"] {
            for route_prefix in ["/repositories", "/storages", ""] {
                let uri = format!("{route_prefix}/{repository}/simple/{package}");
                let (parts, ()) = http::Request::get(&uri)
                    .body(())
                    .expect("request")
                    .into_parts();

                assert_eq!(
                    request_repository_base(
                        &parts,
                        "/repositories/test-storage/python-proxy".to_string()
                    ),
                    "/repositories/test-storage/python-proxy",
                    "proxy repository base for {uri}"
                );
            }
        }
    }
}

#[test]
fn rewrite_simple_html_uses_virtual_repository_base() {
    let upstream = Url::parse("https://files.pythonhosted.org/packages/demo/demo-1.0.whl")
        .expect("upstream url");

    let html = rewrite_simple_html(
        br#"<a href="https://files.pythonhosted.org/packages/demo/demo-1.0.whl?download=1#sha256=abc">demo</a>"#,
        "/repositories/test-storage/python-virtual",
        &upstream,
    )
    .expect("valid html");

    assert_eq!(
        std::str::from_utf8(&html).expect("rewritten html"),
        r#"<a href="/repositories/test-storage/python-virtual/packages/demo/demo-1.0.whl?download=1#sha256=abc">demo</a>"#
    );
}

#[test]
fn rewrite_simple_html_uses_proxy_repository_base() {
    let upstream = Url::parse("https://files.pythonhosted.org/packages/demo/demo-1.0.whl")
        .expect("upstream url");

    let html = rewrite_simple_html(
        br#"<a href="https://files.pythonhosted.org/packages/demo/demo-1.0.whl?download=1#sha256=def">demo</a>"#,
        "/repositories/test-storage/python-proxy",
        &upstream,
    )
    .expect("valid html");

    assert_eq!(
        std::str::from_utf8(&html).expect("rewritten html"),
        r#"<a href="/repositories/test-storage/python-proxy/packages/demo/demo-1.0.whl?download=1#sha256=def">demo</a>"#
    );
}

#[test]
fn rewrite_simple_html_handles_encoded_and_plain_upstream_link_forms() {
    let upstream = Url::parse("https://pypi.org/simple/demo/").expect("upstream url");

    for repository_base in [
        "/repositories/test-storage/python-proxy",
        "/repositories/test-storage/python-virtual",
    ] {
        for artifact in [
            "demo.whl?download=1#sha256=abc",
            "d%65mo.whl?download=a%2Fb#sha256=abc",
        ] {
            for href in [
                format!("../../packages/{artifact}"),
                format!("/packages/{artifact}"),
                format!("https://pypi.org/packages/{artifact}"),
            ] {
                let source = format!("<a href=\"{href}\">demo</a>");
                let rewritten = rewrite_simple_html(source.as_bytes(), repository_base, &upstream)
                    .expect("valid html");

                assert_eq!(
                    std::str::from_utf8(&rewritten).expect("rewritten html"),
                    format!("<a href=\"{repository_base}/packages/{artifact}\">demo</a>"),
                    "upstream link {href} with repository base {repository_base}"
                );
            }
        }
    }
}

fn metadata_path() -> StoragePath {
    StoragePath::from(
        "packages/bc/66/875d449b23194f45debb8a2b70c704217f0aa2700d967098b2e1b812dd44/parallel_ssh-2.12.0-py3-none-any.whl",
    )
}

#[test]
fn python_proxy_meta_from_cache_path_extracts_wheel_fields() {
    let path = metadata_path();
    let url = Url::parse("https://pypi.org/packages/example.whl").expect("url");
    let meta = super::python_proxy_meta_from_cache_path(&path, 2048, Some(&url)).expect("metadata");
    assert_eq!(meta.package_name, "parallel_ssh");
    assert_eq!(meta.package_key, "parallel-ssh");
    assert_eq!(meta.version.as_deref(), Some("2.12.0"));
    assert_eq!(meta.cache_path, path.to_string());
    assert_eq!(meta.size, Some(2048));
    assert_eq!(
        meta.upstream_url.as_deref(),
        Some("https://pypi.org/packages/example.whl")
    );
}

#[test]
fn python_proxy_meta_from_cache_path_handles_sdist_suffix() {
    let path = StoragePath::from("packages/ab/cd/ef/pkg-name-0.9.0.tar.gz");
    let meta = super::python_proxy_meta_from_cache_path(&path, 512, None).expect("metadata");
    assert_eq!(meta.package_name, "pkg-name");
    assert_eq!(meta.package_key, "pkg-name");
    assert_eq!(meta.version.as_deref(), Some("0.9.0"));
    assert_eq!(meta.cache_path, path.to_string());
    assert_eq!(meta.size, Some(512));
}

#[test]
fn python_proxy_meta_from_cache_path_accepts_v_prefixed_versions() {
    let path = StoragePath::from("packages/example/example-v1.0.0.whl");
    let meta = super::python_proxy_meta_from_cache_path(&path, 256, None).expect("metadata");
    assert_eq!(meta.version.as_deref(), Some("1.0.0"));
}

#[test]
fn python_proxy_key_from_cache_path_extracts_wheel_fields() {
    let path = metadata_path();
    let key = super::python_proxy_key_from_cache_path(&path).expect("key");
    assert_eq!(key.package_key, "parallel-ssh");
    assert_eq!(key.version.as_deref(), Some("2.12.0"));
    assert_eq!(key.cache_path, Some(path.to_string()));
}

use crate::repository::test_helpers::test_storage;
use http_body_util::BodyExt;
use nr_storage::{FileContent, Storage};
use uuid::Uuid;

async fn response_parts_and_body(response: RepoResponse) -> (StatusCode, http::HeaderMap, String) {
    let http_response = response.into_response_default();
    let (parts, body) = http_response.into_parts();
    let bytes = body.collect().await.expect("collect body").to_bytes();
    let text = String::from_utf8(bytes.to_vec()).expect("utf8 body");
    (parts.status, parts.headers, text)
}

#[test]
fn parse_simple_index_kind_matches_root_and_package_only() {
    assert_eq!(
        parse_simple_index_kind(&StoragePath::from("simple/")),
        Some(SimpleIndexKind::Root)
    );
    assert_eq!(
        parse_simple_index_kind(&StoragePath::from("simple/Example_Pkg/")),
        Some(SimpleIndexKind::Package("Example_Pkg".to_string()))
    );
    assert_eq!(
        parse_simple_index_kind(&StoragePath::from("simple/demo/extra/")),
        None
    );
    assert_eq!(
        parse_simple_index_kind(&StoragePath::from("packages/demo/")),
        None
    );
    assert_eq!(
        parse_simple_index_kind(&StoragePath::from("simple/demo/demo-1.0.whl")),
        None
    );
}

#[test]
fn simple_index_cache_path_uses_hidden_prefix_and_normalizes_package() {
    assert_eq!(
        simple_index_cache_path(&SimpleIndexKind::Root, SimpleIndexFormat::Html).to_string(),
        ".simple-index-cache/root.html"
    );
    assert_eq!(
        simple_index_cache_path(&SimpleIndexKind::Root, SimpleIndexFormat::Json).to_string(),
        ".simple-index-cache/root.json"
    );
    assert_eq!(
        simple_index_cache_path(
            &SimpleIndexKind::Package("My_Cool.Pkg".to_string()),
            SimpleIndexFormat::Html,
        )
        .to_string(),
        ".simple-index-cache/packages/my-cool-pkg.html"
    );
    assert_eq!(
        simple_index_cache_path(
            &SimpleIndexKind::Package("My_Cool.Pkg".to_string()),
            SimpleIndexFormat::Json,
        )
        .to_string(),
        ".simple-index-cache/packages/my-cool-pkg.json"
    );
}

#[test]
fn preferred_simple_index_format_respects_accept_header() {
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(None),
        SimpleIndexFormat::Html
    );
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(Some("text/html")),
        SimpleIndexFormat::Html
    );
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(Some("application/vnd.pypi.simple.v1+json")),
        SimpleIndexFormat::Json
    );
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(Some(
            "application/vnd.pypi.simple.v1+json, text/html;q=0.5"
        )),
        SimpleIndexFormat::Json
    );
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(Some(
            "application/vnd.pypi.simple.v1+json;q=0.5, text/html;q=0.9"
        )),
        SimpleIndexFormat::Html
    );
    assert_eq!(
        SimpleIndexFormat::preferred_from_accept(Some(
            "application/vnd.pypi.simple.v1+html, application/vnd.pypi.simple.v1+json;q=0.8"
        )),
        SimpleIndexFormat::Html
    );
}

#[tokio::test]
async fn cached_simple_index_serves_rewritten_html_and_json_on_fallback() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let kind = SimpleIndexKind::Package("Demo_Pkg".to_string());
    let upstream = Url::parse("https://pypi.org/simple/demo-pkg/").expect("url");

    let raw_html = br#"<!DOCTYPE html><html><body><a href="../../packages/demo-pkg/demo_pkg-1.0.0-py3-none-any.whl#sha256=deadbeef">demo_pkg-1.0.0-py3-none-any.whl</a></body></html>"#;
    save_cached_simple_index(
        &storage,
        repo_id,
        &kind,
        SimpleIndexFormat::Html,
        bytes::Bytes::from_static(raw_html),
        &upstream,
        Some("text/html; charset=utf-8"),
    )
    .await;

    let response = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/Demo_Pkg/"),
        "/repositories/test-storage/py-proxy",
        Some("text/html"),
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("fallback response");

    let (status, headers, body) = response_parts_and_body(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert!(
        body.contains(r#"href="/repositories/test-storage/py-proxy/packages/demo-pkg/demo_pkg-1.0.0-py3-none-any.whl#sha256=deadbeef""#),
        "unexpected body: {body}"
    );

    // HEAD returns 200 with empty body and Content-Length
    let head = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/Demo_Pkg/"),
        "/repositories/test-storage/py-proxy",
        Some("text/html"),
        false,
        false,
    )
    .await
    .expect("no error")
    .expect("head response");
    let (head_status, head_headers, head_body) = response_parts_and_body(head).await;
    assert_eq!(head_status, StatusCode::OK);
    assert!(head_body.is_empty());
    assert_eq!(
        head_headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok()),
        Some(body.len())
    );

    // Cached JSON index
    let raw_json = br#"{"meta":{"api-version":"1.1"},"name":"demo-pkg","files":[{"filename":"demo_pkg-1.0.0-py3-none-any.whl","url":"https://files.pythonhosted.org/packages/demo-pkg/demo_pkg-1.0.0-py3-none-any.whl","hashes":{"sha256":"deadbeef"}}]}"#;
    save_cached_simple_index(
        &storage,
        repo_id,
        &kind,
        SimpleIndexFormat::Json,
        bytes::Bytes::from_static(raw_json),
        &upstream,
        Some("application/vnd.pypi.simple.v1+json"),
    )
    .await;

    let json_response = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/demo-pkg/"),
        "/repositories/test-storage/py-proxy",
        Some("application/vnd.pypi.simple.v1+json"),
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("json fallback");
    let (j_status, j_headers, j_body) = response_parts_and_body(json_response).await;
    assert_eq!(j_status, StatusCode::OK);
    assert_eq!(
        j_headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/vnd.pypi.simple.v1+json")
    );
    let parsed: serde_json::Value = serde_json::from_str(&j_body).expect("valid json");
    assert_eq!(parsed["meta"]["api-version"].as_str(), Some("1.1"));
    assert_eq!(parsed["name"].as_str(), Some("demo-pkg"));
    assert_eq!(
        parsed["files"][0]["filename"].as_str(),
        Some("demo_pkg-1.0.0-py3-none-any.whl")
    );
    assert_eq!(
        parsed["files"][0]["hashes"]["sha256"].as_str(),
        Some("deadbeef")
    );
    assert_eq!(
        parsed["files"][0]["url"].as_str(),
        Some(
            "/repositories/test-storage/py-proxy/packages/demo-pkg/demo_pkg-1.0.0-py3-none-any.whl"
        )
    );
}

#[tokio::test]
async fn cached_simple_index_for_virtual_attaches_upstream_extension() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let kind = SimpleIndexKind::Package("demo".to_string());
    let upstream = Url::parse("https://pypi.org/simple/demo/").expect("url");
    let raw_html =
        br#"<html><body><a href="../../packages/demo/demo-1.0.whl">demo-1.0.whl</a></body></html>"#;

    save_cached_simple_index(
        &storage,
        repo_id,
        &kind,
        SimpleIndexFormat::Html,
        bytes::Bytes::from_static(raw_html),
        &upstream,
        Some("text/html"),
    )
    .await;

    let response = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/demo/"),
        "/repositories/test-storage/py-virtual",
        None,
        true,
        true,
    )
    .await
    .expect("no error")
    .expect("virtual fallback");

    let RepoResponse::Other(http_resp) = response else {
        panic!("expected Other response");
    };
    assert_eq!(http_resp.status(), StatusCode::OK);
    let ext = http_resp
        .extensions()
        .get::<UpstreamProjectIndex>()
        .expect("UpstreamProjectIndex extension");
    assert_eq!(ext.0, upstream);
}

#[tokio::test]
async fn synthesizes_package_html_and_json_from_cached_packages() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();
    let wheel_bytes = bytes::Bytes::from_static(b"fake-wheel-bytes");
    let sdist_bytes = bytes::Bytes::from_static(b"fake-sdist-bytes");

    storage
        .save_file(
            repo_id,
            FileContent::Bytes(wheel_bytes.clone()),
            &StoragePath::from("packages/example-pkg/example_pkg-1.0.0-py3-none-any.whl"),
        )
        .await
        .expect("save wheel");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(sdist_bytes),
            &StoragePath::from("packages/example-pkg/example-pkg-1.0.0.tar.gz"),
        )
        .await
        .expect("save sdist");

    let response = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/Example_Pkg/"),
        "/repositories/test-storage/py-proxy",
        None,
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("synthesized html");

    let (status, headers, body) = response_parts_and_body(response).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/html"))
    );
    assert!(body.contains(
        r#"href="../../packages/example-pkg/example_pkg-1.0.0-py3-none-any.whl#sha256="#
    ));
    assert!(body.contains(r#"href="../../packages/example-pkg/example-pkg-1.0.0.tar.gz#sha256="#));

    // JSON synthesis
    let json_response = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/Example_Pkg/"),
        "/repositories/test-storage/py-proxy",
        Some("application/vnd.pypi.simple.v1+json"),
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("synthesized json");

    let (j_status, j_headers, j_body) = response_parts_and_body(json_response).await;
    assert_eq!(j_status, StatusCode::OK);
    assert_eq!(
        j_headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/vnd.pypi.simple.v1+json")
    );
    let parsed: serde_json::Value = serde_json::from_str(&j_body).expect("valid json");
    assert_eq!(parsed["name"].as_str(), Some("example-pkg"));
    let files = parsed["files"].as_array().expect("files array");
    assert_eq!(files.len(), 2);
    assert_eq!(
        files[0]["url"].as_str(),
        Some("../../packages/example-pkg/example-pkg-1.0.0.tar.gz")
    );
    assert_eq!(
        files[1]["url"].as_str(),
        Some("../../packages/example-pkg/example_pkg-1.0.0-py3-none-any.whl")
    );
    assert!(
        files[1]["hashes"]["sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 64)
    );
}

#[tokio::test]
async fn synthesizes_root_index_from_cached_package_dirs_and_ignores_missing() {
    let storage = test_storage().await;
    let repo_id = Uuid::new_v4();

    // Empty storage -> None (so direct returns 404, virtual returns 502)
    let empty_root = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/"),
        "/repositories/test-storage/py-proxy",
        None,
        true,
        false,
    )
    .await
    .expect("no error");
    assert!(empty_root.is_none());

    let missing_pkg = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/nonexistent/"),
        "/repositories/test-storage/py-proxy",
        None,
        true,
        false,
    )
    .await
    .expect("no error");
    assert!(missing_pkg.is_none());

    storage
        .save_file(
            repo_id,
            FileContent::Bytes(bytes::Bytes::from_static(b"whl")),
            &StoragePath::from("packages/alpha/alpha-1.0.whl"),
        )
        .await
        .expect("save alpha");
    storage
        .save_file(
            repo_id,
            FileContent::Bytes(bytes::Bytes::from_static(b"whl")),
            &StoragePath::from("packages/beta/beta-2.0.whl"),
        )
        .await
        .expect("save beta");

    let root = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/"),
        "/repositories/test-storage/py-proxy",
        None,
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("root html");
    let (status, _, body) = response_parts_and_body(root).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#"<a href="alpha/">alpha</a>"#));
    assert!(body.contains(r#"<a href="beta/">beta</a>"#));

    let root_json = fallback_simple_index(
        &storage,
        repo_id,
        &StoragePath::from("simple/"),
        "/repositories/test-storage/py-proxy",
        Some("application/vnd.pypi.simple.v1+json"),
        true,
        false,
    )
    .await
    .expect("no error")
    .expect("root json");
    let (j_status, _, j_body) = response_parts_and_body(root_json).await;
    assert_eq!(j_status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&j_body).expect("json");
    assert_eq!(parsed["projects"][0]["name"].as_str(), Some("alpha"));
    assert_eq!(parsed["projects"][1]["name"].as_str(), Some("beta"));
}
