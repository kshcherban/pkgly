// ABOUTME: Parses and merges Python Simple API project indexes.
// ABOUTME: Preserves installer metadata and resolves artifact URLs for virtual repositories.
use axum::body::Body;
use bytes::{Buf, BytesMut};
use futures::TryStreamExt;
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

use crate::repository::python::utils::{html_escape, normalize_package_name};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleIndexLink {
    pub href: String,
    pub text: String,
    pub requires_python: Option<String>,
    pub yanked: Option<String>,
}

static ANCHOR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<a\s+((?:"[^"]*"|'[^']*'|[^"'<>])+?)>([^<]*)</a>"#)
        .unwrap_or_else(|e| panic!("invalid anchor regex: {e}"))
});
static ATTRIBUTE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^\s=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s]+)))?"#)
        .unwrap_or_else(|e| panic!("invalid attribute regex: {e}"))
});
static ANCHOR_END_REGEX: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r"(?i)</a>").unwrap_or_else(|e| panic!("invalid end tag regex: {e}"))
});

// The merge and its cache still retain the resulting links and rendered index in memory.
const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum SimpleIndexError {
    #[error("could not read index body: {0}")]
    Body(#[from] axum::Error),
    #[error("index body is not UTF-8: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("index body exceeds {MAX_INDEX_BYTES} bytes")]
    TooLarge,
}

pub(super) async fn read_simple_index_links(
    body: Body,
) -> Result<Vec<SimpleIndexLink>, SimpleIndexError> {
    let mut stream = body.into_data_stream();
    let mut pending = BytesMut::new();
    let mut links = Vec::new();
    let mut total_bytes = 0;
    while let Some(chunk) = stream.try_next().await? {
        total_bytes += chunk.len();
        if total_bytes > MAX_INDEX_BYTES {
            return Err(SimpleIndexError::TooLarge);
        }

        let search_start = pending.len().saturating_sub(3);
        pending.extend_from_slice(&chunk);
        let Some(end) = ANCHOR_END_REGEX.find_iter(&pending[search_start..]).last() else {
            continue;
        };
        let html = std::str::from_utf8(&pending[..search_start + end.end()])?;
        let consumed = parse_simple_index_links(html, &mut links);
        pending.advance(consumed);
    }
    parse_simple_index_links(std::str::from_utf8(&pending)?, &mut links);
    Ok(links)
}

pub(super) fn parse_simple_index_links(html: &str, links: &mut Vec<SimpleIndexLink>) -> usize {
    let mut consumed = 0;
    for caps in ANCHOR_REGEX.captures_iter(html) {
        let Some(anchor) = caps.get(0) else { continue };
        consumed = anchor.end();
        let (_, [attributes, text]) = caps.extract();
        let mut href = None;
        let mut requires_python = None;
        let mut yanked = None;
        for attr in ATTRIBUTE_REGEX.captures_iter(attributes) {
            let name = &attr[1];
            let value = (2..=4)
                .find_map(|index| attr.get(index))
                .map_or("", |m| m.as_str());
            if name.eq_ignore_ascii_case("href") && !value.trim().is_empty() {
                href = Some(html_unescape_basic(value.trim()));
            } else if name.eq_ignore_ascii_case("data-requires-python") && !value.trim().is_empty()
            {
                requires_python = Some(html_unescape_basic(value.trim()));
            } else if name.eq_ignore_ascii_case("data-yanked") {
                yanked = Some(html_unescape_basic(value));
            }
        }
        if let Some(href) = href {
            links.push(SimpleIndexLink {
                href,
                text: html_unescape_basic(text.trim()),
                requires_python,
                yanked,
            });
        }
    }
    consumed
}

fn html_unescape_basic(input: &str) -> String {
    let mut out = input.replace("&lt;", "<");
    out = out.replace("&gt;", ">");
    out = out.replace("&quot;", "\"");
    out = out.replace("&#x27;", "'");
    out = out.replace("&#39;", "'");
    out.replace("&amp;", "&")
}

/// Merge member package links into a simple index with relative links resolved
/// under the canonical repository base.
pub fn build_simple_index_html(
    display_name: &str,
    canonical_repository_base: &str,
    member_links: Vec<(u32, String, Vec<SimpleIndexLink>)>,
) -> String {
    let normalized_package = normalize_package_name(display_name);
    let mut rows = Vec::new();
    for (priority, member_name, links) in member_links {
        for link in links {
            let link = SimpleIndexLink {
                href: canonicalize_member_link(
                    &link.href,
                    canonical_repository_base,
                    &normalized_package,
                ),
                ..link
            };
            rows.push((priority, member_name.clone(), link));
        }
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.text.cmp(&b.2.text))
    });

    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for (_, _, link) in rows {
        let key = dedup_key(&link.href);
        if !seen.insert(key) {
            continue;
        }
        merged.push(link);
    }

    let mut body = format!(
        "<!DOCTYPE html>\n<html>\n  <head>\n    <meta charset=\"utf-8\">\n    <title>Links for {}</title>\n  </head>\n  <body>\n    <h1>Links for {}</h1>\n",
        html_escape(display_name),
        html_escape(display_name)
    );

    if merged.is_empty() {
        body.push_str("    <p>No files available.</p>\n");
    } else {
        for link in merged {
            body.push_str("    <a href=\"");
            body.push_str(&html_escape(&link.href));
            body.push('"');
            if let Some(rp) = link.requires_python.as_deref() {
                body.push_str(" data-requires-python=\"");
                body.push_str(&html_escape(rp));
                body.push('"');
            }
            if let Some(reason) = link.yanked.as_deref() {
                body.push_str(" data-yanked=\"");
                body.push_str(&html_escape(reason));
                body.push('"');
            }
            body.push('>');
            body.push_str(&html_escape(&link.text));
            body.push_str("</a><br/>\n");
        }
    }

    body.push_str("  </body>\n</html>\n");
    body
}

fn dedup_key(href: &str) -> String {
    href.split('#').next().unwrap_or(href).to_string()
}

fn canonicalize_member_link(
    href: &str,
    canonical_repository_base: &str,
    normalized_package: &str,
) -> String {
    if href.starts_with('/') || is_absolute_link(href) {
        return href.to_string();
    }

    // Resolve relative links with a placeholder origin. Return only the path, query, and fragment.
    let package_index_url =
        format!("https://pkgly.invalid{canonical_repository_base}/simple/{normalized_package}/");
    let Ok(package_index_url) = Url::parse(&package_index_url) else {
        return href.to_string();
    };
    let Ok(artifact_url) = package_index_url.join(href) else {
        return href.to_string();
    };
    root_relative_href(&artifact_url)
}

fn is_absolute_link(href: &str) -> bool {
    Url::parse(href).is_ok_and(|url| !url.scheme().is_empty()) || href.starts_with("//")
}

fn root_relative_href(url: &Url) -> String {
    let mut href = url.path().to_string();
    if let Some(query) = url.query() {
        href.push('?');
        href.push_str(query);
    }
    if let Some(fragment) = url.fragment() {
        href.push('#');
        href.push_str(fragment);
    }
    href
}
