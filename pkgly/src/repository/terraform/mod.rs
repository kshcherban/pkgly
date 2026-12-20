// ABOUTME: Registers the Terraform provider repository type and dispatches hosted/proxy modes.
// ABOUTME: Defines Terraform-specific errors and HTTP status mappings.

use ahash::HashMap;
use futures::future::BoxFuture;
use nr_core::{
    database::entities::repository::{DBRepository, DBRepositoryConfig},
    repository::config::RepositoryConfigType,
};
use nr_macros::DynRepositoryHandler;
use nr_storage::DynStorage;

pub use super::prelude::*;

pub mod catalog;
mod configs;
pub use configs::*;
pub mod hosted;
pub mod mirror;
pub mod paths;
pub mod proxy;
pub mod registry;
pub mod signing;
mod staging;
pub mod tickets;
mod types;
pub use types::*;

#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod signing_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tickets_tests;

use crate::error::OtherInternalError;
use hosted::TerraformHosted;
use proxy::TerraformProxy;

use super::{
    DynRepository, NewRepository, RepositoryAuthConfigType, RepositoryType,
    RepositoryTypeDescription,
};

/// Terraform repository dispatching hosted and proxy implementations.
#[derive(Debug, Clone, DynRepositoryHandler)]
#[repository_handler(error = TerraformRepositoryError)]
pub enum TerraformRepository {
    Hosted(TerraformHosted),
    Proxy(TerraformProxy),
}

/// Protocol-specific errors returned by Terraform repositories.
#[derive(Debug, thiserror::Error)]
pub enum TerraformRepositoryError {
    #[error("Invalid request: {0}")]
    InvalidRequest(String),
    #[error("Provider not found: {0}")]
    NotFound(String),
    #[error("Provider release already exists: {0}")]
    Conflict(String),
    #[error("Unsupported operation: {0}")]
    Unsupported(&'static str),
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

impl From<TerraformRepositoryError> for super::RepositoryHandlerError {
    fn from(value: TerraformRepositoryError) -> Self {
        super::RepositoryHandlerError::Other(Box::new(value))
    }
}

impl From<TerraformRepositoryError> for super::DynRepositoryHandlerError {
    fn from(value: TerraformRepositoryError) -> Self {
        super::DynRepositoryHandlerError(Box::new(value))
    }
}

impl From<TerraformTypeError> for TerraformRepositoryError {
    fn from(value: TerraformTypeError) -> Self {
        Self::InvalidRequest(value.to_string())
    }
}

impl From<paths::TerraformPathError> for TerraformRepositoryError {
    fn from(value: paths::TerraformPathError) -> Self {
        match value {
            paths::TerraformPathError::NotFound(msg) => Self::NotFound(msg),
            other => Self::InvalidRequest(other.to_string()),
        }
    }
}

macro_rules! impl_from_other {
    ($from:ty) => {
        impl From<$from> for TerraformRepositoryError {
            fn from(value: $from) -> Self {
                TerraformRepositoryError::Other(Box::new(value))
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

impl From<crate::repository::proxy_indexing::ProxyIndexingError> for TerraformRepositoryError {
    fn from(value: crate::repository::proxy_indexing::ProxyIndexingError) -> Self {
        TerraformRepositoryError::Other(Box::new(OtherInternalError::new(value)))
    }
}

impl crate::utils::IntoErrorResponse for TerraformRepositoryError {
    fn into_response_boxed(self: Box<Self>) -> axum::response::Response {
        use axum::response::IntoResponse;
        use http::StatusCode;
        match *self {
            TerraformRepositoryError::InvalidRequest(message) => {
                crate::utils::ResponseBuilder::bad_request()
                    .body(message)
                    .into_response()
            }
            TerraformRepositoryError::NotFound(message) => crate::utils::ResponseBuilder::default()
                .status(StatusCode::NOT_FOUND)
                .body(message),
            TerraformRepositoryError::Conflict(message) => crate::utils::ResponseBuilder::default()
                .status(StatusCode::CONFLICT)
                .body(message),
            TerraformRepositoryError::Unsupported(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::NOT_IMPLEMENTED)
                    .body(message)
            }
            TerraformRepositoryError::IntegrityFailed(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(message)
            }
            TerraformRepositoryError::Unavailable(message)
            | TerraformRepositoryError::BadGateway(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(message)
            }
            TerraformRepositoryError::GatewayTimeout(message) => {
                crate::utils::ResponseBuilder::default()
                    .status(StatusCode::GATEWAY_TIMEOUT)
                    .body(message)
            }
            TerraformRepositoryError::Other(inner) => inner.into_response_boxed(),
        }
    }
}

/// Repository factory and metadata registration for Terraform repositories.
#[derive(Debug, Default)]
pub struct TerraformRepositoryType;

impl RepositoryType for TerraformRepositoryType {
    fn get_type(&self) -> &'static str {
        "terraform"
    }

    fn config_types(&self) -> Vec<&str> {
        vec![
            TerraformRepositoryConfigType::get_type_static(),
            RepositoryAuthConfigType::get_type_static(),
        ]
    }

    fn get_description(&self) -> RepositoryTypeDescription {
        RepositoryTypeDescription {
            type_name: "terraform",
            name: "Terraform",
            description: "A Terraform provider repository supporting network mirror and hosted registry protocols.",
            documentation_url: Some("https://pkgly.kingtux.dev/repositoryTypes/terraform/"),
            is_stable: false,
            required_configs: vec![TerraformRepositoryConfigType::get_type_static()],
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
                .get(TerraformRepositoryConfigType::get_type_static())
                .ok_or(RepositoryFactoryError::MissingConfig(
                    TerraformRepositoryConfigType::get_type_static(),
                ))?
                .clone();
            let _: TerraformRepositoryConfig = serde_json::from_value(config).map_err(|err| {
                RepositoryFactoryError::InvalidConfig("terraform", err.to_string())
            })?;
            Ok(NewRepository {
                name,
                uuid,
                repository_type: "terraform".to_string(),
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
            let config = DBRepositoryConfig::<TerraformRepositoryConfig>::get_config(
                repo.id,
                TerraformRepositoryConfigType::get_type_static(),
                &website.database,
            )
            .await?
            .map(|cfg| cfg.value.0)
            .unwrap_or_default();

            match config {
                TerraformRepositoryConfig::Hosted(hosted_config) => {
                    let hosted =
                        TerraformHosted::load(website, storage, repo, hosted_config).await?;
                    Ok(DynRepository::Terraform(TerraformRepository::Hosted(
                        hosted,
                    )))
                }
                TerraformRepositoryConfig::Proxy(proxy_config) => {
                    let proxy = TerraformProxy::load(website, storage, repo, proxy_config).await?;
                    Ok(DynRepository::Terraform(TerraformRepository::Proxy(proxy)))
                }
            }
        })
    }
}
