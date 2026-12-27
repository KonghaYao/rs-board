//! Local credential files: atomic async replacement, permissions and explicit cleanup.
use board_server::Identity;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

struct ConfigHome {
    key: &'static str,
    old: Option<OsString>,
}
impl ConfigHome {
    fn set(root: &Path) -> Self {
        let old = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: this test binary has a single test, so no other test reads the
        // environment concurrently; the previous value is restored on drop.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", root) };
        Self {
            key: "XDG_CONFIG_HOME",
            old,
        }
    }
}
impl Drop for ConfigHome {
    fn drop(&mut self) {
        // SAFETY: see ConfigHome::set; this runs after the test body.
        unsafe {
            match self.old.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn files_in(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        entries.push((entry.file_name(), entry.path()));
    }
    entries.sort();
    Ok(entries.into_iter().map(|(_, path)| path).collect())
}

fn contents(path: &Path) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

#[tokio::test]
async fn save_is_private_atomic_and_removed_only_explicitly() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let _home = ConfigHome::set(root.path());
    let local = root.path().join("board").join("local");
    let identity = Identity::issue("http://localhost:4100/api/board", "alice");
    let expected = serde_json::json!({
        "url": "http://localhost:4100/api/board",
        "token": identity.token.clone(),
        "handle": "alice"
    });

    let token = identity.save().await?;
    let entries = files_in(&local)?;
    assert_eq!(
        entries.len(),
        1,
        "unexpected local credential entries: {entries:?}"
    );
    let path = entries[0].clone();
    assert_eq!(path.extension().and_then(|v| v.to_str()), Some("json"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(contents(&path)?, expected);

    drop(token);
    assert!(path.exists(), "dropping a token must leave the cached file");
    let token = Identity::issue("http://localhost:4100/api/board", "alice")
        .save()
        .await?;
    token.remove().await?;
    assert!(!path.exists());
    // Removing again when the file is already gone succeeds.
    let gone = Identity::issue("http://localhost:4100/api/board", "alice")
        .save()
        .await?;
    gone.remove().await?;
    let missing = Identity::issue("http://localhost:4100/api/board", "alice")
        .save()
        .await?;
    std::fs::remove_file(&path)?;
    missing.remove().await?;

    // Concurrent saves must leave one complete JSON document and no temp files.
    let (first, second) = tokio::join!(identity.save(), identity.save());
    let (first, second) = (first?, second?);
    let entries = files_in(&local)?;
    assert_eq!(
        entries,
        vec![path.clone()],
        "temp file remained: {entries:?}"
    );
    assert_eq!(contents(&path)?, expected);
    drop((first, second));
    let other = Identity::issue("http://localhost:4100/api/board", "bob");
    let (first, second) = tokio::join!(identity.save(), other.save());
    let (first, second) = (first?, second?);
    let saved = contents(&path)?;
    let alice = serde_json::json!({
        "url": "http://localhost:4100/api/board",
        "token": identity.token.clone(),
        "handle": "alice"
    });
    let bob = serde_json::json!({
        "url": "http://localhost:4100/api/board",
        "token": other.token.clone(),
        "handle": "bob"
    });
    assert!(saved == alice || saved == bob, "torn credential: {saved}");
    assert_eq!(files_in(&local)?, vec![path.clone()]);
    first.remove().await?;
    second.remove().await?;

    // A failed replacement must remove its temp file instead of leaking it.
    let failing = Identity::issue("http://localhost:4100/api/board-fail", "carol");
    let probe = failing.save().await?;
    let collision = files_in(&local)?;
    assert_eq!(collision.len(), 1, "unexpected entries: {collision:?}");
    let collision = collision[0].clone();
    probe.remove().await?;
    std::fs::create_dir(&collision)?;
    assert!(failing.save().await.is_err());
    let entries = files_in(&local)?;
    assert_eq!(entries, vec![collision.clone()]);
    assert!(std::fs::metadata(&collision)?.is_dir());
    Ok(())
}
