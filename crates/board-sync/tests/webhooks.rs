use base64::{Engine, engine::general_purpose::STANDARD};
use board_core::{Request, State, millis, now};
use board_sync::{handle, lease, observe};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

fn signed(key: &str, body: Value, signature: &str, prefix: &str) -> Request {
    let mut req = Request::new("POST", &format!("/webhooks/{key}")).with_body(body);
    req.raw = serde_json::to_vec(&req.body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(b"secret").unwrap();
    if key == "slack" {
        let time = (millis() / 1000).to_string();
        req.headers["x-slack-request-timestamp"] = json!(time);
        mac.update(format!("v0:{time}:").as_bytes());
    }
    mac.update(&req.raw);
    req.headers[signature] = json!(format!(
        "{prefix}{}",
        hex::encode(mac.finalize().into_bytes())
    ));
    req
}

fn send(s: &mut State, r: &Request) {
    let start = s.seq;
    handle(s, r).unwrap();
    observe(s, r, start).unwrap();
}
fn github(typ: &str, uid: &str, mut body: Value) -> Request {
    body["repository"] = json!({"id":11,"full_name":"org/repo"});
    body["sender"] = json!({"login":"ada","id":1});
    let mut req = signed("code", body, "x-hub-signature-256", "sha256=");
    req.headers["x-github-event"] = json!(typ);
    req.headers["x-github-delivery"] = json!(uid);
    req
}
#[tokio::test]
async fn signed_pr_review_and_lifecycle_changes_share_the_same_root() {
    let mut s = State::default();
    s.extra.providers =
        json!({"code":{"platform":"github","channels":{"org/repo":"pulls"},"secret":"secret"}});
    let pr = json!({"title":"Review this","number":12,"html_url":"https://github.com/org/repo/pull/12","head":{"sha":"abcdef01234"},"labels":[{"name":"Good First Issue"}]});
    let opened = github(
        "pull_request",
        "event-1",
        json!({"action":"opened","pull_request":pr}),
    );
    let mut tampered = opened.clone();
    tampered.raw.push(b' ');
    assert_eq!(handle(&mut s, &tampered).unwrap_err().status, 401);
    send(&mut s, &opened);
    send(&mut s, &opened);
    assert_eq!(s.messages.len(), 1);
    let root = s.messages.values().next().unwrap().clone();
    assert_eq!(
        root.text,
        "PR #12: Review this\nhttps://github.com/org/repo/pull/12"
    );
    assert_eq!(root.by.actor, "code:user:1");
    assert_eq!(root.labels["pr"], "org/repo#12");
    assert_eq!(root.labels["tag.good-first-issue"], "Good First Issue");
    let comment = github(
        "pull_request_review_comment",
        "event-2",
        json!({"action":"created","pull_request":pr,"comment":{"id":55,"path":"src/lib.rs","line":7,"body":"Fix this","user":{"id":2,"login":"grace"}}}),
    );
    send(&mut s, &comment);
    let reply = s
        .messages
        .values()
        .find(|m| m.re.as_deref() == Some(root.id.as_str()))
        .unwrap();
    assert_eq!(reply.origin["subthread"], "code:org/repo:12:rc:55");
    assert_eq!(reply.origin["context"], "src/lib.rs:7");
    let review = github(
        "pull_request_review",
        "event-3",
        json!({"action":"submitted","pull_request":pr,"review":{"state":"approved","body":"thanks"}}),
    );
    send(&mut s, &review);
    assert_eq!(s.messages[&root.id].labels["review"], "approved");
    let mut merged = pr;
    merged["labels"] = json!([]);
    merged["merged"] = json!(true);
    send(
        &mut s,
        &github(
            "pull_request",
            "event-4",
            json!({"action":"closed","pull_request":merged}),
        ),
    );
    assert_eq!(s.messages[&root.id].labels["state"], "merged");
    assert!(
        !s.messages[&root.id]
            .labels
            .contains_key("tag.good-first-issue")
    );
    assert!(lease(&mut s).is_none());
}

fn slack(id: &str, body: Value) -> Request {
    signed(
        "slack",
        json!({"event_id":id,"type":"event_callback","event":body}),
        "x-slack-signature",
        "v0=",
    )
}
#[tokio::test]
async fn slack_verifies_challenge_edits_reactions_deletes_and_no_echo() {
    let mut s = State::default();
    s.extra.providers = json!({"slack":{"channels":{"C1":"chat"},"secret":"secret"}});
    let challenge = signed(
        "slack",
        json!({"type":"url_verification","challenge":"xyz"}),
        "x-slack-signature",
        "v0=",
    );
    assert_eq!(
        handle(&mut s, &challenge).unwrap(),
        json!({"challenge":"xyz"})
    );
    let message =
        json!({"type":"message","user":"U1","text":"hello <@U2>","channel":"C1","ts":"1.000001"});
    send(&mut s, &slack("1", message.clone()));
    assert_eq!(
        s.messages.values().next().unwrap().text,
        "hello @[slack:user:U2]"
    );
    let mut edited = message.clone();
    edited["text"] = json!("edited");
    send(
        &mut s,
        &slack(
            "2",
            json!({"type":"message","subtype":"message_changed","channel":"C1","message":edited,"previous_message":message}),
        ),
    );
    assert_eq!(s.messages.values().next().unwrap().text, "edited");
    send(
        &mut s,
        &slack(
            "3",
            json!({"type":"reaction_added","user":"U2","item":{"channel":"C1","ts":"1.000001","type":"message"},"reaction":"+1"}),
        ),
    );
    assert_eq!(
        s.messages.values().next().unwrap().reactions["thumbs_up"],
        ["slack:user:U2"]
    );
    send(
        &mut s,
        &slack(
            "4",
            json!({"type":"message","subtype":"message_deleted","previous_message":edited,"channel":"C1"}),
        ),
    );
    assert!(s.messages.values().next().unwrap().deleted);
    let history = handle(&mut s, &Request::new("GET", "/inbox/slack")).unwrap();
    assert_eq!(history["events"].as_array().unwrap().len(), 4);
    assert!(lease(&mut s).is_none());
}
#[tokio::test]
async fn linear_and_plain_keep_separate_native_threads() {
    let mut s = State::default();
    s.extra.providers = json!({"linear":{"channels":{"ENG":"engineering"},"secret":"secret"},"plain":{"channels":{"w_1":"support"},"secret":"secret"}});
    let issue = json!({"id":"id-1","identifier":"ENG-42","title":"Investigate","state":{"type":"backlog"},"priorityLabel":"High","labels":[{"name":"Bug"}]});
    let actor = json!({"id":"a","name":"Jane","type":"user"});
    send(
        &mut s,
        &signed(
            "linear",
            json!({"type":"Issue","action":"create","actor":actor,"data":issue}),
            "linear-signature",
            "",
        ),
    );
    send(
        &mut s,
        &signed(
            "linear",
            json!({"type":"Comment","action":"create","actor":actor,"data":{"id":"c1","body":"My comment","issue":issue}}),
            "linear-signature",
            "",
        ),
    );
    let support = json!({"id":"event-1","type":"thread.thread_created","workspaceId":"w_1","webhookMetadata":{"webhookDeliveryAttemptTimestamp":now()},"payload":{"thread":{"id":"th_2","title":"Ticket","ref":"T-2","status":"TODO","createdBy":{"userId":"u_3"}}}});
    send(
        &mut s,
        &signed("plain", support, "plain-request-signature", ""),
    );
    assert_eq!(s.messages.len(), 3);
    let root = s
        .messages
        .values()
        .find(|v| v.origin["thread"] == "linear:ENG:id-1" && v.is_root())
        .unwrap();
    assert_eq!(root.labels["priority"], "high");
    assert_eq!(root.labels["tag.bug"], "Bug");
    assert!(
        s.messages
            .values()
            .any(|v| v.re.as_deref() == Some(root.id.as_str()) && v.text == "My comment")
    );
    assert!(s.messages.values().any(|v| {
        v.channel == "support"
            && v.labels
                .get("plain.status")
                .is_some_and(|status| status == "todo")
    }));
    assert!(lease(&mut s).is_none());
}

#[tokio::test]
async fn jira_site_webhook_groups_moved_issues_and_converts_documents_and_changes() {
    let mut s = State::default();
    s.extra.providers = json!({"jira":{"platform":"jira","site":"acme","channels":{"acme":"issues"},"secret":"secret"}});
    let actor = json!({"accountId":"uid:1","displayName":"Renée Martínez"});
    let mut issue = json!({"id":"10012","self":"https://acme.atlassian.net/rest/api/2/issue/10012","key":"ENG-12",
        "fields":{"summary":"A report","description":{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"first"}]},{"type":"paragraph","content":[{"type":"text","text":"second "},{"type":"mention","attrs":{"text":"@Jane"}}]}]},
        "status":{"name":"To Do","statusCategory":{"key":"new"}},"priority":{"name":"High"},"labels":["Important"],"assignee":actor}});
    let event = |body| signed("jira", body, "x-hub-signature", "sha256=");
    send(
        &mut s,
        &event(json!({"webhookEvent":"jira:issue_created","issue":issue,"user":actor})),
    );
    let root = s.messages.values().next().unwrap().clone();
    let id = root.id.as_str();
    assert_eq!(
        root.text,
        "ENG-12: A report\nhttps://acme.atlassian.net/browse/ENG-12\n\nfirst\n\nsecond @Jane"
    );
    assert_eq!(root.labels["state"], "unstarted");
    assert_eq!(root.labels["assignee.renee-martinez"], "Renée Martínez");
    assert_eq!(root.author.as_ref().unwrap().handle, "renee-martinez");
    issue["key"] = json!("FIX-7");
    issue["fields"]["summary"] = json!("A fix");
    issue["fields"]["status"] =
        json!({"name":"In Progress","statusCategory":{"key":"indeterminate"}});
    issue["fields"]["labels"] = json!([]);
    issue["fields"]["priority"] = Value::Null;
    send(
        &mut s,
        &event(
            json!({"webhookEvent":"jira:issue_updated","issue":issue,"user":actor,"changelog":{"items":[{"field":"Key","fromString":"ENG-12","toString":"FIX-7"},{"field":"status","fromString":"To Do","toString":"In Progress"}]}}),
        ),
    );
    let changed = &s.messages[id];
    assert_eq!(changed.labels["status"], "in-progress");
    assert!(
        !changed.labels.contains_key("tag.important") && !changed.labels.contains_key("priority")
    );
    assert!(changed.text.starts_with("FIX-7: A fix"));
    assert!(s.messages.values().any(|m| m.re.as_deref() == Some(id)
        && m.text == "Key: ENG-12 → FIX-7\nstatus: To Do → In Progress"));
    let comment = |kind: &str, text: &str| {
        event(
            json!({"webhookEvent":kind,"issue":issue,"comment":{"author":actor,"id":"9","body":text}}),
        )
    };
    send(&mut s, &comment("comment_created", "One"));
    send(&mut s, &comment("comment_updated", "Two"));
    assert!(
        s.messages
            .values()
            .any(|m| m.re.as_deref() == Some(id) && m.text == "Two")
    );
    send(&mut s, &comment("comment_deleted", ""));
    assert!(
        s.messages
            .values()
            .any(|m| m.re.as_deref() == Some(id) && m.deleted)
    );
    assert!(lease(&mut s).is_none());
}

#[tokio::test]
async fn github_ci_uses_latest_head_and_clears_only_the_passing_workflow() {
    let mut s = State::default();
    s.extra.providers =
        json!({"code":{"platform":"github","channels":{"org/repo":"pulls"},"secret":"secret"}});
    let opened = github(
        "pull_request",
        "open",
        json!({"action":"opened","pull_request":{"title":"Start","number":9,"head":{"sha":"current"},"labels":[{"name":"Help"}]}}),
    );
    send(&mut s, &opened);
    let id = s.messages.values().next().unwrap().id.clone();
    let run = |workflow: &str, head: &str, result: &str| {
        github(
            "workflow_run",
            &format!("{workflow}-{head}-{result}"),
            json!({
                "action": "completed",
                "workflow_run": {
                    "name": workflow,
                    "path": format!(".github/workflows/{workflow}.yml"),
                    "head_sha":head,
                    "conclusion":result,
                    "pull_requests":[{"number":9,"head":{"sha":head}}]
                }
            }),
        )
    };
    let before = s.seq;
    send(&mut s, &run("ci", "stale", "failure"));
    assert_eq!(before, s.seq);
    send(&mut s, &run("ci", "current", "failure"));
    send(&mut s, &run("lint", "current", "timed_out"));
    send(&mut s, &run("tests", "current", "failure"));
    let prior = &s.messages[&id].labels;
    assert_eq!(prior["ci.11-9.ci"], "failure");
    let expected: Vec<_> = prior
        .keys()
        .filter(|key| key.as_str() != "ci.11-9.ci")
        .cloned()
        .collect();
    send(&mut s, &run("ci", "current", "success"));
    let labels = &s.messages[&id].labels;
    assert_eq!(labels.keys().cloned().collect::<Vec<_>>(), expected);
    assert_eq!(labels["ci.11-9.lint"], "timed_out");
    assert_eq!(labels["ci.11-9.tests"], "failure");
    assert_eq!(labels["tag.help"], "Help");
}

fn plain_request(id: &str, authorization: Option<&str>) -> Request {
    let body = json!({
        "id": id,
        "type": "thread.thread_created",
        "workspaceId": "w_1",
        "webhookMetadata": {"webhookDeliveryAttemptTimestamp": now()},
        "payload": {"thread": {"id": "th_2", "title": "Ticket", "ref": "T-2", "status": "TODO", "createdBy": {"userId": "u_3"}}}
    });
    let mut req = signed("plain", body, "plain-request-signature", "");
    if let Some(value) = authorization {
        req.headers["authorization"] = json!(value);
    }
    req
}

#[tokio::test]
async fn plain_basic_auth_accepts_case_insensitive_scheme_and_rejects_bad_credentials() {
    let mut s = State::default();
    s.extra.providers =
        json!({"plain":{"channels":{"w_1":"support"},"secret":"secret","basicAuth":"user:pass"}});
    let encoded = STANDARD.encode("user:pass");
    let wrong = format!("Basic {}", STANDARD.encode("user:wrong"));
    for (id, authorization) in [
        ("plain-missing", None),
        ("plain-wrong-scheme", Some(format!("Bearer {encoded}"))),
        ("plain-wrong", Some(wrong)),
    ] {
        let req = plain_request(id, authorization.as_deref());
        let error = handle(&mut s, &req).unwrap_err();
        assert_eq!(error.status, 401, "{id}");
        assert_eq!(error.code, "invalid_signature", "{id}");
    }
    for (id, authorization) in [
        ("plain-basic", format!("Basic {encoded}")),
        ("plain-lower", format!("basic {encoded}")),
    ] {
        let req = plain_request(id, Some(&authorization));
        handle(&mut s, &req).unwrap();
    }
    assert!(
        s.messages
            .values()
            .any(|message| message.channel == "support")
    );
}
