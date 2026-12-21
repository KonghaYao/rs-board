//! Typed task commands and renewable claims.
use crate::{Attachment, Client, Labels, Message, Result, TaskState, part};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fmt, time::Duration};
use url::form_urlencoded::Serializer;

/// A new task and its thread root. Supply uploaded attachment IDs if needed.
///
/// ```
/// use rs_board::NewTask;
///
/// let task = NewTask::new("work", "Publish the report")
///     .needs(["17", "23"])
///     .label("stage", "publish")
///     .id("release-42");
/// ```
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[must_use]
pub struct NewTask {
    channel: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "for")]
    assignee: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    needs: Vec<String>,
    #[serde(skip_serializing_if = "Labels::is_empty")]
    labels: Labels,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_sync: Option<bool>,
}

impl NewTask {
    /// Start a task in a channel.
    pub fn new(channel: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            text: text.into(),
            id: None,
            assignee: None,
            needs: Vec::new(),
            labels: Labels::new(),
            attachments: Vec::new(),
            no_sync: None,
        }
    }

    /// Give this write an idempotency key for retrying the same creation.
    pub fn id(mut self, key: impl Into<String>) -> Self {
        self.id = Some(key.into());
        self
    }

    /// Assign to a profile of the task owner, using its full actor ID.
    pub fn assigned_to(mut self, actor: impl Into<String>) -> Self {
        self.assignee = Some(actor.into());
        self
    }

    /// Set the task IDs that must complete before this task is ready.
    pub fn needs(mut self, ids: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        self.needs = ids.into_iter().map(|id| id.as_ref().to_owned()).collect();
        self
    }

    /// Add or replace one label on the task's root message.
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// Replace the complete set of root labels.
    pub fn labels(mut self, labels: Labels) -> Self {
        self.labels = labels;
        self
    }

    /// Include a file returned by [Client::upload].
    pub fn attachment(self, file: &Attachment) -> Self {
        self.attachment_id(&file.id)
    }

    /// Include an uploaded attachment by ID.
    pub fn attachment_id(mut self, id: impl Into<String>) -> Self {
        self.attachments.push(id.into());
        self
    }

    /// Keep the root on the board without sending it to configured sync targets.
    pub fn no_sync(mut self, local: bool) -> Self {
        self.no_sync = Some(local);
        self
    }
}

/// A task and the current activity of its thread.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskSummary {
    /// Root message carrying the task.
    pub message: Message,
    /// Number of visible replies.
    pub replies: u64,
    /// Most recent reply, if present.
    pub last: Option<Message>,
}

/// A page from [Client::tasks] or [Client::tasks_with].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskPage {
    /// Matching threads in board order.
    pub tasks: Vec<TaskSummary>,
    /// Resume an ordinary listing with [TaskQuery::after].
    pub cursor: String,
}

#[derive(Clone, Debug, Default)]
enum Status {
    #[default]
    Open,
    All,
    Exact(TaskState),
}

/// Select tasks. The default covers open tasks across all readable channels.
#[derive(Clone, Debug, Default)]
#[must_use]
pub struct TaskQuery {
    channel: Option<String>,
    status: Status,
    owner: Option<String>,
    assignee: Option<String>,
    by: Option<String>,
    needs: Option<String>,
    labels: Vec<String>,
    limit: Option<usize>,
    after: Option<String>,
    latest: bool,
}

impl TaskQuery {
    /// Select one channel, or a subtree with a trailing slash.
    pub fn new(channel: impl Into<String>) -> Self {
        Self {
            channel: Some(channel.into()),
            ..Self::default()
        }
    }

    /// Select a single state, including a terminal state.
    pub fn state(mut self, state: TaskState) -> Self {
        self.status = Status::Exact(state);
        self
    }

    /// Include every state.
    pub fn all_states(mut self) -> Self {
        self.status = Status::All;
        self
    }

    /// Filter by owner handle or principal ID.
    pub fn owner(mut self, name: impl Into<String>) -> Self {
        self.owner = Some(name.into());
        self
    }

    /// Filter by assigned actor handle or ID.
    pub fn assigned_to(mut self, name: impl Into<String>) -> Self {
        self.assignee = Some(name.into());
        self
    }

    /// Filter by the original message author. Use `me` for the current actor.
    pub fn by(mut self, author: impl Into<String>) -> Self {
        self.by = Some(author.into());
        self
    }

    /// Include tasks that depend on this task ID.
    pub fn needs(mut self, id: impl Into<String>) -> Self {
        self.needs = Some(id.into());
        self
    }

    /// Require a label value. Separate alternative values with `|`.
    pub fn label(mut self, key: &str, value: &str) -> Self {
        self.labels.push(format!("{key}={value}"));
        self
    }

    /// Require a label with any value.
    pub fn has_label(mut self, key: impl Into<String>) -> Self {
        self.labels.push(key.into());
        self
    }

    /// Set the page size. The server accepts 1 to 500 and defaults to 50.
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Read after a previous page's cursor.
    pub fn after(mut self, cursor: impl Into<String>) -> Self {
        self.after = Some(cursor.into());
        self
    }

    /// Select the most recently active tasks. This mode cannot take an `after` cursor.
    pub fn latest(mut self, enabled: bool) -> Self {
        self.latest = enabled;
        self
    }

    fn path(&self) -> String {
        let mut params = Serializer::new(String::new());
        for (key, field) in [
            ("channel", &self.channel),
            ("owner", &self.owner),
            ("for", &self.assignee),
            ("by", &self.by),
            ("needs", &self.needs),
            ("after", &self.after),
        ] {
            if let Some(value) = field {
                params.append_pair(key, value);
            }
        }
        if let Some(state) = match self.status {
            Status::Open => None,
            Status::All => Some("all"),
            Status::Exact(state) => Some(state.as_str()),
        } {
            params.append_pair("state", state);
        }
        for label in &self.labels {
            params.append_pair("label", label);
        }
        if let Some(n) = self.limit {
            params.append_pair("limit", &n.to_string());
        }
        if self.latest {
            params.append_pair("latest", "true");
        }
        let query = params.finish();
        if query.is_empty() {
            "/tasks".to_owned()
        } else {
            format!("/tasks?{query}")
        }
    }
}

/// A claim's lease and optional filters for [Client::claim_ready_with].
///
/// Queue filters and wait time apply only when choosing from a channel.
#[derive(Clone, Default)]
#[must_use]
pub struct ClaimOptions {
    lease: Option<Duration>,
    wait: Duration,
    labels: Labels,
    owners: Vec<String>,
    token: Option<String>,
}

impl fmt::Debug for ClaimOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimOptions")
            .field("lease", &self.lease)
            .field("wait", &self.wait)
            .finish_non_exhaustive()
    }
}

impl ClaimOptions {
    /// Choose a lease of 30 to 3600 seconds. The default is 15 minutes.
    pub fn lease(mut self, duration: Duration) -> Self {
        self.lease = Some(duration);
        self
    }

    /// Wait this long for a matching task. Zero checks once.
    pub fn wait(mut self, duration: Duration) -> Self {
        self.wait = duration;
        self
    }

    /// Require this exact label. Each different key must match.
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// Also accept unassigned tasks owned by this principal ID.
    pub fn from_owner(mut self, id: impl Into<String>) -> Self {
        self.owners.push(id.into());
        self
    }

    /// Supply 32 random bytes encoded as unpadded base64url (43 characters).
    /// Retrying the same task ID with this secret can recover a live claim.
    /// Retrying a queue request may select a different task.
    pub fn token(mut self, secret: impl Into<String>) -> Self {
        self.token = Some(secret.into());
        self
    }

    fn apply(&self, body: &mut Value) {
        if let Some(lease) = self.lease {
            body["lease"] = json!(lease.as_secs_f64());
        }
        if let Some(token) = &self.token {
            body["token"] = json!(token);
        }
    }

    fn queue_body(&self, channel: &str) -> Value {
        let mut body = json!({"channel":channel});
        self.apply(&mut body);
        if !self.wait.is_zero() {
            body["wait"] = json!(self.wait.as_secs_f64());
        }
        if !self.labels.is_empty() {
            body["label"] = json!(self.labels);
        }
        if !self.owners.is_empty() {
            body["from"] = json!(self.owners);
        }
        body
    }
}

/// Credentials for resuming a claim after a restart. Serialization contains
/// the private token. Save only in a private store scoped to the board URL,
/// profile and task ID. Restore with [Client::resume_claim].
#[derive(Clone, Serialize, Deserialize)]
pub struct ClaimProof {
    id: String,
    epoch: u64,
    token: String,
    until: String,
}

impl fmt::Debug for ClaimProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimProof")
            .field("id", &self.id)
            .field("epoch", &self.epoch)
            .field("until", &self.until)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TaskReply {
    task: Message,
    mentions: Option<Value>,
}

impl TaskReply {
    fn message(mut self) -> Message {
        if let Some(mentions) = self.mentions {
            self.task.rest.insert("mentions".into(), mentions);
        }
        self.task
    }
}

#[derive(Deserialize)]
struct ClaimReply {
    #[serde(flatten)]
    reply: TaskReply,
    claim: Credentials,
}

#[derive(Deserialize)]
struct Credentials {
    epoch: u64,
    token: String,
    until: String,
}

#[derive(Deserialize)]
struct Renewal {
    task: Message,
    until: String,
}

/// An exclusive task lease. The handle keeps the private proof separate
/// from the public root message. Dropping the handle leaves the claim in
/// place until its deadline. Use [Self::release] to hand it back early.
#[must_use]
pub struct ClaimHandle {
    client: Client,
    message: Message,
    proof: ClaimProof,
}

impl fmt::Debug for ClaimHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimHandle")
            .field("id", &self.id())
            .field("epoch", &self.epoch())
            .field("until", &self.until())
            .finish_non_exhaustive()
    }
}

impl ClaimProof {
    async fn write(&self, client: &Client, action: &str, mut body: Value) -> Result<Value> {
        body["epoch"] = json!(self.epoch);
        body["token"] = json!(self.token);
        client
            .send(&format!("/tasks/{}/{action}", part(&self.id)), body)
            .await
    }

    async fn renew(&mut self, client: &Client, lease: Duration) -> Result<Message> {
        let body = json!({"lease":lease.as_secs_f64()});
        let response: Renewal = serde_json::from_value(self.write(client, "renew", body).await?)?;
        self.until = response.until;
        Ok(response.task)
    }
}

impl ClaimHandle {
    fn from_reply(client: &Client, response: Value) -> Result<Self> {
        let ClaimReply { reply, claim } = serde_json::from_value(response)?;
        let task = reply.message();
        Ok(Self {
            client: client.clone(),
            proof: ClaimProof {
                id: task.id.clone(),
                epoch: claim.epoch,
                token: claim.token,
                until: claim.until,
            },
            message: task,
        })
    }

    /// Task ID, also the thread root's message ID.
    pub fn id(&self) -> &str {
        &self.proof.id
    }

    /// Claim number. A later holder receives a new epoch.
    pub fn epoch(&self) -> u64 {
        self.proof.epoch
    }

    /// Deadline reported by the board, as a UTC timestamp.
    pub fn until(&self) -> &str {
        &self.proof.until
    }

    /// Root message as of the last successful claim or renewal.
    pub fn message(&self) -> &Message {
        &self.message
    }

    /// Borrow the credentials for explicit, private storage.
    pub fn proof(&self) -> &ClaimProof {
        &self.proof
    }

    /// Extend the claim and refresh both the message and deadline.
    /// Stop work if the board reports `claim_lost`.
    pub async fn renew(&mut self, lease: Duration) -> Result<()> {
        self.message = self.proof.renew(&self.client, lease).await?;
        Ok(())
    }

    async fn settle(&self, action: &str, body: Value) -> Result<Message> {
        task_message(self.proof.write(&self.client, action, body).await?)
    }

    /// Complete the task and record a result of up to 1,000 characters.
    pub async fn complete(&self, result: &str) -> Result<Message> {
        self.settle("complete", json!({"result":result})).await
    }

    /// Complete the task without a result.
    pub async fn complete_without_result(&self) -> Result<Message> {
        self.settle("complete", json!({})).await
    }

    /// Return the task to the ready queue.
    pub async fn release(&self) -> Result<Message> {
        self.settle("release", json!({})).await
    }

    /// End the claim with a failure. The owner can reopen the task.
    pub async fn fail(&self, reason: &str) -> Result<Message> {
        self.settle("fail", json!({"reason":reason})).await
    }

    /// End the claim and leave the task waiting for human intervention.
    pub async fn block(&self, reason: &str) -> Result<Message> {
        self.settle("block", json!({"reason":reason})).await
    }

    /// Block with a machine-readable category such as `approval`.
    pub async fn block_with_kind(&self, reason: &str, kind: &str) -> Result<Message> {
        self.settle("block", json!({"reason":reason,"kind":kind}))
            .await
    }
}

fn task_message(response: Value) -> Result<Message> {
    Ok(serde_json::from_value::<TaskReply>(response)?.message())
}

impl Client {
    /// Create a task in a new thread.
    pub async fn create_task(&self, channel: &str, text: &str) -> Result<Message> {
        self.create_task_with(NewTask::new(channel, text)).await
    }

    /// Create a task with labels, prerequisites, attachments or an assignment.
    pub async fn create_task_with(&self, task: NewTask) -> Result<Message> {
        task_message(self.send("/tasks", serde_json::to_value(task)?).await?)
    }

    /// Create and claim a task in a single write. If retrying a creation
    /// with an idempotency key, supply the same [ClaimOptions::token].
    pub async fn create_claimed_task(
        &self,
        task: NewTask,
        options: ClaimOptions,
    ) -> Result<ClaimHandle> {
        let mut body = serde_json::to_value(task)?;
        body["claim"] = json!(true);
        options.apply(&mut body);
        ClaimHandle::from_reply(self, self.send("/tasks", body).await?)
    }

    /// Turn the existing thread root into a task without posting a new message.
    pub async fn adopt_task(&self, id: &str) -> Result<Message> {
        task_message(self.send("/tasks", json!({"re":id})).await?)
    }

    /// List open tasks in one channel or in a subtree ending in `/`.
    pub async fn tasks(&self, channel: &str) -> Result<TaskPage> {
        self.tasks_with(TaskQuery::new(channel)).await
    }

    /// List tasks with state, assignment, label and pagination filters.
    pub async fn tasks_with(&self, query: TaskQuery) -> Result<TaskPage> {
        Ok(serde_json::from_value(self.get(&query.path()).await?)?)
    }

    /// Claim a specific task for the board's default lease.
    pub async fn claim(&self, id: &str) -> Result<ClaimHandle> {
        self.claim_with(id, ClaimOptions::default()).await
    }

    /// Claim a specific task with a lease or a caller-supplied token.
    pub async fn claim_with(&self, id: &str, options: ClaimOptions) -> Result<ClaimHandle> {
        let mut body = json!({});
        options.apply(&mut body);
        let response = self
            .send(&format!("/tasks/{}/claim", part(id)), body)
            .await?;
        ClaimHandle::from_reply(self, response)
    }

    /// Atomically take the next ready task. An empty queue returns `Ok(None)`.
    pub async fn claim_ready(&self, channel: &str) -> Result<Option<ClaimHandle>> {
        self.claim_ready_with(channel, ClaimOptions::default())
            .await
    }

    /// Claim a matching task, preferring tasks assigned directly to this profile.
    /// A trailing slash selects a subtree. A long wait is split into bounded polls.
    pub async fn claim_ready_with(
        &self,
        channel: &str,
        options: ClaimOptions,
    ) -> Result<Option<ClaimHandle>> {
        let response = board_client::poll_claim(options.queue_body(channel), |body| async move {
            self.send("/tasks/claim", body)
                .await
                .map_err(anyhow::Error::new)
        })
        .await?;
        if response.get("task").is_some_and(Value::is_null) {
            return Ok(None);
        }
        ClaimHandle::from_reply(self, response).map(Some)
    }

    /// Revalidate a saved proof by renewing it on the same board.
    pub async fn resume_claim(
        &self,
        mut proof: ClaimProof,
        lease: Duration,
    ) -> Result<ClaimHandle> {
        let message = proof.renew(self, lease).await?;
        Ok(ClaimHandle {
            client: self.clone(),
            message,
            proof,
        })
    }

    async fn change_task(&self, id: &str, action: &str, body: Value) -> Result<Message> {
        task_message(
            self.send(&format!("/tasks/{}/{action}", part(id)), body)
                .await?,
        )
    }

    /// Assign to a profile of the owner, or unassign with `None`.
    pub async fn assign_task(&self, id: &str, actor: Option<&str>) -> Result<Message> {
        self.change_task(id, "assign", json!({"for":actor})).await
    }

    /// Replace prerequisites. Use an empty slice to clear them.
    pub async fn set_task_needs(&self, id: &str, needs: &[&str]) -> Result<Message> {
        self.change_task(id, "needs", json!({"needs":needs})).await
    }

    /// Block an unclaimed task until a person intervenes.
    pub async fn block_task(&self, id: &str, reason: &str) -> Result<Message> {
        self.change_task(id, "block", json!({"reason":reason}))
            .await
    }

    /// Lift a hold and re-evaluate the task's prerequisites.
    pub async fn unblock_task(&self, id: &str) -> Result<Message> {
        self.change_task(id, "unblock", json!({})).await
    }

    /// Reopen a failed task.
    pub async fn reopen_task(&self, id: &str) -> Result<Message> {
        self.change_task(id, "reopen", json!({})).await
    }

    /// Request a new attempt on this same task after reviewing a completed epoch.
    /// Stale epochs cannot invalidate a newer completion.
    pub async fn revise_task(&self, id: &str, epoch: u64, reason: &str) -> Result<Message> {
        self.change_task(id, "revise", json!({"epoch":epoch,"reason":reason}))
            .await
    }

    /// Cancel an unfinished task and end any claim.
    pub async fn cancel_task(&self, id: &str, reason: &str) -> Result<Message> {
        self.change_task(id, "cancel", json!({"reason":reason}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_options_use_the_protocols_field_names() {
        let draft = NewTask::new("work", "ship");
        assert_eq!(json!(draft), json!({"channel":"work","text":"ship"}));
        let file = Attachment {
            id: "f".into(),
            ..Default::default()
        };
        let draft = draft
            .id("key")
            .needs(["3", "8"])
            .assigned_to("local:user:ada+qa")
            .label("phase", "build")
            .no_sync(true)
            .attachment(&file)
            .attachment_id("g");
        assert_eq!(
            json!(draft),
            json!({
                "channel":"work", "text":"ship", "id":"key", "needs":["3","8"],
                "for":"local:user:ada+qa", "labels":{"phase":"build"},
                "noSync":true,"attachments":["f","g"]
            })
        );
    }

    #[test]
    fn listing_encodes_profiles_and_keeps_repeated_label_filters() {
        let query = TaskQuery::new("jobs/")
            .state(TaskState::Waiting)
            .assigned_to("local:user:a+worker")
            .label("tag", "x&y")
            .has_label("phase")
            .after("32")
            .limit(2);
        let path = query.path();
        let query = path.strip_prefix("/tasks?").unwrap();
        let fields = url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>();
        let values = |name: &str| {
            fields
                .iter()
                .filter(|(k, _)| k == name)
                .map(|(_, v)| v.as_ref())
                .collect::<Vec<_>>()
        };
        assert_eq!(values("channel"), ["jobs/"]);
        assert_eq!(values("for"), ["local:user:a+worker"]);
        assert_eq!(values("label"), ["tag=x&y", "phase"]);
        assert_eq!(values("state"), ["waiting"]);
        assert_eq!(values("after"), ["32"]);
        assert_eq!(values("limit"), ["2"]);
        assert_eq!(TaskQuery::default().path(), "/tasks");
    }

    #[test]
    fn queue_filters_apply_only_to_queue_requests() {
        let options = ClaimOptions::default()
            .label("lang", "zh")
            .from_owner("local:user:ada")
            .lease(Duration::from_secs(90))
            .wait(Duration::from_millis(125));
        assert_eq!(
            options.queue_body("jobs/"),
            json!({
                "channel":"jobs/","label":{"lang":"zh"},"from":["local:user:ada"],"lease":90.0,"wait":0.125
            })
        );
        let mut id_body = json!({});
        options.apply(&mut id_body);
        assert_eq!(id_body, json!({"lease":90.0}));
        assert_eq!(
            ClaimOptions::default().queue_body("jobs"),
            json!({"channel":"jobs"})
        );
    }

    #[test]
    fn the_secret_is_excluded_from_debug_and_public_messages() -> Result<()> {
        let token = "X".repeat(43);
        let options = ClaimOptions::default().token(&token);
        let client = Client::new("http://127.0.0.1/api/board", None)?;
        let handle = ClaimHandle::from_reply(
            &client,
            json!({
                "task":{"id":"7","task":{"state":"claimed","epoch":2}},
                "mentions":[{"written":"@ada"}],
                "claim":{"epoch":2,"until":"2030-01-01T00:00:00Z","token":token}
            }),
        )?;
        assert_eq!(handle.epoch(), 2);
        assert_eq!(handle.message().rest["mentions"][0]["written"], "@ada");
        assert!(!serde_json::to_string(handle.message())?.contains(&token));
        let debug = format!("{handle:?} {:?} {options:?}", handle.proof());
        assert!(!debug.contains(&token));
        let stored: ClaimProof = serde_json::from_value(json!(handle.proof()))?;
        assert_eq!(stored.token, token);
        assert_eq!(stored.id, handle.id());
        assert_eq!(stored.until, handle.until());
        Ok(())
    }

    #[cfg(feature = "local")]
    #[tokio::test]
    async fn two_workers_can_resume_one_claim_and_unlock_its_dependent() -> Result<()> {
        let board = Client::memory();
        let first = board.create_task("work", "build").await?;
        let second = board
            .create_task_with(NewTask::new("work", "test").needs([&first.id]))
            .await?;
        let one = board.as_profile("one");
        let two = board.as_profile("two");
        let (a, b) = tokio::join!(one.claim_ready("work"), two.claim_ready("work"));
        let (winner, held) = match (a?, b?) {
            (Some(handle), None) => (one, handle),
            (None, Some(handle)) => (two, handle),
            _ => panic!("exactly one worker should hold the prerequisite"),
        };
        assert_eq!(held.id(), first.id);
        let saved: ClaimProof = serde_json::from_value(json!(held.proof()))?;
        let mut restored = winner.resume_claim(saved, Duration::from_secs(60)).await?;
        assert_eq!(held.epoch(), restored.epoch());
        restored.renew(Duration::from_secs(120)).await?;
        assert_eq!(
            restored.until(),
            restored
                .message()
                .task
                .as_ref()
                .unwrap()
                .claim
                .as_ref()
                .unwrap()
                .until
        );
        let result = restored.complete("built").await?;
        assert_eq!(result.task.unwrap().state, TaskState::Completed);
        assert_eq!(held.release().await.unwrap_err().code(), Some("claim_lost"));
        let next = board
            .claim_ready("work")
            .await?
            .expect("dependent is ready");
        assert_eq!(next.id(), second.id);
        next.release().await?;
        Ok(())
    }
}
