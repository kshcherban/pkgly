// ABOUTME: Registers the Ansible Galaxy repository type and dispatches hosted/proxy modes.
// ABOUTME: Defines Ansible repository errors and HTTP status mappings.

use ahash::HashMap;
use futures::future::BoxFuture;
use nr_core::{
    database::entities::repository::{DBRepository, DBRepositoryConfig},
    repository::config::RepositoryConfigType,
};
use nr_macros::DynRepositoryHandler;
use nr_storage::{DynStorage, FileContent, Storage};

pub use super::prelude::*;

pub mod archive;
pub mod catalog;
pub mod configs;
pub mod hosted;
pub mod paths;
pub mod proxy;
pub mod responses;
pub mod types;

pub use configs::*;

#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod path_tests;
#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod tests;

use crate::error::OtherInternalError;
use hosted::AnsibleHosted;
use proxy::AnsibleProxy;

use super::{
    DynRepository, NewRepository, RepositoryAuthConfigType, RepositoryType,
    RepositoryTypeDescription,
};

/// Ansible Galaxy repository dispatching hosted and proxy implementations.
#[derive(Debug, Clone, DynRepositoryHandler)]
#[repository_handler(error = AnsibleRepositoryError)]
pub enum AnsibleRepository {
    Hosted(AnsibleHosted),
    Proxy(AnsibleProxy),
}

/// Protocol-specific errors returned by Ansible repositories.
#[derive(Debug, thiserror::Error)]
pub enum AnsibleRepositoryError {
    #[error("Invalid request: {0}")]
    InvalidRequest(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Already exists: {0}")]
    Conflict(String),
    #[error("Unauthorized")]
    Unauthorized,
    #[error("Unsupported operation: {0}")]
    Unsupported(&'static str),
    #[error("Payload too large: {0}")]
    PayloadTooLarge(String),
    #[error("Integrity verification failed: {0}")]
    IntegrityFailed(String),
    #[error("Upstream error: {0}")]
    BadGateway(String),
    #[error("Upstream unavailable: {0}")]
    Unavailable(String),
    #[error("Upstream request timed out: {0}")]
    GatewayTimeout(String),
    #[error("{0}")]
    Other(Box<dyn crate::utils::IntoErrorResponse>),
}

impl From<AnsibleRepositoryError> for super::RepositoryHandlerError {
    fn from(value: AnsibleRepositoryError) -> Self {
        super::RepositoryHandlerError::Other(Box::new(value))
    }
}

impl From<AnsibleRepositoryError> for super::DynRepositoryHandlerError {
    fn from(value: AnsibleRepositoryError) -> Self {
        super::DynRepositoryHandlerError(Box::new(value))
    }
}

/// Builds a hidden staging path recognized by all storage backends.
pub fn hidden_staging_path(final_path: &str) -> String {
    format!("{final_path}.{}.nr-meta", uuid::Uuid::new_v4().simple())
}

/// Writes via a hidden staging object, then atomically moves it to the final path.
pub async fn save_file_hidden_then_move(
    storage: &DynStorage,
    repository_id: uuid::Uuid,
    source: FileContent,
    final_path: &str,
) -> Result<(), AnsibleRepositoryError> {
    let staging_path = hidden_staging_path(final_path);
    let staging = StoragePath::from(staging_path.as_str());
    let destination = StoragePath::from(final_path);
    if let Err(err) = storage.save_file(repository_id, source, &staging).await {
        let _ = storage.delete_file(repository_id, &staging).await;
        return Err(err.into());
    }
    let moved = storage
        .move_file(repository_id, &staging, &destination)
        .await;
    match moved {
        Ok(true) => Ok(()),
        Ok(false) => {
            let _ = storage.delete_file(repository_id, &staging).await;
            Err(std::io::Error::other("staged file disappeared before finalize").into())
        }
        Err(err) => {
            let _ = storage.delete_file(repository_id, &staging).await;
            Err(err.into())
        }
    }
}

macro_rules! impl_from_other {
    ($from:ty) => {
        impl From<$from> for AnsibleRepositoryError {
            fn from(value: $from) -> Self {
                AnsibleRepositoryError::Other(Box::new(value))
            }
        }
    };
}

impl_from_other!(crate::repository::RepositoryHandlerError);
impl_from_other!(crate::utils::bad_request::BadRequestErrors);
impl_from_other!(nr_storage::StorageError);
impl_from_other!(sqlx::Error);
impl_from_other!(serde_json::Error);
impl_from_other!(crate::app::authentication::AuthenticationError);
impl_from_other!(crate::utils::upstream::UpstreamError);
impl_from_other!(std::io::Error);

impl From<paths::AnsiblePathError> for AnsibleRepositoryError {
    fn from(value: paths::AnsiblePathError) -> Self {
        match value {
            paths::AnsiblePathError::NotFound(message) => Self::NotFound(message),
            other => Self::InvalidRequest(other.to_string()),
        }
    }
}

impl From<archive::ArchiveError> for AnsibleRepositoryError {
    fn from(value: archive::ArchiveError) -> Self {
        match value {
            archive::ArchiveError::TooLarge(message) => Self::PayloadTooLarge(message),
            archive::ArchiveError::Malformed(message)
            | archive::ArchiveError::UnsafePath(message)
            | archive::ArchiveError::InvalidMetadata(message) => Self::InvalidRequest(message),
            archive::ArchiveError::Io(error) => {
                Self::Other(Box::new(OtherInternalError::new(error)))
            }
        }
    }
}

impl From<catalog::AnsibleCatalogError> for AnsibleRepositoryError {
    fn from(value: catalog::AnsibleCatalogError) -> Self {
        match value {
            catalog::AnsibleCatalogError::Conflict => {
                Self::Conflict("artifact version already exists".to_string())
            }
            other => Self::Other(Box::new(OtherInternalError::new(other))),
        }
    }
}

impl crate::utils::IntoErrorResponse for AnsibleRepositoryError {
    fn into_response_boxed(self: Box<Self>) -> axum::response::Response {
        use axum::response::IntoResponse;
        use http::StatusCode;
        match *self {
            AnsibleRepositoryError::InvalidRequest(message) => {
                crate::utils::ResponseBuilder::bad_request()
                    .body(message)
                    .into_response()
            }
            AnsibleRepositoryError::NotFound(message) => crate::utils::ResponseBuilder::default()
                .status(StatusCode::NOT_FOUND)
                .body(message),
            AnsibleRepositoryError::Conflict(message) => crate::utils::ResponseBuilder::default()
                .status(StatusCode::CONFLICT)
                .body(message),
            AnsibleRepositoryError::Unauthorized => crate::utils::ResponseBuilder::unauthorized()
                .body("Unauthorized")
                .into_response(),
            AnsibleRepositoryError::Unsupported(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::METHOD_NOT_ALLOWED)
                    .body(message)
            }
            AnsibleRepositoryError::PayloadTooLarge(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .body(message)
            }
            AnsibleRepositoryError::IntegrityFailed(message)
            | AnsibleRepositoryError::BadGateway(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(message)
            }
            AnsibleRepositoryError::Unavailable(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::SERVICE_UNAVAILABLE)
                    .body(message)
            }
            AnsibleRepositoryError::GatewayTimeout(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::GATEWAY_TIMEOUT)
                    .body(message)
            }
            AnsibleRepositoryError::Other(inner) => inner.into_response_boxed(),
        }
    }
}

/// Repository factory and metadata registration for Ansible repositories.
#[derive(Debug, Default)]
pub struct AnsibleRepositoryType;

impl RepositoryType for AnsibleRepositoryType {
    fn get_type(&self) -> &'static str {
        "ansible"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            AnsibleRepositoryConfigType::get_type_static(),
            RepositoryAuthConfigType::get_type_static(),
        ]
    }

    fn get_description(&self) -> RepositoryTypeDescription {
        RepositoryTypeDescription {
            type_name: "ansible",
            name: "Ansible Galaxy",
            description: "An Ansible Galaxy repository supporting roles and collections in hosted or proxy mode.",
            documentation_url: Some("https://pkgly.kingtux.dev/repositoryTypes/ansible/"),
            is_stable: false,
            required_configs: vec![AnsibleRepositoryConfigType::get_type_static()],
        }
    }

    fn create_new(
        &self,
        name: String,
        uuid: uuid::Uuid,
        configs: HashMap<String, serde_json::Value>,
        _storage: DynStorage,
    ) -> BoxFuture<'static, Result<NewRepository, RepositoryFactoryError>> {
        Box::pin(async move {
            let config = configs
                .get(AnsibleRepositoryConfigType::get_type_static())
                .ok_or(RepositoryFactoryError::MissingConfig(
                    AnsibleRepositoryConfigType::get_type_static(),
                ))?
                .clone();
            let _: AnsibleRepositoryConfig = serde_json::from_value(config)
                .map_err(|err| RepositoryFactoryError::InvalidConfig("ansible", err.to_string()))?;
            Ok(NewRepository {
                name,
                uuid,
                repository_type: "ansible".to_string(),
                configs,
            })
        })
    }

    fn load_repo(
        &self,
        repo: DBRepository,
        storage: DynStorage,
        website: Pkgly,
    ) -> BoxFuture<'static, Result<DynRepository, RepositoryFactoryError>> {
        Box::pin(async move {
            let config = DBRepositoryConfig::<AnsibleRepositoryConfig>::get_config(
                repo.id,
                AnsibleRepositoryConfigType::get_type_static(),
                &website.database,
            )
            .await?
            .map(|cfg| cfg.value.0)
            .unwrap_or_default();

            match config {
                AnsibleRepositoryConfig::Hosted(hosted_config) => {
                    let hosted = AnsibleHosted::load(website, storage, repo, hosted_config).await?;
                    Ok(DynRepository::Ansible(AnsibleRepository::Hosted(hosted)))
                }
                AnsibleRepositoryConfig::Proxy(proxy_config) => {
                    let proxy = AnsibleProxy::load(website, storage, repo, proxy_config).await?;
                    Ok(DynRepository::Ansible(AnsibleRepository::Proxy(proxy)))
                }
            }
        })
    }
}
