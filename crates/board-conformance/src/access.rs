//! Checks that exercise personal inbox state, grant arbitration, and typed messages.
use super::*;

pub(super) async fn check(c: &Ctx, i: usize) -> Result<()> {
    match i {
        83..=96 => inbox(c, i).await,
        103..=117 => grants(c, i).await,
        118..=122 => schemas(c, i).await,
        _ => bail!("unknown access check {i}"),
    }
}

async fn item(r: &Ctx, id: &str) -> Result<Value> {
    let page = r.get("/me/inbox?limit=100").await?;
    Ok(rows(&page["items"])
        .iter()
        .find(|it| it["thread"] == id && it["message"].is_null())
        .cloned()
        .unwrap_or_default())
}
async fn arrived(r: &Ctx, id: &str) -> Result<Value> {
    let entry = item(r, id).await?;
    ensure!(
        entry["thread"] == id,
        "no item for #{id} in the reader's inbox"
    );
    Ok(entry)
}
async fn change(r: &Ctx, id: &str, action: &str, extra: Value) -> Result<Value> {
    let mut body = extra;
    body["id"] = json!(id);
    let mut answer = r.post(&format!("/me/inbox{action}"), body).await?;
    Ok(if action == "/remove" {
        answer["removed"].take()
    } else {
        answer["item"].take()
    })
}
async fn follow(r: &Ctx, id: &str, on: bool) -> Result<Value> {
    let path = if on {
        "/me/inbox/follow"
    } else {
        "/me/inbox/unfollow"
    };
    let mut answer = r.post(path, json!({"thread":id})).await?;
    Ok(if on {
        answer["follow"].take()
    } else {
        answer["unfollowed"].take()
    })
}
async fn follows(r: &Ctx, id: &str) -> Result<Value> {
    let page = r.get("/me/inbox/follows?limit=100").await?;
    Ok(rows(&page["follows"])
        .iter()
        .find(|f| f["thread"] == id)
        .cloned()
        .unwrap_or_default())
}
async fn make_task(c: &Ctx, mut body: Value) -> Result<String> {
    body["channel"] = json!(c.channel);
    body["text"] = json!("conformance: inbox task");
    body["labels"] = c.labels.clone();
    body["noSync"] = json!(true);
    let result = c.post("/tasks", body).await?;
    Ok(result["task"]["id"]
        .as_str()
        .context("task has no id")?
        .to_owned())
}
async fn finish(c: &Ctx, id: &str) -> Result<()> {
    let mut lease = c
        .post(&format!("/tasks/{id}/claim"), json!({"lease":60}))
        .await?;
    c.post(&format!("/tasks/{id}/complete"), lease["claim"].take())
        .await?;
    Ok(())
}

async fn inbox(c: &Ctx, i: usize) -> Result<()> {
    let reader = if i == 95 {
        c.profile(&format!("conformance/{}", c.label))
    } else {
        c.profile("conformance")
    };
    let r = &reader;
    let me = r.get("/me").await?;
    let actor = text(&me["actor"]);
    if actor.is_empty() || me["actor"] == c.me["actor"] {
        bail!("skip: this credential writes as one actor only")
    }
    let mention = format!("conformance: for @[{actor}]");
    let channel = json!({"channel":c.channel});
    let initial = r.get("/me/inbox?limit=1").await?;
    let subscribe = matches!(i, 85 | 86);
    let already = subscribe
        && rows(&r.get("/me/inbox/follows").await?["follows"])
            .iter()
            .any(|f| f["channel"] == c.channel);
    if subscribe && !already {
        let f = r.post("/me/inbox/follow", channel.clone()).await?;
        ensure!(f["follow"]["by"] == "asked" && f["follow"]["channel"] == c.channel);
    }
    let start = c.posted.lock().unwrap().len();
    let result: Result<()> = async {
        match i {
            83 => {
                let id = c.root(&mention).await?;
                let first = arrived(r, &id).await?;
                ensure!(
                    first["first"]["id"] == id
                        && first["last"]["id"] == id
                        && first["reader"] == actor
                );
                ensure!(
                    first["unread"] == 1 && rows(&first["reasons"]).contains(&json!("mention"))
                );
                let next = c.reply(&id, &mention).await?;
                let second = arrived(r, &id).await?;
                ensure!(second["unread"] == 2 && second["last"]["id"] == next);
                let all = r.get("/me/inbox?limit=100").await?;
                ensure!(
                    rows(&all["items"])
                        .iter()
                        .filter(|it| it["thread"] == id)
                        .count()
                        == 1
                );
                ensure!(
                    item(c, &id).await?.is_null(),
                    "a writer received their own message"
                );
            }
            84 => {
                let id = c.root("conformance: thread before a mention").await?;
                c.reply(&id, "before the mention").await?;
                c.reply(&id, &mention).await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
                ensure!(follows(r, &id).await?["by"] == "mentioned");
                ensure!(follow(r, &id, true).await?["by"] == "mentioned");
                c.reply(&id, "after the mention").await?;
                let next = arrived(r, &id).await?;
                ensure!(next["unread"] == 2 && rows(&next["reasons"]).contains(&json!("thread")));
                ensure!(follow(r, &id, false).await? == true);
                ensure!(follows(r, &id).await?.is_null());
                c.reply(&id, "after leaving").await?;
                ensure!(arrived(r, &id).await?["unread"] == 2);
                c.reply(&id, &mention).await?;
                ensure!(arrived(r, &id).await?["unread"] == 3);
                ensure!(follows(r, &id).await?["by"] == "mentioned");
            }
            85 => {
                let id = c.root("conformance: followed channel").await?;
                let entry = arrived(r, &id).await?;
                ensure!(
                    entry["unread"] == 1 && rows(&entry["reasons"]).contains(&json!("channel"))
                );
                let own = r.root("conformance: written by reader").await?;
                ensure!(item(r, &own).await?.is_null());
                ensure!(follows(r, &own).await?["by"] == "posted");
                if !already {
                    r.post("/me/inbox/unfollow", channel.clone()).await?;
                }
                c.reply(&own, "reply to the reader").await?;
                let next = arrived(r, &own).await?;
                ensure!(next["unread"] == 1 && rows(&next["reasons"]).contains(&json!("thread")));
                r.reply(&own, "the reader answers").await?;
                ensure!(arrived(r, &own).await?["unread"] == 0);
            }
            86 => {
                let id = c.root("conformance: a thread to leave").await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
                ensure!(follow(r, &id, false).await? == true);
                ensure!(change(r, &id, "/remove", json!({})).await? == true);
                c.reply(&id, "quiet").await?;
                ensure!(item(r, &id).await?.is_null());
                c.reply(&id, &mention).await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
                ensure!(follows(r, &id).await?["by"] == "mentioned");
                c.reply(&id, "following again").await?;
                ensure!(arrived(r, &id).await?["unread"] == 2);
            }
            87 => {
                let id = r.root("conformance: followed by posting").await?;
                c.reply(&id, "one").await?;
                ensure!(change(r, &id, "/read", json!({})).await?["unread"] == 0);
                ensure!(arrived(r, &id).await?["unread"] == 0);
                ensure!(change(r, &id, "/remove", json!({})).await? == true);
                ensure!(item(r, &id).await?.is_null());
                c.reply(&id, "two").await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
                ensure!(follow(r, &id, false).await? == true);
                ensure!(follow(r, &id, false).await? == false);
                ensure!(change(r, &id, "/remove", json!({})).await? == true);
                c.reply(&id, "quiet").await?;
                c.reply(&id, &mention).await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
                r.reply(&id, "caught up").await?;
                c.reply(&id, "again").await?;
                ensure!(arrived(r, &id).await?["unread"] == 1);
            }
            88 => {
                let id = r.root("conformance: unread range").await?;
                let one = c.reply(&id, "one").await?;
                let two = c.reply(&id, "two").await?;
                ensure!(arrived(r, &id).await?["unreadFrom"] == one);
                ensure!(change(r, &one, "/read", json!({})).await?["unreadFrom"] == two);
                ensure!(arrived(r, &id).await?["unreadFrom"] == two);
                ensure!(change(r, &id, "/read", json!({})).await?["unreadFrom"].is_null());
                ensure!(
                    change(r, &one, "/read", json!({"unread":true})).await?["unreadFrom"] == one
                );
            }
            89 => {
                let id = c.root("conformance: add a thread").await?;
                let reply = c.reply(&id, "a separate item").await?;
                let entry = change(r, &id, "", json!({})).await?;
                ensure!(
                    entry["thread"] == id
                        && entry["message"].is_null()
                        && entry["last"]["id"] == reply
                );
                ensure!(entry["unreadFrom"] == reply && entry["unread"] == 1);
                let separate = change(r, &reply, "", json!({})).await?;
                ensure!(
                    separate["thread"] == id
                        && separate["message"] == reply
                        && separate["unreadFrom"] == reply
                );
                change(r, &id, "", json!({})).await?;
                let all = r.get("/me/inbox?limit=100").await?;
                ensure!(
                    rows(&all["items"])
                        .iter()
                        .filter(|it| it["thread"] == id)
                        .count()
                        == 2
                );
                ensure!(follows(r, &id).await?.is_null());
                c.reply(&id, "not followed").await?;
                c.reply(&id, &mention).await?;
                ensure!(arrived(r, &id).await?["unread"] == 2);
                let alone = change(r, &reply, "/read", json!({})).await?;
                ensure!(alone["message"] == reply && alone["unread"] == 0);
                ensure!(change(r, &id, "/read", json!({})).await?["unread"] == 0);
                ensure!(change(r, &reply, "/remove", json!({})).await? == true);
                ensure!(arrived(r, &id).await?["message"].is_null());
            }
            90 => {
                let id = c.root(&mention).await?;
                let until = "2099-01-01T01:00:00.000Z";
                ensure!(
                    change(r, &id, "/snooze", json!({"until":until})).await?["snoozed"] == until
                );
                ensure!(item(r, &id).await?.is_null());
                let sleeping = r.get("/me/inbox?snoozed=1&limit=100").await?;
                ensure!(
                    rows(&sleeping["items"])
                        .iter()
                        .any(|it| it["thread"] == id && it["snoozed"] == until)
                );
                c.reply(&id, "wake up").await?;
                let awake = arrived(r, &id).await?;
                ensure!(awake["snoozed"].is_null() && awake["unread"] == 2);
                change(r, &id, "/snooze", json!({"until":until})).await?;
                ensure!(
                    change(r, &id, "/snooze", json!({"until":null})).await?["snoozed"].is_null()
                );
            }
            91 => {
                let mut expected = vec![];
                for _ in 0..4 {
                    expected.push(c.root(&mention).await?)
                }
                expected.reverse();
                for limit in [50, 2] {
                    let path = format!(
                        "/me/inbox?label=conformance%3D{}&limit={limit}",
                        enc(&c.label)
                    );
                    let mut next = path.clone();
                    let mut found = vec![];
                    let mut cursors = HashSet::new();
                    loop {
                        let page = r.get(&next).await?;
                        ensure!(rows(&page["items"]).len() <= limit);
                        found.extend(
                            rows(&page["items"])
                                .iter()
                                .map(|it| text(&it["thread"]).to_owned()),
                        );
                        let Some(older) = page["older"].as_str() else {
                            break;
                        };
                        ensure!(cursors.insert(older.to_string()), "duplicate page cursor");
                        next = format!("{path}&before={}", enc(older));
                    }
                    ensure!(
                        found == expected,
                        "inbox page order {found:?} expected {expected:?}"
                    );
                }
                let page = r
                    .get(&format!(
                        "/me/inbox?label=conformance%3D{}&label=conformance-none%3Dyes",
                        enc(&c.label)
                    ))
                    .await?;
                ensure!(rows(&page["items"]).is_empty());
            }
            92 => {
                let first = make_task(c, json!({})).await?;
                let waiting = make_task(c, json!({"needs":[first]})).await?;
                follow(r, &waiting, true).await?;
                ensure!(item(r, &waiting).await?.is_null());
                finish(c, &first).await?;
                let ready = arrived(r, &waiting).await?;
                ensure!(
                    ready["unreadTask"] == "ready"
                        && ready["unread"] == 0
                        && ready["unreadFrom"].is_null()
                );
                ensure!(ready["first"]["task"]["state"] == "ready");
                ensure!(change(r, &waiting, "/read", json!({})).await?["unreadTask"].is_null());
                let given = make_task(c, json!({"for":actor})).await?;
                let received = arrived(r, &given).await?;
                ensure!(received["unreadTask"] == "assigned" && received["unread"] == 0);
                let own = make_task(r, json!({"for":actor})).await?;
                ensure!(item(r, &own).await?.is_null());
                let needed = make_task(c, json!({})).await?;
                let pending = make_task(c, json!({"needs":[needed],"for":actor})).await?;
                finish(c, &needed).await?;
                c.post(&format!("/tasks/{pending}/assign"), json!({"for":null}))
                    .await?;
                ensure!(arrived(r, &pending).await?["unreadTask"] == "ready");
            }
            93 => {
                let id = c.root(&mention).await?;
                let path = format!("/me/inbox/events?after={}", text(&initial["cursor"]));
                let page = r.get(&path).await?;
                let event = &page["events"][0];
                ensure!(
                    event["change"] == "arrived"
                        && event["item"]["reader"] == actor
                        && event["item"]["unread"] == 1
                );
                let before = r.get("/me/inbox?limit=1").await?;
                let marked = change(r, &id, "/read", json!({})).await?;
                let after = r.get("/me/inbox?limit=1").await?;
                ensure!(before["unread"].as_u64() == after["unread"].as_u64().map(|n| n + 1));
                let read = r
                    .get(&format!("/me/inbox/events?after={}", text(&page["cursor"])))
                    .await?;
                ensure!(
                    read["events"][0]["change"] == "read"
                        && read["events"][0]["item"]["version"] == marked["version"]
                );
                let combined = r.get(&path).await?;
                ensure!(
                    combined["events"][0]["change"] == "arrived"
                        && combined["events"][0]["item"]["unread"] == 0
                );
                change(r, &id, "/remove", json!({})).await?;
                let removed = r
                    .get(&format!("/me/inbox/events?after={}", text(&read["cursor"])))
                    .await?;
                let event = &removed["events"][0];
                ensure!(
                    event["type"] == "inbox.removed"
                        && event["thread"] == id
                        && event["reader"] == actor
                        && event["message"].is_null()
                );
                ensure!(
                    rows(
                        &r.get(&format!(
                            "/me/inbox/events?after={}",
                            text(&removed["cursor"])
                        ))
                        .await?["events"]
                    )
                    .is_empty()
                );
            }
            94 | 95 => {
                let other = if i == 95 {
                    c.profile("conformance")
                } else {
                    c.clone()
                };
                let before = other.get("/me/inbox?limit=1").await?;
                if i == 95 {
                    r.root("conformance: nested reader").await?;
                }
                let id = c.root(&mention).await?;
                ensure!(arrived(r, &id).await?["reader"] == actor);
                ensure!(item(&other, &id).await?.is_null());
                let events = other
                    .get(&format!(
                        "/me/inbox/events?after={}",
                        text(&before["cursor"])
                    ))
                    .await?;
                ensure!(
                    !rows(&events["events"])
                        .iter()
                        .any(|e| e["thread"] == id || e["item"]["thread"] == id)
                );
            }
            96 => {
                let id = c.root(&mention).await?;
                let reply = c.reply(&id, "a reply").await?;
                let elsewhere = c.root("not in anyone's inbox").await?;
                let marked = change(r, &reply, "/read", json!({})).await?;
                ensure!(marked["thread"] == id && marked["message"].is_null());
                r.expect(
                    "/me/inbox/read",
                    json!({"id":elsewhere}),
                    404,
                    "not_in_inbox",
                )
                .await?;
                r.expect(
                    "/me/inbox/snooze",
                    json!({"id":elsewhere,"until":"2099-01-01T01:00:00.000Z"}),
                    404,
                    "not_in_inbox",
                )
                .await?;
                ensure!(change(r, &elsewhere, "/remove", json!({})).await? == false);
                let narrowed = r.can(&format!("{}/elsewhere=read", c.channel));
                ensure!(item(&narrowed, &id).await?.is_null());
                narrowed
                    .expect("/me/inbox", json!({"id":id}), 404, "message_not_found")
                    .await?;
                narrowed
                    .expect(
                        "/me/inbox/follow",
                        json!({"thread":id}),
                        404,
                        "message_not_found",
                    )
                    .await?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }
    .await;
    if subscribe && !already {
        r.post("/me/inbox/unfollow", channel).await?;
    }
    let ids = c.posted.lock().unwrap()[start..].to_vec();
    for id in ids.into_iter().rev() {
        let _ = change(r, &id, "/remove", json!({})).await;
        let _ = follow(r, &id, false).await;
    }
    result
}

/// Keep the IDs from this run only, so a failed assertion can still unwind
/// the grants it created and leave the existing grants untouched.
#[derive(Default)]
struct Made(Vec<String>);
impl Made {
    fn track(&mut self, row: &Value) -> Result<()> {
        self.0
            .push(row["id"].as_str().context("grant has no ID")?.to_owned());
        Ok(())
    }
    async fn make(&mut self, c: &Ctx, body: Value) -> Result<Value> {
        let mut answer = c.post("/grants", body).await?;
        self.track(&answer["grant"])?;
        Ok(answer["grant"].take())
    }
    async fn deny(&mut self, c: &Ctx, body: Value) -> Result<()> {
        let (status, v) = c.send("/grants", body).await?;
        if v["grant"].is_object() {
            self.track(&v["grant"])?;
        }
        ensure!(
            status == 403,
            "creating a grant beyond the caller's scope returned {status}"
        );
        Ok(())
    }
    async fn keep(&mut self, c: &Ctx, pattern: &str) -> Result<()> {
        if let Some(me) = own_subject(c)? {
            self.make(c, json!({"principals":[me],"can":{(pattern):"all"}}))
                .await?;
        }
        Ok(())
    }
    async fn cleanup(self, c: &Ctx) -> Result<()> {
        let mut failed = Vec::new();
        for id in self.0.into_iter().rev() {
            if let Err(e) = c
                .post(&format!("/grants/{}/revoke", enc(&id)), json!({}))
                .await
            {
                failed.push(format!("{id}: {e}"))
            }
        }
        ensure!(failed.is_empty(), "could not revoke grants: {failed:?}");
        Ok(())
    }
}
async fn listed(c: &Ctx, id: &str) -> Result<Value> {
    let page = c.get("/grants").await?;
    Ok(rows(&page["grants"])
        .iter()
        .find(|v| v["id"] == id)
        .cloned()
        .unwrap_or_default())
}
async fn explain(c: &Ctx, channel: &str, project: &str, env: &str) -> Result<Value> {
    c.get(&format!(
        "/grants/explain?channel={}&project={}&environment={}",
        enc(channel),
        enc(project),
        enc(env)
    ))
    .await
}
fn own_subject(c: &Ctx) -> Result<Option<Value>> {
    let who = text(&c.me["principal"]);
    if who.starts_with("board:") {
        return Ok(None);
    }
    if let Some((_, user)) = who.split_once(":user:") {
        return Ok(Some(json!({"kind":"user","userId":user})));
    }
    if let Some((project, env)) = who
        .split_once(":project:")
        .and_then(|(_, v)| v.split_once(':'))
    {
        return Ok(Some(
            json!({"kind":"project","project":project,"environments":[env]}),
        ));
    }
    if let Some((_, app)) = who.split_once(":app:") {
        return Ok(Some(json!({"kind":"app","app":app})));
    }
    bail!("skip: this principal cannot keep manage at a path that closes to everyone")
}

async fn grants(c: &Ctx, i: usize) -> Result<()> {
    match i {
        108 => bail!("skip: a local board has no viewer role to cap a grant"),
        109 => bail!("skip: a local board has no apps to look up"),
        116 => {
            bail!("skip: a member locked out of the test path could not lift that lock afterward")
        }
        117 => bail!("skip: cross-team grants are unspecified"),
        _ => {}
    }
    let (status, _) = c.send("/grants", Value::Null).await?;
    if status == 403 {
        bail!("skip: this token cannot list grants")
    }
    ensure!(status == 200, "GET /grants returned {status}");
    let mut made = Made::default();
    let subtree = format!("{}/grants/", c.channel);
    let ci = format!("{subtree}ci/");
    let project = format!("prj_conformance{}", c.label);
    let repository = format!("conformance/board-{}", c.label);
    let github = json!({"kind":"github","repository":repository});
    let preview = json!({"kind":"project","project":project,"environments":["preview"]});
    let prod = json!({"kind":"project","project":project,"environments":["production"]});
    let everyone = json!({"kind":"everyone"});
    let spec = |principal: &Value, can: Value| json!({"principals":[principal],"can":can});
    let probe = spec(&preview, json!({(&ci):["post"]}));
    let result: Result<()> = async {
        match i {
            103 => {
                let row = made.make(c, probe).await?;
                let id = text(&row["id"]);
                ensure!(
                    row["principals"][0]["kind"] == "project"
                        && row["principals"][0]["projectId"] == project
                );
                ensure!(listed(c, id).await? == row);
                ensure!(
                    c.post(&format!("/grants/{id}/revoke"), json!({})).await?["revoked"] == true
                );
                ensure!(listed(c, id).await?.is_null());
                made.0.clear();
            }
            104 => {
                let first = made.make(c, probe.clone()).await?;
                let second = made.make(c, probe).await?;
                ensure!(first["id"] != second["id"]);
                let id = text(&first["id"]);
                let path = format!("/grants/{id}/update");
                let mut updated = c
                    .post(
                        &path,
                        json!({"add":[github,prod],"can":{(&ci):["read","post"]}}),
                    )
                    .await?;
                let row = updated["grant"].take();
                ensure!(row["id"] == id && row["can"] == json!({(&ci):["read","post"]}));
                ensure!(row["principals"][0]["environments"] == json!(["production", "preview"]));
                ensure!(row["principals"][1]["repository"] == repository);
                ensure!(listed(c, id).await? == row);
                let next = c
                    .post(
                        &path,
                        json!({"remove":[{"kind":"project","project":project}]}),
                    )
                    .await?;
                ensure!(
                    rows(&next["grant"]["principals"]).len() == 1
                        && next["grant"]["principals"][0]["kind"] == "github"
                );
                ensure!(listed(c, text(&second["id"])).await? == second);
            }
            105 => {
                let can = json!({(&subtree):["read"],(format!("{subtree}hidden/")):[]});
                let mut both = preview.clone();
                both["environments"] = json!(["production", "preview"]);
                let row = made.make(c, spec(&both, can.clone())).await?;
                let listed = listed(c, text(&row["id"])).await?;
                ensure!(row["can"] == can && listed["can"] == can);
                ensure!(listed["principals"][0]["environments"] == both["environments"]);
            }
            106 => {
                let closed = format!("{subtree}closed/");
                let path = format!("{closed}thread");
                made.keep(c, &closed).await?;
                made.make(c, spec(&prod, json!({(&subtree):["read","post"]})))
                    .await?;
                let lock = made.make(c, spec(&everyone, json!({(&closed):[]}))).await?;
                let shut = explain(c, &path, &project, "production").await?;
                ensure!(
                    shut["pattern"] == closed
                        && shut["level"] == "everyone"
                        && shut["can"] == json!([])
                );
                ensure!(
                    rows(&shut["over"]).contains(&json!(subtree))
                        && shut["grants"][0]["id"] == lock["id"]
                );
                let read = made
                    .make(c, spec(&prod, json!({(&closed):["read"]})))
                    .await?;
                let post = made
                    .make(c, spec(&prod, json!({(&closed):["post"]})))
                    .await?;
                let open = explain(c, &path, &project, "production").await?;
                ensure!(
                    open["pattern"] == closed
                        && open["level"] == "principal"
                        && open["can"] == json!(["read", "post"])
                );
                ensure!(
                    rows(&open["grants"]).len() == 2
                        && rows(&open["grants"]).contains(&read)
                        && rows(&open["grants"]).contains(&post)
                );
            }
            107 => {
                let inner = format!("{subtree}inner/");
                let path = format!("{inner}thread");
                made.keep(c, &inner).await?;
                made.make(c, spec(&everyone, json!({(&inner):["read"]})))
                    .await?;
                let outsider = c
                    .get(&format!(
                        "/grants/explain?channel={}&github={}",
                        enc(&path),
                        enc(&repository)
                    ))
                    .await?;
                ensure!(outsider["pattern"].is_null() && outsider["can"] == json!([]));
                if c.discovery["team_id"].is_null() {
                    bail!("skip: this board names no team for all-projects")
                }
                made.keep(c, &subtree).await?;
                let group = json!({"kind":"all-projects","environments":["production"]});
                made.make(c, spec(&group, json!({(&subtree):["read","post"]})))
                    .await?;
                let locked = explain(c, &path, &project, "production").await?;
                ensure!(locked["level"] == "everyone" && locked["can"] == json!(["read"]));
                let winner = made
                    .make(c, spec(&group, json!({(&inner):["post"]})))
                    .await?;
                let opened = explain(c, &path, &project, "production").await?;
                ensure!(
                    opened["level"] == "group"
                        && opened["can"] == json!(["post"])
                        && opened["grants"][0] == winner
                );
            }
            110 => {
                let inner = format!("{subtree}inner/");
                let poster = c.can("*=read,post");
                let grant = made.make(c, probe.clone()).await?;
                let id = text(&grant["id"]);
                made.deny(&poster, probe.clone()).await?;
                poster
                    .expect(
                        &format!("/grants/{id}/update"),
                        json!({"can":{(&ci):["read"]}}),
                        403,
                        "",
                    )
                    .await?;
                poster
                    .expect(&format!("/grants/{id}/revoke"), json!({}), 403, "")
                    .await?;
                let manager = c.can(&format!("*=read,post,react,label,sync;{inner}=all"));
                let permitted = made
                    .make(&manager, spec(&preview, json!({(&inner):["read"]})))
                    .await?;
                let id = text(&permitted["id"]);
                made.deny(&manager, spec(&preview, json!({(&subtree):["read"]})))
                    .await?;
                manager
                    .expect(
                        &format!("/grants/{id}/update"),
                        json!({"can":{(&subtree):["read"]}}),
                        403,
                        "",
                    )
                    .await?;
                manager.expect("/grants", Value::Null, 403, "").await?;
                ensure!(
                    manager
                        .post(&format!("/grants/{id}/revoke"), json!({}))
                        .await?["revoked"]
                        == true
                );
            }
            111 => {
                let secret = format!("{subtree}secret/");
                let narrow = c.can(&format!("*=all;{secret}="));
                let wide = spec(&github, json!({(&subtree):["read"]}));
                made.deny(&narrow, wide.clone()).await?;
                made.keep(c, &secret).await?;
                made.make(c, spec(&everyone, json!({(&secret):[]}))).await?;
                made.deny(&narrow, wide).await?;
                made.make(&narrow, spec(&github, json!({(&ci):["post"]})))
                    .await?;
            }
            112 => {
                let open = format!("{subtree}open/");
                let narrow = c.can(&format!("*=all;{open}="));
                made.keep(c, &open).await?;
                made.make(c, spec(&everyone, json!({(&open):["read"]})))
                    .await?;
                made.deny(&narrow, spec(&github, json!({(&ci):["post"]})))
                    .await?;
            }
            113 => {
                let mut supported = probe;
                supported["lockMeOut"] = json!(true);
                made.make(c, supported).await?;
                let before = c.get("/grants").await?;
                let (status, v) = c
                    .send(
                        "/grants",
                        spec(&everyone, json!({(format!("{subtree}lockout/")):[]})),
                    )
                    .await?;
                if v["grant"].is_object() {
                    made.track(&v["grant"])?;
                    bail!("skip: the owner retains access to grant changes")
                }
                ensure!(status == 409 && v["error"]["code"] == "grant_lockout");
                ensure!(c.get("/grants").await? == before);
            }
            114 => {
                let pattern = format!("{subtree}batch/");
                made.make(
                    c,
                    spec(&preview, json!({(format!("{pattern}ci/")):["read"]})),
                )
                .await?;
                let lock = spec(&everyone, json!({(&pattern):[]}));
                let mut batch = vec![lock];
                if let Some(me) = own_subject(c)? {
                    batch.push(spec(&me, json!({(&pattern):"all"})))
                }
                batch.push(probe.clone());
                let result = c.post("/grants/batch", json!({"grants":batch})).await?;
                let mut ids = HashSet::new();
                // Lift the lock before revoking the row keeping this caller in.
                for grant in rows(&result["grants"]).iter().rev() {
                    made.track(grant)?;
                    ids.insert(text(&grant["id"]));
                }
                ensure!(ids.len() == batch.len());
                let before = c.get("/grants").await?;
                for (written, returned) in batch.iter().zip(rows(&result["grants"])) {
                    ensure!(written["principals"][0]["kind"] == returned["principals"][0]["kind"]);
                    ensure!(rows(&before["grants"]).contains(returned));
                }
                let invalid = spec(&preview, json!({(format!("{subtree}*/ci")):["post"]}));
                c.expect(
                    "/grants/batch",
                    json!({"grants":[probe,invalid]}),
                    400,
                    "invalid_grant",
                )
                .await?;
                ensure!(
                    before == c.get("/grants").await?,
                    "a rejected batch changed the grant list"
                );
            }
            115 => {
                let folder = format!("{subtree}kept/");
                let from = format!("{folder}channel");
                let to = format!("{subtree}moved");
                let taken = format!("{subtree}taken");
                let own = made.make(c, spec(&prod, json!({(&from):["post"]}))).await?;
                let under = made
                    .make(c, spec(&preview, json!({(&folder):["read"]})))
                    .await?;
                made.make(
                    c,
                    spec(&preview, json!({(format!("{taken}/")):["read","post"]})),
                )
                .await?;
                c.post("/channels", json!({"path":from})).await?;
                c.post("/channels/rename", json!({"from":from,"to":to}))
                    .await?;
                let moved: Result<()> = async {
                    let posts = explain(c, &to, &project, "production").await?;
                    ensure!(posts["pattern"] == to && posts["can"] == json!(["post"]));
                    let reads = explain(c, &to, &project, "preview").await?;
                    ensure!(
                        reads["pattern"] == format!("{to}/") && reads["can"] == json!(["read"])
                    );
                    ensure!(listed(c, text(&own["id"])).await?["can"] == json!({(&to):["post"]}));
                    ensure!(
                        listed(c, text(&under["id"])).await?["can"]
                            == json!({(&folder):["read"],(format!("{to}/")):["read"]})
                    );
                    c.expect(
                        "/channels/rename",
                        json!({"from":to,"to":taken}),
                        409,
                        "channel_granted",
                    )
                    .await?;
                    Ok(())
                }
                .await;
                c.post("/channels/rename", json!({"from":to,"to":from}))
                    .await?;
                moved?;
                ensure!(listed(c, text(&own["id"])).await?["can"] == own["can"]);
                ensure!(listed(c, text(&under["id"])).await?["can"] == under["can"]);
                ensure!(explain(c, &from, &project, "preview").await?["can"] == json!(["read"]));
            }
            _ => unreachable!(),
        }
        Ok(())
    }
    .await;
    made.cleanup(c).await?;
    result
}

fn definition() -> Value {
    json!({
        "name":"conformance","version":1,
        "description":"What the conformance kit registers, once on every board it checks.",
        "schema":{
            "type":"object","required":["run","outcome"],"additionalProperties":false,
            "properties":{
                "run":{"type":"string","minLength":1,"maxLength":64},
                "outcome":{"enum":["passed","failed"]},
                "checks":{"type":"array","maxItems":500,"items":{"type":"object","required":["name"],
                    "properties":{"name":{"type":"string"},"skipped":{"type":"boolean"}}}}
            }
        }
    })
}
fn fence(name: &str, data: Value) -> String {
    format!("~~~json#{name}\n{data}\n~~~")
}
async fn register(c: &Ctx) -> Result<Value> {
    let (status, v) = c.send("/schemas", definition()).await?;
    if status == 403 {
        bail!("skip: this token cannot register schemas")
    }
    ensure!(
        (200..300).contains(&status),
        "registering schema returned {status} {v}"
    );
    Ok(v)
}
async fn schemas(c: &Ctx, i: usize) -> Result<()> {
    let commit = "/schemas/git-commit@1";
    let name = "conformance@1";
    let path = format!("/schemas/{name}");
    match i {
        118 => {
            let all = c.get("/schemas").await?;
            let ordered = rows(&all["schemas"]);
            let builtins = ordered.iter().take_while(|s| s["builtIn"] == true).count();
            ensure!(builtins > 0 && ordered[builtins..].iter().all(|s| s["builtIn"] == false));
            let git = ordered
                .iter()
                .find(|s| s["id"] == "git-commit@1")
                .context("missing git-commit@1")?;
            ensure!(git["name"] == "git-commit" && git["version"] == 1 && git["builtIn"] == true);
            ensure!(git["by"].is_null() && git["at"].is_null());
            ensure!(c.get(commit).await?["schema"] == *git);
            c.expect(
                "/schemas/conformance-none@1",
                Value::Null,
                404,
                "schema_not_found",
            )
            .await?;
            c.expect(
                "/schemas/Not%20A%20Schema",
                Value::Null,
                400,
                "invalid_schema_id",
            )
            .await?;
        }
        119 => {
            let schema = register(c).await?["schema"].take();
            let spec = definition();
            ensure!(schema["id"] == name && schema["builtIn"] == false);
            for k in ["schema", "name", "version", "description"] {
                ensure!(schema[k] == spec[k], "schema differs in {k}")
            }
            let again = register(c).await?;
            ensure!(again["created"] == false && again["schema"] == schema);
            let mut changed = spec.clone();
            changed["schema"] =
                json!({"type":"object","required":["run"],"properties":{"run":{"type":"string"}}});
            c.expect("/schemas", changed, 409, "schema_immutable")
                .await?;
            let mut changed = spec;
            changed["description"] = json!("Something else.");
            c.expect("/schemas", changed, 409, "schema_immutable")
                .await?;
            ensure!(c.get(&path).await?["schema"] == schema);
            ensure!(
                rows(&c.get("/schemas").await?["schemas"])
                    .iter()
                    .filter(|s| s["id"] == name)
                    .count()
                    == 1
            );
        }
        120 => {
            let (status, v) = c
                .send(
                    "/schemas",
                    json!({"name":"git-commit","version":2,"schema":{"type":"object"}}),
                )
                .await?;
            if status == 403 {
                bail!("skip: this token cannot register schemas")
            }
            ensure!(status == 409 && v["error"]["code"] == "reserved_schema");
            for schema in [
                json!({"type":"string"}),
                json!({"type":"object","properties":{"next":{"$ref":"#"}}}),
                json!({"type":"object","properties":{"id":{"type":"string","pattern":"^(a+)+$"}}}),
                json!({"type":"object","properties":{"ids":{"type":"array","uniqueItems":true}}}),
            ] {
                c.expect(
                    "/schemas",
                    json!({"name":"conformance-invalid","version":1,"schema":schema}),
                    400,
                    "invalid_schema",
                )
                .await?;
            }
        }
        121 => {
            if let Err(e) = register(c).await
                && (!e.to_string().starts_with("skip: ") || c.get(&path).await.is_err())
            {
                return Err(e);
            }
            let data = json!({"run":c.label,"outcome":"passed","checks":[{"name":"a block","skipped":false}]});
            let expected = json!([{"schema":"conformance","version":1,"data":data}]);
            let block = fence(name, data);
            let prose = format!("conformance: a block among prose\n\n{block}\n\nand after it");
            let id = c.root(&prose).await?;
            let carried = c.read(&id).await?;
            ensure!(carried["text"] == prose && carried["blocks"] == expected);
            let only = c.root(&block).await?;
            ensure!(c.read(&only).await?["blocks"] == expected);
            let shown = c
                .root(&format!(
                    "~~~~\n{}\n~~~~",
                    fence(name, json!({"outcome":"maybe"}))
                ))
                .await?;
            ensure!(c.read(&shown).await?["blocks"] == json!([]));
            let none = c.root("conformance: no block").await?;
            ensure!(c.read(&none).await?["blocks"] == json!([]));
            for (schema, code) in [
                (name, "invalid_block"),
                ("conformance-none@1", "schema_not_found"),
            ] {
                let invalid = fence(schema, json!({"run":c.label,"outcome":"maybe"}));
                c.expect(
                    "/messages",
                    json!({"channel":c.channel,"text":invalid,"noSync":true}),
                    400,
                    code,
                )
                .await?;
            }
            let invalid = fence(name, json!({"outcome":"passed"}));
            c.expect(
                &format!("/messages/{only}/edit"),
                json!({"text":invalid}),
                400,
                "invalid_block",
            )
            .await?;
            ensure!(c.read(&only).await?["blocks"] == expected);
        }
        122 => {
            let scoped = c.can(&format!("{}=read,post", c.channel));
            ensure!(
                rows(&scoped.get("/schemas").await?["schemas"])
                    .iter()
                    .any(|s| s["id"] == "git-commit@1")
            );
            scoped.expect("/schemas", definition(), 403, "").await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}
