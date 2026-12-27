//! Project resources are data. Referenced threads and attachments remain owned
//! by the board and must be checked again when producing a reader's view.
use crate::Table;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ResourceKind {
    Note,
    Rule,
    Link,
    Thread,
    Attachment,
    /// Read-only placeholder. Retains only the project-local resource ID.
    Unavailable,
}

/// A resource ID is stable across edits and scoped to its project. A note or
/// rule owns its text. Links, thread roots and files carry a URL or Board ID.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectResource {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub globs: Vec<String>,
    /// Present on readable thread and attachment views. Empty follows the source.
    #[serde(
        default,
        rename = "customName",
        skip_serializing_if = "Option::is_none"
    )]
    pub custom_name: Option<String>,
    /// Original file name, independent of the project-specific display name.
    #[serde(
        default,
        rename = "sourceName",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_name: Option<String>,
}

/// Project metadata and contents in insertion order. Membership keys are
/// authenticated principals, never caller-selected profile names.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub owner: String,
    pub members: Table<ProjectRole>,
    pub resources: Vec<ProjectResource>,
    pub archived: bool,
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
}

impl Project {
    pub fn role(&self, principal: &str) -> Option<ProjectRole> {
        if self.owner == principal {
            Some(ProjectRole::Owner)
        } else {
            self.members.get(principal).copied()
        }
    }
}

/// Pins are private preferences, independent of the shared revision.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProjectData {
    pub records: Table<Project>,
    pub pins: Table<BTreeSet<String>>,
}

impl ProjectData {
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.pins.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use crate::State;
    use serde_json::json;

    #[test]
    fn legacy_snapshot_roundtrips_without_adding_project_keys() {
        let mut s: State = serde_json::from_value(json!({"extra":{"other":1}})).unwrap();
        assert!(s.extra.projects.is_empty());
        assert_eq!(
            serde_json::to_value(&s).unwrap()["extra"],
            json!({"other":1})
        );
        s.extra
            .projects
            .pins
            .entry("a".into())
            .or_default()
            .insert("p".into());
        let saved = serde_json::to_vec(&s).unwrap();
        assert_eq!(serde_json::from_slice::<State>(&saved).unwrap(), s);
    }
}
