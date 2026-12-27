//! Exercise the queue through HTTP, including two concurrent pulls and a database reopen.
use board_client::Board as Client;
use board_core::Error;
use board_server::{Board, local_router};
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn start(board: Board) -> anyhow::Result<Client> {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/api/board", socket.local_addr()?);
    let (app, token) = local_router(board, &url, "editor");
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Client::new(&url, Some(token))
}
fn id(v: &Value) -> &str {
    v["id"].as_str().expect("id")
}
async fn done(c: &Client, m: &Value) -> anyhow::Result<()> {
    assert_eq!(
        c.ack(id(m), json!({"lease":m["lease"]})).await?,
        json!({"ok":true})
    );
    Ok(())
}
fn error(r: anyhow::Result<Value>) -> Error {
    r.unwrap_err().downcast().unwrap()
}

#[tokio::test]
async fn leases_once_per_watcher_and_thread_across_pulls() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    c.register(json!({"watch":{"fix":{"tail":"feedback"}}}))
        .await?;
    let first = c.post("feedback", "first").await?;
    c.reply(id(&first), "second").await?;
    c.post("feedback", "other").await?;
    let (a, b) = tokio::try_join!(c.matches(json!({})), c.matches(json!({})))?;
    let mut matches = a
        .as_array()
        .unwrap()
        .iter()
        .chain(b.as_array().unwrap())
        .collect::<Vec<_>>();
    matches.sort_by_key(|m| m["event"]["message"]["text"].as_str().unwrap());
    assert_eq!(matches.len(), 2);
    let head = matches[0];
    assert_eq!(head["event"]["message"], first);
    assert_eq!(matches[1]["event"]["message"]["text"], "other");
    assert_eq!(c.matches(json!({})).await?, json!([]));
    assert_eq!(
        error(c.ack(id(head), json!({"lease":"wrong"})).await).code,
        "stale_lease"
    );
    done(&c, head).await?;
    assert_eq!(
        error(c.ack(id(head), json!({"lease":head["lease"]})).await).code,
        "no_match"
    );
    let next = c.matches(json!({})).await?;
    assert_eq!(next[0]["event"]["message"]["text"], "second");
    assert_eq!(next[0]["thread"], head["thread"]);
    assert_ne!(next[0]["id"], head["id"]);
    Ok(())
}

#[tokio::test]
async fn tail_matches_edited_text_and_labeled_replies_just_like_events() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    let expr = "dev/ --source board --text 'deploy failed' --label state=open|review";
    c.register(json!({"watch":{"review":{"tail":expr}}}))
        .await?;
    let first = c.post("dev/ci", "DEPLOY failed").await?;
    c.post_with(json!({"channel":"dev","text":"deploy failed","labels":{"state":"done"}}))
        .await?;
    assert_eq!(c.matches(json!({})).await?, json!([]));
    c.label(id(&first), json!({"set":{"state":"review"}}))
        .await?;
    c.reply(id(&first), "deploy failed, again").await?;
    c.edit(id(&first), "fixed", None).await?;
    let feed=c.get("/events?after=0&channel=dev%2F&from=board&text=deploy%20failed&label=state%3Dopen%7Creview").await?;
    let mut delivered = vec![];
    for kind in ["labels.changed", "message.posted", "message.edited"] {
        let rows = c.matches(json!({})).await?;
        assert_eq!(rows[0]["event"]["type"], kind, "{rows}");
        delivered.push(rows[0]["event"].clone());
        done(&c, &rows[0]).await?;
    }
    assert_eq!(json!(delivered), feed["events"]);
    Ok(())
}

#[tokio::test]
async fn profiles_share_registration_and_the_watcher_skips_its_own_writes() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    let owner = c.as_profile("client");
    let reg = owner
        .register(json!({"watch":{"Fix":{"tail":"feedback"}}}))
        .await?;
    assert_eq!(reg["owner"], "local:user:editor");
    assert_eq!(c.watchers().await?, json!([reg]));
    let bot = c.as_profile("fix");
    bot.post("feedback", "own").await?;
    let first = owner.post("feedback", "from another profile").await?;
    bot.react(id(&first), "eyes", false).await?;
    bot.reply(id(&first), "own reply").await?;
    let rows = c.matches(json!({})).await?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["event"]["message"]["by"]["profile"], "client");
    done(&bot, &rows[0]).await?;
    assert_eq!(c.matches(json!({})).await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn narrowed_callers_do_not_discard_matches_or_overwrite_registration() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    assert_eq!(error(c.matches(json!({})).await).code, "no_registration");
    let reg = c
        .register(json!({"watch":{"fix":{"tail":"feedback"}}}))
        .await?;
    c.post("feedback", "waiting").await?;
    let other = c.with_can("other=read");
    assert_eq!(error(other.matches(json!({})).await).status, 403);
    assert_eq!(error(other.register(json!({"watch":{}})).await).status, 403);
    assert_eq!(c.watchers().await?, json!([reg]));
    let rows = c.matches(json!({})).await?;
    assert_eq!(rows[0]["event"]["message"]["text"], "waiting");
    assert_eq!(
        error(
            other
                .ack(id(&rows[0]), json!({"lease":rows[0]["lease"]}))
                .await
        )
        .status,
        403
    );
    done(&c, &rows[0]).await?;
    Ok(())
}

#[tokio::test]
async fn rename_and_reopen_preserve_event_snapshot_and_lease() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let c = start(Board::sqlite(temp.path()).await?).await?;
    c.register(json!({"watch":{"triage":{"tail":"triage"}}}))
        .await?;
    let initial = c.post("triage", "original").await?;
    c.edit(id(&initial), "changed", None).await?;
    c.rename_channel("triage", "kept/triage").await?;
    let rows = c.matches(json!({})).await?;
    assert_eq!(rows[0]["event"]["message"]["channel"], "kept/triage");
    assert_eq!(rows[0]["event"]["payload"]["channel"], "kept/triage");
    assert_eq!(rows[0]["event"]["message"]["text"], "original");
    let fresh = start(Board::sqlite(temp.path()).await?).await?;
    assert_eq!(fresh.matches(json!({})).await?, json!([]));
    done(&fresh, &rows[0]).await?;
    assert_eq!(
        fresh.matches(json!({})).await?[0]["event"]["message"]["text"],
        "changed"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_tails_and_unsupported_wakeups_fail_at_registration() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    for (expr, msg) in [
        ("dev --after 3", "--after isn't a filter"),
        (
            "dev --mentions",
            "a watcher has no \"me\": use --mentions @handle",
        ),
        ("dev --text --label pr", "--text needs a value"),
        ("dev qa", "expected one channel, got: dev qa"),
        ("--all=yes", "--all takes no value"),
    ] {
        let err = error(c.register(json!({"watch":{"fix":{"tail":expr}}})).await);
        assert_eq!(err.code, "bad_watcher");
        assert_eq!(err.message, format!("watch fix: {msg}"));
    }
    assert_eq!(
        error(
            c.register(json!({"watch":{"review_pi":{"tail":"dev"}}}))
                .await
        )
        .code,
        "bad_watcher"
    );
    let many = (0..65)
        .map(|n| (format!("w{n}"), json!({"tail":"dev"})))
        .collect::<serde_json::Map<_, _>>();
    assert_eq!(
        error(c.register(json!({"watch":many})).await).code,
        "too_many_watchers"
    );
    assert_eq!(
        error(
            c.register(json!({"watch":{},"url":"https://example.test/hook"}))
                .await
        )
        .code,
        "no_wake_by_url"
    );
    assert_eq!(
        error(c.register(json!({"watch":{},"path":"/api/board"})).await).code,
        "no_wake_by_path"
    );
    assert_eq!(
        error(
            c.register(json!({"watch":{},"url":"https://example.test","path":"/api/board"}))
                .await
        )
        .message,
        "path: register a url or a path, not both"
    );
    assert_eq!(error(c.register(json!({"watch":{},"url":"https://example.test","sync":vec![json!({"key":"a","platform":"a"});33]})).await).message,"sync: Too big: expected array to have <=32 items");
    assert_eq!(c.watchers().await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn a_watchers_scheduled_check_in_is_the_only_self_trigger() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    c.register(json!({"watch":{"ci":{"tail":"feedback"}}}))
        .await?;
    let bot = c.as_profile("ci");
    let root = bot.post("feedback", "build is red").await?;
    bot.schedule(json!({"re":root["id"],"text":"check CI","in":"0s"}))
        .await?;
    let matches = c.matches(json!({"wait":1})).await?;
    let check = &matches[0]["event"]["message"];
    assert_eq!(check["text"], "check CI");
    assert_eq!(check["by"]["actor"], "local:user:editor+ci");
    assert_eq!(check["schedule"]["n"], 0);
    bot.react(id(check), "eyes", false).await?;
    bot.reply(id(check), "still red").await?;
    done(&c, &matches[0]).await?;
    assert_eq!(c.matches(json!({})).await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn watcher_and_sync_each_get_one_lease_per_thread() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    let registration = json!({"watch":{"a":{"tail":"dev"},"B":{"tail":"dev"}},"sync":[{"key":"a","platform":"slack"},{"key":"B","platform":"slack"}]});
    let reg = c.register(registration.clone()).await?;
    assert_eq!(reg["hash"], "74451c7b0d83df573f161aa0f8c3580e");
    let mut reordered = registration;
    reordered["sync"].as_array_mut().unwrap().reverse();
    assert_eq!(c.register(reordered).await?, reg);
    let root = c.post("dev", "test").await?;
    c.label(id(&root), json!({"set":{"state":"done"}})).await?;
    let batch = c.matches(json!({})).await?;
    let mut names = vec![];
    for m in batch.as_array().unwrap() {
        assert_eq!(m["event"]["message"], root);
        names.push(m["watcher"].as_str().unwrap());
        done(&c, m).await?;
    }
    names.sort_unstable();
    assert_eq!(names, ["@sync", "B", "a"]);
    let batch = c.matches(json!({})).await?;
    for m in batch.as_array().unwrap() {
        assert_eq!(m["event"]["type"], "labels.changed");
        if m["watcher"] == "@sync" {
            assert_eq!(m["event"]["before"], root)
        } else {
            assert!(m["event"].get("before").is_none())
        }
    }
    Ok(())
}

#[tokio::test]
async fn by_mentions_and_thread_references_apply_together() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    let root = c.post("prs", "feedback").await?;
    let filter = format!(
        "prs --re #{} --by @editor/reviewer --mentions @editor",
        id(&root)
    );
    c.register(json!({"watch":{"triage":{"tail":filter},"literal":{"tail":"--by me"}}}))
        .await?;
    c.reply(id(&root), "@editor not from a reviewer").await?;
    let reviewer = c.as_profile("reviewer");
    reviewer.post("prs", "@editor different thread").await?;
    reviewer.reply(id(&root), "no mention").await?;
    let matched = reviewer.reply(id(&root), "@editor ready").await?;
    let batch = c.matches(json!({})).await?;
    assert_eq!(batch.as_array().unwrap().len(), 1, "{batch}");
    assert_eq!(batch[0]["event"]["message"]["id"], matched["id"]);
    assert_eq!(
        batch[0]["event"]["message"]["text"],
        "@[local:user:editor] ready"
    );
    done(&c, &batch[0]).await?;
    assert_eq!(c.matches(json!({})).await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn a_busy_thread_keeps_its_queue_position_until_drained() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    c.register(json!({"watch":{"fix":{"tail":"dev"}}})).await?;
    let root = c.post("dev", "first").await?;
    c.post("dev", "other thread").await?;
    c.reply(id(&root), "second").await?;
    for expected in ["first", "second", "other thread"] {
        let page = c.matches(json!({"limit":1})).await?;
        assert_eq!(page.as_array().unwrap().len(), 1);
        assert_eq!(page[0]["event"]["message"]["text"], expected);
        done(&c, &page[0]).await?;
    }
    Ok(())
}

#[tokio::test]
async fn task_watchers_match_before_and_after_without_exposing_the_lease() -> anyhow::Result<()> {
    let c = start(Board::memory()).await?;
    c.register(json!({"watch":{
        "normal":{"tail":"build --label board.task=claimed"},
        "audit":{"tail":"build --label board.task=claimed --all"}
    }}))
    .await?;
    let builder = c.as_profile("builder");
    let root = builder.create_task("build", "package release").await?;
    assert_eq!(c.matches(json!({})).await?, json!([]));
    let claim = builder.claim(id(&root)).await?;
    claim.renew(90).await?;
    claim.complete("ready").await?;

    // Read only after completion. Entering and leaving the filter both count.
    // Renewal receipts go only to the full feed.
    let mut normal = vec![];
    let mut audit = vec![];
    for _ in 0..3 {
        let page = c.matches(json!({})).await?;
        for entry in page.as_array().unwrap() {
            let event = &entry["event"];
            let task = &event["message"]["task"];
            assert!(event["payload"].get("token").is_none());
            assert!(task["claim"].get("token").is_none());
            assert!(task["claim"].get("digest").is_none());
            if event["type"] == "task.completed" {
                assert_eq!(task["state"], "completed");
                assert!(task["claim"].is_null());
            } else {
                assert_eq!(task["state"], "claimed");
                assert_eq!(task["claim"]["actor"], "local:user:editor+builder");
            }
            match entry["watcher"].as_str().unwrap() {
                "normal" => normal.push(event.clone()),
                "audit" => audit.push(event.clone()),
                other => panic!("unexpected watcher {other}"),
            }
            done(&c, entry).await?;
        }
    }
    assert_eq!(c.matches(json!({})).await?, json!([]));
    assert_eq!(normal.len(), 2);
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[0]["type"], "task.claimed");
    assert_eq!(audit[1]["type"], "task.renewed");
    assert_eq!(audit[2]["type"], "task.completed");
    assert_eq!(normal, [audit[0].clone(), audit[2].clone()]);
    let feed = c
        .get("/events?after=0&channel=build&label=board.task%3Dclaimed&all=1")
        .await?;
    assert_eq!(json!(audit), feed["events"]);
    Ok(())
}
