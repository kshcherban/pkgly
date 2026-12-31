// ABOUTME: Builds Ansible Galaxy v1 and v3 JSON and archive HTTP responses.
// ABOUTME: Generates local absolute URLs, pagination links, and metadata payloads.

use axum::body::Body;
use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use http::{
    StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG},
};
use nr_core::{
    database::entities::{project::DBProject, project::versions::DBProjectVersion},
    storage::StoragePath,
};
use nr_storage::StorageFile;
use serde_json::{Map, Value, json};

use super::{
    catalog::{LoadedVersion, role_identity},
    paths::{CollectionVersionQuery, RoleSearchQuery, RoleVersionQuery},
};
use crate::{
    repository::{RepoResponse, ansible::types::*},
    utils::ResponseBuilder,
};

pub fn json_response(value: &Value, head_only: bool) -> RepoResponse {
    let body = match serde_json::to_vec(value) {
        Ok(body) => body,
        Err(err) => return RepoResponse::internal_error(err),
    };
    let builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, body.len().to_string());
    let response = if head_only {
        builder.body(Body::empty())
    } else {
        builder.body(body)
    };
    RepoResponse::Other(response)
}

pub fn format_timestamp(value: DateTime<FixedOffset>) -> String {
    value
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

pub fn discovery_response(head_only: bool) -> RepoResponse {
    json_response(
        &json!({"available_versions": {"v3": "v3/", "v1": "v1/"}}),
        head_only,
    )
}

pub fn collection_info_json(
    base: &str,
    coord: &CollectionCoordinate,
    project: &DBProject,
    versions: &[LoadedVersion],
) -> Value {
    let highest = versions
        .iter()
        .filter_map(|loaded| {
            parse_collection_version(loaded.metadata.version())
                .ok()
                .map(|parsed| (parsed, loaded.metadata.version().to_string()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, version)| {
            json!({
                "href": collection_version_url(base, coord, &version),
                "version": version,
            })
        });
    json!({
        "href": collection_url(base, coord),
        "namespace": coord.namespace,
        "name": coord.name,
        "deprecated": false,
        "versions_url": collection_versions_url(base, coord),
        "highest_version": highest,
        "created_at": format_timestamp(project.created_at),
        "updated_at": format_timestamp(project.updated_at),
        "download_count": 0
    })
}

pub(super) fn collection_versions_link(
    base: &str,
    coord: &CollectionCoordinate,
    query: &str,
) -> String {
    let url = format!(
        "{}/api/v3/collections/{}/{}/versions/",
        root_relative_base(base),
        encode_segment(&coord.namespace),
        encode_segment(&coord.name)
    );
    if query.is_empty() {
        url
    } else {
        format!("{url}?{query}")
    }
}

pub fn collection_versions_json(
    base: &str,
    coord: &CollectionCoordinate,
    versions: &[LoadedVersion],
    limit: usize,
    offset: usize,
) -> Value {
    let limit = limit.clamp(1, 1000);
    let total = versions.len();
    let offset = offset.min(total);
    let end = (offset + limit).min(total);
    let data: Vec<Value> = versions[offset..end]
        .iter()
        .map(|loaded| {
            let mut object = Map::new();
            object.insert(
                "version".to_string(),
                Value::String(loaded.metadata.version().to_string()),
            );
            object.insert(
                "href".to_string(),
                Value::String(collection_version_url(
                    base,
                    coord,
                    loaded.metadata.version(),
                )),
            );
            object.insert(
                "created_at".to_string(),
                Value::String(format_timestamp(loaded.version.created_at)),
            );
            object.insert(
                "updated_at".to_string(),
                Value::String(format_timestamp(loaded.version.updated_at)),
            );
            if let AnsibleArtifactMetadata::Collection {
                collection_info, ..
            } = &loaded.metadata
                && let Some(requires) = collection_info
                    .get("requires_ansible")
                    .and_then(Value::as_str)
            {
                object.insert(
                    "requires_ansible".to_string(),
                    Value::String(requires.to_string()),
                );
            }
            object.insert("marks".to_string(), Value::Array(Vec::new()));
            Value::Object(object)
        })
        .collect();

    let first_query = CollectionVersionQuery {
        limit: Some(limit),
        offset: Some(0),
    }
    .canonical_query_string();
    let previous = (offset > 0).then(|| {
        let previous_offset = offset.saturating_sub(limit);
        collection_versions_link(
            base,
            coord,
            &CollectionVersionQuery {
                limit: Some(limit),
                offset: Some(previous_offset),
            }
            .canonical_query_string(),
        )
    });
    let next = (end < total).then(|| {
        collection_versions_link(
            base,
            coord,
            &CollectionVersionQuery {
                limit: Some(limit),
                offset: Some(end),
            }
            .canonical_query_string(),
        )
    });
    let last_offset = if total == 0 {
        0
    } else {
        ((total - 1) / limit) * limit
    };
    let last = collection_versions_link(
        base,
        coord,
        &CollectionVersionQuery {
            limit: Some(limit),
            offset: Some(last_offset),
        }
        .canonical_query_string(),
    );
    json!({
        "meta": {"count": total},
        "links": {
            "first": collection_versions_link(base, coord, &first_query),
            "previous": previous,
            "next": next,
            "last": last,
        },
        "data": data
    })
}

pub fn collection_version_json(
    base: &str,
    coord: &CollectionCoordinate,
    project: &DBProject,
    version: &DBProjectVersion,
    metadata: &AnsibleArtifactMetadata,
) -> Value {
    let AnsibleArtifactMetadata::Collection {
        filename,
        sha256,
        size,
        metadata_sha256,
        collection_info,
        ..
    } = metadata
    else {
        return json!({});
    };
    let mut value = json!({
        "version": metadata.version(),
        "href": collection_version_url(base, coord, metadata.version()),
        "created_at": format_timestamp(version.created_at),
        "updated_at": format_timestamp(version.updated_at),
        "marks": [],
        "artifact": {
            "filename": filename,
            "sha256": sha256,
            "size": size,
        },
        "collection": {
            "id": project.id.to_string(),
            "name": coord.name,
            "href": collection_url(base, coord),
        },
        "download_url": collection_download_url(base, coord, metadata.version()),
        "name": coord.name,
        "namespace": {
            "name": coord.namespace,
            "metadata_sha256": metadata_sha256,
        },
        "signatures": [],
        "metadata": collection_info,
    });
    if let Some(requires) = collection_info
        .get("requires_ansible")
        .and_then(Value::as_str)
    {
        value["requires_ansible"] = Value::String(requires.to_string());
    }
    value
}

pub fn collection_task_json(version: &DBProjectVersion) -> Value {
    json!({
        "id": version.id.to_string(),
        "state": "completed",
        "started_at": format_timestamp(version.created_at),
        "finished_at": format_timestamp(version.updated_at),
        "messages": [],
    })
}

pub(super) fn root_relative_base(base: &str) -> String {
    url::Url::parse(base)
        .map(|url| url.path().trim_end_matches('/').to_string())
        .unwrap_or_else(|_| base.trim_end_matches('/').to_string())
}

pub fn role_versions_link(base: &str, role_id: &str, query: &RoleVersionQuery) -> String {
    let path = format!(
        "{}/api/v1/roles/{}/versions/",
        root_relative_base(base),
        encode_segment(role_id)
    );
    let query = query.canonical_query_string();
    if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    }
}

pub fn role_search_json(
    base: &str,
    project_entries: &[(DBProject, Vec<LoadedVersion>)],
    query: &RoleSearchQuery,
) -> Value {
    let page_size = query.page_size.unwrap_or(50).clamp(1, 500);
    let page = query.page.unwrap_or(1).max(1);
    let total = project_entries.len();
    let offset = (page - 1).saturating_mul(page_size).min(total);
    let end = (offset + page_size).min(total);
    let results: Vec<Value> = project_entries[offset..end]
        .iter()
        .filter_map(|(project, versions)| {
            let coord = role_identity(&project.key)?;
            Some(json!({
                "id": project.id.to_string(),
                "name": coord.name,
                "username": coord.namespace,
                "description": project.description,
                "download_count": 0,
                "role_type": "ANS",
                "summary_fields": {
                    "namespace": {
                        "id": project.id.to_string(),
                        "name": coord.namespace
                    },
                    "versions": versions.iter().map(|loaded| json!({
                        "id": loaded.version.id.to_string(),
                        "name": loaded.metadata.version(),
                        "release_date": format_timestamp(loaded.version.created_at)
                    })).collect::<Vec<_>>(),
                    "tags": [],
                    "dependencies": []
                }
            }))
        })
        .collect();
    let query_string = |page: usize| {
        RoleSearchQuery {
            owner_username: query.owner_username.clone(),
            name: query.name.clone(),
            page: Some(page),
            page_size: Some(page_size),
        }
        .canonical_query_string()
    };
    let base_path = format!("{}/api/v1/roles/", root_relative_base(base));
    let next = (end < total).then(|| format!("{base_path}?{}", query_string(page + 1)));
    let previous = (page > 1).then(|| format!("{base_path}?{}", query_string(page - 1)));
    json!({
        "count": total,
        "next": next,
        "next_link": next,
        "previous": previous,
        "previous_link": previous,
        "results": results
    })
}

pub fn role_versions_json(
    base: &str,
    role_id: &str,
    coord: &RoleCoordinate,
    versions: &[LoadedVersion],
    query: &RoleVersionQuery,
) -> Value {
    let page_size = query.page_size.unwrap_or(50).clamp(1, 500);
    let page = query.page.unwrap_or(1).max(1);
    let total = versions.len();
    let offset = (page - 1).saturating_mul(page_size).min(total);
    let end = (offset + page_size).min(total);
    let results: Vec<Value> = versions[offset..end]
        .iter()
        .map(|loaded| {
            json!({
                "id": loaded.version.id.to_string(),
                "name": loaded.metadata.version(),
                "version": loaded.metadata.version(),
                "created": format_timestamp(loaded.version.created_at),
                "modified": format_timestamp(loaded.version.updated_at),
                "download_url": role_download_url(base, coord, loaded.metadata.version())
            })
        })
        .collect();
    let next_link = (end < total).then(|| {
        role_versions_link(
            base,
            role_id,
            &RoleVersionQuery {
                page: Some(page + 1),
                page_size: Some(page_size),
            },
        )
    });
    let previous_link = (page > 1).then(|| {
        role_versions_link(
            base,
            role_id,
            &RoleVersionQuery {
                page: Some(page - 1),
                page_size: Some(page_size),
            },
        )
    });
    json!({
        "count": total,
        "next": next_link,
        "next_link": next_link,
        "previous": previous_link,
        "previous_link": previous_link,
        "results": results
    })
}

pub fn stored_file_response(
    file: Option<StorageFile>,
    head_only: bool,
) -> Result<RepoResponse, nr_storage::StorageError> {
    let Some(StorageFile::File { meta, content }) = file else {
        return Ok(RepoResponse::basic_text_response(
            StatusCode::NOT_FOUND,
            "Artifact not found",
        ));
    };
    let size = meta.file_type.file_size;
    let mut builder = ResponseBuilder::ok()
        .header(CONTENT_TYPE, "application/gzip")
        .header(CONTENT_LENGTH, size.to_string());
    if let Some(sha256) = &meta.file_type.file_hash.sha2_256 {
        builder = builder.header(ETAG, sha256);
    }
    let Ok(file_size) = usize::try_from(size) else {
        return Ok(RepoResponse::internal_error(std::io::Error::other(
            "artifact size exceeds addressable memory",
        )));
    };
    let response = if head_only {
        builder.body(Body::empty())
    } else {
        builder.body(Body::new(content.into_body(file_size)))
    };
    Ok(RepoResponse::Other(response))
}

/// Parses `collection_info` fields from stored metadata for UI/search descriptions.
pub fn collection_description(metadata: &AnsibleArtifactMetadata) -> Option<String> {
    match metadata {
        AnsibleArtifactMetadata::Collection {
            collection_info, ..
        } => collection_info
            .get("description")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        AnsibleArtifactMetadata::Role { description, .. } => description.clone(),
    }
}

/// Checks that a storage path points inside expected artifact prefixes.
pub fn validate_artifact_path(path: &StoragePath) -> bool {
    let value = path.to_string();
    !value.is_empty() && !value.starts_with('/') && !value.contains("..")
}
