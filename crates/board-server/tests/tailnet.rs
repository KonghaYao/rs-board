//! Tailnet mode only trusts local forwarding headers behind a loopback listener.
use board_server::{Options, serve};
use std::ffi::OsString;
use std::path::Path;

struct ConfigHome {
    old: Option<OsString>,
}
impl ConfigHome {
    fn set(root: &Path) -> Self {
        let old = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: this test binary has a single test, so no other test reads the
        // environment concurrently; the previous value is restored on drop.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", root) };
        Self { old }
    }
}
impl Drop for ConfigHome {
    fn drop(&mut self) {
        // SAFETY: see ConfigHome::set; this runs after the test body.
        unsafe {
            match self.old.take() {
                Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }
    }
}

#[tokio::test]
async fn non_loopback_tailnet_serve_fails_before_saving_credentials() -> anyhow::Result<()> {
    for bind in ["0.0.0.0", "::"] {
        let config = tempfile::tempdir()?;
        let _home = ConfigHome::set(config.path());
        let dir = tempfile::tempdir()?;
        let options = Options {
            port: 0,
            dir: dir.path().join("board"),
            inspect: false,
            open: false,
            hosts: vec![],
            tailscale: vec!["board.example.ts.net".into()],
            bind: bind.into(),
            database_url: None,
            memory: true,
        };
        let err = serve(options).await.unwrap_err();
        assert!(
            err.to_string().contains("loopback"),
            "unexpected error: {err}"
        );
        assert!(
            !config.path().join("board").join("local").exists(),
            "credentials must not be written before the tailnet bind check"
        );
        assert!(!dir.path().join("board").exists());
    }
    Ok(())
}
