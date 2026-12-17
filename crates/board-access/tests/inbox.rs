use board_access::handle;
use board_core::{Labels, Message, Request, State, Task, TaskState};
use serde_json::{Value, json};

const READER: &str = "local:user:agent+dev";
fn request(method: &str, path: &str) -> Request {
    Request::new(method, &format!("/me/inbox{path}")).as_user("local:user:agent", Some("dev"))
}
fn get(s: &mut State, path: &str) -> Value {
    handle(s, &request("GET", path)).unwrap()
}
fn post(s: &mut State, path: &str, b: Value) -> Value {
    handle(s, &request("POST", path).with_body(b)).unwrap()
}
fn write(s: &mut State, root: Option<&str>, text: &str, mine: bool) -> String {
    let id = (s.seq + 1).to_string();
    let by = if mine {
        request("GET", "").by
    } else {
        Request::default().by
    };
    s.messages.insert(
        id.clone(),
        Message {
            id: id.clone(),
            channel: "dev/rust".into(),
            by: by.clone(),
            text: text.into(),
            re: root.map(str::to_owned),
            labels: Labels::from([("tag".into(), "new".into())]),
            ..Message::default()
        },
    );
    s.emit("message.posted", json!({"id":id}), &by)
}
fn mention(s: &mut State) -> String {
    write(s, None, &format!("@[{READER}]"), false)
}

#[test]
fn mentions_follow_and_arrive_to_one_profile() {
    let mut s = State::default();
    write(&mut s, None, &format!("`@[{READER}]`"), false);
    let root = mention(&mut s);
    let reply = write(&mut s, Some(&root), "more", false);
    let page = get(&mut s, "");
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let item = &page["items"][0];
    assert_eq!(item["unread"], 2);
    assert_eq!(item["unreadFrom"], root);
    assert_eq!(item["last"]["id"], reply);
    assert_eq!(item["reasons"], json!(["mention", "thread"]));
    assert_eq!(get(&mut s, "/follows")["follows"][0]["by"], "mentioned");
    assert_eq!(
        handle(&mut s, &Request::new("GET", "/me/inbox")).unwrap()["unread"],
        0
    );
    assert_eq!(
        post(&mut s, "/read", json!({"id":root}))["item"]["unread"],
        0
    );
    let marked = post(&mut s, "/read", json!({"id":reply,"unread":true}));
    assert_eq!(marked["item"]["unreadFrom"], reply);
    write(&mut s, Some(&root), "Done", true);
    assert_eq!(get(&mut s, "?read=1")["items"][0]["unread"], 0);
    assert_eq!(get(&mut s, "/follows")["follows"][0]["by"], "posted");
    assert_eq!(s.seq, 4);
}
#[test]
fn channel_follow_and_leave_affect_future_posts() {
    let mut s = State::default();
    write(&mut s, None, "before", false);
    post(&mut s, "/follow", json!({"channel":"dev/"}));
    let first = write(&mut s, None, "one", false);
    let second = write(&mut s, None, "two", false);
    let page = get(&mut s, "?label=tag=old%7Cnew&limit=1");
    assert_eq!(page["items"][0]["thread"], second);
    assert_eq!(page["unread"], 2);
    let older = page["older"].as_str().unwrap();
    assert_eq!(
        get(&mut s, &format!("?before={older}"))["items"][0]["thread"],
        first
    );
    for result in [true, false] {
        assert_eq!(
            post(&mut s, "/unfollow", json!({"thread":first}))["unfollowed"],
            result
        );
    }
    post(&mut s, "/remove", json!({"id":first}));
    write(&mut s, Some(&first), "quiet", false);
    assert_eq!(get(&mut s, "")["unread"], 1);
    write(&mut s, Some(&first), &format!("@[{READER}]"), false);
    write(&mut s, Some(&first), "back", false);
    let top = get(&mut s, "")["items"][0].clone();
    assert_eq!(top["unread"], 2);
    assert_eq!(top["reasons"], json!(["mention", "thread", "channel"]));
}
#[test]
fn standalone_reply_items_and_unread_ranges() {
    let mut s = State::default();
    let root = write(&mut s, None, "one", false);
    let reply = write(&mut s, Some(&root), "two", false);
    assert_eq!(
        post(&mut s, "", json!({"id":root}))["item"]["unreadFrom"],
        reply
    );
    assert_eq!(
        post(&mut s, "", json!({"id":reply}))["item"]["message"],
        reply
    );
    write(&mut s, Some(&root), "three", false);
    assert_eq!(get(&mut s, "")["unread"], 2);
    assert_eq!(
        post(&mut s, "/read", json!({"id":reply}))["item"]["message"],
        reply
    );
    assert_eq!(
        post(&mut s, "/remove", json!({"id":reply}))["removed"],
        true
    );
    assert_eq!(
        post(&mut s, "/read", json!({"id":reply,"unread":true}))["item"]["unread"],
        2
    );
    assert_eq!(
        post(&mut s, "/remove", json!({"id":reply}))["removed"],
        true
    );
    assert_eq!(
        post(&mut s, "/remove", json!({"id":root}))["removed"],
        false
    );
    assert_eq!(get(&mut s, "/follows")["follows"], json!([]));
}
#[test]
fn snooze_and_coalesced_events_keep_latest_version() {
    let mut s = State::default();
    let root = mention(&mut s);
    let future = "2099-12-01T01:00:00.000Z";
    post(&mut s, "/snooze", json!({"id":root,"until":future}));
    assert_eq!(get(&mut s, "")["unread"], 0);
    assert_eq!(get(&mut s, "?snoozed=1")["items"][0]["snoozed"], future);
    write(&mut s, Some(&root), "wake", false);
    let marked = post(&mut s, "/read", json!({"id":root}));
    let all = get(&mut s, "/events?after=0");
    assert_eq!(all["events"].as_array().unwrap().len(), 1);
    assert_eq!(all["events"][0]["change"], "arrived");
    assert_eq!(all["events"][0]["item"], marked["item"]);
    assert_eq!(
        get(&mut s, "/events?after=3")["events"][0]["change"],
        "read"
    );
    post(&mut s, "/remove", json!({"id":root}));
    assert_eq!(
        get(&mut s, "/events?after=4")["events"][0]["type"],
        "inbox.removed"
    );
    assert_eq!(get(&mut s, "/events?after=5")["events"], json!([]));
    assert_eq!(
        handle(&mut s, &request("GET", "/events?after=x"))
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
}
#[test]
fn task_news_and_scoped_reads() {
    let mut s = State::default();
    let id = write(&mut s, None, "task", false);
    s.messages.get_mut(&id).unwrap().task = Some(Task {
        assignee: Some(READER.into()),
        state: TaskState::Waiting,
        ..Task::default()
    });
    s.emit(
        "task.created",
        json!({"id":id,"for":READER}),
        &Request::default().by,
    );
    let mut r = request("GET", "");
    r.headers = json!({"x-board-can":"elsewhere=read"});
    assert_eq!(handle(&mut s, &r).unwrap()["unread"], 0);
    let page = get(&mut s, "?unread=1");
    assert_eq!(page["unread"], 1);
    assert_eq!(page["items"][0]["unread"], 0);
    assert_eq!(page["items"][0]["unreadTask"], "assigned");
    post(&mut s, "/read", json!({"id":id}));
    s.emit("task.ready", json!({"id":id,"for":READER}), None);
    assert_eq!(get(&mut s, "")["items"][0]["unreadTask"], "ready");
    let mut r = Request::new("GET", "/me/inbox");
    r.headers = json!({"x-board-can":"*=read"});
    assert_eq!(handle(&mut s, &r).unwrap_err().status, 403);
}

#[test]
fn sparse_pages_have_an_older_cursor_even_when_empty() {
    let s = &mut State::default();
    post(s, "/follow", json!({"channel":"dev/"}));
    let first = mention(s);
    s.messages
        .get_mut(&first)
        .unwrap()
        .labels
        .insert("tag".into(), "rare".into());
    for _ in 0..500 {
        mention(s);
    }
    let first_page = get(s, "?label=tag=rare");
    assert_eq!(first_page["unread"], 501);
    assert_eq!(first_page["items"], json!([]));
    let next = first_page["older"].as_str().unwrap();
    let result = get(s, &format!("?label=tag=rare&before={next}"));
    assert_eq!(result["items"][0]["thread"], first);
    assert!(result["older"].is_null());

    s.messages.get_mut(&first).unwrap().channel = "visible".into();
    let mut r = request("GET", "/follows");
    r.headers = json!({"x-board-can":"visible=read"});
    let first_page = handle(s, &r).unwrap();
    assert_eq!(first_page["follows"], json!([]));
    r.query["before"] = first_page["older"].clone();
    assert!(r.query["before"].is_string());
    let second = handle(s, &r).unwrap();
    assert_eq!(second["follows"][0]["thread"], first);
    assert!(second["older"].is_null());
}

#[test]
fn follows_show_channels_then_threads_in_latest_follow_order() {
    let s = &mut State::default();
    let first = mention(s);
    let second = write(s, None, "another", true);
    let third = write(s, None, "last", false);
    post(s, "/follow", json!({"thread":third}));
    post(s, "/follow", json!({"channel":"zoo"}));
    post(s, "/follow", json!({"channel":"dev/"}));
    write(s, Some(&first), "reply", true);
    let first_page = get(s, "/follows?limit=1");
    let rows = first_page["follows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["channel"], "dev/");
    assert_eq!(rows[1]["channel"], "zoo");
    assert_eq!(rows[2]["thread"], first);
    assert_eq!(rows[2]["by"], "posted");
    let cursor = first_page["older"].as_str().unwrap();
    let next = get(s, &format!("/follows?before={cursor}"));
    assert!(next["older"].is_null());
    assert_eq!(next["follows"][0]["thread"], third);
    assert_eq!(next["follows"][0]["by"], "asked");
    assert_eq!(next["follows"][1]["thread"], second);
    assert_eq!(next["follows"].as_array().unwrap().len(), 2);
}

#[test]
fn a_page_of_changes_does_not_advance_past_a_later_arrival() {
    let s = &mut State::default();
    let root = mention(s);
    let other = mention(s);
    post(s, "/read", json!({"id":root}));
    post(s, "/read", json!({"id":other}));
    let base = get(s, "")["cursor"].as_str().unwrap().to_owned();
    post(s, "/read", json!({"id":root,"unread":true}));
    for _ in 0..100 {
        post(s, "/read", json!({"id":other,"unread":true}));
        post(s, "/read", json!({"id":other}));
    }
    write(s, Some(&root), "two", false);
    post(s, "/read", json!({"id":root}));
    let first = get(s, &format!("/events?after={base}"));
    let end = first["cursor"].as_str().unwrap();
    let rows = first["events"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["item"]["thread"], root);
    assert_eq!(rows[1]["item"]["thread"], other);
    for row in rows {
        assert!(row["cursor"].as_str().unwrap().parse::<u64>().unwrap() <= end.parse().unwrap());
    }
    let second = get(s, &format!("/events?after={end}"));
    assert_eq!(second["events"][0]["item"]["thread"], other);
    assert_eq!(second["events"][0]["change"], "read");
    assert_eq!(second["events"][1]["item"]["thread"], root);
    assert_eq!(second["events"][1]["change"], "arrived");
}

#[test]
fn expired_snoozes_go_to_the_top_but_manual_wakes_keep_order() {
    let s = &mut State::default();
    let root = mention(s);
    let newest = mention(s);
    let future = "2099-11-01T05:00:00+05:00";
    let set = post(s, "/snooze", json!({"id":root,"until":future}));
    assert_eq!(set["item"]["snoozed"], "2099-11-01T00:00:00.000Z");
    post(s, "/snooze", json!({"id":root,"until":null}));
    assert_eq!(get(s, "")["items"][0]["thread"], newest);
    post(s, "/snooze", json!({"id":root,"until":future}));
    let before = get(s, "")["cursor"].as_str().unwrap().to_owned();
    // Restore an expired snooze, as if the server had restarted after it ran out.
    s.extra.access["readers"][READER]["entries"][&root]["snoozed"] =
        json!("2000-01-01T00:00:00.000Z");
    let page = get(s, "");
    assert_eq!(page["unread"], 2);
    assert_eq!(page["items"][0]["thread"], root);
    assert_eq!(
        get(s, &format!("/events?after={before}"))["events"][0]["change"],
        "woke"
    );
    let end = page["cursor"].as_str().unwrap();
    assert_eq!(get(s, &format!("/events?after={end}"))["events"], json!([]));
}

#[test]
fn a_moved_thread_tracks_its_channel_but_follows_stay_at_the_old_path() {
    let s = &mut State::default();
    post(s, "/follow", json!({"channel":"dev/rust"}));
    let root = write(s, None, "before", false);
    s.messages.get_mut(&root).unwrap().channel = "ops".into();
    s.emit(
        "channel.renamed",
        json!({"from":"dev/rust","to":"ops"}),
        &Request::default().by,
    );
    let old_path = write(s, None, "again", false);
    let mut view = request("GET", "");
    view.headers = json!({"x-board-can":"dev/rust=read"});
    let scoped = handle(s, &view).unwrap();
    assert_eq!(scoped["unread"], 1);
    assert_eq!(scoped["items"][0]["thread"], old_path);
    let visible = get(s, "");
    assert_eq!(visible["unread"], 2);
    assert_eq!(visible["items"][1]["first"]["channel"], "ops");
    assert_eq!(get(s, "/follows")["follows"][0]["channel"], "dev/rust");
    post(s, "/remove", json!({"id":root}));
    let after = visible["cursor"].as_str().unwrap();
    let path = format!("/events?after={after}");
    let mut poll = request("GET", &path);
    poll.headers = view.headers;
    assert_eq!(handle(s, &poll).unwrap()["events"], json!([]));
    assert_eq!(get(s, &path)["events"][0]["type"], "inbox.removed");
}

#[test]
fn inbox_routes_enforce_the_wire_fields() {
    let s = &mut State::default();
    let id = mention(s);
    for path in [
        "?unknown=yes",
        "?label=UPPER",
        "?read=1&unread=1",
        "?limit=501",
        "/follows?unread=1",
        "/events?wait=301",
        "/events?read=true",
    ] {
        assert_eq!(
            handle(s, &request("GET", path)).unwrap_err().code,
            "invalid_request",
            "{path}"
        );
    }
    for (path, body) in [
        ("", json!({"id":id,"unknown":false})),
        ("/read", json!({"id":id,"unread":"no"})),
        ("/snooze", json!({"id":id,"until":"2001-06-01T00:00:00Z"})),
        ("/follow", json!({"thread":id,"channel":"dev"})),
        ("/remove", json!({"id":id,"unread":true})),
    ] {
        assert_eq!(
            handle(s, &request("POST", path).with_body(body))
                .unwrap_err()
                .code,
            "invalid_request",
            "{path}"
        );
    }
    assert_eq!(get(s, "")["unread"], 1);
}
