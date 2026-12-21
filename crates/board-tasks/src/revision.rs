//! Revisit one completion and its downstream evidence in one transaction.
use super::*;

pub(super) fn revise(s: &mut State, r: &Request, id: &str) -> Result<Value> {
    let task = s.messages[id].task.as_ref().expect("validated task");
    let reason = note(&r.body, "reason")?;
    let epoch = r.body["epoch"]
        .as_u64()
        .filter(|&n| (1..=9_007_199_254_740_991).contains(&n))
        .ok_or_else(|| bad("revise requires the completed epoch"))?;
    if epoch != task.epoch {
        return Err(conflict(
            "stale_epoch",
            "the reviewed attempt is no longer current",
        ));
    }
    // A lost acknowledgement may be replayed up to the next claim.
    if task.state == TaskState::Ready && task.revision_reason.as_ref() == Some(&reason) {
        return Ok(json!({"task":s.messages[id]}));
    }
    if task.state != TaskState::Completed || s.messages[id].deleted || !completed(s, &task.needs) {
        return Err(conflict(
            "not_completed",
            "revise requires a completed task and prerequisites",
        ));
    }
    let changes = downstream(s, r, id)?;
    change(s, id, Transition::Revised(reason), Some(r));
    for child in changes {
        let message = &s.messages[&child];
        let state = message.task.as_ref().expect("validated dependent").state;
        let hold = state == TaskState::Completed && !unchanged_validation(s, message);
        if state == TaskState::Claimed {
            leases::expire(s, &child);
        }
        change(s, &child, Transition::Invalidated { hold }, Some(r));
    }
    Ok(json!({"task":s.messages[id]}))
}

/// A relabel or edit after completion cannot turn side-effecting work into
/// a safe auto-retry. Unknown provenance also needs explicit confirmation.
fn unchanged_validation(s: &State, m: &Message) -> bool {
    matches!(
        m.labels.get("kind").map(String::as_str),
        Some("review" | "verification")
    ) && m
        .version
        .checked_sub(1)
        .and_then(|n| s.events.get(n as usize))
        .is_some_and(|event| {
            event.kind == board_core::EventKind::TaskCompleted && event.payload["id"] == m.id
        })
}

/// Verify every change before emitting an event. Only completed nodes can
/// have completed or runnable descendants. Held tasks check needs on retry.
fn downstream(s: &State, r: &Request, id: &str) -> Result<Vec<String>> {
    let mut children = HashMap::new();
    for m in s.messages.values() {
        if let Some(t) = &m.task {
            for dep in &t.needs {
                children
                    .entry(dep.as_str())
                    .or_insert_with(Vec::new)
                    .push((m, t));
            }
        }
    }
    let mut pending = vec![id];
    let mut visited = HashSet::from([id]);
    let mut changes = vec![];
    while let Some(parent) = pending.pop() {
        let Some(next) = children.get_mut(parent) else {
            continue;
        };
        next.sort_unstable_by_key(|(m, _)| index(&m.id));
        for &(m, t) in next.iter() {
            if !matches!(
                t.state,
                TaskState::Completed | TaskState::Ready | TaskState::Claimed
            ) || !visited.insert(m.id.as_str())
            {
                continue;
            }
            if visited.len() > MAX_WALK
                || !allowed(s, r, &m.channel, "read")
                || owns(s, r, m, t).is_err()
            {
                return Err(conflict(
                    "revision_conflict",
                    "cannot safely invalidate all dependent tasks",
                ));
            }
            if t.state == TaskState::Claimed && !leases::lapsed(s, &m.id, t) {
                return Err(conflict(
                    "task_claimed",
                    "a dependent task is still claimed",
                ));
            }
            if t.state == TaskState::Completed {
                pending.push(&m.id);
            }
            changes.push(m.id.clone());
        }
    }
    Ok(changes)
}
