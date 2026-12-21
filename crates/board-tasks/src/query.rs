use super::*;

pub(super) fn in_channel(filter: &str, channel: &str) -> bool {
    if let Some(parent) = filter.strip_suffix('/') {
        channel == parent || channel.starts_with(filter)
    } else {
        channel == filter
    }
}

fn names(s: &State, r: &Request, field: &str, actor: Option<&str>) -> bool {
    let Some(raw) = r.q(field) else {
        return true;
    };
    let Some(target) = actor else {
        return false;
    };
    if field == "by" && raw == "me" {
        return target == r.actor();
    }
    let name = raw.strip_suffix('/').unwrap_or(raw);
    let under = name != raw;
    let matches = |id: &str| {
        if target == id {
            return true;
        }
        if !under {
            return false;
        }
        let Some(suffix) = target.strip_prefix(id) else {
            return false;
        };
        if let Some((_, profile)) = id.split_once('+') {
            !profile.contains(':') && suffix.starts_with('/') && !suffix.contains(':')
        } else {
            suffix.starts_with('+')
        }
    };
    matches(name)
        || s.actors
            .iter()
            .any(|(id, view)| view.handle.eq_ignore_ascii_case(name) && matches(id))
}

fn label_filters(r: &Request) -> Result<Vec<(&str, Option<&str>)>> {
    let Some(input) = r.query.get("label") else {
        return Ok(vec![]);
    };
    let values = input
        .as_array()
        .map_or(std::slice::from_ref(input), Vec::as_slice);
    values
        .iter()
        .map(|v| {
            let raw = str_of(v);
            let (key, wanted) = raw
                .split_once('=')
                .map_or((raw, None), |(k, v)| (k, Some(v)));
            if !valid_kind(key) {
                return Err(bad("label filters look like key, key=value, or key=a|b"));
            }
            Ok((key, wanted))
        })
        .collect()
}

fn activity(summary: &Value) -> &str {
    summary["last"]["createdAt"]
        .as_str()
        .unwrap_or_else(|| str_of(&summary["message"]["createdAt"]))
}

pub(super) fn list(s: &State, r: &Request) -> Result<Value> {
    for name in ["needs", "after"] {
        if let Some(value) = r.q(name)
            && !(1..=128).contains(&value.encode_utf16().count())
        {
            return Err(bad(format!("{name}: invalid message reference")));
        }
    }
    let latest = match r.q("latest") {
        None | Some("0" | "false") => false,
        Some("1" | "true") => true,
        _ => return Err(bad("latest must be true or false")),
    };
    let limit = r
        .q("limit")
        .unwrap_or("50")
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=500).contains(n))
        .ok_or_else(|| bad("limit must be between 1 and 500"))?;
    if latest && r.q("after").is_some() {
        return Err(bad(
            "`latest` reads every task to find the last active: it takes no `after`",
        ));
    }
    let cursor = r.q("after").unwrap_or("0");
    let after = index(cursor).ok_or_else(|| {
        Error::new(
            400,
            "invalid_cursor",
            format!("{cursor} isn't a cursor or a message ID on this board"),
        )
    })?;
    enum Wanted {
        All,
        Open,
        Exact(TaskState),
    }
    let wanted = match r.q("state").unwrap_or("open") {
        "all" => Wanted::All,
        "open" => Wanted::Open,
        name => Wanted::Exact(name.parse().map_err(bad)?),
    };
    let labels = label_filters(r)?;
    let overview = match r.q("overview") {
        None | Some("0" | "false") => false,
        Some("1" | "true") => true,
        _ => return Err(bad("overview must be true or false")),
    };
    let mut counts = std::collections::BTreeMap::from([
        ("total", 0_u64),
        ("waiting", 0),
        ("ready", 0),
        ("claimed", 0),
        ("blocked", 0),
        ("completed", 0),
        ("failed", 0),
        ("canceled", 0),
    ]);
    let mut attention = Vec::new();
    let mut roots: Vec<_> = s
        .messages
        .iter()
        .filter_map(|(id, m)| {
            let n = index(id)?;
            let task = m.task.as_ref()?;
            if (!overview && n <= after)
                || m.deleted
                || r.q("channel").is_some_and(|c| !in_channel(c, &m.channel))
                || !allowed(s, r, &m.channel, "read")
            {
                return None;
            }
            let state = if leases::lapsed(s, id, task) {
                TaskState::Ready
            } else {
                task.state
            };
            if overview {
                *counts.entry("total").or_default() += 1;
                *counts.entry(state.as_str()).or_default() += 1;
                let rank = match state {
                    TaskState::Failed => 3,
                    TaskState::Blocked => 2,
                    TaskState::Claimed => 1,
                    _ => 0,
                };
                if rank != 0 {
                    attention.push((rank, m.version, n, id.as_str()));
                    attention.sort_unstable_by(|a, b| b.cmp(a));
                    attention.truncate(6);
                }
                if n <= after {
                    return None;
                }
            }
            let fits = match wanted {
                Wanted::All => true,
                Wanted::Open => state.is_open(),
                Wanted::Exact(requested) => requested == state,
            };
            if !fits
                || !names(s, r, "owner", Some(&task.owner))
                || !names(s, r, "for", task.assignee.as_deref())
                || !names(s, r, "by", Some(&m.by.actor))
                || r.q("needs")
                    .is_some_and(|d| !task.needs.iter().any(|v| v == d))
                || !labels.iter().all(|&(k, values)| {
                    m.labels.get(k).is_some_and(|got| {
                        values.is_none_or(|choices| choices.split('|').any(|v| got == v))
                    })
                })
            {
                return None;
            }
            Some((n, id))
        })
        .collect();
    roots.sort_unstable_by_key(|&(n, _)| n);
    let cursor = if !latest && roots.len() >= limit {
        roots[limit - 1].0
    } else {
        s.seq.max(after)
    };
    if !latest {
        roots.truncate(limit);
    }
    let ids: Vec<_> = roots.into_iter().map(|(_, id)| id.as_str()).collect();
    let mut tasks = board_messages::summaries(s, &ids);
    if latest {
        tasks.sort_by(|a, b| activity(a).cmp(activity(b)));
        tasks.drain(..tasks.len().saturating_sub(limit));
    }
    let mut page = json!({"tasks":tasks,"cursor":cursor.to_string()});
    if overview {
        page["counts"] = json!(counts);
        let mut replies: HashMap<_, u64> = attention.iter().map(|&(_, _, _, id)| (id, 0)).collect();
        for m in s.messages.values().filter(|m| !m.deleted) {
            if let Some(n) = m.re.as_deref().and_then(|id| replies.get_mut(id)) {
                *n += 1;
            }
        }
        page["attention"] = Value::Array(
            attention
                .into_iter()
                .map(|(_, _, _, id)| {
                    let m = &s.messages[id];
                    let mut view = crate::activity::preview(m);
                    view["task"] = json!(m.task);
                    json!({"message": view, "replies":replies[id]})
                })
                .collect(),
        );
    }
    Ok(page)
}
