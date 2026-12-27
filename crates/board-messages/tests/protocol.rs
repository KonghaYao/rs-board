use board_core::{Attachment, Request, State, millis};
use board_messages::{handle, import, tick};
use serde_json::{Value, json};

fn send(s: &mut State, path: &str, b: Value) -> Value {
    handle(s, &Request::new("POST", path).with_body(b)).unwrap()
}
fn fails(s: &mut State, path: &str, b: Value, code: &str) {
    let e = handle(s, &Request::new("POST", path).with_body(b)).unwrap_err();
    assert_eq!(e.code, code);
}
fn get(s: &mut State, path: &str) -> Value {
    handle(s, &Request::new("GET", path)).unwrap()
}
fn post(s: &mut State, b: Value) -> String {
    send(s, "/messages", b)["message"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn fixture() -> State {
    let mut s = State::default();
    s.seen(&Request::new("POST", "/messages"));
    s
}
fn ids(items: &Value, key: &str) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            if key.is_empty() {
                &item["id"]
            } else {
                &item[key]["id"]
            }
        })
        .map(|id| id.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn exactly_once_nested_replies_and_after_guards() {
    let s = &mut fixture();
    let body = json!({"id":"root-client","channel":"projects/rust","text":"one"});
    let root = post(s, body.clone());
    assert_eq!(post(s, body), root);
    assert_eq!(get(s, "/posts/root-client")["message"]["id"], root);
    fails(
        s,
        "/messages",
        json!({"channel":"other","text":"one","id":"root-client"}),
        "duplicate_id",
    );
    let reply = json!({"id":"reply-client","re":root,"text":"two","after":root});
    let first = post(s, reply.clone());
    let second = post(s, json!({"re":first,"text":"three","after":first}));
    assert_eq!(post(s, reply), first);
    fails(
        s,
        "/messages",
        json!({"re":root,"text":"late","after":first}),
        "newer_message",
    );
    send(s, &format!("/messages/{second}/delete"), json!({}));
    fails(
        s,
        "/messages",
        json!({"re":root,"text":"late","after":first}),
        "newer_message",
    );
    let third = post(s, json!({"re":root,"text":"four","after":second}));
    let thread = get(s, &format!("/messages/{second}"));
    assert_eq!(thread["message"]["id"], root);
    assert_eq!(thread["replies"][1]["re"], root);
    assert_eq!(thread["replies"][1]["replyTo"], first);
    assert_eq!(thread["replies"][1]["deleted"], true);
    assert_eq!(thread["replies"].as_array().unwrap().len(), 3);
    assert_eq!(
        get(s, &format!("/messages/{root}?limit=1"))["replies"][0]["id"],
        third
    );
    assert_eq!(
        get(s, &format!("/messages/{root}?after={first}&limit=1"))["replies"][0]["id"],
        second
    );
    let key = thread["message"]["thread"].as_str().unwrap();
    assert_eq!(get(s, &format!("/messages/{key}")), thread);
    assert_eq!(get(s, "/threads")["threads"][0]["replies"], 2);
}

#[test]
fn revision_label_and_event_history() {
    let s = &mut fixture();
    let id = post(
        s,
        json!({"channel":"reports","text":"opening","labels":{"status":"open"}}),
    );
    let read = format!("/messages/{id}");
    let first = get(s, &read)["message"].clone();
    send(s, &format!("{read}/reactions"), json!({"emoji":"+1"}));
    send(s, &format!("{read}/reactions"), json!({"emoji":"👍"}));
    let m = get(s, &read)["message"].clone();
    assert_eq!(m["reactions"]["thumbs_up"], json!(["local:user:agent"]));
    assert!(m["version"].as_u64() > first["version"].as_u64());
    assert_eq!(m["revision"], first["revision"]);
    let label = json!({"set":{"status":"done","stage":"x"},"if":{"status":"open","stage":null}});
    send(s, &format!("{read}/labels"), label.clone());
    fails(s, &format!("{read}/labels"), label, "label_conflict");
    let changed = get(s, &format!("/events?after={id}&label=status=open"));
    assert_eq!(
        changed["events"].as_array().unwrap().last().unwrap()["type"],
        "labels.changed"
    );
    fails(
        s,
        &format!("{read}/labels"),
        json!({"unset":["board.task"]}),
        "reserved_label",
    );
    send(
        s,
        &format!("{read}/edit"),
        json!({"text":"edited","revision":first["revision"]}),
    );
    fails(
        s,
        &format!("{read}/delete"),
        json!({"revision":first["revision"]}),
        "revision_conflict",
    );
    let rev = get(s, &read)["message"]["revision"].clone();
    send(s, &format!("{read}/delete"), json!({"revision":rev}));
    fails(
        s,
        &format!("{read}/edit"),
        json!({"text":"cannot","revision":rev}),
        "revision_conflict",
    );
    fails(
        s,
        &format!("{read}/reactions"),
        json!({"emoji":"eyes"}),
        "message_deleted",
    );
    let tomb = get(s, &read)["message"].clone();
    assert_eq!(tomb["labels"], json!({}));
    assert_eq!(tomb["text"], "");
    assert_eq!(get(s, "/threads?label=status")["threads"], json!([]));
    let recent = get(s, "/events?last=2");
    assert_eq!(recent["events"][0]["message"]["text"], "");
    assert_eq!(recent["events"][0]["payload"]["text"], "");
}

#[test]
fn channel_and_thread_pagination_interleaved() {
    let s = &mut fixture();
    let ch = json!({"path":"work/a"});
    assert_eq!(send(s, "/channels", ch.clone())["created"], true);
    assert_eq!(send(s, "/channels", ch)["created"], false);
    let a = post(
        s,
        json!({"channel":"work/a","text":"needle","labels":{"type":"bug"}}),
    );
    let b = post(s, json!({"channel":"work/a","text":"Needle"}));
    let c = post(s, json!({"channel":"work/a","text":"ordinary"}));
    let d = post(s, json!({"re":a,"text":"another","labels":{"tag":"rust"}}));
    let e = post(s, json!({"re":a,"text":"different"}));
    let p = get(s, "/threads?channel=work/&text=NEEDle&limit=1");
    assert_eq!(p["threads"][0]["message"]["id"], a);
    let older = get(
        s,
        &format!(
            "/threads?channel=work/&text=needle&before={}",
            p["older"].as_str().unwrap()
        ),
    );
    assert_eq!(older["threads"][0]["message"]["id"], b);
    assert!(older["older"].is_null());
    let f = get(s, &format!("/threads?channel=work/&after={a}&text=needle"));
    assert_eq!(ids(&f["threads"], "message"), [b.clone(), a.clone()]);
    let m = get(s, &format!("/messages?channel=work/a&after={a}&limit=2"));
    assert_eq!(ids(&m["messages"], ""), [b, c.clone()]);
    assert_eq!(m["cursor"], c);
    assert_eq!(
        ids(&get(s, "/messages?channel=work/a&limit=2")["messages"], ""),
        [d, e]
    );
    assert_eq!(
        ids(
            &get(s, "/threads?label=type=bug&label=tag=c%7Crust&text=another")["threads"],
            "message"
        ),
        std::slice::from_ref(&a)
    );
    let moved = send(s, "/channels/rename", json!({"from":"work/a","to":"new/a"}));
    assert_eq!(moved["channel"]["messages"], 5);
    assert_eq!(get(s, "/threads?channel=work/a")["threads"], json!([]));
    assert_eq!(
        get(s, &format!("/messages/{a}"))["message"]["channel"],
        "new/a"
    );
    assert_eq!(
        get(s, "/channels?prefix=new/")["channels"][0]["path"],
        "new/a"
    );
    assert_eq!(
        get(s, "/events?last=100&channel=work/a")["events"],
        json!([])
    );
}

#[test]
fn profile_authority_and_mentions() {
    let s = &mut fixture();
    let who = |p: &str| Request::new("POST", "/messages").as_user("local:user:ada", Some(p));
    s.seen(&Request::default().as_user("local:user:ada", None));
    let agent = who("bot/job");
    s.seen(&agent);
    let message = handle(
        s,
        &agent.with_body(json!({"channel":"dev","text":"@agent this is important"})),
    )
    .unwrap();
    assert_eq!(message["mentions"][0]["actor"]["id"], "local:user:agent");
    let m = &message["message"];
    assert_eq!(m["text"], "@[local:user:agent] this is important");
    assert_eq!(
        get(s, "/threads?by=ada/bot/&mentions=me")["threads"][0]["message"]["id"],
        m["id"]
    );
    assert_eq!(
        get(s, "/actors?bare=BOT")["actors"][0]["id"],
        "local:user:ada+bot"
    );
    assert_eq!(
        get(s, "/actors?prefix=ada/bot/")["actors"][0]["id"],
        "local:user:ada+bot/job"
    );
    let mut edit = who("other").with_body(json!({"text":"not mine"}));
    edit.path = format!("/messages/{}/edit", m["id"].as_str().unwrap());
    assert_eq!(handle(s, &edit).unwrap_err().status, 403);
    let as_parent = edit.as_user("local:user:ada", Some("bot"));
    assert!(handle(s, &as_parent).is_ok());
    let id = post(
        s,
        json!({"channel":"dev","text":"@[local:user:ada+unregistered]"}),
    );
    assert_eq!(
        get(s, "/threads?mentions=ada/")["threads"][0]["message"]["id"],
        id
    );
    assert_eq!(get(s, "/threads?mentions=ada")["threads"], json!([]));
    let e = handle(s, &Request::new("GET", "/actors?after=no-such-actor")).unwrap_err();
    assert_eq!(e.code, "invalid_cursor");
}

#[test]
fn markdown_code_does_not_settle_or_index_mentions() {
    let s = &mut fixture();
    let code = concat!(
        "    @[local:user:agent] @agent\r\n\r\n",
        "> ~~~~md\r\n> ~~~\r\n> @agent\r\n> ~~~~\t\r\n\r\n",
        "- ```\r\n  @agent\r\n  ```\r\n\r\n",
        "😀 ``@agent\r\n  @agent``\r\n\r\n",
    );
    let code_only = format!("{code}```\r\n@agent");
    let example = send(s, "/messages", json!({"channel":"dev","text":code_only}));
    assert_eq!(example["message"]["text"], code_only);
    assert!(example.get("mentions").is_none());
    let prose = "😀 [@agent](https://example.org/)";
    let post = send(
        s,
        "/messages",
        json!({"channel":"dev","text":format!("{code}{prose}")}),
    );
    assert_eq!(post["mentions"].as_array().unwrap().len(), 1);
    assert_eq!(post["mentions"][0]["actor"]["id"], "local:user:agent");
    assert_eq!(
        post["message"]["text"],
        format!("{code}😀 [@[local:user:agent]](https://example.org/)")
    );
    let threads = get(s, "/threads?mentions=me");
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
    assert_eq!(
        threads["threads"][0]["message"]["id"],
        post["message"]["id"]
    );
}

#[test]
fn schema_records_respect_the_message_utf16_limit() {
    let s = &mut fixture();
    let record = "```json#vercel-deployment@1\n{\"url\":\"https://example.org/\"}\n```";
    let prefix = "😀".repeat((10_000 - record.len() - 1) / 2);
    let pad = "x".repeat(10_000 - prefix.encode_utf16().count() - record.len() - 1);
    let text = format!("{prefix}{pad}\n{record}");
    assert_eq!(text.encode_utf16().count(), 10_000);
    let response = send(s, "/messages", json!({"channel":"dev","text":text}));
    assert_eq!(
        response["message"]["blocks"],
        json!([{
            "schema":"vercel-deployment", "version":1, "data":{"url":"https://example.org/"}
        }])
    );
    fails(
        s,
        "/messages",
        json!({"channel":"dev","text":format!("{text}x")}),
        "text_too_long",
    );
}

#[test]
fn typing_is_a_renewable_lease_until_post_or_expiry() {
    let s = &mut fixture();
    let id = post(s, json!({"channel":"dev","text":"writing"}));
    let seq = s.seq;
    let path = format!("/messages/{id}/typing");
    send(s, &path, json!({"status":"checking","lease":1}));
    let cursor = get(s, "/typing")["cursor"].clone();
    send(s, &path, json!({"lease":1}));
    let list = get(s, "/typing?channel=dev/");
    assert_eq!(list["typing"].as_array().unwrap().len(), 1);
    assert!(list["typing"][0].get("status").is_none());
    assert_eq!(list["typing"][0]["actor"]["id"], "local:user:agent");
    assert!(s.actors["local:user:agent"].id.is_none());
    assert_ne!(list["cursor"], cursor);
    assert_eq!(s.seq, seq);
    let mut limited = Request::new("POST", &path);
    limited.headers["x-board-can"] = json!("dev=read");
    assert_eq!(handle(s, &limited).unwrap_err().status, 403);
    post(s, json!({"re":id,"text":"written"}));
    assert_eq!(get(s, "/typing")["typing"], json!([]));
    send(s, &path, json!({"lease":1}));
    s.extra.messages["typing"][0]["until"] = json!(millis() - 1);
    tick(s);
    assert_eq!(get(s, "/typing")["typing"], json!([]));
}

#[test]
fn schedule_post_and_cancel_no_double_send() {
    let s = &mut fixture();
    let id = post(s, json!({"channel":"dev","text":"start"}));
    let target = format!("/messages/{id}");
    fails(
        s,
        "/schedules",
        json!({"re":id,"text":"invalid","every":"59s"}),
        "invalid_request",
    );
    send(
        s,
        "/schedules",
        json!({"re":id,"text":"once","in":"0s","noSync":true}),
    );
    send(
        s,
        "/schedules",
        json!({"re":id,"text":"repeat","in":"0s","every":"1m","times":3}),
    );
    assert_eq!(get(s, &target)["schedules"].as_array().unwrap().len(), 2);
    tick(s);
    tick(s);
    let page = get(s, &target);
    assert_eq!(page["replies"].as_array().unwrap().len(), 2);
    assert_eq!(page["replies"][0]["schedule"], json!({"id":"s1","n":0}));
    assert_eq!(page["replies"][0]["noSync"], true);
    assert_eq!(page["schedules"][0]["sent"], 1);
    assert_eq!(
        send(s, "/schedules/s1/cancel", json!({}))["canceled"],
        false
    );
    assert_eq!(send(s, "/schedules/s2/cancel", json!({}))["canceled"], true);
    assert_eq!(
        send(s, "/schedules/s2/cancel", json!({}))["canceled"],
        false
    );
    assert_eq!(get(s, "/schedules")["schedules"], json!([]));
    assert_eq!(
        get(s, "/schedules?all=true")["schedules"][1]["state"],
        "canceled"
    );
    send(
        s,
        "/schedules",
        json!({"re":id,"text":"tomorrow","in":"1d"}),
    );
    send(s, &format!("{target}/delete"), json!({}));
    assert_eq!(
        get(s, "/schedules?all=1")["schedules"][2]["canceled"]["reason"],
        "thread_deleted"
    );
}

#[test]
fn invalid_inputs_are_not_written_and_imported_code_is_inert() {
    let s = &mut fixture();
    let seq = s.seq;
    for body in [
        json!({"channel":"Not A Channel","text":"ok"}),
        json!({"channel":"dev","text":" "}),
        json!({"channel":"dev","re":"no","text":"a"}),
        json!({"channel":"dev","text":"a","labels":{"bug":"bad\nvalue"}}),
        json!({"channel":"dev","text":"b","id":"sync:mine"}),
    ] {
        fails(s, "/messages", body, "invalid_request");
    }
    fails(
        s,
        "/messages",
        json!({"channel":"dev","text":"🧪".repeat(5001)}),
        "text_too_long",
    );
    let text = "```json#not-registered@1\n{}\n```";
    fails(
        s,
        "/messages",
        json!({"channel":"dev","text":text}),
        "schema_not_found",
    );
    assert_eq!(s.seq, seq);
    let r = Request::new("POST", "/messages")
        .with_body(json!({"channel":"dev","text":text,"id":"sync:mine"}));
    let imported = import(s, &r, &json!({"thread":"chat:1"}), "chat").unwrap();
    assert_eq!(imported["blocks"], json!([]));
    assert_eq!(
        get(s, "/threads?from=chat")["threads"][0]["message"]["id"],
        imported["id"]
    );
    assert_eq!(get(s, "/threads?from=board")["threads"], json!([]));
}

#[test]
fn scoped_links_and_files_respect_the_readers_current_channels() {
    use board_messages::{attachment_readable, project};
    let s = &mut fixture();
    let id = "f-test";
    s.attachments.insert(
        id.into(),
        Attachment {
            id: id.into(),
            name: "a.txt".into(),
            media_type: "text/plain".into(),
            size: 4,
            ..Default::default()
        },
    );
    s.extra.uploaded_by[id] = json!("local:user:uploader");
    let hidden = post(
        s,
        json!({"channel":"internal","text":"private","attachments":[id,id]}),
    );
    assert_eq!(s.messages[&hidden].attachments.len(), 1);
    let link = json!({"url":"https://example.org/item","message":hidden,"snapshot":{"text":"private"},"unavailable":null});
    let mut page = json!({"threads":[{"message":{"links":[link],"blocks":[{"data":{"links":[link]}}]}}],"events":[{"payload":{"links":[link]},"message":{"links":[link]}}]});
    let mut reader = Request::new("POST", "/messages")
        .with_body(json!({"channel":"public","text":"announcement","attachments":[id]}));
    reader.headers["x-board-can"] = json!("public=read,post");
    assert!(!attachment_readable(s, &reader, id));
    assert_eq!(handle(s, &reader).unwrap_err().code, "attachment_not_found");
    project(s, &reader, &mut page);
    let unavailable = json!({"url":"https://example.org/item","message":null,"snapshot":null,"unavailable":"not_readable"});
    assert_eq!(page["threads"][0]["message"]["links"][0], unavailable);
    assert_eq!(page["events"][0]["message"]["links"][0], unavailable);
    assert_eq!(page["events"][0]["payload"]["links"][0], unavailable);
    assert_eq!(
        page["threads"][0]["message"]["blocks"][0]["data"]["links"][0],
        link
    );
    let shared = post(
        s,
        json!({"channel":"public","text":"shared","attachments":[id]}),
    );
    assert!(attachment_readable(s, &reader, id));
    send(s, &format!("/messages/{shared}/delete"), json!({}));
    assert!(!attachment_readable(s, &reader, id));
}
#[test]
fn retry_reports_the_mentions_the_original_post_actually_kept() {
    let s = &mut fixture();
    let body = json!({"channel":"dev","text":"over to @ada","id":"once"});
    let first = send(s, "/messages", body.clone());
    assert_eq!(
        first["mentions"][0],
        json!({"written":"@ada","actor":null,"candidates":[]})
    );
    let other = Request::new("POST", "/messages").as_user("local:user:ada", None);
    s.seen(&other);
    let retry = send(s, "/messages", body.clone());
    assert_eq!(retry["message"], first["message"]);
    assert!(retry["mentions"][0]["actor"].is_null());
    assert_eq!(
        retry["mentions"][0]["candidates"][0]["id"],
        "local:user:ada"
    );
    assert_eq!(
        handle(s, &other.with_body(body)).unwrap_err().code,
        "duplicate_id"
    );
    let id = first["message"]["id"].as_str().unwrap();
    let reply = post(s, json!({"re":"once","text":"ok","id":"ack"}));
    assert_eq!(post(s, json!({"re":id,"text":"ok","id":"ack"})), reply);
}

#[test]
fn last_reads_skip_removed_reactions_and_replaced_or_deleted_content() {
    let s = &mut fixture();
    let id = post(s, json!({"channel":"dev","text":"original-content"}));
    let gone = post(s, json!({"channel":"dev","text":"deleted-content"}));
    send(
        s,
        &format!("/messages/{id}/labels"),
        json!({"set":{"kind":"old-kind","stage":"old-stage"}}),
    );
    send(
        s,
        &format!("/messages/{id}/labels"),
        json!({"set":{"kind":"current"},"unset":["stage"]}),
    );
    send(
        s,
        &format!("/messages/{id}/reactions"),
        json!({"emoji":"eyes"}),
    );
    send(
        s,
        &format!("/messages/{id}/reactions"),
        json!({"emoji":"eyes","remove":true}),
    );
    send(
        s,
        &format!("/messages/{id}/reactions"),
        json!({"emoji":"tada"}),
    );
    send(
        s,
        &format!("/messages/{id}/edit"),
        json!({"text":"current text"}),
    );
    send(s, &format!("/messages/{gone}/delete"), json!({}));
    let recent = get(s, "/events?all=1&last=50");
    let events = recent["events"].as_array().unwrap();
    let raw = recent.to_string();
    for stale in [
        "original-content",
        "deleted-content",
        "old-kind",
        "old-stage",
        "eyes",
    ] {
        assert!(!raw.contains(stale), "stale value {stale}");
    }
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "reaction.added")
            .count(),
        1
    );
    let post = events
        .iter()
        .find(|e| e["type"] == "message.posted" && e["message"]["id"] == id)
        .unwrap();
    assert_eq!(post["payload"]["text"], "current text");
    assert_eq!(post["message"]["text"], "current text");
    // The edit leaves the filter, so its event remains. Neither previous
    // post still says what matched and the deleted message never returns.
    let filtered = get(s, "/events?last=50&text=content");
    assert_eq!(filtered["events"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["events"][0]["type"], "message.edited");
    assert_eq!(filtered["events"][0]["message"]["text"], "current text");
    assert_eq!(
        get(s, "/events?last=50&text=deleted-content")["events"],
        json!([])
    );
}

#[test]
fn last_finds_matches_across_log_pages_and_resumes_at_the_head() {
    let s = &mut fixture();
    let first = post(s, json!({"channel":"dev/web","text":"one"}));
    for n in 0..230 {
        post(s, json!({"channel":"ops","text":n.to_string()}));
    }
    let page = get(s, "/events?last=1&channel=dev/");
    assert_eq!(page["events"][0]["message"]["id"], first);
    let next = post(s, json!({"channel":"dev","text":"two"}));
    let after = get(
        s,
        &format!("/events?after={}", page["cursor"].as_str().unwrap()),
    );
    assert_eq!(after["events"][0]["message"]["id"], next);
    for path in [
        "/events?last=101",
        "/events?last=4&after=0",
        "/events?last=3&wait=0",
    ] {
        assert_eq!(
            handle(s, &Request::new("GET", path)).unwrap_err().status,
            400
        );
    }
}

#[test]
fn actors_resume_from_the_last_visible_actor_before_the_requested_prefix() {
    let s = &mut fixture();
    for profile in ["review", "review/sub", "writer"] {
        s.seen(&Request::default().as_user("local:user:agent", Some(profile)));
    }
    let page = get(s, "/actors?limit=1");
    let cursor = page["next"].as_str().unwrap();
    assert!(
        cursor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    let page = get(s, &format!("/actors?prefix=agent/&after={cursor}"));
    assert_eq!(page["actors"].as_array().unwrap().len(), 2);
    assert_eq!(page["actors"][0]["handle"], "agent/review");
    assert!(page["next"].is_null());
    assert_eq!(
        handle(s, &Request::new("GET", "/actors?after=local:user:agent"))
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
}

#[test]
fn typed_message_mutations_keep_map_order_and_extension_fields() {
    use board_core::EventKind;
    use board_messages::{lookup, post_with_mentions};
    let s = &mut fixture();
    let request = Request::new("POST", "/messages").with_body(json!({
        "channel":"maps","text":"one","labels":{"z":"last","a":"first","k":"kept","b":"beta"}
    }));
    let (message, mentions) = post_with_mentions(s, &request).unwrap();
    assert!(mentions.is_empty());
    assert!(message.is_root());
    assert_eq!(message.root_id(), message.id);
    assert_eq!(lookup(s, &message.thread), Some(&message));
    let id = &message.id;
    let labels = format!("/messages/{id}/labels");
    let reactions = format!("/messages/{id}/reactions");
    s.messages
        .get_mut(id)
        .unwrap()
        .rest
        .insert("providerField".into(), json!({"name":"extra"}));
    send(
        s,
        &labels,
        json!({"if":{"k":"kept","pending":null},"set":{"z":"updated","pending":"ok"},"unset":["a"]}),
    );
    fails(
        s,
        &labels,
        json!({"if":{"pending":null},"set":{"z":"bad"}}),
        "label_conflict",
    );
    for name in ["heart", "eyes", "star", "rocket", "heart"] {
        send(s, &reactions, json!({"emoji":name}));
    }
    send(s, &reactions, json!({"emoji":"eyes","remove":true}));
    let current = &s.messages[id];
    assert_eq!(
        current
            .labels
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["z", "k", "b", "pending"]
    );
    assert_eq!(
        current
            .reactions
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["heart", "star", "rocket"]
    );
    assert_eq!(current.reactions.get("heart").unwrap().len(), 1);
    assert_eq!(current.labels.get("z").unwrap(), "updated");
    assert_eq!(s.events.last().unwrap().kind, EventKind::ReactionRemoved);
    let event = s.events.last().unwrap();
    assert_eq!(event.message.as_ref(), Some(current));
    assert_eq!(event.by.as_ref(), Some(&request.by));
    assert_eq!(
        event.actor.as_ref().unwrap().id.as_deref(),
        Some(request.actor())
    );
    assert!(current.author.as_ref().unwrap().id.is_none());
    let snapshot = json!(s);
    assert_eq!(snapshot["messages"][id]["providerField"]["name"], "extra");
    let restored: State = serde_json::from_value(snapshot).unwrap();
    assert_eq!(restored.messages[id], *current);
    assert_eq!(restored.events, s.events);
}

#[test]
fn editing_a_claimed_task_holds_it_before_deletion_cancels_it() {
    use board_core::{Claim, EventKind, Lease, Task, TaskState};
    let s = &mut fixture();
    let id = post(s, json!({"channel":"ops","text":"first"}));
    let owner = "local:user:dispatcher";
    let other = Request::default().as_user(owner, None);
    let m = s.messages.get_mut(&id).unwrap();
    m.task = Some(Task {
        state: TaskState::Claimed,
        owner: owner.into(),
        by: owner.into(),
        assignee: Some("local:user:worker".into()),
        assigned_by: Some(other.by.clone()),
        needs: vec!["1".into()],
        needs_by: Some(other.by.clone()),
        epoch: 3,
        claim: Some(Claim {
            actor: "local:user:worker".into(),
            until: "2030-01-01T00:00:00Z".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    m.labels.insert("board.task".into(), "claimed".into());
    s.extra.tasks.set_lease(
        &id,
        Lease {
            epoch: 3,
            digest: "private".into(),
            until: millis() + 60_000,
            ..Default::default()
        },
    );
    s.emit(EventKind::TaskClaimed, json!({"id":id}), &other.by);
    let before = s.seq;
    send(s, &format!("/messages/{id}/edit"), json!({"text":"second"}));
    assert_eq!(s.events[before as usize].kind, EventKind::MessageEdited);
    assert_eq!(s.events.last().unwrap().kind, EventKind::TaskBlocked);
    let edited = &s.messages[&id];
    assert_eq!(edited.revision, before + 1);
    assert_eq!(edited.version, before + 2);
    assert_eq!(edited.labels.get("board.task").unwrap(), "blocked");
    let task = edited.task.as_ref().unwrap();
    assert_eq!(task.state, TaskState::Blocked);
    assert!(task.claim.is_none());
    assert_eq!(
        task.blocked.as_ref().unwrap().kind.as_deref(),
        Some("edited")
    );
    assert_eq!(task.assigned_by.as_ref(), Some(&other.by));
    assert_eq!(task.needs_by.as_ref(), Some(&other.by));
    assert_eq!(task.epoch, 3);
    assert!(!s.extra.tasks.leases.contains_key(&id));
    assert_eq!(json!(s.extra.tasks)["leases"], json!({}));
    send(s, &format!("/messages/{id}/delete"), json!({}));
    assert_eq!(s.events[before as usize + 2].kind, EventKind::TaskCanceled);
    assert_eq!(s.events.last().unwrap().kind, EventKind::MessageDeleted);
    let deleted = &s.messages[&id];
    assert!(deleted.deleted && deleted.labels.is_empty());
    let task = deleted.task.as_ref().unwrap();
    assert_eq!(task.state, TaskState::Canceled);
    assert!(task.blocked.is_none());
    assert_eq!(task.reason.as_deref(), Some("deleted"));
    let page = get(s, "/events?last=5&all=1");
    assert!(!page.to_string().contains("its text was edited by someone"));
}

#[test]
fn blind_retry_uses_the_saved_snapshot_after_reopening() {
    use board_messages::post_with_mentions;
    let s = &mut fixture();
    let mut request = Request::new("POST", "/messages").with_body(json!({
        "channel":"incoming","id":"ticket","text":"original"
    }));
    request.headers["x-board-can"] = json!("incoming=post");
    let (first, _) = post_with_mentions(s, &request).unwrap();
    assert_eq!(first.blind, Some(true));
    send(
        s,
        &format!("/messages/{}/labels", first.id),
        json!({"set":{"internal":"triaged"}}),
    );
    send(
        s,
        &format!("/messages/{}/reactions", first.id),
        json!({"emoji":"eyes"}),
    );
    assert!(!s.messages[&first.id].labels.is_empty());
    let mut fresh: State = serde_json::from_value(json!(s)).unwrap();
    let prior = fresh.seq;
    let (replay, _) = post_with_mentions(&mut fresh, &request).unwrap();
    assert_eq!(replay, first);
    assert_eq!(fresh.seq, prior);
    let mut read = Request::new("GET", "/posts/ticket");
    read.headers = request.headers;
    assert_eq!(handle(&mut fresh, &read).unwrap()["message"], json!(first));
}

#[test]
fn own_edit_does_not_lose_a_claim_and_completed_work_stays_complete() {
    use board_core::{Claim, EventKind, Lease, Task, TaskState};
    let s = &mut fixture();
    let id = post(s, json!({"channel":"ops","text":"working"}));
    let by = Request::default().by;
    let task = Task {
        state: TaskState::Claimed,
        owner: by.principal.clone(),
        by: by.actor.clone(),
        epoch: 2,
        claim: Some(Claim {
            actor: by.actor,
            until: "2030-01-01T00:00:00Z".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    s.messages.get_mut(&id).unwrap().task = Some(task.clone());
    s.extra.tasks.set_lease(
        &id,
        Lease {
            epoch: 2,
            digest: "proof".into(),
            until: millis() + 60_000,
            ..Default::default()
        },
    );
    let old = s.seq;
    send(
        s,
        &format!("/messages/{id}/edit"),
        json!({"text":"clarified"}),
    );
    assert_eq!(s.seq, old + 1);
    assert_eq!(s.messages[&id].task.as_ref(), Some(&task));
    assert!(s.extra.tasks.leases.contains_key(&id));
    let task = s.messages.get_mut(&id).unwrap().task.as_mut().unwrap();
    task.state = TaskState::Completed;
    task.claim = None;
    task.result = Some("shipped".into());
    s.extra.tasks.remove_lease(&id);
    send(s, &format!("/messages/{id}/delete"), json!({}));
    assert_eq!(s.seq, old + 2);
    assert_eq!(s.events.last().unwrap().kind, EventKind::MessageDeleted);
    assert_eq!(
        s.messages[&id].task.as_ref().unwrap().state,
        TaskState::Completed
    );
    assert_eq!(
        s.messages[&id].task.as_ref().unwrap().result.as_deref(),
        Some("shipped")
    );
}
