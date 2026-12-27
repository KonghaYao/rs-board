//! Board commands, available in the standalone binary and on a client handle.
//!
//! Use the library without its local server and inspector by disabling default
//! features. Create a [Session] per handle to retain task claims across calls.
//!
//! ```no_run
//! # async fn call(board:board_client::Board) {
//! use board_cli::{Session,VbOptions};
//! let session=Session::new(board);
//! let result=session.vb(["read","dev","--json"], VbOptions::default()).await;
//! if result.code==0 {println!("{}",result.text())}
//! # }
//! ```
mod admin;
mod args;
mod embedded;
pub use embedded::{
    ClaimStore, MemoryClaims, ReadFile, Session, VbOptions, VbResult, WriteFile, vb,
};
mod failure;
#[cfg(feature = "standalone")]
mod hooks;
mod http;
mod messages;
mod projects;
mod render;
mod tasks;
use anyhow::{Context, Result, ensure};
use args::Args;
pub use args::command_word;
use chrono::{DateTime, SecondsFormat, Utc};
use http::{Api, component, query};
use serde_json::{Value, json};
use std::{fmt, io::Write, path::PathBuf, time::Duration};

#[derive(Debug)]
pub struct Fault {
    pub doc: Value,
    pub exit: u8,
}
impl Fault {
    pub fn next(mut self, when: &str, argv: &[&str]) -> Self {
        if self.doc.get("next").is_none() {
            self.doc["next"] = json!([])
        }
        let command = argv
            .iter()
            .map(|v| render::shell(v))
            .collect::<Vec<_>>()
            .join(" ");
        self.doc["next"]
            .as_array_mut()
            .unwrap()
            .push(json!({"command":command,"argv":argv,"when":when}));
        self
    }
    pub fn new(code: &str, message: impl Into<String>, exit: u8) -> Self {
        Self {
            doc: json!({"status":"error","reason":code,"message":message.into()}),
            exit,
        }
    }
}
impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(str_at(&self.doc, "message"))
    }
}
impl std::error::Error for Fault {}
fn error_code(e: &anyhow::Error) -> &str {
    e.downcast_ref::<Fault>()
        .map(|f| str_at(&f.doc, "reason"))
        .unwrap_or("unknown")
}
fn str_at<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn items<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn id(v: &str) -> &str {
    v.strip_prefix('#').unwrap_or(v)
}
fn is_ref(v: &str) -> bool {
    static ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:[0-9]+|#[^\s/]+|key:\S+|msg_[0-9a-f-]{36}_[1-9]\d*|thr_[0-9a-f-]{36})$",
        )
        .unwrap()
    });
    ID.is_match(v)
}
fn reference(v: &str) -> String {
    if is_ref(v) {
        v.to_string()
    } else {
        format!("#{v}")
    }
}
async fn read_input(a: &Args, path: &str) -> Result<String> {
    if let Some(io) = &a.io {
        return io.text(path).await;
    }
    let mut value = String::new();
    if path == "-" {
        use tokio::io::AsyncReadExt;
        tokio::io::stdin().read_to_string(&mut value).await?;
    } else {
        if tokio::fs::metadata(path)
            .await
            .is_ok_and(|m| m.len() > 100 * 1024 * 1024)
        {
            return Err(Fault::new(
                "payload_too_large",
                format!(
                    "Can't use {path} as the text. A message's text is at most 10,000 characters."
                ),
                1,
            )
            .into());
        }
        value = tokio::fs::read_to_string(path).await.map_err(|_| {
            Fault::new(
                "file_not_found",
                format!("Can't read {path}. There's no such file."),
                2,
            )
        })?;
    }
    if value.ends_with('\n') {
        value.pop();
    }
    Ok(value)
}
fn duration(value: &str, flag: &str) -> Result<Duration> {
    let invalid =
        || anyhow::anyhow!("--{flag} takes a duration like 30s or 10m, and {value} isn't one.");
    let (raw, scale) = if flag == "timeout" && value.ends_with("ms") {
        (&value[..value.len() - 2], 0.001)
    } else {
        match value.as_bytes().last() {
            Some(b's') => (&value[..value.len() - 1], 1.),
            Some(b'm') => (&value[..value.len() - 1], 60.),
            Some(b'h') => (&value[..value.len() - 1], 3600.),
            Some(b'd') => (&value[..value.len() - 1], 86400.),
            _ if flag == "timeout" => (value, 1.),
            _ => return Err(invalid()),
        }
    };
    Duration::try_from_secs_f64(raw.parse::<f64>().map_err(|_| invalid())? * scale)
        .map_err(|_| invalid())
}
fn instant(value: &str, key: &str) -> Result<String> {
    let date = if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        dt.to_utc()
    } else if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        date.and_hms_opt(0, 0, 0).unwrap().and_utc()
    } else if let Ok(dt) = value.parse::<chrono::NaiveDateTime>() {
        dt.and_utc()
    } else if key == "until" {
        Utc::now()
            .checked_add_signed(chrono::Duration::from_std(duration(value, key)?)?)
            .context("Invalid time")?
    } else {
        anyhow::bail!("--{key} takes a time like 2026-10-08T09:00:00Z, and {value} isn't one.")
    };
    Ok(date.to_rfc3339_opts(SecondsFormat::Millis, true))
}
fn seconds(d: Duration) -> Value {
    if d.subsec_nanos() == 0 {
        json!(d.as_secs())
    } else {
        json!(d.as_secs_f64())
    }
}
impl Args {
    fn profile(&self) -> Option<String> {
        self.get("as").map(String::from).or_else(|| match &self.io {
            Some(io) => io.board.profile().map(String::from),
            None => http::setting("BOARD_PROFILE"),
        })
    }
    fn bytes(&self, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(io) = &self.io {
            io.capture.lock().unwrap().stdout.extend_from_slice(bytes);
            Ok(())
        } else {
            std::io::stdout().write_all(bytes)
        }
    }
    fn line(&self, text: impl fmt::Display) {
        let _ = self.bytes(format!("{text}\n").as_bytes());
    }
    fn warn(&self, text: impl fmt::Display) {
        if let Some(io) = &self.io {
            io.capture
                .lock()
                .unwrap()
                .stderr
                .push_str(&format!("warning: {text}\n"))
        } else {
            eprintln!("warning: {text}")
        }
    }
    fn output(&self, v: Value, text: impl AsRef<str>) {
        if self.has("json") {
            self.line(v)
        } else if !text.as_ref().is_empty() {
            self.line(render::terminal(text.as_ref()))
        }
    }
    fn copy_fields(&self, body: &mut Value, fields: &[&str]) {
        for &key in fields {
            if let Some(v) = self.get(key) {
                body[key] = json!(v)
            }
        }
    }
    #[cfg(feature = "standalone")]
    fn port(&self, default: u16) -> Result<u16> {
        self.get("port")
            .map(|s| {
                s.parse::<u16>()
                    .context("--port takes a number from 0 to 65535")
            })
            .unwrap_or(Ok(default))
    }
    #[cfg(feature = "standalone")]
    fn hosts(&self, key: &str) -> Result<Vec<String>> {
        let mut hosts = vec![];
        let allowed = regex::Regex::new(r"(?i)^[a-z0-9.-]+(:\d+)?$")?;
        for host in self.all(key) {
            ensure!(
                allowed.is_match(host),
                "--{key} takes a host, with a port if it isn't the default, like box.tailnet.ts.net: not {host}."
            );
            let bare = host
                .strip_suffix(":443")
                .or_else(|| host.strip_suffix(":80"))
                .unwrap_or(host);
            for name in [host, bare] {
                if !hosts.iter().any(|h| h == name) {
                    hosts.push(name.to_owned())
                }
            }
        }
        Ok(hosts)
    }
    #[cfg(feature = "standalone")]
    async fn serve(&self) -> Result<()> {
        let port = self.port(4100)?;
        let hosts = self.hosts("allow-host")?;
        let tailscale = self.hosts("tailscale")?;
        ensure!(
            tailscale.is_empty() || hosts.is_empty(),
            "--tailscale takes Tailscale's word for who's calling, which another proxy in front could forge: it doesn't go with --allow-host."
        );
        let database_url = self
            .get("database-url")
            .map(String::from)
            .or_else(|| http::setting("BOARD_DATABASE_URL"));
        let dir = if let Some(dir) = self.get("dir") {
            PathBuf::from(dir)
        } else {
            let cwd = std::env::current_dir()?;
            let mut root = cwd.as_path();
            for p in cwd.ancestors() {
                let head = tokio::fs::metadata(p.join(".git/HEAD"))
                    .await
                    .is_ok_and(|m| m.is_file());
                let linked = tokio::fs::read_to_string(p.join(".git"))
                    .await
                    .is_ok_and(|s| s.starts_with("gitdir:"));
                if head || linked {
                    root = p;
                    break;
                }
            }
            if !self.has("memory") && database_url.is_none() {
                let path = root.join(".gitignore");
                let ignore = match tokio::fs::read_to_string(&path).await {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(e) => return Err(e.into()),
                };
                if !ignore
                    .lines()
                    .any(|line| matches!(line, ".board/" | ".board" | "/.board" | "/.board/"))
                {
                    use tokio::io::AsyncWriteExt;
                    let mut addition = String::new();
                    if !ignore.is_empty() && !ignore.ends_with('\n') {
                        addition.push('\n');
                    }
                    addition.push_str(".board/\n");
                    let mut out = tokio::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .await?;
                    out.write_all(addition.as_bytes()).await?;
                }
            }
            root.join(".board")
        };
        board_server::serve(board_server::Options {
            port,
            dir,
            inspect: !self.has("no-inspect"),
            open: !self.has("no-open"),
            hosts,
            tailscale,
            bind: self.get("bind").unwrap_or("127.0.0.1").into(),
            database_url,
            memory: self.has("memory"),
        })
        .await
        .map_err(|e| {
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|i| i.kind() == std::io::ErrorKind::AddrInUse)
            {
                Fault::new("port_in_use", e.to_string(), 1)
                    .next("Pick another port", &["vb", "serve", "--port", "<PORT>"])
                    .into()
            } else {
                e
            }
        })
    }
    async fn run(&self) -> Result<u8> {
        if self.has("version") {
            self.output(
                json!({"version":env!("CARGO_PKG_VERSION")}),
                env!("CARGO_PKG_VERSION"),
            );
            return Ok(0);
        }
        if self.has("help") {
            self.line(self.help());
            return Ok(0);
        }
        if self.cmd == "completions" {
            self.line(self.completions()?);
            return Ok(0);
        }
        #[cfg(feature = "standalone")]
        match self.cmd.as_str() {
            "mcp" => {
                ensure!(self.has("stdio"), "vb mcp requires --stdio");
                ensure!(
                    !self.has("url") && !self.has("avatar") && !self.has("json"),
                    "vb mcp accepts only local stdio options"
                );
                ensure!(
                    !(self.has("profile") && self.has("as")),
                    "choose --profile or --as"
                );
                let profile = self.get("profile").or_else(|| self.get("as"));
                let dir = PathBuf::from(self.get("dir").unwrap_or(".board"));
                return board_mcp::serve(&dir, profile).await.map(|_| 0);
            }
            "serve" => return self.serve().await.map(|_| 0),
            "hook" => return Ok(0),
            "hooks" => return hooks::uninstall(self).await.map(|_| 0),
            _ => {}
        }
        let api = Api::open(self).await?;
        match self.cmd.as_str() {
            #[cfg(feature = "standalone")]
            "inspect" => {
                board_server::inspect_as(
                    api.base,
                    api.token,
                    self.port(0)?,
                    !self.has("no-open"),
                    self.hosts("allow-host")?,
                    api.profile_header,
                )
                .await?
            }
            "download" => api.download(self).await?,
            "projects" => projects::dispatch(self, &api).await?,
            "tasks" => return tasks::dispatch(self, &api).await,
            "inbox" | "wait" | "tail" | "read" | "post" | "reply" | "schedule" | "schedules"
            | "edit" | "delete" | "label" | "react" | "typing" => {
                messages::dispatch(self, &api).await?
            }
            _ => admin::dispatch(self, &api).await?,
        }
        Ok(0)
    }
}
fn render_error(mut f: Fault, json_mode: bool) -> String {
    if json_mode {
        f.doc.as_object_mut().unwrap().remove("details");
        return format!("{}\n", f.doc);
    }
    let mut text = format!("error: {}\n", f);
    for line in items(&f.doc, "details").iter().filter_map(Value::as_str) {
        if !line.is_empty() {
            text.push_str("  ");
            text.push_str(line);
        }
        text.push('\n')
    }
    if let Some(hint) = f.doc["hint"].as_str() {
        text.push_str(&format!("\n  {hint}\n"))
    } else if !items(&f.doc, "next").is_empty() {
        text.push('\n')
    }
    for next in items(&f.doc, "next") {
        text.push_str(&format!(
            "  {}:\n    {}\n",
            str_at(next, "when"),
            str_at(next, "command")
        ));
    }
    render::terminal(&text)
}
#[cfg(feature = "standalone")]
fn report(f: Fault, json: bool) -> u8 {
    let code = f.exit;
    eprint!("{}", render_error(f, json));
    code
}
fn as_fault(e: anyhow::Error) -> Fault {
    let e = match e.downcast::<Fault>() {
        Ok(f) => return f,
        Err(e) => e,
    };
    let reason = if e.is::<reqwest::Error>() {
        "network_error"
    } else if e.is::<std::io::Error>() {
        "io_error"
    } else {
        "invalid_arguments"
    };
    Fault::new(
        reason,
        format!("{e:#}"),
        if matches!(reason, "network_error" | "io_error") {
            1
        } else {
            2
        },
    )
}
/// Run the standalone CLI with process streams, files and environment.
#[cfg(feature = "standalone")]
pub async fn run(argv: impl IntoIterator<Item = String>) -> std::process::ExitCode {
    let words = argv.into_iter().collect::<Vec<_>>();
    let json_mode = words
        .iter()
        .take_while(|s| s.as_str() != "--")
        .any(|s| s == "--json");
    let parsed = Args::parse(words);
    let exit = match parsed {
        Ok(a) => {
            let result = if (a.cmd == "tasks" && a.sub == "run")
                || a.cmd == "serve"
                || a.cmd == "inspect"
            {
                a.run().await
            } else {
                tokio::select! {
                    done = a.run() => done,
                    _ = tokio::signal::ctrl_c() => if a.project_upload.get().is_some() {
                        Err(Fault::new("canceled", "Stopped while linking the upload.", 130).into())
                    } else {
                        Ok(130)
                    }
                }
            };
            result.unwrap_or_else(|e| {
                report(
                    projects::recover_upload(&a, failure::from_error(&a, e)),
                    json_mode,
                )
            })
        }
        Err(e) => report(as_fault(e), json_mode),
    };
    std::process::ExitCode::from(exit)
}
