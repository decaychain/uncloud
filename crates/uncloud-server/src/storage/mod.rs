pub mod local;
pub mod retry;
pub mod s3;
pub mod sftp;
pub mod staging;

use async_trait::async_trait;
use std::pin::Pin;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use crate::error::{AppError, Result};

pub type BoxedAsyncRead = Pin<Box<dyn AsyncRead + Send + Unpin>>;
pub type BoxedAsyncWrite = Pin<Box<dyn AsyncWrite + Send + Unpin>>;

/// One on-disk entry surfaced by `StorageBackend::scan`.
#[derive(Debug, Clone)]
pub struct ScanEntry {
    /// Path relative to the backend root, using `/` separators.
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[async_trait]
pub trait StorageBackend: Send + Sync {
    /// Read a file, returning an async reader
    async fn read(&self, path: &str) -> Result<BoxedAsyncRead>;

    /// Read a file fully into memory and drop the reader before returning.
    /// Prefer this over `read()` whenever the caller plans to issue any
    /// further backend operations on the same `StorageBackend` while
    /// processing the bytes — pooled backends (SFTP) tie a connection-pool
    /// permit to the reader's lifetime, so holding one across a second
    /// `read()`/`write()` can deadlock under concurrency.
    async fn read_all(&self, path: &str) -> Result<Vec<u8>> {
        let mut reader = self.read(path).await?;
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .await
            .map_err(|e| AppError::Storage(format!("read_all failed: {e}")))?;
        Ok(buf)
    }

    /// Read a byte range from a file, returning an async reader that yields
    /// exactly `length` bytes starting at `offset`.
    async fn read_range(&self, path: &str, offset: u64, length: u64) -> Result<BoxedAsyncRead>;

    /// Write to a file from bytes
    async fn write(&self, path: &str, data: &[u8]) -> Result<()>;

    /// Write to a file from an async reader
    async fn write_stream(&self, path: &str, reader: BoxedAsyncRead, size: u64) -> Result<()>;

    /// Delete a file
    async fn delete(&self, path: &str) -> Result<()>;

    /// Check if path exists
    async fn exists(&self, path: &str) -> Result<bool>;

    /// Get available space in bytes (None if unknown/unlimited)
    async fn available_space(&self) -> Result<Option<u64>>;

    /// Create a temporary file for chunked uploads, returns temp path
    async fn create_temp(&self) -> Result<String>;

    /// Append to temporary file
    async fn append_temp(&self, temp_path: &str, data: &[u8]) -> Result<()>;

    /// Open a temporary file for reading. Lets an upload staged on one
    /// backend be copied to another when its destination storage was not
    /// known while it streamed.
    async fn read_temp(&self, temp_path: &str) -> Result<BoxedAsyncRead>;

    /// Finalize temp file to permanent location
    async fn finalize_temp(&self, temp_path: &str, final_path: &str) -> Result<()>;

    /// Abort and cleanup temp file
    async fn abort_temp(&self, temp_path: &str) -> Result<()>;

    /// Rename / move a file within the same backend. Creates parent dirs as needed.
    async fn rename(&self, from: &str, to: &str) -> Result<()>;

    /// Copy the current blob to a version archive path, leaving the original in place.
    async fn archive_version(&self, current: &str, version: &str) -> Result<()>;

    /// Copy a blob within the backend, leaving the source in place.
    async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.archive_version(from, to).await
    }

    /// Join temp files, in the given order, into a new one. Returns its path
    /// and the SHA-256 of its content; the parts are left for the caller.
    async fn concat_temps(&self, parts: &[String]) -> Result<(String, String)>;

    /// Move a file blob into the trash directory.
    async fn move_to_trash(&self, current: &str, trash: &str) -> Result<()>;

    /// Restore a file blob from the trash directory.
    async fn restore_from_trash(&self, trash: &str, restore: &str) -> Result<()>;

    /// Recursively enumerate files and directories under `prefix` (relative to
    /// backend root). Used by the admin rescan/import endpoint. `prefix` of
    /// `""` means the entire backend. Returned paths are relative to the
    /// backend root.
    async fn scan(&self, prefix: &str) -> Result<Vec<ScanEntry>>;
}

/// `concat_temps` for backends whose temp files live on the local disk.
async fn concat_local_files(
    parts: &[std::path::PathBuf],
    target: &std::path::Path,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let failed = |e: std::io::Error| AppError::Storage(format!("Failed to join temp files: {e}"));
    let mut output = tokio::fs::File::create(target).await.map_err(failed)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    for part in parts {
        let mut input = tokio::fs::File::open(part).await.map_err(failed)?;
        loop {
            let n = input.read(&mut buf).await.map_err(failed)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            output.write_all(&buf[..n]).await.map_err(failed)?;
        }
    }
    output.sync_all().await.map_err(failed)?;
    Ok(hex::encode(hasher.finalize()))
}

pub use local::LocalStorage;
pub use s3::S3Storage;
pub use sftp::SftpStorage;
pub use staging::{StagedUpload, UploadStaging};
