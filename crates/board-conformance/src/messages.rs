//! Live checks for the message, thread, feed, actor, and schedule protocol.
//! Every case produces its own inputs so that a failed check cannot satisfy
//! a later check by leaving a fixture behind.
use super::*;
use std::collections::HashSet;

fn contains(page: &Value, field: &str, id: &str) -> bool {
    rows(&page[field])
        .iter()
        .any(|v| v["id"] == id || v["message"]["id"] == id)
}
fn thread_ids(v: &Value) -> Vec<String> {
    rows(&v["threads"])
        .iter()
        .map(|item| text(&item["message"]["id"]).to_owned())
        .collect()
}
async fn threads(c: &Ctx, query: &str) -> Result<Vec<String>> {
    Ok(thread_ids(&c.get(&format!("/threads?{query}")).await?))
}
async fn head(c: &Ctx) -> Result<String> {
    let cursor = c.get("/events").await?["cursor"].clone();
    ensure!(cursor.is_string(), "missing event cursor");
    Ok(text(&cursor).to_owned())
}
async fn remove(c: &Ctx, id: &str) -> Result<()> {
    c.post(&format!("/messages/{id}/delete"), json!({})).await?;
    Ok(())
}
async fn say(c: &Ctx, channel: &str, words: &str) -> Result<String> {
    let post = c
        .post(
            "/messages",
            json!({"channel":channel,"text":words,"labels":c.labels,"noSync":true}),
        )
        .await?;
    Ok(post["message"]["id"]
        .as_str()
        .context("missing post ID")?
        .to_owned())
}

async fn mutations(c: &Ctx, i: usize) -> Result<()> {
    let id = c.root("conformance: a message").await?;
    let path = format!("/messages/{id}");
    let read = c.read(&id).await?;
    ensure!(
        read["id"] == id && read["version"].is_number(),
        "unreadable new root {id}"
    );
    match i {
        2 => ensure!(
            read["text"] == "conformance: a message" && read["re"].is_null(),
            "root text or re changed"
        ),
        3 => {
            let child = c.reply(&id, "first").await?;
            let grandchild = c.reply(&child, "second").await?;
            let page = c.get(&path).await?;
            ensure!(
                contains(&page, "replies", &child) && contains(&page, "replies", &grandchild),
                "reply missing"
            );
            let last = rows(&page["replies"]).last().context("no replies")?;
            ensure!(
                last["re"] == id && last["replyTo"] == child,
                "nested reply lost its target"
            );
        }
        4 => {
            let after = head(c).await?;
            let labeled = c
                .post(
                    "/messages",
                    json!({"re":id,"labels":{"reply":c.label},"text":"labeled","noSync":true}),
                )
                .await?;
            ensure!(labeled["message"]["labels"]["reply"] == c.label);
            let page = c
                .get(&format!("/events?re={id}&after={}", enc(&after)))
                .await?;
            let relevant = rows(&page["events"])
                .iter()
                .filter(|event| event["message"]["id"] == labeled["message"]["id"])
                .collect::<Vec<_>>();
            ensure!(
                relevant.len() == 1
                    && relevant[0]["type"] == "message.posted"
                    && relevant[0]["message"]["labels"]["reply"] == c.label,
                "labels must be written with the reply"
            );
        }
        5 => {
            let reply = json!({"re":id,"text":"only once","after":id,"noSync":true});
            let first = c.post("/messages", reply.clone()).await?;
            c.expect("/messages", reply.clone(), 409, "newer_message")
                .await?;
            remove(c, text(&first["message"]["id"])).await?;
            c.expect("/messages", reply, 409, "newer_message").await?;
            let next = |n| json!({"re":id,"text":format!("racing {n}"),"after":first["message"]["id"],"noSync":true});
            race(c, "/messages", [next(1), next(2), next(3)], "newer_message").await?;
            ensure!(
                rows(&c.get(&path).await?["replies"]).len() == 2,
                "expected one winner and one tombstone"
            );
        }
        6 => {
            let key = format!("conformance-{}", c.label);
            let input = json!({"id":key,"channel":c.channel,"text":"deduplicate","noSync":true,"labels":c.labels});
            let made = c.post("/messages", input.clone()).await?;
            let retry = c.post("/messages", input).await?;
            ensure!(
                made["message"]["id"].is_string()
                    && retry["message"]["id"] == made["message"]["id"]
            );
            ensure!(
                c.get(&format!("/posts/{key}")).await?["message"]["id"] == made["message"]["id"]
            );
            c.expect(
                &format!("/posts/{key}-never"),
                Value::Null,
                404,
                "post_not_found",
            )
            .await?;
        }
        7 => {
            let mut version = read["version"].as_u64().context("no version")?;
            for (op, body) in [
                ("edit", json!({"text":"edited"})),
                ("reactions", json!({"emoji":"eyes"})),
                ("labels", json!({"set":{"stage":"new"}})),
            ] {
                c.post(&format!("{path}/{op}"), body).await?;
                let next = c.read(&id).await?["version"]
                    .as_u64()
                    .context("no version")?;
                ensure!(next > version, "{op} did not advance version");
                version = next;
            }
        }
        8 => {
            let route = format!("{path}/labels");
            let update = |n| json!({"if":{"owner":null},"set":{"owner":format!("worker-{n}")}});
            let winner = race(
                c,
                &route,
                [update(1), update(2), update(3)],
                "label_conflict",
            )
            .await?;
            let owner = format!("worker-{}", winner + 1);
            ensure!(
                c.read(&id).await?["labels"]["owner"] == owner,
                "lost winning label"
            );
            c.expect(
                &route,
                json!({"if":{"owner":"nobody"},"unset":["owner"]}),
                409,
                "label_conflict",
            )
            .await?;
            c.post(&route, json!({"if":{"owner":owner},"unset":["owner"]}))
                .await?;
            ensure!(c.read(&id).await?["labels"].get("owner").is_none());
        }
        9 => {
            let rev = &read["revision"];
            ensure!(rev.is_number());
            c.post(&format!("{path}/reactions"), json!({"emoji":"eyes"}))
                .await?;
            c.post(&format!("{path}/labels"), json!({"set":{"stage":"new"}}))
                .await?;
            ensure!(c.read(&id).await?["revision"] == *rev);
            let route = format!("{path}/edit");
            let edit = |n| json!({"text":format!("revision {n}"),"revision":rev});
            let winner = race(c, &route, [edit(1), edit(2), edit(3)], "revision_conflict").await?;
            let current = c.read(&id).await?;
            ensure!(
                current["revision"] != *rev
                    && current["text"] == format!("revision {}", winner + 1)
            );
            let delete = format!("{path}/delete");
            c.expect(&delete, json!({"revision":rev}), 409, "revision_conflict")
                .await?;
            c.post(&delete, json!({"revision":current["revision"]}))
                .await?;
            ensure!(c.read(&id).await?["deleted"] == true);
            c.expect(
                &route,
                json!({"text":"late","revision":current["revision"]}),
                409,
                "revision_conflict",
            )
            .await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn pages(c: &Ctx, i: usize) -> Result<()> {
    let ch = enc(&c.channel);
    let path = format!("/messages?channel={ch}");
    let base = c.get(&path).await?;
    let id = c.root("conformance: paging root").await?;
    let first = c.reply(&id, "older").await?;
    let second = c.reply(&id, "newer").await?;
    match i {
        10 => {
            let a = c
                .get(&format!(
                    "{path}&limit=2&after={}",
                    enc(text(&base["cursor"]))
                ))
                .await?;
            ensure!(
                rows(&a["messages"]).len() == 2
                    && a["messages"][0]["id"] == id
                    && a["messages"][1]["id"] == first
            );
            let b = c
                .get(&format!("{path}&after={}", enc(text(&a["cursor"]))))
                .await?;
            ensure!(b["messages"][0]["id"] == second);
        }
        11 => {
            let child = format!("{}/pages", c.channel);
            say(c, &child, "prefix").await?;
            let path = format!("/channels?prefix={ch}&limit=1");
            let mut page = c.get(&path).await?;
            let mut found = HashSet::new();
            loop {
                ensure!(rows(&page["channels"]).len() == 1, "expected one channel");
                let name = text(&page["channels"][0]["path"]);
                ensure!(
                    name.starts_with(&c.channel) && found.insert(name.to_owned()),
                    "channel prefix or duplicate: {name}"
                );
                if page["next"].is_null() {
                    break;
                }
                page = c
                    .get(&format!("{path}&after={}", enc(text(&page["next"]))))
                    .await?;
            }
            ensure!(found.contains(&c.channel) && found.contains(&child));
        }
        12 => {
            let latest = c.get(&format!("/messages/{id}?limit=1")).await?;
            ensure!(rows(&latest["replies"]).len() == 1 && latest["replies"][0]["id"] == second);
            let early = c.get(&format!("/messages/{id}?limit=1&after={id}")).await?;
            ensure!(early["replies"][0]["id"] == first);
            let later = c.get(&format!("/messages/{id}?after={first}")).await?;
            ensure!(rows(&later["replies"]).len() == 1 && later["replies"][0]["id"] == second);
        }
        13 => {
            let page = c.get(&format!("{path}&limit=2")).await?;
            ensure!(
                rows(&page["messages"]).len() == 2
                    && page["messages"][0]["id"] == first
                    && page["messages"][1]["id"] == second
            );
        }
        14 => {
            let page = c.get(&format!("/threads?channel={ch}")).await?;
            let t = rows(&page["threads"])
                .iter()
                .find(|item| item["message"]["id"] == id)
                .context("missing thread")?;
            ensure!(t["replies"] == 2 && t["last"]["id"] == second);
        }
        15 => {
            let b = c.root("paging B").await?;
            let d = c.root("paging C").await?;
            let mut page = c.get(&format!("/threads?channel={ch}&limit=2")).await?;
            ensure!(page["older"].is_string());
            let mut all = HashSet::new();
            loop {
                for key in thread_ids(&page) {
                    ensure!(all.insert(key), "duplicate paged thread")
                }
                if page["older"].is_null() {
                    break;
                }
                page = c
                    .get(&format!(
                        "/threads?channel={ch}&limit=50&before={}",
                        enc(text(&page["older"]))
                    ))
                    .await?;
            }
            ensure!([id, b, d].iter().all(|v| all.contains(v)));
        }
        16 => {
            c.root("another page").await?;
            let first = c.get(&format!("/threads?channel={ch}&limit=1")).await?;
            c.expect(
                &format!(
                    "/threads?channel={ch}&after={id}&before={}",
                    enc(text(&first["older"]))
                ),
                Value::Null,
                400,
                "invalid_request",
            )
            .await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn mentions(c: &Ctx, i: usize) -> Result<()> {
    let actor = text(&c.me["actor"]);
    let handle = text(&c.me["handle"]);
    let start = head(c).await?;
    let decoy = c.root("conformance: mentions no one").await?;
    let unknown = format!("nobody-{}", c.label);
    if i == 17 {
        let msg = c
            .post(
                "/messages",
                json!({"re":decoy,"text":format!("@{handle} and @{unknown}"),"noSync":true}),
            )
            .await?;
        ensure!(msg["message"]["text"] == format!("@[{actor}] and @{unknown}"));
        ensure!(
            rows(&msg["mentions"]).len() == 2
                && msg["mentions"][0]["actor"]["id"] == actor
                && msg["mentions"][1]["actor"].is_null()
        );
        return Ok(());
    }
    let expanded = i == 18 || i == 20;
    let body = if expanded {
        format!("@[{actor}+{unknown}] look")
    } else {
        let mut input = format!("conformance: @{handle} ");
        input.push_str(&"x".repeat(10_000 - input.encode_utf16().count()));
        input
    };
    let id = c.root(&body).await?;
    if !expanded {
        ensure!(
            c.read(&id).await?["text"] == body,
            "handle expansion should preserve a full-length text"
        )
    }
    let query = if expanded {
        format!("{handle}/")
    } else {
        actor.to_owned()
    };
    let (path, key) = if i <= 19 {
        (format!("/events?after={}&wait=0", enc(&start)), "events")
    } else {
        ("/threads?limit=500".to_owned(), "threads")
    };
    let page = c
        .get(&format!(
            "{path}&channel={}&mentions={}",
            enc(&c.channel),
            enc(&query)
        ))
        .await?;
    ensure!(
        contains(&page, key, &id) && !contains(&page, key, &decoy),
        "missing or spurious mention"
    );
    if expanded {
        let alone = c.get(&format!("{path}&mentions={}", enc(handle))).await?;
        ensure!(!contains(&alone, key, &id), "a bare handle matched a child");
    }
    Ok(())
}

async fn race(c: &Ctx, path: &str, inputs: [Value; 3], code: &str) -> Result<usize> {
    let [a, b, d] = inputs;
    let (x, y, z) = tokio::join!(c.send(path, a), c.send(path, b), c.send(path, d));
    let mut winner = None;
    for (i, result) in [x, y, z].into_iter().enumerate() {
        let (status, body) = result?;
        if (200..300).contains(&status) {
            ensure!(
                winner.replace(i).is_none(),
                "more than one concurrent write won at {path}"
            );
        } else {
            ensure!(
                status == 409 && body["error"]["code"] == code,
                "expected 409 {code}, got {status} {body}"
            );
        }
    }
    winner.context("every concurrent write lost")
}

async fn expect_threads(c: &Ctx, q: &str, want: &[&str]) -> Result<()> {
    let mut got = threads(c, q).await?;
    let mut ids = want.to_vec();
    ids.sort_unstable();
    got.sort_unstable();
    ensure!(got == ids, "threads?{q}: expected {ids:?}, got {got:?}");
    Ok(())
}
async fn search(c: &Ctx, i: usize) -> Result<()> {
    let ch = enc(&c.channel);
    let word = format!("pq{i}{}", c.label);
    let query = format!("channel={ch}&text={word}");
    let child = format!("{}/tasks", c.channel);
    match i {
        22 => {
            let a = c.root("Deploy FAILED at 100% on a_b").await?;
            let b = c.root("deploy failed at 1000 on axb").await?;
            c.reply(&b, "Crème Brûlée").await?;
            let q = format!("channel={ch}&label=conformance%3D{}&text=", c.label);
            for (phrase, ids) in [
                ("DEPLOY failed", vec![&*a, &*b]),
                ("100%", vec![&*a]),
                ("a_b", vec![&*a]),
                ("crème BRÛLÉE", vec![&*b]),
            ] {
                expect_threads(c, &format!("{q}{}", enc(phrase)), &ids).await?;
            }
            c.post(
                &format!("/messages/{b}/edit"),
                json!({"text":"deploy fixed"}),
            )
            .await?;
            expect_threads(c, &format!("{q}1000"), &[]).await?;
            expect_threads(c, &format!("{q}deploy%20fixed"), &[&b]).await?;
        }
        23 => {
            let root=c.post("/messages",json!({"channel":c.channel,"labels":{"kind":"parity","conformance":c.label},"text":"parity root","noSync":true})).await?;
            let id = text(&root["message"]["id"]);
            let response = c
                .profile("conformance")
                .post("/messages", json!({"re":id,"text":word,"noSync":true}))
                .await?;
            let author = &response["message"]["by"];
            let actor = enc(text(&author["actor"]));
            let principal = enc(text(&author["principal"]));
            for (extra, hit) in [
                (format!("by={actor}"), true),
                ("by=me".into(), false),
                (format!("by={principal}"), false),
                (format!("by={principal}/"), true),
                ("from=board".into(), true),
                ("from=slack".into(), false),
                (
                    format!("label=kind%3Dnope%7Cparity&label=conformance%3D{}", c.label),
                    true,
                ),
                (format!("by=nobody-{}", c.label), false),
                ("label=kind%3Dnope".into(), false),
            ] {
                let found = threads(c, &format!("{query}&{extra}")).await?;
                ensure!(
                    if hit { found == [id] } else { found.is_empty() },
                    "unexpected results with {extra}: {found:?}"
                );
            }
        }
        24 | 31 => {
            let a = c.root(&word).await?;
            let b = c.root(&word).await?;
            let d = say(c, &child, &word).await?;
            let suffix = if i == 24 {
                format!("text={word}")
            } else {
                format!("label=conformance%3D{}", c.label)
            };
            if i == 24 {
                expect_threads(c, &format!("re={a}&{suffix}"), &[&a]).await?;
                expect_threads(c, &format!("channel={ch}/&{suffix}"), &[&a, &b, &d]).await?;
                expect_threads(c, &format!("channel={}/&{suffix}", enc(&child)), &[&d]).await?;
            } else {
                let found = threads(c, &format!("channel={ch}/&{suffix}&limit=500")).await?;
                ensure!([a, b, d].iter().all(|id| found.contains(id)));
            }
        }
        25 => {
            let a = c.root("paging A").await?;
            c.reply(&a, &word).await?;
            c.reply(&a, "never mind").await?;
            let b = c.root(&word).await?;
            let d = c.root(&word).await?;
            c.reply(&b, &word).await?;
            let mut seen = HashSet::new();
            let mut cursor = String::new();
            let mut empty = 0;
            loop {
                let page = c.get(&format!("/threads?{query}&limit=1{cursor}")).await?;
                let ids = thread_ids(&page);
                ensure!(ids.len() <= 1);
                if ids.is_empty() {
                    empty += 1
                }
                for id in ids {
                    ensure!(seen.insert(id), "duplicate thread in text results")
                }
                let Some(older) = page["older"].as_str() else {
                    break;
                };
                ensure!(
                    empty <= 5 && seen.len() < 10,
                    "text query did not terminate"
                );
                cursor = format!("&before={}", enc(older));
            }
            ensure!(seen == HashSet::from([a, b, d]));
        }
        27 => {
            let said = format!("pqk{}", c.label);
            let a = c.root("mention A").await?;
            c.reply(&a, &format!("@{word}/agent please look at {said}"))
                .await?;
            c.reply(&a, "never mind").await?;
            let b = c.root(&format!("@{word} hello")).await?;
            c.root(&format!("\u{60}@{word}\u{60} in code")).await?;
            c.root(&format!("{said} with no mention")).await?;
            let d = c.root(&format!("@{word} in the root")).await?;
            c.reply(&d, &format!("{said} in a reply")).await?;
            let prefix = format!("channel={ch}&mentions={word}");
            for (suffix, ids) in [
                (String::new(), vec![&*b, &*d]),
                ("/".into(), vec![&*a, &*b, &*d]),
                ("/agent".into(), vec![&*a]),
                ("x".into(), vec![]),
                ("x/".into(), vec![]),
                (format!("/&text={said}"), vec![&*a]),
                (format!("&text={said}"), vec![]),
                ("&text=hello".into(), vec![&*b]),
            ] {
                expect_threads(c, &format!("{prefix}{suffix}"), &ids).await?;
            }
            expect_threads(c, &format!("channel={ch}/&mentions={word}/"), &[&a, &b, &d]).await?;
        }
        28 | 29 => {
            let apart = || sleep(Duration::from_millis(5));
            let target = if i == 28 { &c.channel } else { &child };
            say(c, target, &word).await?;
            apart().await;
            let d = c.root(&word).await?;
            apart().await;
            let a = c.root(&word).await?;
            apart().await;
            let b = say(c, target, &word).await?;
            apart().await;
            c.reply(&a, "unrelated").await?;
            apart().await;
            c.root("nothing here").await?;
            if i == 28 {
                let q = format!("{query}&after={a}");
                ensure!(threads(c, &q).await? == [&*b, &*a]);
                ensure!(threads(c, &format!("{q}&limit=1")).await? == [&*b]);
                ensure!(
                    threads(c, &format!("{query}zz&after={a}"))
                        .await?
                        .is_empty()
                );
            } else {
                let q = format!("channel={}/&text={word}&after=", enc(target));
                let first = c.get(&format!("/threads?{q}{d}")).await?;
                ensure!(thread_ids(&first) == [&*b]);
                ensure!(threads(c, &format!("text={word}&after={d}")).await? == [&*b, &*a]);
                apart().await;
                c.reply(&a, "unrelated again").await?;
                c.reply(&b, "unrelated again").await?;
                let next = c
                    .get(&format!("/threads?{q}{}", enc(text(&first["cursor"]))))
                    .await?;
                ensure!(thread_ids(&next) == [&*b]);
                ensure!(
                    threads(c, &format!("{q}{}", enc(text(&next["cursor"]))))
                        .await?
                        .is_empty()
                );
            }
        }
        30 => {
            let a = c.root("a root").await?;
            let x = c.reply(&a, &word).await?;
            let y = c.reply(&a, "other").await?;
            expect_threads(c, &format!("re={x}&text={word}"), &[&a]).await?;
            expect_threads(c, &format!("re={y}&text={word}"), &[]).await?;
            expect_threads(c, &format!("re={a}&text={}", &word[..2]), &[&a]).await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn feed(c: &Ctx, i: usize) -> Result<()> {
    let path = format!("/events?channel={}", enc(&c.channel));
    let after = head(c).await?;
    if i == 34 {
        let url = format!(
            "{path}&label=conformance%3D{}&wait=10&after={}",
            c.label,
            enc(&after)
        );
        let (page, id) = tokio::join!(c.get(&url), async {
            sleep(Duration::from_millis(200)).await;
            c.root("conformance: while it waits").await
        });
        ensure!(
            contains(&page?, "events", &id?),
            "long-poll missed the post"
        );
        return Ok(());
    }
    let id = c.root("conformance: event").await?;
    let reply = c.reply(&id, "event reply").await?;
    let page = if i == 32 {
        c.get(&format!("{path}&after={}", enc(&after))).await?
    } else {
        let (status, result) = c.send(&format!("{path}&last=100"), Value::Null).await?;
        if status == 501 && result["error"]["code"] == "not_supported" {
            bail!("skip: no support for last")
        }
        ensure!(status == 200, "last=100 returned {status}");
        let one = c.get(&format!("{path}&last=1")).await?;
        ensure!(rows(&one["events"]).len() <= 1);
        result
    };
    let events = rows(&page["events"]);
    ensure!(page["cursor"].is_string() && events.iter().all(|e| e["cursor"].is_string()));
    let posted = events
        .iter()
        .filter(|e| e["type"] == "message.posted")
        .map(|e| text(&e["message"]["id"]))
        .collect::<Vec<_>>();
    ensure!(
        posted
            .iter()
            .position(|&v| v == id)
            .context("missing root")?
            < posted
                .iter()
                .position(|&v| v == reply)
                .context("missing reply")?
    );
    let next = c
        .get(&format!("{path}&after={}", enc(text(&page["cursor"]))))
        .await?;
    ensure!(
        !rows(&next["events"])
            .iter()
            .any(|v| events.iter().any(|prev| prev["cursor"] == v["cursor"]))
    );
    Ok(())
}
async fn deletion(c: &Ctx, i: usize) -> Result<()> {
    let id = c.root("conformance: deletion").await?;
    let query = format!("channel={}&label=tombstone%3D{}", enc(&c.channel), c.label);
    if i == 36 {
        c.post(
            &format!("/messages/{id}/labels"),
            json!({"set":{"tombstone":c.label}}),
        )
        .await?;
        c.reply(&id, "a reply under it").await?;
        expect_threads(c, &query, &[&id]).await?;
    }
    remove(c, &id).await?;
    let after = c.read(&id).await?;
    ensure!(after["deleted"] == true && after["text"] == "");
    if i == 36 {
        ensure!(after["labels"] == json!({}));
        expect_threads(c, &query, &[]).await?;
    }
    Ok(())
}

async fn list(c: &Ctx, field: &str, start: &str) -> Result<Vec<Value>> {
    let q = format!("/{field}?prefix={}", enc(start));
    let mut page = c.get(&q).await?;
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    loop {
        all.extend_from_slice(rows(&page[field]));
        let Some(next) = page["next"].as_str() else {
            break;
        };
        ensure!(seen.insert(next.to_owned()), "{field} paging loop");
        page = c.get(&format!("{q}&after={}", enc(next))).await?;
    }
    Ok(all)
}
async fn actors(c: &Ctx, i: usize) -> Result<()> {
    let me = text(&c.me["actor"]);
    let handle = text(&c.me["handle"]);
    if i == 37 {
        let channels = list(c, "channels", &c.channel).await?;
        let mine = channels
            .iter()
            .find(|v| v["path"] == c.channel)
            .context("missing channel")?;
        for key in ["lastIndex", "messages", "threads"] {
            ensure!(mine.get(key).is_none_or(Value::is_number))
        }
        ensure!(contains(
            &c.get(&format!("/actors?id={}", enc(me))).await?,
            "actors",
            me
        ));
    } else if i == 38 {
        let page = c.get("/actors?limit=1").await?;
        ensure!(rows(&page["actors"]).len() == 1 && page["cursor"].is_string());
        if let Some(next) = page["next"].as_str() {
            let more = c
                .get(&format!("/actors?limit=1&after={}", enc(next)))
                .await?;
            let a = &page["actors"][0];
            let b = &more["actors"][0];
            ensure!(rows(&more["actors"]).len() == 1 && a["id"] != b["id"]);
            ensure!(text(&a["handle"]).to_lowercase() <= text(&b["handle"]).to_lowercase());
        } else {
            ensure!(page.get("next") == Some(&Value::Null))
        }
        let prefix = list(c, "actors", handle).await?;
        ensure!(
            prefix.iter().any(|a| a["id"] == me)
                && prefix.iter().all(|a| text(&a["handle"])
                    .to_lowercase()
                    .starts_with(&handle.to_lowercase()))
        );
        let named = c
            .get(&format!("/actors?handle={}", enc(&handle.to_uppercase())))
            .await?;
        ensure!(
            contains(&named, "actors", me)
                && rows(&named["actors"])
                    .iter()
                    .all(|a| text(&a["handle"]).eq_ignore_ascii_case(handle))
        );
        c.expect(
            &format!("/actors?after=conformance%3Ano-actor-{}", c.label),
            Value::Null,
            400,
            "invalid_cursor",
        )
        .await?;
    } else {
        let above = c.profile("conformance").get("/me").await?;
        let agent = c.profile(&format!("conformance/{}", c.label));
        let id = agent.root("conformance: an agent").await?;
        let lower = c.read(&id).await?;
        let a = text(&above["actor"]);
        let b = text(&lower["by"]["actor"]);
        let h = text(&above["handle"]);
        ensure!(a != b, "nested profiles have the same actor");
        if i == 39 {
            let beside = list(c, "actors", h).await?;
            let beneath = list(c, "actors", &format!("{h}/")).await?;
            ensure!(beside.iter().any(|v| v["id"] == a) && !beside.iter().any(|v| v["id"] == b));
            ensure!(beneath.iter().any(|v| v["id"] == b) && !beneath.iter().any(|v| v["id"] == a));
            for filter in [
                format!("id={}", enc(b)),
                format!("handle={}/{}", enc(h), c.label),
            ] {
                ensure!(contains(
                    &c.get(&format!("/actors?{filter}")).await?,
                    "actors",
                    b
                ));
            }
            ensure!(!contains(
                &c.get(&format!("/actors?handle={}", enc(h))).await?,
                "actors",
                b
            ));
        } else {
            let Some((_, bare)) = h.split_once('/') else {
                bail!("skip: profile has no owner handle")
            };
            if bare.contains('/') {
                bail!("skip: profile has more than one path segment")
            }
            let names = c
                .get(&format!("/actors?bare={}", enc(&bare.to_uppercase())))
                .await?;
            ensure!(contains(&names, "actors", a) && !contains(&names, "actors", b));
            ensure!(rows(&names["actors"]).iter().all(|v| {
                text(&v["handle"])
                    .split_once('/')
                    .is_some_and(|(_, name)| name.eq_ignore_ascii_case(bare))
            }));
            ensure!(!contains(
                &c.get(&format!("/actors?bare={}", enc(h))).await?,
                "actors",
                a
            ));
        }
    }
    Ok(())
}
async fn rename(c: &Ctx) -> Result<()> {
    let from = format!("{}/rename", c.channel);
    let to = format!("{}/renamed", c.channel);
    let endpoint = "/channels/rename";
    let paths = list(c, "channels", &from).await?;
    if paths.iter().any(|v| v["path"] == to) {
        if paths.iter().any(|v| v["path"] == from) {
            bail!("skip: both rename paths are taken")
        }
        c.post(endpoint, json!({"from":to,"to":from})).await?;
    }
    let id = say(c, &from, "conformance: a moving thread").await?;
    let moved = c.post(endpoint, json!({"from":from,"to":to})).await?;
    let selection = |ch: &str| format!("channel={}&label=conformance%3D{}", enc(ch), c.label);
    let result: Result<()> = async {
        ensure!(moved["channel"]["path"] == to && c.read(&id).await?["channel"] == to);
        expect_threads(c, &selection(&to), &[&id]).await?;
        expect_threads(c, &selection(&from), &[]).await?;
        let now = list(c, "channels", &from).await?;
        ensure!(now.iter().any(|v| v["path"] == to) && !now.iter().any(|v| v["path"] == from));
        c.expect(
            endpoint,
            json!({"from":from,"to":format!("{from}/again")}),
            404,
            "channel_not_found",
        )
        .await?;
        c.expect(
            endpoint,
            json!({"from":to,"to":c.channel}),
            409,
            "channel_exists",
        )
        .await?;
        c.expect(
            endpoint,
            json!({"from":to,"to":"Not A Channel"}),
            400,
            "invalid_request",
        )
        .await?;
        Ok(())
    }
    .await;
    c.post(endpoint, json!({"from":to,"to":from})).await?;
    result?;
    expect_threads(c, &selection(&from), &[&id]).await
}
async fn channels(c: &Ctx, i: usize) -> Result<()> {
    match i {
        41 => {
            c.root("conformance: existing channel").await?;
            let reply = c.post("/channels", json!({"path":c.channel})).await?;
            ensure!(reply["created"] == false && reply["channel"]["path"] == c.channel);
            c.expect(
                "/channels",
                json!({"path":"Not A Channel"}),
                400,
                "invalid_request",
            )
            .await?;
        }
        42 => return rename(c).await,
        43 => {
            c.expect(
                &format!("/messages/no-such-message-{}", c.label),
                Value::Null,
                404,
                "message_not_found",
            )
            .await?
        }
        44 => {
            c.expect(
                "/messages",
                json!({"channel":"Not A Channel","text":"conformance","noSync":true}),
                400,
                "invalid_request",
            )
            .await?
        }
        45 => {
            let id = c.root("conformance: read only").await?;
            let narrow = c.can(&format!("{}=read", c.channel));
            let me = narrow.get("/me").await?;
            ensure!(
                me["principal"] == c.me["principal"]
                    && me["can"] == json!({(c.channel.clone()):["read"]})
            );
            narrow.read(&id).await?;
            narrow
                .expect(
                    "/messages",
                    json!({"channel":c.channel,"text":"read only","noSync":true}),
                    403,
                    "",
                )
                .await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn cannot_change(c: &Ctx, id: &str) -> Result<()> {
    c.expect(
        &format!("/messages/{id}/edit"),
        json!({"text":"forbidden"}),
        403,
        "",
    )
    .await?;
    c.expect(&format!("/messages/{id}/delete"), json!({}), 403, "")
        .await
}
async fn revise(c: &Ctx, id: &str) -> Result<()> {
    let original = c.read(id).await?;
    c.post(&format!("/messages/{id}/edit"), json!({"text":"revised"}))
        .await?;
    let updated = c.read(id).await?;
    ensure!(updated["by"]["actor"] == original["by"]["actor"] && updated["text"] == "revised");
    Ok(())
}
async fn hierarchy(c: &Ctx, i: usize) -> Result<()> {
    let name = format!("conformance/{}", c.label);
    let parent = c.profile("conformance");
    let nested = c.profile(&name);
    let principal = text(&c.me["principal"]);
    let above = parent.get("/me").await?;
    let below = nested.get("/me").await?;
    let a = text(&above["actor"]);
    let b = text(&below["actor"]);
    if a == b {
        bail!("skip: the server does not distinguish nested profiles")
    }
    let after = head(c).await?;
    let word = format!("pqu{i}{}", c.label);
    let lower = nested.root(&word).await?;
    if i == 48 {
        let message = c.read(&lower).await?;
        ensure!(b == format!("{principal}+{name}"));
        ensure!(
            message["by"]["actor"] == b
                && message["by"]["principal"] == principal
                && message["by"]["profile"] == name
        );
        ensure!(message["author"]["kind"] == "agent" && message["author"]["name"] == "conformance");
        let met = c.get(&format!("/actors?id={}", enc(a))).await?;
        ensure!(
            met["actors"][0]["id"] == a
                && message["author"]["handle"]
                    == format!("{}/{}", text(&met["actors"][0]["handle"]), c.label)
        );
        return Ok(());
    }
    let upper = parent.root(&word).await?;
    if i == 50 {
        cannot_change(&nested, &upper).await?;
        revise(&parent, &lower).await?;
        remove(&parent, &lower).await?;
        ensure!(c.read(&lower).await?["deleted"] == true);
        return Ok(());
    }
    for (by, want) in [
        (a.to_owned(), vec![&*upper]),
        (format!("{a}/"), vec![&*upper, &*lower]),
        (b.to_owned(), vec![&*lower]),
        (format!("{b}/"), vec![&*lower]),
    ] {
        let q = format!(
            "channel={}&by={}&label=conformance%3D{}",
            enc(&c.channel),
            enc(&by),
            c.label
        );
        if i == 26 {
            expect_threads(c, &format!("{q}&text={word}"), &want).await?;
        } else {
            let mut cursor = after.clone();
            let mut posts = Vec::new();
            for _ in 0..20 {
                let page = c
                    .get(&format!("/events?{q}&after={}", enc(&cursor)))
                    .await?;
                posts.extend(
                    rows(&page["events"])
                        .iter()
                        .filter(|e| e["type"] == "message.posted")
                        .map(|e| text(&e["message"]["id"]).to_owned()),
                );
                if page["cursor"] == cursor {
                    break;
                }
                cursor = text(&page["cursor"]).to_owned();
            }
            posts.sort_unstable();
            let mut expected = want;
            expected.sort_unstable();
            ensure!(
                posts == expected,
                "feed by {by}: expected {expected:?}, got {posts:?}"
            );
        }
    }
    Ok(())
}

async fn profiles(c: &Ctx, i: usize) -> Result<()> {
    const AVATAR: &str = "https://example.com/avatar.png";
    match i {
        46 | 51 => {
            let name = format!("conformance-{i}-{}", c.label);
            let agent = if i == 46 {
                c.profile(&format!("{name}; avatar=\"{AVATAR}\""))
            } else {
                c.profile(&name).header("x-board-avatar", AVATAR)
            };
            let id = agent.root("conformance: avatar").await?;
            let msg = c.read(&id).await?;
            ensure!(msg["by"]["principal"] == c.me["principal"] && msg["by"]["profile"] == name);
            ensure!(msg["author"]["kind"] == "agent" && msg["author"]["name"] == name);
            if i == 46 {
                ensure!(msg["author"]["avatar"] == AVATAR)
            } else {
                ensure!(msg["author"]["avatar"].is_null())
            }
        }
        47 => {
            if c.me["actor"] != c.me["principal"] {
                bail!("skip: this run writes as a profile")
            }
            let owner = c.profile(&format!("conformance-own-{}", c.label));
            let other = c.profile(&format!("conformance-other-{}", c.label));
            let a = owner.root("owner").await?;
            let b = other.root("other").await?;
            let d = c.root("principal").await?;
            revise(&owner, &a).await?;
            cannot_change(&owner, &b).await?;
            cannot_change(&owner, &d).await?;
            revise(c, &b).await?;
            for id in [&a, &b] {
                remove(c, id).await?;
                ensure!(c.read(id).await?["deleted"] == true);
            }
            let own = owner.root("own to delete").await?;
            remove(&owner, &own).await?;
        }
        52 | 53 => {
            let after = head(c).await?;
            let writer = if i == 52 {
                c.header("x-board-session", &c.label)
            } else {
                c.clone()
            };
            let id = writer.root("conformance: principal and profile").await?;
            let msg = c.read(&id).await?;
            ensure!(msg["by"]["actor"] == c.me["actor"] && msg["by"].get("session").is_none());
            if i == 53 {
                let page = c
                    .get(&format!(
                        "/events?channel={}&after={}",
                        enc(&c.channel),
                        enc(&after)
                    ))
                    .await?;
                let post = rows(&page["events"])
                    .iter()
                    .find(|e| e["type"] == "message.posted" && e["message"]["id"] == id)
                    .context("missing post event")?;
                ensure!(
                    post["payload"]["by"]["actor"] == c.me["actor"]
                        && post["payload"]["by"].get("session").is_none()
                        && c.me.get("session").is_none()
                );
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn schedules(c: &Ctx, i: usize) -> Result<()> {
    let root = c.root("conformance: later").await?;
    let response = c
        .post(
            "/schedules",
            json!({"re":root,"text":"later","in":"1d","noSync":true}),
        )
        .await?;
    let job = &response["schedule"];
    let id = job["id"].as_str().context("missing schedule id")?;
    let result: Result<()> = async {
        ensure!(job["re"] == root && job["state"] == "pending");
        let listing = c.get(&format!("/schedules?re={root}")).await?;
        let listed = rows(&listing["schedules"])
            .iter()
            .find(|s| s["id"] == id)
            .context("schedule absent from listing")?;
        if i == 55 {
            ensure!(job["noSync"] == true && listed["noSync"] == true)
        }
        Ok(())
    }
    .await;
    let canceled = c
        .post(&format!("/schedules/{}/cancel", enc(id)), json!({}))
        .await?;
    ensure!(canceled["schedule"]["state"] == "canceled");
    result
}
pub(super) async fn check(c: &Ctx, i: usize) -> Result<()> {
    match i {
        2..=9 => mutations(c, i).await,
        10..=16 => pages(c, i).await,
        17..=21 => mentions(c, i).await,
        26 | 48..=50 => hierarchy(c, i).await,
        22..=25 | 27..=31 => search(c, i).await,
        32..=34 => feed(c, i).await,
        35 | 36 => deletion(c, i).await,
        37..=40 => actors(c, i).await,
        41..=45 => channels(c, i).await,
        46 | 47 | 51..=53 => profiles(c, i).await,
        54 | 55 => schedules(c, i).await,
        _ => bail!("unknown message check {i}"),
    }
}
