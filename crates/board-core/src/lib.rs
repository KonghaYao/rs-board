//! Wire types and the transaction-local view of a board.
pub mod batch;
mod emoji;
use chrono::{SecondsFormat, Utc};
pub use emoji::{display_emoji, normalize_emoji};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn millis() -> i64 {
    Utc::now().timestamp_millis()
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Error {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub details: Box<Value>,
}
impl Error {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            details: Box::new(Value::Null),
        }
    }
    pub fn with(mut self, details: Value) -> Self {
        self.details = Box::new(details);
        self
    }
    pub fn json(&self) -> Value {
        let mut error = json!({"code":self.code,"message":self.message});
        if let Some(m) = self.details.as_object() {
            error.as_object_mut().unwrap().extend(m.clone());
        }
        json!({"error":error})
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Value,
    pub body: Value,
    pub headers: Value,
    pub by: Value,
    pub admin: bool,
    pub logins: bool,
    pub raw: Vec<u8>,
}
impl Default for Request {
    fn default() -> Self {
        Self::new("GET", "/")
    }
}
impl Request {
    pub fn new(method: &str, path: &str) -> Self {
        let (path, params) = path.split_once('?').unwrap_or((path, ""));
        let mut query = json!({});
        for (key, value) in url::form_urlencoded::parse(params.as_bytes()) {
            let field = &mut query[key.as_ref()];
            if field.is_null() {
                *field = json!(value)
            } else if let Some(arr) = field.as_array_mut() {
                arr.push(json!(value))
            } else {
                *field = json!([field.take(), value])
            }
        }
        Self {
            method: method.to_string(),
            path: path.to_string(),
            query,
            body: json!({}),
            headers: json!({}),
            by: json!({"principal":"local:user:agent","actor":"local:user:agent","profile":null}),
            admin: true,
            logins: false,
            raw: Vec::new(),
        }
    }
    pub fn actor(&self) -> &str {
        self.by["actor"].as_str().unwrap_or(self.principal())
    }
    pub fn principal(&self) -> &str {
        self.by["principal"].as_str().unwrap_or("board:client")
    }
    pub fn q(&self, key: &str) -> Option<&str> {
        self.query[key].as_str()
    }
    pub fn as_user(mut self, principal: &str, profile: Option<&str>) -> Self {
        let actor = profile.map_or_else(|| principal.into(), |p| format!("{principal}+{p}"));
        self.by = json!({"actor":actor,"principal":principal,"profile":profile});
        self
    }
    pub fn with_body(mut self, data: Value) -> Self {
        self.body = data;
        self
    }
    pub fn actor_view(&self) -> Value {
        let handle = self.principal().rsplit(':').next().unwrap_or("user");
        let handle = if self.principal().starts_with("tailscale:user:") {
            handle.split('@').next().unwrap_or(handle)
        } else {
            handle
        };
        let name = self.by["profile"].as_str();
        if let Some(p) = name {
            let avatar = self.headers["x-board-profile"]
                .as_str()
                .and_then(|v| {
                    v.split(';')
                        .skip(1)
                        .filter_map(|v| v.trim().strip_prefix("avatar="))
                        .last()
                })
                .map(|v| v.trim_matches('"'));
            json!({"kind":"agent","handle":format!("{handle}/{p}"),"name":p.split('/').next().unwrap_or(p),"avatar":avatar,"via":{"name":handle,"environment":null},"verified":true})
        } else {
            json!({"kind":"person","handle":handle,"name":handle,"avatar":null,"verified":true})
        }
    }
}
pub type Table = BTreeMap<String, Value>;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct State {
    pub seq: u64,
    pub messages: Table,
    pub actors: Table,
    pub channels: Table,
    pub attachments: Table,
    pub events: Vec<Value>,
    pub extra: Value,
}
impl Default for State {
    fn default() -> Self {
        Self {
            seq: 0,
            messages: Table::new(),
            actors: Table::new(),
            channels: Table::new(),
            attachments: Table::new(),
            events: vec![],
            extra: json!({}),
        }
    }
}
impl State {
    pub fn ensure_actor(&mut self, r: &Request) -> Value {
        self.actors
            .entry(r.actor().into())
            .or_insert_with(|| r.actor_view())
            .clone()
    }
    pub fn seen(&mut self, r: &Request) {
        let id = r.actor();
        if let Some((parent, _)) = r.by["profile"].as_str().and_then(|v| v.rsplit_once('/')) {
            self.seen(&Request::default().as_user(r.principal(), Some(parent)));
        }
        if !self.actors.contains_key(id)
            || (r.headers["x-board-profile"].is_string() && self.actors[id] != r.actor_view())
        {
            self.actors.insert(id.to_string(), r.actor_view());
            let view = self.ensure_actor(r);
            self.emit("actor.seen", json!({"id":id,"actor":view}), &r.by);
        }
    }
    pub fn emit(&mut self, kind: &str, mut payload: Value, by: &Value) -> String {
        self.seq += 1;
        let cursor = self.seq.to_string();
        let id = payload["id"]
            .as_str()
            .or_else(|| payload["message"]["id"].as_str())
            .or_else(|| payload["message"].as_str())
            .unwrap_or(&cursor);
        let msg = if kind.starts_with("message.")
            || kind.starts_with("task.")
            || kind.starts_with("thread.")
            || kind.starts_with("reaction.")
            || kind.starts_with("labels.")
            || kind.starts_with("label.")
        {
            self.messages.get(id)
        } else {
            None
        };
        let mut actor = self
            .actors
            .get(by["actor"].as_str().unwrap_or_default())
            .cloned()
            .unwrap_or(Value::Null);
        if actor.is_object() {
            actor["id"] = by["actor"].clone()
        }
        if kind == "message.posted"
            && let Some(m) = msg
        {
            for key in [
                "channel", "text", "re", "replyTo", "thread", "labels", "noSync", "by", "origin",
                "from",
            ] {
                if payload.get(key).is_none() {
                    payload[key] = m[key].clone()
                }
            }
            if let Some(p) = payload.as_object_mut() {
                p.remove("id");
            }
        }
        let stamp = if kind == "message.posted" {
            msg.and_then(|m| m["createdAt"].as_str())
                .map(String::from)
                .unwrap_or_else(now)
        } else {
            now()
        };
        self.events.push(json!({"id":cursor,"cursor":cursor,"at":stamp,"createdAt":stamp,"type":kind,"payload":payload,"by":by,"actor":actor,"message":msg}));
        cursor
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_keeps_duplicates() {
        let r = Request::new("GET", "/events?label=a&label=b&text=%23hi");
        assert_eq!(r.query["label"], json!(["a", "b"]));
        assert_eq!(r.q("text"), Some("#hi"));
    }
    #[test]
    fn stable_actor() {
        let mut s = State::default();
        let r = Request::default().as_user("local:user:ada", Some("dev"));
        s.seen(&r);
        s.seen(&r);
        assert_eq!(s.seq, 1);
        assert_eq!(s.actors[r.actor()]["handle"], "ada/dev");
    }
}
