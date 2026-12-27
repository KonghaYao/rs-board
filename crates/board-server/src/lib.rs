//! Standalone Board protocol server and in-process Rust handle.
use anyhow::Context;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State as App},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use board_core::{Error, Request, Result, State, VERSION};
use board_store::Store;
pub use embedded::{Commands, EmbeddedBoard};
use identity::Identity;
pub use identity::{local_handle, profile_name};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Notify, oneshot},
    task::{JoinHandle, spawn_blocking},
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
    /// PostgreSQL connection string. Requires the `postgres` feature.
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
    /// Open a local database synchronously. In a Tokio application, use
    /// [`Self::open_sqlite`] to run startup and any migration off the executor.
    pub fn sqlite(dir: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::new(Store::sqlite(dir)?))
    }

    /// Open or create a local board on Tokio's blocking pool.
    pub async fn open_sqlite(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_owned();
        spawn_blocking(move || Self::sqlite(dir))
            .await
            .map_err(internal)?
    }

    /// Connect to PostgreSQL without running its synchronous client on the
    /// application's async executor. Use [`Self::request`] for subsequent calls.
    #[cfg(feature = "postgres")]
    pub async fn open_postgres(url: impl Into<String>) -> Result<Self> {
        let url = url.into();
        spawn_blocking(move || Store::postgres(&url).map(Self::new))
            .await
            .map_err(internal)?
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
            "projects" => board_projects::handle(s, r),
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
    fn transaction<T>(
        &self,
        r: &Request,
        apply: impl FnOnce(&mut State) -> Result<T>,
    ) -> Result<T> {
        let committed = self
            .store
            .apply_commands(|s| Self::apply_command(s, r, apply))?;
        Ok(self.publish(committed))
    }
    fn publish<T>(&self, (result, changed): (T, bool)) -> T {
        if changed {
            self.changed.notify_waiters()
        }
        result
    }
    /// Execute one command synchronously on a blocking thread.
    /// Use [`Self::request`] in an async application, including for long polls.
    pub fn execute(&self, r: &Request) -> Result<Value> {
        // Read the installation and thread references first. Binary transfers
        // and provider API calls must not hold a database transaction open.
        let webhook = if r.method == "POST"
            && let Some(key) = r.path.strip_prefix("/webhooks/")
        {
            let mut incoming = self
                .store
                .apply_commands(|s| board_sync::Webhook::read(s, r, key))?;
            incoming.prepare(|id, bytes| self.store.put(id, bytes))?;
            Some(incoming)
        } else {
            None
        };
        let (result, typing, provider_read) = self.transaction(r, |s| {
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
        })?;
        if let Some(read) = provider_read {
            return read.execute(r, |resolved| {
                self.store
                    .apply_commands(|s| board_sync::handle(s, resolved))
            });
        }
        Ok(typing.map_or(result, board_sync::Typing::send))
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
        let me = self.clone();
        let req = r.clone();
        spawn_blocking(move || {
            // First call always validates filters and permissions. Reuse an
            // empty page only if both the cached cursor and SQL revision match.
            if repoll
                && req.path == "/events"
                && let Some(after) = req.q("after")
                && me
                    .store
                    .cache_matches(|s| s.seq.to_string() == after && Self::idle(s))?
            {
                return Ok(json!({"cursor":after,"events":[]}));
            }
            me.execute(&req)
        })
        .await
        .map_err(internal)?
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

    fn background_step(&self) -> Result<()> {
        if self.store.cache_matches(Self::idle)? {
            return Ok(());
        }
        let committed = self.store.apply_commands(|s| {
            let ((), ticked) = Self::apply_command(s, &Request::default(), |_| Ok(()))?;
            Ok((board_sync::lease(s), ticked))
        })?;
        if let Some(job) = self.publish(committed) {
            let outcome = board_sync::deliver_with_files(&job, |id| self.store.get(id));
            self.store
                .apply_commands(|s| board_sync::settle(s, &job, outcome))?;
            self.changed.notify_waiters();
        }
        Ok(())
    }

    async fn background(&self, stopped: impl Future) {
        tokio::pin!(stopped);
        let mut timer = tokio::time::interval(Duration::from_millis(500));
        loop {
            // A blocking delivery already underway must still settle its lease.
            // Check the signal before starting the next iteration.
            tokio::select! {
                biased;
                _ = &mut stopped => return,
                _ = timer.tick() => {}
            }
            let board = self.clone();
            let task = spawn_blocking(move || board.background_step()).await;
            match task {
                Ok(Ok(())) => (),
                Ok(Err(e)) => eprintln!("board: {e}"),
                Err(e) => eprintln!("board: {e}"),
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
            "/messages" | "/tasks" | "/tasks/batch" | "/schedules" | "/projects"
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
    let events = async_stream::stream! {
    let mut page=first;
    yield Ok::<_,std::convert::Infallible>(Bytes::from_static(b": connected\n\n"));
    loop{
    let mut last=r.q("after").unwrap_or_default().to_owned();
    for e in page["events"].as_array().into_iter().flatten(){
    last=e["cursor"].as_str().unwrap_or_default().into();
    yield Ok(Bytes::from(format!("id: {last}\nevent: {kind}\ndata: {e}\n\n")));
    }
    if let Some(cursor)=page["cursor"].as_str(){
    if cursor!=last{yield Ok(Bytes::from(format!("id: {cursor}\n\n")))}
    r.query["after"]=json!(cursor);
    }
    r.query.as_object_mut().unwrap().remove("last");r.query["wait"]=json!("15");
    match board.request(r.clone()).await{Ok(next)=>page=next,Err(_)=>break}
    if page["events"].as_array().is_none_or(|v|v.is_empty()){yield Ok(Bytes::from_static(b": ping\n\n"));}
    }
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(events),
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
    let _saved = identity.save()?;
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
    worker.shutdown().await?;
    Ok(result?)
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
        assert!(a.store.cache_matches(Board::idle)?);
        assert_eq!(a.call(&poll, true).await?["events"], json!([]));
        a.post("dev", "local").await?;
        let first = a.call(&poll, true).await?;
        assert!(!first["events"].as_array().unwrap().is_empty());
        let next = Request::new(
            "GET",
            &format!("/events?after={}", first["cursor"].as_str().unwrap()),
        );
        b.post("dev", "external").await?;
        assert!(!a.store.cache_matches(Board::idle)?);
        let second = a.call(&next, true).await?;
        assert_eq!(second["events"][0]["message"]["text"], "external");
        a.request(Request::new("POST", "/schedules").with_body(json!({
            "channel":"dev", "text":"due", "in":"0s"
        })))
        .await?;
        assert!(!a.store.cache_matches(Board::idle)?);
        a.background_step()?;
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
