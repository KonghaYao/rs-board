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
    Reopened,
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
            t.blocked = None;
            (EventKind::TaskUnblocked, json!({}))
        }
        Transition::Reopened => {
            t.state = TaskState::Ready;
            t.reason = None;
            (EventKind::TaskReopened, json!({}))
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
