//! Watcher, platform inbox, and sync checks. A check must not replace an
//! existing registration. Each temporary one is restored on error, too.
use super::*;
const KEY: &str = "conformance";
const IMPORT: &str = "/sync/imports";
const RECEIPT: &str = "/sync/receipts";
const INBOX: &str = "/inbox/conformance";

pub(super) async fn check(c: &Ctx, i: usize) -> Result<()> {
    if i == 136 {
        let root = c.root("conformance: root kept on the board").await?;
        let reply = c
            .reply(&root, "conformance: reply kept on the board")
            .await?;
        let thread = c.get(&format!("/messages/{root}")).await?;
        ensure!(thread["message"]["noSync"] == true, "missing root noSync");
        ensure!(
            rows(&thread["replies"])
                .iter()
                .any(|m| m["id"] == reply && m["noSync"] == true),
            "missing reply noSync"
        );
        return Ok(());
    }
    let registered = c.get("/watchers").await?;
    let mine = rows(&registered["watchers"])
        .iter()
        .find(|v| v["owner"] == c.me["principal"])
        .unwrap_or(&Value::Null);
    let mut restore = json!({"watch":{}});
    for k in ["path", "branch", "watch", "sync"] {
        if !mine[k].is_null() {
            restore[k] = mine[k].clone()
        }
    }
    if i == 128 {
        let restricted = c.can(&format!("{}=all", c.channel));
        restricted
            .expect("/watchers", restore, 403, "forbidden")
            .await?;
        restricted
            .expect("/watchers/matches", Value::Null, 403, "forbidden")
            .await?;
        return restricted
            .expect(
                &format!("/watchers/matches/conformance-{}/ack", c.label),
                json!({"lease":"conformance"}),
                403,
                "forbidden",
            )
            .await;
    }
    if mine["watch"].as_object().is_some_and(|o| !o.is_empty()) || !rows(&mine["sync"]).is_empty() {
        bail!("skip: this principal already has watchers or sync entries")
    }
    let mut cleanup = Vec::new();
    let checked = async {
        if i == 127 {
            return c
                .expect(
                    "/watchers",
                    json!({"path":"/conformance","watch":{}}),
                    501,
                    "no_wake_by_path",
                )
                .await;
        }
        if i == 126 {
            let tail = format!("{} --label conformance={}", c.channel, c.label);
            c.post("/watchers", json!({"watch":{"conformance":{"tail":tail}}}))
                .await?;
            return matching(c, KEY).await;
        }
        let (status, result) = c
            .send(
                "/watchers",
                json!({"watch":{},"sync":[{"key":KEY,"platform":KEY}]}),
            )
            .await?;
        if status == 403 {
            bail!("skip: this token cannot register a sync")
        }
        ensure!(
            (200..300).contains(&status),
            "registering a sync returned {status}: {result}"
        );
        match i {
            82 => super::tasks::edited(c, &mut cleanup).await,
            129 => records(c, &mut cleanup).await,
            130 => linked_file(c, &mut cleanup).await,
            131 => mentioned(c, &mut cleanup).await,
            132 => person(c, &mut cleanup).await,
            133 | 134 => inbox(c, i == 134).await,
            135 => matching(c, "@sync").await,
            137 => narrowed(c, &mut cleanup).await,
            _ => bail!("unexpected check {i}"),
        }
    }
    .await;
    for body in cleanup {
        let _ = c.post(IMPORT, body).await;
    }
    let restored = c.post("/watchers", restore).await;
    checked?;
    restored?;
    Ok(())
}

async fn matching(c: &Ctx, watcher: &str) -> Result<()> {
    let id = c.root("conformance: watcher event").await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let found = c.get("/watchers/matches?wait=5").await?;
        if let Some(m) = rows(&found["matches"])
            .iter()
            .find(|m| m["watcher"] == watcher && m["event"]["message"]["id"] == id)
        {
            ensure!(
                m["event"]["type"] == "message.posted",
                "wrong event for watcher {watcher}"
            );
            let path = format!("/watchers/matches/{}/ack", enc(text(&m["id"])));
            let ack = json!({"lease":m["lease"]});
            c.post(&path, ack.clone()).await?;
            if watcher == KEY {
                c.expect(&path, ack, 404, "no_match").await?
            }
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "no match for watcher {watcher}"
        );
        sleep(Duration::from_millis(50)).await;
    }
}
fn user(c: &Ctx, name: &str) -> Value {
    let suffix = if name.is_empty() {
        String::new()
    } else {
        format!("-{name}")
    };
    json!({"id":format!("{KEY}:user:{}{suffix}",c.label),"name":format!("Conformance{suffix}"),"handle":format!("{KEY}{suffix}"),"avatar":null,"isBot":false})
}
fn draft(c: &Ctx, suffix: &str) -> Value {
    let channel = format!("{KEY}:{}", c.label);
    json!({"op":"post","author":user(c,""),"from":KEY,"channel":c.channel,"text":"conformance: from a platform","labels":c.labels,"noSync":true,
        "id":format!("conformance-{suffix}-{}",c.label),"origin":{"thread":format!("{channel}:{suffix}"),"message":"1","channel":channel,"subthread":null,"context":null}})
}
fn change(post: &Value, op: &str) -> Value {
    json!({"op":op,"author":post["author"],"from":KEY,"origin":{"thread":post["origin"]["thread"],"message":post["origin"]["message"]}})
}
async fn import(c: &Ctx, post: &Value, cleanup: &mut Vec<Value>) -> Result<String> {
    cleanup.push(change(post, "delete"));
    let (status, result) = c.send(IMPORT, post.clone()).await?;
    if status == 403 {
        bail!("skip: this token cannot sync in {}", c.channel)
    }
    ensure!(
        (200..300).contains(&status),
        "sync import returned {status}: {result}"
    );
    let id = text(&result["message"]);
    ensure!((1..=128).contains(&id.len()), "invalid import reference");
    Ok(id.to_owned())
}
async fn records(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let post = draft(c, "1");
    let id = import(c, &post, cleanup).await?;
    let message = c.read(&id).await?;
    let actor = format!(
        "{}+{}",
        text(&c.me["principal"]),
        text(&post["author"]["id"])
    );
    ensure!(
        message["by"]["actor"] == actor
            && message["by"]["principal"] == c.me["principal"]
            && message["by"]["profile"] == post["author"]["id"],
        "unexpected author identity"
    );
    ensure!(
        message["author"]["name"] == post["author"]["name"] && message["author"]["via"].is_object(),
        "missing author or importer"
    );
    let thread = text(&post["origin"]["thread"]);
    ensure!(
        message["from"] == KEY && message["origin"]["thread"] == thread,
        "missing import provenance"
    );
    let found = c
        .get(&format!("/sync/find?thread={}&message=1", enc(thread)))
        .await?;
    ensure!(
        found["message"] == id && found["thread"].is_string(),
        "failed lookup by platform ID"
    );
    let linked = c
        .get(&format!("/sync/threads/{}", enc(text(&found["thread"]))))
        .await?;
    ensure!(linked["root"] == id, "wrong thread root");
    let mut retry = post.clone();
    retry.as_object_mut().unwrap().remove("origin");
    retry.as_object_mut().unwrap().remove("labels");
    ensure!(
        c.post(IMPORT, retry).await?["message"] == id,
        "duplicate import"
    );
    let mut conflict = post.clone();
    conflict.as_object_mut().unwrap().remove("id");
    conflict["origin"]["message"] = json!("3");
    cleanup.push(change(&conflict, "delete"));
    c.expect(IMPORT, conflict, 409, "already_synced").await?;
    let target = format!("{KEY}:{}:2", c.label);
    let external = json!({"thread":target,"message":"2"});
    c.post(RECEIPT,json!({"kind":"thread","message":id,"target":target,"targetKind":"thread","cause":"request"})).await?;
    c.post(
        RECEIPT,
        json!({"kind":"message","message":id,"target":target,"external":external}),
    )
    .await?;
    let got = c.get(&format!("/sync/copies?message={}", enc(&id))).await?;
    ensure!(
        got["copies"][&id][&target] == external,
        "missing message receipt"
    );
    let synced = c.get(&format!("/messages/{id}/sync")).await?;
    ensure!(
        rows(&synced["targets"])
            .iter()
            .any(|r| r["target"] == target && r["message"] == "2"),
        "missing synced target"
    );
    c.expect(
        &format!(
            "/links?url={}",
            enc(&format!("https://conformance.invalid/{}", c.label))
        ),
        Value::Null,
        404,
        "message_not_found",
    )
    .await
}
async fn linked_file(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let bytes = format!("conformance {}: a linked file\n", c.label);
    let name = "conformance-linked.txt";
    let response = c
        .request("POST", "/attachments")
        .header("x-board-filename", name)
        .header("content-type", "text/plain")
        .body(bytes.clone())
        .send()
        .await?;
    if response.status().as_u16() == 501 {
        bail!("skip: this board has no attachments")
    }
    let file = response.error_for_status()?.json::<Value>().await?["attachment"].clone();
    let file_id = text(&file["id"]);
    ensure!(!file_id.is_empty(), "missing upload ID");
    let mut post = draft(c, "linked");
    let url = format!("https://conformance.invalid/{}/linked", c.label);
    post["text"] = json!(format!("conformance: see {url}"));
    post["links"] = json!([{"url":url,"message":null,"unavailable":null,"snapshot":{"author":"Conformance","text":"a linked message","createdAt":null,"files":[{"name":name,"url":null,"attachment":file_id}]}}]);
    let id = import(c, &post, cleanup).await?;
    let message = c.read(&id).await?;
    let attachment = &message["links"][0]["snapshot"]["files"][0]["attachment"];
    ensure!(
        *attachment
            == json!({"id":file_id,"name":file["name"],"size":file["size"],"type":file["type"]}),
        "missing linked file metadata"
    );
    ensure!(
        message["attachments"] == json!([]),
        "linked file is counted as a message attachment"
    );
    let download = c
        .request("GET", &format!("/attachments/{}", enc(file_id)))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    ensure!(
        download.as_ref() == bytes.as_bytes(),
        "linked file contents changed"
    );
    let mut updated = change(&post, "links");
    updated["links"] = post["links"].clone();
    updated["links"][0]["snapshot"]["files"][0]
        .as_object_mut()
        .unwrap()
        .remove("attachment");
    c.post(IMPORT, updated).await?;
    ensure!(
        c.read(&id).await?["links"][0]["snapshot"]["files"][0]
            .get("attachment")
            .is_none(),
        "link still carries a file"
    );
    Ok(())
}
async fn actor(c: &Ctx, id: &str) -> Result<Value> {
    let page = c.get(&format!("/actors?id={}", enc(id))).await?;
    rows(&page["actors"])
        .iter()
        .find(|a| a["id"] == id)
        .cloned()
        .context("actor not listed")
}
async fn mentioned(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let who = user(c, "cc");
    let uid = text(&who["id"]);
    let mut post = draft(c, "mentioned");
    post["text"] = json!(format!("conformance: cc @[{uid}]"));
    post["mentioned"] = json!([who]);
    let msg = import(c, &post, cleanup).await?;
    let profile = format!("{}+{uid}", text(&c.me["principal"]));
    ensure!(
        c.read(&msg).await?["text"] == format!("conformance: cc @[{profile}]"),
        "mention did not use the scoped actor ID"
    );
    ensure!(
        actor(c, &profile).await?["name"] == who["name"],
        "missing mentioned user"
    );
    Ok(())
}
async fn person(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let person = "local:user:conformance";
    for (name, op) in [
        ("linked", ""),
        ("unlinked", "edit"),
        ("unfurled", "links"),
        ("deleted", "delete"),
    ] {
        let mut post = draft(c, &format!("person-{name}"));
        let who = user(c, name);
        post["author"] = who.clone();
        post["author"]["person"] = json!(person);
        let id = import(c, &post, cleanup).await?;
        let profile = format!("{}+{}", text(&c.me["principal"]), text(&who["id"]));
        if op.is_empty() {
            let m = c.read(&id).await?;
            ensure!(
                m["author"]["person"] == person
                    && m["by"]["actor"] != person
                    && m["by"]["principal"] != person
                    && m["author"]["kind"] == "external",
                "wrong platform identity"
            );
            ensure!(
                actor(c, &profile).await?["person"] == person,
                "actor lacks person"
            );
        } else {
            let mut update = change(&post, op);
            update["author"] = who.clone();
            cleanup.last_mut().unwrap()["author"] = who;
            if op == "links" {
                update["links"] = json!([])
            }
            if op == "edit" {
                update["text"] = json!("conformance: author without a person")
            }
            c.post(IMPORT, update.clone()).await?;
            if op == "edit" {
                let m = c.read(&id).await?;
                ensure!(
                    m["text"] == update["text"] && m["author"].get("person").is_none(),
                    "edit retained a person"
                );
            }
            ensure!(
                actor(c, &profile).await?.get("person").is_none(),
                "{op} retained a person"
            );
        }
    }
    Ok(())
}
fn event(c: &Ctx, thread: &str, number: &str) -> Value {
    json!({"id":format!("conformance-inbox-{}-{number}",c.label),
        "event":{"kind":"message","channel":format!("{KEY}:{}",c.label),"thread":thread,"subthread":null,"message":number,"isRoot":number=="1",
            "text":format!("conformance: inbox event {number}"),"context":null,"author":user(c,"")},
        "raw":{"conformance":c.label,"message":number}})
}
async fn pull(c: &Ctx, thread: &str) -> Result<Vec<Value>> {
    let response = c.get(&format!("{INBOX}/next?limit=50")).await?;
    Ok(rows(&response["items"])
        .iter()
        .filter(|item| item["thread"] == thread)
        .cloned()
        .collect())
}
async fn inbox(c: &Ctx, long: bool) -> Result<()> {
    let thread = format!("{KEY}:{}:{}", c.label, if long { "long" } else { "inbox" });
    let mut pushed = [event(c, &thread, "1"), event(c, &thread, "2")];
    if long {
        for (index, item) in pushed.iter_mut().enumerate() {
            let kind = if index == 0 { "message" } else { "edited" };
            let status = if index == 0 { "Building" } else { "Ready" };
            let base = format!("conformance-inbox-{}-long-{kind}-", c.label);
            item["id"] = json!(format!("{base:x<300}"));
            item["raw"] = Value::Null;
            let body = &mut item["event"];
            body["kind"] = json!(kind);
            body["message"] = json!("1");
            body["text"] = json!(format!(
                "conformance: {status}\n{}",
                "| project | deployment | preview | updated |\n".repeat(250)
            ));
            if index == 1 {
                body.as_object_mut().unwrap().remove("isRoot");
                body.as_object_mut().unwrap().remove("context");
            }
            c.post(INBOX, json!({"events":[item]})).await?;
        }
        let mut too_long = pushed[1].clone();
        too_long["id"] = json!(format!("{}x", text(&too_long["id"])));
        c.expect(INBOX, json!({"events":[too_long]}), 400, "")
            .await?;
    } else {
        c.post(INBOX, json!({"events":pushed})).await?;
        c.post(INBOX, json!({"events":[pushed[0]]})).await?;
    }
    for input in pushed {
        let items = pull(c, &thread).await?;
        ensure!(
            items.len() == 1,
            "expected one outstanding lease, got {}",
            items.len()
        );
        let item = &items[0];
        ensure!(
            item["event"]["message"] == input["event"]["message"]
                && item["event"]["kind"] == input["event"]["kind"],
            "wrong inbox event"
        );
        ensure!(
            item["event"]["text"] == input["event"]["text"] && item["raw"] == input["raw"],
            "changed inbox payload"
        );
        c.post(
            &format!("{INBOX}/{}/ack", enc(text(&item["id"]))),
            json!({"lease":item["lease"]}),
        )
        .await?;
    }
    ensure!(pull(c, &thread).await?.is_empty(), "duplicate inbox event");
    Ok(())
}
async fn narrowed(c: &Ctx, cleanup: &mut Vec<Value>) -> Result<()> {
    let root = c.root("conformance: narrowed sync").await?;
    let restricted = c.can(&format!("{}=all", c.channel));
    let mut post = draft(c, "narrowed");
    post.as_object_mut().unwrap().remove("id");
    let thread = text(&post["origin"]["thread"]).to_owned();
    cleanup.push(change(&post, "delete"));
    restricted.expect(IMPORT, post, 403, "forbidden").await?;
    restricted
        .expect(
            RECEIPT,
            json!({"kind":"failed","message":root,"target":thread,"error":"conformance"}),
            403,
            "forbidden",
        )
        .await?;
    let mut input = event(c, &thread, "1");
    let source = format!("conformance-narrowed-{}", c.label);
    input["id"] = json!(source);
    restricted
        .expect(INBOX, json!({"events":[input]}), 403, "forbidden")
        .await?;
    restricted
        .expect(
            &format!("{INBOX}/next?limit=1"),
            Value::Null,
            403,
            "forbidden",
        )
        .await?;
    restricted
        .expect(
            &format!("{INBOX}/{source}/ack"),
            json!({"lease":"conformance"}),
            403,
            "forbidden",
        )
        .await
}
