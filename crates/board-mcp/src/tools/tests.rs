use super::*;

#[tokio::test]
async fn schemas_reject_ambiguous_calls_and_injected_routes() {
    let c = Client::memory();
    for (name, args) in [
        (
            "post",
            json!({"channel":"work","text":"hi","profile":"other"}),
        ),
        ("read", json!({"id":"1/sync"})),
        ("read", json!({"id":"1","channel":"work"})),
        ("read", json!({"channel":"work","limit":0})),
        (
            "task_create",
            json!({"text":"hi","channel":"work","claim":true}),
        ),
        ("task_claim", json!({"id":"1","leaseSeconds":3660})),
        ("tasks", json!({"overview":"true"})),
        ("activity", json!({"id":"1"})),
        (
            "task_update",
            json!({"id":"1","action":"revise","reason":"fix"}),
        ),
        ("task_update", json!({"id":"1","action":"revise","epoch":2})),
        (
            "task_update",
            json!({"id":"1","action":"revise","epoch":0,"reason":"fix"}),
        ),
        ("task_update", json!({"id":"1","action":"reopen","epoch":2})),
        ("task_update", json!({"id":"1","action":"claim"})),
        ("task_update", json!({"id":"1","action":"assign"})),
        (
            "task_update",
            json!({"id":"1","action":"reopen","needs":[]}),
        ),
        ("task_renew", json!({"proof":"private"})),
        ("task_fail", json!({"proof":{},"reason":"broken"})),
        ("events", json!({"after":"0","waitMs":30001})),
        ("channels", json!({"limit":"1"})),
        ("unknown", json!({})),
    ] {
        let error = call(&c, name, args).await.unwrap_err();
        assert_eq!(error["code"], "invalid_arguments", "{name}");
        assert!(!error.to_string().contains("private"));
    }
    assert_eq!(
        call(&c, "channels", json!({})).await.unwrap()["cursor"],
        "0"
    );
}

#[tokio::test]
async fn scoped_proofs_renew_and_fence_stale_writes() {
    let c = Client::memory();
    let alice = c.as_profile("alice");
    let create = json!({"channel":"work","text":"test","assignee":"alice","id":"run1","labels":{"phase":"build"}});
    let job = call(&c, "task_create", create.clone()).await.unwrap();
    let id = &job["task"]["id"];
    assert_eq!(
        call(&c, "task_create", create).await.unwrap()["task"]["id"],
        *id
    );
    let queue = json!({"channel":"work","labels":{"phase":"build"}});
    assert!(call(&c, "task_claim_ready", queue.clone()).await.unwrap()["task"].is_null());
    let held = call(&alice, "task_claim_ready", queue).await.unwrap();
    let proof = &held["proof"];
    assert_eq!(held["task"]["id"], *id);
    assert!(proof.is_string());
    let auth = json!({"proof":proof});
    assert!(call(&c, "task_renew", auth.clone()).await.is_err());
    let fresh = call(&alice, "task_renew", auth.clone()).await.unwrap();
    assert_eq!(fresh["task"]["id"], *id);
    call(&alice, "task_release", auth).await.unwrap();
    let next = call(&alice, "task_claim", json!({"id":id})).await.unwrap();
    let stale = call(&alice, "task_complete", json!({"proof":proof}))
        .await
        .unwrap_err();
    assert_eq!(stale["code"], "claim_lost");
    let final_result = call(
        &alice,
        "task_complete",
        json!({"proof":next["proof"],"result":"ok"}),
    )
    .await
    .unwrap();
    assert_eq!(final_result["task"]["task"]["result"], "ok");
    for (name, args) in [
        (
            "tasks",
            json!({"state":"all","assignee":"alice","latest":true}),
        ),
        ("read", json!({"id":id})),
        ("events", json!({"after":"0"})),
    ] {
        let doc = call(&c, name, args).await.unwrap();
        if name == "tasks" {
            assert_eq!(doc["tasks"][0]["message"]["id"], *id);
        }
        let text = doc.to_string();
        assert!(!text.contains(proof.as_str().unwrap()));
        assert!(!text.contains("\"token\""));
    }
}

#[tokio::test]
async fn event_pages_preserve_resume_points_and_thread_history() {
    let c = Client::memory();
    let root = call(&c, "post", json!({"channel":"work","text":"hello"}))
        .await
        .unwrap();
    let id = &root["message"]["id"];
    for text in ["a", "b", "c"] {
        call(&c, "reply", json!({"re":id,"text":text}))
            .await
            .unwrap();
    }
    let page = call(&c, "read", json!({"id":id,"after":id,"limit":1}))
        .await
        .unwrap();
    assert_eq!(page["replies"][0]["text"], "a");
    let search = call(&c, "search", json!({"text":"hello"})).await.unwrap();
    assert_eq!(search["threads"][0]["message"]["id"], *id);
    let all = call(&c, "events", json!({"after":"0"})).await.unwrap();
    let mut cursor = json!("0");
    let mut seen = Vec::new();
    for _ in 0..10 {
        let page = call(&c, "wait", json!({"after":cursor,"waitMs":0,"limit":1}))
            .await
            .unwrap();
        let rows = page["events"].as_array().unwrap();
        seen.extend(rows.iter().cloned());
        cursor = page["cursor"].clone();
        if rows.is_empty() {
            break;
        }
        assert_eq!(rows.len(), 1);
    }
    assert_eq!(cursor, all["cursor"]);
    assert_eq!(seen.len(), 4);
    assert_eq!(seen, *all["events"].as_array().unwrap());
}

#[tokio::test]
async fn owner_updates_and_held_transitions_are_distinct() {
    let c = Client::memory();
    let m = c.create_task("jobs", "test").await.unwrap();
    for (action, state) in [("block", "blocked"), ("fail", "failed")] {
        let held = call(&c, "task_claim", json!({"id":m.id})).await.unwrap();
        let result = call(
            &c,
            &format!("task_{action}"),
            json!({"proof":held["proof"],"reason":"review"}),
        )
        .await
        .unwrap();
        assert_eq!(result["task"]["task"]["state"], state);
        let update = if action == "block" {
            "unblock"
        } else {
            "reopen"
        };
        call(&c, "task_update", json!({"id":m.id,"action":update}))
            .await
            .unwrap();
    }
    let m = call(
        &c,
        "task_update",
        json!({"id":m.id,"action":"assign","assignee":"worker"}),
    )
    .await
    .unwrap();
    assert_eq!(m["task"]["task"]["for"], "board:client+worker");
    let inbox = call(&c.as_profile("worker"), "inbox", json!({"unread":true}))
        .await
        .unwrap();
    assert_eq!(inbox["items"][0]["first"]["id"], m["task"]["id"]);
}

#[test]
fn byte_limited_events_resume_at_last_emitted_cursor() {
    let feed = json!({"cursor":"4","events":[{"cursor":"2"},{"cursor":"3"}]});
    let page = event_page(feed.clone(), 100, Budget(20)).unwrap();
    assert_eq!(page["cursor"], "2");
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(
        event_page(feed.clone(), 100, Budget(1)).unwrap_err()["code"],
        "page_too_large"
    );
    assert_eq!(event_page(feed.clone(), 100, Budget(100)).unwrap(), feed);
}

#[tokio::test]
async fn opt_in_overview_ignores_filters_and_bounds_attention_by_priority() {
    let c = Client::memory();
    let check = c.create_task("work", "needs help").await.unwrap();
    let held = c.claim(&check.id).await.unwrap();
    held.fail("broken").await.unwrap();
    call(&c, "reply", json!({"re":check.id,"text":"detail"}))
        .await
        .unwrap();
    for _ in 0..8 {
        let m = c.create_task("work", "paused").await.unwrap();
        c.block_task(&m.id, "pending").await.unwrap();
    }
    let job = c.create_task("work", "running").await.unwrap();
    let grant = call(&c, "task_claim", json!({"id":job.id})).await.unwrap();
    call(&c, "task_renew", json!({"proof":grant["proof"]}))
        .await
        .unwrap();
    let done = c.create_task("work", "shipped").await.unwrap();
    c.claim(&done.id)
        .await
        .unwrap()
        .complete("done")
        .await
        .unwrap();
    c.create_task("other", "private").await.unwrap();
    let mut args = json!({"channel":"work","state":"completed","limit":1,"after":check.id});
    let plain = call(&c, "tasks", args.clone()).await.unwrap();
    assert!(plain.get("counts").is_none() && plain.get("attention").is_none());
    args["overview"] = json!(true);
    let page = call(&c, "tasks", args).await.unwrap();
    assert_eq!(page["tasks"], plain["tasks"]);
    assert_eq!(page["tasks"][0]["message"]["id"], done.id);
    assert_eq!(
        page["counts"],
        json!({"total":11,"failed":1,"blocked":8,"claimed":1,"completed":1,"ready":0,"waiting":0,"canceled":0})
    );
    assert_eq!(page["attention"].as_array().unwrap().len(), 6);
    assert_eq!(page["attention"][0]["message"]["id"], check.id);
    assert_eq!(page["attention"][0]["replies"], 1);
    assert_eq!(page["attention"][5]["message"]["task"]["state"], "blocked");
    let activity = call(&c, "activity", json!({"channel":"work","id":job.id}))
        .await
        .unwrap();
    assert_eq!(activity["events"][0]["type"], "task.claimed");
    assert!(!activity.to_string().contains("task.renewed"));
    assert!(
        !activity
            .to_string()
            .contains(grant["proof"].as_str().unwrap())
    );
}

#[tokio::test]
async fn local_sqlite_board_persists_tool_calls() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let board = rs_board::LocalBoard::open_sqlite(dir.path()).await?;
    let c = Client::local_as(board.clone(), "local:user:ada", None);
    let posted = call(
        &c,
        "post",
        json!({"channel":"work","text":"stored","id":"note-1"}),
    )
    .await
    .unwrap();
    let id = posted["message"]["id"].as_str().unwrap().to_owned();
    drop(c);
    drop(board);

    let reopened = rs_board::LocalBoard::open_sqlite(dir.path()).await?;
    let c = Client::local_as(reopened, "local:user:ada", None);
    let read = call(&c, "read", json!({"id": id})).await.unwrap();
    assert_eq!(read["message"]["text"], "stored");
    assert_eq!(read["message"]["id"], id);
    Ok(())
}

#[tokio::test]
async fn cancelled_wait_keeps_the_board_available() {
    let c = Client::memory();
    let cursor = call(&c, "channels", json!({})).await.unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let pending = call(&c, "wait", json!({"after": cursor, "waitMs": 5000}));
    let cancelled = tokio::time::timeout(std::time::Duration::from_millis(50), pending).await;
    assert!(cancelled.is_err());
    let posted = call(&c, "post", json!({"channel":"work","text":"after cancel"}))
        .await
        .unwrap();
    assert_eq!(posted["message"]["text"], "after cancel");
}
