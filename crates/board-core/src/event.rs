use crate::kind::wire_kind;
use crate::{Actor, By, Fields, Message};
use serde::{Deserialize, Serialize};
use serde_json::Value;

wire_kind!(EventKind {
    ActorSeen => "actor.seen",
    ChannelCreated => "channel.created",
    ChannelRenamed => "channel.renamed",
    MessagePosted => "message.posted",
    MessageLinked => "message.linked",
    MessageEdited => "message.edited",
    MessageDeleted => "message.deleted",
    MessageSynced => "message.synced",
    MessageFilesSynced => "message.files_synced",
    MessageSyncFailed => "message.sync_failed",
    ReactionAdded => "reaction.added",
    ReactionRemoved => "reaction.removed",
    LabelsChanged => "labels.changed",
    ThreadSynced => "thread.synced",
    TaskCreated => "task.created",
    TaskAssigned => "task.assigned",
    TaskNeedsChanged => "task.needs_changed",
    TaskReady => "task.ready",
    TaskClaimed => "task.claimed",
    TaskRenewed => "task.renewed",
    TaskReleased => "task.released",
    TaskExpired => "task.expired",
    TaskCompleted => "task.completed",
    TaskFailed => "task.failed",
    TaskBlocked => "task.blocked",
    TaskUnblocked => "task.unblocked",
    TaskCanceled => "task.canceled",
    TaskReopened => "task.reopened",
    TaskRevised => "task.revised",
    TaskInvalidated => "task.invalidated",
});
impl EventKind {
    pub fn is_task(&self) -> bool {
        self.as_str().starts_with("task.")
    }
    pub fn is_message(&self) -> bool {
        self.as_str().starts_with("message.")
    }
    pub fn carries_message(&self) -> bool {
        self.is_task()
            || self.is_message()
            || ["reaction.", "labels.", "label.", "thread."]
                .iter()
                .any(|p| self.as_str().starts_with(p))
    }
}
/// The message snapshot captures that event's version. The current message may
/// already be different when a watcher consumes this record.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Event {
    pub id: String,
    pub cursor: String,
    pub at: String,
    pub created_at: String,
    #[serde(rename = "type")]
    pub kind: EventKind,
    pub payload: Value,
    pub by: Option<By>,
    pub actor: Option<Actor>,
    pub message: Option<Message>,
    #[serde(flatten)]
    pub rest: Fields,
}
