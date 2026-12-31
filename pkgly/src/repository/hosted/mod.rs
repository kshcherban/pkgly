//! Hosted repository implementations and archive measurements.

pub use crate::repository::ansible::AnsibleRepository;
pub use crate::repository::cargo::CargoRegistry;
pub use crate::repository::deb::DebRepository;
pub use crate::repository::docker::hosted::DockerHosted;
pub use crate::repository::go::GoRepository;
pub use crate::repository::helm::HelmRepository;
pub use crate::repository::maven::MavenRepository;
pub use crate::repository::npm::NPMRegistry;
pub use crate::repository::php::PhpRepository;
pub use crate::repository::python::PythonRepository;
pub use crate::repository::terraform::TerraformRepository;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Byte count and lowercase SHA-256 of a hosted archive.
#[derive(Debug, PartialEq, Eq)]
pub struct HostedFile {
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

impl HostedFile {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }

    pub(crate) async fn read(mut reader: impl AsyncRead + Unpin) -> std::io::Result<Self> {
        let mut buffer = vec![0; 64 * 1024];
        let mut hash = Sha256::new();
        let mut size = 0;
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
            size += count as u64;
        }
        Ok(Self {
            size,
            sha256: format!("{:x}", hash.finalize()),
        })
    }

    pub(crate) fn fill_missing(&self, metadata: &mut Value) {
        if metadata["size"].is_null() {
            metadata["size"] = self.size.into();
        }
        if metadata["sha256"].is_null()
            || metadata["sha256"]
                .as_str()
                .is_some_and(|s| s.trim().is_empty())
        {
            metadata["sha256"] = self.sha256.clone().into();
        }
    }
}

/// Refresh the two server-owned fields after replacing an existing archive.
pub(crate) async fn refresh_file(
    database: &sqlx::PgPool,
    id: uuid::Uuid,
    file: &HostedFile,
) -> Result<(), sqlx::Error> {
    use nr_core::database::entities::{
        package_file::DBPackageFile, project::versions::DBProjectVersion,
    };
    let version = sqlx::query_as::<_, DBProjectVersion>(
        "UPDATE project_versions SET extra = jsonb_set(extra, '{extra}', (extra->'extra') || $2),
         updated_at = NOW() WHERE id = $1 RETURNING *",
    )
    .bind(id)
    .bind(serde_json::json!({"size":file.size,"sha256":file.sha256}))
    .fetch_one(database)
    .await?;
    DBPackageFile::upsert_from_project_version(database, &version).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
