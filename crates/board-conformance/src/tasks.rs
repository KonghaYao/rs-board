use super::*;
use chrono::{DateTime, Utc};
use tokio::time::Instant;

fn id(root: &Value) -> Result<&str> {
    let id = root["id"].as_str().context("task id missing")?;
    ensure!((1..=128).contains(&id.len()), "invalid task id length");
    Ok(id)
}

fn proof(response: &Value) -> Result<Value> {
    let claim = &response["claim"];
    ensure!(
        claim["epoch"].is_number() && !text(&claim["token"]).is_empty(),
        "claim must have a token and epoch"
    );
    Ok(json!({"epoch":claim["epoch"], "token":claim["token"]}))
}

fn state(root: &Value, expected: &str) -> Result<()> {
    ensure!(
        root["task"]["state"] == expected,
        "expected state {expected}, got {}",
        root["task"]["state"]
    );
    Ok(())
}

fn body(c: &Ctx, options: Value) -> Value {
    let mut body =
        json!({"channel":c.channel,"text":"conformance: task","labels":c.labels,"noSync":true});
    if let Value::Object(options) = options {
        for (key, value) in options {
            body[key] = value;
        }
    }
    body
}
fn path(t: &str, verb: &str) -> String {
    format!("/tasks/{}/{verb}", enc(t))
}
async fn make(c: &Ctx, options: Value) -> Result<Value> {
    let mut res = c.post("/tasks", body(c, options)).await?;
    id(&res["task"])?;
    Ok(res["task"].take())
}
async fn task(c: &Ctx, options: Value) -> Result<String> {
    Ok(id(&make(c, options).await?)?.to_owned())
}
async fn plain(c: &Ctx) -> Result<String> {
    task(c, json!({})).await
}
async fn write(c: &Ctx, t: &str, verb: &str, b: Value) -> Result<Value> {
    let mut res = c.post(&path(t, verb), b).await?;
    ensure!(id(&res["task"])? == t, "{verb} affected a different task");
    Ok(res["task"].take())
}
async fn refuse(c: &Ctx, t: &str, verb: &str, b: Value, code: &str) -> Result<()> {
    let status = match code {
        "invalid_request" | "invalid_needs" => 400,
        "forbidden" | "task_not_owned" => 403,
        "not_a_task" => 404,
        _ => 409,
    };
    c.expect(&path(t, verb), b, status, code).await
}
async fn claim(c: &Ctx, t: &str) -> Result<Value> {
    let res = c.post(&path(t, "claim"), json!({"lease":60})).await?;
    ensure!(id(&res["task"])? == t);
    proof(&res)
}
async fn finish(c: &Ctx, t: &str, verb: &str) -> Result<Value> {
    let mut b = match verb {
        "cancel" => json!({}),
        _ => claim(c, t).await?,
    };
    if verb != "complete" {
        b["reason"] = json!("conformance: done checking");
    }
    write(c, t, verb, b).await
}
async fn ready(c: &Ctx, t: &str) -> Result<()> {
    let start = Instant::now();
    loop {
        let root = c.read(t).await?;
        if root["task"]["state"] == "ready" {
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "task {t} did not become ready"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

fn filter(c: &Ctx) -> String {
    format!("channel={}&label=conformance={}", enc(&c.channel), c.label)
}
async fn list(c: &Ctx, q: &str) -> Result<Vec<Value>> {
    let mut page = c.get(&format!("/tasks?{q}")).await?;
    Ok(std::mem::take(
        page["tasks"].as_array_mut().context("task list missing")?,
    ))
}
async fn ids(c: &Ctx, q: &str) -> Result<Vec<String>> {
    list(c, q)
        .await?
        .iter()
        .map(|row| id(&row["message"]).map(str::to_owned))
        .collect()
}

async fn as_thread(c: &Ctx) -> Result<()> {
    let r = make(c, json!({})).await?;
    let t = id(&r)?;
    state(&r, "ready")?;
    ensure!(r["task"]["owner"] == c.me["principal"] && r["task"]["by"] == c.me["actor"]);
    ensure!(r["labels"]["board.task"] == "ready");
    let reply = c.reply(t, "conformance: working on it").await?;
    let thread = c.get(&format!("/messages/{}", enc(t))).await?;
    state(&thread["message"], "ready")?;
    ensure!(rows(&thread["replies"]).iter().any(|m| m["id"] == reply));
    let threads = c
        .get(&format!("/threads?{}&label=board.task=ready", filter(c)))
        .await?;
    ensure!(
        rows(&threads["threads"])
            .iter()
            .any(|m| m["message"]["id"] == t)
    );
    let listed = list(c, &filter(c)).await?;
    let entry = listed
        .iter()
        .find(|m| m["message"]["id"] == t)
        .context("missing listed task")?;
    ensure!(entry["replies"] == 1 && entry["last"]["id"] == reply);
    let message = "conformance: a thread to make a task";
    let thread = c.root(message).await?;
    refuse(c, &thread, "claim", json!({}), "not_a_task").await?;
    let adopted = c.post("/tasks", json!({"re":thread})).await?;
    ensure!(adopted["task"]["id"] == thread && adopted["task"]["text"] == message);
    ensure!(c.read(&thread).await?["labels"]["board.task"] == "ready");
    c.expect("/tasks", json!({"re":thread}), 409, "already_a_task")
        .await
}

async fn client_ids(c: &Ctx) -> Result<()> {
    let key = format!("conformance-task-{}", c.label);
    let req = json!({"text":"conformance: a task with an ID","id":key});
    let t = task(c, req.clone()).await?;
    ensure!(task(c, req).await? == t);
    c.post("/messages",json!({"re":t,"text":"conformance: a reply with an ID","noSync":true,"id":format!("{key}-reply")})).await?;
    let m = c
        .post(
            "/messages",
            body(
                c,
                json!({"text":"conformance: a thread with an ID","id":format!("{key}-thread")}),
            ),
        )
        .await?;
    for name in ["reply", "thread"] {
        c.expect("/tasks",body(c,json!({"id":format!("{key}-{name}"),"text":format!("conformance: a task under a {name}'s ID")})),409,"duplicate_id").await?;
    }
    ensure!(c.read(id(&m["message"])?).await?.get("task").is_none());
    let made = list(c, &format!("{}&state=all", filter(c))).await?;
    ensure!(
        made.iter()
            .filter(|r| {
                let msg = text(&r["message"]["text"]);
                msg.contains("with an ID") || msg.contains("'s ID")
            })
            .count()
            == 1
    );
    Ok(())
}

async fn race(c: &Ctx) -> Result<()> {
    let t = plain(c).await?;
    let p = path(&t, "claim");
    let runner = || c.send(&p, json!({"lease":60}));
    let (a, b, d) = tokio::join!(runner(), runner(), runner());
    let mut winner = None;
    for got in [a, b, d] {
        let (status, res) = got?;
        if (200..300).contains(&status) {
            ensure!(
                winner.replace(res).is_none(),
                "more than one concurrent claim won"
            );
        } else {
            ensure!(
                status == 409 && res["error"]["code"] == "task_claimed",
                "unexpected race error {status}"
            );
        }
    }
    let answer = winner.context("no claim landed")?;
    let r = &answer["task"];
    state(r, "claimed")?;
    ensure!(r["labels"]["board.task"] == "claimed" && r["task"]["claim"]["actor"] == c.me["actor"]);
    let mut held = proof(&answer)?;
    ensure!(
        !c.get(&format!("/messages/{}", enc(&t)))
            .await?
            .to_string()
            .contains(text(&held["token"])),
        "claim token visible in thread"
    );
    held["result"] = json!("conformance: done");
    let done = write(c, &t, "complete", held).await?;
    state(&done, "completed")?;
    ensure!(done["task"]["result"] == "conformance: done");
    refuse(c, &t, "claim", json!({}), "task_finished").await
}
fn until(value: &Value) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(text(value))?.timestamp_millis())
}
async fn lease(c: &Ctx) -> Result<()> {
    let t = plain(c).await?;
    let now = || Utc::now().timestamp_millis();
    let before = now();
    let got = c.post(&path(&t, "claim"), json!({"lease":300})).await?;
    let end = until(&got["claim"]["until"])?;
    ensure!(
        (before + 295000..=now() + 305000).contains(&end),
        "expected a 300s lease"
    );
    ensure!(got["task"]["task"]["claim"]["until"] == got["claim"]["until"]);
    let mut held = proof(&got)?;
    held["lease"] = json!(60);
    let before = now();
    let renewed = c.post(&path(&t, "renew"), held).await?;
    ensure!(
        (before + 55000..=now() + 65000).contains(&until(&renewed["until"])?),
        "expected a 60s renewal"
    );
    write(c, &t, "release", proof(&got)?).await?;
    let before = now();
    let fallback = c.post(&path(&t, "claim"), json!({})).await?;
    ensure!(
        until(&fallback["claim"]["until"])? - before >= 295000,
        "default lease must be at least 300s"
    );
    write(c, &t, "release", proof(&fallback)?).await?;
    refuse(c, &t, "claim", json!({"lease":5}), "invalid_request").await
}
async fn fencing(c: &Ctx) -> Result<()> {
    let t = plain(c).await?;
    let first = claim(c, &t).await?;
    let mut wrong = first.clone();
    wrong["token"] = json!(format!("{}x", text(&first["token"])));
    wrong["result"] = json!("not mine");
    refuse(c, &t, "complete", wrong, "claim_lost").await?;
    state(&c.read(&t).await?, "claimed")?;
    state(&write(c, &t, "release", first.clone()).await?, "ready")?;
    refuse(c, &t, "renew", first.clone(), "claim_lost").await?;
    let mut second = claim(c, &t).await?;
    ensure!(second["epoch"] == first["epoch"].as_u64().context("claim epoch missing")? + 1);
    for (op, field) in [("complete", "result"), ("fail", "reason")] {
        let mut old = first.clone();
        old[field] = json!("too late");
        refuse(c, &t, op, old, "claim_lost").await?;
    }
    let r = c.read(&t).await?;
    state(&r, "claimed")?;
    ensure!(r["task"]["epoch"] == second["epoch"] && r["task"].get("result") == Some(&Value::Null));
    second["reason"] = json!("conformance: could not");
    let failed = write(c, &t, "fail", second).await?;
    state(&failed, "failed")?;
    ensure!(failed["task"]["reason"] == "conformance: could not");
    state(&write(c, &t, "reopen", json!({})).await?, "ready")
}
async fn dependencies(c: &Ctx) -> Result<()> {
    let first = plain(c).await?;
    let r = make(c, json!({"needs":[first]})).await?;
    state(&r, "waiting")?;
    ensure!(r["labels"]["board.task"] == "waiting" && r["task"]["needs"] == json!([first]));
    let second = id(&r)?;
    refuse(c, second, "claim", json!({}), "task_waiting").await?;
    finish(c, &first, "fail").await?;
    state(&c.read(second).await?, "waiting")?;
    write(c, &first, "reopen", json!({})).await?;
    finish(c, &first, "complete").await?;
    ready(c, second).await?;
    let dropped = plain(c).await?;
    let stuck = task(c, json!({"needs":[dropped]})).await?;
    let canceled = finish(c, &dropped, "cancel").await?;
    state(&canceled, "canceled")?;
    ensure!(canceled["task"]["reason"] == "conformance: done checking");
    state(&c.read(&stuck).await?, "waiting")?;
    let thread = c.root("conformance: not a task").await?;
    c.expect(
        "/tasks",
        body(c, json!({"needs":[thread]})),
        400,
        "invalid_needs",
    )
    .await?;
    c.expect(
        "/tasks",
        json!({"re":thread,"needs":[thread]}),
        400,
        "invalid_needs",
    )
    .await
}
async fn invalid_deps(c: &Ctx) -> Result<()> {
    let dropped = plain(c).await?;
    finish(c, &dropped, "cancel").await?;
    reject_need(c, &dropped).await?;
    let failed = plain(c).await?;
    finish(c, &failed, "fail").await?;
    let r = make(c, json!({"needs":[failed]})).await?;
    state(&r, "waiting")?;
    ensure!(r["task"]["needs"] == json!([failed]));
    Ok(())
}
async fn reject_need(c: &Ctx, t: &str) -> Result<()> {
    c.expect(
        "/tasks",
        body(c, json!({"needs":[t]})),
        400,
        "invalid_needs",
    )
    .await?;
    let thread = c.root("conformance: a thread with invalid needs").await?;
    c.expect(
        "/tasks",
        json!({"re":thread,"needs":[t]}),
        400,
        "invalid_needs",
    )
    .await?;
    ensure!(c.read(&thread).await?.get("task").is_none());
    Ok(())
}
async fn beside(c: &Ctx, mut options: Value) -> Result<String> {
    let channel = format!("{}/tasks", c.channel);
    options["channel"] = json!(channel);
    match task(c, options).await {
        Err(e) if e.to_string().starts_with("HTTP 403 ") => {
            bail!("skip: this token can't post in {channel}")
        }
        got => got,
    }
}
async fn eventually_list(c: &Ctx, q: &str, want: &[&str]) -> Result<()> {
    let start = Instant::now();
    loop {
        let got = ids(c, q).await?;
        if got == want {
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "expected tasks {want:?}, got {got:?}"
        );
        sleep(Duration::from_millis(100)).await;
    }
}
async fn scopes(c: &Ctx) -> Result<()> {
    let first = plain(c).await?;
    let r = make(c, json!({"needs":[first]})).await?;
    ensure!(r["task"]["needs"] == json!([first]));
    let here = id(&r)?;
    let there = beside(c, json!({"needs":[first]})).await?;
    let q = format!("needs={}", enc(&first));
    eventually_list(c, &q, &[here, &there]).await?;
    let base = &c.channel;
    for (channel, want) in [
        (base.clone(), vec![here]),
        (format!("{base}/tasks"), vec![there.as_str()]),
        (format!("{base}/tasks/"), vec![there.as_str()]),
        (format!("{base}/"), vec![here, there.as_str()]),
    ] {
        ensure!(
            ids(c, &format!("{q}&channel={}", enc(&channel))).await? == want,
            "wrong dependent tasks in {channel}"
        );
    }
    Ok(())
}
async fn latest(c: &Ctx) -> Result<()> {
    let options = json!({"labels":{"conformance":c.label,"conformance-latest":c.label}});
    let a = task(c, options.clone()).await?;
    let b = task(c, options.clone()).await?;
    let d = task(c, options).await?;
    for t in [&b, &d, &a] {
        sleep(Duration::from_millis(20)).await;
        c.reply(t, "conformance: progress").await?;
    }
    let q = format!(
        "{}&label=conformance-latest={}&state=all",
        filter(c),
        c.label
    );
    eventually_list(c, &format!("{q}&latest=1&limit=3"), &[&b, &d, &a]).await?;
    ensure!(ids(c, &format!("{q}&latest=1&limit=2")).await? == [d.as_str(), a.as_str()]);
    ensure!(ids(c, &format!("{q}&limit=2")).await? == [a.as_str(), b.as_str()]);
    let last = list(c, &format!("{q}&latest=1&limit=1")).await?;
    ensure!(
        last.first()
            .is_some_and(|l| l["last"]["text"] == "conformance: progress")
    );
    c.expect(
        &format!(
            "/tasks?channel={}&latest=1&after={}",
            enc(&c.channel),
            enc(&a)
        ),
        Value::Null,
        400,
        "invalid_request",
    )
    .await
}

struct Feed {
    path: String,
    after: String,
    seen: Vec<Value>,
}
impl Feed {
    async fn open(c: &Ctx, only_ready: bool) -> Result<Self> {
        let mut path = format!("/events?{}", filter(c));
        if only_ready {
            path.push_str("&label=board.task=ready")
        }
        let p = c.get(&path).await?;
        Ok(Self {
            path,
            after: p["cursor"]
                .as_str()
                .context("events cursor missing")?
                .to_string(),
            seen: vec![],
        })
    }
    async fn until(&mut self, c: &Ctx, t: &str, event: &str, count: usize) -> Result<()> {
        let start = Instant::now();
        while self
            .seen
            .iter()
            .filter(|v| v["message"]["id"] == t && v["type"] == event)
            .count()
            < count
        {
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "expected {count} {event} events for {t}"
            );
            let p = c
                .get(&format!("{}&after={}&wait=2", self.path, enc(&self.after)))
                .await?;
            self.after = p["cursor"]
                .as_str()
                .context("missing events cursor")?
                .to_owned();
            self.seen.extend_from_slice(rows(&p["events"]));
        }
        Ok(())
    }
    fn changes(&self, t: &str, expected: &[(&str, &str)]) -> Result<()> {
        let got: Vec<_> = self
            .seen
            .iter()
            .filter(|v| v["message"]["id"] == t)
            .filter_map(|v| {
                text(&v["type"])
                    .strip_prefix("task.")
                    .map(|kind| (kind, text(&v["message"]["task"]["state"])))
            })
            .collect();
        ensure!(
            got == expected,
            "unexpected task changes {got:?}, expected {expected:?}"
        );
        Ok(())
    }
}
async fn events(c: &Ctx) -> Result<()> {
    let first = plain(c).await?;
    finish(c, &first, "complete").await?;
    let mut feed = Feed::open(c, false).await?;
    let response = c
        .post(
            "/tasks",
            body(c, json!({"needs":[first],"claim":true,"lease":60})),
        )
        .await?;
    let t = id(&response["task"])?;
    state(&response["task"], "claimed")?;
    let mut b = proof(&response)?;
    b["reason"] = json!("approve?");
    write(c, t, "block", b).await?;
    let alone = plain(c).await?;
    write(c, &alone, "block", json!({"reason":"approve?"})).await?;
    for target in [alone.as_str(), t] {
        state(&write(c, target, "unblock", json!({})).await?, "ready")?;
    }
    feed.until(c, t, "task.ready", 2).await?;
    feed.changes(
        t,
        &[
            ("created", "waiting"),
            ("ready", "ready"),
            ("claimed", "claimed"),
            ("blocked", "blocked"),
            ("unblocked", "waiting"),
            ("ready", "ready"),
        ],
    )?;
    feed.changes(
        &alone,
        &[
            ("created", "ready"),
            ("blocked", "blocked"),
            ("unblocked", "ready"),
        ],
    )
}
async fn change(c: &Ctx, t: &str, needs: &[&str]) -> Result<Value> {
    write(c, t, "needs", json!({"needs":needs})).await
}
async fn changes(c: &Ctx) -> Result<()> {
    let done = plain(c).await?;
    finish(c, &done, "complete").await?;
    let open = plain(c).await?;
    let t = &plain(c).await?;
    let mut feed = Feed::open(c, false).await?;
    let waiting = change(c, t, &[&open]).await?;
    state(&waiting, "waiting")?;
    ensure!(
        waiting["labels"]["board.task"] == "waiting" && waiting["task"]["needs"] == json!([open])
    );
    refuse(c, t, "claim", json!({}), "task_waiting").await?;
    let changed = change(c, t, &[&done]).await?;
    state(&changed, "ready")?;
    ensure!(changed["task"]["needs"] == json!([done]));
    state(&change(c, t, &[&done, &done]).await?, "ready")?;
    change(c, t, &[&open]).await?;
    let alone = change(c, t, &[]).await?;
    state(&alone, "ready")?;
    ensure!(alone["task"]["needs"] == json!([]));
    write(c, t, "block", json!({"reason":"approve?"})).await?;
    state(&change(c, t, &[&done]).await?, "blocked")?;
    state(&write(c, t, "unblock", json!({})).await?, "ready")?;
    feed.until(c, t, "task.ready", 2).await?;
    feed.changes(
        t,
        &[
            ("needs_changed", "waiting"),
            ("needs_changed", "waiting"),
            ("ready", "ready"),
            ("needs_changed", "waiting"),
            ("needs_changed", "ready"),
            ("blocked", "blocked"),
            ("needs_changed", "blocked"),
            ("unblocked", "waiting"),
            ("ready", "ready"),
        ],
    )
}
async fn cycles(c: &Ctx) -> Result<()> {
    let first = plain(c).await?;
    let second = task(c, json!({"needs":[first]})).await?;
    let third = task(c, json!({"needs":[second]})).await?;
    let dropped = plain(c).await?;
    finish(c, &dropped, "cancel").await?;
    let thread = c.root("conformance: not a task").await?;
    for target in [&first, &second, &third, &dropped, &thread] {
        refuse(
            c,
            &first,
            "needs",
            json!({"needs":[target]}),
            "invalid_needs",
        )
        .await?;
    }
    let left = c.read(&first).await?;
    state(&left, "ready")?;
    ensure!(left["task"]["needs"] == json!([]));
    change(c, &second, &[]).await?;
    let moved = change(c, &first, &[&third]).await?;
    state(&moved, "waiting")?;
    ensure!(moved["task"]["needs"] == json!([third]));
    Ok(())
}
async fn frozen(c: &Ctx) -> Result<()> {
    let other = plain(c).await?;
    let t = &plain(c).await?;
    let held = claim(c, t).await?;
    let b = json!({"needs":[other]});
    refuse(c, t, "needs", b.clone(), "task_claimed").await?;
    let r = c.read(t).await?;
    state(&r, "claimed")?;
    ensure!(r["task"]["needs"] == json!([]));
    write(c, t, "release", held).await?;
    state(&change(c, t, &[&other]).await?, "waiting")?;
    change(c, t, &[]).await?;
    for op in ["complete", "fail", "cancel"] {
        let candidate = if op == "complete" {
            t.clone()
        } else {
            plain(c).await?
        };
        finish(c, &candidate, op).await?;
        refuse(c, &candidate, "needs", b.clone(), "task_finished").await?;
    }
    Ok(())
}
async fn matching(c: &Ctx, prefix: &str) -> Result<Vec<String>> {
    list(c, &format!("{}&state=all&limit=500", filter(c)))
        .await?
        .iter()
        .map(|r| &r["message"])
        .filter(|r| text(&r["text"]).starts_with(prefix))
        .map(|r| id(r).map(str::to_owned))
        .collect()
}
fn batch_request(c: &Ctx, mut plan: Vec<Value>) -> Value {
    for row in &mut plan {
        row["labels"] = c.labels.clone();
        row["noSync"] = json!(true);
    }
    json!({"channel":c.channel,"tasks":plan})
}
async fn batch(c: &Ctx) -> Result<()> {
    let done = plain(c).await?;
    finish(c, &done, "complete").await?;
    let open = plain(c).await?;
    let mut request = batch_request(
        c,
        vec![
            json!({"key":"review","text":"conformance: batched, waits for fix","needs":[{"key":"fix"}]}),
            json!({"key":"fix","text":"conformance: batched, waits for nothing"}),
            json!({"text":"conformance: batched, waits for completed","needs":[done]}),
            json!({"text":"conformance: batched, waits for two","needs":[open,{"key":"fix"}]}),
        ],
    );
    request["id"] = json!(format!("conformance-batch-{}", c.label));
    let p = "/tasks/batch";
    let res = c.post(p, request.clone()).await?;
    let made = rows(&res["tasks"]);
    let [review, fix, after, both] = made else {
        bail!("expected four tasks in batch")
    };
    for (r, original) in made.iter().zip(rows(&request["tasks"])) {
        ensure!(r["text"] == original["text"], "batch order mismatch");
    }
    let ids = made.iter().map(id).collect::<Result<Vec<_>>>()?;
    ensure!(ids.iter().collect::<HashSet<_>>().len() == 4);
    state(fix, "ready")?;
    ensure!(fix["task"]["owner"] == c.me["principal"] && fix["labels"]["board.task"] == "ready");
    state(review, "waiting")?;
    ensure!(review["task"]["needs"] == json!([fix["id"]]));
    state(after, "ready")?;
    ensure!(after["task"]["needs"] == json!([done]));
    state(both, "waiting")?;
    let deps = rows(&both["task"]["needs"]);
    ensure!(deps.len() == 2 && deps.contains(&json!(open)) && deps.contains(&fix["id"]));
    state(&c.read(id(review)?).await?, "waiting")?;
    let prefix = "conformance: batched,";
    ensure!(matching(c, prefix).await? == ids);
    let retry = c.post(p, request.clone()).await?;
    ensure!(
        rows(&retry["tasks"])
            .iter()
            .map(id)
            .collect::<Result<Vec<_>>>()?
            == ids
    );
    let mut longer = request.clone();
    longer["tasks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"text":"conformance: batched, one more","labels":c.labels,"noSync":true}));
    c.expect(p, longer, 409, "duplicate_id").await?;
    request["tasks"][1]["text"] = json!("conformance: batched, different");
    c.expect(p, request, 409, "duplicate_id").await?;
    ensure!(matching(c, prefix).await? == ids);
    finish(c, id(fix)?, "complete").await?;
    ready(c, id(review)?).await?;
    state(&c.read(id(both)?).await?, "waiting")
}
async fn atomic(c: &Ctx) -> Result<()> {
    let gone = plain(c).await?;
    finish(c, &gone, "cancel").await?;
    for last in [
        json!([{"needs":[{"key":"nobody"}]}]),
        json!([{"key":"a"}]),
        json!([{"key":"self","needs":[{"key":"self"}]}]),
        json!([{"key":"x","needs":[{"key":"y"}]},{"key":"y","needs":[{"key":"x"}]}]),
        json!([{"needs":[gone]}]),
    ] {
        let mut plan = vec![json!({"key":"a"}), json!({"needs":[{"key":"a"}]})];
        plan.extend_from_slice(rows(&last));
        for (n, row) in plan.iter_mut().enumerate() {
            row["text"] = json!(format!("conformance: never made {n}"));
        }
        c.expect("/tasks/batch", batch_request(c, plan), 400, "invalid_needs")
            .await?;
    }
    ensure!(
        matching(c, "conformance: never made").await?.is_empty(),
        "refused batch left tasks"
    );
    Ok(())
}
async fn hold(c: &Ctx) -> Result<()> {
    let t = &plain(c).await?;
    let reason = json!({"kind":"awaiting_approval","reason":"conformance: approve?"});
    let r = write(c, t, "block", reason.clone()).await?;
    state(&r, "blocked")?;
    ensure!(r["task"]["blocked"] == reason);
    refuse(c, t, "claim", json!({}), "task_blocked").await?;
    state(&write(c, t, "unblock", json!({})).await?, "ready")?;
    let held = claim(c, t).await?;
    refuse(
        c,
        t,
        "block",
        json!({"reason":"without the claim"}),
        "task_claimed",
    )
    .await?;
    let mut block = held.clone();
    block["kind"] = json!("needs_input");
    block["reason"] = json!("which one?");
    state(&write(c, t, "block", block).await?, "blocked")?;
    refuse(c, t, "complete", held, "claim_lost").await?;
    write(c, t, "unblock", json!({})).await?;
    finish(c, t, "cancel").await?;
    refuse(c, t, "claim", json!({}), "task_finished").await?;
    refuse(c, t, "cancel", json!({"reason":"again"}), "task_finished").await
}

async fn assignee(c: &Ctx, name: &str) -> Result<(Ctx, Value)> {
    let profile = c.profile(name);
    let me = profile.get("/me").await?;
    if me["principal"] != c.me["principal"] {
        bail!("skip: this handle's profiles are principals of their own")
    }
    if me["actor"] == c.me["actor"] {
        bail!("skip: this credential writes as one actor only")
    }
    Ok((profile, me))
}
async fn remove(c: &Ctx, t: &str) {
    let _ = c.post("/me/inbox/remove", json!({"id":t})).await;
}
async fn assign(c: &Ctx, t: &str, actor: &Value) -> Result<Value> {
    write(c, t, "assign", json!({"for":actor})).await
}
async fn take_as(c: &Ctx, t: &str, actor: &Value) -> Result<()> {
    let got = c.post(&path(t, "claim"), json!({"lease":60})).await?;
    ensure!(
        got["task"]["task"]["claim"]["actor"] == *actor,
        "wrong actor holds task"
    );
    write(c, t, "release", proof(&got)?).await?;
    Ok(())
}
async fn assigned(c: &Ctx) -> Result<()> {
    let (fixer, who) = assignee(c, "conformance").await?;
    let r = make(c, json!({"for":who["actor"]})).await?;
    let t = id(&r)?;
    let result = async {
        ensure!(r["task"]["for"] == who["actor"]);
        refuse(c, t, "claim", json!({}), "task_assigned").await?;
        take_as(&fixer, t, &who["actor"]).await?;
        ensure!(assign(c, t, &Value::Null).await?["task"].get("for") == Some(&Value::Null));
        take_as(c, t, &c.me["actor"]).await?;
        refuse(
            c,
            t,
            "assign",
            json!({"for":"conformance:not-an-actor-of-its-owner"}),
            "invalid_request",
        )
        .await
    }
    .await;
    remove(&fixer, t).await;
    result
}
fn by(got: &Value, who: &Value) -> Result<()> {
    ensure!(
        got["actor"] == who["actor"] && got["principal"] == who["principal"],
        "wrong actor or principal for task change"
    );
    Ok(())
}
async fn attribution(c: &Ctx) -> Result<()> {
    let mut made = vec![];
    let mut owned = None;
    let result = async {
        let needed = make(c, json!({})).await?;
        let a = id(&needed)?;
        made.push(a.to_owned());
        by(&needed["task"]["assignedBy"], &c.me)?;
        ensure!(needed["task"].get("needsBy") == Some(&Value::Null));
        let waits = make(c, json!({"needs":[a]})).await?;
        let b = id(&waits)?;
        made.push(b.to_owned());
        by(&waits["task"]["needsBy"], &c.me)?;
        let t = &plain(c).await?;
        made.push(t.clone());
        by(&change(c, t, &[a]).await?["task"]["needsBy"], &c.me)?;
        by(&c.read(t).await?["task"]["needsBy"], &c.me)?;
        ensure!(change(c, t, &[]).await?["task"].get("needsBy") == Some(&Value::Null));
        finish(c, a, "complete").await?;
        ready(c, b).await?;
        by(&c.read(b).await?["task"]["needsBy"], &c.me)?;
        let (fixer, who) = assignee(c, "conformance").await?;
        let own = make(&fixer, json!({"for":who["actor"],"needs":[a]})).await?;
        let t = id(&own)?;
        owned = Some((fixer.clone(), t.to_owned()));
        by(&own["task"]["assignedBy"], &who)?;
        by(&own["task"]["needsBy"], &who)?;
        if c.me["actor"] != c.me["principal"] {
            bail!("skip: this run writes as a profile")
        }
        let changed = change(c, t, &[b]).await?;
        by(&changed["task"]["needsBy"], &c.me)?;
        by(&changed["task"]["assignedBy"], &who)?;
        by(
            &assign(c, t, &Value::Null).await?["task"]["assignedBy"],
            &c.me,
        )?;
        let pooled = fixer.read(t).await?;
        ensure!(pooled["task"].get("for") == Some(&Value::Null));
        by(&pooled["task"]["assignedBy"], &c.me)?;
        by(
            &assign(c, t, &who["actor"]).await?["task"]["assignedBy"],
            &c.me,
        )?;
        let read = fixer.read(t).await?;
        by(&read["task"]["assignedBy"], &c.me)?;
        by(&read["task"]["needsBy"], &c.me)
    }
    .await;
    if let Some((fixer, t)) = owned {
        let _ = finish(&fixer, &t, "cancel").await;
        let _ = fixer.post("/me/inbox/unfollow", json!({"thread":t})).await;
        remove(&fixer, &t).await;
    }
    for t in made.iter().rev() {
        let _ = finish(c, t, "cancel").await;
    }
    result
}
async fn nested(c: &Ctx, listing: bool) -> Result<()> {
    let t = &plain(c).await?;
    let (under, user) = assignee(c, &format!("conformance/{}", c.label)).await?;
    let above = c.profile("conformance");
    let higher = above.get("/me").await?;
    let actor = &user["actor"];
    let parent = &higher["actor"];
    let upper = if listing {
        Some(task(c, json!({"for":parent})).await?)
    } else {
        None
    };
    let result = async {
        ensure!(assign(c, t, actor).await?["task"]["for"] == *actor);
        if let Some(upper) = &upper {
            let parent = text(parent);
            let actor = text(actor);
            for (query, mut want) in [
                (parent.to_owned(), vec![upper.as_str()]),
                (format!("{parent}/"), vec![upper.as_str(), t.as_str()]),
                (actor.to_owned(), vec![t.as_str()]),
                (format!("{actor}/"), vec![t.as_str()]),
            ] {
                let mut got = ids(c, &format!("{}&for={}", filter(c), enc(&query))).await?;
                got.retain(|id| id == t || id == upper);
                got.sort();
                want.sort();
                ensure!(got == want, "wrong tasks for {query}");
            }
        } else {
            if c.me["actor"] != *parent {
                refuse(c, t, "claim", json!({}), "task_assigned").await?;
            }
            take_as(&under, t, actor).await?;
            take_as(&above, t, parent).await?;
        }
        Ok(())
    }
    .await;
    if let Some(upper) = upper {
        remove(&above, &upper).await;
    }
    remove(&under, t).await;
    result
}
async fn ownership(c: &Ctx) -> Result<()> {
    let r = make(c, json!({})).await?;
    let t = id(&r)?;
    if c.me["actor"] != c.me["principal"] {
        bail!("skip: this run writes as a profile")
    }
    let principal = c.can(&format!("{}=read,post,react,label", c.channel));
    let (profile, who) = assignee(&principal, &format!("conformance-own-{}", c.label)).await?;
    let sibling = principal.profile(&format!("conformance-other-{}", c.label));
    let other = sibling.get("/me").await?;
    for (verb, b) in [
        ("assign", json!({"for":who["actor"]})),
        ("block", json!({"reason":"not its own"})),
        ("cancel", json!({"reason":"not its own"})),
        ("needs", json!({"needs":[]})),
    ] {
        refuse(&profile, t, verb, b, "task_not_owned").await?;
    }
    let own = make(&profile, json!({})).await?;
    let mine = id(&own)?;
    ensure!(own["task"]["owner"] == c.me["principal"] && own["task"]["by"] == who["actor"]);
    ensure!(
        c.read(mine).await?["task"]["by"] == who["actor"] && r["task"]["by"] == c.me["principal"]
    );
    ensure!(assign(&profile, mine, &who["actor"]).await?["task"]["for"] == who["actor"]);
    refuse(
        &sibling,
        mine,
        "assign",
        json!({"for":other["actor"]}),
        "task_not_owned",
    )
    .await?;
    refuse(
        &sibling,
        mine,
        "cancel",
        json!({"reason":"not its own"}),
        "task_not_owned",
    )
    .await?;
    ensure!(c.read(mine).await?["task"]["for"] == who["actor"]);
    ensure!(assign(&principal, mine, &Value::Null).await?["task"].get("for") == Some(&Value::Null));
    state(&finish(&principal, mine, "cancel").await?, "canceled")?;
    ensure!(assign(&principal, t, &who["actor"]).await?["task"]["for"] == who["actor"]);
    let thread = profile.root("conformance: a profile's thread").await?;
    principal.post("/tasks", json!({"re":thread})).await?;
    profile
        .post(
            &format!("/messages/{}/edit", enc(&thread)),
            json!({"text":"conformance: edited by its profile"}),
        )
        .await?;
    let edited = c.read(&thread).await?;
    state(&edited, "blocked")?;
    ensure!(edited["task"]["blocked"]["kind"] == "edited");
    Ok(())
}
async fn permission(c: &Ctx) -> Result<()> {
    let t = &plain(c).await?;
    let scoped = c.can(&format!("{}=read,post", c.channel));
    state(&scoped.read(t).await?, "ready")?;
    refuse(&scoped, t, "claim", json!({}), "forbidden").await?;
    scoped
        .expect(
            "/tasks/claim",
            json!({"channel":c.channel,"label":c.labels}),
            403,
            "forbidden",
        )
        .await?;
    state(&c.read(t).await?, "ready")
}
async fn visibility(c: &Ctx) -> Result<()> {
    let unread = beside(c, json!({})).await?;
    let read = plain(c).await?;
    let scoped = c.can(&format!("*=post;{}=read,post,label", c.channel));
    reject_need(&scoped, &unread).await?;
    ensure!(ids(c, &format!("needs={}", enc(&unread))).await?.is_empty());
    state(&make(&scoped, json!({"needs":[read]})).await?, "waiting")
}
async fn queue(c: &Ctx) -> Result<()> {
    let labels = json!({"conformance":c.label,"queue":format!("q{}",c.label)});
    let a = task(c, json!({"labels":labels})).await?;
    let b = task(c, json!({"labels":labels})).await?;
    let p = "/tasks/claim";
    let empty = c
        .post(
            p,
            json!({"channel":c.channel,"label":{"conformance":c.label,"queue":"no-such-queue"}}),
        )
        .await?;
    ensure!(empty.get("task") == Some(&Value::Null));
    let older = c
        .post(
            p,
            json!({"channel":format!("{}/",c.channel),"label":labels,"lease":60}),
        )
        .await?;
    ensure!(older["task"]["id"] == a);
    let newer = c
        .post(p, json!({"channel":c.channel,"label":labels,"lease":60}))
        .await?;
    ensure!(newer["task"]["id"] == b);
    ensure!(
        c.post(p, json!({"channel":c.channel,"label":labels}))
            .await?
            .get("task")
            == Some(&Value::Null)
    );
    let pending = c.post(
        p,
        json!({"channel":c.channel,"label":labels,"lease":60,"wait":10}),
    );
    let release = async {
        sleep(Duration::from_millis(200)).await;
        write(c, &a, "release", proof(&older)?).await
    };
    let (got, _) = tokio::try_join!(pending, release)?;
    ensure!(
        got["task"]["id"] == a,
        "waiting claim did not get released task"
    );
    write(c, &a, "release", proof(&got)?).await?;
    write(c, &b, "release", proof(&newer)?).await?;
    Ok(())
}
async fn filtered_events(c: &Ctx) -> Result<()> {
    let first = plain(c).await?;
    let second = task(c, json!({"needs":[first]})).await?;
    let mut feed = Feed::open(c, true).await?;
    finish(c, &first, "complete").await?;
    feed.until(c, &second, "task.ready", 1).await?;
    let held = claim(c, &second).await?;
    feed.until(c, &second, "task.claimed", 1).await?;
    let event = feed
        .seen
        .iter()
        .find(|v| v["type"] == "task.claimed" && v["message"]["id"] == second)
        .context("claimed event missing")?;
    state(&event["message"], "claimed")?;
    ensure!(
        event["payload"].get("token").is_none()
            && !serde_json::to_string(&feed.seen)?.contains(text(&held["token"])),
        "claim token visible on feed"
    );
    write(c, &second, "release", held).await?;
    Ok(())
}
async fn reserved(c: &Ctx) -> Result<()> {
    let t = &plain(c).await?;
    let p = &format!("/messages/{}/labels", enc(t));
    c.expect(
        p,
        json!({"set":{"board.task":"completed"}}),
        400,
        "reserved_label",
    )
    .await?;
    c.expect(p, json!({"unset":["board.task"]}), 400, "reserved_label")
        .await?;
    c.expect(
        "/messages",
        body(
            c,
            json!({"labels":{"conformance":c.label,"board.task":"ready"}}),
        ),
        400,
        "reserved_label",
    )
    .await?;
    state(&c.read(t).await?, "ready")?;
    c.post(p, json!({"set":{"seen":"yes"},"if":{"board.task":"ready"}}))
        .await?;
    ensure!(c.read(t).await?["labels"]["seen"] == "yes");
    for expected in [Value::Null, json!("claimed")] {
        c.expect(
            p,
            json!({"set":{"seen":"no"},"if":{"board.task":expected}}),
            409,
            "label_conflict",
        )
        .await?;
    }
    ensure!(c.read(t).await?["labels"]["seen"] == "yes");
    Ok(())
}

pub(super) async fn edited(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let key = "conformance";
    let thread = format!("{key}:{}:task", c.label);
    let author = json!({"id":format!("{key}:user:{}",c.label),"handle":"conformance","name":"Conformance","avatar":null,"isBot":false});
    let origin = json!({"thread":thread,"message":"1"});
    let p = "/sync/imports";
    let got=c.post(p,json!({
        "op":"post","author":author,"from":key,"channel":c.channel,"text":"conformance: from a platform","labels":c.labels,"noSync":true,
        "origin":{"channel":format!("{key}:{}",c.label),"thread":thread,"subthread":null,"message":"1","context":null}
    })).await;
    if got
        .as_ref()
        .is_err_and(|e| e.to_string().starts_with("HTTP 403 "))
    {
        bail!("skip: this token can't sync in {}", c.channel)
    }
    let got = got?;
    cleanup.push(json!({"op":"delete","author":author,"from":key,"origin":origin}));
    let t = text(&got["message"]);
    ensure!((1..=128).contains(&t.len()));
    c.post("/tasks", json!({"re":t})).await?;
    let held = claim(c, t).await?;
    let changed = "conformance: edited on the platform";
    c.post(
        p,
        json!({"op":"edit","author":author,"from":key,"origin":origin,"text":changed}),
    )
    .await?;
    let r = c.read(t).await?;
    ensure!(r["text"] == changed);
    state(&r, "blocked")?;
    ensure!(r["task"]["blocked"]["kind"] == "edited");
    refuse(c, t, "complete", held, "claim_lost").await?;
    state(&write(c, t, "unblock", json!({})).await?, "ready")
}

pub(super) async fn check(c: &Ctx, i: usize) -> Result<()> {
    match i {
        56 => as_thread(c).await,
        57 => client_ids(c).await,
        58 => race(c).await,
        59 => lease(c).await,
        60 => fencing(c).await,
        61 => dependencies(c).await,
        62 => invalid_deps(c).await,
        63 => scopes(c).await,
        64 => latest(c).await,
        65 => events(c).await,
        66 => changes(c).await,
        67 => cycles(c).await,
        68 => frozen(c).await,
        69 => batch(c).await,
        70 => atomic(c).await,
        71 => hold(c).await,
        72 => assigned(c).await,
        73 => attribution(c).await,
        74 | 75 => nested(c, i == 75).await,
        76 => ownership(c).await,
        77 => permission(c).await,
        78 => visibility(c).await,
        79 => queue(c).await,
        80 => filtered_events(c).await,
        81 => reserved(c).await,
        82 => {
            c.get(&format!("/tasks?channel={}&limit=1", enc(&c.channel)))
                .await?;
            Box::pin(sync::check(c, i)).await
        }
        _ => bail!("unknown task check {i}"),
    }
}
