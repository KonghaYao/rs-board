use board_core::{Error, Request, State};
use board_sync::{entries, handle, lease, observe, settle, validate_registration};
use serde_json::{Value, json};

fn remote(s: &mut State) -> Value {
    let principal = Request::default().principal().to_string();
    let registration = json!([{"key":"work","platform":"slack"}]);
    validate_registration(s, &Request::default(), &registration).unwrap();
    s.extra.sync["registrations"][principal] = registration.clone();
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
    assert_eq!(m.by.actor, "local:user:agent+work:user:A");
    assert_eq!(m.author.as_ref().unwrap().name, "Ada");
    assert_eq!(m.text, "ping @[local:user:agent+work:user:B]");
    assert_eq!(s.actors["local:user:agent+work:user:B"].name, "Bob");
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
    let thread = json!(s.messages[root_id].thread);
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
    let thread = s.messages[id].thread.clone();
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
    s.extra.sync["registrations"][Request::default().principal()][0]["platform"] = json!("github");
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
    s.extra.providers = json!({"work":{"platform":"slack","channels":{"C":"team"},"token":"do-not-persist-in-job"}});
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
        !s.extra.sync["outbox"]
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
    s.extra.sync["outbox"][0]["until"] = json!(0);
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
    let registration = s.extra.sync["registrations"].clone();
    s.extra.sync = json!({"registrations":registration});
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

#[test]
fn profile_updates_keep_earlier_event_snapshots_and_link_previews() {
    let mut s = State::default();
    let mut source = remote(&mut s);
    let avatar = "https://example.invalid/ada.png";
    source["author"]["avatar"] = json!(avatar);
    source["author"]["person"] = json!("local:user:ada");
    let root = write(&mut s, "/sync/imports", source.clone());
    let id = root["message"].as_str().unwrap();
    let original = &s.messages[id];
    assert_eq!(
        original.by,
        board_core::By::new(Request::default().principal(), Some("work:user:A"))
    );
    let profile = original.author.as_ref().unwrap();
    assert_eq!(profile.person.as_deref(), Some("local:user:ada"));
    assert_eq!(profile.platform.as_deref(), Some("slack"));
    assert_eq!(profile.via.as_ref().unwrap().name, "agent");
    assert_eq!(profile.verified, Some(true));

    let thread = original.thread.clone();
    source.as_object_mut().unwrap().remove("channel");
    source["author"]["name"] = json!("Ada Lovelace");
    source["author"]["avatar"] = Value::Null;
    source["id"] = json!("post-2");
    source["re"] = json!(thread);
    source["origin"]["message"] = json!("2");
    source["links"] = json!([{"message":thread, "url":"https://example.invalid/ref"}]);
    let reply = write(&mut s, "/sync/imports", source);
    let current = s.messages[id].author.as_ref().unwrap();
    assert_eq!(current.name, "Ada Lovelace");
    assert_eq!(current.avatar.as_deref(), Some(avatar));
    let child = &s.messages[reply["message"].as_str().unwrap()];
    assert_eq!(child.root_id(), id);
    assert_eq!(child.links[0]["message"], id);
    assert_eq!(child.links[0]["snapshot"]["author"], "Ada");
    assert_eq!(child.links[0]["snapshot"]["text"], "hello");
    let posted = s
        .events
        .iter()
        .find(|e| e.id == id && e.kind == board_core::EventKind::MessagePosted)
        .unwrap();
    let snapshot = posted.message.as_ref().unwrap();
    assert_eq!(posted.by.as_ref(), Some(&snapshot.by));
    let event_actor = posted.actor.as_ref().unwrap();
    assert_eq!(event_actor.id.as_deref(), Some(snapshot.by.actor.as_str()));
    assert_eq!(event_actor.name, "Ada");
    assert_eq!(snapshot.author.as_ref().unwrap().name, "Ada");
    assert_eq!(snapshot.origin["thread"], "work:C:1");
    assert_eq!(snapshot.from.as_deref(), Some("work"));
}

#[test]
fn failed_delivery_remains_visible_until_success_and_survives_reload() {
    let mut s = State::default();
    let source = remote(&mut s);
    let root = write(&mut s, "/sync/imports", source);
    let id = root["message"].as_str().unwrap();
    let target = "work:C7";
    write(
        &mut s,
        "/sync/receipts",
        json!({"kind":"thread","targetKind":"channel","message":id,"target":target,"cause":"request"}),
    );
    let failed = json!({"kind":"failed","message":id,"target":target,"error":"timeout"});
    write(&mut s, "/sync/receipts", failed.clone());
    let seq = s.seq;
    assert_eq!(s.messages[id].version, seq);
    assert_eq!(s.messages[id].undelivered[target], "timeout");
    write(&mut s, "/sync/receipts", failed);
    assert_eq!(s.seq, seq);
    let mut loaded: State = board_core::decode(json!(s)).unwrap();
    let path = format!("/messages/{id}/sync");
    assert_eq!(
        get(&mut loaded, &path)["targets"][1]["undelivered"],
        "timeout"
    );
    write(
        &mut loaded,
        "/sync/receipts",
        json!({"kind":"message","message":id,"target":target,"external":{"thread":"work:C7:3","message":"3"}}),
    );
    assert_eq!(loaded.messages[id].version, seq + 1);
    assert!(!loaded.messages[id].undelivered.contains_key(target));
    let last = loaded.events.last().unwrap();
    assert_eq!(last.kind, board_core::EventKind::MessageSynced);
    assert!(
        !last
            .message
            .as_ref()
            .unwrap()
            .undelivered
            .contains_key(target)
    );
    let previous = &loaded.events[loaded.events.len() - 2];
    assert_eq!(previous.kind, board_core::EventKind::MessageSyncFailed);
    assert_eq!(
        previous.message.as_ref().unwrap().undelivered[target],
        "timeout"
    );
}

#[test]
fn observing_a_batch_backfills_each_message_once_for_each_route() {
    let mut s = State::default();
    s.extra.providers =
        json!({"chat":{"platform":"slack","channels":{"C1":"team", "C2":{"channel":"team"}}}});
    let request = |body| Request::new("POST", "/messages").with_body(body);
    let root =
        board_messages::post(&mut s, &request(json!({"channel":"team","text":"one"}))).unwrap();
    let reply =
        board_messages::post(&mut s, &request(json!({"re":root["id"],"text":"two"}))).unwrap();
    let before = s.events.clone();
    observe(&mut s, &Request::default(), 0).unwrap();
    assert_eq!(s.events[..before.len()], before);
    assert_eq!(s.events.len(), before.len() + 2);
    let added = &s.events[before.len()..];
    assert!(
        added
            .iter()
            .all(|e| e.kind == board_core::EventKind::ThreadSynced)
    );
    let pending = s.extra.sync["outbox"].as_array().unwrap();
    assert_eq!(pending.len(), 4);
    for (i, target) in ["chat:C1", "chat:C2"].iter().enumerate() {
        assert_eq!(pending[i * 2]["id"], root["id"]);
        assert_eq!(pending[i * 2 + 1]["id"], reply["id"]);
        assert_eq!(pending[i * 2]["target"], *target);
        assert_eq!(pending[i * 2 + 1]["target"], *target);
    }
    let first = lease(&mut s).unwrap();
    let second = lease(&mut s).unwrap();
    assert_eq!(first["place"], "chat:C1");
    assert_eq!(second["place"], "chat:C2");
    assert!(lease(&mut s).is_none());
}

#[test]
fn replay_recovers_a_remote_profile_even_when_the_version_row_is_absent() {
    let mut s = State::default();
    let source = remote(&mut s);
    let root = write(&mut s, "/sync/imports", source);
    let id = root["message"].as_str().unwrap();
    let event = s.events.iter_mut().find(|e| e.id == id).unwrap();
    assert_eq!(event.kind, board_core::EventKind::MessagePosted);
    event.message = None;
    event.by = None;
    let expected = s.extra.sync["copies"][id].clone();
    s.extra.sync = Value::Null;
    board_sync::replay(&mut s).unwrap();
    assert_eq!(s.extra.sync["copies"][id], expected);
    assert_eq!(s.extra.sync["byMessage"]["work:C:1"]["1"], id);
    assert_eq!(s.extra.sync["byThread"]["work:C:1"], s.messages[id].thread);
}
