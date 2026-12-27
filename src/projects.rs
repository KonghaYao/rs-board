//! Typed, version-checked project commands for local and HTTP clients.
use crate::{BoardError, Client, Project, ProjectRole, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Compact entry returned by [Client::projects]. No knowledge text or members.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub owner: String,
    pub role: ProjectRole,
    pub archived: bool,
    pub pinned: bool,
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
    pub resource_count: usize,
}

/// Contents visible to this principal. The server checks each linked source.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectView {
    #[serde(flatten)]
    pub project: Project,
    pub role: ProjectRole,
    pub pinned: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectState {
    #[default]
    Active,
    Archived,
    All,
}

/// Omit unchanged fields. An empty description or instructions clears that field.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ProjectEdit<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<&'a str>,
}

/// Data stored in a project. Rules are never run and links are never fetched.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Resource<'a> {
    Note {
        name: &'a str,
        value: &'a str,
    },
    Rule {
        name: &'a str,
        value: &'a str,
        globs: &'a [&'a str],
    },
    Link {
        name: &'a str,
        value: &'a str,
    },
    /// Set value to the Board thread root ID. Empty name follows the title.
    Thread {
        name: &'a str,
        value: &'a str,
    },
    /// Set value to the ID returned by [Client::upload].
    Attachment {
        name: &'a str,
        value: &'a str,
    },
}

/// A single change applied against the revision returned by the last read.
#[derive(Clone, Debug)]
pub enum ProjectChange<'a> {
    Edit(ProjectEdit<'a>),
    Add(Resource<'a>),
    Replace(&'a str, Resource<'a>),
    Remove(&'a str),
    /// Move this resource to another project, checking both revisions.
    Move(&'a str, &'a Project),
    /// None revokes access. The owner cannot be changed.
    Member(&'a str, Option<ProjectRole>),
    Archive(bool),
    Pin(bool),
}

fn segment(id: &str) -> Result<&str> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(
            BoardError::new(400, "invalid_project", "invalid project or resource ID").into(),
        );
    }
    Ok(id)
}

fn view(mut response: Value) -> Result<ProjectView> {
    Ok(serde_json::from_value(response["project"].take())?)
}

impl Client {
    /// List active projects, with this principal's pins first.
    pub async fn projects(&self) -> Result<Vec<ProjectSummary>> {
        self.projects_with(ProjectState::Active, "").await
    }

    /// Search project metadata and readable resources, including named rules.
    pub async fn projects_with(
        &self,
        state: ProjectState,
        query: &str,
    ) -> Result<Vec<ProjectSummary>> {
        let state = match state {
            ProjectState::Active => "active",
            ProjectState::Archived => "archived",
            ProjectState::All => "all",
        };
        let mut data = self
            .get(&format!("/projects?state={state}&q={}", crate::part(query)))
            .await?;
        Ok(serde_json::from_value(data["projects"].take())?)
    }

    pub async fn project(&self, id: &str) -> Result<ProjectView> {
        view(self.get(&format!("/projects/{}", segment(id)?)).await?)
    }

    /// The new project is private to the current Board principal.
    pub async fn create_project(
        &self,
        name: &str,
        description: &str,
        instructions: &str,
    ) -> Result<ProjectView> {
        view(
            self.send(
                "/projects",
                json!({"name":name,"description":description,"instructions":instructions}),
            )
            .await?,
        )
    }

    /// Stale revisions return a `project_conflict` error. Reload the project
    /// before deciding whether to retry. Additions appear last in resources.
    pub async fn update_project(
        &self,
        project: &Project,
        change: ProjectChange<'_>,
    ) -> Result<ProjectView> {
        use ProjectChange::*;
        let (path, mut body) = match change {
            Edit(data) => (String::new(), serde_json::to_value(data)?),
            Add(resource) => ("/resources".into(), serde_json::to_value(resource)?),
            Replace(id, resource) => (
                format!("/resources/{}", segment(id)?),
                serde_json::to_value(resource)?,
            ),
            Remove(id) => (format!("/resources/{}/remove", segment(id)?), json!({})),
            Move(id, destination) => (
                format!("/resources/{}/move", segment(id)?),
                json!({"destination":destination.id,"destinationVersion":destination.version}),
            ),
            Member(principal, role) => {
                let role = role.map_or_else(|| json!("remove"), |v| json!(v));
                (
                    "/members".into(),
                    json!({"principal":principal,"role":role}),
                )
            }
            Archive(true) => ("/archive".into(), json!({})),
            Archive(false) => ("/restore".into(), json!({})),
            Pin(true) => ("/pin".into(), json!({})),
            Pin(false) => ("/unpin".into(), json!({})),
        };
        body["ifVersion"] = json!(project.version);
        view(
            self.send(&format!("/projects/{}{path}", segment(&project.id)?), body)
                .await?,
        )
    }
}
