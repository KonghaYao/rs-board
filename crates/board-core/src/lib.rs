//! Wire types and the transaction-local view of a board.
pub mod batch;
mod event;
mod kind;
mod model;
mod project;
pub use project::*;
mod task;
pub use event::{Event, EventKind};
pub use model::{
    Actor, ActorKind, Attachment, By, Channel, Extra, Fields, Labels, Message, Reactions,
    Undelivered, Via,
};
pub use task::*;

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
    pub by: By,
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
            by: By::new("local:user:agent", None),
            admin: true,
            logins: false,
            raw: Vec::new(),
        }
    }
    pub fn actor(&self) -> &str {
        &self.by.actor
    }
    pub fn principal(&self) -> &str {
        &self.by.principal
    }
    pub fn q(&self, key: &str) -> Option<&str> {
        self.query[key].as_str()
    }
    pub fn as_user(mut self, principal: &str, profile: Option<&str>) -> Self {
        self.by = By::new(principal, profile);
        self
    }
    pub fn with_body(mut self, data: Value) -> Self {
        self.body = data;
        self
    }
    pub fn actor_view(&self) -> Actor {
        let handle = self.principal().rsplit(':').next().unwrap_or("user");
        let handle = if self.principal().starts_with("tailscale:user:") {
            handle.split('@').next().unwrap_or(handle)
        } else {
            handle
        };
        let name = self.by.profile.as_deref();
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
            Actor {
                kind: ActorKind::Agent,
                handle: format!("{handle}/{p}"),
                name: p.split('/').next().unwrap_or(p).to_owned(),
                avatar: avatar.map(str::to_owned),
                via: Some(Via::new(handle)),
                verified: Some(true),
                ..Actor::default()
            }
        } else {
            Actor {
                kind: ActorKind::Person,
                handle: handle.to_owned(),
                name: handle.to_owned(),
                avatar: None,
                verified: Some(true),
                ..Actor::default()
            }
        }
    }
}

/// Decode an incoming wire record at a protocol boundary.
pub fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| Error::new(400, "invalid_request", e.to_string()))
}

pub type Table<T> = BTreeMap<String, T>;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct State {
    pub seq: u64,
    pub messages: Table<Message>,
    pub actors: Table<Actor>,
    pub channels: Table<Channel>,
    pub attachments: Table<Attachment>,
    pub events: Vec<Event>,
    pub extra: Extra,
}
impl State {
    pub fn ensure_actor(&mut self, r: &Request) -> Actor {
        self.actors
            .entry(r.actor().into())
            .or_insert_with(|| r.actor_view())
            .clone()
    }
    pub fn seen(&mut self, r: &Request) {
        let id = r.actor();
        if let Some((parent, _)) = r.by.profile.as_deref().and_then(|v| v.rsplit_once('/')) {
            self.seen(&Request::default().as_user(r.principal(), Some(parent)));
        }
        if !self.actors.contains_key(id)
            || (r.headers["x-board-profile"].is_string() && self.actors[id] != r.actor_view())
        {
            self.actors.insert(id.to_string(), r.actor_view());
            let view = self.ensure_actor(r);
            self.emit(EventKind::ActorSeen, json!({"id":id,"actor":view}), &r.by);
        }
    }
    pub fn event_actor(&self, by: &By) -> Option<Actor> {
        let mut actor = self.actors.get(&by.actor)?.clone();
        actor.id = Some(by.actor.clone());
        Some(actor)
    }

    pub fn emit<'a>(
        &mut self,
        kind: impl Into<EventKind>,
        mut payload: Value,
        by: impl Into<Option<&'a By>>,
    ) -> String {
        let kind = kind.into();
        let by = by.into();
        self.seq += 1;
        let cursor = self.seq.to_string();
        let id = payload["id"]
            .as_str()
            .or_else(|| payload["message"]["id"].as_str())
            .or_else(|| payload["message"].as_str())
            .unwrap_or(&cursor);
        let message = if kind.carries_message() {
            self.messages.get(id).cloned()
        } else {
            None
        };
        let actor = by.and_then(|who| self.event_actor(who));
        let stamp = if kind == EventKind::MessagePosted
            && let Some(m) = &message
        {
            if let Some(p) = payload.as_object_mut() {
                p.entry("channel").or_insert_with(|| json!(m.channel));
                p.entry("text").or_insert_with(|| json!(m.text));
                p.entry("re").or_insert_with(|| json!(m.re));
                p.entry("replyTo").or_insert_with(|| json!(m.reply_to));
                p.entry("thread").or_insert_with(|| json!(m.thread));
                p.entry("labels").or_insert_with(|| json!(m.labels));
                p.entry("noSync").or_insert_with(|| json!(m.no_sync));
                p.entry("by").or_insert_with(|| json!(m.by));
                p.entry("origin").or_insert_with(|| m.origin.clone());
                p.entry("from").or_insert_with(|| json!(m.from));
                p.remove("id");
            }
            m.created_at.clone()
        } else {
            now()
        };
        self.events.push(Event {
            id: cursor.clone(),
            cursor: cursor.clone(),
            at: stamp.clone(),
            created_at: stamp,
            kind,
            payload,
            by: by.cloned(),
            actor,
            message,
            rest: Fields::new(),
        });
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
        assert_eq!(s.actors[r.actor()].handle, "ada/dev");
    }
}
