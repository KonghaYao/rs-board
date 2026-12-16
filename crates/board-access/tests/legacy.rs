use board_access::{allowed, blocks, handle, replay};
use board_core::{Request, State};
use serde_json::{Value, json};

fn event(s: &mut State, session: &str, idx: u64, kind: &str, payload: Value) {
    replay(
        s,
        session,
        kind,
        idx,
        &payload,
        1_700_000_000_000 + idx as i64,
    )
}
fn get(s: &mut State, path: &str) -> Value {
    handle(s, &Request::new("GET", path)).unwrap()
}

#[test]
fn old_permission_log_keeps_deletions_and_next_grant_id() {
    let mut s = State::default();
    let access = "board-access\x1faccess";
    event(
        &mut s,
        access,
        1,
        "grant.created",
        json!({"principals":[{"kind":"user","userId":"agent"}],"can":{"ops/":["post"]},"by":"local:user:lead"}),
    );
    event(
        &mut s,
        access,
        2,
        "grant.created",
        json!({"principals":[{"kind":"everyone"}],"can":{"ops/":[]},"by":"local:user:lead"}),
    );
    event(
        &mut s,
        access,
        3,
        "grant.deleted",
        json!({"id":5,"by":"local:user:lead"}),
    );
    event(
        &mut s,
        access,
        4,
        "grant.updated",
        json!({"id":4,"principals":[{"kind":"user","userId":"agent"}],"can":{"ops/":["read"]},"by":"local:user:lead"}),
    );
    event(&mut s, access, 5, "channel.renamed", json!({"index":12}));
    let rows = get(&mut s, "/grants");
    assert_eq!(rows["grants"].as_array().unwrap().len(), 4);
    let row = &rows["grants"][3];
    assert_eq!(row["id"], "g4");
    assert_eq!(row["at"], "2023-11-14T22:13:20.004Z");
    assert_eq!(
        row["principals"][0],
        json!({"kind":"user","userId":"agent","email":null})
    );
    let r = Request::default();
    assert!(!allowed(&s, &r, "ops/a", "post"));
    assert!(allowed(&s, &r, "ops/a", "read"));
    let created = handle(
        &mut s,
        &Request::new("POST", "/grants")
            .with_body(json!({"principals":[{"kind":"everyone"}],"can":{"next":[]}})),
    )
    .unwrap();
    assert_eq!(created["grant"]["id"], "g6");
    assert_eq!(s.seq, 0);
}

#[test]
fn old_registry_retains_the_first_definition() {
    let mut s = State::default();
    let session = "board-schemas\x1fschemas";
    let mut p = json!({"name":"custom","version":2,"schema":{"type":"object","required":["value"]},"description":"value from old store","by":"local:user:ada"});
    event(&mut s, session, 1, "schema.created", p.clone());
    p["schema"] = json!({"type":"object"});
    event(&mut s, session, 2, "schema.created", p);
    let found = get(&mut s, "/schemas/custom@2");
    assert_eq!(found["schema"]["schema"]["required"], json!(["value"]));
    assert_eq!(found["schema"]["by"], "local:user:ada");
    assert!(!found["schema"]["builtIn"].as_bool().unwrap());
    assert_eq!(
        blocks(&s, "~~~json#custom@2\n{}\n~~~").unwrap_err().code,
        "invalid_block"
    );
    assert_eq!(
        blocks(&s, "~~~json#custom@2\n{\"value\":4}\n~~~").unwrap()[0]["data"]["value"],
        4
    );
}

#[test]
fn reader_cursors_and_follows_survive_import_without_redelivering_the_log() {
    let mut s = State::default();
    let following = "board-readers\x1ffollowing:local:user:agent";
    let reader = "board-readers\x1freader:local:user:agent";
    let post = |s: &mut State, root: Option<&str>| {
        let id = (s.seq + 1).to_string();
        let by = json!({"actor":"local:user:ada","principal":"local:user:ada","profile":null});
        s.messages.insert(
            id.clone(),
            json!({"channel":"dev","text":"@[local:user:agent] hi","id":id,"by":by,"re":root}),
        );
        s.emit("message.posted", json!({"id":id}), &by)
    };
    post(&mut s, None);
    post(&mut s, Some("1"));
    event(
        &mut s,
        following,
        1,
        "channel.followed",
        json!({"channel":"dev"}),
    );
    event(
        &mut s,
        following,
        2,
        "thread.followed",
        json!({"thread":1,"by":"mentioned"}),
    );
    event(&mut s, following, 3, "log.taken", json!({"through":2}));
    event(
        &mut s,
        reader,
        1,
        "item.arrived",
        json!({"thread":1,"message":null,"channel":"dev","arrived":1,"reasons":["mention"]}),
    );
    event(
        &mut s,
        reader,
        2,
        "item.arrived",
        json!({"thread":1,"message":null,"channel":"dev","arrived":2,"reasons":["thread"]}),
    );
    event(
        &mut s,
        reader,
        3,
        "item.read",
        json!({"thread":1,"message":null,"through":2}),
    );
    event(
        &mut s,
        reader,
        4,
        "item.added",
        json!({"thread":1,"message":2,"channel":"dev","last":2}),
    );
    event(
        &mut s,
        reader,
        5,
        "item.removed",
        json!({"thread":1,"message":2,"channel":"dev"}),
    );
    let page = get(&mut s, "/me/inbox");
    assert_eq!(page["cursor"], "5");
    assert_eq!(page["unread"], 0);
    assert_eq!(page["items"][0]["version"], 3);
    let follows = get(&mut s, "/me/inbox/follows");
    assert_eq!(follows["follows"][0]["channel"], "dev");
    assert_eq!(follows["follows"][1]["by"], "mentioned");
    let events = get(&mut s, "/me/inbox/events?after=3");
    assert_eq!(events["events"][0]["type"], "inbox.removed");
    assert_eq!(events["events"][0]["message"], "2");
    post(&mut s, Some("1"));
    let updated = get(&mut s, "/me/inbox");
    assert_eq!(updated["cursor"], "6");
    assert_eq!(updated["items"][0]["unread"], 1);
    assert_eq!(updated["items"][0]["unreadFrom"], "3");
}
