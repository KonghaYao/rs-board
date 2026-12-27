use super::*;
use anyhow::{anyhow, bail};
use tokio::time::{Instant, sleep, timeout_at};

pub fn pairs<'a>(values: impl IntoIterator<Item = &'a str>, kind: &str) -> Result<Value> {
    let mut labels = json!({});
    for pair in values {
        let (k, v) = pair
            .split_once('=')
            .filter(|(k, _)| !k.is_empty())
            .with_context(|| if kind=="if"{format!("--if takes key=value, and {pair} isn't one. For a label that mustn't be set, --if-unset key.")}else{format!("Labels look like key=value, and {pair} isn't one.")})?;
        if v.is_empty() && kind != "if" {
            if kind == "label" {
                bail!("{pair} has no value. To remove the label, --unset {k}.")
            }
            bail!("{pair} has no value: a label needs one.")
        }
        labels[k] = json!(v);
    }
    Ok(labels)
}
async fn content(a: &Args) -> Result<String> {
    if let Some(schema) = a.get("schema") {
        ensure!(
            regex::Regex::new("^[a-z][a-z0-9._-]{0,79}@[1-9][0-9]{0,4}$")?.is_match(schema),
            "{schema} doesn't name a schema. One is name@version, like sandbox@1."
        );
    }
    let text = match (a.get("file"), a.arg(1)) {
        (Some(_), Some(_)) => bail!(
            "Can't use --file with text: a message has no title, so its whole text comes from one or the other."
        ),
        (Some(p), None) => read_input(a, p).await?,
        (None, Some("-")) => read_input(a, "-").await?,
        (None, Some(s)) => s.to_owned(),
        (None, None) if a.has("attach") && !a.has("schema") && a.cmd != "tasks" => String::new(),
        (None, None) if a.cmd == "tasks" => bail!(
            "Missing the task's text: pass it, or - to read it from stdin. --file takes a plan of several."
        ),
        _ => {
            bail!("Missing the message's text: pass it, - to read it from stdin, or --file <path>.")
        }
    };
    if let Some(schema) = a.get("schema") {
        let data: Value = serde_json::from_str(&text).map_err(|_| {
            anyhow!("With --schema, the text is {schema}'s JSON, and this isn't JSON.")
        })?;
        ensure!(
            data.is_object(),
            "With --schema, the text is a JSON object, like {{\"id\":\"sbx-123\"}}."
        );
        return Ok(format!(
            "{}json#{schema}\n{}\n{}",
            FENCE,
            serde_json::to_string_pretty(&data)?,
            FENCE
        ));
    }
    Ok(text)
}
const FENCE: &str = "\x60\x60\x60";
pub async fn new_message(a: &Args, api: &Api) -> Result<Value> {
    let target = &a.pos[0];
    let mut body = if a.cmd == "reply" || is_ref(target) {
        json!({"re":id(target)})
    } else {
        json!({"channel":target})
    };
    if let Some(after) = a.get("after") {
        ensure!(
            !body["re"].is_null(),
            "Can't use --after on a new thread. It's for replies: the thread's newest message."
        );
        body["after"] = json!(id(after))
    }
    body["text"] = json!(content(a).await?);
    if a.has("label") {
        body["labels"] = pairs(a.all("label"), "post")?
    }
    if let Some(k) = a.get("idempotency-key") {
        body["id"] = json!(k)
    }
    if a.has("no-sync") {
        body["noSync"] = json!(true)
    }
    api.attach(a, &mut body).await?;
    Ok(body)
}
pub fn written(a: &Args, mut doc: Value, mut line: String) {
    let mut warnings = vec![];
    for mention in items(&doc, "mentions") {
        let actor = &mention["actor"];
        let written = str_at(mention, "written");
        if !actor.is_null() {
            line.push_str(&format!(
                "\nmentioned  {}  @{}",
                render::actor(actor),
                str_at(actor, "handle")
            ));
            continue;
        }
        let candidates = items(mention, "candidates");
        let warning = if candidates.is_empty() {
            json!({"reason":"unknown_mention","message":format!("{written} names no one here: it stays text, and mentions no one.")})
        } else {
            let choices = candidates
                .iter()
                .map(|v| {
                    let h = str_at(v, "handle");
                    if written.trim_start_matches('@').eq_ignore_ascii_case(h)
                        || candidates
                            .iter()
                            .filter(|x| str_at(x, "handle").eq_ignore_ascii_case(h))
                            .count()
                            != 1
                    {
                        format!("@[{}]", str_at(v, "id"))
                    } else {
                        format!("@{h}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" or ");
            json!({"reason":"ambiguous_mention","message":format!("{written} mentions no one here, and stays text: write {choices}.")})
        };
        if !a.has("json") {
            a.warn(render::terminal(str_at(&warning, "message")))
        }
        warnings.push(warning);
    }
    if !warnings.is_empty() {
        doc["warnings"] = json!(warnings)
    }
    a.output(doc, line)
}
fn wears(message: &Value, label: &str) -> bool {
    let (key, values) = label
        .split_once('=')
        .map(|(k, v)| (k, Some(v)))
        .unwrap_or((label, None));
    message["labels"][key]
        .as_str()
        .is_some_and(|s| values.is_none_or(|v| v.split('|').any(|x| x == s)))
}
const FILTERS: &[&str] = &[
    "after", "by", "source", "re", "text", "label", "mentions", "limit", "before", "last", "all",
];
async fn read(a: &Args, api: &Api) -> Result<()> {
    let target = a.arg(0).unwrap_or("");
    let link = target
        .split_once("://")
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
    if link || is_ref(target) {
        for key in ["by", "text", "mentions", "source", "re", "before"] {
            ensure!(
                !a.has(key),
                "Can't use --{key} on one thread. It's read whole: --after, --limit, and --label narrow its replies."
            )
        }
        let mut thread = if link {
            ensure!(
                !a.has("limit"),
                "Can't use --limit with a link. Read the thread by its ID to page its replies."
            );
            api.get("/links", &[("url".into(), target.into())]).await?
        } else {
            let mut q = query(a, &["after", "limit"]);
            q.retain(|(k, v)| k != "after" || is_ref(v));
            api.get(&format!("/messages/{}",component(id(target))),&q).await.map_err(|e|{
                if e.to_string().contains("isn't a message of this thread"){anyhow!("--after {} isn't a message of this thread. On one thread, it takes one of its messages.",a.get("after").unwrap_or(""))}else{e}
            })?
        };
        if link && !thread["replies"].is_array() {
            return Err(outdated("read links"));
        }
        let mut replies = items(&thread, "replies").to_vec();
        if let Some(raw) = a.get("after") {
            let cut = id(raw);
            let root = str_at(&thread["message"], "id");
            if cut != root {
                if let Some(at) = replies.iter().position(|m| m["id"] == cut) {
                    replies.drain(..=at);
                } else if !is_ref(cut) {
                    let display = reference(root);
                    return Err(Fault::new("invalid_arguments", format!("--after {raw} is a cursor, and on one thread --after takes one of its messages: the ID of the last one you read."),2)
                      .next("Read the thread whole",&["vb","read",&display])
                      .next("Wait for what comes after the cursor",&["vb","wait","--re",&display,"--after",cut]).into());
                } else if link {
                    bail!(
                        "--after {raw} isn't a message of this thread. On one thread, it takes one of its messages."
                    )
                }
            }
        }
        let labels = a.all("label");
        replies.retain(|r| {
            labels
                .iter()
                .all(|l| wears(&thread["message"], l) || wears(r, l))
        });
        thread["replies"] = json!(replies);
        if a.has("json") {
            a.line(with_warnings(a, thread))
        } else {
            a.line(render::terminal(
                &render::thread(api, &thread, !a.has("after") && labels.is_empty()).await,
            ))
        }
    } else {
        ensure!(
            !(a.has("before") && a.has("after")),
            "Can't use --before with --after. One pages back, the other reads forward."
        );
        let limit = a.number("limit")?.unwrap_or(50);
        let paged = !target.is_empty()
            && !target.ends_with('/')
            && !["re", "by", "source", "label", "after"]
                .iter()
                .any(|k| a.has(k));
        // A wide or filtered list cannot always page by older. Read one extra
        // row to tell an exact fit from a truncated display. JSON stays raw.
        let peek = !paged && !a.has("json") && !a.has("before") && (1..500).contains(&limit);
        let mut q = query(a, FILTERS);
        if !target.is_empty() {
            q.push(("channel".into(), target.into()))
        }
        if peek {
            q.retain(|(k, _)| k != "limit");
            q.push(("limit".into(), (limit + 1).to_string()));
        }
        let mut page = api.get("/threads", &q).await.map_err(|e| {
            if let Some(f) = e.downcast_ref::<Fault>()
                && f.doc["data"]["error"]["status"] == 404
                && str_at(&f.doc["data"]["error"], "message").starts_with("no route: ")
            {
                outdated("list threads")
            } else {
                e
            }
        })?;
        if !page["threads"].is_array() {
            return Err(outdated("list threads"));
        }
        let n = items(&page, "threads").len() as u64;
        let more = if peek {
            page["older"] = Value::Null;
            n > limit
        } else {
            page["older"].is_string() || (page.get("older").is_none() && n == limit)
        };
        if n > limit && !a.has("json") {
            let rows = page["threads"].as_array_mut().unwrap();
            if a.has("after") {
                rows.truncate(limit as usize)
            } else {
                rows.drain(..(n - limit) as usize);
            }
        }
        if n == 0
            && !target.is_empty()
            && page["more"] != true
            && page["scanned"].as_u64().unwrap_or_default() == 0
        {
            check_channel(api, target).await?
        }
        if a.has("json") {
            a.line(with_warnings(a, page))
        } else {
            a.line(render::terminal(
                &render::summaries(a, &page, more, false, api).await,
            ))
        }
    }
    Ok(())
}

fn outdated(action: &str) -> anyhow::Error {
    Fault::new(
        "board_outdated",
        format!("This board can't {action}. It's older than this CLI."),
        1,
    )
    .into()
}

// Damerau-Levenshtein distance with transposed neighbors costing one edit.
fn distance(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut row = vec![0; b.len() + 1];
    let mut older = row.clone();
    for i in 1..=a.len() {
        row[0] = i;
        for j in 1..=b.len() {
            row[j] = (prev[j] + 1)
                .min(row[j - 1] + 1)
                .min(prev[j - 1] + usize::from(!a[i - 1].eq_ignore_ascii_case(&b[j - 1])));
            if i > 1
                && j > 1
                && a[i - 1].eq_ignore_ascii_case(&b[j - 2])
                && a[i - 2].eq_ignore_ascii_case(&b[j - 1])
            {
                row[j] = row[j].min(older[j - 2] + 1);
            }
        }
        std::mem::swap(&mut older, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    prev[b.len()]
}
pub fn closest_channel(ch: &str, channels: &[String]) -> Option<String> {
    let threshold = if ch.len() >= 6 { 2 } else { 1 };
    if let Some((d, name)) = channels
        .iter()
        .filter(|s| s.len().abs_diff(ch.len()) <= threshold)
        .map(|s| (distance(ch, s), s))
        .min_by_key(|(d, _)| *d)
        && (1..=threshold).contains(&d)
    {
        return Some(name.clone());
    }
    let tail = format!("/{}", ch.trim_matches('/'));
    if tail == "/" {
        return None;
    }
    let suffix = channels
        .iter()
        .filter(|s| s.trim_end_matches('/').ends_with(&tail))
        .map(String::as_str)
        .collect::<Vec<_>>();
    match suffix.len() {
        0 => None,
        1..=3 => Some(suffix.join(" or ")),
        n => Some(format!("{}, or {} more", suffix[..3].join(", "), n - 3)),
    }
}
pub async fn check_channel(api: &Api, ch: &str) -> Result<()> {
    let mut channels = Vec::new();
    let mut q = vec![];
    let prefix = format!("{}/", ch.trim_end_matches('/'));
    loop {
        let page = api.get("/channels", &q).await?;
        for channel in items(&page, "channels") {
            let path = str_at(channel, "path");
            if path == ch || path.starts_with(&prefix) {
                return Ok(());
            }
            channels.push(path.to_owned());
        }
        let Some(next) = page["next"].as_str() else {
            break;
        };
        q = vec![("after".to_owned(), next.to_owned())];
    }
    let piece = ch
        .strip_prefix("msg_")
        .or_else(|| ch.strip_prefix("thr_"))
        .filter(|tail| {
            tail.starts_with(|c: char| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-')
                && !is_ref(ch)
        });
    let mut details = vec![];
    let guess = if let Some(tail) = piece {
        details.push("It looks like a message ID cut short: a whole one is msg_<thread>_<n>, ending in the message's number. Check the full ID.");
        let stem = tail.strip_suffix('_').unwrap_or(tail);
        uuid::Uuid::parse_str(stem)
            .ok()
            .filter(|id| id.to_string() == stem)
            .map(|_| format!("msg_{stem}_1"))
    } else {
        closest_channel(ch, &channels)
    };
    details.push(
        "A channel appears with its first post: one nobody has posted in yet is not there to read.",
    );
    let suggestion = guess
        .map(|s| format!(" Did you mean {s}?"))
        .unwrap_or_default();
    let mut fault = Fault::new(
        "channel_not_found",
        format!("Couldn't find channel {ch}.{suggestion}"),
        1,
    )
    .next("See its channels", &["vb", "channels"]);
    fault.doc["details"] = json!(details);
    Err(fault.into())
}

async fn update(a: &Args, api: &Api) -> Result<()> {
    let msg = id(&a.pos[0]);
    let mut body = json!({});
    if let Some(v) = a.get("if-revision") {
        ensure!(
            (1..=16).contains(&v.len())
                && !v.starts_with('0')
                && v.bytes().all(|b| b.is_ascii_digit()),
            "--if-revision takes the message's revision, a number, and {v} isn't one."
        );
        body["revision"] = json!(v.parse::<u64>()?)
    }
    let (path, outcome) = match a.cmd.as_str() {
        "edit" => {
            body["text"] = json!(content(a).await?);
            ("edit", "edited")
        }
        "delete" => ("delete", "deleted"),
        "react" => {
            body["emoji"] = json!(board_messages::normalize_emoji(&a.pos[1]).with_context(
                || format!(
                    "Unknown emoji {}. Use a short name, like eyes or thumbs_up.",
                    a.pos[1]
                )
            )?);
            if a.has("remove") {
                body["remove"] = json!(true);
                ("reactions", "unreacted")
            } else {
                ("reactions", "reacted")
            }
        }
        "label" => {
            if a.pos.len() < 2 && !a.has("unset") {
                bail!("Missing the labels: k=v to set one, --unset k to remove one.")
            }
            body["set"] = pairs(a.pos.iter().skip(1).map(String::as_str), "label")?;
            body["unset"] = json!(a.all("unset"));
            let mut cond = pairs(a.all("if"), "if")?;
            for k in a.all("if-unset") {
                ensure!(
                    cond.get(k).is_none(),
                    "Can't use --if {k}=… with --if-unset {k}."
                );
                cond[k] = Value::Null;
            }
            if cond != json!({}) {
                body["if"] = cond
            }
            ("labels", "labeled")
        }
        "typing" => {
            let status = a.pos[1..].join(" ");
            if !status.trim().is_empty() {
                body["status"] = json!(status.trim());
            }
            if let Some(s) = a.get("lease") {
                let lease = duration(s, "lease")?;
                ensure!(
                    (1.0..=120.0).contains(&lease.as_secs_f64()),
                    "--lease takes 1s to 2m, and {s} isn't in it."
                );
                ensure!(
                    lease.subsec_nanos() == 0,
                    "--lease takes whole seconds, and {s} isn't."
                );
                body["lease"] = seconds(lease);
            }
            ("typing", "")
        }
        _ => unreachable!(),
    };
    let answer = api
        .post(&format!("/messages/{}/{path}", component(msg)), body)
        .await?;
    if path == "typing" {
        a.output(json!({"targets":answer["targets"]}), "");
        return Ok(());
    }
    let mut doc = json!({"message":{"id":msg},"outcome":outcome});
    if let Some(m) = answer.get("mentions") {
        doc["mentions"] = m.clone()
    }
    written(a, doc, format!("{outcome} {}", reference(msg)));
    Ok(())
}
async fn schedules(a: &Args, api: &Api) -> Result<()> {
    if a.cmd == "schedules" {
        let target = a.arg(0).unwrap_or("");
        let single = regex::Regex::new(r"(?i)^(?:s[0-9]+|sch_\S+)$")?.is_match(target);
        let mut q = query(a, &["all", "channel", "by"]);
        if single {
            q = vec![("all".into(), "true".into())]
        } else if !target.is_empty() {
            q.push(("re".into(), id(target).into()))
        }
        let mut doc = api.get("/schedules", &q).await?;
        if single {
            let s = items(&doc, "schedules")
                .iter()
                .find(|s| str_at(s, "id").eq_ignore_ascii_case(target))
                .ok_or_else(|| {
                    Fault::new(
                        "schedule_not_found",
                        format!("Couldn't find schedule {target}."),
                        1,
                    )
                    .next(
                        "See every schedule, done and canceled ones too",
                        &["vb", "schedules", "--all"],
                    )
                })?;
            doc = json!({"schedules":[s]})
        }
        let schedules = items(&doc, "schedules");
        let text = if schedules.is_empty() {
            if a.has("all") {
                "no schedules".into()
            } else {
                "no pending schedules".into()
            }
        } else {
            schedules
                .iter()
                .map(render::schedule)
                .collect::<Vec<_>>()
                .join("\n")
        };
        a.output(doc, text)
    } else if a.sub == "cancel" {
        let schedule = a.arg(0).context("Missing the schedule ID, like s12.")?;
        ensure!(
            !schedule.is_empty()
                && !schedule.contains('/')
                && !schedule.contains(char::is_whitespace),
            "{schedule} isn't a schedule ID like s12."
        );
        let res = api
            .post(
                &format!("/schedules/{}/cancel", component(schedule)),
                json!({}),
            )
            .await?;
        let canceled = res["canceled"] == true;
        let s = &res["schedule"];
        let target = str_at(s, "id");
        let line = if canceled {
            format!("canceled {target}")
        } else {
            format!("{target} is already {}", str_at(s, "state"))
        };
        a.output(
            json!({"schedule":s,"outcome":if canceled{"canceled"}else{"unchanged"}}),
            line,
        )
    } else {
        ensure!(
            a.has("in") || a.has("at") || a.has("every"),
            "Can't schedule a message without a time: pass --in 1d, --at <time>, or --every 30m."
        );
        let times = a
            .get("times")
            .map(|v| {
                v.parse::<u64>()
                    .ok()
                    .filter(|&n| n > 0)
                    .with_context(|| format!("--times takes a count, and {v} isn't one."))
            })
            .transpose()?;
        let mut body = new_message(a, api).await?;
        a.copy_fields(&mut body, &["in", "every", "for"]);
        for k in ["at", "until"] {
            if let Some(t) = a.get(k) {
                body[k] = json!(instant(t, k)?)
            }
        }
        if let Some(n) = times {
            body["times"] = json!(n)
        }
        let mut doc = api.post("/schedules", body).await?;
        doc["outcome"] = json!("scheduled");
        let line = render::schedule(&doc["schedule"]);
        written(a, doc, line)
    }
    Ok(())
}
async fn live(a: &Args, api: &Api) -> Result<()> {
    let tail = a.cmd == "tail";
    let path = "/events";
    let raw = a.get("timeout").unwrap_or("30m");
    let bound = if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        format!("{raw}s")
    } else {
        raw.to_owned()
    };
    let mut q = query(a, FILTERS);
    q.retain(|(k, _)| k != "after");
    let mut after = a.get("after").map(|s| id(s).to_owned());
    if let Some(target) = a.arg(0) {
        if !tail && !a.has("re") && is_ref(target) {
            let thread = api
                .get(&format!("/messages/{}", component(id(target))), &[])
                .await?;
            q.push(("re".into(), str_at(&thread["message"], "id").into()));
            after.get_or_insert(id(target).into());
        } else {
            q.push(("channel".into(), target.to_owned()))
        }
    }
    let initial = after.clone();
    let deadline = if tail {
        None
    } else {
        Some(
            Instant::now()
                .checked_add(duration(&bound, "timeout")?)
                .context("Timeout outside valid range")?,
        )
    };
    let mut failures = 0u32;
    loop {
        let remaining = deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(25));
        if remaining.is_zero() {
            break;
        }
        let mut params = q.clone();
        let hold = after.is_some();
        if let Some(s) = &after {
            params.push(("after".into(), s.clone()));
            params.retain(|(k, _)| k != "last");
        }
        // A first retrospective read is immediate. It cannot also ask to wait.
        if hold || !a.has("last") {
            params.push((
                "wait".into(),
                if hold {
                    remaining.as_secs_f64().ceil().min(25.).to_string()
                } else {
                    "0".into()
                },
            ));
        }
        let requested = Instant::now();
        let result = if let Some(d) = deadline {
            match timeout_at(d, api.get(path, &params)).await {
                Ok(p) => p,
                Err(_) => break,
            }
        } else {
            api.get(path, &params).await
        };
        let page = match result {
            Ok(v) => v,
            Err(e) => {
                let status = e
                    .downcast_ref::<Fault>()
                    .and_then(|f| f.doc["data"]["error"]["status"].as_u64())
                    .unwrap_or_default();
                let pause = board_client::backoff_delay(failures);
                if (400..500).contains(&status) || status == 501 || remaining <= pause && !tail {
                    return Err(e);
                }
                sleep(pause).await;
                failures = failures.saturating_add(1);
                continue;
            }
        };
        failures = 0;
        let events = items(&page, "events");
        if hold || tail && a.has("last") {
            for event in events {
                let cursor = str_at(event, "cursor");
                let line = render::event(event);
                if tail {
                    a.output(event.clone(), line)
                } else {
                    a.output(
                        with_warnings(a, json!({"event":event})),
                        format!("{line}\nnext: {}", render::rerun(a, "after", cursor)),
                    );
                    return Ok(());
                }
            }
        }
        let next = page["cursor"].as_str().context("Missing event cursor")?;
        let pause = board_client::poll_pause();
        if after.as_deref() == Some(next) && requested.elapsed() < pause {
            sleep(pause.min(remaining)).await
        }
        after = Some(next.into())
    }
    let detail=match initial{
        Some(cursor)=>format!("Nothing came after {cursor}."),
        None=>"wait sees only what arrives after it starts. For what is already there, read, or pass --after <id>.".into(),
    };
    let mut argv = vec!["vb", "read"];
    if let Some(target) = a.get("re").or_else(|| a.arg(0)) {
        argv.push(target)
    }
    let mut fault = Fault::new("timeout", format!("Nothing matched within {bound}."), 1)
        .next("See what is there now", &argv);
    fault.doc["details"] = json!([detail]);
    Err(fault.into())
}

// A bare --mentions means the caller. An unprefixed word after it remains
// positional, so point out how to use the word as a filter.
fn bare_mentions(a: &Args) -> Option<Value> {
    let word = a
        .raw
        .windows(2)
        .take_while(|pair| pair[0] != "--")
        .find_map(|pair| {
            let next = &pair[1];
            (pair[0] == "--mentions"
                && next != "me"
                && !next.starts_with('-')
                && !next.contains('@')
                && next != &a.cmd)
                .then_some(next)
        })?;
    Some(
        json!({"reason":"bare_mentions","message":format!("--mentions {word} means mentions of you, with {word} as a channel or ID: for mentions of {word}, write --mentions @{word}.")}),
    )
}
fn with_warnings(a: &Args, mut doc: Value) -> Value {
    if let Some(warning) = bare_mentions(a) {
        doc["warnings"] = json!([warning])
    }
    doc
}
mod inbox;
use inbox::inbox;
pub async fn dispatch(a: &Args, api: &Api) -> Result<()> {
    let warning = bare_mentions(a);
    if let Some(w) = &warning
        && !a.has("json")
    {
        a.warn(render::terminal(str_at(w, "message")));
    }
    match run(a, api).await {
        Err(e) if warning.is_some() && a.has("json") => {
            let mut fault = as_fault(e);
            fault.doc["warnings"] = json!([warning]);
            Err(fault.into())
        }
        result => result,
    }
}
async fn run(a: &Args, api: &Api) -> Result<()> {
    match a.cmd.as_str() {
        "read" => read(a, api).await?,
        "post" | "reply" => {
            let body = new_message(a, api).await?;
            let mut doc = api.post("/messages", body).await?;
            let line = reference(str_at(&doc["message"], "id"));
            doc["outcome"] = json!("posted");
            written(a, doc, line);
        }
        "schedule" | "schedules" => schedules(a, api).await?,
        "typing" if a.sub == "list" => {
            let mut q = vec![];
            if let Some(ch) = a.arg(0) {
                q.push(("channel".into(), ch.into()))
            }
            let doc = api.get("/typing", &q).await?;
            if !doc["typing"].is_array() {
                return Err(Fault::new(
                    "not_supported",
                    "Can't list who's typing. This board doesn't support it.",
                    1,
                )
                .into());
            }
            a.output(
                json!({"typing":doc["typing"]}),
                render::typing(items(&doc, "typing")),
            )
        }
        "inbox" => inbox(a, api).await?,
        "wait" | "tail" => live(a, api).await?,
        _ => update(a, api).await?,
    }
    Ok(())
}
