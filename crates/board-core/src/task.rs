//! Public task snapshots and the private, durable records used by the task service.
use crate::{By, Message};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fmt, str::FromStr};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Waiting,
    #[default]
    Ready,
    Claimed,
    Blocked,
    Completed,
    Failed,
    Canceled,
}

impl TaskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Ready => "ready",
            Self::Claimed => "claimed",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub const fn is_open(self) -> bool {
        match self {
            Self::Waiting | Self::Ready | Self::Claimed | Self::Blocked => true,
            Self::Completed | Self::Failed | Self::Canceled => false,
        }
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskState {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "waiting" => Ok(Self::Waiting),
            "ready" => Ok(Self::Ready),
            "claimed" => Ok(Self::Claimed),
            "blocked" => Ok(Self::Blocked),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "canceled" => Ok(Self::Canceled),
            _ => Err("unknown task state"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Task {
    pub state: TaskState,
    pub owner: String,
    pub by: String,
    #[serde(rename = "for")]
    pub assignee: Option<String>,
    pub assigned_by: Option<By>,
    pub needs: Vec<String>,
    pub needs_by: Option<By>,
    pub epoch: u64,
    pub claim: Option<Claim>,
    pub blocked: Option<Hold>,
    pub result: Option<String>,
    pub reason: Option<String>,
    /// Outstanding feedback for this task, retained across failed attempts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_reason: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// The public part of a claim, as seen on a message and its events.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Claim {
    pub actor: String,
    pub until: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Hold {
    pub kind: Option<String>,
    pub reason: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// Only the store sees the proof digest and millisecond deadline.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Lease {
    pub epoch: u64,
    pub until: i64,
    pub digest: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskPost {
    pub by: By,
    pub original: Message,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskBatch {
    pub by: By,
    pub digest: String,
    pub original: Vec<Message>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(from = "StoredTasks")]
pub struct TaskData {
    pub leases: BTreeMap<String, Lease>,
    pub posts: BTreeMap<String, TaskPost>,
    pub batches: BTreeMap<String, TaskBatch>,
    pub rest: Map<String, Value>,
    // Old databases keep an empty leases object after the last release.
    keep_empty_leases: bool,
}

impl TaskData {
    pub fn is_empty(&self) -> bool {
        self.leases.is_empty()
            && self.posts.is_empty()
            && self.batches.is_empty()
            && self.rest.is_empty()
            && !self.keep_empty_leases
    }

    pub fn set_lease(&mut self, id: &str, lease: Lease) {
        self.leases.insert(id.to_owned(), lease);
        self.keep_empty_leases = false;
    }

    pub fn remove_lease(&mut self, id: &str) {
        if self.leases.remove(id).is_some() {
            self.keep_empty_leases = self.leases.is_empty();
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredTasks {
    leases: Option<BTreeMap<String, Lease>>,
    posts: BTreeMap<String, TaskPost>,
    batches: BTreeMap<String, TaskBatch>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}
impl From<StoredTasks> for TaskData {
    fn from(saved: StoredTasks) -> Self {
        Self {
            keep_empty_leases: saved.leases.as_ref().is_some_and(BTreeMap::is_empty),
            leases: saved.leases.unwrap_or_default(),
            posts: saved.posts,
            batches: saved.batches,
            rest: saved.rest,
        }
    }
}
impl Serialize for TaskData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if self.keep_empty_leases || !self.leases.is_empty() {
            map.serialize_entry("leases", &self.leases)?;
        }
        if !self.posts.is_empty() {
            map.serialize_entry("posts", &self.posts)?;
        }
        if !self.batches.is_empty() {
            map.serialize_entry("batches", &self.batches)?;
        }
        for (name, value) in &self.rest {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn statuses_match_wire_names_and_filters() {
        for state in [
            TaskState::Waiting,
            TaskState::Ready,
            TaskState::Claimed,
            TaskState::Blocked,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Canceled,
        ] {
            assert_eq!(json!(state), state.as_str());
            assert_eq!(state.as_str().parse::<TaskState>(), Ok(state));
            assert_eq!(
                serde_json::from_value::<TaskState>(json!(state)).unwrap(),
                state
            );
        }
        assert!("done".parse::<TaskState>().is_err());
    }

    #[test]
    fn private_tables_preserve_existing_empty_leases_and_unknown_fields() {
        let mut tasks = TaskData::default();
        assert!(tasks.is_empty());
        assert_eq!(json!(tasks), json!({}));
        tasks.set_lease(
            "9",
            Lease {
                epoch: 2,
                until: 25314,
                digest: "abc".into(),
                ..Default::default()
            },
        );
        let mut raw = json!(tasks);
        raw["leases"]["9"]["extension"] = json!(52);
        raw["newField"] = json!(true);
        let mut restored: TaskData = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(json!(restored), raw);
        restored.remove_lease("9");
        let old = json!({"leases":{},"newField":true});
        assert_eq!(json!(restored), old);
        assert_eq!(serde_json::from_value::<TaskData>(old).unwrap(), restored);
    }
}
