// ABOUTME: Tests outbound HTTP tracing, log sanitization, and egress enforcement.
// ABOUTME: Uses a real loopback listener to prove blocked literals are never contacted.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::{
    Context as OtelContext, global,
    trace::{SpanContext, TraceId, TraceState},
};
use reqwest::header::HeaderMap;
use url::Url;

use super::{inject_trace_headers, sanitize_url_for_logging};

#[test]
fn sanitize_url_removes_userinfo_and_redacts_sensitive_query_values() {
    let url = Url::parse("https://user:pass@example.com/path?token=abc&ok=1").expect("url");
    let sanitized = sanitize_url_for_logging(&url);
    assert!(!sanitized.contains("user:pass@"), "{sanitized}");
    assert!(
        sanitized.contains("token=%3Credacted%3E") || sanitized.contains("token=<redacted>"),
        "{sanitized}"
    );
    assert!(sanitized.contains("ok=1"), "{sanitized}");
}

#[test]
fn inject_trace_headers_adds_traceparent() {
    global::set_text_map_propagator(opentelemetry_sdk::propagation::TraceContextPropagator::new());

    let span_context = SpanContext::new(
        TraceId::from_u128(0x1234),
        opentelemetry::trace::SpanId::from_u64(0x5678),
        opentelemetry::trace::TraceFlags::SAMPLED,
        true,
        TraceState::default(),
    );
    let cx = OtelContext::new().with_remote_span_context(span_context);
    let mut headers = HeaderMap::new();
    inject_trace_headers(&cx, &mut headers);
    assert!(headers.contains_key("traceparent"));
}

#[tokio::test]
async fn send_blocks_initial_non_global_literal_before_connecting() {
    crate::utils::egress::install(&crate::app::config::EgressSettings::default())
        .expect("default egress policy");
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0")
        .await
        .expect("bind loopback listener");
    let address = listener.local_addr().expect("listener address");
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_for_server = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            accepted_for_server.fetch_add(1, Ordering::SeqCst);
            use tokio::io::AsyncWriteExt as _;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });

    let client = super::client_builder().build().expect("egress HTTP client");
    let error = super::send(&client, client.get(format!("http://{address}/")))
        .await
        .expect_err("non-global literal must be blocked");

    server.abort();
    assert!(
        crate::utils::egress::is_egress_blocked(&error),
        "unexpected error chain: {error:?}"
    );
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}

/// Request details recorded by [`spawn_recorder`].
#[derive(Default)]
struct Recorded {
    hits: AtomicUsize,
    authorization: std::sync::Mutex<Vec<Option<String>>>,
}

/// Serves `200 payload` on a loopback port and records each request.
async fn spawn_recorder(bind: &str) -> (std::net::SocketAddr, Arc<Recorded>) {
    let recorded = Arc::new(Recorded::default());
    let state = Arc::clone(&recorded);
    let app = axum::Router::new().fallback(move |headers: http::HeaderMap| {
        let state = Arc::clone(&state);
        async move {
            state.hits.fetch_add(1, Ordering::SeqCst);
            let authorization = headers
                .get(http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            if let Ok(mut seen) = state.authorization.lock() {
                seen.push(authorization);
            }
            "payload"
        }
    });
    let listener = tokio::net::TcpListener::bind(bind).await.expect("bind");
    let address = listener.local_addr().expect("listener address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, recorded)
}

/// Serves `302 Location: <target>` for every request on a loopback port.
async fn spawn_redirector(target: impl Fn(std::net::SocketAddr) -> String) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("listener address");
    let location = target(address);
    let app = axum::Router::new().fallback(move || {
        let location = location.clone();
        async move {
            (
                http::StatusCode::FOUND,
                [(http::header::LOCATION, location)],
            )
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

fn install_default_policy() {
    crate::utils::egress::install(&crate::app::config::EgressSettings::default())
        .expect("default egress policy");
}

#[tokio::test]
async fn redirect_to_an_allowed_host_is_followed_without_forwarding_authorization() {
    install_default_policy();
    let (objects, recorded) = spawn_recorder("127.0.0.1:0").await;
    let registry = spawn_redirector(|_| {
        format!("http://{objects}/bucket/vite-8.4.1.tgz?X-Amz-Signature=presigned")
    })
    .await;

    let client = super::client_builder().build().expect("egress HTTP client");
    let response = super::send(
        &client,
        client
            .get(format!("http://{registry}/vite/-/vite-8.4.1.tgz"))
            .header(http::header::AUTHORIZATION, "Bearer upstream-secret"),
    )
    .await
    .expect("redirect followed");

    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(response.text().await.expect("body"), "payload");
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        *recorded.authorization.lock().expect("recorded headers"),
        vec![None],
        "Authorization must not follow a redirect to another host or port"
    );
}

#[tokio::test]
async fn redirect_to_a_blocked_destination_fails_without_contacting_it() {
    install_default_policy();
    let (blocked, recorded) = spawn_recorder("0.0.0.0:0").await;
    let registry = spawn_redirector(|_| {
        format!(
            "http://0.0.0.0:{}/bucket/vite.tgz?X-Amz-Signature=presigned-secret",
            blocked.port()
        )
    })
    .await;

    let client = super::client_builder().build().expect("egress HTTP client");
    let error = super::send(&client, client.get(format!("http://{registry}/vite.tgz")))
        .await
        .expect_err("redirect to a non-global literal must be blocked");

    assert!(
        crate::utils::egress::is_egress_blocked(&error),
        "unexpected error chain: {error:?}"
    );
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 0);
    let rendered = format!("{error} {error:?}");
    assert!(
        !rendered.contains("presigned-secret"),
        "redirect target query leaked into the error: {rendered}"
    );
}

#[tokio::test]
async fn redirect_to_an_unsupported_scheme_is_blocked() {
    install_default_policy();
    let registry = spawn_redirector(|_| "ftp://files.example.test/vite.tgz".to_owned()).await;

    let client = super::client_builder().build().expect("egress HTTP client");
    let result = super::send(&client, client.get(format!("http://{registry}/vite.tgz"))).await;

    // reqwest refuses non-HTTP redirect targets itself or hands them to the
    // policy, which rejects the scheme. Either way no response is followed.
    match result {
        Err(_) => {}
        Ok(response) => assert_eq!(response.status(), http::StatusCode::FOUND),
    }
}

#[tokio::test]
async fn redirect_loops_stop_after_the_hop_limit() {
    install_default_policy();
    let registry = spawn_redirector(|own| format!("http://{own}/again")).await;

    let client = super::client_builder().build().expect("egress HTTP client");
    let response = super::send(&client, client.get(format!("http://{registry}/start")))
        .await
        .expect("the last redirect response is returned");

    assert_eq!(response.status(), http::StatusCode::FOUND);
}

#[tokio::test]
async fn request_errors_do_not_expose_the_failing_url() {
    install_default_policy();
    // Nothing listens on this port: the connection is refused.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("listener address");
    drop(listener);

    let client = super::client_builder().build().expect("egress HTTP client");
    let error = super::send(
        &client,
        client.get(format!(
            "http://{address}/object?X-Amz-Signature=presigned-secret"
        )),
    )
    .await
    .expect_err("connection refused");

    let rendered = format!("{error} {error:?}");
    assert!(!rendered.contains("presigned-secret"), "{rendered}");
}

fn scope(prefixes: &[&str]) -> super::UrlScope {
    super::UrlScope::new(
        prefixes
            .iter()
            .map(|prefix| Url::parse(prefix).expect("prefix")),
    )
}

#[test]
fn url_scope_matches_origin_and_whole_path_segments() {
    let scope = scope(&["https://registry.example.com/npm/", "http://127.0.0.1:8080"]);
    for inside in [
        "https://registry.example.com/npm",
        "https://registry.example.com/npm/vite/-/vite-1.0.0.tgz",
        "https://registry.example.com:443/npm/vite?x=1",
        "http://127.0.0.1:8080/anything/at/all",
    ] {
        assert!(
            scope.contains(&Url::parse(inside).expect("url")),
            "{inside}"
        );
    }
    for outside in [
        "https://registry.example.com/",
        "https://registry.example.com/npm-private/vite",
        "https://registry.example.com/npm/../admin",
        "https://registry.example.com/npm/%2e%2e/admin",
        "https://registry.example.com/npm/a%2F..%2F..%2Fadmin",
        "http://registry.example.com/npm/vite",
        "https://registry.example.com:8443/npm/vite",
        "https://registry.example.com.evil.test/npm/vite",
        "http://127.0.0.1:8081/",
        "http://127.0.0.1/",
    ] {
        assert!(
            !scope.contains(&Url::parse(outside).expect("url")),
            "{outside}"
        );
    }
    let origin = super::UrlScope::origin_of(
        &Url::parse("https://api.nuget.org/v3/index.json?x=1").expect("url"),
    );
    assert!(origin.contains(&Url::parse("https://api.nuget.org/v3-flatcontainer/a").expect("url")));
    assert!(!origin.contains(&Url::parse("https://nuget.org/").expect("url")));
}

fn scoped_clients() -> super::ScopedClients {
    install_default_policy();
    super::ScopedClients::build("pkgly-test").expect("scoped clients")
}

/// The loopback test servers are reachable through the instance-wide egress
/// policy (the test policy allows 127.0.0.1), like an internal service that an
/// operator allowed for some other integration. That must not be enough.
#[tokio::test]
async fn scoped_redirect_to_a_globally_allowed_private_host_outside_the_scope_is_refused() {
    let clients = scoped_clients();
    let (internal, recorded) = spawn_recorder("127.0.0.1:0").await;
    let registry = spawn_redirector(|_| format!("http://{internal}/internal/secret")).await;
    let scope = scope(&[&format!("http://{registry}/")]);
    let start = Url::parse(&format!("http://{registry}/vite.tgz")).expect("url");

    for outside in [super::OutOfScope::PublicOnly, super::OutOfScope::Refuse] {
        let error = clients
            .get(start.clone(), &scope, outside)
            .await
            .expect_err("out-of-scope private destination must be refused");
        assert!(
            crate::utils::egress::is_egress_blocked(&error),
            "{outside:?}: {error:?}"
        );
    }
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn scoped_redirect_to_a_public_host_is_followed_only_when_the_caller_allows_it() {
    let clients = scoped_clients();
    let (objects, recorded) = spawn_recorder("127.0.0.1:0").await;
    // Stand-in for public object storage (R2, S3).
    crate::utils::egress::test_public::mark(objects);
    let registry =
        spawn_redirector(|_| format!("http://{objects}/bucket/vite.tgz?X-Amz-Signature=s")).await;
    let scope = scope(&[&format!("http://{registry}/")]);
    let start = Url::parse(&format!("http://{registry}/vite.tgz")).expect("url");

    let response = clients
        .get(start.clone(), &scope, super::OutOfScope::PublicOnly)
        .await
        .expect("public redirect target is followed");
    assert_eq!(response.text().await.expect("body"), "payload");
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 1);

    let error = clients
        .get(start, &scope, super::OutOfScope::Refuse)
        .await
        .expect_err("a metadata-directed fetch may not leave the scope");
    assert!(crate::utils::egress::is_egress_blocked(&error), "{error:?}");
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn scoped_redirect_inside_the_scope_is_followed() {
    let clients = scoped_clients();
    let (objects, recorded) = spawn_recorder("127.0.0.1:0").await;
    let registry = spawn_redirector(|_| format!("http://{objects}/blobs/vite.tgz")).await;
    let scope = scope(&[
        &format!("http://{registry}/"),
        &format!("http://{objects}/blobs/"),
    ]);
    let start = Url::parse(&format!("http://{registry}/vite.tgz")).expect("url");

    let response = clients
        .get(start, &scope, super::OutOfScope::Refuse)
        .await
        .expect("in-scope redirect is followed");
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn scoped_requests_refuse_an_initial_url_outside_the_scope() {
    let clients = scoped_clients();
    let (internal, recorded) = spawn_recorder("127.0.0.1:0").await;
    let scope = scope(&["https://registry.example.com/npm/"]);
    let start = Url::parse(&format!("http://{internal}/x")).expect("url");

    for outside in [super::OutOfScope::PublicOnly, super::OutOfScope::Refuse] {
        assert!(clients.get(start.clone(), &scope, outside).await.is_err());
    }
    assert_eq!(recorded.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn scoped_redirect_loops_stop_after_the_hop_limit() {
    let clients = scoped_clients();
    let registry = spawn_redirector(|own| format!("http://{own}/again")).await;
    let scope = scope(&[&format!("http://{registry}/")]);
    let start = Url::parse(&format!("http://{registry}/start")).expect("url");

    let response = clients
        .get(start, &scope, super::OutOfScope::Refuse)
        .await
        .expect("the last redirect response is returned");
    assert_eq!(response.status(), http::StatusCode::FOUND);
}

#[test]
fn public_url_validation_ignores_private_egress_exceptions() {
    let policy =
        crate::utils::egress::EgressPolicy::from_settings(&crate::app::config::EgressSettings {
            allowed_hosts: vec!["10.0.0.5".into()],
            allowed_cidrs: vec!["10.0.0.0/8".into()],
        })
        .expect("policy");
    let internal = Url::parse("http://10.0.0.5:8080/x").expect("url");
    assert!(policy.validate_url(&internal).is_ok());
    assert!(policy.validate_public_url(&internal).is_err());
    assert!(
        policy
            .validate_public_url(&Url::parse("https://8.8.8.8/").expect("url"))
            .is_ok()
    );
    assert!(
        policy
            .validate_public_url(&Url::parse("ftp://8.8.8.8/").expect("url"))
            .is_err()
    );
    assert!(
        policy
            .validate_public_url(&Url::parse("https://user:pw@8.8.8.8/").expect("url"))
            .is_err()
    );
}
