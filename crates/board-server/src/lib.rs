//! Standalone Board protocol server and in-process Rust handle.
use anyhow::Context;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State as App},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::any,
};
use board_core::{Error, Request, Result, State, VERSION};
use board_store::Store;
pub use embedded::{BoardTransaction, Commands, EmbeddedBoard};
use futures_util::stream;
pub use identity::{Identity, LocalToken, local_handle, profile_name};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Notify, oneshot},
    task::JoinHandle,
};
mod embedded;
mod files;
mod identity;
mod watch;

#[derive(Debug, Clone)]
pub struct Options {
    pub port: u16,
    pub dir: PathBuf,
    pub inspect: bool,
    pub open: bool,
    pub hosts: Vec<String>,
    pub tailscale: Vec<String>,
    pub bind: String,
    /// PostgreSQL connection string. Requires the `postgres` feature. The SQLx
    /// PostgreSQL driver is built without TLS; use a local connection or an
    /// existing encrypted channel.
    pub database_url: Option<String>,
    pub memory: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            port: 4100,
            dir: ".board".into(),
            inspect: cfg!(feature = "inspector"),
            open: true,
            hosts: vec![],
            tailscale: vec![],
            bind: "127.0.0.1".into(),
            database_url: None,
            memory: false,
        }
    }
}

#[derive(Clone)]
pub struct Board {
    store: Store,
    changed: Arc<Notify>,
    url: String,
    expires: String,
}

/// Owns a background loop on the caller's Tokio runtime.
///
/// Dropping the handle asks the worker to stop. Call [`Worker::shutdown`]
/// to wait until any current database operation or delivery has finished.
#[must_use = "keep the worker alive while the board is serving requests"]
pub struct Worker {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Worker {
    fn stop(&mut self) {
        if let Some(signal) = self.stop.take() {
            let _ = signal.send(());
        }
    }

    /// Stop scheduling work, then wait for the active iteration to finish.
    pub async fn shutdown(mut self) -> Result<()> {
        self.stop();
        (&mut self.task).await.map_err(internal)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn internal(e: impl std::fmt::Display) -> Error {
    Error::new(500, "internal_error", e.to_string())
}
async fn finish_serve(
    result: std::io::Result<()>,
    worker: Worker,
    saved: LocalToken,
) -> anyhow::Result<()> {
    let shutdown = worker.shutdown().await;
    let cleanup = saved.remove().await;
    shutdown?;
    cleanup?;
    Ok(result?)
}
fn bad(msg: &str) -> Error {
    Error::new(400, "bad_request", msg)
}
impl Board {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            changed: Arc::new(Notify::new()),
            url: "http://in-process.board".into(),
            expires: String::new(),
        }
    }
    pub fn memory() -> Self {
        Self::new(Store::memory())
    }
    /// Open a local database asynchronously.
    pub async fn sqlite(dir: impl AsRef<Path> + Send) -> Result<Self> {
        Ok(Self::new(Store::sqlite(dir).await?))
    }

    /// Open or create a local SQLite board asynchronously.
    ///
    /// Uses SQLx 0.9 with WAL, `synchronous=NORMAL`, a 5 second busy timeout,
    /// `BEGIN IMMEDIATE` writes and one connection per store. Existing data
    /// directories open directly without migration files.
    pub async fn open_sqlite(dir: impl AsRef<Path> + Send) -> Result<Self> {
        Self::sqlite(dir).await
    }

    /// Connect to PostgreSQL asynchronously. Use [`Self::request`] for subsequent calls.
    ///
    /// Uses JSONB/BYTEA tables compatible with earlier storage, creates
    /// missing tables under a transaction-level advisory lock, and does not
    /// create migration metadata or enable SQLx TLS.
    #[cfg(feature = "postgres")]
    pub async fn open_postgres(url: impl Into<String>) -> Result<Self> {
        let url = url.into();
        Store::postgres(&url).await.map(Self::new)
    }

    fn route(&self, s: &mut State, r: &Request) -> Result<Value> {
        let path = r.path.as_str();
        if path == "/" && r.method == "GET" {
            return Ok(
                json!({"version":VERSION,"url":self.url,"audience":self.url,"team_id":null,"project_id":null,"sync":board_sync::entries(s)}),
            );
        }
        if path == "/me" && r.method == "GET" {
            return Ok(identity::me(s, r, &self.expires));
        }
        if r.method == "POST"
            && !path.ends_with("/typing")
            && (path == "/messages"
                || path.starts_with("/messages/")
                || path == "/tasks"
                || path == "/tasks/batch"
                || path == "/channels"
                || path == "/schedules")
        {
            s.seen(r);
        }
        match path.split('/').nth(1).unwrap_or("") {
            "tasks" => board_tasks::handle(s, r),
            "grants" | "me" | "schemas" => board_access::handle(s, r),
            "watchers" => watch::handle(s, r),
            "sync" | "webhooks" | "sources" | "inbox" | "links" => board_sync::handle(s, r),
            "messages" if path.ends_with("/sync") => board_sync::handle(s, r),
            "attachments" => files::metadata(s, r).map(|meta| json!(meta)),
            _ => board_messages::handle(s, r),
        }
    }
    // All commands, including binary reads, see the same deadlines and trigger
    // the same observers. Keep the result typed until the protocol boundary.
    fn apply_command<T>(
        s: &mut State,
        r: &Request,
        apply: impl FnOnce(&mut State) -> Result<T>,
    ) -> Result<(T, bool)> {
        let start = s.seq;
        board_tasks::tick(s);
        board_messages::tick(s);
        let result = apply(s)?;
        if s.seq > start {
            board_sync::observe(s, r, start)?;
            watch::observe(s, start);
        }
        let changed = s.seq != start || r.method == "POST" && r.path != "/tasks/claim";
        Ok((result, changed))
    }
    async fn transaction<T: Send>(
        &self,
        r: &Request,
        apply: impl FnOnce(&mut State) -> Result<T> + Send,
    ) -> Result<T> {
        let committed = self
            .store
            .apply_commands(|s| Self::apply_command(s, r, apply))
            .await?;
        Ok(self.publish(committed))
    }
    fn publish<T>(&self, (result, changed): (T, bool)) -> T {
        if changed {
            self.changed.notify_waiters()
        }
        result
    }
    /// Execute one command asynchronously.
    /// Use [`Self::request`] for long polls and HTTP handlers. Provider and
    /// attachment network I/O happens outside store transactions.
    pub async fn execute(&self, r: &Request) -> Result<Value> {
        // Read the installation and thread references first. Binary transfers
        // and provider API calls must not hold a database transaction open.
        let webhook = if r.method == "POST"
            && let Some(key) = r.path.strip_prefix("/webhooks/")
        {
            let mut incoming = self
                .store
                .apply_commands(|s| board_sync::Webhook::read(s, r, key))
                .await?;
            incoming.prepare().await?;
            for (id, bytes) in incoming.files() {
                self.store.put(id, bytes).await?;
            }
            Some(incoming)
        } else {
            None
        };
        let (result, typing, provider_read) = self
            .transaction(r, move |s| {
                let provider_read = board_sync::prepare_read(s, r)?;
                let mut out = match webhook {
                    Some(incoming) => incoming.apply(s)?,
                    None if provider_read.is_some() => Value::Null,
                    None => self.route(s, r)?,
                };
                let typing = (r.method == "POST"
                    && r.path.starts_with("/messages/")
                    && r.path.ends_with("/typing"))
                .then(|| board_sync::Typing::new(s, r));
                board_messages::project(s, r, &mut out);
                Ok((out, typing, provider_read))
            })
            .await?;
        if let Some(read) = provider_read {
            return match read.resolve(r).await? {
                board_sync::Resolution::Value(value) => Ok(value),
                board_sync::Resolution::FollowUp(follow) => {
                    self.transaction(&follow, |s| board_sync::apply_follow_up(s, &follow))
                        .await
                }
            };
        }
        match typing {
            Some(typing) => Ok(typing.send().await),
            None => Ok(result),
        }
    }
    // An idle SQLite poll should not lock out writers or clone the board.
    // Always run normal ticks when a lease expires, a schedule/typing timer
    // exists, or a provider still has outbound deliveries.
    fn idle(s: &State) -> bool {
        let now = board_core::millis();
        s.extra.tasks.leases.values().all(|lease| lease.until > now)
            && s.extra.messages["schedules"].is_null()
            && s.extra.messages["typing"]
                .as_array()
                .is_none_or(Vec::is_empty)
            && s.extra.sync["outbox"].as_array().is_none_or(Vec::is_empty)
    }

    async fn call(&self, r: &Request, repoll: bool) -> Result<Value> {
        // First call always validates filters and permissions. Reuse an
        // empty page only if both the cached cursor and SQL revision match.
        if repoll
            && r.path == "/events"
            && let Some(after) = r.q("after")
            && self
                .store
                .cache_matches(|s| s.seq.to_string() == after && Self::idle(s))
                .await?
        {
            return Ok(json!({"cursor":after,"events":[]}));
        }
        self.execute(r).await
    }
    pub async fn request(&self, mut r: Request) -> Result<Value> {
        let wait = if r.path == "/tasks/claim" {
            r.body["wait"].as_f64()
        } else {
            r.q("wait").and_then(|q| q.parse::<f64>().ok())
        }
        .unwrap_or(0.);
        if !(0.0..=300.).contains(&wait) {
            return Err(bad("wait must be between 0 and 300 seconds"));
        }
        let deadline = Instant::now() + Duration::from_secs_f64(wait);
        let mut repoll = false;
        loop {
            let notify = self.changed.notified();
            tokio::pin!(notify);
            notify.as_mut().enable();
            let out = self.call(&r, repoll).await?;
            repoll = true;
            let empty = match r.path.as_str() {
                "/events" | "/me/inbox/events" => {
                    out["events"].as_array().is_some_and(|a| a.is_empty())
                }
                "/tasks/claim" => out["task"].is_null(),
                "/watchers/matches" => out["matches"].as_array().is_some_and(|a| a.is_empty()),
                "/typing" => r.q("after").is_some_and(|a| out["cursor"] == a),
                _ => false,
            };
            if !empty || Instant::now() >= deadline {
                return Ok(out);
            }
            if out["cursor"].is_string() {
                r.query["after"] = out["cursor"].clone()
            }
            let pause = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250));
            let _ = tokio::time::timeout(pause, notify).await;
        }
    }
    pub async fn post(&self, channel: &str, text: &str) -> Result<Value> {
        let r = Request::new("POST", "/messages")
            .as_user("board:client", None)
            .with_body(json!({"channel":channel,"text":text}));
        Ok(self.request(r).await?["message"].take())
    }
    pub async fn reply(&self, id: &str, text: &str) -> Result<Value> {
        let r = Request::new("POST", "/messages")
            .as_user("board:client", None)
            .with_body(json!({"re":id,"text":text}));
        Ok(self.request(r).await?["message"].take())
    }
    pub async fn thread(&self, id: &str) -> Result<Value> {
        self.request(Request::new("GET", &format!("/messages/{id}")).as_user("board:client", None))
            .await
    }

    /// Start scheduled posts, task deadlines and sync delivery on this Tokio
    /// runtime. Keep one worker for a board and share the board's clones.
    pub fn start_background(&self) -> Worker {
        let board = self.clone();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move { board.background(stopped).await });
        Worker {
            stop: Some(stop),
            task,
        }
    }

    /// Run the background loop until this future is dropped. Use
    /// [`Self::start_background`] for an owned handle with explicit shutdown.
    pub async fn run_background(&self) {
        self.background(std::future::pending::<()>()).await;
    }

    async fn background_step(&self) -> Result<()> {
        if self.store.cache_matches(Self::idle).await? {
            return Ok(());
        }
        let committed = self
            .store
            .apply_commands(|s| {
                let ((), ticked) = Self::apply_command(s, &Request::default(), |_| Ok(()))?;
                Ok((board_sync::lease(s), ticked))
            })
            .await?;
        if let Some(job) = self.publish(committed) {
            let outcome = match self.job_files(&job).await {
                Ok(files) => board_sync::deliver_with_files(&job, &files).await,
                Err(err) => Err(err),
            };
            self.store
                .apply_commands(|s| board_sync::settle(s, &job, outcome))
                .await?;
            self.changed.notify_waiters();
        }
        Ok(())
    }

    async fn job_files(&self, job: &Value) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut files = BTreeMap::new();
        if job["event"] != "files" {
            return Ok(files);
        }
        for row in job["message"]["attachments"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(id) = row["id"].as_str() {
                files.insert(id.to_owned(), self.store.get(id).await?);
            }
        }
        Ok(files)
    }

    async fn background(&self, stopped: impl Future) {
        tokio::pin!(stopped);
        let mut timer = tokio::time::interval(Duration::from_millis(500));
        loop {
            // A delivery already underway must still settle its lease.
            // Check the signal before starting the next iteration.
            tokio::select! {
                biased;
                _ = &mut stopped => return,
                _ = timer.tick() => {}
            }
            if let Err(e) = self.background_step().await {
                eprintln!("board: {e}");
            }
            timer.reset();
        }
    }
}
#[derive(Clone)]
struct Service {
    board: Board,
    identity: Arc<Identity>,
    hosts: Vec<String>,
    tailnet: Vec<String>,
}

async fn api(
    App(app): App<Service>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match respond(app, method, uri, headers, body).await {
        Ok(answer) => answer,
        Err(e) => (
            StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(e.json()),
        )
            .into_response(),
    }
}
async fn respond(
    app: Service,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw: Bytes,
) -> Result<Response> {
    let raw_path = uri
        .path()
        .strip_prefix("/api/board")
        .unwrap_or_else(|| uri.path())
        .trim_end_matches('/');
    let path =
        percent_encoding::percent_decode_str(if raw_path.is_empty() { "/" } else { raw_path })
            .decode_utf8()
            .map_err(|_| bad("invalid path"))?;
    if method == Method::GET {
        if path == "/openapi.json" {
            return Ok((
                [(header::CONTENT_TYPE, "application/json")],
                include_str!("../assets/openapi.json"),
            )
                .into_response());
        }
        if let Some(name) = path.strip_prefix("/avatars/") {
            return files::avatar(name);
        }
    }
    let mut r = Request::new(
        method.as_str(),
        &format!("{}?{}", path, uri.query().unwrap_or("")),
    );
    for (k, v) in &headers {
        if let Ok(v) = v.to_str() {
            r.headers[k.as_str()] = json!(v)
        }
    }
    let host = r.headers["host"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let scheme = if r.headers["x-forwarded-proto"]
        .as_str()
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
    {
        "https"
    } else {
        "http"
    };
    let normalized = |name: &str| {
        url::Url::parse(&format!("{scheme}://{name}"))
            .ok()
            .map(|u| u.origin().ascii_serialization())
    };
    let origin = normalized(&host);
    let tailnet = origin.is_some() && app.tailnet.iter().any(|h| normalized(h) == origin);
    let served = tailnet || app.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host));
    let audience = if served {
        format!(
            "{}/api/board",
            origin.unwrap_or_else(|| format!("{scheme}://{host}"))
        )
    } else {
        app.board.url.clone()
    };
    if path == "/" && method == Method::GET {
        let mut d = app.board.call(&r, false).await?;
        d["url"] = json!(audience);
        d["audience"] = json!(audience);
        return Ok(Json(d).into_response());
    }
    if !path.starts_with("/webhooks/") {
        r.logins = !app.tailnet.is_empty();
        r = app.identity.authenticate(r, tailnet, &audience)?;
    }
    if path == "/attachments" && method == Method::POST {
        return files::upload(app.board, r, raw).await;
    }
    if method == Method::GET && path.starts_with("/attachments/") {
        return files::download(app.board, r).await;
    }
    if !raw.is_empty() {
        if path.starts_with("/webhooks/") {
            r.raw = raw.to_vec();
            r.body = serde_json::from_slice(&raw).unwrap_or(Value::Null)
        } else {
            r.body = serde_json::from_slice(&raw).map_err(|_| bad("expected a JSON body"))?
        }
    }
    if (path == "/events" || path == "/me/inbox/events") && method == Method::GET {
        if r.q("after").is_none()
            && let Some(last) = r.headers["last-event-id"].as_str()
        {
            r.query["after"] = json!(last)
        }
        if r.headers["accept"]
            .as_str()
            .is_some_and(|s| s.contains("text/event-stream"))
        {
            return sse(app.board, r).await;
        }
    }
    let data = app.board.request(r).await?;
    let created = method == Method::POST
        && (matches!(
            path.as_ref(),
            "/messages" | "/tasks" | "/tasks/batch" | "/schedules"
        ) || (path == "/channels" && data["created"] == true));
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(data),
    )
        .into_response())
}
fn sse_page(
    queue: &mut VecDeque<SseEvent>,
    request: &mut Request,
    kind: &str,
    page: &Value,
) -> bool {
    let mut last = request.q("after").unwrap_or_default().to_owned();
    let rows = page["events"].as_array();
    for event in rows.into_iter().flatten() {
        last = event["cursor"].as_str().unwrap_or_default().into();
        queue.push_back(
            SseEvent::default()
                .id(last.clone())
                .event(kind)
                .data(event.to_string()),
        );
    }
    if let Some(cursor) = page["cursor"].as_str() {
        if cursor != last {
            queue.push_back(SseEvent::default().id(cursor));
        }
        if let Some(object) = request.query.as_object_mut() {
            object.insert("after".into(), json!(cursor));
        }
    }
    rows.is_some_and(|rows| !rows.is_empty())
}

struct SseFeed {
    board: Board,
    request: Request,
    kind: &'static str,
    queue: VecDeque<SseEvent>,
}

async fn sse(board: Board, mut r: Request) -> Result<Response> {
    let kind = if r.path == "/events" {
        "board"
    } else {
        "inbox"
    };
    if let Some(obj) = r.query.as_object_mut() {
        obj.remove("wait");
    }
    let first = board.request(r.clone()).await?;
    let mut queue = VecDeque::new();
    queue.push_back(SseEvent::default().comment("connected"));
    sse_page(&mut queue, &mut r, kind, &first);
    let events = stream::unfold(
        SseFeed {
            board,
            request: r,
            kind,
            queue,
        },
        |mut feed| async move {
            loop {
                if let Some(event) = feed.queue.pop_front() {
                    return Some((Ok::<_, std::convert::Infallible>(event), feed));
                }
                if let Some(object) = feed.request.query.as_object_mut() {
                    object.remove("last");
                    object.insert("wait".into(), json!("15"));
                }
                match feed.board.request(feed.request.clone()).await {
                    Ok(next) => {
                        if !sse_page(&mut feed.queue, &mut feed.request, feed.kind, &next) {
                            feed.queue.push_back(SseEvent::default().comment("ping"));
                        }
                    }
                    Err(_) => return None,
                }
            }
        },
    );
    Ok(Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response())
}

async fn stop() {
    #[cfg(unix)]
    {
        let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
    }
    #[cfg(windows)]
    {
        if let Ok(mut interrupt) = tokio::signal::windows::ctrl_break() {
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=interrupt.recv()=>{}}
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = tokio::signal::ctrl_c().await;
}
#[cfg(feature = "inspector")]
fn launch(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(url).spawn();
}
pub async fn serve(options: Options) -> anyhow::Result<()> {
    let listener = TcpListener::bind((options.bind.as_str(), options.port))
        .await
        .with_context(|| {
            format!(
                "Port {} is taken. Is a board already running there?",
                options.port
            )
        })?;
    let addr = listener.local_addr()?;
    if !options.tailscale.is_empty() && !addr.ip().is_loopback() {
        anyhow::bail!(
            "--tailscale trusts Tailscale's local headers, so it only works on a loopback listener; bind 127.0.0.1 or ::1 instead of {}",
            options.bind
        );
    }
    let port = addr.port();
    let host = if addr.ip().is_unspecified() {
        format!("127.0.0.1:{port}")
    } else {
        addr.to_string()
    };
    let origin = format!("http://{host}");
    let url = format!("{origin}/api/board");
    let mut board = match (options.memory, options.database_url) {
        (true, _) => Board::memory(),
        (false, None) => Board::open_sqlite(&options.dir).await?,
        #[cfg(feature = "postgres")]
        (false, Some(pg)) => Board::open_postgres(pg).await?,
        #[cfg(not(feature = "postgres"))]
        (false, Some(_)) => {
            anyhow::bail!("--database-url requires the board-server postgres feature")
        }
    };
    let identity = Arc::new(Identity::issue(&url, &identity::local_handle()));
    let saved = identity.save().await?;
    board.url = url.clone();
    board.expires = identity.expires.clone();
    let router = mount(
        &board,
        identity.clone(),
        options.hosts.clone(),
        options.tailscale.clone(),
    );
    #[cfg(feature = "inspector")]
    let router = if options.inspect {
        let frontend = board_inspector::router_with_tailnet(
            url.clone(),
            Some(identity.token.clone()),
            options.hosts.clone(),
            options.tailscale.clone(),
        );
        router.fallback_service(frontend.layer(axum::Extension(board_inspector::Port(port))))
    } else {
        router
    };
    let worker = board.start_background();
    println!(
        "serving a local board at {url} as local:user:{}, its log in {}  (Ctrl-C to stop)",
        identity.handle,
        options.dir.display()
    );
    println!("reach it with --url {url}, or BOARD_URL={url}");
    for host in &options.tailscale {
        println!(
            "on your tailnet, behind tailscale serve --bg {port}: BOARD_URL=https://{host}/api/board"
        );
    }
    #[cfg(feature = "inspector")]
    if options.inspect {
        println!("inspector at {origin}");
        if options.open {
            launch(&origin)
        }
    }
    let result = tokio::select! {
        result = axum::serve(listener, router).into_future() => result,
        _ = stop() => Ok(()),
    };
    finish_serve(result, worker, saved).await
}
#[cfg(feature = "inspector")]
pub async fn inspect(
    url: String,
    token: Option<String>,
    port: u16,
    open: bool,
    hosts: Vec<String>,
) -> anyhow::Result<()> {
    inspect_as(url, token, port, open, hosts, None).await
}
#[cfg(feature = "inspector")]
pub async fn inspect_as(
    url: String,
    token: Option<String>,
    port: u16,
    open: bool,
    hosts: Vec<String>,
    profile: Option<String>,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let client = board_client::Board::new(&url, token.clone())?;
    let client = profile
        .as_deref()
        .map(|name| client.as_profile(name))
        .unwrap_or(client);
    let me = client.whoami().await?;
    let mut who = me["name"]
        .as_str()
        .or(me["handle"].as_str())
        .or(me["actor"].as_str())
        .unwrap_or_default()
        .to_owned();
    if let Some(name) = me["via"]["name"].as_str() {
        who.push_str(" via ");
        who.push_str(name);
    }
    let router = board_inspector::router(url.clone(), token, hosts).layer(axum::Extension(
        board_inspector::Port(listener.local_addr()?.port()),
    ));
    let router = if let Some(profile) = profile {
        router.layer(axum::Extension(board_inspector::StartProfile(profile)))
    } else {
        router
    };
    println!("inspecting {url} as {who} at {origin}  (Ctrl-C to stop)");
    if open {
        launch(&origin)
    }
    tokio::select! {result=axum::serve(listener,router).into_future()=>result?,_=stop()=>{}}
    Ok(())
}

/// Mount a board in an existing Axum application. The returned credential belongs
/// to this instance and URL. The owner controls the background worker's lifetime.
pub fn local_router(mut board: Board, url: &str, handle: &str) -> (Router, String) {
    let identity = Arc::new(Identity::issue(url, handle));
    board.url = url.to_string();
    board.expires = identity.expires.clone();
    (
        mount(&board, identity.clone(), vec![], vec![]),
        identity.token.clone(),
    )
}
fn mount(
    board: &Board,
    identity: Arc<Identity>,
    hosts: Vec<String>,
    tailnet: Vec<String>,
) -> Router {
    let app = Service {
        board: board.clone(),
        identity: identity.clone(),
        hosts,
        tailnet,
    };
    Router::new()
        .route("/webhooks/{key}", any(api))
        .route("/api/board", any(api))
        .route("/api/board/{*path}", any(api))
        .route("/api/board/", any(api))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(app)
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[tokio::test]
    async fn idle_poll_respects_local_and_external_changes_and_scheduled_writes()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let a = Board::open_sqlite(dir.path()).await?;
        let b = Board::open_sqlite(dir.path()).await?;
        let poll = Request::new("GET", "/events?after=0");
        assert_eq!(a.call(&poll, false).await?["cursor"], "0");
        assert!(a.store.cache_matches(Board::idle).await?);
        assert_eq!(a.call(&poll, true).await?["events"], json!([]));
        a.post("dev", "local").await?;
        let first = a.call(&poll, true).await?;
        assert!(!first["events"].as_array().unwrap().is_empty());
        let next = Request::new(
            "GET",
            &format!("/events?after={}", first["cursor"].as_str().unwrap()),
        );
        b.post("dev", "external").await?;
        assert!(!a.store.cache_matches(Board::idle).await?);
        let second = a.call(&next, true).await?;
        assert_eq!(second["events"][0]["message"]["text"], "external");
        a.request(Request::new("POST", "/schedules").with_body(json!({
            "channel":"dev", "text":"due", "in":"0s"
        })))
        .await?;
        assert!(!a.store.cache_matches(Board::idle).await?);
        a.background_step().await?;
        let third = a.call(&next, true).await?;
        assert!(
            third["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["message"]["text"] == "due")
        );
        Ok(())
    }

    #[tokio::test]
    async fn canceled_host_releases_its_background_worker() {
        let board = Board::memory();
        let released = Arc::downgrade(&board.changed);
        let (ready, started) = oneshot::channel();
        let host = tokio::spawn(async move {
            let _worker = board.start_background();
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        started.await.unwrap();
        host.abort();
        assert!(host.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), async {
            while released.upgrade().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the dropped handle should stop the worker and release the board");
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, mpsc};
    use tokio::time::timeout;

    #[derive(Clone, Default)]
    struct Halt {
        arrived: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Halt {
        fn new() -> Self {
            Self::default()
        }
        async fn hold(&self) {
            self.arrived.notify_one();
            self.release.notified().await;
        }
        async fn wait(&self) {
            timeout(Duration::from_secs(5), self.arrived.notified())
                .await
                .expect("provider gate was never reached");
        }
        fn open(&self) {
            self.release.notify_one();
        }
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0, "client closed before sending a request");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let length = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while buf.len() < header_end + length {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        head
    }

    async fn mock_provider(
        responses: Vec<&'static str>,
        first_halt: Option<Halt>,
    ) -> anyhow::Result<(String, mpsc::UnboundedReceiver<String>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            for (index, body) in responses.into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.unwrap();
                let head = read_request(&mut socket).await;
                let line = head.lines().next().unwrap_or_default().to_string();
                tx.send(line).unwrap();
                if index == 0
                    && let Some(halt) = &first_halt
                {
                    halt.hold().await;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        Ok((url, rx))
    }

    async fn sqlite_with_provider(api: &str) -> anyhow::Result<(tempfile::TempDir, Board)> {
        let dir = tempfile::tempdir()?;
        let board = Board::open_sqlite(dir.path()).await?;
        board
            .store
            .apply_commands(|s| {
                s.extra.providers = json!({
                    "work":{"platform":"slack","token":"testing","api":api,"channels":{"C1":"dev"}}
                });
                Ok(())
            })
            .await?;
        Ok((dir, board))
    }

    #[tokio::test]
    async fn provider_request_hangs_without_holding_board_or_database_locks() -> anyhow::Result<()>
    {
        let halt = Halt::new();
        let (api, mut requests) = mock_provider(
            vec![r#"{"ok":true,"channels":[{"name":"team","id":"C1"}]}"#],
            Some(halt.clone()),
        )
        .await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        board
            .request(Request::new("POST", "/inbox/work").with_body(json!({"events":[
                {"id":"n1","event":{"kind":"message","channel":"work:C1","thread":"work:C1:1","subthread":null,"message":"1","text":"hi","author":{}}}
            ]})))
            .await?;
        let reader = board.clone();
        let pending = tokio::spawn(async move {
            reader
                .request(Request::new("GET", "/inbox/work?channel=%23team"))
                .await
        });
        timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        halt.wait().await;
        let posted = timeout(
            Duration::from_millis(500),
            board.post("dev", "while provider hangs"),
        )
        .await??;
        assert_eq!(posted["text"], "while provider hangs");
        let messages = timeout(
            Duration::from_millis(500),
            board.store.transaction(|state| Ok(state.messages.len())),
        )
        .await
        .map_err(|_| anyhow::anyhow!("store transaction blocked during provider request"))??;
        assert!(messages >= 1);
        halt.open();
        let history = timeout(Duration::from_secs(5), pending).await???;
        assert_eq!(history["events"][0]["channel"], "work:C1");
        Ok(())
    }

    #[tokio::test]
    async fn canceled_provider_request_commits_nothing_and_leaves_board_usable()
    -> anyhow::Result<()> {
        let halt = Halt::new();
        let (api, mut requests) = mock_provider(
            vec![r#"{"ok":true,"channels":[{"name":"team","id":"C1"}]}"#],
            Some(halt.clone()),
        )
        .await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        let reader = board.clone();
        let task = tokio::spawn(async move {
            reader
                .request(Request::new("GET", "/inbox/work?channel=%23team"))
                .await
        });
        timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        halt.wait().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        halt.open();
        tokio::time::sleep(Duration::from_millis(50)).await;
        board
            .store
            .transaction(|s| {
                assert!(s.extra.sync.is_null());
                Ok(())
            })
            .await?;
        let posted = board.post("dev", "after cancel").await?;
        assert_eq!(posted["text"], "after cancel");
        Ok(())
    }

    #[tokio::test]
    async fn http_disconnect_during_suspended_provider_leaves_no_partial_state()
    -> anyhow::Result<()> {
        let halt = Halt::new();
        let (api, mut requests) = mock_provider(
            vec![r#"{"ok":true,"channels":[{"name":"team","id":"C1"}]}"#],
            Some(halt.clone()),
        )
        .await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}/api/board");
        let (app, token) = crate::local_router(board.clone(), &url, "editor");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut socket = tokio::net::TcpStream::connect(addr).await?;
        let request = format!(
            "GET /api/board/inbox/work?channel=%23team HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(request.as_bytes()).await?;
        timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        halt.wait().await;
        drop(socket);
        halt.open();
        tokio::time::sleep(Duration::from_millis(100)).await;
        board
            .store
            .transaction(|s| {
                assert!(s.extra.sync.is_null());
                Ok(())
            })
            .await?;
        let posted = board.post("dev", "after disconnect").await?;
        assert_eq!(posted["text"], "after disconnect");
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn background_delivery_releases_locks_before_provider_io() -> anyhow::Result<()> {
        let halt = Halt::new();
        let (api, mut requests) =
            mock_provider(vec![r#"{"ok":true,"ts":"123.456"}"#], Some(halt.clone())).await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        let first = board.post("dev", "outbound").await?;
        let first_id = first["id"].as_str().unwrap().to_owned();
        let another = board.clone();
        let delivering = tokio::spawn(async move { another.background_step().await });
        let line = timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        assert!(
            line.contains("/chat.postMessage"),
            "unexpected request: {line}"
        );
        halt.wait().await;
        let posted = timeout(
            Duration::from_millis(500),
            board.post("dev", "during delivery"),
        )
        .await??;
        assert_eq!(posted["text"], "during delivery");
        let other = timeout(
            Duration::from_millis(500),
            board.request(
                Request::new("POST", "/messages")
                    .with_body(json!({"channel":"docs","text":"other writer"})),
            ),
        )
        .await??;
        assert_eq!(other["message"]["text"], "other writer");
        halt.open();
        timeout(Duration::from_secs(5), delivering).await???;
        board
            .store
            .transaction(|s| {
                let queue = s.extra.sync["outbox"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                assert!(queue.iter().all(|row| row["lease"].is_null()));
                assert!(!queue.iter().any(|row| row["id"] == first_id.as_str()));
                Ok(())
            })
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn worker_shutdown_waits_for_in_flight_delivery() -> anyhow::Result<()> {
        let halt = Halt::new();
        let (api, mut requests) =
            mock_provider(vec![r#"{"ok":true,"ts":"9.9"}"#], Some(halt.clone())).await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        let first = board.post("dev", "outbound worker").await?;
        let first_id = first["id"].as_str().unwrap().to_owned();
        let worker = board.start_background();
        timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        halt.wait().await;
        let mut shutdown = tokio::spawn(async move { worker.shutdown().await });
        assert!(
            timeout(Duration::from_millis(200), &mut shutdown)
                .await
                .is_err()
        );
        halt.open();
        timeout(Duration::from_secs(5), shutdown).await???;
        board
            .store
            .transaction(|s| {
                let queue = s.extra.sync["outbox"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                assert!(!queue.iter().any(|row| row["id"] == first_id.as_str()));
                assert!(queue.iter().all(|row| row["lease"].is_null()));
                Ok(())
            })
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn background_failure_releases_lease_and_retries_after_backoff() -> anyhow::Result<()> {
        let (api, mut requests) = mock_provider(
            vec![
                r#"{"ok":false,"error":"injected"}"#,
                r#"{"ok":true,"ts":"7.7"}"#,
            ],
            None,
        )
        .await?;
        let (_dir, board) = sqlite_with_provider(&api).await?;
        let first = board.post("dev", "retry me").await?;
        let first_id = first["id"].as_str().unwrap().to_owned();
        board.background_step().await?;
        let line = timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        assert!(
            line.contains("/chat.postMessage"),
            "unexpected request: {line}"
        );
        board
            .store
            .transaction(|s| {
                let row = &s.extra.sync["outbox"][0];
                assert_eq!(row["id"], first_id.as_str());
                assert_eq!(row["attempt"], 1);
                assert!(row["lease"].is_null());
                assert!(row["until"].as_i64().unwrap() > 0);
                Ok(())
            })
            .await?;
        board
            .store
            .transaction(|s| {
                s.extra.sync["outbox"][0]["until"] = json!(0);
                Ok(())
            })
            .await?;
        board.background_step().await?;
        let line = timeout(Duration::from_secs(5), requests.recv())
            .await?
            .unwrap();
        assert!(
            line.contains("/chat.postMessage"),
            "unexpected request: {line}"
        );
        board
            .store
            .transaction(|s| {
                let queue = s.extra.sync["outbox"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                assert!(queue.is_empty());
                Ok(())
            })
            .await?;
        Ok(())
    }
}
