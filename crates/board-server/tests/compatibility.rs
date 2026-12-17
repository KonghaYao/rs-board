//! The fixture is a local SQLite export from the 0.86.0 release. It combines
//! board_state.body with board_events.body in sequence order. The builder used
//! a synthetic claim secret, and the only private field stored is its digest.
use board_core::{EventKind, Request, State, TaskState};
use board_server::Board;
use board_store::Store;
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

const OLD_BOARD: &str = include_str!("fixtures/board-0.86.0-state.json");

// Insert an entire snapshot as the first transaction, so the store writes its
// materialized view and its individual event records to their respective tables.
fn save_snapshot(dir: &std::path::Path, initial: State) -> board_core::Result<()> {
    Store::sqlite(dir)?.transaction(|state| {
        *state = initial;
        Ok(())
    })
}

#[test]
fn old_view_and_event_records_round_trip_through_sqlite() -> anyhow::Result<()> {
    let original: Value = serde_json::from_str(OLD_BOARD)?;
    let state: State = serde_json::from_str(OLD_BOARD)?;
    assert_eq!(json!(state), original);
    let temp = tempfile::tempdir()?;
    save_snapshot(temp.path(), state)?;
    Store::sqlite(temp.path())?.transaction(|loaded| {
        assert_eq!(json!(loaded), original);
        assert_eq!(loaded.seq, 4);
        let records = &loaded.events;
        assert_eq!(records[0].kind, EventKind::ActorSeen);
        assert!(records[0].message.is_none());
        assert_eq!(records[1].kind, EventKind::MessagePosted);
        assert!(records[1].message.as_ref().unwrap().task.is_none());
        assert_eq!(records[2].kind, EventKind::TaskCreated);
        assert_eq!(records[3].kind, EventKind::TaskClaimed);

        let root = &loaded.messages["2"];
        let task = root.task.as_ref().unwrap();
        assert_eq!(task.state, TaskState::Claimed);
        assert_eq!(task.assigned_by.as_ref(), Some(&root.by));
        assert_eq!(task.assignee.as_deref(), Some(root.by.actor.as_str()));
        assert_eq!(task.epoch, loaded.extra.tasks.leases["2"].epoch);
        assert_eq!(root.version, 4);
        assert_eq!(root.revision, 2);
        assert_eq!(records[3].message.as_ref(), Some(root));
        assert_eq!(records[3].by.as_ref(), Some(&root.by));
        assert_eq!(
            records[3].actor.as_ref().unwrap().id.as_deref(),
            Some(root.by.actor.as_str())
        );
        assert!(root.author.as_ref().unwrap().id.is_none());
        let before = records[2].message.as_ref().unwrap();
        assert_eq!(before.task.as_ref().unwrap().state, TaskState::Ready);
        assert_eq!(
            before.labels.get("board.task").map(String::as_str),
            Some("ready")
        );
        assert_eq!(
            root.labels.keys().map(String::as_str).collect::<Vec<_>>(),
            ["phase", "board.task"]
        );
        assert!(root.reactions.is_empty());
        assert!(root.undelivered.is_empty());
        assert_eq!(before.by.profile.as_deref(), Some("builder"));
        assert_eq!(loaded.channels["build"].threads, 1);
        assert_eq!(
            loaded.actors[&root.by.actor].via.as_ref().unwrap().name,
            "ada"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn an_existing_lease_still_fences_a_task_after_reopen() -> anyhow::Result<()> {
    let mut original: Value = serde_json::from_str(OLD_BOARD)?;
    // Keep this particular lease live regardless of the date of the test.
    let end = board_core::millis() + 900_000;
    let stamp = DateTime::from_timestamp_millis(end)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    original["extra"]["tasks"]["leases"]["2"]["until"] = json!(end);
    original["messages"]["2"]["task"]["claim"]["until"] = json!(stamp);
    original["events"][3]["message"]["task"]["claim"]["until"] = json!(stamp);
    original["events"][3]["payload"]["until"] = json!(stamp);
    let temp = tempfile::tempdir()?;
    save_snapshot(temp.path(), board_core::decode(original.clone())?)?;

    let board = Board::sqlite(temp.path())?;
    let complete = |token: &str| {
        Request::new("POST", "/tasks/2/complete")
            .as_user("local:user:ada", Some("builder"))
            .with_body(json!({"epoch":1,"token":token,"result":"archived"}))
    };
    let wrong = board.execute(&complete(&"B".repeat(43))).unwrap_err();
    assert_eq!(wrong.code, "claim_lost");
    let response = board.execute(&complete(&"A".repeat(43)))?;
    assert_eq!(response["task"]["task"]["state"], "completed");
    assert!(response["task"]["task"]["claim"].is_null());
    assert_eq!(response["task"]["task"]["result"], "archived");
    drop(board);

    Store::sqlite(temp.path())?.transaction(|state| {
        assert!(state.extra.tasks.leases.is_empty());
        assert_eq!(json!(&state.events[..4]), original["events"]);
        assert_eq!(state.events[4].kind, EventKind::TaskCompleted);
        assert_eq!(state.events[4].message.as_ref(), Some(&state.messages["2"]));
        assert_eq!(state.messages["2"].revision, 2);
        assert_eq!(state.messages["2"].version, 5);
        Ok(())
    })?;
    Ok(())
}
