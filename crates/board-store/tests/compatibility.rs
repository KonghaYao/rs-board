//! Use literal storage records from the two pre-migration formats. Round trips
//! through freshly serialized Rust models would miss field-name regressions.
use board_core::{EventKind, Request, TaskState};
use board_store::Store;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;

#[test]
fn existing_sqlite_rows_survive_a_typed_write_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("local.db");
    let db = Connection::open(&file).unwrap();
    db.execute_batch(
        "CREATE TABLE board_state(id INTEGER PRIMARY KEY,revision INTEGER,body BLOB);
                      CREATE TABLE board_events(seq INTEGER PRIMARY KEY,body BLOB);",
    )
    .unwrap();
    let by = json!({"principal":"local:user:a","actor":"local:user:a+test","profile":"test","domain":"legacy"});
    let actor =
        json!({"kind":"agent","handle":"a/test","name":"test","avatar":null,"via":{"name":"a"}});
    let attachment =
        json!({"id":"file","type":"text/plain","size":43,"name":"notes.txt","source":"legacy"});
    let message = json!({
        "id":"1","re":null,"replyTo":null,"text":"Review","channel":"ops","thread":"key:old",
        "by":by,"author":actor,"version":1,"revision":1,"labels":{},"reactions":{},
        "attachments":[attachment],"platformText":true,
        "task":{"state":"claimed","owner":"local:user:a","by":"local:user:a+test","epoch":2,
            "for":"local:user:b","assignedBy":by,"needsBy":null,"needs":["7"],
            "claim":{"actor":"local:user:b","until":"2031-01-01T00:00:00.000Z"}}
    });
    let body = json!({
        "seq":2,"messages":{"1":message},"actors":{"local:user:a+test":actor},
        "channels":{"ops":{"path":"ops","lastIndex":1,"messages":1,"threads":1,"flags":["managed"]}},
        "attachments":{"file":attachment},"events":[],
        "extra":{"tasks":{"leases":{"1":{"epoch":2,"digest":"abc","until":1924992000000i64}},
            "posts":{"key:old":{"by":by,"original":message}},
            "batches":{"old":{"by":by,"digest":"batch","original":[message]}}},
            "uploadedBy":{"file":"local:user:a"},"extension":{"data":42}}
    });
    db.execute(
        "INSERT INTO board_state VALUES(1,3,?1)",
        [serde_json::to_vec(&body).unwrap()],
    )
    .unwrap();
    let events = [
        json!({"id":"1","cursor":"1","type":"message.posted","payload":{"by":by,"text":"Review"},"message":message}),
        json!({"id":"2","cursor":"2","type":"custom.provider","payload":{"id":"1"},"message":null,"vendor":"v1"}),
    ];
    for (n, event) in events.iter().enumerate() {
        db.execute(
            "INSERT INTO board_events VALUES(?1,?2)",
            params![n + 1, serde_json::to_vec(event).unwrap()],
        )
        .unwrap();
    }
    drop(db);
    Store::sqlite(dir.path())
        .unwrap()
        .transaction(|state| {
            let m = state.messages.get_mut("1").unwrap();
            assert!(m.is_root());
            assert_eq!(m.by.profile.as_deref(), Some("test"));
            assert_eq!(m.by.rest["domain"], "legacy");
            assert_eq!(m.task.as_ref().unwrap().state, TaskState::Claimed);
            assert_eq!(state.extra.tasks.leases["1"].epoch, 2);
            assert_eq!(state.extra.tasks.posts["key:old"].original, *m);
            assert_eq!(state.extra.tasks.batches["old"].original[0], *m);
            assert_eq!(state.attachments["file"].media_type, "text/plain");
            assert_eq!(state.events[0].kind, EventKind::MessagePosted);
            assert_eq!(
                state.events[1].kind,
                EventKind::Other("custom.provider".into())
            );
            assert_eq!(state.events[1].rest["vendor"], "v1");
            m.text = "Change".into();
            m.version = 3;
            let by = m.by.clone();
            state.emit("message.edited", json!({"id":"1","text":"Change"}), &by);
            Ok(())
        })
        .unwrap();
    Store::sqlite(dir.path())
        .unwrap()
        .transaction(|state| {
            assert_eq!(state.seq, 3);
            assert_eq!(state.events.len(), 3);
            assert_eq!(state.events[0].message.as_ref().unwrap().text, "Review");
            assert_eq!(state.events[2].message.as_ref().unwrap().text, "Change");
            assert_eq!(json!(state.events[2].by), by);
            assert_eq!(
                state.events[2].actor.as_ref().unwrap().id.as_deref(),
                Some("local:user:a+test")
            );
            assert_eq!(state.messages["1"].platform_text, Some(true));
            assert_eq!(state.extra.rest["extension"]["data"], 42);
            assert_eq!(
                state.actors["local:user:a+test"].via.as_ref().unwrap().name,
                "a"
            );
            Ok(())
        })
        .unwrap();
    let db = Connection::open(file).unwrap();
    let bytes: Vec<u8> = db
        .query_row("SELECT body FROM board_state WHERE id=1", [], |r| r.get(0))
        .unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["events"], json!([]));
    assert_eq!(
        saved["extra"]["tasks"]["leases"],
        body["extra"]["tasks"]["leases"]
    );
    assert_eq!(saved["extra"]["uploadedBy"], body["extra"]["uploadedBy"]);
    assert_eq!(
        saved["extra"]["tasks"]["posts"]["key:old"]["original"]["text"],
        "Review"
    );
    assert_eq!(saved["messages"]["1"]["by"], by);
    assert_eq!(saved["messages"]["1"]["attachments"][0], attachment);
    assert_eq!(saved["channels"], body["channels"]);
}

#[test]
fn a2_import_retains_version_paths_and_claims_without_replaying_them_twice() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("local.db")).unwrap();
    db.execute_batch("CREATE TABLE a2_events(session_id TEXT, idx INTEGER,event_type TEXT,payload TEXT,event_id TEXT,created_at INTEGER);
                      CREATE TABLE board_messages(id INTEGER,channel TEXT,data TEXT);
                      CREATE TABLE board_versions(log_index INTEGER,data TEXT);").unwrap();
    let by = json!({"actor":"local:user:a","principal":"local:user:a","profile":null});
    let attachment = json!({"id":"file","name":"notes.txt","type":"text/plain","size":3});
    let mut root = json!({"id":2,"thread":"key:root","text":"Review","channel":"old","by":by,"re":null,
                         "version":2,"revision":2,"attachments":[attachment],"blind":true});
    let digest = "a".repeat(64);
    let until = "2031-01-01T00:00:00.000Z";
    let post = json!({"channel":"old","text":"Review","thread":"key:root","by":by});
    let event = |idx: i64, kind: &str, p: Value, key: &str, version: Option<&Value>| {
        db.execute(
            "INSERT INTO a2_events VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                "board\x1fboard",
                idx,
                kind,
                p.to_string(),
                key,
                1700000000000i64 + idx
            ],
        )
        .unwrap();
        if let Some(doc) = version {
            db.execute(
                "INSERT INTO board_versions VALUES(?1,?2)",
                params![idx, doc.to_string()],
            )
            .unwrap();
        }
    };
    event(
        1,
        "actor.seen",
        json!({"actor":"local:user:a","kind":"person","handle":"a","name":"Ada","avatar":null,"verified":true}),
        "actor",
        None,
    );
    event(2, "message.posted", post, "key:root", Some(&root));
    root["task"] = json!({"state":"ready","owner":"local:user:a","by":"local:user:a","for":null,
                        "assigner":{"at":3,"author":by},"needs":[1],"needsSetter":{"at":3,"author":by},
                        "epoch":0,"claim":null});
    event(
        3,
        "task.created",
        json!({"id":2,"needs":[1],"by":by}),
        "task",
        Some(&root),
    );
    root["task"]["claim"] = json!({"actor":"local:user:a","until":until,"token":digest});
    root["task"]["state"] = json!("claimed");
    root["task"]["epoch"] = json!(1);
    event(
        4,
        "task.claimed",
        json!({"id":2,"token":digest,"until":until,"by":by}),
        "claim",
        Some(&root),
    );
    let reply = json!({"id":5,"thread":"key:root","channel":"old","text":"OK","by":by,"re":2,"replyTo":2,
                          "links":[{"message":2,"title":"link"}]});
    event(5, "message.posted", reply.clone(), "reply", Some(&reply));
    event(
        6,
        "channel.renamed",
        json!({"from":"old","to":"new","by":by}),
        "rename",
        None,
    );
    for m in [&root, &reply] {
        db.execute(
            "INSERT INTO board_messages VALUES(?1,'new',?2)",
            params![m["id"].as_i64(), m.to_string()],
        )
        .unwrap();
    }
    drop(db);
    let files = dir.path().join("local/board/attachments");
    fs::create_dir_all(&files).unwrap();
    let mut metadata = attachment;
    metadata["uploadedBy"] = json!("local:user:a");
    fs::write(files.join("file.json"), metadata.to_string()).unwrap();
    fs::write(files.join("file"), b"abc").unwrap();

    for _ in 0..2 {
        let store = Store::sqlite(dir.path()).unwrap();
        assert_eq!(store.get("file").unwrap(), b"abc");
        store
            .transaction(|s| {
                assert_eq!(s.events.len(), 6);
                assert_eq!(s.seq, 6);
                assert_eq!(s.events[1].message.as_ref().unwrap().channel, "old");
                assert_eq!(s.events[2].payload["needs"], json!(["1"]));
                assert_eq!(s.events[3].kind, EventKind::TaskClaimed);
                assert_eq!(
                    s.events[3].actor.as_ref().unwrap().id.as_deref(),
                    Some("local:user:a")
                );
                assert!(!json!(s.events).to_string().contains(&digest));
                assert_eq!(s.messages["2"].channel, "new");
                assert_eq!(s.messages["2"].author.as_ref().unwrap().name, "Ada");
                assert_eq!(s.messages["5"].root_id(), "2");
                assert_eq!(s.messages["5"].reply_to.as_deref(), Some("2"));
                assert_eq!(s.messages["5"].links[0]["message"], "2");
                assert_eq!(s.channels["new"].messages, 2);
                assert_eq!(s.channels["new"].threads, 1);
                assert_eq!(s.channels["new"].last_index, 5);
                assert!(!s.channels.contains_key("old"));
                let task = s.messages["2"].task.as_ref().unwrap();
                assert_eq!(task.needs, ["1"]);
                assert_eq!(task.state, TaskState::Claimed);
                assert_eq!(json!(task.assigned_by), by);
                assert_eq!(json!(task.needs_by), by);
                assert!(!task.claim.as_ref().unwrap().rest.contains_key("token"));
                assert_eq!(s.extra.tasks.leases["2"].digest, digest);
                assert_eq!(s.extra.tasks.leases["2"].until, 1924992000000);
                assert_eq!(
                    s.extra.tasks.posts["key:root"]
                        .original
                        .task
                        .as_ref()
                        .unwrap()
                        .state,
                    TaskState::Ready
                );
                assert_eq!(s.extra.messages["posts"]["key:root"]["initial"]["id"], "2");
                assert_eq!(s.extra.uploaded_by["file"], "local:user:a");
                assert_eq!(s.attachments["file"].size, 3);
                assert!(!s.attachments["file"].rest.contains_key("uploadedBy"));
                Ok(())
            })
            .unwrap();
    }
    let db = Connection::open(dir.path().join("local.db")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM a2_events", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        6
    );
}

#[test]
fn a2_minimal_message_table_can_be_read_without_channel_column() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("local.db")).unwrap();
    db.execute_batch("CREATE TABLE a2_events(session_id TEXT,idx INTEGER,event_type TEXT,payload TEXT,event_id TEXT,created_at INTEGER);
                      CREATE TABLE board_messages(id INTEGER,data TEXT);
                      CREATE TABLE board_versions(log_index INTEGER,data TEXT);").unwrap();
    db.execute(
        "INSERT INTO board_messages VALUES(1,?1)",
        [json!({"channel":"ops","id":1,"text":"hi","by":Request::default().by}).to_string()],
    )
    .unwrap();
    drop(db);
    Store::sqlite(dir.path())
        .unwrap()
        .transaction(|state| {
            assert_eq!(state.messages["1"].channel, "ops");
            assert_eq!(state.channels["ops"].threads, 1);
            Ok(())
        })
        .unwrap();
}
