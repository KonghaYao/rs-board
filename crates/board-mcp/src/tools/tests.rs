use super::*;

type ExpectedField = (&'static str, &'static str);
type ExpectedTool = (
    &'static str,
    &'static str,
    &'static [ExpectedField],
    &'static [ExpectedField],
);

const EXPECTED_TOOLS: &[ExpectedTool] = &[
    (
        "channels",
        "List channels. Page with next as after. cursor is the current board event cursor.",
        &[],
        &[
            ("prefix", "string"),
            ("after", "string"),
            ("limit", "limit"),
        ],
    ),
    (
        "read",
        "Read one channel or thread by message id. Defaults to latest. Page from after=0 (channel) or the root id (thread), then use cursor or last reply id respectively.",
        &[],
        &[
            ("channel", "string"),
            ("id", "string"),
            ("after", "string"),
            ("limit", "limit"),
        ],
    ),
    (
        "search",
        "Find threads containing text. Pass older as before to continue.",
        &[("text", "string")],
        &[
            ("channel", "string"),
            ("by", "string"),
            ("before", "string"),
            ("limit", "limit"),
        ],
    ),
    (
        "inbox",
        "List the current profile's inbox. Pass older as before to continue.",
        &[],
        &[("before", "string"), ("limit", "limit"), ("unread", "bool")],
    ),
    (
        "post",
        "Start a thread. Reuse id as a write key for retries.",
        &[("channel", "string"), ("text", "string")],
        &[("id", "string"), ("labels", "labels")],
    ),
    (
        "reply",
        "Reply to message re. Reuse id as a write key for retries.",
        &[("re", "string"), ("text", "string")],
        &[("id", "string"), ("labels", "labels"), ("after", "string")],
    ),
    (
        "tasks",
        "List tasks, open by default. Page with cursor as after. Set overview for channel-wide counts and attention.",
        &[],
        &[
            ("channel", "string"),
            ("state", "state"),
            ("assignee", "string"),
            ("by", "string"),
            ("needsId", "string"),
            ("latest", "bool"),
            ("overview", "bool"),
            ("after", "string"),
            ("limit", "limit"),
        ],
    ),
    (
        "activity",
        "Read recent channel activity, optionally for a thread id. Pass older as before for earlier events.",
        &[("channel", "string")],
        &[("id", "string"), ("before", "string"), ("limit", "limit")],
    ),
    (
        "task_create",
        "Create a task with optional prerequisite ids and assignee profile. Reuse id as a write key for retries.",
        &[("channel", "string"), ("text", "string")],
        &[
            ("id", "string"),
            ("assignee", "string"),
            ("needs", "needs"),
            ("labels", "labels"),
        ],
    ),
    (
        "task_update",
        "Assign to an assignee profile, unassign, replace needs, block or cancel with reason, unblock, reopen failed tasks or revise a completion with its epoch and reason.",
        &[("id", "string"), ("action", "action")],
        &[
            ("assignee", "string"),
            ("needs", "needs"),
            ("reason", "string"),
            ("epoch", "epoch"),
        ],
    ),
    (
        "task_claim",
        "Host only. Claim a task by id. Keep proof secret.",
        &[("id", "string")],
        &[("leaseSeconds", "lease")],
    ),
    (
        "task_claim_ready",
        "Host only. Atomically claim the next eligible task or return task=null. Keep proof secret.",
        &[("channel", "string")],
        &[("leaseSeconds", "lease"), ("labels", "labels")],
    ),
    (
        "task_renew",
        "Host only. Renew or resume with private proof. Stop on claim_lost.",
        &[("proof", "string")],
        &[("leaseSeconds", "lease")],
    ),
    (
        "task_release",
        "Host only. Release a held task.",
        &[("proof", "string")],
        &[],
    ),
    (
        "task_complete",
        "Host only. Complete a held task. Result up to 1000 UTF-16 units.",
        &[("proof", "string")],
        &[("result", "string")],
    ),
    (
        "task_fail",
        "Host only. Fail a held task. Reason up to 1000 UTF-16 units.",
        &[("proof", "string"), ("reason", "string")],
        &[],
    ),
    (
        "task_block",
        "Host only. Block a held task for intervention.",
        &[("proof", "string"), ("reason", "string")],
        &[],
    ),
    (
        "events",
        "Read events after an event cursor. Start at 0. Save returned cursor even on an empty page.",
        &[("after", "string")],
        &[
            ("channel", "string"),
            ("limit", "limit"),
            ("waitMs", "waitMs"),
        ],
    ),
    (
        "wait",
        "Wait for events after an event cursor, up to waitMs (default 30000).",
        &[("after", "string")],
        &[
            ("channel", "string"),
            ("limit", "limit"),
            ("waitMs", "waitMs"),
        ],
    ),
];

fn expected_field(kind: &str) -> Value {
    match kind {
        "bool" => json!({"type":"boolean"}),
        "needs" => json!({"type":"array","items":{"type":"string"}}),
        "labels" => json!({"type":"object","additionalProperties":{"type":"string"}}),
        "action" => {
            json!({"type":"string","enum":["assign","unassign","needs","block","unblock","reopen","revise","cancel"]})
        }
        "state" => {
            json!({"type":"string","enum":["all","open","waiting","ready","claimed","blocked","completed","failed","canceled"]})
        }
        "limit" => json!({"type":"integer","minimum":1,"maximum":100}),
        "epoch" => json!({"type":"integer","minimum":1,"maximum":9_007_199_254_740_991i64}),
        "lease" => json!({"type":"integer","minimum":30,"maximum":3600}),
        "waitMs" => json!({"type":"integer","minimum":0,"maximum":30_000}),
        _ => json!({"type":"string","minLength":1}),
    }
}

fn locked_catalog() -> Value {
    Value::Array(
        EXPECTED_TOOLS
            .iter()
            .map(|(name, description, required, optional)| {
                let mut properties = serde_json::Map::new();
                for &(field, kind) in required.iter().chain(optional.iter()) {
                    properties.insert(field.to_owned(), expected_field(kind));
                }
                json!({
                    "name": name,
                    "description": description,
                    "inputSchema": {
                        "type": "object",
                        "properties": properties,
                        "required": required.iter().map(|(field, _)| *field).collect::<Vec<_>>(),
                        "additionalProperties": false,
                    }
                })
            })
            .collect(),
    )
}

#[test]
fn tools_list_matches_locked_contract() {
    let catalog = serde_json::to_value(list()).unwrap();
    assert_eq!(catalog.as_array().unwrap().len(), 19);
    assert_eq!(catalog, locked_catalog());

    let tools = catalog.as_array().unwrap();
    let schema =
        |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"].clone();
    for tool in tools {
        let input = &tool["inputSchema"];
        assert_eq!(input["type"], "object", "{}", tool["name"]);
        assert_eq!(input["additionalProperties"], false, "{}", tool["name"]);
        assert!(input["required"].is_array(), "{}", tool["name"]);
    }
    assert_eq!(schema("post")["required"], json!(["channel", "text"]));
    assert_eq!(schema("task_update")["required"], json!(["id", "action"]));
    assert_eq!(schema("events")["required"], json!(["after"]));
    assert_eq!(schema("events")["properties"]["after"]["minLength"], 1);
    assert_eq!(schema("events")["properties"]["waitMs"]["minimum"], 0);
    assert_eq!(schema("events")["properties"]["waitMs"]["maximum"], 30_000);
    assert_eq!(
        schema("task_claim")["properties"]["leaseSeconds"]["minimum"],
        30
    );
    assert_eq!(
        schema("task_claim")["properties"]["leaseSeconds"]["maximum"],
        3600
    );
    assert_eq!(
        schema("task_update")["properties"]["epoch"]["maximum"],
        9_007_199_254_740_991i64
    );
    assert_eq!(
        schema("task_update")["properties"]["action"]["enum"],
        json!([
            "assign", "unassign", "needs", "block", "unblock", "reopen", "revise", "cancel"
        ])
    );
    assert_eq!(
        schema("tasks")["properties"]["state"]["enum"],
        json!([
            "all",
            "open",
            "waiting",
            "ready",
            "claimed",
            "blocked",
            "completed",
            "failed",
            "canceled"
        ])
    );
    assert_eq!(
        schema("post")["properties"]["labels"]["additionalProperties"],
        json!({"type": "string"})
    );
    assert_eq!(
        schema("task_create")["properties"]["needs"]["items"],
        json!({"type": "string"})
    );
}

#[test]
fn typed_arguments_preserve_absent_defaults_and_reject_unknown_fields() {
    assert_eq!(
        parse("task_complete", json!({"proof":"opaque"})).unwrap(),
        json!({"proof":"opaque"})
    );
    assert_eq!(
        parse("task_update", json!({"id":"1","action":"unassign"})).unwrap(),
        json!({"id":"1","action":"unassign"})
    );
    assert_eq!(
        parse("tasks", json!({"needsId":"true","overview":true,"limit":5})).unwrap(),
        json!({"needsId":"true","overview":true,"limit":5})
    );
    assert_eq!(
        parse(
            "post",
            json!({"channel":"work","text":"hi","labels":{"b":"2","a":"1"}})
        )
        .unwrap(),
        json!({"channel":"work","text":"hi","labels":{"b":"2","a":"1"}})
    );
    assert_eq!(
        parse(
            "task_update",
            json!({"id":"123","action":"assign","assignee":"alice"})
        )
        .unwrap(),
        json!({"id":"123","action":"assign","assignee":"alice"})
    );
    assert_eq!(
        parse(
            "task_update",
            json!({"id":"123","action":"revise","epoch":2,"reason":"fix"})
        )
        .unwrap(),
        json!({"id":"123","action":"revise","epoch":2,"reason":"fix"})
    );

    for (name, args, field) in [
        (
            "post",
            json!({"channel":"work","text":"hi","profile":"other"}),
            "profile",
        ),
        (
            "task_create",
            json!({"channel":"work","text":"hi","claim":true}),
            "claim",
        ),
        (
            "task_create",
            json!({"channel":"work","text":"hi","url":"http://example.test"}),
            "url",
        ),
        (
            "task_renew",
            json!({"proof":"opaque","profile":"other"}),
            "profile",
        ),
        ("read", json!({"channel":"work","extra":1}), "extra"),
    ] {
        let error = parse(name, args).unwrap_err();
        let message = error["message"].as_str().unwrap();
        assert_eq!(error["code"], "invalid_arguments", "{name}");
        assert!(message.contains(field), "{name}: {message}");
    }
}

#[tokio::test]
async fn typed_arguments_report_structured_errors_without_echoing_secrets() {
    let c = Client::memory();
    for (name, args, needle) in [
        (
            "read",
            json!({"id":"1/sync"}),
            "expected a numeric message id",
        ),
        (
            "read",
            json!({"id":"12345678901234567"}),
            "expected a numeric message id",
        ),
        (
            "task_update",
            json!({"id":"1/../x","action":"reopen"}),
            "expected a numeric message id",
        ),
        (
            "task_claim",
            json!({"id":"x1"}),
            "expected a numeric message id",
        ),
        (
            "read",
            json!({"id":"1","channel":"work"}),
            "specify exactly one of id and channel",
        ),
        ("read", json!({}), "specify exactly one of id and channel"),
        (
            "task_update",
            json!({"id":"1","action":"revise","reason":"fix"}),
            "action arguments do not match",
        ),
        (
            "task_update",
            json!({"id":"1","action":"assign","needs":[]}),
            "action arguments do not match",
        ),
        (
            "task_update",
            json!({"id":"1","action":"reopen","reason":"x"}),
            "action arguments do not match",
        ),
        ("post", json!({"channel":"work"}), "missing text"),
        ("post", json!({"channel":"","text":"hi"}), "non-empty"),
        ("channels", json!({"prefix":null}), "invalid prefix"),
        ("channels", json!({"limit":0}), "between 1 and 100"),
        ("channels", json!({"limit":101}), "between 1 and 100"),
        ("channels", json!({"limit":-1}), "u64"),
        ("tasks", json!({"state":"unknown"}), "unknown variant"),
        ("tasks", json!({"needsId":true}), "invalid type"),
        (
            "events",
            json!({"after":"0","waitMs":30001}),
            "between 0 and 30000",
        ),
        (
            "task_claim",
            json!({"id":"1","leaseSeconds":29}),
            "between 30 and 3600",
        ),
        (
            "task_claim_ready",
            json!({"channel":"work","labels":{"x":1}}),
            "invalid type",
        ),
    ] {
        let error = parse(name, args).unwrap_err();
        let message = error["message"].as_str().unwrap();
        assert_eq!(error["code"], "invalid_arguments", "{name}");
        assert!(message.contains(needle), "{name}: {message}");
    }

    let error = call(&c, "task_renew", json!({"proof":"private"}))
        .await
        .unwrap_err();
    assert_eq!(error["code"], "invalid_arguments");
    assert_eq!(error["message"], "invalid claim proof");
    assert!(!error.to_string().contains("private"));

    let error = call(
        &c,
        "task_fail",
        json!({"proof":{"secret":"private"},"reason":"broken"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error["code"], "invalid_arguments");
    assert!(!error.to_string().contains("private"));

    assert_eq!(
        call(&c, "channels", json!({})).await.unwrap()["cursor"],
        "0"
    );
}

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
