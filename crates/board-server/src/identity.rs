use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use board_core::{Error, Request, Result, millis};
use chrono::{DateTime, SecondsFormat};
use rand::{RngCore, rngs::OsRng};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::LazyLock};
use subtle::ConstantTimeEq;
use tokio::fs as disk;
use tokio::io::AsyncWriteExt;

pub struct Identity {
    pub handle: String,
    pub token: String,
    token_digest: [u8; 32],
    pub expires: String,
    expires_ms: i64,
    pub audience: String,
}
impl Identity {
    pub fn issue(audience: &str, handle: &str) -> Self {
        let issued = millis() / 1000;
        let exp = issued + 30 * 24 * 3600;
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let token = B64.encode(bytes);
        Self {
            handle: handle.to_owned(),
            token_digest: Sha256::digest(token.as_bytes()).into(),
            token,
            expires: DateTime::from_timestamp(exp, 0)
                .unwrap()
                .to_rfc3339_opts(SecondsFormat::Millis, true),
            expires_ms: exp * 1000,
            audience: audience.to_string(),
        }
    }
    pub async fn save(&self) -> anyhow::Result<LocalToken> {
        let dir = board_client::config_dir()?.join("local");
        disk::create_dir_all(&dir).await?;
        let path = dir.join(format!(
            "{}.json",
            &hex::encode(Sha256::digest(self.audience.as_bytes()))[..32]
        ));
        let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let content = json!({"url":self.audience,"token":self.token,"handle":self.handle});
        let body = content.to_string();
        let saved = async {
            let mut options = disk::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&tmp).await?;
            file.write_all(body.as_bytes()).await?;
            file.flush().await?;
            drop(file);
            disk::rename(&tmp, &path).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(err) = saved {
            let _ = disk::remove_file(&tmp).await;
            return Err(err);
        }
        Ok(LocalToken(path))
    }
    pub fn authenticate(&self, r: Request, tailnet: bool, audience: &str) -> Result<Request> {
        let authorization = r.headers.get("authorization");
        let own = authorization
            .and_then(Value::as_str)
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
            .is_some_and(|(_, token)| {
                let token = token.trim_start_matches(' ');
                let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                bool::from(self.token_digest.ct_eq(&digest))
                    && audience == self.audience
                    && millis() < self.expires_ms
            });
        static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}@[a-z0-9][a-z0-9.-]{0,127}$").unwrap()
        });
        let login = r.headers["tailscale-user-login"]
            .as_str()
            .filter(|_| tailnet && authorization.is_none())
            .map(|login| login.trim().to_ascii_lowercase())
            .filter(|login| LOGIN.is_match(login));
        let principal = if let Some(login) = login {
            let origin = audience.trim_end_matches("/api/board");
            if r.headers["sec-fetch-site"]
                .as_str()
                .is_some_and(|s| !matches!(s, "same-origin" | "none"))
                || r.headers["origin"].as_str().is_some_and(|s| s != origin)
            {
                return Err(Error::new(
                    403,
                    "forbidden",
                    "a page on another site can't act as you on this board",
                ));
            }
            format!("tailscale:user:{login}")
        } else if own {
            format!("local:user:{}", self.handle)
        } else {
            return Err(Error::new(
                401,
                "unauthorized",
                if authorization.is_none() {
                    "missing bearer token"
                } else {
                    "invalid token"
                },
            ));
        };
        let mut req = r;
        if let Some(header) = req.headers["x-board-can"].as_str() {
            board_access::parse_can(header)?;
        }
        let profile = req.headers["x-board-profile"]
            .as_str()
            .map(profile_name)
            .transpose()?;
        req = req.as_user(&principal, profile.as_deref());
        Ok(req)
    }
}
pub struct LocalToken(PathBuf);
impl LocalToken {
    /// Remove the cached credential file. Dropping the token leaves the file
    /// behind; shutdown and failure paths must await this explicitly.
    pub async fn remove(self) -> anyhow::Result<()> {
        match disk::remove_file(&self.0).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}
/// Resolve a profile header to its canonical board identity.
pub fn profile_name(input: &str) -> Result<String> {
    static PROFILE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[a-z][a-z0-9-]*(?:/[a-z0-9](?:[a-z0-9_-]*[a-z0-9])?)*$").unwrap()
    });
    let name = input
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches('"');
    if name.len() > 128 || !PROFILE.is_match(name) {
        return Err(Error::new(400, "invalid_profile", "invalid profile name"));
    }
    Ok(name.to_ascii_lowercase())
}
fn normalize_handle(raw: &str) -> String {
    let normalized = Regex::new("[^a-z0-9._-]+")
        .unwrap()
        .replace_all(&raw.to_ascii_lowercase(), "-")
        .into_owned();
    let part = normalized.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let plain = part[..part.len().min(64)].trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    if plain.is_empty() {
        "user".into()
    } else {
        plain.into()
    }
}
pub fn local_handle() -> String {
    let raw = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| whoami::username().ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "user".into());
    normalize_handle(&raw)
}
pub fn me(s: &board_core::State, r: &Request, expires: &str) -> Value {
    let actor = r.actor_view();
    let mut out = json!({
        "actor": r.actor(),
        "principal": r.principal(),
        "kind": actor.kind,
        "handle": actor.handle,
        "name": actor.name,
        "avatar": actor.avatar,
        "profile": r.by.profile,
        "expiresAt": expires,
        "can": board_access::summary(s, r)
    });
    if let Some(via) = actor.via {
        out["via"] = json!(via);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: Value) -> Request {
        Request {
            headers,
            ..Request::default()
        }
    }

    #[test]
    fn local_token_is_an_opaque_256_bit_secret() {
        let identity = Identity::issue("http://localhost", "alice");
        let other = Identity::issue("http://localhost", "alice");
        assert!(!identity.token.contains('.'));
        assert_eq!(B64.decode(&identity.token).unwrap().len(), 32);
        assert_ne!(identity.token, other.token);
    }

    #[test]
    fn authenticate_accepts_own_token_with_case_insensitive_bearer() {
        let identity = Identity::issue("http://localhost/api/board", "alice");
        for scheme in ["Bearer", "bearer", "BEARER"] {
            let r = request(json!({"authorization": format!("{scheme} {}", identity.token)}));
            let r = identity
                .authenticate(r, false, "http://localhost/api/board")
                .unwrap();
            assert_eq!(r.principal(), "local:user:alice");
        }
    }

    #[test]
    fn authenticate_rejects_missing_tampered_wrong_audience_and_expired_tokens() {
        let audience = "http://localhost/api/board";
        let identity = Identity::issue(audience, "alice");

        let missing = identity.authenticate(request(json!({})), false, audience);
        assert_eq!(missing.unwrap_err().code, "unauthorized");
        let err = identity
            .authenticate(request(json!({"authorization": "Bearer"})), false, audience)
            .unwrap_err();
        assert_eq!(err.status, 401);
        assert_eq!(err.message, "invalid token");

        let tampered = format!("{}x", identity.token);
        for value in [
            json!(format!("Bearer {tampered}")),
            json!(format!("Basic {}", identity.token)),
        ] {
            let err = identity
                .authenticate(request(json!({ "authorization": value })), false, audience)
                .unwrap_err();
            assert_eq!(err.status, 401);
            assert_eq!(err.code, "unauthorized");
        }

        let err = identity
            .authenticate(
                request(json!({"authorization": format!("Bearer {}", identity.token)})),
                false,
                "http://other/api/board",
            )
            .unwrap_err();
        assert_eq!(err.status, 401);

        let mut expired = Identity::issue(audience, "alice");
        expired.expires_ms = millis() - 1;
        let err = expired
            .authenticate(
                request(json!({"authorization": format!("Bearer {}", expired.token)})),
                false,
                audience,
            )
            .unwrap_err();
        assert_eq!(err.status, 401);
    }

    #[test]
    fn handle_normalization_matches_domain_users_and_limits() {
        assert_eq!(normalize_handle(r"CORP\Alice.Smith"), "corp-alice.smith");
        assert_eq!(normalize_handle("--Alice__01--"), "alice__01");
        assert_eq!(normalize_handle("!!!@@@"), "user");
        assert_eq!(normalize_handle(&"A".repeat(100)), "a".repeat(64));
    }

    #[test]
    fn tailnet_login_is_only_trusted_when_enabled() {
        let audience = "https://board.example.ts.net/api/board";
        let identity = Identity::issue(audience, "alice");
        let r = request(json!({"tailscale-user-login": "Ada@Example.com"}));
        let err = identity.authenticate(r, false, audience).unwrap_err();
        assert_eq!(err.status, 401);

        let r = request(json!({"tailscale-user-login": "Ada@Example.com"}));
        let r = identity.authenticate(r, true, audience).unwrap();
        assert_eq!(r.principal(), "tailscale:user:ada@example.com");
    }

    #[tokio::test]
    async fn serve_finish_stops_worker_and_removes_token_regardless_of_result() {
        let dir = tempfile::tempdir().unwrap();
        for result in [Err(std::io::Error::other("serve failed")), Ok(())] {
            let path = dir.path().join("local-token.json");
            disk::write(&path, b"token").await.unwrap();
            let board = crate::Board::memory();
            let worker = board.start_background();
            let outcome = crate::finish_serve(result, worker, LocalToken(path.clone())).await;
            if outcome.is_err() {
                assert!(outcome.unwrap_err().to_string().contains("serve failed"));
            }
            assert!(!path.exists());
        }
    }
}
