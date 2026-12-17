use board_core::{By, EventKind, Message, Request, State, Task, TaskState};
use serde_json::{Value, json};

#[test]
fn reply_keeps_ordered_maps_and_extension_fields() {
    let mut reply: Message = serde_json::from_value(json!({
        "id": "31", "re": "7", "replyTo": "13", "noSync": true,
        "labels": {"z": "start", "a": "end"},
        "reactions": {"👀": ["local:user:ada", "local:user:ben"]},
        "undelivered": {"chat:mirror": "offline"},
        "by": {"actor": "chat:user:ada", "principal": "chat:user:ada", "serviceId": 4},
        "createdAt": "2026-12-10T01:02:03.000Z",
        "attachments": [{"id": "f1", "type": "text/plain", "size": 8, "checksum": "42"}],
        "blocks": [{"type":"custom","body":{"color":"green"}}],
        "external": {"source": "upstream"}
    }))
    .unwrap();
    assert!(!reply.is_root());
    assert_eq!(reply.root_id(), "7");
    assert_eq!(reply.reply_to.as_deref(), Some("13"));
    assert_eq!(reply.reactions["👀"].len(), 2);
    assert_eq!(reply.undelivered["chat:mirror"], "offline");
    assert_eq!(reply.attachments[0].media_type, "text/plain");
    reply.labels.insert("m".into(), "more".into());
    let wire = json!(reply);
    assert_eq!(
        wire["labels"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["z", "a", "m"]
    );
    assert_eq!(wire["by"]["serviceId"], 4);
    assert_eq!(wire["attachments"][0]["checksum"], "42");
    assert_eq!(wire["attachments"][0]["type"], "text/plain");
    assert_eq!(wire["blocks"][0]["body"]["color"], "green");
    assert_eq!(wire["external"]["source"], "upstream");
    assert_eq!(wire["replyTo"], "13");
    assert_eq!(wire["noSync"], true);
    assert_eq!(wire["createdAt"], reply.created_at);
    for key in [
        "blind",
        "schedule",
        "task",
        "reply_to",
        "created_at",
        "no_sync",
    ] {
        assert!(wire.get(key).is_none(), "{key}");
    }
    assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), reply);
}

#[test]
fn event_captures_actor_message_and_revision_at_emit_time() {
    let mut state = State::default();
    let req = Request::default().as_user("local:user:ada", Some("ops/build"));
    state.seen(&req);
    state.seen(&req);
    assert_eq!(state.seq, 2);
    let mut item = Message {
        id: "3".into(),
        by: req.by.clone(),
        channel: "work".into(),
        text: "build".into(),
        created_at: "2026-12-10T01:02:03.000Z".into(),
        version: 3,
        revision: 3,
        ..Message::default()
    };
    assert!(item.is_root());
    assert_eq!(item.root_id(), "3");
    item.labels.insert("project".into(), "test".into());
    state.messages.insert(item.id.clone(), item);
    let cursor = state.emit(EventKind::MessagePosted, json!({"id": "3"}), &req.by);
    assert_eq!(cursor, "3");
    let item = state.messages.get_mut("3").unwrap();
    item.version = 4;
    item.task = Some(Task {
        state: TaskState::Ready,
        ..Task::default()
    });
    state.actors.get_mut(req.actor()).unwrap().name = "updated".into();
    state.emit(EventKind::TaskReady, json!({"id": "3"}), None);
    let posted = &state.events[2];
    assert_eq!(posted.created_at, state.messages["3"].created_at);
    assert_eq!(posted.payload["labels"]["project"], "test");
    assert_eq!(
        posted.by.as_ref(),
        Some(&By::new("local:user:ada", Some("ops/build")))
    );
    assert_eq!(
        posted.actor.as_ref().unwrap().id.as_deref(),
        Some(req.actor())
    );
    assert_eq!(posted.actor.as_ref().unwrap().name, "ops");
    assert!(state.actors[req.actor()].id.is_none());
    assert!(posted.message.as_ref().unwrap().task.is_none());
    let ready = &state.events[3];
    assert!(ready.actor.is_none() && ready.by.is_none());
    let msg = ready.message.as_ref().unwrap();
    assert_eq!((msg.version, msg.revision), (4, 3));
    assert_eq!(msg.task.as_ref().unwrap().state, TaskState::Ready);
    let wire = json!(state);
    assert_eq!(wire["events"][2]["type"], "message.posted");
    assert_eq!(wire["events"][3]["actor"], Value::Null);
    assert_eq!(serde_json::from_value::<State>(wire).unwrap(), state);
}

#[test]
fn custom_events_and_private_extensions_survive_a_store_round_trip() {
    let mut state: State = serde_json::from_value(json!({
        "seq": 1, "events": [{"id":"1", "type":"plugin.refreshed", "trace": [1,2]}],
        "extra": {"plugin": {"checkpoint": 34}, "uploadedBy": {"file": "agent"}}
    }))
    .unwrap();
    assert_eq!(
        state.events[0].kind,
        EventKind::Other("plugin.refreshed".into())
    );
    state.emit("plugin.flushed", json!({"id":"1"}), None);
    let wire = json!(state);
    assert_eq!(wire["events"][0]["type"], "plugin.refreshed");
    assert_eq!(wire["events"][0]["trace"], json!([1, 2]));
    assert_eq!(wire["events"][1]["type"], "plugin.flushed");
    assert_eq!(
        wire["extra"],
        json!({"plugin": {"checkpoint": 34}, "uploadedBy": {"file": "agent"}})
    );
}

#[test]
fn actor_kind_and_host_identity_keep_their_wire_spelling() {
    use board_core::{Actor, ActorKind};
    for (name, kind) in [
        ("person", ActorKind::Person),
        ("agent", ActorKind::Agent),
        ("external", ActorKind::External),
        ("deployment", ActorKind::Deployment),
        ("workflow", ActorKind::Workflow),
        ("profile", ActorKind::Profile),
        ("client.robot", ActorKind::Other("client.robot".into())),
    ] {
        let wire = json!({
            "kind":name,"handle":"ada/test","name":"test","avatar":null,
            "via":{"name":"ada","environment":"ci","build":77},
            "verified":true,"host":true,"platform":"local","extension":"extra"
        });
        let actor = serde_json::from_value::<Actor>(wire.clone()).unwrap();
        assert_eq!(actor.kind, kind);
        assert_eq!(
            actor.via.as_ref().unwrap().environment.as_deref(),
            Some("ci")
        );
        assert_eq!(actor.host, Some(true));
        assert_eq!(json!(actor), wire);
    }
}
