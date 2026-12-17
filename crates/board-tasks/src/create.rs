use super::*;

fn idempotency_key<'a>(b: &'a Value, r: &Request) -> Result<Option<&'a str>> {
    let Some(v) = b.get("id") else {
        return Ok(None);
    };
    let id = str_of(v);
    if id.is_empty() || id.encode_utf16().count() > 200 || id.contains('\0') {
        return Err(bad("id: expected a non-empty ID of at most 200 characters"));
    }
    if id.starts_with("sync:") {
        return Err(bad(
            "id: sync:… IDs are what sync imports, under the principal that imports them",
        ));
    }
    if id.starts_with("key:")
        && !id
            .strip_prefix(&format!("key:{}:", r.principal()))
            .is_some_and(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            })
    {
        return Err(bad(format!(
            "id: key:… IDs derive from a client's key, and this token's are key:{}:…",
            r.principal()
        )));
    }
    if uuid::Uuid::parse_str(id).is_ok_and(|u| {
        u.get_version_num() == 8 && u.get_variant() == uuid::Variant::RFC4122 && u.to_string() == id
    }) {
        return Err(bad(
            "id: UUIDv8s are the board's own, for the writes it makes itself",
        ));
    }
    Ok(Some(id))
}

fn check_root(b: &Value, batched: bool) -> Result<()> {
    if !b.is_object()
        || (batched && !b["text"].is_string())
        || b.get("text").is_some_and(|v| !v.is_string())
    {
        return Err(bad("text: expected a string"));
    }
    if b.get("attachments").is_some_and(|a| !a.is_array())
        || b.get("labels").is_some_and(|v| !v.is_object())
        || b.get("noSync").is_some_and(|v| !v.is_boolean())
    {
        return Err(bad("invalid labels, attachments or noSync"));
    }
    let count = b["attachments"].as_array().map_or(0, Vec::len);
    if count > 10 {
        return Err(bad("attachments: a message carries at most 10"));
    }
    let text = str_of(&b["text"]);
    if text.trim().is_empty() && count == 0 {
        return Err(bad("message text is empty"));
    }
    if text.contains('\0') {
        return Err(bad("message text has a NUL character or a lone surrogate"));
    }
    if text.encode_utf16().count() > 10000 {
        return Err(Error::new(400,"text_too_long","message text is at most 10,000 characters")
            .with(json!({"hint":"Put the long part in a file and attach it to a message, with a short summary as the text."})));
    }
    Ok(())
}

/// Only post fields cross into the messages module. In particular its deduplication
/// records, event payloads and diagnostics must never see any lease token.
fn root_request(r: &Request, channel: &str, b: &Value, id: Option<&str>) -> Request {
    let mut body = json!({"channel":channel,"text":str_of(&b["text"])});
    if let Some(key) = id {
        body["id"] = json!(key);
    }
    for k in ["labels", "attachments", "noSync"] {
        if let Some(v) = b.get(k) {
            body[k] = v.clone();
        }
    }
    let mut request = Request::new("POST", "/messages");
    request.headers = r.headers.clone();
    request.by = r.by.clone();
    request.admin = r.admin;
    request.body = body;
    request
}

fn post(s: &mut State, request: &Request, mentions: &mut Vec<Value>) -> Result<String> {
    let (posted, names) = board_messages::post_with_mentions(s, request)?;
    for m in names {
        if !mentions.iter().any(|v| v["written"] == m["written"]) {
            mentions.push(m);
        }
    }
    Ok(posted.id)
}

fn make_task(
    s: &mut State,
    r: &Request,
    id: &str,
    assignee: Option<String>,
    needs: Vec<String>,
    readied: bool,
) {
    let task = Task {
        state: transition::initial_state(&needs),
        owner: r.principal().to_owned(),
        by: r.actor().to_owned(),
        assignee,
        assigned_by: Some(r.by.clone()),
        needs_by: (!needs.is_empty()).then(|| r.by.clone()),
        needs,
        ..Default::default()
    };
    s.messages.get_mut(id).expect("posted root").task = Some(task);
    change(s, id, Transition::Created, Some(r));
    if readied {
        change(s, id, Transition::Ready, None);
    }
}

pub(super) fn one(s: &mut State, r: &Request) -> Result<Value> {
    let b = &r.body;
    let re = b.get("re").map(str_of);
    let channel = b.get("channel").map(str_of);
    if re.is_some() == channel.is_some() {
        return Err(bad(
            "a task needs `channel` and `text` for a new thread, or `re` for a thread that's there",
        ));
    }
    let want_claim = b["claim"] == true;
    if b.get("claim").is_some_and(|v| !v.is_boolean()) {
        return Err(bad("claim: expected a boolean"));
    }
    if !want_claim && (b.get("lease").is_some() || b.get("token").is_some()) {
        return Err(bad("lease and token go with claim"));
    }
    leases::lease_ms(b)?;
    let supplied = leases::supplied(b)?;
    let key = idempotency_key(b, r)?;
    let assigned = assignee(r.principal(), &b["for"])?;
    let mut mentions = vec![];
    if let Some(re) = re {
        if re.is_empty()
            || re.len() > 128
            || ["text", "labels", "noSync", "attachments", "id"]
                .iter()
                .any(|&k| b.get(k).is_some())
        {
            return Err(bad("`re` makes a task of a thread as it is"));
        }
        let root = readable(s, r, re)?;
        require(s, r, &root.channel, "label")?;
        if let Some(parent) = &root.re {
            return Err(bad(format!(
                "#{re} is a reply: a task is a thread, so name its root, #{}",
                parent
            )));
        }
        if root.deleted {
            return Err(Error::new(400, "message_deleted", "message was deleted"));
        }
        if root.task.is_some() {
            return Err(conflict(
                "already_a_task",
                format!("#{re} is a task already"),
            ));
        }
    } else {
        let channel = channel.unwrap();
        check_root(b, false)?;
        require(s, r, channel, "post")?;
        if want_claim || b["labels"].as_object().is_some_and(|o| !o.is_empty()) {
            require(s, r, channel, "label")?;
        }
        if let Some(key) = key {
            if let Some(stored) = s.extra.tasks.posts.get(key) {
                if stored.by != r.by {
                    return Err(duplicate());
                }
                let original = &stored.original;
                let id = &original.id;
                let current = replay(s, r, original)
                    .filter(|m| m.channel == channel)
                    .ok_or_else(duplicate)?;
                let mut answer = json!({"task":current});
                if let Some(claim) = supplied.and_then(|token| leases::existing(s, id, token)) {
                    answer["claim"] = claim;
                }
                return Ok(answer);
            }
            if !s.extra.messages["posts"][key].is_null() {
                return Err(duplicate());
            }
        }
    }
    let deps = needs(s, r, b, re, false)?;
    let done = completed(s, &deps);
    if want_claim {
        let (subject, why) = match re {
            Some(id) => (format!("#{id}"), "it wasn't made a task"),
            None => ("the task".to_owned(), "nothing was made"),
        };
        if !done {
            return Err(conflict(
                "task_waiting",
                format!("{subject} would wait for #{}: {why}", deps.join(", #")),
            ));
        }
        if let Some(target) = assigned.as_deref().filter(|who| *who != r.actor()) {
            return Err(conflict(
                "task_assigned",
                format!("{subject} would be assigned to {target}: {why}"),
            ));
        }
    }
    let id = if let Some(id) = re {
        s.seen(r);
        id.to_owned()
    } else {
        let request = root_request(r, channel.unwrap(), b, key);
        board_messages::prepare(s, &request, false, false)?;
        s.seen(r);
        let before = s.seq;
        let id = post(s, &request, &mut mentions)?;
        if index(&id).unwrap_or(0) <= before {
            return Err(duplicate());
        }
        id
    };
    let readied = !deps.is_empty() && done;
    make_task(s, r, &id, assigned, deps, readied);
    let mut answer = if want_claim {
        leases::claim(s, r, &id)?
    } else {
        json!({"task":s.messages[&id]})
    };
    if let Some(key) = key {
        let original = &s.messages[&id];
        s.extra.tasks.posts.insert(
            key.to_owned(),
            TaskPost {
                by: r.by.clone(),
                original: original.clone(),
                ..Default::default()
            },
        );
        if original.blind == Some(true) {
            s.extra.messages["posts"][key]["initial"] = answer["task"].clone();
        }
    }
    if !mentions.is_empty() {
        answer["mentions"] = json!(mentions);
    }
    Ok(answer)
}

/// A write-only sender gets back its own snapshot. Returning a later edit or
/// somebody else's claim here would disclose a message outside its read access.
fn replay<'a>(s: &'a State, r: &Request, original: &'a Message) -> Option<&'a Message> {
    let current = s.messages.get(&original.id)?;
    if allowed(s, r, &current.channel, "read") {
        Some(current)
    } else if original.blind == Some(true) {
        Some(original)
    } else {
        None
    }
}

pub(super) fn landed(s: &State, r: &Request, key: &str, digest: Option<&str>) -> Result<Value> {
    if digest.is_some_and(|d| d.is_empty() || d.encode_utf16().count() > 64) {
        return Err(bad("request: invalid digest"));
    }
    let missing = || {
        Error::new(
            404,
            "batch_not_found",
            format!("no batch of yours has id {key}"),
        )
    };
    let receipt = s.extra.tasks.batches.get(key).ok_or_else(missing)?;
    if receipt.by != r.by {
        return Err(missing());
    }
    let tasks: Vec<_> = receipt
        .original
        .iter()
        .map(|row| replay(s, r, row).ok_or_else(missing))
        .collect::<Result<_>>()?;
    if digest.is_some_and(|d| receipt.digest != d) {
        return Err(duplicate());
    }
    Ok(json!({"tasks":tasks}))
}

fn batch_error(at: usize, mut error: Error) -> Error {
    if error.code == "invalid_request" {
        error.message = format!("tasks.{at}.{}", error.message);
    }
    error
}

pub(super) fn batch(s: &mut State, r: &Request) -> Result<Value> {
    let b = &r.body;
    let channel = b["channel"]
        .as_str()
        .ok_or_else(|| bad("channel is required"))?;
    let rows = b["tasks"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| bad("tasks: expected at least one task"))?;
    if rows.len() > MAX_BATCH {
        return Err(Error::new(
            400,
            "batch_too_large",
            format!(
                "a batch makes {MAX_BATCH} tasks at most, and this one has {}: send it in parts",
                rows.len()
            ),
        ));
    }
    let key = idempotency_key(b, r)?;
    let digest = match b.get("request") {
        Some(v)
            if v.as_str()
                .is_some_and(|d| !d.is_empty() && d.encode_utf16().count() <= 64) =>
        {
            str_of(v).to_owned()
        }
        Some(_) => return Err(bad("request: invalid digest")),
        None => batch::digest(channel, rows),
    };
    if let Some(id) = key
        && s.extra.tasks.batches.contains_key(id)
    {
        return landed(s, r, id, Some(&digest)).map_err(|_| duplicate());
    }
    require(s, r, channel, "post")?;
    let mut assignments = Vec::with_capacity(rows.len());
    for (n, row) in rows.iter().enumerate() {
        check_root(row, true).map_err(|e| batch_error(n, e))?;
        if let Some(v) = row.get("key") {
            let name = str_of(v);
            if name.is_empty() || name.encode_utf16().count() > 64 || name.contains('\0') {
                return Err(bad(format!(
                    "tasks.{n}.key: a task's key is at most 64 characters"
                )));
            }
        }
        if row["labels"].as_object().is_some_and(|o| !o.is_empty()) {
            require(s, r, channel, "label")?;
        }
        assignments.push(assignee(r.principal(), &row["for"])?);
    }
    let inside = batch::plan(rows).map_err(invalid_needs)?;
    let mut posts = Vec::with_capacity(rows.len());
    let mut outside = Vec::with_capacity(rows.len());
    let mut readied = Vec::with_capacity(rows.len());
    for (n, row) in rows.iter().enumerate() {
        let deps = needs(s, r, row, None, true).map_err(|e| batch_error(n, e))?;
        readied.push(inside[n].is_empty() && !deps.is_empty() && completed(s, &deps));
        outside.push(deps);
        let request = root_request(r, channel, row, None);
        board_messages::prepare(s, &request, false, false)?;
        posts.push(request);
    }
    // Allocate in log order. A creation carries one post, one task.created and
    // sometimes a task.ready. Include the actor event before calculating IDs.
    s.seen(r);
    let mut cursor = s.seq + 1;
    let ids: Vec<_> = readied
        .iter()
        .map(|&ready| {
            let id = cursor.to_string();
            cursor += 2 + u64::from(ready);
            id
        })
        .collect();
    let mut tasks = Vec::with_capacity(rows.len());
    let mut mentions = vec![];
    for (n, assigned) in assignments.into_iter().enumerate() {
        let id = post(s, &posts[n], &mut mentions)?;
        if id != ids[n] {
            return Err(Error::new(
                500,
                "internal",
                "batch post position changed during append",
            ));
        }
        outside[n].extend(inside[n].iter().map(|&j| ids[j].clone()));
        make_task(
            s,
            r,
            &id,
            assigned,
            std::mem::take(&mut outside[n]),
            readied[n],
        );
        tasks.push(s.messages[&id].clone());
    }
    let mut answer = json!({"tasks":tasks});
    if let Some(key) = key {
        s.extra.tasks.batches.insert(
            key.to_owned(),
            TaskBatch {
                by: r.by.clone(),
                digest,
                original: tasks,
                ..Default::default()
            },
        );
    }
    if !mentions.is_empty() {
        answer["mentions"] = json!(mentions);
    }
    Ok(answer)
}
