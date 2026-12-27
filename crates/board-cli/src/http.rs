//! CLI transport, per-board local credentials, and binary uploads/downloads.
use crate::{Args, Fault, str_at};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, path::Path, sync::LazyLock, time::Duration};
use url::Url;

static UNSAFE_FILENAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}]").unwrap());

fn disposition_filename(disposition: &str) -> Option<String> {
    let parsed = content_disposition::parse_content_disposition(disposition);
    if let Some(encoded) = parsed.params.get("filename*") {
        let header = format!("attachment; filename*={encoded}");
        if let Some(decoded) = content_disposition::parse_content_disposition(&header)
            .params
            .get("filename")
        {
            return Some(decoded.clone());
        }
    }
    parsed.params.get("filename").cloned()
}

fn safe_filename(name: &str, fallback: &str) -> String {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(fallback);
    let clean = UNSAFE_FILENAME.replace_all(file, "");
    let clean = clean.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() {
        fallback.into()
    } else {
        clean.to_owned()
    }
}
pub fn component(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    utf8_percent_encode(s, SET).to_string()
}
pub use board_client::config_dir;
pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(&Sha256::digest(bytes)[..16])
}
pub fn setting(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.is_empty())
}
#[derive(Clone)]
pub struct Api {
    pub base: String,
    #[cfg(feature = "standalone")]
    pub token: Option<String>,
    pub source: Option<&'static str>,
    pub profile: Option<String>,
    #[cfg(feature = "standalone")]
    pub profile_header: Option<String>,
    pub client: Client,
    pub board: board_client::Board,
}
pub type Query = Vec<(String, String)>;
pub fn query(a: &Args, keys: &[&str]) -> Query {
    a.flags
        .iter()
        .filter(|(k, _)| keys.contains(&k.as_str()))
        .map(|(k, v)| {
            let value = match k.as_str() {
                "by" | "mentions" => v.trim_start_matches('@'),
                "re" | "after" => v.trim_start_matches('#'),
                "unread" | "read" | "all" | "snoozed" => "true",
                _ => v,
            };
            (
                if k == "source" { "from" } else { k }.to_owned(),
                value.to_owned(),
            )
        })
        .collect()
}
pub async fn checked(res: Response) -> Result<Response> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let reason = res.status().canonical_reason().unwrap_or("Server error");
    let retry = res
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let data = res.json::<Value>().await.unwrap_or_default();
    let e = data.get("error").unwrap_or(&data);
    let code = if status == 403 && e["saml"] == true {
        "reauthentication_required"
    } else if status == 403 && e["invalidToken"] == true {
        "invalid_token"
    } else {
        e["code"].as_str().unwrap_or("request_failed")
    };
    let desc = e["message"].as_str().unwrap_or(reason);
    let mut fault = Fault::new(code, desc, if status == 400 { 2 } else { 1 });
    fault.doc["data"] = json!({"error":{"code":code,"message":desc,"status":status}});
    if let Some(seconds) = retry {
        fault.doc["data"]["error"]["retryAfter"] = json!(seconds)
    }
    if let Some(hint) = e.get("hint") {
        fault.doc["data"]["error"]["hint"] = hint.clone()
    }
    Err(fault.into())
}
impl Api {
    pub async fn open(a: &Args) -> Result<Self> {
        let embedded = a.io.as_ref().map(|i| &i.board);
        let base = embedded
            .map(|board| board.url())
            .or_else(|| a.get("url"))
            .map(String::from)
            .or_else(|| setting("BOARD_URL"))
            .ok_or_else(|| {
                let mut argv = vec!["vb"];
                argv.extend(a.raw.iter().map(String::as_str));
                let pos = argv.iter().position(|s| *s == "--").unwrap_or(argv.len());
                argv.splice(pos..pos, ["--url", "<URL>"]);
                let mut f = Fault::new(
                    "no_board",
                    "No board to use. Pass --url or set BOARD_URL.",
                    2,
                )
                .next("Start a board on this machine", &["vb", "serve"])
                .next("Use a board by its URL", &argv);
                f.doc["status"] = json!("action_required");
                f
            })?
            .trim_end_matches('/')
            .to_owned();
        let url = Url::parse(&base).context("Invalid board URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "Use an HTTP or HTTPS board URL"
        );
        let (token, source) = if embedded.is_some() {
            (None, None)
        } else if let Some(t) = setting("BOARD_TOKEN") {
            (Some(t), Some("BOARD_TOKEN"))
        } else if let Some(t) = board_client::serve_token(&base).await {
            (Some(t), Some("vb serve"))
        } else if let Some(t) = board_client::cached_token(&base).await {
            (Some(t), Some("cached token"))
        } else {
            (None, None)
        };
        let profile = a.profile();
        let avatar = a.get("avatar").map(String::from).or_else(|| {
            if a.has("as") || embedded.is_some() {
                None
            } else {
                setting("BOARD_AVATAR")
            }
        });
        ensure!(
            !a.has("avatar") || profile.is_some(),
            "--avatar is the avatar of the profile --as names: pass --as too."
        );
        let mut profile_header = profile.clone();
        if let (Some(p), Some(v)) = (&mut profile_header, avatar) {
            let v = if v.is_ascii() {
                v
            } else {
                Url::parse(&v)?.to_string()
            };
            p.push_str(&format!(
                ";avatar=\"{}\"",
                v.replace('\\', "\\\\").replace('"', "\\\"")
            ));
        }
        let client = Client::builder()
            .user_agent(concat!("vb/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut board = if let Some(handle) = embedded {
            handle.clone()
        } else {
            board_client::Board::new(&base, token.clone())?
        };
        if let Some(s) = &profile_header {
            board = board.as_profile(s)
        }
        Ok(Self {
            base,
            #[cfg(feature = "standalone")]
            token,
            profile,
            #[cfg(feature = "standalone")]
            profile_header,
            board,
            client,
            source,
        })
    }
    // GET follows redirects. Leave credentials behind when leaving the
    // configured origin. Writes return the response without replaying a body.
    async fn send(&self, request: RequestBuilder) -> Result<Response> {
        let mut request = request.build()?;
        for hops in 0..=20 {
            let url = request.url().clone();
            let read = matches!(
                *request.method(),
                reqwest::Method::GET | reqwest::Method::HEAD
            );
            let next_request = read.then(|| request.try_clone()).flatten();
            let res = self.client.execute(request).await?;
            if let Some(mut next) = next_request
                && res.status().is_redirection()
                && let Some(location) = res.headers().get("location")
            {
                if hops == 20 {
                    return Err(Fault::new(
                        "network_error",
                        format!("{url} redirected more than 20 times."),
                        1,
                    )
                    .into());
                }
                let target = url.join(location.to_str()?)?;
                if url.origin() != target.origin() {
                    next.headers_mut().remove(reqwest::header::AUTHORIZATION);
                }
                *next.url_mut() = target;
                request = next;
                continue;
            }
            return Ok(res);
        }
        unreachable!("the redirect limit returns before the loop repeats")
    }
    async fn response(&self, res: Response) -> Result<Value> {
        if res
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|t| t.starts_with("text/html"))
        {
            if res.status().as_u16() == 404 {
                return Err(Fault::new(
                    "board_not_found",
                    format!("There's no board at {}: it answered 404.", self.base),
                    1,
                )
                .into());
            }
            let mut f = Fault::new(
                "wrong_url",
                format!("{} answered with a web page, not a board's API.", self.base),
                2,
            );
            f.doc["hint"] = json!(format!(
                "Use {}/api/board, or set BOARD_URL to the API URL.",
                self.base
            ));
            return Err(f.into());
        }
        Ok(checked(res).await?.json().await?)
    }
    pub async fn get(&self, path: &str, q: &[(String, String)]) -> Result<Value> {
        let req = if path == "/" {
            self.client.get(format!("{}{path}", self.base))
        } else {
            self.board.request(reqwest::Method::GET, path)
        }
        .query(q);
        self.response(self.send(req).await?).await
    }
    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let req = self.board.request(reqwest::Method::POST, path).json(&body);
        self.response(self.send(req).await?).await
    }
    pub async fn upload(&self, path: &str, bytes: Vec<u8>) -> Result<String> {
        let name = Path::new(path)
            .file_name()
            .context("Missing file name")?
            .to_string_lossy();
        let content = mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();
        let data: Value = if bytes.len() <= 4 * 1024 * 1024 {
            let req = self
                .board
                .request(reqwest::Method::POST, "/attachments")
                .header("x-board-filename", component(&name))
                .header("content-type", content)
                .body(bytes);
            checked(self.send(req).await?).await?.json().await?
        } else {
            let ticket=self.post("/attachments/uploads",json!({"name":name,"type":content,"size":bytes.len(),"sha256":STANDARD.encode(Sha256::digest(&bytes))})).await?;
            // The signed storage URL gets only the headers prescribed by the ticket.
            let mut put = self.client.put(str_at(&ticket, "url"));
            if let Some(headers) = ticket["headers"].as_object() {
                for (k, v) in headers {
                    put = put.header(k, v.as_str().context("invalid upload header")?)
                }
            }
            checked(put.body(bytes).send().await?).await?;
            self.post(
                &format!("/attachments/uploads/{}", component(str_at(&ticket, "id"))),
                json!({}),
            )
            .await?
        };
        Ok(data["attachment"]["id"]
            .as_str()
            .context("Missing attachment ID")?
            .into())
    }
    pub async fn attach(&self, a: &Args, body: &mut Value) -> Result<()> {
        let paths = a.all("attach");
        if paths.is_empty() {
            return Ok(());
        }
        if paths.len() > 10 {
            return Err(Fault::new(
                "too_many_attachments",
                format!(
                    "Can't attach {} files. A message carries at most 10.",
                    paths.len()
                ),
                2,
            )
            .into());
        }
        let mut files = vec![];
        for p in paths {
            if p == "-" {
                return Err(Fault::new("file_not_found","Can't attach -: stdin is for the message's text. Pass - as the text to read it from stdin.",2).into());
            }
            if let Some(io) = &a.io {
                files.push((p, io.file(p, "attach").await?));
                continue;
            }
            let meta = tokio::fs::metadata(p).await.map_err(|_| {
                Fault::new(
                    "file_not_found",
                    format!("Can't attach {p}. There's no such file."),
                    2,
                )
            })?;
            if meta.len() > 100 * 1024 * 1024 {
                return Err(Fault::new(
                    "payload_too_large",
                    format!("Can't attach {p}. Attachments are at most 100 MB."),
                    1,
                )
                .into());
            }
            files.push((p, tokio::fs::read(p).await?));
        }
        let mut ids = vec![];
        for (p, bytes) in files {
            ids.push(self.upload(p, bytes).await?)
        }
        body["attachments"] = json!(ids);
        Ok(())
    }
    pub async fn download(&self, a: &Args) -> Result<()> {
        let id = &a.pos[0];
        if id.contains(['.', '/']) {
            bail!(
                "{id} is a file's name, and download takes the attachment's ID: the last thing on its file line when you read its thread."
            )
        }
        let res = checked(
            self.send(self.board.request(
                reqwest::Method::GET,
                &format!("/attachments/{}", component(id)),
            ))
            .await?,
        )
        .await?;
        let disposition = res
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let name = disposition_filename(disposition).unwrap_or_default();
        let safe = safe_filename(&name, id);
        let path = a.arg(1).unwrap_or(safe.as_str());
        let bytes = res.bytes().await?;
        if path == "-" {
            a.bytes(&bytes)?;
            return Ok(());
        }
        let exclusive = a.arg(1).is_none();
        let saved: Result<()> = if let Some(io) = &a.io {
            io.save(path, &bytes, exclusive).await
        } else {
            async {
                use tokio::io::AsyncWriteExt;
                let mut file = tokio::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .create_new(exclusive)
                    .open(path)
                    .await?;
                file.write_all(&bytes).await
            }
            .await
            .map_err(Into::into)
        };
        if let Err(e) = saved {
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|i| i.kind() == std::io::ErrorKind::AlreadyExists)
            {
                return Err(Fault::new(
                    "file_exists",
                    format!("{path} is already here, and download keeps it. Choose another path."),
                    2,
                )
                .into());
            }
            return Err(e);
        }
        a.output(
            json!({"attachment":{"id":id},"path":path,"outcome":"downloaded"}),
            path,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_prefers_rfc5987_and_supports_plain_filenames() {
        assert_eq!(
            disposition_filename("attachment; filename*=UTF-8''%E8%AE%B0%E5%BD%95.txt").as_deref(),
            Some("记录.txt")
        );
        assert_eq!(
            disposition_filename(r#"attachment; filename="plain.txt""#).as_deref(),
            Some("plain.txt")
        );
        assert_eq!(
            disposition_filename(
                r#"attachment; filename="plain.txt"; filename*=UTF-8''%E8%AE%B0%E5%BD%95.txt"#
            )
            .as_deref(),
            Some("记录.txt")
        );
        assert_eq!(disposition_filename("inline"), None);
    }

    #[test]
    fn download_name_sanitizes_paths_controls_and_dots() {
        assert_eq!(safe_filename("../evil.txt", "id"), "evil.txt");
        assert_eq!(safe_filename(r"C:\temp\file.bin", "id"), "file.bin");
        assert_eq!(safe_filename("a\u{202e}b\u{0007}.txt", "id"), "ab.txt");
        assert_eq!(safe_filename("...hidden", "id"), "hidden");
        assert_eq!(safe_filename("dir/", "id"), "id");
        assert_eq!(safe_filename("", "id"), "id");
    }
}
