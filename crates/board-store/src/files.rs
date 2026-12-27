use super::{attachment_exists, attachment_not_found, io};
use board_core::Result;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncWriteExt;

static TEMP: AtomicU64 = AtomicU64::new(0);

/// Publish attachment bytes without ever replacing an existing key.
///
/// The bytes are completely written and flushed to a unique file in the same
/// directory, then hard-linked into place. `hard_link` fails when the final
/// name already exists on every supported platform, which gives atomic
/// write-once semantics even where `rename` would overwrite the target.
pub(super) async fn put(dir: &Path, key: &str, bytes: &[u8]) -> Result<()> {
    tokio::fs::create_dir_all(dir).await.map_err(io)?;
    let target = dir.join(key);
    let (temp, mut file) = create_temp(dir).await?;
    let written = async {
        file.write_all(bytes).await.map_err(io)?;
        file.flush().await.map_err(io)?;
        file.sync_all().await.map_err(io)?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(err) = written {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(err);
    }
    let published = tokio::fs::hard_link(&temp, &target).await;
    let _ = tokio::fs::remove_file(&temp).await;
    match published {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(attachment_exists()),
        Err(err) => Err(io(err)),
    }
}

async fn create_temp(dir: &Path) -> Result<(PathBuf, tokio::fs::File)> {
    loop {
        let id = TEMP.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".tmp-{}-{id}", std::process::id()));
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(io(err)),
        }
    }
}

pub(super) async fn get(dir: &Path, key: &str) -> Result<Vec<u8>> {
    match tokio::fs::read(dir.join(key)).await {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(attachment_not_found()),
        Err(err) if err.kind() == std::io::ErrorKind::IsADirectory => Err(attachment_not_found()),
        Err(err) => Err(io(err)),
    }
}
