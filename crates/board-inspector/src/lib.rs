//! An inspector rendered on the server. Only the inspector's short-lived token
//! reaches the browser. Board credentials and task claims stay in this process.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_core::{Error, Result};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;

mod action;
mod projects;
mod render;
mod view;

const MAX_JSON: usize = 1024 * 1024;
const MAX_FILE: usize = 4 * MAX_JSON;
const FORWARDED: [&str; 5] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-real-ip",
];
const DENIED: &str = "the board is reachable only from the inspector's own page";

type ClaimKey = (String, String, String, String);

/// Supply the listener's bound port with `axum::Extension(Port(port))`.
#[derive(Clone, Copy)]
pub struct Port(pub u16);

/// A starting x-board-profile header for a standalone inspector.
#[derive(Clone)]
pub struct StartProfile(pub String);

struct Inspector {
    base: String,
    mount: Option<String>,
    app_profile: String,
    credential: Option<String>,
    hosts: HashSet<String>,
    tailscale: HashSet<String>,
    token: String,
    client: Client,
    claims: Mutex<HashMap<ClaimKey, Value>>,
}

pub fn router(url: String, token: Option<String>, hosts: Vec<String>) -> Router {
    router_with_tailnet(url, token, hosts, vec![])
}

pub fn router_with_tailnet(
    url: String,
    token: Option<String>,
    hosts: Vec<String>,
    tailscale: Vec<String>,
) -> Router {
    build(
        Router::new().fallback(dispatch),
        url,
        token,
        hosts,
        tailscale,
        None,
        None,
    )
}

/// Serve a shared application handle under a path such as `/board`.
/// The caller provides application authentication and a starting profile,
/// if any. Visitors choose their own profile before writing.
pub fn mount(
    url: String,
    token: Option<String>,
    base_path: String,
    profile: Option<String>,
) -> Router {
    build(
        Router::new().fallback(dispatch),
        url,
        token,
        vec![],
        vec![],
        Some(base_path.trim_end_matches('/').to_string()),
        profile,
    )
}

/// Merge an inspector into a host Axum router without taking over its fallback.
///
/// Supply a static absolute path such as `/team/board`. Both the base and its
/// descendants are registered here, so use [`Router::merge`] directly. The
/// host provides visitor authentication just as it does for [`mount`].
pub fn routes(
    url: String,
    token: Option<String>,
    base_path: String,
    profile: Option<String>,
) -> Router {
    let base = base_path.trim_end_matches('/');
    let mut app = Router::new().route(&format!("{base}/"), any(dispatch));
    if !base.is_empty() {
        app = app.route(base, any(dispatch));
    }
    app = app.route(&format!("{base}/{{*path}}"), any(dispatch));
    build(
        app,
        url,
        token,
        vec![],
        vec![],
        Some(base.to_owned()),
        profile,
    )
}

fn build(
    app: Router<Arc<Inspector>>,
    url: String,
    token: Option<String>,
    hosts: Vec<String>,
    tailscale: Vec<String>,
    mount: Option<String>,
    profile: Option<String>,
) -> Router {
    let names = |v: Vec<String>| {
        let mut names = HashSet::new();
        for host in v {
            let host = host.to_ascii_lowercase();
            if let Some(without_port) = host
                .strip_suffix(":443")
                .or_else(|| host.strip_suffix(":80"))
            {
                names.insert(without_port.to_owned());
            }
            names.insert(host);
        }
        names
    };
    let tailscale = names(tailscale);
    let mut hosts = names(hosts);
    hosts.extend(tailscale.iter().cloned());
    let inspector = Inspector {
        base: url.trim_end_matches('/').to_owned(),
        credential: token,
        hosts,
        tailscale,
        token: if mount.is_some() {
            "page".into()
        } else {
            secret()
        },
        mount,
        app_profile: profile.unwrap_or_default(),
        client: Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        claims: Mutex::default(),
    };
    app.layer(DefaultBodyLimit::disable())
        .with_state(Arc::new(inspector))
}

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}
fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn header_value<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}
fn cookie(headers: &HeaderMap, k: &str) -> Option<String> {
    cookie::Cookie::split_parse(header_value(headers, "cookie"))
        .filter_map(|c| c.ok())
        .find(|c| c.name() == k)
        .map(|c| c.value().to_owned())
}
fn local(host: &str, port: Option<&Port>) -> bool {
    host.parse::<axum::http::uri::Authority>().is_ok_and(|a| {
        matches!(a.host(), "127.0.0.1" | "localhost" | "[::1]")
            && !host.contains('@')
            && port.map_or_else(
                || a.host() == host || a.port_u16().is_some(),
                |p| a.port_u16() == Some(p.0),
            )
    })
}
fn relative(s: &str) -> bool {
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' && !(0..2).all(|_| chars.next().is_some_and(|x| x.is_ascii_hexdigit())) {
            return true;
        }
    }
    percent_decode_str(s).decode_utf8().map_or(true, |x| {
        x.contains('\\') || x.split('/').any(|s| matches!(s, "." | ".."))
    })
}
fn fail(status: u16, code: &str, why: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        Json(json!({"error":{"code":code,"message":why}})),
    )
        .into_response()
}
fn unreachable(e: reqwest::Error) -> Error {
    Error::new(
        502,
        "unreachable",
        format!("the board didn't answer: {}", e.without_url()),
    )
}

struct Session {
    inspector: Arc<Inspector>,
    visitor: String,
    visitor_host: String,
    profile: String,
    id: String,
}

impl Session {
    fn prefix(&self) -> &str {
        self.inspector.mount.as_deref().unwrap_or_default()
    }
    fn cookie_path(&self) -> &str {
        if self.prefix().is_empty() {
            "/"
        } else {
            self.prefix()
        }
    }
    fn writer(&self) -> Result<()> {
        if self.inspector.mount.is_none() {
            return Ok(());
        }
        let name = |header: &str| {
            header
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .trim_matches('"')
                .to_ascii_lowercase()
        };
        let visitor = name(&self.profile);
        let own = name(&self.inspector.app_profile);
        if visitor.is_empty() || visitor == own || own.starts_with(&format!("{visitor}/")) {
            return Err(Error::new(
                401,
                "profile_required",
                "name a profile to write as, other than the app's own or one above it: this page doesn't know who you are",
            ));
        }
        Ok(())
    }
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut b = self
            .inspector
            .client
            .request(method, format!("{}{}", self.inspector.base, path));
        if !self.visitor.is_empty() {
            b = b
                .header(header::HOST, &self.visitor_host)
                .header("x-forwarded-proto", "https")
                .header("tailscale-user-login", &self.visitor)
        } else if let Some(credential) = &self.inspector.credential {
            b = b.bearer_auth(credential)
        }
        if !self.profile.is_empty() {
            b = b.header("x-board-profile", &self.profile)
        }
        b
    }
    async fn send(&self, req: RequestBuilder) -> Result<Value> {
        let res = req.send().await.map_err(unreachable)?;
        let status = res.status();
        let value = if status == StatusCode::NO_CONTENT {
            Value::Null
        } else {
            res.json::<Value>().await.map_err(unreachable)?
        };
        if status.is_success() {
            Ok(value)
        } else {
            let e = &value["error"];
            Err(Error::new(status.as_u16(), field(e, "code"), field(e, "message")).with(e.clone()))
        }
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.request(Method::GET, path)).await
    }
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.send(self.request(Method::POST, path).json(&body))
            .await
    }
    fn claim_key(&self, id: &str) -> ClaimKey {
        (
            self.id.clone(),
            self.visitor.clone(),
            self.profile.clone(),
            id.to_owned(),
        )
    }
    fn claim(&self, id: &str) -> Value {
        self.inspector
            .claims
            .lock()
            .unwrap()
            .get(&self.claim_key(id))
            .cloned()
            .unwrap_or(Value::Null)
    }
    fn authorized(&self, value: &str) -> bool {
        bool::from(self.inspector.token.as_bytes().ct_eq(value.as_bytes()))
    }

    async fn proxy(&self, req: Request, path: &str) -> Result<Response> {
        if relative(path.split('?').next().unwrap_or_default()) {
            return Err(Error::new(400, "bad_path", "no relative paths"));
        }
        let mut b = self.request(req.method().clone(), path);
        for name in ["accept", "content-type", "x-board-filename"] {
            if let Some(value) = req.headers().get(name) {
                b = b.header(name, value)
            }
        }
        if !matches!(*req.method(), Method::GET | Method::HEAD) {
            self.writer()?;
            let limit = if path.split('?').next() == Some("/attachments") {
                MAX_FILE
            } else {
                MAX_JSON
            };
            let too_large = || {
                if self.inspector.mount.is_some() {
                    return Error::new(
                        413,
                        "too_large",
                        format!("a request to the inspector is at most {limit} bytes"),
                    );
                }
                Error::new(
                    502,
                    "unreachable",
                    "the board didn't answer: request too large",
                )
            };
            if header_value(req.headers(), "content-length")
                .parse::<usize>()
                .is_ok_and(|size| size > limit)
            {
                return Err(too_large());
            }
            let data = to_bytes(req.into_body(), limit)
                .await
                .map_err(|_| too_large())?;
            b = b.body(data)
        }
        let response = b.send().await.map_err(unreachable)?;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or(HeaderValue::from_static("application/json"));
        Ok((
            response.status(),
            [(header::CONTENT_TYPE, mime)],
            Body::from_stream(response.bytes_stream()),
        )
            .into_response())
    }
}

async fn dispatch(State(inspector): State<Arc<Inspector>>, req: Request) -> Response {
    let mounted = inspector.mount.is_some();
    let mut response = dispatch_request(inspector, req).await;
    // Native HTML POST uses Referrer-Policy to populate Origin. With
    // no-referrer a same-origin form would arrive with "Origin: null".
    let referrer = if header_value(response.headers(), "content-type").starts_with("text/html") {
        "same-origin"
    } else {
        "no-referrer"
    };
    let cache = if mounted
        && header_value(response.headers(), "content-type").starts_with("text/javascript")
    {
        "private, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    for (name, value) in [
        ("cache-control", cache),
        ("referrer-policy", referrer),
        ("x-content-type-options", "nosniff"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn dispatch_request(inspector: Arc<Inspector>, req: Request) -> Response {
    let mut uri = req.uri().clone();
    let headers = req.headers();
    let host = header_value(headers, "host").to_ascii_lowercase();
    let mounted = inspector.mount.is_some();
    if uri.path().starts_with("//") && url::Url::parse(&format!("http:{}", uri.path())).is_err() {
        return (StatusCode::BAD_REQUEST, "bad request").into_response();
    }
    let forwarded = FORWARDED.iter().any(|k| headers.contains_key(*k));
    let port = req.extensions().get::<Port>();
    let allowed = if local(&host, port) {
        !forwarded
    } else {
        inspector.hosts.contains(&host)
    };
    if !mounted && !allowed {
        return (StatusCode::MISDIRECTED_REQUEST, "wrong host").into_response();
    }
    // Match URL pathname normalization. Encoded slashes are still checked
    // separately by the inspector proxy.
    if let Ok(parsed) = url::Url::parse(&format!(
        "http://inspector{}",
        uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/")
    )) && let Ok(normalized) = parsed[url::Position::BeforePath..].parse()
    {
        uri = normalized;
    }

    if let Some(base) = &inspector.mount {
        let Some(at) = uri
            .path()
            .strip_prefix(base)
            .filter(|at| at.is_empty() || at.starts_with('/'))
        else {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        };
        let mut path = if at.is_empty() {
            "/".to_string()
        } else {
            at.to_string()
        };
        if let Some(query) = uri.query() {
            path.push('?');
            path.push_str(query)
        }
        uri = path.parse().unwrap();
    }
    let proxy = uri.path() == "/board" || uri.path().starts_with("/board/");
    let writing = !matches!(*req.method(), Method::GET | Method::HEAD);
    if mounted
        && (proxy || uri.path() == "/action")
        && headers.contains_key("sec-fetch-site")
        && header_value(headers, "sec-fetch-site") != "same-origin"
    {
        return fail(403, "forbidden", DENIED);
    }
    if (proxy || uri.path() == "/action") && writing {
        let origin = header_value(headers, "origin");
        let allowed = origin
            .strip_prefix("http://")
            .is_some_and(|host| local(host, port))
            || ["http://", "https://"].iter().any(|scheme| {
                origin
                    .strip_prefix(scheme)
                    .is_some_and(|name| inspector.hosts.contains(name))
            });
        let allowed = if mounted {
            url::Url::parse(origin).is_ok_and(|origin| {
                origin[url::Position::BeforeHost..url::Position::AfterPort] == host
            })
        } else {
            allowed
        };
        if !allowed {
            return fail(403, "forbidden", DENIED);
        }
    }
    let visitor = if inspector.tailscale.contains(&host) {
        header_value(headers, "tailscale-user-login")
    } else {
        ""
    };
    let profile = if proxy {
        header_value(headers, "x-board-profile").trim().to_string()
    } else {
        cookie(headers, "board-profile")
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .or_else(|| req.extensions().get::<StartProfile>().map(|p| p.0.clone()))
            .or_else(|| mounted.then(|| inspector.app_profile.clone()))
            .unwrap_or_default()
    };
    let session_cookie = cookie(headers, "board-session");
    let session = Session {
        inspector,
        visitor: visitor.to_owned(),
        visitor_host: host.clone(),
        profile,
        id: session_cookie
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(secret),
    };
    if proxy && !session.authorized(header_value(headers, "x-inspect-token")) {
        return fail(403, "forbidden", DENIED);
    }
    if session.inspector.tailscale.contains(&host) && visitor.is_empty() {
        return fail(
            401,
            "unauthorized",
            "the proxy in front of this page names no one for this request, so there's no one to act as",
        );
    }
    if proxy {
        let path = uri.path().strip_prefix("/board").unwrap();
        let mut path = if path.is_empty() {
            "/".to_owned()
        } else {
            path.to_owned()
        };
        if let Some(q) = uri.query() {
            path.push('?');
            path.push_str(q);
        }
        return session
            .proxy(req, &path)
            .await
            .unwrap_or_else(|e| fail(e.status, &e.code, &e.message));
    }
    let fresh = session_cookie.is_none();
    let page_read = req.method() == Method::GET || (mounted && req.method() == Method::HEAD);
    if page_read && uri.path() == "/app.js" {
        return (
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            include_str!("app.js"),
        )
            .into_response();
    }
    let response = if req.method() == Method::POST && uri.path() == "/action" {
        action::handle(&session, req).await
    } else if page_read {
        view::page(&session, uri).await
    } else {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    };
    let mut response = response.unwrap_or_else(|e| render::error(&e));
    if mounted
        && let Some(location) = response.headers_mut().get_mut(header::LOCATION)
        && let Ok(rebased) = HeaderValue::from_str(&format!(
            "{}{}",
            session.prefix(),
            location.to_str().unwrap_or("/")
        ))
    {
        *location = rebased;
    }
    if fresh {
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!(
                "board-session={}; Path={}; HttpOnly; SameSite=Strict",
                session.id,
                session.cookie_path()
            ))
            .unwrap(),
        );
    }
    response
}
