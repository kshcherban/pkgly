// ABOUTME: Spools provider ZIP streams into automatically cleaned temporary files.
// ABOUTME: Bounds disk usage per archive and measures the exact bytes received.
use super::TerraformRepositoryError;
use crate::utils::ResponseBuilder;
use axum::{body::Body, response::Response};
use futures::StreamExt;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

pub(super) const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;

pub(super) struct StagedArchive {
    file: tokio::fs::File,
    path: tempfile::TempPath,
    hasher: Sha256,
    pub size: u64,
}

impl StagedArchive {
    pub fn create() -> Result<Self, TerraformRepositoryError> {
        let (file, path) = tempfile::NamedTempFile::new()
            .map_err(stage_error)?
            .into_parts();
        Ok(Self {
            file: tokio::fs::File::from_std(file),
            path,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    pub async fn write(&mut self, data: &[u8], limit: u64) -> Result<(), TerraformRepositoryError> {
        if data.len() as u64 > limit.saturating_sub(self.size) {
            return Err(TerraformRepositoryError::InvalidRequest(
                "Provider archive exceeds size limit".into(),
            ));
        }
        self.file.write_all(data).await.map_err(stage_error)?;
        self.hasher.update(data);
        self.size += data.len() as u64;
        Ok(())
    }

    pub async fn finish(&mut self) -> Result<(), TerraformRepositoryError> {
        self.file.flush().await.map_err(stage_error)
    }

    /// Serve verified bytes while storage builds its hash sidecar in the background.
    pub async fn into_response(
        mut self,
        head_only: bool,
    ) -> Result<Response, TerraformRepositoryError> {
        let etag = self.digest();
        let builder = ResponseBuilder::ok()
            .header(CONTENT_TYPE, "application/zip")
            .header(CONTENT_LENGTH, self.size.to_string())
            .header(ETAG, etag);
        if head_only {
            return Ok(builder.body(Body::empty()));
        }
        self.file.rewind().await.map_err(stage_error)?;
        let stream = ReaderStream::with_capacity(self.file, 64 * 1024);
        // Keep the temporary path alive until the response completes or is dropped.
        let path = self.path;
        Ok(builder.body(Body::from_stream(stream.map(move |chunk| {
            let _guard = &path;
            chunk
        }))))
    }

    pub fn digest(&self) -> String {
        format!("{:x}", self.hasher.clone().finalize())
    }
    pub fn path(&self) -> PathBuf {
        self.path.to_path_buf()
    }
}

/// Use the verified release record even while storage is still computing other hashes.
pub(super) async fn local_response(
    file: tokio::fs::File,
    meta: &super::types::ProviderPlatformMetadata,
    head_only: bool,
) -> Result<Response, TerraformRepositoryError> {
    if file.metadata().await.map_err(stage_error)?.len() != meta.size {
        return Err(TerraformRepositoryError::IntegrityFailed(
            "Cached provider size differs from the verified release".into(),
        ));
    }
    let body = if head_only {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::with_capacity(file, 64 * 1024))
    };
    Ok(ResponseBuilder::ok()
        .header(CONTENT_TYPE, "application/zip")
        .header(CONTENT_LENGTH, meta.size.to_string())
        .header(ETAG, meta.shasum.clone())
        .body(body))
}

pub(super) fn stage_error(error: std::io::Error) -> TerraformRepositoryError {
    TerraformRepositoryError::Other(Box::new(crate::error::OtherInternalError::new(error)))
}
