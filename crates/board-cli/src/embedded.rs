//! In-process CLI calls bound to a board handle. The handle supplies credentials.
//! File access is supplied by the caller and never falls through to the host.
use super::*;
use board_client::Board;
use std::{
    collections::BTreeMap,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::sync::{Mutex as AsyncMutex, watch};

/// File providers return NotFound or AlreadyExists using ordinary I/O errors.
pub type ReadFile = Arc<
    dyn for<'a> Fn(&'a str) -> Pin<Box<dyn Future<Output = io::Result<Vec<u8>>> + Send + 'a>>
        + Send
        + Sync,
>;
/// The last argument is true for an inferred file name (exclusive create).
pub type WriteFile = Arc<
    dyn for<'a> Fn(
            &'a str,
            &'a [u8],
            bool,
        ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>
        + Send
        + Sync,
>;

/// Credentials used to release, renew or settle a task. Treat them as secrets.
/// A shared implementation must keep board URLs, tasks and profiles distinct.
pub trait ClaimStore: Send + Sync {
    fn get<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<Value>> + Send + 'a>>;
    fn put<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
        claim: &'a Value,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
    fn remove<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}
type Key = (String, String, Option<String>);
fn key(board: &str, task: &str, profile: Option<&str>) -> Key {
    (
        board.to_owned(),
        task.to_owned(),
        profile.map(str::to_lowercase),
    )
}
/// Isolated, process-local claims. A new session gets a fresh store.
#[derive(Default)]
pub struct MemoryClaims(Mutex<BTreeMap<Key, Value>>);
impl ClaimStore for MemoryClaims {
    fn get<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Option<Value>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .get(&key(board, task, profile))
                .cloned()
        })
    }
    fn put<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
        claim: &'a Value,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .insert(key(board, task, profile), claim.clone());
            Ok(())
        })
    }
    fn remove<'a>(
        &'a self,
        board: &'a str,
        task: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.0.lock().unwrap().remove(&key(board, task, profile));
        })
    }
}
/// Arguments beyond the command words for one embedded call.
#[derive(Clone, Default)]
pub struct VbOptions {
    pub stdin: Option<String>,
    pub read_file: Option<ReadFile>,
    pub write_file: Option<WriteFile>,
    /// Canonical command names to omit for this call. Aliases resolve first.
    pub refuse: Vec<String>,
    /// Send true to stop the request and release the next queued call.
    pub signal: Option<watch::Receiver<bool>>,
    /// A deadline measured from the start of this call, including queue time.
    pub timeout: Option<Duration>,
    /// Supply a shared store to reuse claims across sessions.
    pub claims: Option<Arc<dyn ClaimStore>>,
    /// Alternative to storing claims. A caller-provided base64url claim secret.
    pub claim_token: Option<String>,
}
/// A command's exit status, raw standard output, and diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VbResult {
    pub code: u8,
    pub stdout: Vec<u8>,
    pub stderr: String,
}
impl VbResult {
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }
    fn error(mut self, f: Fault, json: bool) -> Self {
        self.code = f.exit;
        self.stderr.push_str(&render_error(f, json));
        self
    }
}
/// Calls on this handle run in order. Separate sessions have separate output
/// buffers, queues and stores and may run concurrently.
pub struct Session {
    board: Board,
    claims: Arc<MemoryClaims>,
    queue: AsyncMutex<()>,
}
impl Session {
    pub fn new(board: Board) -> Self {
        Self {
            board,
            claims: Arc::default(),
            queue: AsyncMutex::new(()),
        }
    }
    pub async fn vb(
        &self,
        argv: impl IntoIterator<Item = impl AsRef<str>>,
        options: VbOptions,
    ) -> VbResult {
        vb(self, argv, options).await
    }
}
pub(crate) struct Invocation {
    pub board: Board,
    pub options: VbOptions,
    pub claims: Arc<dyn ClaimStore>,
    pub capture: Mutex<VbResult>,
}
fn unavailable(message: impl Into<String>) -> Fault {
    Fault::new("not_available", message, 2)
}
impl Invocation {
    pub async fn file(&self, path: &str, verb: &str) -> Result<Vec<u8>> {
        let read = self.options.read_file.as_ref().ok_or_else(|| {
            unavailable(
                "--attach and --file can't read files here: pass read_file in vb()'s options.",
            )
        })?;
        read(path).await.map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Fault::new(
                    "file_not_found",
                    format!("Can't {verb} {path}. There's no such file."),
                    2,
                )
                .into()
            } else {
                e.into()
            }
        })
    }
    pub async fn text(&self, path: &str) -> Result<String> {
        let mut value = if path == "-" {
            self.options.stdin.clone().ok_or_else(|| {
                unavailable("- can't read stdin here: pass stdin in vb()'s options.")
            })?
        } else {
            String::from_utf8_lossy(&self.file(path, "read").await?).into_owned()
        };
        if value.ends_with('\n') {
            value.pop();
        }
        Ok(value)
    }
    pub async fn save(&self, path: &str, bytes: &[u8], exclusive: bool) -> Result<()> {
        let write = self.options.write_file.as_ref().ok_or_else(|| {
            unavailable("download can't save files here: pass write_file in vb()'s options.")
        })?;
        write(path, bytes, exclusive).await?;
        Ok(())
    }
}

fn stopped(a: &Args, timed_out: bool) -> Fault {
    let mut f = Fault::new(
        if timed_out { "timeout" } else { "canceled" },
        format!(
            "{} before it could {}.",
            if timed_out { "Timed out" } else { "Stopped" },
            failure::doing(a)
        ),
        if timed_out { 1 } else { 130 },
    );
    if matches!(
        a.cmd.as_str(),
        "post" | "reply" | "edit" | "delete" | "label" | "react" | "schedule" | "sync"
    ) || matches!(
        a.sub.as_str(),
        "create" | "update" | "rename" | "revoke" | "cancel" | "join"
    ) || a.cmd == "tasks" && !a.sub.is_empty()
    {
        f.doc["hint"] = json!("It may have happened anyway: read before you run it again.")
    }
    f
}
async fn canceled(signal: Option<watch::Receiver<bool>>) {
    if let Some(mut rx) = signal
        && rx.wait_for(|stop| *stop).await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await
}
async fn deadline(timeout: Option<Duration>) {
    if let Some(d) = timeout {
        tokio::time::sleep(d).await
    } else {
        std::future::pending::<()>().await
    }
}
/// Run a CLI command in this process. Returns output without printing or
/// terminating the embedding application.
pub async fn vb(
    session: &Session,
    argv: impl IntoIterator<Item = impl AsRef<str>>,
    options: VbOptions,
) -> VbResult {
    let words = argv
        .into_iter()
        .map(|v| v.as_ref().to_owned())
        .collect::<Vec<_>>();
    let json = words
        .iter()
        .take_while(|s| s.as_str() != "--")
        .any(|s| s == "--json");
    let reject = |f| VbResult::default().error(f, json);
    let command = args::command_word(&words);
    if let Some(word) = command {
        if options.refuse.iter().any(|v| v == word) {
            return reject(unavailable(format!("{word} isn't available here.")));
        }
        if matches!(
            word,
            "whoami" | "mcp" | "serve" | "inspect" | "hook" | "hooks"
        ) && !words
            .iter()
            .any(|s| matches!(s.as_str(), "--help" | "-h" | "help"))
        {
            return reject(unavailable(format!(
                "{word} isn't available in-process: it's about the machine vb runs on."
            )));
        }
    }
    let mut a = match Args::parse(words) {
        Err(e) => return reject(as_fault(e)),
        Ok(a) => a,
    };
    let live = matches!(a.cmd.as_str(), "tail" | "wait");
    if !a.has("help") && !a.has("version") {
        if a.has("url") {
            return reject(Fault::new(
                "invalid_arguments",
                "--url doesn't apply in-process: the board handle you pass says which board and who.",
                2,
            ));
        }
        if matches!(
            a.cmd.as_str(),
            "whoami" | "mcp" | "serve" | "inspect" | "hook" | "hooks"
        ) || options.refuse.contains(&a.cmd)
        {
            return reject(unavailable(format!(
                "{} isn't available in-process.",
                a.cmd
            )));
        }
        if a.cmd == "tasks" && a.sub == "run" {
            return reject(unavailable(
                "tasks run isn't available in-process: it runs a command on this machine.",
            ));
        }
        if (live || a.has("wait")) && options.timeout.is_none() && options.signal.is_none() {
            return reject(unavailable(format!(
                "{} holds every later call, as vb() runs one at a time: pass a signal.",
                if live { a.cmd.as_str() } else { "--wait" }
            )));
        }
    }
    let signal = options.signal.clone();
    let timeout = options.timeout;
    let claims = options
        .claims
        .clone()
        .unwrap_or_else(|| session.claims.clone());
    a.io = Some(Invocation {
        board: session.board.clone(),
        options,
        claims,
        capture: Mutex::default(),
    });
    let result = tokio::select! {
        biased;
        _=canceled(signal)=>if live{Ok(0)}else{Err(stopped(&a,false))},
        _=deadline(timeout)=>if live{Ok(0)}else{Err(stopped(&a,true))},
        done=async{let _permit=session.queue.lock().await;a.run().await}=>done.map_err(|e|failure::from_error(&a,e)),
    };
    let mut output = a.io.unwrap().capture.into_inner().unwrap();
    match result {
        Ok(code) => {
            output.code = code;
            output
        }
        Err(f) => output.error(f, json),
    }
}
