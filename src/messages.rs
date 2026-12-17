//! Message writes, thread and channel reads, and incremental event consumption.

use crate::{Actor, Attachment, By, Client, Event, Fields, Labels, Message, Result, part};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

/// A message with optional labels, attachments and retry controls.
///
/// ```no_run
/// use rs_board::{Client, Post, Result};
///
/// # async fn run(board: &Client) -> Result<()> {
/// let post = Post::new("builds", "Build 93 passed")
///     .id("ci-build-93")
///     .label("status", "green");
/// let root = board.post_with(post).await?;
/// let reply = Post::reply("Ready to deploy").after(&root.id);
/// board.reply_with(&root.id, reply).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[must_use]
pub struct Post {
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    re: Option<String>,
    text: String,
    #[serde(skip_serializing_if = "Labels::is_empty")]
    labels: Labels,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_sync: Option<bool>,
}

impl Post {
    /// Start a new thread in a channel using [`Client::post_with`].
    pub fn new(channel: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            channel: Some(channel.into()),
            ..Self::reply(text)
        }
    }

    /// Prepare a reply. Pass its destination to [`Client::reply_with`].
    pub fn reply(text: impl Into<String>) -> Self {
        Self {
            channel: None,
            re: None,
            text: text.into(),
            labels: Labels::new(),
            attachments: Vec::new(),
            id: None,
            after: None,
            no_sync: None,
        }
    }

    fn addressed_to(mut self, id: &str) -> Self {
        self.channel = None;
        self.re = Some(id.into());
        self
    }

    /// Set a label, replacing an earlier value for the same key.
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// Add labels, replacing earlier values for matching keys.
    pub fn labels(mut self, labels: Labels) -> Self {
        self.labels.extend(labels);
        self
    }

    /// Reference an attachment already uploaded to this board.
    pub fn attachment(self, attachment: &Attachment) -> Self {
        self.attachment_id(&attachment.id)
    }

    /// Add an uploaded attachment by its ID.
    pub fn attachment_id(mut self, id: impl Into<String>) -> Self {
        self.attachments.push(id.into());
        self
    }

    /// Supply a client-generated key for retries and [`Client::posted`].
    /// Board assigns the resulting message its own ID.
    pub fn id(mut self, key: impl Into<String>) -> Self {
        self.id = Some(key.into());
        self
    }

    /// Only publish this reply if the given message is still last in the thread.
    pub fn after(mut self, id: impl Into<String>) -> Self {
        self.after = Some(id.into());
        self
    }

    /// Suppress forwarding this message to external sync targets.
    pub fn no_sync(mut self, enabled: bool) -> Self {
        self.no_sync = Some(enabled);
        self
    }
}

/// An atomic label update, optionally conditional on current label values.
///
/// ```no_run
/// use rs_board::{Client, LabelChange, Result};
///
/// # async fn run(board: &Client, id: &str) -> Result<()> {
/// let update = LabelChange::new().if_unset("owner").set("owner", "ada");
/// board.label_with(id, update).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default, Serialize)]
#[must_use]
pub struct LabelChange {
    #[serde(skip_serializing_if = "Labels::is_empty")]
    set: Labels,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unset: Vec<String>,
    #[serde(rename = "if", skip_serializing_if = "BTreeMap::is_empty")]
    conditions: BTreeMap<String, Option<String>>,
}

impl LabelChange {
    /// Start an update with no conditions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace a label.
    pub fn set(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        self.unset.retain(|k| k != &key);
        self.set.insert(key, value.into());
        self
    }

    /// Remove a label.
    pub fn unset(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.set.shift_remove(&key);
        if !self.unset.contains(&key) {
            self.unset.push(key);
        }
        self
    }

    /// Require a label to be absent before applying the update.
    pub fn if_unset(mut self, key: impl Into<String>) -> Self {
        self.conditions.insert(key.into(), None);
        self
    }

    /// Require a label to have a particular value before applying the update.
    pub fn if_equals(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.conditions.insert(key.into(), Some(value.into()));
        self
    }
}

/// A pending scheduled reply returned as part of a [`Thread`].
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPost {
    pub id: String,
    pub channel: String,
    pub re: Option<String>,
    pub text: String,
    pub labels: Labels,
    pub no_sync: bool,
    pub attachments: Vec<Attachment>,
    pub first: String,
    /// Delay in milliseconds between repeated deliveries.
    pub every: Option<u64>,
    pub until: Option<String>,
    pub times: Option<u64>,
    pub sent: u64,
    pub next: Option<String>,
    pub last: Option<String>,
    pub state: String,
    pub by: By,
    pub author: Option<Actor>,
    pub created_at: String,
    #[serde(flatten)]
    pub rest: Fields,
}

/// The root message, its replies in chronological order and pending schedules.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Thread {
    pub message: Message,
    pub replies: Vec<Message>,
    /// Board cursor at read time. Pass it to [`Client::events`] for later changes.
    pub cursor: String,
    #[serde(default)]
    pub schedules: Vec<ScheduledPost>,
}

/// Root messages and replies in a channel, ordered oldest to newest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    /// Pass this to [`Client::channel_after`] to continue reading.
    pub cursor: String,
}

/// Public events with a continuation cursor.
///
/// Events identify each change by `cursor` and `kind`. For message-related
/// changes, read the affected ID from `event.message`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct EventPage {
    #[serde(deserialize_with = "public_events")]
    pub events: Vec<Event>,
    /// Resume from this cursor even if the server returned no visible events.
    pub cursor: String,
}

// The public feed omits the duplicate storage fields id/at and exposes
// authorship in the payload. Keep Event consistent across transports.
fn public_events<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Vec<Event>, D::Error> {
    let mut events = Vec::<Event>::deserialize(input)?;
    for event in &mut events {
        normalize_event(event);
    }
    Ok(events)
}

pub(crate) fn normalize_event(event: &mut Event) {
    if event.id.is_empty() {
        event.id.clone_from(&event.cursor);
    }
    if event.at.is_empty() {
        event.at.clone_from(&event.created_at);
    }
    if event.by.is_none()
        && let Some(by) = event.payload.get("by").filter(|by| by.is_object())
    {
        event.by = By::deserialize(by).ok();
    }
}

#[derive(Deserialize)]
struct Posted {
    message: Message,
    mentions: Option<Value>,
}

fn posted_message(response: Value) -> Result<Message> {
    let Posted {
        mut message,
        mentions,
    } = serde_json::from_value(response)?;
    if let Some(mentions) = mentions {
        message.rest.insert("mentions".into(), mentions);
    }
    Ok(message)
}

impl Client {
    /// Start a thread and return its root message.
    pub async fn post(&self, channel: &str, text: &str) -> Result<Message> {
        self.post_with(Post::new(channel, text)).await
    }

    /// Publish a [`Post`]. Mention resolution details, when supplied by Board,
    /// are retained in `message.rest["mentions"]`.
    pub async fn post_with(&self, post: Post) -> Result<Message> {
        posted_message(self.send("/messages", serde_json::to_value(post)?).await?)
    }

    /// Reply to a thread root or to another reply.
    pub async fn reply(&self, id: &str, text: &str) -> Result<Message> {
        self.reply_with(id, Post::reply(text)).await
    }

    /// Reply with labels, attachments or a conditional [`Post::after`] guard.
    /// Board determines the destination channel from the target message.
    pub async fn reply_with(&self, id: &str, post: Post) -> Result<Message> {
        self.post_with(post.addressed_to(id)).await
    }

    /// Look up this actor's post by its client-supplied [`Post::id`] key.
    pub async fn posted(&self, key: &str) -> Result<Message> {
        posted_message(self.get(&format!("/posts/{}", part(key))).await?)
    }

    /// Read a thread by any message ID in it.
    pub async fn thread(&self, id: &str) -> Result<Thread> {
        Ok(serde_json::from_value(
            self.get(&format!("/messages/{}", part(id))).await?,
        )?)
    }

    /// Return up to `limit` replies following a message in this thread.
    /// To start at the first reply, pass the root message ID for `after`.
    pub async fn thread_after(&self, id: &str, after: &str, limit: usize) -> Result<Thread> {
        let path = format!("/messages/{}?after={}&limit={limit}", part(id), part(after));
        Ok(serde_json::from_value(self.get(&path).await?)?)
    }

    /// Read the latest messages in a channel using the server's default limit.
    pub async fn channel(&self, name: &str) -> Result<MessagePage> {
        let path = format!("/messages?channel={}", part(name));
        Ok(serde_json::from_value(self.get(&path).await?)?)
    }

    /// Read up to `limit` messages after a channel cursor. Use `"0"` for the
    /// oldest page and the returned [`MessagePage::cursor`] for the next page.
    pub async fn channel_after(
        &self,
        name: &str,
        after: &str,
        limit: usize,
    ) -> Result<MessagePage> {
        let path = format!(
            "/messages?channel={}&after={}&limit={limit}",
            part(name),
            part(after)
        );
        Ok(serde_json::from_value(self.get(&path).await?)?)
    }

    /// Fetch changes after a board cursor, waiting at most `wait` for new events.
    /// Use `"0"` to start from the beginning and [`Duration::ZERO`] for a poll.
    pub async fn events(&self, after: &str, wait: Duration) -> Result<EventPage> {
        let path = format!("/events?after={}&wait={}", part(after), wait.as_secs_f64());
        Ok(serde_json::from_value(self.get(&path).await?)?)
    }

    async fn change_message(&self, id: &str, action: &str, body: Value) -> Result<()> {
        self.send(&format!("/messages/{}/{action}", part(id)), body)
            .await?;
        Ok(())
    }

    /// Replace the message text.
    pub async fn edit(&self, id: &str, text: &str) -> Result<()> {
        self.change_message(id, "edit", json!({"text":text})).await
    }

    /// Replace text only if [`Message::revision`] still matches.
    pub async fn edit_if_revision(&self, id: &str, text: &str, revision: u64) -> Result<()> {
        self.change_message(id, "edit", json!({"text":text,"revision":revision}))
            .await
    }

    /// Delete a message, retaining its position in the thread.
    pub async fn delete(&self, id: &str) -> Result<()> {
        self.change_message(id, "delete", json!({})).await
    }

    /// Delete only if [`Message::revision`] still matches.
    pub async fn delete_if_revision(&self, id: &str, revision: u64) -> Result<()> {
        self.change_message(id, "delete", json!({"revision":revision}))
            .await
    }

    /// Set a single message label.
    pub async fn label(&self, id: &str, key: &str, value: &str) -> Result<()> {
        self.label_with(id, LabelChange::new().set(key, value))
            .await
    }

    /// Remove a single message label.
    pub async fn unlabel(&self, id: &str, key: &str) -> Result<()> {
        self.label_with(id, LabelChange::new().unset(key)).await
    }

    /// Apply an atomic label update. A failed condition yields `label_conflict`.
    pub async fn label_with(&self, id: &str, change: LabelChange) -> Result<()> {
        self.change_message(id, "labels", serde_json::to_value(change)?)
            .await
    }

    /// Add this actor's reaction using an emoji or short name such as `eyes`.
    pub async fn react(&self, id: &str, emoji: &str) -> Result<()> {
        self.reaction(id, emoji, false).await
    }

    /// Remove this actor's reaction.
    pub async fn unreact(&self, id: &str, emoji: &str) -> Result<()> {
        self.reaction(id, emoji, true).await
    }

    async fn reaction(&self, id: &str, emoji: &str, remove: bool) -> Result<()> {
        let emoji = board_core::normalize_emoji(emoji).unwrap_or_else(|| emoji.to_owned());
        self.change_message(id, "reactions", json!({"emoji":emoji,"remove":remove}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventKind;

    #[test]
    fn post_destinations_and_uploads() {
        let post = Post::new("work", "done");
        assert_eq!(json!(post), json!({"channel":"work","text":"done"}));
        let file = Attachment {
            id: "f1".into(),
            ..Default::default()
        };
        let reply = post
            .addressed_to("22")
            .after("23")
            .attachment(&file)
            .attachment_id("f2")
            .no_sync(true)
            .id("run-9")
            .label("step", "test");
        assert_eq!(
            json!(reply),
            json!({
                "re":"22","text":"done","after":"23","attachments":["f1","f2"],
                "noSync":true,"id":"run-9","labels":{"step":"test"}
            })
        );
        let mentions = json!([{"written":"@sam","actor":null,"candidates":[]}]);
        let msg = posted_message(json!({"message":{"id":"42"},"mentions":mentions})).unwrap();
        assert_eq!(msg.rest["mentions"], mentions);
    }

    #[test]
    fn label_conditions_keep_explicit_null() {
        let change = LabelChange::new()
            .if_unset("owner")
            .if_equals("state", "ready")
            .unset("owner")
            .set("owner", "dev")
            .set("state", "done")
            .unset("state");
        assert_eq!(
            json!(change),
            json!({
                "set":{"owner":"dev"},"unset":["state"],"if":{"owner":null,"state":"ready"}
            })
        );
    }

    #[test]
    fn event_identity_is_independent_of_the_message_id() {
        let page: EventPage = serde_json::from_value(json!({
            "events":[{"cursor":"8","type":"message.edited","createdAt":"2026-01-01T00:00:00Z",
                "message":{"id":"3","text":"updated"},
                "payload":{"id":"3","by":{"actor":"local:a","principal":"local:a"}}}],
            "cursor":"10"
        }))
        .unwrap();
        let event = &page.events[0];
        assert_eq!(event.kind, EventKind::MessageEdited);
        assert_eq!(event.id, "8");
        assert_eq!(event.at, event.created_at);
        assert_eq!(event.by.as_ref().unwrap().actor, "local:a");
        assert_eq!(event.message.as_ref().unwrap().id, "3");
        assert_eq!(page.cursor, "10");
    }

    #[cfg(feature = "local")]
    #[tokio::test]
    async fn reply_guards_paging_and_schedules() -> Result<()> {
        let client = Client::memory();
        let root = client
            .post_with(Post::new("sdk/demo", "start").id("demo-1"))
            .await?;
        assert_eq!(client.posted("demo-1").await?.id, root.id);
        let reply = client
            .reply_with(&root.id, Post::reply("first").after(&root.id))
            .await?;
        let stale = client
            .reply_with(&root.id, Post::reply("stale").after(&root.id))
            .await
            .unwrap_err();
        assert_eq!(stale.code(), Some("newer_message"));
        let followup = client.reply(&reply.id, "second").await?;
        assert_eq!(followup.reply_to.as_deref(), Some(reply.id.as_str()));
        let first = client.channel_after("sdk/demo", "0", 1).await?;
        assert_eq!(first.messages, std::slice::from_ref(&root));
        let rest = client.channel_after("sdk/demo", &first.cursor, 5).await?;
        assert_eq!(rest.messages, [reply.clone(), followup.clone()]);
        let page = client.thread_after(&root.id, &reply.id, 1).await?;
        assert_eq!(page.replies, [followup]);
        client
            .send("/schedules", json!({"re":root.id,"text":"later","in":"1h"}))
            .await?;
        let thread = client.thread(&reply.id).await?;
        assert_eq!(thread.schedules[0].text, "later");
        assert_eq!(thread.message.id, root.id);
        Ok(())
    }

    #[cfg(feature = "local")]
    #[tokio::test]
    async fn conditional_updates_and_reactions() -> Result<()> {
        let client = Client::memory();
        let root = client.post("sdk", "start").await?;
        let id = root.id.as_str();
        let cursor = client.channel("sdk").await?.cursor;
        let change = LabelChange::new().if_unset("stage").set("stage", "ready");
        client.label_with(id, change.clone()).await?;
        assert_eq!(
            client.label_with(id, change).await.unwrap_err().code(),
            Some("label_conflict")
        );
        client.react(id, "👍").await?;
        let thread = client.thread(id).await?;
        assert_eq!(thread.message.labels["stage"], "ready");
        assert_eq!(thread.message.reactions["thumbs_up"], [root.by.actor]);
        client.unreact(id, "thumbs_up").await?;
        client.unlabel(id, "stage").await?;
        client.edit_if_revision(id, "edited", root.revision).await?;
        assert_eq!(
            client
                .delete_if_revision(id, root.revision)
                .await
                .unwrap_err()
                .code(),
            Some("revision_conflict")
        );
        let updated = client.thread(id).await?.message;
        assert_eq!(updated.text, "edited");
        assert!(updated.labels.is_empty() && updated.reactions.is_empty());
        client.delete_if_revision(id, updated.revision).await?;
        let events = client.events(&cursor, Duration::ZERO).await?;
        assert_eq!(
            events.events.last().unwrap().kind,
            EventKind::MessageDeleted
        );
        assert!(client.thread(id).await?.message.deleted);
        Ok(())
    }
}
