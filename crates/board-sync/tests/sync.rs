use board_core::{Error, Request, State};
use board_sync::{entries, handle, lease, observe, settle, validate_registration};
use serde_json::{Value, json};

fn remote(s: &mut State) -> Value {
    let principal = Request::default().principal().to_string();
    let registration = json!([{"key":"work","platform":"slack"}]);
    validate_registration(s, &Request::default(), &registration).unwrap();
    s.extra["sync"]["registrations"][principal] = registration.clone();
    assert_eq!(entries(s), registration);
    json!({"op":"post","author":{"id":"work:user:A","handle":"ada","name":"Ada","avatar":null,"isBot":false},
        "from":"work","channel":"team","text":"hello","origin":{"thread":"work:C:1","message":"1","subthread":null,"channel":"work:C","context":null},"id":"post-1"})
}
fn write(s: &mut State, path: &str, body: Value) -> Value {
    handle(s, &Request::new("POST", path).with_body(body)).unwrap()
}
fn get(s: &mut State, path: &str) -> Value {
    handle(s, &Request::new("GET", path)).unwrap()
}
#[test]
fn remote_posts_use_scoped_profiles_and_retries_keep_the_first_id() {
    let mut s = State::default();
    let mut first = remote(&mut s);
    first["text"] = json!("ping @[work:user:B]");
    first["mentioned"] =
        json!([{"id":"work:user:B","name":"Bob","handle":"bob","avatar":null,"isBot":false}]);
    let posted = write(&mut s, "/sync/imports", first.clone());
    let id = posted["message"].as_str().unwrap();
    let m = &s.messages[id];
    assert_eq!(m["by"]["actor"], "local:user:agent+work:user:A");
    assert_eq!(m["author"]["name"], "Ada");
    assert_eq!(m["text"], "ping @[local:user:agent+work:user:B]");
    assert_eq!(s.actors["local:user:agent+work:user:B"]["name"], "Bob");
    assert_eq!(get(&mut s, "/sync/find?post=post-1")["message"], id);
    let mut retry = first.clone();
    retry.as_object_mut().unwrap().remove("origin");
    assert_eq!(write(&mut s, "/sync/imports", retry), posted);
    first["id"] = json!("post-2");
    assert_eq!(
        handle(
            &mut s,
            &Request::new("POST", "/sync/imports").with_body(first.clone())
        )
        .unwrap_err()
        .code,
        "already_synced"
    );
    first["from"] = json!("other");
    assert_eq!(
        handle(
            &mut s,
            &Request::new("POST", "/sync/imports").with_body(first)
        )
        .unwrap_err()
        .status,
        403
    );
    let thread = get(&mut s, "/sync/find?thread=work:C:1&message=1");
    assert_eq!(thread["message"], id);
    assert_eq!(
        get(
            &mut s,
            &format!("/sync/threads/{}", thread["thread"].as_str().unwrap())
        )["root"],
        id
    );
}
#[test]
fn import_retries_match_by_place_and_author_after_thread_resolution() {
    let mut s = State::default();
    let mut post = remote(&mut s);
    let root = write(&mut s, "/sync/imports", post.clone());
    let root_id = root["message"].as_str().unwrap();
    let thread = s.messages[root_id]["thread"].clone();
    post.as_object_mut().unwrap().remove("channel");
    post["id"] = json!("reply");
    post["re"] = thread;
    post["origin"]["message"] = json!("2");
    let reply = write(&mut s, "/sync/imports", post.clone());
    post["text"] = json!("changed");
    post["re"] = json!(root_id);
    assert_eq!(write(&mut s, "/sync/imports", post.clone()), reply);
    for changed in ["actor", "replyTo"] {
        let mut different = post.clone();
        if changed == "actor" {
            different["author"]["id"] = json!("work:user:B");
        } else {
            different["re"] = reply["message"].clone();
        }
        let error = handle(
            &mut s,
            &Request::new("POST", "/sync/imports").with_body(different),
        )
        .unwrap_err();
        assert_eq!(error.code, "duplicate_id");
    }
}
#[test]
fn receipts_carry_files_and_do_not_leak_between_sync_principals() {
    let mut s = State::default();
    let first = remote(&mut s);
    let post = write(&mut s, "/sync/imports", first);
    let id = post["message"].as_str().unwrap();
    let thread = s.messages[id]["thread"].as_str().unwrap().to_owned();
    let target = "work:C:9";
    let receipt = json!({"kind":"message","message":thread,"target":target,"external":{"thread":target,"message":"2"}});
    assert_eq!(
        handle(
            &mut s,
            &Request::new("POST", "/sync/receipts").with_body(receipt.clone())
        )
        .unwrap_err()
        .code,
        "not_a_target"
    );
    write(
        &mut s,
        "/sync/receipts",
        json!({"kind":"thread","targetKind":"thread","message":id,"target":target,"cause":"request"}),
    );
    write(&mut s, "/sync/receipts", receipt);
    write(
        &mut s,
        "/sync/receipts",
        json!({"kind":"files","message":id,"target":target,"files":["F1"]}),
    );
    let path = format!("/sync/copies?message={id}");
    assert_eq!(
        get(&mut s, &path)["copies"][id][target],
        json!({"thread":target,"message":"2","files":["F1"]})
    );
    let other = Request::new("GET", &path).as_user("local:user:bob", None);
    assert_eq!(handle(&mut s, &other).unwrap()["copies"][id], json!({}));
    assert_eq!(
        get(&mut s, &format!("/messages/{id}/sync"))["targets"][1]["message"],
        "2"
    );
    assert_eq!(
        get(&mut s, &format!("/messages/{thread}/sync"))["targets"][1]["message"],
        "2"
    );
}
#[test]
fn grouped_review_records_resolve_the_pr_and_both_comment_urls() {
    let mut s = State::default();
    let mut first = remote(&mut s);
    s.extra["sync"]["registrations"][Request::default().principal()][0]["platform"] =
        json!("github");
    first["origin"] = json!({"thread":"work:org/repo:12","message":"lifecycle:2","channel":"work:org/repo","subthread":null,"context":null});
    let post = write(&mut s, "/sync/imports", first.clone());
    let id = post["message"].as_str().unwrap();
    first.as_object_mut().unwrap().remove("channel");
    first["re"] = json!(id);
    first["id"] = json!("reply-1");
    first["origin"]["subthread"] = json!("work:org/repo:12:rc:5");
    first["origin"]["message"] = json!("6");
    let reply = write(&mut s, "/sync/imports", first);
    let comment = get(
        &mut s,
        "/links?url=https://github.com/org/repo/pull/12%23discussion_r6",
    );
    assert_eq!(comment["message"]["id"], id);
    assert_eq!(comment["replies"][0]["id"], reply["message"]);
    assert_eq!(
        get(&mut s, "/links?url=https://github.com/org/repo/pull/12")["message"]["id"],
        id
    );
    assert_eq!(
        get(&mut s, "/sync/find?thread=work:org/repo:12:rc:5&message=6")["message"],
        reply["message"]
    );
}
#[test]
fn inbox_lease_excludes_the_rest_of_a_thread_until_ack() {
    let mut s = State::default();
    let item = |n: &str, t: &str| json!({"id":n,"event":{"kind":"deleted","channel":"work:C","thread":t,"subthread":null,"message":n},"raw":{"x":n}});
    let payload =
        json!({"events":[item("1","work:C:1"),item("2","work:C:1"),item("3","work:C:3")]});
    for _ in 0..2 {
        write(&mut s, "/inbox/work", payload.clone());
    }
    let page = get(&mut s, "/inbox/work/next");
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["event"]["message"], "1");
    assert_eq!(page["items"][1]["event"]["message"], "3");
    assert_eq!(get(&mut s, "/inbox/work/next")["items"], json!([]));
    let id = page["items"][0]["id"].as_str().unwrap();
    let ack = format!("/inbox/work/{id}/ack");
    assert_eq!(
        handle(
            &mut s,
            &Request::new("POST", &ack).with_body(json!({"lease":"no"}))
        )
        .unwrap_err()
        .code,
        "stale_lease"
    );
    let body = json!({"lease":page["items"][0]["lease"]});
    write(&mut s, &ack, body.clone());
    assert_eq!(
        handle(&mut s, &Request::new("POST", &ack).with_body(body))
            .unwrap_err()
            .code,
        "no_item"
    );
    assert_eq!(
        get(&mut s, "/inbox/work/next")["items"][0]["event"]["message"],
        "2"
    );
    assert_eq!(
        get(&mut s, "/inbox/work")["events"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}
fn post(s: &mut State, body: Value) -> Value {
    let before = s.seq;
    let r = Request::new("POST", "/messages").with_body(body);
    let value = board_messages::post(s, &r).unwrap();
    observe(s, &r, before).unwrap();
    value
}
#[test]
fn ordered_deliveries_keep_secrets_out_of_queue_and_retry_before_replies() {
    let mut s = State::default();
    s.extra["providers"] = json!({"work":{"platform":"slack","channels":{"C":"team"},"token":"do-not-persist-in-job"}});
    let registration = json!([{"key":"work","platform":"slack"}]);
    assert_eq!(
        validate_registration(&s, &Request::default(), &registration)
            .unwrap_err()
            .code,
        "sync_key_taken"
    );
    let local = post(
        &mut s,
        json!({"channel":"team","text":"local","noSync":true}),
    );
    post(&mut s, json!({"re":local["id"],"text":"private"}));
    assert!(lease(&mut s).is_none());
    let root = post(&mut s, json!({"channel":"team","text":"root"}));
    post(&mut s, json!({"re":root["id"],"text":"reply"}));
    assert!(
        !s.extra["sync"]["outbox"]
            .to_string()
            .contains("do-not-persist-in-job")
    );
    let job = lease(&mut s).unwrap();
    assert_eq!(job["place"], "work:C");
    assert!(lease(&mut s).is_none());
    settle(
        &mut s,
        &job,
        Err(Error::new(503, "service_unavailable", "later")),
    )
    .unwrap();
    assert!(lease(&mut s).is_none());
    s.extra["sync"]["outbox"][0]["until"] = json!(0);
    let retry = lease(&mut s).unwrap();
    assert_eq!(retry["attempt"], 1);
    settle(
        &mut s,
        &job,
        Ok(json!({"thread":"work:C:old","message":"old"})),
    )
    .unwrap();
    assert!(lease(&mut s).is_none());
    settle(
        &mut s,
        &retry,
        Ok(json!({"thread":"work:C:10","message":"10"})),
    )
    .unwrap();
    let reply = lease(&mut s).unwrap();
    assert_eq!(reply["place"], "work:C:10");
    assert_eq!(reply["message"]["text"], "reply");
    settle(
        &mut s,
        &reply,
        Ok(json!({"thread":"work:C:10","message":"11"})),
    )
    .unwrap();
    assert!(lease(&mut s).is_none());
}

#[test]
fn replay_restores_receipts_without_delivering_or_appending_events() {
    let mut s = State::default();
    let first = remote(&mut s);
    let imported = write(&mut s, "/sync/imports", first.clone());
    let id = imported["message"].as_str().unwrap();
    let target = "work:C9";
    let body = json!({"kind":"message","message":id,"target":target,"external":{"thread":"work:C9:2","message":"2"}});
    write(
        &mut s,
        "/sync/receipts",
        json!({"kind":"thread","targetKind":"channel","message":id,"target":target,"cause":"request"}),
    );
    write(&mut s, "/sync/receipts", body.clone());
    write(
        &mut s,
        "/sync/receipts",
        json!({"kind":"files","message":id,"target":target,"files":["F9"]}),
    );
    let seq = s.seq;
    let events = s.events.clone();
    let copies = get(&mut s, &format!("/sync/copies?message={id}"));
    let registration = s.extra["sync"]["registrations"].clone();
    s.extra["sync"] = json!({"registrations":registration});
    board_sync::replay(&mut s).unwrap();
    assert_eq!(get(&mut s, &format!("/sync/copies?message={id}")), copies);
    assert_eq!(
        get(&mut s, "/sync/find?thread=work:C9:2&message=2")["message"],
        id
    );
    assert_eq!(get(&mut s, "/sync/find?post=post-1")["message"], id);
    assert_eq!(write(&mut s, "/sync/imports", first), imported);
    write(&mut s, "/sync/receipts", body);
    assert_eq!(s.seq, seq);
    assert_eq!(s.events, events);
    assert!(lease(&mut s).is_none());
}
