//! Current domain records. JSON is kept at extension points such as typed blocks,
//! provider payloads and metadata owned by another module.
use crate::kind::wire_kind;
use crate::{Task, TaskData};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Unknown fields survive a load/save cycle, including extension fields written by
/// a newer client, a provider, or an imported A2 board.
pub type Fields = Map<String, Value>;

/// Preserve insertion order when rendering the wire representation.
pub type Labels = IndexMap<String, String>;
pub type Reactions = IndexMap<String, Vec<String>>;
pub type Undelivered = IndexMap<String, String>;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct By {
    pub actor: String,
    pub principal: String,
    pub profile: Option<String>,
    #[serde(flatten)]
    pub rest: Fields,
}

impl By {
    pub fn new(principal: &str, profile: Option<&str>) -> Self {
        Self {
            actor: profile.map_or_else(|| principal.to_owned(), |p| format!("{principal}+{p}")),
            principal: principal.to_owned(),
            profile: profile.map(str::to_owned),
            rest: Fields::new(),
        }
    }
}

wire_kind!(ActorKind {
    Person => "person",
    Agent => "agent",
    Deployment => "deployment",
    Workflow => "workflow",
    External => "external",
    Profile => "profile",
});

/// Host identity displayed for an agent or a platform user.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Via {
    pub name: String,
    pub environment: Option<String>,
    #[serde(flatten)]
    pub rest: Fields,
}
impl Via {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Actor {
    /// Filled in for actor snapshots embedded in events and typing indicators.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: ActorKind,
    pub handle: String,
    pub name: String,
    pub avatar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    #[serde(flatten)]
    pub rest: Fields,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub size: u64,
    #[serde(flatten)]
    pub rest: Fields,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Channel {
    pub path: String,
    pub last_index: u64,
    pub messages: u64,
    pub threads: u64,
    #[serde(flatten)]
    pub rest: Fields,
}
impl Channel {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            ..Self::default()
        }
    }
}

/// Both a root and a reply are messages. `re` always points to the root;
/// `reply_to` is populated only for a reply to another reply.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub channel: String,
    pub text: String,
    pub re: Option<String>,
    pub reply_to: Option<String>,
    pub thread: String,
    pub labels: Labels,
    pub reactions: Reactions,
    pub by: By,
    pub no_sync: bool,
    pub origin: Value,
    pub from: Option<String>,
    pub created_at: String,
    pub edited_at: Option<String>,
    pub deleted: bool,
    pub undelivered: Undelivered,
    pub attachments: Vec<Attachment>,
    pub links: Vec<Value>,
    pub blocks: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blind: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_text: Option<bool>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub schedule: Value,
    pub id: String,
    /// Cursor of the latest event affecting this record, including task events.
    pub version: u64,
    /// Cursor used by conditional edits. A task transition does not change it.
    pub revision: u64,
    pub author: Option<Actor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<Task>,
    #[serde(flatten)]
    pub rest: Fields,
}
impl Message {
    pub fn root_id(&self) -> &str {
        self.re.as_deref().unwrap_or(&self.id)
    }
    pub fn is_root(&self) -> bool {
        self.re.is_none()
    }
}

/// Retain the existing storage names inside `extra` without coupling every
/// subsystem's private schema to board-core.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Extra {
    #[serde(skip_serializing_if = "crate::ProjectData::is_empty")]
    pub projects: crate::ProjectData,
    #[serde(skip_serializing_if = "TaskData::is_empty")]
    pub tasks: TaskData,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub access: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub messages: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub sync: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub watch: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub providers: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub uploaded_by: Value,
    #[serde(flatten)]
    pub rest: Fields,
}
