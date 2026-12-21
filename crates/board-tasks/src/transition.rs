//! Apply validated transitions and emit the matching post-transition snapshot.
//! The wire payload is built from the fields that were actually committed.
use super::*;
use board_core::EventKind;

/// A task mutation. Only claiming or renewing may set a lease deadline.
pub(super) enum Transition {
    Created,
    Ready,
    Claimed { claim: Claim, lease: Lease },
    Renewed { until: String, deadline: i64 },
    Released,
    Expired,
    Completed(Option<String>),
    Failed(String),
    Blocked(Hold),
    Unblocked,
    Reopened { ready: bool },
    Revised(String),
    Invalidated { hold: bool },
    Assigned(Option<String>),
    NeedsChanged(Vec<String>),
    Canceled(String),
}

pub(super) fn initial_state(needs: &[String]) -> TaskState {
    if needs.is_empty() {
        TaskState::Ready
    } else {
        TaskState::Waiting
    }
}

/// Only a committed transition records its writer. The two automatic
/// transitions (ready and expired) have no writer.
pub(super) fn change(s: &mut State, id: &str, transition: Transition, actor: Option<&Request>) {
    if let Some(r) = actor {
        s.seen(r);
    }
    let by = actor.map(|r| &r.by);
    let m = s.messages.get_mut(id).expect("task root");
    let t = m.task.as_mut().expect("validated task");
    let records = &mut s.extra.tasks;
    let (kind, mut payload) = match transition {
        Transition::Created => (
            EventKind::TaskCreated,
            json!({"needs":t.needs,"for":t.assignee}),
        ),
        Transition::Ready => {
            t.state = TaskState::Ready;
            (EventKind::TaskReady, json!({"for":t.assignee}))
        }
        Transition::Claimed { claim, lease } => {
            t.state = TaskState::Claimed;
            t.epoch = lease.epoch;
            let payload = json!({"epoch":t.epoch,"until":claim.until});
            t.claim = Some(claim);
            records.set_lease(id, lease);
            (EventKind::TaskClaimed, payload)
        }
        Transition::Renewed { until, deadline } => {
            records.leases.get_mut(id).expect("verified lease").until = deadline;
            let payload = json!({"epoch":t.epoch,"until":until});
            t.claim.as_mut().expect("verified claim").until = until;
            (EventKind::TaskRenewed, payload)
        }
        Transition::Released => {
            t.state = TaskState::Ready;
            (EventKind::TaskReleased, json!({"epoch":t.epoch}))
        }
        Transition::Expired => {
            t.state = TaskState::Ready;
            (EventKind::TaskExpired, json!({"epoch":t.epoch}))
        }
        Transition::Completed(result) => {
            t.state = TaskState::Completed;
            t.result = result;
            t.revision_reason = None;
            t.retry_reason = None;
            (
                EventKind::TaskCompleted,
                json!({"epoch":t.epoch,"result":t.result}),
            )
        }
        Transition::Failed(reason) => {
            t.state = TaskState::Failed;
            t.reason = Some(reason);
            (
                EventKind::TaskFailed,
                json!({"epoch":t.epoch,"reason":t.reason}),
            )
        }
        Transition::Blocked(hold) => {
            t.state = TaskState::Blocked;
            let payload = json!(hold);
            t.blocked = Some(hold);
            (EventKind::TaskBlocked, payload)
        }
        Transition::Unblocked => {
            t.state = initial_state(&t.needs);
            t.retry_reason = t.blocked.take().map(|hold| hold.reason);
            (EventKind::TaskUnblocked, json!({"reason":t.retry_reason}))
        }
        Transition::Reopened { ready } => {
            t.state = if ready {
                TaskState::Ready
            } else {
                TaskState::Waiting
            };
            t.retry_reason = t.reason.take();
            (EventKind::TaskReopened, json!({"reason":t.retry_reason}))
        }
        Transition::Revised(reason) => {
            t.state = TaskState::Ready;
            t.revision_reason = Some(reason);
            (
                EventKind::TaskRevised,
                json!({"epoch":t.epoch,"reason":t.revision_reason,"previousResult":t.result.take()}),
            )
        }
        Transition::Invalidated { hold } => {
            // Do not disclose the prerequisite's text or feedback in another channel.
            let reason = "A prerequisite was sent back for revision. Revalidate the updated work.";
            if m.deleted {
                // Deleted completions can still be prerequisites. Invalidate
                // them without ever putting a tombstone back on the queue.
                t.state = TaskState::Canceled;
                t.reason = Some("deleted".into());
            } else if hold {
                t.state = TaskState::Blocked;
                t.blocked = Some(Hold {
                    kind: Some("revalidation".into()),
                    reason: "A prerequisite changed. Check for side effects before retrying."
                        .into(),
                    ..Default::default()
                });
            } else {
                t.state = TaskState::Waiting;
            }
            t.revision_reason.get_or_insert_with(|| reason.into());
            (
                EventKind::TaskInvalidated,
                json!({"epoch":t.epoch,"reason":reason,"previousResult":t.result.take()}),
            )
        }
        Transition::Assigned(assignee) => {
            t.assignee = assignee;
            t.assigned_by = by.cloned();
            (EventKind::TaskAssigned, json!({"for":t.assignee}))
        }
        Transition::NeedsChanged(needs) => {
            if t.state != TaskState::Blocked {
                t.state = initial_state(&needs);
            }
            t.needs_by = if needs.is_empty() { None } else { by.cloned() };
            t.needs = needs;
            (EventKind::TaskNeedsChanged, json!({"needs":t.needs}))
        }
        Transition::Canceled(reason) => {
            t.state = TaskState::Canceled;
            t.reason = Some(reason);
            t.blocked = None;
            (EventKind::TaskCanceled, json!({"reason":t.reason}))
        }
    };
    if t.state != TaskState::Claimed {
        t.claim = None;
        records.remove_lease(id);
    }
    if !m.deleted {
        m.labels.insert("board.task".into(), t.state.to_string());
    }
    // Changes to task metadata do not advance the text-edit revision.
    m.version = s.seq + 1;
    payload["id"] = json!(id);
    payload["thread"] = json!(m.thread);
    if let Some(by) = by {
        payload["by"] = json!(by);
    }
    s.emit(kind, payload, by);
}
