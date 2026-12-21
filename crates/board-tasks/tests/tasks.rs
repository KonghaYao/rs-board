//! Exercise the domain through its public handlers, using the same message roots
//! and grants as the HTTP service. Time-dependent cases advance stored deadlines.
use board_core::{EventKind, Message, Request, Result, State, Task, TaskState};
use board_tasks::{handle, tick};
use serde_json::{Value, json};

const ADA: &str = "local:user:ada";
const BO: &str = "local:user:bo";

fn post(path: &str, b: Value) -> Request {
    Request::new("POST", path).as_user(ADA, None).with_body(b)
}
fn call(s: &mut State, path: &str, b: Value) -> Result<Value> {
    handle(s, &post(path, b))
}
fn list(s: &mut State, q: &str) -> Value {
    handle(
        s,
        &Request::new("GET", &format!("/tasks?{q}")).as_user(ADA, None),
    )
    .unwrap()
}
fn task(s: &mut State, text: &str) -> String {
    let m = call(s, "/tasks", json!({"channel":"work","text":text})).unwrap();
    m["task"]["id"].as_str().unwrap().to_owned()
}
fn act(s: &mut State, id: &str, action: &str, b: Value) -> Result<Value> {
    call(s, &format!("/tasks/{id}/{action}"), b)
}
fn claim(s: &mut State, id: &str) -> Value {
    act(s, id, "claim", json!({})).unwrap()["claim"].clone()
}
fn complete(s: &mut State, id: &str) {
    let proof = claim(s, id);
    act(s, id, "complete", proof).unwrap();
}
fn state(s: &State, id: &str) -> String {
    let root = &s.messages[id];
    let value = root.task.as_ref().unwrap().state;
    assert_eq!(value.as_str(), root.labels["board.task"]);
    value.to_string()
}
fn error(answer: Result<Value>, expected: &str) {
    let err = answer.unwrap_err();
    assert_eq!(err.code, expected, "{err:?}");
}

#[test]
fn adopted_threads_keep_their_author_and_links_to_replies() {
    let mut s = State::default();
    let root = board_messages::post(
        &mut s,
        &post(
            "/messages",
            json!({"channel":"reports","text":"fix export"}),
        )
        .as_user(BO, None),
    )
    .unwrap();
    let id = root["id"].as_str().unwrap();
    let reply =
        board_messages::post(&mut s, &post("/messages", json!({"re":id,"text":"on it"}))).unwrap();
    error(act(&mut s, id, "claim", json!({})), "not_a_task");
    error(
        call(&mut s, "/tasks", json!({"re":reply["id"]})),
        "invalid_request",
    );
    error(
        call(&mut s, "/tasks", json!({"re":id,"needs":[id]})),
        "invalid_needs",
    );
    error(
        call(&mut s, "/tasks", json!({"re":id,"text":"changed"})),
        "invalid_request",
    );
    let root = call(&mut s, "/tasks", json!({"re":id})).unwrap()["task"].clone();
    assert_eq!(root["by"]["principal"], BO);
    assert_eq!(root["task"]["owner"], ADA);
    assert_eq!(root["task"]["assignedBy"]["actor"], ADA);
    assert_eq!(root["task"]["needsBy"], Value::Null);
    assert_eq!(root["text"], "fix export");
    assert_eq!(root["revision"], id.parse::<u64>().unwrap());
    assert_eq!(state(&s, id), "ready");
    error(call(&mut s, "/tasks", json!({"re":id})), "already_a_task");
    let rows = list(&mut s, "owner=ada&by=bo");
    assert_eq!(rows["tasks"][0]["replies"], 1);
    assert_eq!(rows["tasks"][0]["last"]["id"], reply["id"]);
}

#[test]
fn separate_post_and_batch_id_namespaces_and_replay_with_current_state() {
    let mut s = State::default();
    board_messages::post(
        &mut s,
        &post(
            "/messages",
            json!({"channel":"work","text":"x","id":"taken"}),
        ),
    )
    .unwrap();
    error(
        call(
            &mut s,
            "/tasks",
            json!({"channel":"work","text":"x","id":"taken"}),
        ),
        "duplicate_id",
    );
    let b = json!({"channel":"work","text":"deploy","id":"deploy","claim":true});
    let first = call(&mut s, "/tasks", b.clone()).unwrap();
    let again = call(&mut s, "/tasks", b.clone()).unwrap();
    assert_eq!(again["task"], first["task"]);
    assert!(again.get("claim").is_none());
    let id = first["task"]["id"].as_str().unwrap();
    act(&mut s, id, "complete", first["claim"].clone()).unwrap();
    assert_eq!(
        call(&mut s, "/tasks", b).unwrap()["task"]["task"]["state"],
        "completed"
    );
    let batch = json!({"id":"deploy","channel":"work","tasks":[{"text":"deploy 2"}]});
    let roots = call(&mut s, "/tasks/batch", batch.clone()).unwrap();
    let held = roots["tasks"][0]["id"].as_str().unwrap();
    claim(&mut s, held);
    assert_eq!(
        call(&mut s, "/tasks/batch", batch.clone()).unwrap()["tasks"][0]["task"]["state"],
        "claimed"
    );
    let get = Request::new("GET", "/tasks/batch/deploy").as_user(ADA, None);
    assert_eq!(handle(&mut s, &get).unwrap()["tasks"][0]["id"], held);
    error(
        handle(&mut s, &get.clone().as_user(BO, None)),
        "batch_not_found",
    );
    error(
        handle(&mut s, &post("/tasks/batch", batch).as_user(BO, None)),
        "duplicate_id",
    );
    error(
        call(
            &mut s,
            "/tasks/batch",
            json!({"id":"deploy","channel":"work","tasks":[{"text":"changed"}]}),
        ),
        "duplicate_id",
    );
    assert_eq!(s.messages.len(), 3);
}

#[test]
fn batch_forward_edges_and_completed_dependencies_occupy_log_positions() {
    let mut s = State::default();
    let done = task(&mut s, "done");
    complete(&mut s, &done);
    let n = s.events.len();
    let batch = call(
        &mut s,
        "/tasks/batch",
        json!({"channel":"work","tasks":[
            {"text":"review","needs":[{"key":"fix"}]},
            {"text":"ship earlier","needs":[done]},
            {"text":"fix","key":"fix","labels":{"role":"fix"},"noSync":true},
            {"text":"ship all","needs":[{"key":"fix"},done,done]}
        ]}),
    )
    .unwrap();
    let rows = batch["tasks"].as_array().unwrap();
    let fix = rows[2]["id"].as_str().unwrap();
    assert_eq!(rows[0]["task"]["needs"], json!([fix]));
    assert_eq!(rows[1]["task"]["state"], "ready");
    assert_eq!(rows[2]["noSync"], true);
    assert_eq!(rows[3]["task"]["needs"], json!([done, fix]));
    assert_eq!(
        s.events[n..]
            .iter()
            .map(|e| e.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "message.posted",
            "task.created",
            "message.posted",
            "task.created",
            "task.ready",
            "message.posted",
            "task.created",
            "message.posted",
            "task.created"
        ]
    );
    for event in &s.events[n..] {
        if event.kind == EventKind::MessagePosted {
            assert_eq!(event.message.as_ref().unwrap().id, event.cursor);
        }
    }
    complete(&mut s, fix);
    assert_eq!(s.events[s.events.len() - 2].payload["id"], rows[0]["id"]);
    assert_eq!(s.events.last().unwrap().payload["id"], rows[3]["id"]);
    assert_eq!(
        list(&mut s, "state=ready")["tasks"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn invalid_batch_graphs_leave_nothing() {
    let mut s = State::default();
    for tasks in [
        json!([{"key":"a","text":"A"},{"key":"a","text":"B"}]),
        json!([{"key":"a","text":"A","needs":[{"key":"b"}]}]),
        json!([{"key":"a","text":"A","needs":[{"key":"a"}]}]),
        json!([{"key":"a","text":"A","needs":[{"key":"b"}]},{"key":"b","text":"B","needs":[{"key":"a"}]}]),
        json!([{"text":"A"},{"text":"B","needs":["77"]}]),
    ] {
        error(
            call(
                &mut s,
                "/tasks/batch",
                json!({"channel":"queue","tasks":tasks}),
            ),
            "invalid_needs",
        );
    }
    error(
        call(
            &mut s,
            "/tasks/batch",
            json!({"channel":"queue","tasks":vec![json!({"text":"A"});101]}),
        ),
        "batch_too_large",
    );
    assert_eq!(s, State::default());
}

#[test]
fn lease_proofs_are_single_claim_secrets_and_not_part_of_the_feed() {
    let mut s = State::default();
    let id = task(&mut s, "build");
    let before = s.seq;
    for seconds in [json!(1), json!(29), json!(3601), json!("30")] {
        error(
            act(&mut s, &id, "claim", json!({"lease":seconds})),
            "invalid_request",
        );
    }
    assert_eq!(before, s.seq);
    let own = "D".repeat(43);
    let first = act(&mut s, &id, "claim", json!({"lease":30,"token":own})).unwrap();
    let proof = &first["claim"];
    assert_eq!(proof["epoch"], 1);
    assert_eq!(proof["token"], own);
    let again = act(&mut s, &id, "claim", json!({"token":own})).unwrap();
    assert_eq!(again, first);
    error(act(&mut s, &id, "claim", json!({})), "task_claimed");
    error(
        act(&mut s, &id, "complete", json!({"epoch":2,"token":own})),
        "claim_lost",
    );
    let new = act(
        &mut s,
        &id,
        "renew",
        json!({"epoch":1,"token":own,"lease":3600}),
    )
    .unwrap();
    assert!(new["until"].as_str() > proof["until"].as_str());
    assert_eq!(new["task"]["task"]["claim"]["until"], new["until"]);
    let dump = serde_json::to_string(&s).unwrap();
    assert!(!dump.contains(&own));
    let feed = serde_json::to_string(&s.events).unwrap();
    assert!(!feed.contains("token"));
    assert!(!feed.contains("digest"));
    let mut restored: State = serde_json::from_str(&dump).unwrap();
    act(&mut restored, &id, "release", proof.clone()).unwrap();
    assert_eq!(state(&restored, &id), "ready");
    error(
        act(&mut restored, &id, "complete", proof.clone()),
        "claim_lost",
    );
}

#[test]
fn an_expired_claim_is_ready_before_or_after_timer_delivery() {
    let mut s = State::default();
    let id = task(&mut s, "build");
    let first = claim(&mut s, &id);
    s.extra.tasks.leases.get_mut(&id).unwrap().until = 0;
    assert_eq!(list(&mut s, "state=ready")["tasks"][0]["message"]["id"], id);
    error(act(&mut s, &id, "renew", first.clone()), "claim_lost");
    let second = claim(&mut s, &id);
    assert_eq!(second["epoch"], 2);
    assert_ne!(second["token"], first["token"]);
    assert_eq!(s.events[s.events.len() - 2].kind.as_str(), "task.expired");
    for verb in ["release", "fail", "complete", "block", "renew"] {
        let mut b = first.clone();
        b["reason"] = json!("no longer mine");
        error(act(&mut s, &id, verb, b), "claim_lost");
    }
    tick(&mut s);
    assert_eq!(state(&s, &id), "claimed");
    s.extra.tasks.leases.get_mut(&id).unwrap().until = 0;
    tick(&mut s);
    let seq = s.seq;
    tick(&mut s);
    assert_eq!(seq, s.seq);
    assert_eq!(state(&s, &id), "ready");
    assert_eq!(s.events.last().unwrap().kind.as_str(), "task.expired");
}

#[test]
fn holds_renew_waits_and_respect_fencing() {
    let mut s = State::default();
    let first = task(&mut s, "first");
    let second = task(&mut s, "second");
    act(&mut s, &second, "needs", json!({"needs":[first]})).unwrap();
    act(
        &mut s,
        &second,
        "block",
        json!({"kind":"review","reason":"check"}),
    )
    .unwrap();
    error(act(&mut s, &second, "claim", json!({})), "task_blocked");
    act(&mut s, &second, "unblock", json!({})).unwrap();
    assert_eq!(state(&s, &second), "waiting");
    act(&mut s, &second, "block", json!({"reason":"check again"})).unwrap();
    complete(&mut s, &first);
    assert_eq!(state(&s, &second), "blocked");
    act(&mut s, &second, "unblock", json!({})).unwrap();
    assert_eq!(
        s.events[s.events.len() - 2]
            .message
            .as_ref()
            .unwrap()
            .task
            .as_ref()
            .unwrap()
            .state,
        TaskState::Waiting
    );
    assert_eq!(s.events.last().unwrap().kind.as_str(), "task.ready");
    let mut held = claim(&mut s, &second);
    error(
        act(&mut s, &second, "block", json!({"reason":"without proof"})),
        "task_claimed",
    );
    held["reason"] = json!("check this");
    act(&mut s, &second, "block", held.clone()).unwrap();
    error(act(&mut s, &second, "release", held), "claim_lost");
    act(&mut s, &second, "needs", json!({"needs":[]})).unwrap();
    assert_eq!(state(&s, &second), "blocked");
    assert!(
        s.messages[&second]
            .task
            .as_ref()
            .unwrap()
            .needs_by
            .is_none()
    );
    act(&mut s, &second, "unblock", json!({})).unwrap();
    assert_eq!(state(&s, &second), "ready");
}

#[test]
fn failure_and_cancellation_never_wake_waiters() {
    let mut s = State::default();
    let a = task(&mut s, "a");
    let b = task(&mut s, "b");
    let c = task(&mut s, "c");
    act(&mut s, &b, "needs", json!({"needs":[a]})).unwrap();
    act(&mut s, &c, "needs", json!({"needs":[b]})).unwrap();
    error(
        act(&mut s, &a, "needs", json!({"needs":[c]})),
        "invalid_needs",
    );
    let mut proof = claim(&mut s, &a);
    proof["reason"] = json!("transient");
    act(&mut s, &a, "fail", proof).unwrap();
    assert_eq!(state(&s, &b), "waiting");
    error(
        act(&mut s, &a, "assign", json!({"for":null})),
        "task_finished",
    );
    act(&mut s, &a, "reopen", json!({})).unwrap();
    assert!(s.messages[&a].task.as_ref().unwrap().reason.is_none());
    complete(&mut s, &a);
    assert_eq!(state(&s, &b), "ready");
    act(&mut s, &b, "cancel", json!({"reason":"withdrawn"})).unwrap();
    assert_eq!(state(&s, &c), "waiting");
    error(
        call(
            &mut s,
            "/tasks",
            json!({"channel":"work","text":"other","needs":[b]}),
        ),
        "invalid_needs",
    );
    act(&mut s, &c, "needs", json!({"needs":[a]})).unwrap();
    assert_eq!(state(&s, &c), "ready");
    let seq = s.seq;
    act(&mut s, &c, "needs", json!({"needs":[a,a]})).unwrap();
    assert_eq!(s.seq, seq);
}

#[test]
fn pool_claims_prefer_exact_assignments_then_the_oldest_permitted_owner() {
    let mut s = State::default();
    let worker = post(
        "/tasks/claim",
        json!({"channel":"work/","label":{"step":"test"}}),
    )
    .as_user(ADA, Some("dev"));
    let older = handle(
        &mut s,
        &post(
            "/tasks",
            json!({"channel":"work","text":"theirs","labels":{"step":"test"}}),
        )
        .as_user(BO, None),
    )
    .unwrap();
    let pooled = call(
        &mut s,
        "/tasks",
        json!({"channel":"work","text":"pooled","labels":{"step":"test"}}),
    )
    .unwrap();
    let child=call(&mut s,"/tasks",json!({"channel":"work","text":"child","labels":{"step":"test"},"for":format!("{ADA}+dev/7")})).unwrap();
    let mine=call(&mut s,"/tasks",json!({"channel":"work/sub","text":"mine","labels":{"step":"test"},"for":format!("{ADA}+dev")})).unwrap();
    assert_eq!(
        handle(&mut s, &worker).unwrap()["task"]["id"],
        mine["task"]["id"]
    );
    assert_eq!(
        handle(&mut s, &worker).unwrap()["task"]["id"],
        pooled["task"]["id"]
    );
    assert_eq!(handle(&mut s, &worker).unwrap(), json!({"task":null}));
    let mut take = worker.clone();
    take.body["from"] = json!(["bo"]);
    error(handle(&mut s, &take), "invalid_from");
    take.body["from"] = json!([BO]);
    assert_eq!(
        handle(&mut s, &take).unwrap()["task"]["id"],
        older["task"]["id"]
    );
    let path = format!("/tasks/{}/claim", child["task"]["id"].as_str().unwrap());
    error(
        handle(
            &mut s,
            &post(&path, json!({})).as_user(&format!("{ADA}+dev/7"), None),
        ),
        "task_assigned",
    );
    let got = handle(&mut s, &post(&path, json!({})).as_user(ADA, Some("dev"))).unwrap();
    assert_eq!(got["task"]["task"]["claim"]["actor"], format!("{ADA}+dev"));
    assert_eq!(
        list(&mut s, "for=local:user:ada%2Bdev/")["tasks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        list(&mut s, "for=local:user:ada%2Bdev")["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn narrowed_access_keeps_hidden_needs_private_and_profiles_separate() {
    let mut s = State::default();
    let id = task(&mut s, "private");
    let mut narrow = post(
        "/tasks",
        json!({"channel":"shared","text":"unseen need","needs":[id]}),
    );
    narrow.headers["x-board-can"] = json!("shared=read,post,label");
    error(handle(&mut s, &narrow), "invalid_needs");
    narrow.path = format!("/tasks/{id}/claim");
    narrow.body = json!({});
    error(handle(&mut s, &narrow), "message_not_found");
    let mut edit = post(&format!("/tasks/{id}/cancel"), json!({"reason":"withdraw"}))
        .as_user(ADA, Some("other"));
    edit.headers["x-board-can"] = json!("*=read,label,post");
    error(handle(&mut s, &edit), "task_not_owned");
    let mut owner = edit.as_user(ADA, None);
    owner.headers["x-board-can"] = json!("work=read");
    error(handle(&mut s, &owner), "task_not_owned");
    owner.headers["x-board-can"] = json!("work=read,post");
    handle(&mut s, &owner).unwrap();
    assert_eq!(state(&s, &id), "canceled");
}

#[test]
fn blind_sender_gets_only_original_batch_and_task_snapshots() {
    let mut s = State::default();
    let mut filing = post("/tasks", json!({"channel":"inbox","text":"one","id":"1"}));
    let mut batch = post(
        "/tasks/batch",
        json!({"channel":"inbox","tasks":[{"text":"two"}],"id":"2"}),
    );
    for r in [&mut filing, &mut batch] {
        r.headers["x-board-can"] = json!("inbox=post");
    }
    let a = handle(&mut s, &filing).unwrap();
    let b = handle(&mut s, &batch).unwrap();
    for root in [&a["task"], &b["tasks"][0]] {
        claim(&mut s, root["id"].as_str().unwrap());
    }
    assert_eq!(handle(&mut s, &filing).unwrap(), a);
    assert_eq!(handle(&mut s, &batch).unwrap(), b);
    let disclosed = call(
        &mut s,
        "/tasks",
        json!({"channel":"inbox","text":"known to reader","id":"3"}),
    )
    .unwrap();
    filing.body["id"] = json!("3");
    error(handle(&mut s, &filing), "duplicate_id");
    assert_ne!(disclosed["task"]["blind"], true);
}

#[test]
fn paging_order_is_numeric_and_latest_follows_replies() {
    let mut s = State::default();
    let made:Vec<_>=(0..14).map(|n|call(&mut s,"/tasks",json!({"channel":"work","text":n.to_string(),"labels":{"step":if n%2==0{"a"}else{"b"}}})).unwrap()["task"]["id"].clone()).collect();
    let page = list(&mut s, "limit=5&label=step&label=board.task=ready|claimed");
    let rows = page["tasks"].as_array().unwrap();
    for n in 0..5 {
        assert_eq!(rows[n]["message"]["id"], made[n]);
    }
    assert_eq!(page["cursor"], made[4]);
    let after = list(
        &mut s,
        &format!("limit=5&after={}", page["cursor"].as_str().unwrap()),
    );
    assert_eq!(after["tasks"][0]["message"]["id"], made[5]);
    let reply = board_messages::post(
        &mut s,
        &post("/messages", json!({"re":made[0],"text":"update"})),
    )
    .unwrap();
    // Make the timestamp ordering deterministic even if the posts shared a millisecond.
    s.messages
        .get_mut(reply["id"].as_str().unwrap())
        .unwrap()
        .created_at = "2099-12-31T00:00:00.000Z".into();
    let last = list(&mut s, "latest=1&limit=1");
    assert_eq!(last["tasks"][0]["message"]["id"], made[0]);
    assert_eq!(last["tasks"][0]["last"]["id"], reply["id"]);
    for (q, why) in [
        ("state=done", "invalid_request"),
        ("after=b", "invalid_cursor"),
        ("after=0&latest=1", "invalid_request"),
    ] {
        error(
            handle(&mut s, &Request::new("GET", &format!("/tasks?{q}"))),
            why,
        );
    }
}

#[test]
fn task_root_edit_and_delete_end_the_previous_claim() {
    let mut s = State::default();
    let root = board_messages::post(
        &mut s,
        &post("/messages", json!({"channel":"work","text":"issue"})).as_user(BO, None),
    )
    .unwrap();
    let id = root["id"].as_str().unwrap();
    let claimed = call(&mut s, "/tasks", json!({"re":id,"claim":true})).unwrap();
    board_messages::handle(
        &mut s,
        &post(
            &format!("/messages/{id}/edit"),
            json!({"text":"updated issue"}),
        )
        .as_user(BO, None),
    )
    .unwrap();
    assert_eq!(state(&s, id), "blocked");
    assert_eq!(
        s.messages[id]
            .task
            .as_ref()
            .unwrap()
            .blocked
            .as_ref()
            .unwrap()
            .kind
            .as_deref(),
        Some("edited")
    );
    error(
        act(&mut s, id, "complete", claimed["claim"].clone()),
        "claim_lost",
    );
    act(&mut s, id, "unblock", json!({})).unwrap();
    claim(&mut s, id);
    board_messages::handle(
        &mut s,
        &post(&format!("/messages/{id}/delete"), json!({})).as_user(BO, None),
    )
    .unwrap();
    assert_eq!(s.events[s.events.len() - 2].kind.as_str(), "task.canceled");
    assert_eq!(s.events.last().unwrap().kind.as_str(), "message.deleted");
    assert_eq!(
        s.messages[id].task.as_ref().unwrap().state,
        TaskState::Canceled
    );
    assert!(s.messages[id].labels.is_empty());
    assert_eq!(list(&mut s, "state=all")["tasks"], json!([]));
    assert!(!s.extra.tasks.leases.contains_key(id));
}

#[test]
fn body_limits_and_missing_attachments_fail_without_starting_threads() {
    let mut s = State::default();
    for (b, why) in [
        (
            json!({"text":"x","channel":"q","labels":{"board.task":"ready"}}),
            "reserved_label",
        ),
        (
            json!({"text":"x","channel":"q","for":"other+invalid"}),
            "invalid_request",
        ),
        (
            json!({"text":"x","channel":"q","token":"z".repeat(43)}),
            "invalid_request",
        ),
        (
            json!({"text":"x","channel":"q","id":"0f8fad5b-d9cb-8469-a165-70867728950e"}),
            "invalid_request",
        ),
        (
            json!({"text":"x","channel":"q","id":"key:local:user:bo:0123456789abcdef0123456789abcdef"}),
            "invalid_request",
        ),
        (
            json!({"text":"x","channel":"q","needs":(1..=21).map(|n|n.to_string()).collect::<Vec<_>>()}),
            "invalid_request",
        ),
        (
            json!({"text":"🦀".repeat(5001),"channel":"q"}),
            "text_too_long",
        ),
        (
            json!({"text":"x","channel":"q","attachments":["AAAAAAAAAAAAAAAAAAAAAA"]}),
            "attachment_not_found",
        ),
    ] {
        error(call(&mut s, "/tasks", b), why);
    }
    error(
        call(
            &mut s,
            "/tasks/batch",
            json!({"channel":"q","tasks":[{"text":"fine"},{"text":"missing","attachments":["AAAAAAAAAAAAAAAAAAAAAA"]}]}),
        ),
        "attachment_not_found",
    );
    assert_eq!(s, State::default());
    let id = task(&mut s, "checks");
    for b in [
        json!({"reason":"x","kind":"edited"}),
        json!({"reason":"x","kind":"k".repeat(65)}),
        json!({"reason":"🦀".repeat(501)}),
        json!({"reason":"x","epoch":1}),
    ] {
        error(act(&mut s, &id, "block", b), "invalid_request");
    }
    let held = claim(&mut s, &id);
    error(
        act(&mut s, &id, "needs", json!({"needs":[]})),
        "task_claimed",
    );
    let mut too_long = held.clone();
    too_long["result"] = json!("x".repeat(1001));
    error(act(&mut s, &id, "complete", too_long), "invalid_request");
    act(&mut s, &id, "complete", held).unwrap();
}

#[test]
fn walk_limit_checks_only_added_edges_and_stops_at_readable_done_work() {
    let mut s = State::default();
    let x = task(&mut s, "dependent");
    let mut prev = String::new();
    // Store a chain as if recovered from the store, without building 501 historical snapshots.
    for n in 100..601 {
        let id = n.to_string();
        let needs = if prev.is_empty() { vec![] } else { vec![prev] };
        s.messages.insert(
            id.clone(),
            Message {
                id: id.clone(),
                channel: "work".into(),
                task: Some(Task {
                    state: TaskState::Waiting,
                    needs,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        prev = id;
    }
    error(
        act(&mut s, &x, "needs", json!({"needs":[prev]})),
        "invalid_needs",
    );
    s.messages
        .get_mut("599")
        .unwrap()
        .task
        .as_mut()
        .unwrap()
        .state = TaskState::Completed;
    act(&mut s, &x, "needs", json!({"needs":[prev]})).unwrap();
    assert_eq!(state(&s, &x), "waiting");
    act(&mut s, &x, "needs", json!({"needs":[]})).unwrap();
    s.messages.get_mut("599").unwrap().channel = "elsewhere".into();
    let mut restricted = post(&format!("/tasks/{x}/needs"), json!({"needs":[prev]}));
    restricted.headers["x-board-can"] = json!("work=read,post,label");
    error(handle(&mut s, &restricted), "invalid_needs");
}

#[test]
fn a_profile_cannot_be_impersonated_by_a_principal_with_the_same_spelling() {
    let mut s = State::default();
    let owner = format!("{ADA}+worker");
    let made = call(
        &mut s,
        "/tasks",
        json!({"channel":"work","text":"check","for":owner}),
    )
    .unwrap();
    let t = made["task"]["id"].as_str().unwrap();
    let queue = post("/tasks/claim", json!({"channel":"work","from":[ADA]}));
    let lookalike = queue.clone().as_user(&owner, None);
    assert_eq!(handle(&mut s, &lookalike).unwrap(), json!({"task":null}));
    let direct = post(&format!("/tasks/{t}/claim"), json!({})).as_user(&owner, None);
    error(handle(&mut s, &direct), "task_assigned");
    assert_eq!(state(&s, t), "ready");
    let real = queue.as_user(ADA, Some("worker"));
    assert_eq!(handle(&mut s, &real).unwrap()["task"]["id"], t);
}

#[test]
fn queue_prefers_own_assignment_but_never_automatically_takes_a_childs_work() {
    let mut s = State::default();
    let target = format!("{ADA}+worker/12");
    let made = call(
        &mut s,
        "/tasks",
        json!({"channel":"work/build","text":"compile","for":target}),
    )
    .unwrap();
    let t = made["task"]["id"].as_str().unwrap();
    let other = task(&mut s, "generic");
    let queue = post("/tasks/claim", json!({"channel":"work/"})).as_user(ADA, Some("worker"));
    assert_eq!(handle(&mut s, &queue).unwrap()["task"]["id"], other);
    assert_eq!(handle(&mut s, &queue).unwrap(), json!({"task":null}));
    let by_id = post(&format!("/tasks/{t}/claim"), json!({})).as_user(ADA, Some("worker"));
    let got = handle(&mut s, &by_id).unwrap();
    assert_eq!(
        got["task"]["task"]["claim"]["actor"],
        format!("{ADA}+worker")
    );
    assert_eq!(
        list(&mut s, "for=ada/worker/")["tasks"][0]["message"]["id"],
        t
    );
    assert_eq!(list(&mut s, "for=ada/worker")["tasks"], json!([]));
}

#[test]
fn only_changed_tasks_publish_the_changing_actor() {
    let mut s = State::default();
    let t = task(&mut s, "build");
    let unchanged = post(&format!("/tasks/{t}/unblock"), json!({})).as_user(BO, None);
    let before = s.seq;
    handle(&mut s, &unchanged).unwrap();
    assert_eq!(s.seq, before);
    assert!(!s.actors.contains_key(BO));
    let change = post(
        &format!("/tasks/{t}/assign"),
        json!({"for":format!("{ADA}+worker")}),
    )
    .as_user(BO, None);
    handle(&mut s, &change).unwrap();
    assert_eq!(s.seq, before + 2);
    assert_eq!(s.events[s.events.len() - 2].kind.as_str(), "actor.seen");
    let event = s.events.last().unwrap();
    assert_eq!(event.kind.as_str(), "task.assigned");
    assert_eq!(event.actor.as_ref().unwrap().id.as_deref(), Some(BO));
    assert_eq!(event.by.as_ref(), Some(&change.by));
    assert_eq!(
        event
            .message
            .as_ref()
            .unwrap()
            .task
            .as_ref()
            .unwrap()
            .assigned_by
            .as_ref(),
        Some(&change.by)
    );
    handle(&mut s, &change).unwrap();
    assert_eq!(s.seq, before + 2);
}

#[test]
fn capacity_errors_identify_the_task_within_the_batch() {
    let mut s = State::default();
    let too_many = (1..=21).map(|n| n.to_string()).collect::<Vec<_>>();
    for (row, detail) in [
        (
            json!({"text":"long key","key":"k".repeat(65)}),
            "tasks.1.key: a task's key is at most 64 characters",
        ),
        (
            json!({"text":"files","attachments":vec!["A".repeat(22);11]}),
            "tasks.1.attachments: a message carries at most 10",
        ),
        (
            json!({"text":"many needs","needs":too_many}),
            "tasks.1.needs: a task waits for at most 20 tasks",
        ),
    ] {
        let err = call(
            &mut s,
            "/tasks/batch",
            json!({"channel":"work","tasks":[{"text":"fine"},row]}),
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        assert_eq!(err.message, detail);
        assert_eq!(s, State::default());
    }
    let rows = (0..100)
        .map(|n| {
            let mut row = json!({"key":format!("step-{n}"),"text":format!("step {n}")});
            if n > 0 {
                row["needs"] = json!([{"key":format!("step-{}",n-1)}]);
            }
            row
        })
        .collect::<Vec<_>>();
    let got = call(
        &mut s,
        "/tasks/batch",
        json!({"channel":"work","tasks":rows}),
    )
    .unwrap();
    let made = got["tasks"].as_array().unwrap();
    assert_eq!(made.len(), 100);
    for (i, root) in made.iter().enumerate() {
        assert_eq!(root["text"], format!("step {i}"));
        if i > 0 {
            assert_eq!(root["task"]["state"], "waiting");
            assert_eq!(root["task"]["needs"], json!([made[i - 1]["id"]]));
        } else {
            assert_eq!(root["task"]["state"], "ready");
        }
    }
}

#[test]
fn failed_initial_claim_neither_adopts_a_thread_nor_posts_a_new_one() {
    let mut s = State::default();
    let needed = task(&mut s, "prerequisite");
    let old = board_messages::post(
        &mut s,
        &post("/messages", json!({"channel":"work","text":"issue"})),
    )
    .unwrap();
    let id = old["id"].as_str().unwrap();
    let before = s.clone();
    let err = call(
        &mut s,
        "/tasks",
        json!({"re":id,"needs":[needed],"claim":true}),
    )
    .unwrap_err();
    assert_eq!(err.code, "task_waiting");
    assert_eq!(
        err.message,
        format!("#{id} would wait for #{needed}: it wasn't made a task")
    );
    let target = format!("{ADA}+worker");
    let err = call(&mut s, "/tasks", json!({"re":id,"for":target,"claim":true})).unwrap_err();
    assert_eq!(err.code, "task_assigned");
    assert_eq!(
        err.message,
        format!("#{id} would be assigned to {target}: it wasn't made a task")
    );
    error(
        call(
            &mut s,
            "/tasks",
            json!({"channel":"other","text":"another","needs":[needed],"claim":true}),
        ),
        "task_waiting",
    );
    error(
        call(
            &mut s,
            "/tasks",
            json!({"channel":"other","text":"another","for":target,"claim":true}),
        ),
        "task_assigned",
    );
    assert_eq!(s, before);
}

#[test]
fn a_lease_that_lapsed_before_changing_needs_is_fenced_first() {
    let mut s = State::default();
    let a = task(&mut s, "prepare");
    let b = task(&mut s, "build");
    let old = claim(&mut s, &b);
    s.extra.tasks.leases.get_mut(&b).unwrap().until = 0;
    let before = s.events.len();
    let got = act(&mut s, &b, "needs", json!({"needs":[a]})).unwrap();
    assert_eq!(got["task"]["task"]["state"], "waiting");
    assert_eq!(s.events[before].kind.as_str(), "task.expired");
    assert_eq!(s.events[before + 1].kind.as_str(), "task.needs_changed");
    assert_eq!(s.events.len(), before + 2);
    error(act(&mut s, &b, "complete", old), "claim_lost");
    complete(&mut s, &a);
    assert_eq!(state(&s, &b), "ready");
}

#[test]
fn event_carries_a_frozen_task_snapshot_and_the_message_revision_stays_fixed() {
    let mut s = State::default();
    let id = task(&mut s, "publish");
    let revision = s.messages[&id].revision;
    let proof = claim(&mut s, &id);
    let claimed = s.events.len() - 1;
    let mut block = proof.clone();
    block["kind"] = json!("approval");
    block["reason"] = json!("verify");
    act(&mut s, &id, "block", block).unwrap();
    let blocked = s.events.len() - 1;
    act(&mut s, &id, "unblock", json!({})).unwrap();
    let unblocked = s.events.len() - 1;
    let mut second = claim(&mut s, &id);
    second["result"] = json!("sent");
    act(&mut s, &id, "complete", second).unwrap();
    for (at, kind, state, epoch) in [
        (claimed, EventKind::TaskClaimed, TaskState::Claimed, 1),
        (blocked, EventKind::TaskBlocked, TaskState::Blocked, 1),
        (unblocked, EventKind::TaskUnblocked, TaskState::Ready, 1),
        (
            s.events.len() - 1,
            EventKind::TaskCompleted,
            TaskState::Completed,
            2,
        ),
    ] {
        let event = &s.events[at];
        assert_eq!(event.kind, kind);
        let snapshot = event.message.as_ref().unwrap();
        let task = snapshot.task.as_ref().unwrap();
        assert_eq!(snapshot.revision, revision);
        assert_eq!(snapshot.version.to_string(), event.cursor);
        assert_eq!(snapshot.labels["board.task"], state.as_str());
        assert_eq!(task.epoch, epoch);
        assert_eq!(task.state, state);
        assert_eq!(task.claim.is_some(), state == TaskState::Claimed);
        assert_eq!(
            task.blocked.as_ref().map(|h| h.reason.as_str()),
            (state == TaskState::Blocked).then_some("verify")
        );
        assert_eq!(
            task.result.as_deref(),
            (state == TaskState::Completed).then_some("sent")
        );
    }
    assert_eq!(
        s.events.last().unwrap().message.as_ref(),
        Some(&s.messages[&id])
    );
    assert!(s.extra.tasks.leases.is_empty());
    assert_eq!(json!(s.extra)["tasks"]["leases"], json!({}));
}

#[test]
fn task_receipts_and_unknown_fields_survive_a_restart() {
    let mut s = State::default();
    let single = json!({"channel":"work","id":"one","text":"send"});
    let batch = json!({"channel":"work","id":"two","tasks":[{"key":"b","text":"finish","needs":[{"key":"a"}]},{"key":"a","text":"start"}]});
    let made = call(&mut s, "/tasks", single.clone()).unwrap();
    let rows = call(&mut s, "/tasks/batch", batch.clone()).unwrap();
    let id = made["task"]["id"].as_str().unwrap();
    let proof = claim(&mut s, id);
    let mut saved = json!(s);
    saved["extra"]["tasks"]["batches"]["two"]["ext"] = json!({"team":"local"});
    saved["messages"][id]["task"]["metadata"] = json!({"workId":17});
    saved["messages"][id]["task"]["claim"]["leaseClass"] = json!("ordinary");
    let mut restored: State = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(json!(restored), saved);
    assert_eq!(
        restored.extra.tasks.posts["one"]
            .original
            .task
            .as_ref()
            .unwrap()
            .state,
        TaskState::Ready
    );
    let before = restored.seq;
    assert_eq!(
        call(&mut restored, "/tasks", single).unwrap()["task"]["task"]["state"],
        "claimed"
    );
    assert_eq!(call(&mut restored, "/tasks/batch", batch).unwrap(), rows);
    assert_eq!(restored.seq, before);
    let renewed = act(&mut restored, id, "renew", proof.clone()).unwrap();
    assert_eq!(renewed["task"]["task"]["claim"]["leaseClass"], "ordinary");
    let released = act(&mut restored, id, "release", proof).unwrap();
    assert_eq!(released["task"]["task"]["metadata"]["workId"], 17);
    assert_eq!(released["task"]["task"]["claim"], Value::Null);
}

#[test]
fn a_stale_timer_cannot_expire_a_newer_epoch() {
    let mut s = State::default();
    let id = task(&mut s, "run");
    let first = claim(&mut s, &id);
    act(&mut s, &id, "release", first).unwrap();
    let second = claim(&mut s, &id);
    let mut stale = s.clone();
    let timer = stale.extra.tasks.leases.get_mut(&id).unwrap();
    timer.epoch -= 1;
    timer.until = 0;
    let before = stale.clone();
    tick(&mut stale);
    assert_eq!(stale, before);
    let mut wrong = second.clone();
    wrong["token"] = json!("not-the-holder");
    let before = s.clone();
    error(act(&mut s, &id, "renew", wrong), "claim_lost");
    assert_eq!(s, before);
    act(&mut s, &id, "complete", second).unwrap();
    assert_eq!(
        s.messages[&id].task.as_ref().unwrap().state,
        TaskState::Completed
    );
}

fn downstream(s: &mut State, kind: &str, deps: &[&str]) -> String {
    let row = json!({"channel":"work","text":kind,"needs":deps,"labels":{"kind":kind}});
    call(s, "/tasks", row).unwrap()["task"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn revise_invalidates_diamond_once_and_holds_completed_side_effects() {
    let mut s = State::default();
    let a = task(&mut s, "code");
    complete(&mut s, &a);
    let b = downstream(&mut s, "review", &[&a]);
    let c = downstream(&mut s, "verification", &[&a]);
    complete(&mut s, &b);
    complete(&mut s, &c);
    let d = downstream(&mut s, "deploy", &[&b, &c]);
    complete(&mut s, &d);
    let e = downstream(&mut s, "check", &[&d]);
    let revise = json!({"epoch":1,"reason":"bug 91"});
    let before = s.seq;
    act(&mut s, &a, "revise", revise.clone()).unwrap();
    act(&mut s, &a, "revise", revise.clone()).unwrap();
    assert_eq!(before + 5, s.seq);
    assert_eq!(state(&s, &a), "ready");
    for id in [&b, &c, &e] {
        assert_eq!(state(&s, id), "waiting");
        error(act(&mut s, id, "claim", json!({})), "task_waiting");
    }
    assert_eq!(state(&s, &d), "blocked");
    assert_eq!(
        s.messages[&d]
            .task
            .as_ref()
            .unwrap()
            .blocked
            .as_ref()
            .unwrap()
            .kind
            .as_deref(),
        Some("revalidation")
    );
    complete(&mut s, &a);
    error(act(&mut s, &a, "revise", revise), "stale_epoch");
    for id in [&b, &c] {
        assert_eq!(state(&s, id), "ready");
        complete(&mut s, id);
    }
    assert_eq!(state(&s, &d), "blocked");
    act(&mut s, &d, "unblock", json!({})).unwrap();
    complete(&mut s, &d);
    assert_eq!(state(&s, &e), "ready");
}

#[test]
fn revise_fails_atomically_on_transitive_claim_and_expires_stale_lease() {
    let mut s = State::default();
    let a = task(&mut s, "build");
    complete(&mut s, &a);
    let b = downstream(&mut s, "review", &[&a]);
    complete(&mut s, &b);
    let c = downstream(&mut s, "verification", &[&b]);
    let proof = claim(&mut s, &c);
    let revision = json!({"epoch":1,"reason":"fix"});
    let before = s.seq;
    error(act(&mut s, &a, "revise", revision.clone()), "task_claimed");
    assert_eq!(s.seq, before);
    assert_eq!(state(&s, &a), "completed");
    assert_eq!(state(&s, &b), "completed");
    assert_eq!(state(&s, &c), "claimed");
    s.extra.tasks.leases.get_mut(&c).unwrap().until = 0;
    act(&mut s, &a, "revise", revision).unwrap();
    assert_eq!(state(&s, &c), "waiting");
    error(act(&mut s, &c, "complete", proof), "claim_lost");
    assert!(!s.extra.tasks.leases.contains_key(&c));
}

#[test]
fn a_failed_review_stays_failed_and_reopening_it_must_check_upstream_again() {
    let mut s = State::default();
    let a = task(&mut s, "build");
    complete(&mut s, &a);
    let b = downstream(&mut s, "review", &[&a]);
    let mut proof = claim(&mut s, &b);
    proof["reason"] = json!("wrong output");
    act(&mut s, &b, "fail", proof).unwrap();
    act(
        &mut s,
        &a,
        "revise",
        json!({"epoch":1,"reason":"wrong output"}),
    )
    .unwrap();
    assert_eq!(state(&s, &b), "failed");
    act(&mut s, &b, "reopen", json!({})).unwrap();
    assert_eq!(state(&s, &b), "waiting");
    complete(&mut s, &a);
    let grant = act(&mut s, &b, "claim", json!({})).unwrap();
    assert_eq!(grant["task"]["task"]["retryReason"], "wrong output");
}

#[test]
fn hidden_dependent_blocks_revision_without_disclosing_its_details() {
    let mut s = State::default();
    let a = task(&mut s, "build");
    complete(&mut s, &a);
    call(
        &mut s,
        "/tasks",
        json!({"channel":"secret","text":"classified","needs":[a]}),
    )
    .unwrap();
    let mut revise = post(
        &format!("/tasks/{a}/revise"),
        json!({"epoch":1,"reason":"fix"}),
    );
    revise.headers["x-board-can"] = json!("work=read,post,label");
    let before = s.seq;
    let err = handle(&mut s, &revise).unwrap_err();
    assert_eq!(err.code, "revision_conflict");
    assert!(!err.to_string().contains("secret"));
    assert_eq!(s.seq, before);
    for q in ["/tasks?overview=true", "/tasks/activity?channel=secret"] {
        let mut r = Request::new("GET", q).as_user(ADA, None);
        r.headers = revise.headers.clone();
        let page = handle(&mut s, &r).unwrap();
        assert!(!page.to_string().contains("classified"));
        if q.starts_with("/tasks?") {
            assert_eq!(page["counts"]["total"], 1);
        } else {
            assert_eq!(page["events"], json!([]));
        }
    }
}

#[test]
fn deleted_completions_and_relabeled_side_effects_cannot_enable_unchecked_reruns() {
    let mut s = State::default();
    let a = task(&mut s, "build");
    complete(&mut s, &a);
    let b = downstream(&mut s, "review", &[&a]);
    complete(&mut s, &b);
    let c = downstream(&mut s, "check", &[&b]);
    let d = downstream(&mut s, "publish", &[&a]);
    complete(&mut s, &d);
    board_messages::handle(&mut s, &post(&format!("/messages/{b}/delete"), json!({}))).unwrap();
    board_messages::handle(
        &mut s,
        &post(
            &format!("/messages/{d}/labels"),
            json!({"set":{"kind":"review"}}),
        ),
    )
    .unwrap();
    act(&mut s, &a, "revise", json!({"epoch":1,"reason":"review"})).unwrap();
    complete(&mut s, &a);
    assert!(s.messages[&b].deleted);
    assert_eq!(
        s.messages[&b].task.as_ref().unwrap().state,
        TaskState::Canceled
    );
    assert_eq!(state(&s, &c), "waiting");
    assert_eq!(state(&s, &d), "blocked");
    act(&mut s, &d, "unblock", json!({})).unwrap();
    let held = act(&mut s, &d, "claim", json!({})).unwrap();
    assert!(
        held["task"]["task"]["retryReason"]
            .as_str()
            .unwrap()
            .contains("side effects")
    );
}

#[test]
fn a_retry_during_revision_keeps_both_feedback_and_latest_failure() {
    let mut s = State::default();
    let a = task(&mut s, "build");
    complete(&mut s, &a);
    let before = s.seq;
    for body in [
        json!({"epoch":1}),
        json!({"reason":"fix"}),
        json!({"epoch":1,"reason":"  "}),
        json!({"epoch":1,"reason":"🗒".repeat(501)}),
    ] {
        error(act(&mut s, &a, "revise", body), "invalid_request");
    }
    let mut wrong_owner = post(
        &format!("/tasks/{a}/revise"),
        json!({"epoch":1,"reason":"fix"}),
    )
    .as_user(BO, None);
    wrong_owner.headers["x-board-can"] = json!("work=read,post,label");
    error(handle(&mut s, &wrong_owner), "task_not_owned");
    assert_eq!(s.seq, before);
    act(&mut s, &a, "revise", json!({"epoch":1,"reason":"fix"})).unwrap();
    let mut proof = claim(&mut s, &a);
    proof["reason"] = json!("disk full");
    act(&mut s, &a, "fail", proof).unwrap();
    act(&mut s, &a, "reopen", json!({})).unwrap();
    let grant = act(&mut s, &a, "claim", json!({})).unwrap();
    assert_eq!(grant["task"]["task"]["revisionReason"], "fix");
    assert_eq!(grant["task"]["task"]["retryReason"], "disk full");
    assert_eq!(grant["task"]["task"]["epoch"], 3);
}

#[test]
fn overview_includes_expired_claims_as_ready_without_exposing_tokens() {
    let mut s = State::default();
    let id = task(&mut s, "expired");
    let proof = claim(&mut s, &id);
    s.extra.tasks.leases.get_mut(&id).unwrap().until = 0;
    let page = list(&mut s, "state=claimed&overview=true");
    assert_eq!(page["counts"]["ready"], 1);
    assert_eq!(page["counts"]["claimed"], 0);
    assert_eq!(page["attention"], json!([]));
    assert!(!page.to_string().contains(proof["token"].as_str().unwrap()));
}
