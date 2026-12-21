// ABOUTME: Builds Terraform Provider Registry responses and handles service discovery.

use axum::{extract::State, response::Response};
use http::{StatusCode, header::CONTENT_TYPE};
use serde_json::json;
use tracing::warn;

use crate::{
    app::{Pkgly, RepositoryStorageName},
    repository::DynRepository,
    utils::ResponseBuilder,
};

use super::{
    TerraformRepository,
    types::{
        ProviderReleaseMetadata, RegistryDownloadResponse, RegistrySigningKeys, build_platform,
    },
};

/// Builds a Terraform Provider Registry package download metadata response.
/// Relative URLs resolve against `.../v1/providers/{ns}/{type}/{version}/download/{os}/{arch}`.
pub fn build_provider_download_response(
    release: &ProviderReleaseMetadata,
    os: &str,
    arch: &str,
    archive_ticket: Option<&str>,
    shasums_ticket: Option<&str>,
    signature_ticket: Option<&str>,
) -> Option<RegistryDownloadResponse> {
    let key = build_platform(os, arch);
    let platform = release.platforms.get(&key)?;

    let download_url = with_ticket(&format!("../../archives/{os}/{arch}"), archive_ticket);
    let shasums_url = with_ticket("../../SHA256SUMS", shasums_ticket);
    let shasums_signature_url = with_ticket("../../SHA256SUMS.sig", signature_ticket);

    Some(RegistryDownloadResponse {
        protocols: release.protocols.clone(),
        os: platform.os.clone(),
        arch: platform.arch.clone(),
        filename: platform.filename.clone(),
        download_url,
        shasum: platform.shasum.clone(),
        shasums_url,
        shasums_signature_url,
        signing_keys: RegistrySigningKeys {
            gpg_public_keys: release.signing_keys.clone(),
        },
    })
}

fn with_ticket(base: &str, ticket: Option<&str>) -> String {
    match ticket {
        Some(ticket) => format!("{base}?ticket={ticket}"),
        None => base.to_string(),
    }
}

/// Handles `GET /.well-known/terraform.json` remote service discovery.
/// Only advertises an active hosted Terraform repository whose hostname matches `site.app_url`.
pub async fn host_service_discovery(State(site): State<Pkgly>) -> Response {
    let (target, app_url) = {
        let instance = site.instance.lock();
        (
            instance.terraform_default_repository.clone(),
            instance.app_url.clone(),
        )
    };
    let Some(target) = target.as_deref() else {
        return ResponseBuilder::not_found().body("Terraform discovery is disabled");
    };
    let Some((storage, repository)) = parse_storage_repository_pair(target) else {
        warn!(
            terraform_default_repository = %target,
            "Invalid site.terraform_default_repository setting; expected '<storage>/<repository>'"
        );
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    };

    let names = RepositoryStorageName::from((storage, repository));
    let Ok(Some(repo)) = site.get_repository_from_names(&names).await else {
        warn!(
            terraform_default_repository = %target,
            "Configured Terraform default repository was not found"
        );
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    };

    let DynRepository::Terraform(TerraformRepository::Hosted(hosted)) = repo else {
        warn!(
            terraform_default_repository = %target,
            "Configured Terraform default repository is not a hosted Terraform repository"
        );
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    };

    if !hosted.is_active_repo() {
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    }

    let Some(app_host) = app_url_hostname(&app_url) else {
        warn!(
            app_url = %app_url,
            "site.app_url must be configured with a valid hostname for Terraform discovery"
        );
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    };

    let repo_host = hosted.hostname();
    if repo_host.as_deref() != Some(app_host.as_str()) {
        warn!(
            terraform_default_repository = %target,
            repository_hostname = ?repo_host,
            app_hostname = %app_host,
            "Terraform default repository hostname does not match site.app_url hostname"
        );
        return ResponseBuilder::not_found().body("Terraform discovery is unavailable");
    }

    let providers_url = format!("/repositories/{storage}/{repository}/v1/providers/");
    ResponseBuilder::default()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/json")
        .json(&json!({ "providers.v1": providers_url }))
}

pub(crate) fn parse_storage_repository_pair(value: &str) -> Option<(&str, &str)> {
    let trimmed = value.trim().trim_matches('/');
    let (storage, repository) = trimmed.split_once('/')?;
    if storage.is_empty() || repository.is_empty() || repository.contains('/') {
        return None;
    }
    Some((storage, repository))
}

fn app_url_hostname(app_url: &str) -> Option<String> {
    let parsed = url::Url::parse(app_url.trim()).ok()?;
    super::types::normalize_hostname(parsed.host_str()?).ok()
}
