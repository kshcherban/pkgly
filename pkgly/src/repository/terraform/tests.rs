use std::collections::BTreeMap;

use nr_core::repository::{config::RepositoryConfigType, proxy_url::ProxyURL};
use semver::Version;
use serde_json::json;

use super::{
    configs::{
        TerraformHostedConfig, TerraformProxyConfig, TerraformProxyRoute,
        TerraformRepositoryConfig, TerraformRepositoryConfigType,
    },
    mirror::{
        build_mirror_archive_url, mirror_version_from_release, registry_versions_to_mirror_index,
    },
    paths::{
        TerraformRequest, parse_terraform_request, provider_archive_storage_path,
        provider_metadata_storage_path, provider_release_dir, provider_shasums_path,
        provider_signature_path, provider_signing_key_path, proxy_cache_discovery_path,
        proxy_cache_package_path, proxy_cache_versions_path,
    },
    registry::build_provider_download_response,
    types::{
        GpgPublicKey, ProviderAddress, ProviderPlatform, ProviderPlatformMetadata,
        ProviderReleaseMetadata, build_platform, mirror_hash, normalize_hostname,
        provider_executable_name, provider_filename,
    },
};

fn sample_address() -> ProviderAddress {
    ProviderAddress::new("registry.terraform.io", "hashicorp", "null").expect("valid address")
}

fn sample_release() -> ProviderReleaseMetadata {
    let mut platforms = BTreeMap::new();
    platforms.insert(
        "linux_amd64".to_string(),
        ProviderPlatformMetadata {
            os: "linux".to_string(),
            arch: "amd64".to_string(),
            filename: "terraform-provider-null_3.2.3_linux_amd64.zip".to_string(),
            shasum: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
            size: 12345,
        },
    );
    platforms.insert(
        "darwin_arm64".to_string(),
        ProviderPlatformMetadata {
            os: "darwin".to_string(),
            arch: "arm64".to_string(),
            filename: "terraform-provider-null_3.2.3_darwin_arm64.zip".to_string(),
            shasum: "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string(),
            size: 23456,
        },
    );
    ProviderReleaseMetadata {
        address: sample_address(),
        version: "3.2.3".to_string(),
        protocols: vec!["5.0".to_string()],
        platforms,
        signing_keys: vec![GpgPublicKey {
            key_id: "34365D9472D7468F".to_string(),
            ascii_armor:
                "-----BEGIN PGP PUBLIC KEY BLOCK-----\nabc\n-----END PGP PUBLIC KEY BLOCK-----"
                    .to_string(),
        }],
    }
}

#[test]
fn provider_address_normalizes_and_validates() {
    let addr = ProviderAddress::new("Registry.Terraform.IO.", "HashiCorp", "Null")
        .expect("should normalize valid address");
    assert_eq!(addr.hostname, "registry.terraform.io");
    assert_eq!(addr.namespace, "hashicorp");
    assert_eq!(addr.provider_type, "null");
    assert_eq!(addr.project_key(), "registry.terraform.io/hashicorp/null");

    for bad_host in [
        "",
        "../evil",
        "host/path",
        "https://example.com",
        "host:443",
        "a..b",
        "bad host",
    ] {
        assert!(
            normalize_hostname(bad_host).is_err(),
            "hostname {bad_host:?} should be rejected"
        );
    }
    for bad_seg in [
        "", "..", "a/b", "a%2fb", "-lead", "trail-", "bad_name", "a\\b",
    ] {
        assert!(
            ProviderAddress::new("registry.terraform.io", bad_seg, "null").is_err(),
            "namespace {bad_seg:?} should be rejected"
        );
        assert!(
            ProviderAddress::new("registry.terraform.io", "hashicorp", bad_seg).is_err(),
            "type {bad_seg:?} should be rejected"
        );
    }
}

#[test]
fn platform_and_filename_helpers_match_terraform_conventions() {
    let platform = ProviderPlatform::new("Linux", "AMD64").expect("valid platform");
    assert_eq!(platform.os, "linux");
    assert_eq!(platform.arch, "amd64");
    assert_eq!(build_platform(&platform.os, &platform.arch), "linux_amd64");

    let version = Version::parse("3.2.3").expect("valid version");
    assert_eq!(
        provider_filename("null", &version, "linux_amd64"),
        "terraform-provider-null_3.2.3_linux_amd64.zip"
    );
    assert_eq!(
        provider_executable_name("null", &version, "windows"),
        "terraform-provider-null_v3.2.3.exe"
    );
    assert_eq!(
        provider_executable_name("null", &version, "linux"),
        "terraform-provider-null_v3.2.3"
    );

    assert!(ProviderPlatform::new("../linux", "amd64").is_err());
    assert!(ProviderPlatform::new("linux", "amd64%2f..").is_err());
}

#[test]
fn mirror_hash_validates_strict_sha256_hex() {
    let upper = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
    assert_eq!(
        mirror_hash(upper).as_deref(),
        Some("zh:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    assert_eq!(mirror_hash("not-hex"), None);
    assert_eq!(mirror_hash("0123"), None);
    assert_eq!(mirror_hash(&format!("{upper}00")), None);
}

#[test]
fn mirror_and_registry_responses_use_relative_urls() {
    let release = sample_release();
    let index = registry_versions_to_mirror_index(["3.2.2", "3.2.3"]);
    assert!(index.versions.contains_key("3.2.2"));
    assert!(index.versions.contains_key("3.2.3"));

    assert_eq!(
        build_mirror_archive_url("3.2.3", "linux", "amd64", None),
        "3.2.3/download/linux/amd64"
    );
    assert_eq!(
        build_mirror_archive_url("3.2.3", "linux", "amd64", Some("tok123")),
        "3.2.3/download/linux/amd64?ticket=tok123"
    );

    let mirror_version = mirror_version_from_release(&release, &|os, arch| {
        build_mirror_archive_url(&release.version, os, arch, None)
    })
    .expect("valid mirror version");
    let linux = mirror_version
        .archives
        .get("linux_amd64")
        .expect("linux archive");
    assert_eq!(linux.url, "3.2.3/download/linux/amd64");
    assert_eq!(
        linux.hashes,
        vec!["zh:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"]
    );

    let download = build_provider_download_response(&release, "linux", "amd64", None, None, None)
        .expect("download metadata");
    assert_eq!(download.protocols, vec!["5.0"]);
    assert_eq!(download.download_url, "../../archives/linux/amd64");
    assert_eq!(download.shasums_url, "../../SHA256SUMS");
    assert_eq!(download.shasums_signature_url, "../../SHA256SUMS.sig");

    // Verify URL resolution against actual request URL per Terraform registry spec.
    let request_url = url::Url::parse(
        "https://packages.example.com/repositories/default/terraform-hosted/v1/providers/hashicorp/null/3.2.3/download/linux/amd64",
    )
    .expect("valid request url");
    assert_eq!(
        request_url
            .join(&download.download_url)
            .expect("join")
            .as_str(),
        "https://packages.example.com/repositories/default/terraform-hosted/v1/providers/hashicorp/null/3.2.3/archives/linux/amd64"
    );
    assert_eq!(
        request_url
            .join(&download.shasums_url)
            .expect("join")
            .as_str(),
        "https://packages.example.com/repositories/default/terraform-hosted/v1/providers/hashicorp/null/3.2.3/SHA256SUMS"
    );
    assert_eq!(
        request_url
            .join(&download.shasums_signature_url)
            .expect("join")
            .as_str(),
        "https://packages.example.com/repositories/default/terraform-hosted/v1/providers/hashicorp/null/3.2.3/SHA256SUMS.sig"
    );
}

#[test]
fn config_validation_accepts_valid_and_rejects_invalid_configs() {
    let config_type = TerraformRepositoryConfigType;

    // Default hosted
    let default_val = config_type.default().expect("default config");
    assert!(config_type.validate_config(default_val).is_ok());

    // Hosted with explicit hostname
    let hosted = json!({
        "type": "Hosted",
        "config": {
            "hostname": "packages.example.com"
        }
    });
    assert!(config_type.validate_config(hosted).is_ok());

    // Hosted with invalid hostname
    let bad_hosted = json!({
        "type": "Hosted",
        "config": {
            "hostname": "https://packages.example.com"
        }
    });
    assert!(config_type.validate_config(bad_hosted).is_err());

    // Default proxy
    let proxy = TerraformRepositoryConfig::Proxy(TerraformProxyConfig::default());
    let proxy_val = serde_json::to_value(&proxy).expect("serialize proxy");
    assert!(config_type.validate_config(proxy_val).is_ok());

    // Proxy rejects empty routes
    let empty_proxy = json!({
        "type": "Proxy",
        "config": { "routes": [], "metadata_cache_ttl": 3600 }
    });
    assert!(config_type.validate_config(empty_proxy).is_err());

    // Proxy rejects HTTP
    let http_proxy = json!({
        "type": "Proxy",
        "config": {
            "routes": [{
                "hostname": "registry.terraform.io",
                "url": "http://registry.terraform.io"
            }]
        }
    });
    assert!(config_type.validate_config(http_proxy).is_err());

    // Proxy rejects embedded credentials
    let cred_proxy = json!({
        "type": "Proxy",
        "config": {
            "routes": [{
                "hostname": "registry.terraform.io",
                "url": "https://user:pass@registry.terraform.io"
            }]
        }
    });
    assert!(config_type.validate_config(cred_proxy).is_err());

    // Proxy rejects duplicate hostnames (case-insensitive)
    let dup_proxy = json!({
        "type": "Proxy",
        "config": {
            "routes": [
                {
                    "hostname": "registry.terraform.io",
                    "url": "https://registry.terraform.io"
                },
                {
                    "hostname": "REGISTRY.TERRAFORM.IO",
                    "url": "https://registry.opentofu.org"
                }
            ]
        }
    });
    assert!(config_type.validate_config(dup_proxy).is_err());

    // Route matching is exact normalized hostname
    let cfg = TerraformProxyConfig {
        routes: vec![TerraformProxyRoute {
            hostname: "Registry.Terraform.IO".to_string(),
            url: ProxyURL::try_from("https://registry.terraform.io".to_string())
                .expect("valid url"),
        }],
        metadata_cache_ttl: Some(3600),
    };
    assert!(cfg.route_for_hostname("registry.terraform.io").is_some());
    assert!(cfg.route_for_hostname("other.example.com").is_none());

    // Hosted hostname helper
    let hosted_cfg = TerraformHostedConfig {
        hostname: Some("Packages.Example.Com".to_string()),
    };
    assert_eq!(
        hosted_cfg.resolved_hostname(None).as_deref(),
        Some("packages.example.com")
    );
    let empty_hosted = TerraformHostedConfig::default();
    assert_eq!(
        empty_hosted
            .resolved_hostname(Some("https://pkgs.example.com/"))
            .as_deref(),
        Some("pkgs.example.com")
    );
}

#[test]
fn request_parsing_and_storage_paths_block_traversal() {
    let parsed = parse_terraform_request("registry.terraform.io/hashicorp/null/index.json")
        .expect("mirror index");
    assert!(matches!(parsed, TerraformRequest::MirrorIndex(_)));

    let parsed = parse_terraform_request("registry.terraform.io/hashicorp/null/3.2.3.json")
        .expect("mirror version");
    assert!(matches!(parsed, TerraformRequest::MirrorVersion(_, _)));

    let parsed =
        parse_terraform_request("registry.terraform.io/hashicorp/null/3.2.3/download/linux/amd64")
            .expect("mirror download");
    assert!(matches!(parsed, TerraformRequest::MirrorDownload(_, _, _)));

    let parsed =
        parse_terraform_request("v1/providers/hashicorp/null/versions").expect("registry versions");
    assert!(matches!(parsed, TerraformRequest::RegistryVersions { .. }));

    let parsed = parse_terraform_request("v1/providers/hashicorp/null/3.2.3/download/linux/amd64")
        .expect("registry download meta");
    assert!(matches!(parsed, TerraformRequest::RegistryDownload { .. }));

    let parsed = parse_terraform_request("v1/providers/hashicorp/null/3.2.3/archives/linux/amd64")
        .expect("registry archive");
    assert!(matches!(parsed, TerraformRequest::RegistryArchive { .. }));

    let parsed =
        parse_terraform_request("v1/providers/hashicorp/null/3.2.3/SHA256SUMS").expect("shasums");
    assert!(matches!(parsed, TerraformRequest::RegistryShasums { .. }));

    let parsed =
        parse_terraform_request("v1/providers/hashicorp/null/3.2.3/SHA256SUMS.sig").expect("sig");
    assert!(matches!(parsed, TerraformRequest::RegistrySignature { .. }));

    let parsed = parse_terraform_request("upload").expect("upload");
    assert!(matches!(parsed, TerraformRequest::Upload));

    // Reject traversal, encoded separators, malformed versions
    for bad in [
        "registry.terraform.io/../null/index.json",
        "registry.terraform.io/hashicorp%2fevil/null/index.json",
        "registry.terraform.io/hashicorp/null/v3.2.3.json",
        "registry.terraform.io/hashicorp/null/not-a-version/download/linux/amd64",
        "v1/providers/hashicorp/null/3.2.3/archives/../linux/amd64",
    ] {
        assert!(
            parse_terraform_request(bad).is_err(),
            "path {bad:?} should be rejected"
        );
    }

    let addr = sample_address();
    let version = Version::parse("3.2.3").expect("valid version");
    assert_eq!(
        provider_release_dir(&addr, &version),
        "providers/registry.terraform.io/hashicorp/null/3.2.3"
    );
    assert_eq!(
        provider_archive_storage_path(&addr, &version, "linux", "amd64"),
        "providers/registry.terraform.io/hashicorp/null/3.2.3/terraform-provider-null_3.2.3_linux_amd64.zip"
    );
    assert_eq!(
        provider_shasums_path(&addr, &version),
        "providers/registry.terraform.io/hashicorp/null/3.2.3/SHA256SUMS"
    );
    assert_eq!(
        provider_signature_path(&addr, &version),
        "providers/registry.terraform.io/hashicorp/null/3.2.3/SHA256SUMS.sig"
    );
    assert_eq!(
        provider_signing_key_path(&addr, &version),
        "providers/registry.terraform.io/hashicorp/null/3.2.3/signing-key.asc"
    );
    assert_eq!(
        provider_metadata_storage_path(&addr, &version),
        "providers/registry.terraform.io/hashicorp/null/3.2.3/release.json"
    );
    assert_eq!(
        proxy_cache_discovery_path("registry.terraform.io"),
        "terraform-proxy-cache/registry.terraform.io/discovery.json"
    );
    assert_eq!(
        proxy_cache_versions_path(&addr),
        "terraform-proxy-cache/registry.terraform.io/hashicorp/null/versions.json"
    );
    assert_eq!(
        proxy_cache_package_path(&addr, &version, "linux", "amd64"),
        "terraform-proxy-cache/registry.terraform.io/hashicorp/null/3.2.3/linux_amd64.json"
    );
}

#[tokio::test]
async fn cold_archive_streams_staged_bytes_and_cleans_up_on_get_head_and_cancel() {
    use super::staging::StagedArchive;
    use axum::body::to_bytes;
    for (head, cancel) in [(false, false), (true, false), (false, true)] {
        let mut archive = StagedArchive::create().unwrap();
        let data = vec![42; 256 * 1024];
        archive.write(&data, data.len() as u64).await.unwrap();
        archive.finish().await.unwrap();
        let path = archive.path();
        let response = archive.into_response(head).await.unwrap();
        assert_eq!(response.headers()["content-length"], data.len().to_string());
        assert_eq!(response.headers()["content-type"], "application/zip");
        assert!(response.headers().contains_key("etag"));
        if cancel {
            drop(response);
        } else {
            let bytes = to_bytes(response.into_body(), data.len()).await.unwrap();
            if head {
                assert!(bytes.is_empty());
            } else {
                assert_eq!(bytes, data);
            }
        }
        assert!(!path.exists());
    }
}

#[test]
fn signed_sums_cache_is_bound_to_both_urls_and_publisher_keys() {
    use super::proxy::sums_cache_key;
    let base = url::Url::parse("https://registry.example.org/a/b/c/").unwrap();
    let mut meta =
        build_provider_download_response(&sample_release(), "linux", "amd64", None, None, None)
            .unwrap();
    let key = sums_cache_key(&meta, &base).unwrap();
    meta.download_url.push_str("?expires=123");
    assert_eq!(key, sums_cache_key(&meta, &base).unwrap());
    meta.shasums_url.push('2');
    assert_ne!(key, sums_cache_key(&meta, &base).unwrap());
    meta.shasums_url.pop();
    meta.shasums_signature_url.push('2');
    assert_ne!(key, sums_cache_key(&meta, &base).unwrap());
    meta.shasums_signature_url.pop();
    meta.signing_keys.gpg_public_keys[0].ascii_armor.push('2');
    assert_ne!(key, sums_cache_key(&meta, &base).unwrap());
}

#[tokio::test]
async fn local_archive_rejects_mismatched_sizes_before_serving_get_or_head() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.zip");
    tokio::fs::write(&path, b"incomplete").await.unwrap();
    let release = sample_release();
    let platform = &release.platforms["linux_amd64"];
    for head in [true, false] {
        let file = tokio::fs::File::open(&path).await.unwrap();
        assert!(matches!(
            super::staging::local_response(file, platform, head).await,
            Err(super::TerraformRepositoryError::IntegrityFailed(_))
        ));
    }
}
