//! A successful claim is between invocations, scoped to the board, task and profile.
use super::*;
use anyhow::bail;
use std::{collections::HashSet, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};
use uuid::Uuid;

struct Proof {
    file: PathBuf,
    store: Option<std::sync::Arc<dyn ClaimStore>>,
    secret: Option<String>,
    task: String,
    profile: Option<String>,
    base: String,
}
impl Proof {
    fn at(a: &Args, api: &Api, task: &str) -> Result<Self> {
        let profile = api.profile.as_deref().map(str::to_lowercase);
        let hash = http::digest(serde_json::to_vec(&json!([api.base, task, profile]))?);
        let store = a.io.as_ref().map(|io| io.claims.clone());
        let secret = a.io.as_ref().and_then(|io| io.options.claim_token.clone());
        let file = if store.is_some() {
            PathBuf::new()
        } else {
            http::config_dir()?
                .join("claims")
                .join(format!("{hash}.json"))
        };
        Ok(Self {
            file,
            store,
            secret,
            task: task.into(),
            profile,
            base: api.base.clone(),
        })
    }
    async fn read(&self, api: &Api) -> Option<Value> {
        if let Some(secret) = &self.secret {
            let root = message(api, &self.task).await.ok()?;
            let task = &root["task"];
            return (task["state"] == "claimed" && !task["claim"].is_null()).then(
                || json!({"epoch":task["epoch"],"token":secret,"until":task["claim"]["until"]}),
            );
        }
        if let Some(store) = &self.store {
            return store
                .get(&self.base, &self.task, self.profile.as_deref())
                .await;
        }

        let c: Value = serde_json::from_slice(&tokio::fs::read(&self.file).await.ok()?).ok()?;
        (c["board"] == self.base
            && c["task"] == self.task
            && c["profile"] == json!(self.profile)
            && c["epoch"].is_number()
            && c["token"].is_string()
            && c["until"].is_string())
        .then(|| json!({"epoch":c["epoch"],"token":c["token"],"until":c["until"]}))
    }
    async fn put(&self, c: &Value) -> Result<()> {
        if self.secret.is_some() {
            return Ok(());
        }
        if let Some(store) = &self.store {
            return store
                .put(&self.base, &self.task, self.profile.as_deref(), c)
                .await;
        }

        let dir = self.file.parent().unwrap();
        let mut dirs = tokio::fs::DirBuilder::new();
        let mut opts = tokio::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            dirs.mode(0o700);
            opts.mode(0o600);
        }
        dirs.recursive(true).create(dir).await?;
        let temp = dir.join(format!("{}.tmp", Uuid::new_v4()));
        let record = json!({"board":self.base,"task":self.task,"profile":self.profile,"epoch":c["epoch"],"until":c["until"],"token":c["token"]});
        let mut handle = opts.write(true).create_new(true).open(&temp).await?;
        let written = handle.write_all(&serde_json::to_vec(&record)?).await;
        drop(handle);
        let write = match written {
            Ok(()) => tokio::fs::rename(&temp, &self.file).await,
            Err(e) => Err(e),
        };
        if let Err(e) = write {
            let _ = tokio::fs::remove_file(temp).await;
            return Err(e.into());
        }
        if let Ok(mut files) = tokio::fs::read_dir(dir).await {
            loop {
                let item = match files.next_entry().await {
                    Ok(Some(item)) => item,
                    _ => break,
                };
                let path = item.path();
                let expired = if path.extension().is_some_and(|s| s == "json") {
                    tokio::fs::read(&path)
                        .await
                        .ok()
                        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                        .and_then(|v| str_at(&v, "until").parse::<DateTime<Utc>>().ok())
                        .is_some_and(|t| t < Utc::now() - chrono::Duration::days(1))
                } else {
                    item.metadata()
                        .await
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|d| d > Duration::from_secs(86400))
                };
                if expired {
                    let _ = tokio::fs::remove_file(path).await;
                }
            }
        }
        Ok(())
    }
    async fn clear(&self) {
        if self.secret.is_some() {
            return;
        }
        if let Some(store) = &self.store {
            return store
                .remove(&self.base, &self.task, self.profile.as_deref())
                .await;
        }

        let _ = tokio::fs::remove_file(&self.file).await;
    }
    async fn credentials(&self, a: &Args, api: &Api) -> Result<Value> {
        if let Some(proof) = self.read(api).await {
            return Ok(proof);
        }
        let t = &self.task;
        let who = self.profile.as_deref().unwrap_or("yourself");
        let none = format!("You hold no claim on task #{t} as {who}.");
        let issue = |more: &str| Fault::new("claim_not_held", format!("{none}{more}"), 1);
        let root = message(api, t).await.unwrap_or_default();
        let task = &root["task"];
        let see = &["vb", "read", t.as_str()];
        let error = match str_at(task, "state") {
            "blocked" => issue(" It's held for a person: claim it once the hold lifts.")
                .next(
                    "As its owner, lift the hold, then claim it",
                    &["vb", "tasks", "unblock", t],
                )
                .next("See where it stands", see),
            "waiting" => {
                let needed = items(task, "needs")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|id| format!("#{id}"))
                    .collect::<Vec<_>>();
                let suffix = if needed.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", needed.join(", "))
                };
                issue(&format!(
                    " It waits for what it needs{suffix}: claim it once those complete."
                ))
                .next("See what it waits for", see)
            }
            state @ ("completed" | "failed" | "canceled") => {
                issue(&format!(" It's {state} already.")).next("See where it stands", see)
            }
            _ => issue("").next("Claim it", &claim_again(a, t)),
        };
        Err(error.into())
    }
}
fn lease(a: &Args, body: &mut Value) -> Result<()> {
    if let Some(v) = a.get("lease") {
        let d = duration(v, "lease")?;
        ensure!(
            (30.0..=3600.0).contains(&d.as_secs_f64()),
            "--lease takes 30s to 1h, and {v} isn't in it."
        );
        body["lease"] = seconds(d);
    }
    Ok(())
}
fn print_claim(a: &Args, mut doc: Value, claim: &Value) {
    doc["claim"] = json!({"epoch":claim["epoch"],"until":claim["until"]});
    let msg = &doc["task"];
    let line = format!(
        "#{}  yours for {}  {}",
        str_at(msg, "id"),
        render::lease_left(str_at(claim, "until")),
        render::first(msg, 52)
    );
    messages::written(a, doc, line)
}
async fn assigned(api: &Api, profile: &str) -> Result<String> {
    let me = api.get("/me", &[]).await?;
    Ok(format!(
        "{}+{}",
        str_at(&me, "principal"),
        profile.to_lowercase()
    ))
}
async fn list(a: &Args, api: &Api) -> Result<()> {
    let mut q = query(a, &["state", "label", "by", "after"]);
    let state = a.get("state").unwrap_or("open");
    ensure!(
        matches!(
            state,
            "open"
                | "all"
                | "ready"
                | "claimed"
                | "blocked"
                | "completed"
                | "canceled"
                | "failed"
                | "waiting"
        ),
        "--state takes a task's state, open, or all, and {state} isn't one."
    );
    if let Some(ch) = a.arg(0) {
        q.push(("channel".into(), ch.to_owned()))
    }
    if let Some(who) = a.get("for") {
        q.push(("for".into(), assigned(api, who).await?))
    }
    let n = a.number("limit")?.unwrap_or(50);
    q.push(("limit".into(), n.to_string()));
    let page = api.get("/tasks", &q).await?;
    let tasks = items(&page, "tasks");
    let mut line = if tasks.is_empty() {
        if let Some(ch) = a.arg(0).filter(|_| !a.has("after"))
            && let Err(e) = messages::check_channel(api, ch.trim_end_matches('/')).await
        {
            if error_code(&e) != "channel_not_found" {
                return Err(e);
            }
            let verbs = [
                "create", "claim", "renew", "release", "complete", "fail", "block", "unblock",
                "reopen", "assign", "needs", "cancel", "run",
            ]
            .map(String::from);
            if let Some(guess) = messages::closest_channel(ch, &verbs) {
                return Err(Fault::new(
                    "unknown_command",
                    format!("Unknown command {ch} for vb tasks. Did you mean {guess}?"),
                    2,
                )
                .next("See how to use it", &["vb", "tasks", "--help"])
                .into());
            }
            let msg = e.to_string().replacen(
                &format!("channel {}.", ch.trim_end_matches('/')),
                &format!("channel {ch}."),
                1,
            );
            return Err(Fault::new("channel_not_found", msg, 1)
                .next("List every channel's open tasks", &["vb", "tasks"])
                .next("See its channels", &["vb", "channels"])
                .into());
        }
        let scope = a.arg(0).map(|ch| format!(" in {ch}")).unwrap_or_default();
        if state == "all" {
            format!("no tasks{scope}")
        } else {
            format!("no {state} tasks{scope}")
        }
    } else {
        render::tasks(tasks)
    };
    if tasks.len() as u64 == n {
        line.push_str(&format!(
            "\n(more not shown: {})",
            render::rerun(a, "after", str_at(&page, "cursor"))
        ))
    }
    a.output(page, line);
    Ok(())
}
async fn create(a: &Args, api: &Api) -> Result<()> {
    let target = &a.pos[0];
    if let Some(path) = a.get("file") {
        return plan(a, api, path).await;
    }
    ensure!(
        !a.has("lease") || a.has("claim"),
        "--lease is how long a claim holds the task: pass --claim too."
    );
    let mut body = if is_ref(target) {
        let mut own = vec![];
        if a.arg(1).is_some() {
            own.push("text".into())
        }
        for key in ["label", "attach", "no-sync", "idempotency-key"] {
            if a.has(key) {
                own.push(format!("--{key}"))
            }
        }
        if let Some((last, rest)) = own.split_last() {
            let what = if rest.is_empty() {
                format!("{last} is")
            } else {
                format!("{} and {last} are", rest.join(", "))
            };
            let mut fault = Fault::new(
                "invalid_arguments",
                format!(
                    "#{} becomes a task as it is: {what} for a new thread.",
                    id(target)
                ),
                2,
            )
            .next(
                "Make it a task as it is",
                &["vb", "tasks", "create", id(target)],
            );
            if a.has("label") {
                let mut command = vec!["vb", "label", id(target)];
                command.extend(a.all("label"));
                fault = fault.next("Then label it", &command);
            }
            return Err(fault.into());
        }
        json!({"re":id(target)})
    } else {
        messages::new_message(a, api).await?
    };
    lease(a, &mut body)?;
    if a.has("claim") {
        if let Some(token) =
            a.io.as_ref()
                .and_then(|io| io.options.claim_token.as_deref())
        {
            body["token"] = json!(token)
        }
        body["claim"] = json!(true)
    }
    if a.has("needs") {
        body["needs"] = json!(a.all("needs").into_iter().map(id).collect::<Vec<_>>())
    }
    if let Some(p) = a.get("for") {
        body["for"] = json!(assigned(api, p).await?)
    }
    let mut doc = api.post("/tasks", body).await?;
    doc["outcome"] = json!("created");
    let task = str_at(&doc["task"], "id");
    if !doc["claim"].is_null() {
        let claim = doc["claim"].clone();
        Proof::at(a, api, task)?.put(&claim).await?;
        print_claim(a, doc, &claim)
    } else {
        let line = reference(task);
        messages::written(a, doc, line)
    }
    Ok(())
}
fn plan_help(message: impl Into<String>) -> Fault {
    Fault::new("invalid_arguments", message, 2).next(
        "See what a plan takes",
        &["vb", "tasks", "create", "--help"],
    )
}

fn without<'a>(a: &'a Args, key: &str) -> Vec<&'a str> {
    let mut result = vec!["vb"];
    let mut words = a.raw.iter();
    while let Some(word) = words.next() {
        if word == key {
            words.next();
        } else if !word.split_once('=').is_some_and(|(k, _)| k == key) {
            result.push(word)
        }
    }
    result
}

async fn parsed_plan(a: &Args, path: &str, from: &str) -> Result<Vec<Value>> {
    let source = read_input(a, path).await?;
    let parsed = serde_json::from_str::<Value>(&source).map_err(|_| {
        let mut command = without(a, "--file");
        command.push("-");
        let mut piped = command
            .iter()
            .map(|s| render::shell(s))
            .collect::<Vec<_>>()
            .join(" ");
        if path != "-" {
            piped.push_str(&format!(" < {}", render::shell(path)));
        }
        let mut issue = plan_help(format!(
            "{from} isn't JSON: --file on tasks create is a plan of tasks."
        ));
        issue.doc["hint"] = json!(format!("One task's text goes on stdin, as -: {piped}"));
        issue
    })?;
    for (flag, key) in [
        ("label", r#""labels": {…}"#),
        ("needs", r#""needs": […]"#),
        ("for", r#""for": "…""#),
        ("claim", ""),
        ("lease", ""),
    ] {
        if a.has(flag) {
            let what = if key.is_empty() {
                "each task in the file has its own".into()
            } else {
                format!("set {key} on each task in the file")
            };
            bail!("--{flag} is one task's: with --file, {what}.")
        }
    }
    match parsed {
        Value::Array(tasks) if !tasks.is_empty()&&tasks.iter().all(Value::is_object)=>Ok(tasks),
        _=>Err(plan_help(format!(r#"{from} holds no tasks. A plan is a JSON array of tasks: [{{"key": "fix", "text": "…"}}, {{"text": "…", "needs": [{{"key": "fix"}}]}}]."#)).into())
    }
}

fn prepare_tasks(tasks: &mut [Value], from: &str) -> Result<()> {
    let known = [
        "key",
        "text",
        "labels",
        "needs",
        "for",
        "noSync",
        "attachments",
    ];
    let keys = tasks
        .iter()
        .filter_map(|r| r["key"].as_str().map(String::from))
        .collect::<HashSet<_>>();
    for (i, row) in tasks.iter_mut().enumerate() {
        let n = i + 1;
        for k in row.as_object().unwrap().keys() {
            if !known.contains(&k.as_str()) {
                let meant = known
                    .iter()
                    .find(|v| v.eq_ignore_ascii_case(k))
                    .map(|s| s.to_string())
                    .or_else(|| messages::closest_channel(k, &known.map(String::from)));
                let hint = meant
                    .as_deref()
                    .map(|name| format!(" Did you mean {name:?}?"))
                    .unwrap_or_default();
                let mut issue =
                    plan_help(format!("Unknown key {k:?} on task {n} of {from}.{hint}"));
                if meant.is_none() {
                    issue.doc["details"] = json!([format!("a task takes {}", known.join(", "))]);
                }
                return Err(issue.into());
            }
        }
        let Some(needs) = row.get_mut("needs") else {
            continue;
        };
        let deps=needs.as_array_mut().ok_or_else(||plan_help(format!(r#"Task {n} of {from} has needs that aren't a list, such as [{{"key": "fix"}}, "812"]."#)))?;
        for dep in deps {
            let single = dep.as_object().is_some_and(|obj| obj.len() == 1);
            *dep = match dep.as_str() {
                Some(s) if !id(s).is_empty() && keys.contains(s) => json!({"key":s}),
                Some(s) if !id(s).is_empty() => json!(id(s)),
                _ if dep.as_u64().is_some_and(|n| n < 1 << 53) => json!(dep.to_string()),
                _ if single && !id(str_at(dep, "id")).is_empty() => json!(id(str_at(dep, "id"))),
                _ if single && dep["key"].is_string() => continue,
                _ => {
                    let mut said = dep.to_string();
                    if said.chars().count() > 60 {
                        said = said.chars().take(59).chain(['…']).collect();
                    }
                    return Err(plan_help(format!(r#"Task {n} of {from} needs {said}. A need is a key of the plan's own, like "fix" or {{"key": "fix"}}, or a task's ID as vb prints it or as {{"id": "…"}}."#)).into());
                }
            };
        }
    }
    Ok(())
}

fn plan_error(a: &Args, err: board_client::ChunkError, key: &str) -> anyhow::Error {
    let Some(remote) = err.cause.downcast_ref::<board_core::Error>() else {
        return err.cause;
    };
    let mut f = Fault::new(
        &remote.code,
        &remote.message,
        if remote.status == 400 { 2 } else { 1 },
    );
    f.doc["data"] =
        json!({"error":{"code":remote.code,"message":remote.message,"status":remote.status}});
    let total = err.created.len();
    let ids = err
        .created
        .iter()
        .flatten()
        .map(|v| str_at(v, "id"))
        .collect::<Vec<_>>();
    if !ids.is_empty() && remote.code != "duplicate_id" {
        let mut args = without(a, "--idempotency-key");
        args.extend(["--idempotency-key", key]);
        f.doc["resume"] = json!(args);
        f.doc["data"]["created"] = json!(ids);
        f.doc["data"]["total"] = json!(total);
    }
    f.into()
}

async fn plan(a: &Args, api: &Api, path: &str) -> Result<()> {
    let ch = &a.pos[0];
    if a.has("attach") {
        return Err(plan_help("Can't use --attach with --file: a plan's tasks take their files as attachments, by ID.").into());
    }
    ensure!(
        !is_ref(ch),
        "--file holds a plan, which starts threads in a channel, and #{} is a thread.",
        id(ch)
    );
    ensure!(
        a.arg(1).is_none(),
        "Text is one task's: with --file, each task in the file has its own."
    );
    let from = if path == "-" { "stdin" } else { path };
    let mut tasks = parsed_plan(a, path, from).await?;
    prepare_tasks(&mut tasks, from)?;
    let mut principal = None;
    for t in &mut tasks {
        if let Some(p) = t["for"].as_str().filter(|s| !s.contains(':')) {
            if principal.is_none() {
                principal = Some(api.get("/me", &[]).await?);
            }
            t["for"] = json!(format!(
                "{}+{}",
                str_at(principal.as_ref().unwrap(), "principal"),
                p.to_lowercase()
            ));
        }
        if a.has("no-sync") && t.get("noSync").is_none() {
            t["noSync"] = json!(true);
        }
    }
    let key = a
        .get("idempotency-key")
        .map(String::from)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let created = api
        .board
        .create_tasks_in_chunks(ch, &tasks, Some(&key))
        .await
        .map_err(|e| plan_error(a, e, &key))?;
    a.output(json!({"tasks":created}), render::tasks(&created));
    Ok(())
}

async fn claim(a: &Args, api: &Api) -> Result<Value> {
    let target = &a.pos[0];
    let mut body = json!({});
    lease(a, &mut body)?;
    if let Some(token) =
        a.io.as_ref()
            .and_then(|io| io.options.claim_token.as_deref())
    {
        body["token"] = json!(token)
    }
    if !a.has("ready") {
        for k in ["label", "wait", "from"] {
            ensure!(
                !a.has(k),
                "--{k} goes with --ready, which claims the next ready task in a channel."
            )
        }
        return api
            .post(&format!("/tasks/{}/claim", component(id(target))), body)
            .await;
    }
    body["channel"] = json!(target);
    if a.has("label") {
        let labels = a.all("label");
        for s in &labels {
            let verb = &a.sub;
            let listed = |f: Fault| {
                f.next(
                    "See what's ready, and their labels",
                    &["vb", "tasks", target, "--state", "ready", "--label", s],
                )
            };
            let Some((k, v)) = s.split_once('=') else {
                return Err(listed(Fault::new("invalid_arguments",format!("--label on {verb} --ready takes key=value: {s} has no value, and a claim matches one exactly."),2)).into());
            };
            ensure!(
                !k.is_empty(),
                "--label on {verb} --ready takes key=value, and {s} has no key before its =."
            );
            if let Some((first, _)) = v.split_once('|') {
                let one = format!("{k}={first}");
                let combined = format!("--label={one}");
                let mut again = vec!["vb"];
                let mut ours = true;
                for (i, word) in a.raw.iter().enumerate() {
                    if word == "--" {
                        ours = false;
                    }
                    again.push(if !ours {
                        word
                    } else if word == *s && i > 0 && a.raw[i - 1] == "--label" {
                        &one
                    } else if word == &format!("--label={s}") {
                        &combined
                    } else {
                        word
                    });
                }
                let failure=Fault::new("invalid_arguments",format!("--label on {verb} --ready takes one value: {s} has {}, and a claim matches one exactly.",v.split('|').count()),2)
                    .next(&format!("Claim one with {one}"),&again);
                return Err(listed(failure).into());
            }
        }
        body["label"] = messages::pairs(labels, "claim")?;
    }
    if a.has("from") {
        body["from"] = json!(a.all("from"))
    }
    let wait = a
        .get("wait")
        .map(|s| duration(s, "wait"))
        .transpose()?
        .unwrap_or_default();
    if !wait.is_zero() {
        body["wait"] = seconds(wait);
    }
    let doc = board_client::poll_claim(body, |data| api.post("/tasks/claim", data)).await?;
    if !doc["task"].is_null() {
        return Ok(doc);
    }
    if let Some(t) = a.get("wait") {
        return Err(Fault::new(
            "timeout",
            format!("Nothing was ready in {target} within {t}."),
            1,
        )
        .into());
    }
    let mut again = vec!["vb"];
    for word in &a.raw {
        if word == "--" {
            again.extend(["--wait", "10m"]);
        }
        again.push(word);
    }
    if !a.raw.iter().any(|v| v == "--") {
        again.extend(["--wait", "10m"]);
    }
    Err(
        Fault::new("nothing_ready", format!("Nothing is ready in {target}."), 1)
            .next("Wait for one", &again)
            .next("Or see what's there", &["vb", "tasks", target])
            .into(),
    )
}
fn with_proof(c: &Value) -> Value {
    json!({"epoch":c["epoch"],"token":c["token"]})
}
async fn write(api: &Api, proof: &Proof, verb: &str, body: Value) -> Result<Value> {
    let r = api
        .post(&format!("/tasks/{}/{verb}", component(&proof.task)), body)
        .await;
    if r.as_ref().is_err_and(|e| error_code(e) == "claim_lost") {
        proof.clear().await
    }
    r
}
async fn message(api: &Api, task: &str) -> Result<Value> {
    Ok(api
        .get(&format!("/messages/{}", component(task)), &[])
        .await?["message"]
        .take())
}
async fn settled(api: &Api, task: &str, claim: &Value) -> Option<Value> {
    let m = message(api, task).await.ok()?;
    (m["task"]["epoch"] == claim["epoch"]
        && matches!(
            str_at(&m["task"], "state"),
            "completed" | "failed" | "blocked"
        ))
    .then_some(m)
}
fn task_result(a: &Args, msg: &Value, outcome: &str, code: u8) {
    let mut doc = json!({"task":msg,"outcome":outcome});
    if code != 0 {
        doc["code"] = json!(code)
    }
    a.output(doc, format!("{outcome} {}", reference(str_at(msg, "id"))))
}
async fn change(a: &Args, api: &Api) -> Result<()> {
    let task = id(&a.pos[0]);
    let proof = Proof::at(a, api, task)?;
    let verb = a.sub.as_str();
    let mut body = json!({});
    let mut result_line = None;
    let outcome = match verb {
        "renew" | "release" | "complete" | "fail" | "block" | "cancel" => {
            if verb != "cancel" {
                let stored = if verb == "block" {
                    proof.read(api).await
                } else {
                    Some(proof.credentials(a, api).await?)
                };
                if let Some(c) = stored {
                    body = with_proof(&c);
                    if verb == "renew" {
                        lease(a, &mut body)?;
                        let doc = write(api, &proof, verb, body).await?;
                        let claim =
                            json!({"token":c["token"],"epoch":c["epoch"],"until":doc["until"]});
                        proof.put(&claim).await?;
                        print_claim(a, json!({"task":doc["task"]}), &claim);
                        return Ok(());
                    }
                }
            }
            if let Some(arg) = a.arg(1) {
                let note = if arg == "-" {
                    read_input(a, "-").await?
                } else {
                    arg.to_owned()
                };
                if verb == "complete" {
                    body["result"] = json!(note)
                } else {
                    let why = match verb {
                        "fail" => "why it failed",
                        "block" => "what you need from a person",
                        _ => "why",
                    };
                    ensure!(!note.trim().is_empty(), "Missing {why}, in a line.");
                    body["reason"] = json!(note.trim())
                }
            }
            a.copy_fields(&mut body, &["kind"]);
            match verb {
                "release" => "released",
                "complete" => "completed",
                "fail" => "failed",
                "block" => "blocked",
                _ => "canceled",
            }
        }
        "reopen" | "unblock" => {
            let was = message(api, task).await?;
            let expected = if verb == "reopen" {
                "failed"
            } else {
                "blocked"
            };
            if was["task"]["state"] != expected {
                result_line = Some(format!("{} wasn't {expected}", reference(task)));
                "unchanged"
            } else if verb == "reopen" {
                "reopened"
            } else {
                "unblocked"
            }
        }
        "assign" => {
            let who = a.arg(1);
            ensure!(
                !a.has("pool") || who.is_none(),
                "A profile keeps #{task} for it, and --pool for no one: pass one of them."
            );
            if let Some(p) = who {
                let m = message(api, task).await?;
                body["for"] = json!(format!(
                    "{}+{}",
                    str_at(&m["task"], "owner"),
                    p.to_lowercase()
                ));
                result_line = Some(format!(
                    "assigned {} to {}",
                    reference(task),
                    p.to_lowercase()
                ));
                "assigned"
            } else {
                ensure!(
                    a.has("pool"),
                    "Missing the profile to assign it to, such as fixer, or --pool for anyone."
                );
                body["for"] = Value::Null;
                "unassigned"
            }
        }
        "needs" => {
            let needs = a.pos[1..].iter().map(|s| id(s)).collect::<Vec<_>>();
            ensure!(
                !a.has("none") || needs.is_empty(),
                "Tasks are what #{task} waits for, and --none for nothing: pass one of them."
            );
            ensure!(
                a.has("none") || !needs.is_empty(),
                "Missing the tasks it waits for now, by ID, or --none for nothing."
            );
            body["needs"] = json!(needs);
            "set"
        }
        _ => bail!("Unknown task command {verb}"),
    };
    let doc = write(api, &proof, verb, body).await?;
    if verb == "needs" {
        let now = items(&doc["task"]["task"], "needs")
            .iter()
            .filter_map(Value::as_str)
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>();
        let what = if now.is_empty() {
            "nothing".into()
        } else {
            now.join(" ")
        };
        result_line = Some(format!("{} needs {what}", reference(task)));
    }
    if matches!(verb, "complete" | "release" | "block" | "cancel" | "fail") {
        proof.clear().await
    }
    a.output(
        json!({"task":doc["task"],"outcome":outcome}),
        result_line.unwrap_or_else(|| format!("{outcome} {}", reference(task))),
    );
    Ok(())
}
async fn signal() -> i32 {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register SIGTERM");
        tokio::select! {_=term.recv()=>15,_=tokio::signal::ctrl_c()=>2}
    }
    #[cfg(windows)]
    if let Ok(mut stop) = tokio::signal::windows::ctrl_break() {
        return tokio::select! {
            _=stop.recv()=>15,
            _=tokio::signal::ctrl_c()=>2,
        };
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        2
    }
}
fn forward(child: &mut tokio::process::Child, sig: i32) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // This still-owned, unreaped child retains its pid until wait() completes.
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = sig;
        let _ = child.start_kill();
    }
}
async fn run(a: &Args, api: &Api, proof: Proof, mut c: Value) -> Result<u8> {
    let mut command = Command::new(&a.pos[1]);
    command
        .args(&a.pos[2..])
        .env("BOARD_TASK", &proof.task)
        .kill_on_drop(true);
    if a.has("json") {
        command.stdout(Stdio::from(std::io::stderr()));
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = write(api, &proof, "release", with_proof(&c)).await;
            proof.clear().await;
            let why = if e.kind() == std::io::ErrorKind::NotFound {
                "There's no such command.".into()
            } else {
                e.to_string()
            };
            return Err(Fault::new(
                "command_not_found",
                format!(
                    "Couldn't run {}. {why}\n  Task #{} was released.",
                    a.pos[1], proof.task
                ),
                1,
            )
            .into());
        }
    };
    let mut done = None;
    let mut interrupted = None;
    let mut interval = tokio::time::interval(Duration::from_millis(
        (render::left(str_at(&c, "until")) / 3).max(10_000) as u64,
    ));
    interval.tick().await;
    let status = loop {
        tokio::select! {
            result=child.wait()=>break result?,
            s=signal()=>{
                use std::io::IsTerminal;
                interrupted=Some(s);
                // Terminal Ctrl-C already reaches the foreground child.
                if s != 2 || !std::io::stdin().is_terminal() {
                    forward(&mut child, s);
                }
            }
            _=interval.tick(),if done.is_none()&&interrupted.is_none()=>{
                let mut request=with_proof(&c);lease(a,&mut request)?;
                match write(api,&proof,"renew",request).await{
                    Ok(doc)=>{c["until"]=doc["until"].clone();proof.put(&c).await?;}
                    Err(e) if error_code(&e)=="claim_lost"=>{
                        done=settled(api,&proof.task,&c).await;
                        if done.is_none(){
                            forward(&mut child,15);child.wait().await?;
                            return Err(Fault::new("claim_lost",format!("Lost the claim on task #{} while the command ran, so it was stopped.",proof.task),1).next("See where the task stands",&["vb","read",&proof.task]).into())
                        }
                    }
                    Err(_)=>{} // A transient outage doesn't revoke the claim.
                }
            }
        }
    };
    let (code, why) = if let Some(n) = status.code() {
        // Windows returns a 32-bit process status. A high-byte failure must
        // not become success just because the low byte happens to be zero.
        (u8::try_from(n).unwrap_or(1), format!("exited {n}"))
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            let sig = status.signal().unwrap_or(0);
            let label = match sig {
                2 => "SIGINT".into(),
                9 => "SIGKILL".into(),
                15 => "SIGTERM".into(),
                _ => sig.to_string(),
            };
            ((128 + sig) as u8, format!("killed by {label}"))
        }
        #[cfg(not(unix))]
        {
            (1, "terminated".into())
        }
    };
    if done.is_none() {
        let mut body = with_proof(&c);
        let verb = if interrupted.is_some() {
            "release"
        } else if code == 0 {
            a.copy_fields(&mut body, &["result"]);
            "complete"
        } else {
            body["reason"] = json!(why);
            "fail"
        };
        done = match write(api, &proof, verb, body).await {
            Ok(mut doc) => Some(doc["task"].take()),
            Err(e) if error_code(&e) == "claim_lost" => {
                Some(settled(api, &proof.task, &c).await.ok_or(e)?)
            }
            Err(mut e) => {
                if let Some(f) = e.downcast_mut::<Fault>() {
                    f.doc["runTask"] = json!(proof.task);
                }
                return Err(e);
            }
        }
    }
    proof.clear().await;
    if let Some(sig) = interrupted {
        return Ok((128 + sig) as u8);
    }
    let task = done.unwrap();
    task_result(a, &task, str_at(&task["task"], "state"), code);
    Ok(code)
}
pub async fn dispatch(a: &Args, api: &Api) -> Result<u8> {
    match a.sub.as_str() {
        "" => list(a, api).await?,
        "create" => create(a, api).await?,
        "claim" | "run" => {
            let doc = if a.io.is_some() {
                claim(a, api).await?
            } else {
                tokio::select! {r=claim(a,api)=>r?,s=signal()=>return Ok((128+s)as u8)}
            };
            let proof = Proof::at(a, api, str_at(&doc["task"], "id"))?;
            proof.put(&doc["claim"]).await?;
            if a.sub == "run" {
                return run(a, api, proof, doc["claim"].clone()).await;
            }
            print_claim(a, doc.clone(), &doc["claim"])
        }
        _ => change(a, api).await?,
    }
    Ok(0)
}

fn claim_again<'a>(a: &'a Args, t: &'a str) -> Vec<&'a str> {
    let mut args = vec!["vb", "tasks", "claim", t];
    if let Some(profile) = a.get("as") {
        args.extend(["--as", profile])
    }
    args
}

fn reserved(a: &Args, f: Fault) -> Fault {
    let Some(target) = a.arg(0) else { return f };
    if a.cmd == "post"
        && !is_ref(target)
        && a.all("label")
            .iter()
            .any(|s| *s == "board.task" || s.starts_with("board.task="))
    {
        return f.next(
            "Start it as a task",
            &["vb", "tasks", "create", target, "<TEXT>"],
        );
    }
    if a.cmd != "label" {
        return f;
    }
    let t = id(target);
    match a
        .pos
        .iter()
        .skip(1)
        .find_map(|s| s.strip_prefix("board.task="))
    {
        Some("ready") => f
            .next("Make the thread a task", &["vb", "tasks", "create", t])
            .next("Or lift a hold on one", &["vb", "tasks", "unblock", t]),
        Some("waiting") => f.next(
            "Make it a task that waits for another",
            &["vb", "tasks", "create", t, "--needs", "<ID>"],
        ),
        Some("claimed") => f.next("Claim it", &["vb", "tasks", "claim", t]),
        Some("completed") => f.next(
            "Complete it, with the claim you hold",
            &["vb", "tasks", "complete", t],
        ),
        Some("failed") => f.next(
            "Fail it, with the claim you hold",
            &["vb", "tasks", "fail", t, "<REASON>"],
        ),
        Some("blocked") => f.next(
            "Hold it for a person",
            &["vb", "tasks", "block", t, "<REASON>"],
        ),
        Some("canceled") => f.next("Cancel it", &["vb", "tasks", "cancel", t, "<REASON>"]),
        Some(_) => f.next("See what changes a task", &["vb", "tasks", "--help"]),
        None if a.all("unset").contains(&"board.task") => {
            f.next("Cancel the task", &["vb", "tasks", "cancel", t, "<REASON>"])
        }
        None => f,
    }
}
fn long_note(a: &Args, reported: &Fault, doing: &str, said: &str) -> Option<Fault> {
    if a.cmd != "tasks"
        || !matches!(
            a.sub.as_str(),
            "run" | "complete" | "fail" | "block" | "cancel"
        )
    {
        return None;
    }
    let lower = said.to_ascii_lowercase();
    let message = lower
        .trim_start()
        .strip_prefix("invalid request:")
        .unwrap_or(&lower)
        .trim_start()
        .trim_start_matches(char::from(96));
    let (what, whole) = if message.starts_with("result") {
        ("result", "report")
    } else if message.starts_with("reason") {
        ("reason", "detail")
    } else {
        return None;
    };
    if !["at most", "longer than", "too long"]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let t = reported.doc["runTask"]
        .as_str()
        .or_else(|| a.arg(0).filter(|s| is_ref(s)).map(id))
        .unwrap_or("<ID>");
    let verb = if a.sub == "run" { "complete" } else { &a.sub };
    let mut reply = vec!["vb", "reply", t, "-"];
    let mut finish = vec!["vb", "tasks", verb, t, "<A LINE OR TWO>"];
    for (name, flag) in [("--url", a.get("url")), ("--as", a.get("as"))] {
        if let Some(value) = flag {
            reply.extend([name, value]);
            finish.extend([name, value]);
        }
    }
    Some(
        Fault::new(
            "payload_too_large",
            format!("Can't {doing}. Its {what} is too long for the board."),
            1,
        )
        .next(
            &format!("Reply the full {whole} in the task's thread"),
            &reply,
        )
        .next(&format!("Then {verb} it with a line or two"), &finish),
    )
}

/// Map remote errors to the recovery commands that still apply to this operation.
pub fn failure(a: &Args, f: &Fault) -> Option<Fault> {
    let e = &f.doc["data"]["error"];
    let code = str_at(e, "code");
    let note = str_at(e, "message");
    let doing = crate::failure::doing(a);
    let named = a
        .arg(0)
        .filter(|s| a.cmd == "tasks" && !a.sub.is_empty() && is_ref(s))
        .map(id);
    let name = named
        .map(|s| format!("#{s}"))
        .unwrap_or_else(|| "That".into());
    let cant = |message: &str| {
        Fault::new(
            code,
            format!("Can't {doing}. {message}"),
            if matches!(code, "reserved_label" | "invalid_from" | "invalid_needs") {
                2
            } else {
                1
            },
        )
    };
    let read = |issue: Fault, when: &str| match named {
        None => issue,
        Some(t) => issue.next(when, &["vb", "read", t]),
    };
    let mut issue = match code {
        "duplicate_id" if a.cmd == "tasks" && a.has("file") => {
            let mut issue = cant("That key made another plan.");
            issue.doc["hint"] =
                json!("Leave what the key made as it was, or make new tasks under another key");
            issue
        }
        "task_claimed" => read(
            cant("Someone holds it."),
            "See who holds it, and until when",
        ),
        "task_assigned" => {
            let issue = read(
                cant("It's assigned to another profile."),
                "See whom it's for",
            );
            if let Some(t) = named {
                issue.next(
                    "Or, as its owner, return it to the pool",
                    &["vb", "tasks", "assign", t, "--pool"],
                )
            } else {
                issue
            }
        }
        "task_waiting" => read(cant("It waits for other tasks."), "See what it waits for"),
        "task_blocked" => {
            let issue = read(cant("It's held for a person."), "See what it's held for");
            if let Some(t) = named {
                issue.next(
                    "Or, as its owner, lift the hold",
                    &["vb", "tasks", "unblock", t],
                )
            } else {
                issue
            }
        }
        "task_finished" => read(cant("It's finished."), "See how it ended"),
        "claim_lost" => {
            let which = named
                .map(|s| format!("task #{s}"))
                .unwrap_or_else(|| "the task".into());
            let issue = read(
                Fault::new(
                    code,
                    format!("Lost the claim on {which}. Its lease ran out, or the task moved on."),
                    1,
                ),
                "See where it stands",
            );
            if let Some(t) = named {
                issue.next("Or claim it again", &claim_again(a, t))
            } else {
                issue
            }
        }
        "task_not_owned" => read(
            Fault::new(code, format!("You can't {doing}. It's someone else's."), 1),
            "See whose it is",
        ),
        "not_a_task" => {
            let issue = Fault::new(code, format!("{name} isn't a task."), 1);
            if let Some(t) = named {
                issue.next("Make it one", &["vb", "tasks", "create", t])
            } else {
                issue
            }
        }
        "already_a_task" => read(
            Fault::new(code, format!("{name} is a task already."), 1),
            "See it",
        ),
        "invalid_from" => cant("--from takes an owner's ID: several can share a handle.")
            .next("See everyone's IDs", &["vb", "actors"]),
        "invalid_needs" => {
            let see = &["vb", "tasks", "--state", "all"];
            if a.has("file") {
                cant("A task's needs are tasks you can read, or keys of the plan's own.")
                    .next("See the tasks there are", see)
            } else if a.cmd == "tasks" && a.sub == "needs" {
                read(
                    cant("It waits for tasks you can read, and none that waits for it."),
                    "See what it waits for now",
                )
                .next("Or see the tasks there are", see)
            } else {
                cant("--needs takes tasks you can read.").next("See the tasks there are", see)
            }
        }
        "claim_too_wide" | "channel_tree_too_large" => {
            let (what, hint) = if code == "claim_too_wide" {
                (
                    "That's too many channels and owners.",
                    "Name fewer owners with --from, or a smaller subtree",
                )
            } else {
                (
                    "That's too many channels.",
                    "Name a channel, or a smaller subtree",
                )
            };
            let mut issue = cant(what);
            issue.doc["hint"] = json!(hint);
            issue
        }
        "no_tasks" if e["status"] == 501 => cant("This board keeps no tasks."),
        "reserved_label" => reserved(a, cant("Labels under board. are the board's own.")),
        _ if e["status"] == 400 => long_note(a, f, &doing, note)?,
        _ => return None,
    };
    if !matches!(code, "not_a_task" | "already_a_task") {
        issue.doc["details"] = json!([note]);
    }
    if let Some(resume) = f.doc.get("resume") {
        let ids = items(&f.doc["data"], "created");
        if let (Some(first), Some(last)) = (
            ids.first().and_then(Value::as_str),
            ids.last().and_then(Value::as_str),
        ) {
            let argv = resume
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let total = &f.doc["data"]["total"];
            issue.doc["details"] = json!([
                note,
                format!("made {} of {total}: #{first} to #{last}", ids.len())
            ]);
            issue.doc.as_object_mut()?.remove("next");
            issue = issue.next(
                "Make the rest, under the same key: what was made stays as it is",
                &argv,
            );
        }
    }
    Some(issue)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_api(base: &str) -> Api {
        Api {
            base: base.into(),
            #[cfg(feature = "standalone")]
            token: None,
            source: None,
            profile: Some("builder".into()),
            #[cfg(feature = "standalone")]
            profile_header: None,
            client: reqwest::Client::new(),
            board: board_client::Board::new(base, None).unwrap(),
        }
    }

    #[tokio::test]
    async fn file_claim_puts_are_atomic_under_concurrency() {
        let dir = tempfile::tempdir().unwrap();
        let base = "http://127.0.0.1:1";
        let proof = std::sync::Arc::new(Proof {
            file: dir.path().join("claim.json"),
            store: None,
            secret: None,
            task: "task-1".into(),
            profile: Some("builder".into()),
            base: base.into(),
        });
        let api = std::sync::Arc::new(test_api(base));
        let until = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let mut set = tokio::task::JoinSet::new();
        for epoch in 0..16u64 {
            let proof = proof.clone();
            let api = api.clone();
            let until = until.clone();
            set.spawn(async move {
                let claim = json!({
                    "epoch": epoch,
                    "token": format!("token-{epoch}"),
                    "until": until,
                });
                proof.put(&claim).await.unwrap();
                let record = proof.read(&api).await.unwrap();
                assert!(record["token"].as_str().unwrap().starts_with("token-"));
                assert!(record["epoch"].as_u64().unwrap() < 16);
            });
        }
        while let Some(result) = set.join_next().await {
            result.unwrap();
        }
        let mut entries = Vec::new();
        let mut files = tokio::fs::read_dir(dir.path()).await.unwrap();
        while let Some(entry) = files.next_entry().await.unwrap() {
            entries.push(entry.path());
        }
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0], dir.path().join("claim.json"));
        let record: Value =
            serde_json::from_slice(&tokio::fs::read(&entries[0]).await.unwrap()).unwrap();
        assert_eq!(record["board"], base);
        assert_eq!(record["task"], "task-1");
        assert_eq!(record["profile"], "builder");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = tokio::fs::metadata(&entries[0])
                .await
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        proof.clear().await;
        assert!(proof.read(&api).await.is_none());
        assert!(!dir.path().join("claim.json").exists());
    }
}
