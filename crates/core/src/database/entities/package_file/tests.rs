// ABOUTME: Tests package catalog normalization and ordering expressions.
// ABOUTME: Verifies stable sorting and digest handling.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::{
    PackageFileSortBy, SortDirection, file_name_from_path, normalize_digest, sort_expression,
};

#[test]
fn normalize_digest_recognizes_only_known_bare_hex_lengths() {
    for (length, algorithm) in [(40, "sha1"), (64, "sha256")] {
        let hash = "AB".repeat(length / 2);
        assert_eq!(
            normalize_digest(Some(&hash)),
            Some(format!("{algorithm}:{}", hash.to_lowercase()))
        );
    }
    for value in [
        "deadbeef",
        &"z".repeat(64),
        "vendor:NonHex",
        "sha512-!bad",
        "sha256-",
        "unknown-QQ==",
    ] {
        assert_eq!(normalize_digest(Some(value)).as_deref(), Some(value));
    }
    assert_eq!(
        normalize_digest(Some(" sha512:ABCD ")).as_deref(),
        Some("sha512:abcd")
    );
    assert_eq!(normalize_digest(None), None);
    assert_eq!(normalize_digest(Some("  ")), None);
}

#[test]
fn normalize_digest_decodes_padded_and_unpadded_sri() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    for (algorithm, length) in [("sha1", 20), ("sha256", 32), ("sha384", 48), ("sha512", 64)] {
        let encoded = STANDARD.encode(vec![0xab; length]);
        for payload in [encoded.as_str(), encoded.trim_end_matches('=')] {
            let sri = format!("{algorithm}-{payload}");
            assert_eq!(
                normalize_digest(Some(&sri)),
                Some(format!("{algorithm}:{}", "ab".repeat(length)))
            );
        }
    }
}

#[test]
fn file_name_from_path_uses_last_segment() {
    assert_eq!(
        file_name_from_path("packages/acme/acme-1.0.0.tgz", "fallback"),
        "acme-1.0.0.tgz"
    );
    assert_eq!(file_name_from_path("", "fallback"), "fallback");
}

#[test]
fn sort_expression_covers_all_variants() {
    assert_eq!(sort_expression(PackageFileSortBy::Modified), "modified_at");
    assert_eq!(
        sort_expression(PackageFileSortBy::Package),
        "LOWER(package) COLLATE \"C\""
    );
    assert_eq!(
        sort_expression(PackageFileSortBy::Name),
        "LOWER(name) COLLATE \"C\""
    );
    assert_eq!(
        sort_expression(PackageFileSortBy::Size),
        "COALESCE(docker_referenced_size(repository_id, path), size_bytes)"
    );
    assert_eq!(
        sort_expression(PackageFileSortBy::Path),
        "LOWER(path) COLLATE \"C\""
    );
    assert_eq!(
        sort_expression(PackageFileSortBy::Digest),
        "LOWER(COALESCE(content_digest, upstream_digest, '')) COLLATE \"C\""
    );
}

#[test]
fn sort_direction_defaults_to_desc() {
    assert_eq!(SortDirection::default(), SortDirection::Desc);
}
