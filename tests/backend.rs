//! Exercise the embedding API from outside the SDK, using only public types.
#![cfg(feature = "local")]

use rs_board::{
    Backend, BoardTx, ChangeSet, Client, EmbeddedBoard, EventKind, StoredBoard, TaskState,
    core::{Error, Request, Result},
};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
struct Records {
    revision: u64,
    board: StoredBoard,
    stale_revision: bool,
}

impl BoardTx for Records {
    fn revision(&mut self) -> Result<u64> {
        Ok(self.revision)
    }

    fn load(&mut self) -> Result<StoredBoard> {
        Ok(self.board.clone())
    }

    fn stage(&mut self, expected: u64, changes: ChangeSet) -> Result<u64> {
        assert_eq!(self.revision, expected);
        self.board.snapshot = changes.snapshot;
        for (seq, bytes) in changes.events {
            assert!(self.board.events.last().is_none_or(|(last, _)| *last < seq));
            self.board.events.push((seq, bytes));
        }
        if !self.stale_revision {
            self.revision += 1;
        }
        Ok(self.revision)
    }
}

enum Fault {
    RejectCommit,
    LoseAck,
}

#[derive(Default)]
struct Database {
    records: Records,
    receipts: Vec<String>,
    files: HashMap<String, Vec<u8>>,
    fault: Option<Fault>,
}

#[derive(Clone, Default)]
struct TestBackend(Arc<Mutex<Database>>);

impl Backend for TestBackend {
    type Host<'tx> = &'tx mut Vec<String>;

    fn transaction<T>(
        &mut self,
        run: impl for<'tx> FnOnce(&'tx mut dyn BoardTx, Self::Host<'tx>) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.0.lock().unwrap();
        let mut records = db.records.clone();
        let mut receipts = db.receipts.clone();
        let output = run(&mut records, &mut receipts)?;
        let fault = db.fault.take();
        if matches!(fault, Some(Fault::RejectCommit)) {
            return Err(Error::new(500, "commit_failed", "injected commit failure"));
        }
        db.records = records;
        db.receipts = receipts;
        if matches!(fault, Some(Fault::LoseAck)) {
            return Err(Error::new(500, "unknown", "commit response lost"));
        }
        Ok(output)
    }

    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .files
            .insert(key.into(), bytes.to_vec());
        Ok(())
    }

    fn get(&mut self, key: &str) -> Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .files
            .get(key)
            .cloned()
            .ok_or_else(|| Error::new(404, "missing", "no bytes for key"))
    }
}

const USER: &str = "local:user:ada";

fn post(text: &str) -> Request {
    Request::new("POST", "/messages")
        .as_user(USER, None)
        .with_body(json!({"channel": "work", "text": text}))
}

#[tokio::test]
async fn client_claim_and_atomic_settlement_survive_reopen() -> anyhow::Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let client = Client::local_as(board.local(), USER, None);
    let task = client.create_task("work", "build").await?;
    let worker = client.as_profile("Builder");
    let claim = worker.claim(&task.id).await?;
    let proof = serde_json::to_value(claim.proof())?;
    let cursor = client.events("0", Duration::ZERO).await?.cursor;
    let revision = backend.0.lock().unwrap().records.revision;
    let reply = worker
        .local_request("POST", "/messages")?
        .with_body(json!({"re": task.id, "text": "evidence"}));
    let finish = worker
        .local_request("POST", &format!("/tasks/{}/complete", task.id))?
        .with_body(json!({"epoch": claim.epoch(), "token": proof["token"], "result": "built"}));
    // A private write may fail after both domain commands have succeeded.
    let aborted: Result<()> = board.transact(|commands, receipts| {
        commands.execute(&reply)?;
        commands.execute(&finish)?;
        receipts.push(task.id.clone());
        Err(Error::new(500, "receipt_failed", "host aborted"))
    });
    assert_eq!(aborted.unwrap_err().code, "receipt_failed");
    let unchanged = client.thread(&task.id).await?;
    assert!(unchanged.replies.is_empty());
    assert_eq!(unchanged.message.task.unwrap().state, TaskState::Claimed);
    assert!(backend.0.lock().unwrap().receipts.is_empty());

    board.transact(|commands, receipts| {
        commands.execute(&reply)?;
        commands.execute(&finish)?;
        receipts.push(task.id.clone());
        Ok(())
    })?;
    {
        let db = backend.0.lock().unwrap();
        assert_eq!(db.records.revision, revision + 1);
        assert_eq!(db.receipts, [task.id.as_str()]);
    }
    let reopened = EmbeddedBoard::new(backend);
    for view in [client, Client::local_as(reopened.local(), USER, None)] {
        let thread = view.thread(&task.id).await?;
        assert_eq!(thread.replies.len(), 1);
        assert_eq!(thread.replies[0].text, "evidence");
        assert_eq!(thread.replies[0].by.profile.as_deref(), Some("builder"));
        assert_eq!(thread.message.task.unwrap().state, TaskState::Completed);
        let page = view.events(&cursor, Duration::ZERO).await?;
        for kind in [EventKind::MessagePosted, EventKind::TaskCompleted] {
            assert!(page.events.iter().any(|event| event.kind == kind));
        }
    }
    Ok(())
}

#[tokio::test]
async fn failed_commit_preserves_cached_state_and_event_prefix() -> anyhow::Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let client = Client::local_as(board.local(), USER, None);
    let root = client.post("work", "committed").await?;
    let before = client.events("0", Duration::ZERO).await?;
    backend.0.lock().unwrap().fault = Some(Fault::RejectCommit);
    let failure = board.transact(|commands, receipts| {
        receipts.push("must not survive".into());
        commands.execute(&post("uncommitted"))?;
        Ok(())
    });
    assert_eq!(failure.unwrap_err().code, "commit_failed");
    assert!(backend.0.lock().unwrap().receipts.is_empty());
    let after = client.events("0", Duration::ZERO).await?;
    assert_eq!(after.events, before.events);
    assert_eq!(after.cursor, before.cursor);
    let page = client.channel("work").await?;
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, root.id);
    let other = EmbeddedBoard::new(backend);
    let writer = Client::local_as(other.local(), USER, None);
    writer.reply(&root.id, "another writer").await?;
    let refreshed = client.thread(&root.id).await?;
    assert_eq!(refreshed.replies[0].text, "another writer");
    Ok(())
}

#[test]
fn host_only_write_commits_without_a_board_revision() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    board.transact(|_, receipts| {
        receipts.push("ack".into());
        Ok(())
    })?;
    let db = backend.0.lock().unwrap();
    assert_eq!(db.receipts, ["ack"]);
    assert_eq!(db.records.revision, 0);
    assert!(db.records.board.events.is_empty());
    Ok(())
}

#[test]
fn command_errors_cannot_be_caught_to_commit_partial_work() {
    for invalid in [
        Request::new("POST", "/tasks/999/complete"),
        Request::new("GET", "/events?wait=1"),
    ] {
        let backend = TestBackend::default();
        let board = EmbeddedBoard::new(backend.clone());
        let result = board.transact(|commands, receipts| {
            commands.execute(&post("must roll back"))?;
            receipts.push("ack".into());
            assert!(commands.execute(&invalid).is_err());
            Ok(())
        });
        assert!(result.is_err());
        let db = backend.0.lock().unwrap();
        assert_eq!(db.records.revision, 0);
        assert!(db.records.board.events.is_empty());
        assert!(db.receipts.is_empty());
    }
}

#[tokio::test]
async fn attachment_bytes_use_the_bound_backend() -> anyhow::Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let client = Client::local_as(board.local(), USER, None);
    let bytes = vec![0, 255, 1];
    let file = client
        .upload("demo.bin", "application/octet-stream", bytes.clone())
        .await?;
    assert_eq!(backend.0.lock().unwrap().files[&file.id], bytes);
    let reopened = EmbeddedBoard::new(backend);
    let reader = Client::local_as(reopened.local(), USER, None);
    assert_eq!(reader.download(&file.id).await?, bytes);
    Ok(())
}

#[test]
fn invalid_storage_records_cannot_commit_host_changes() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    backend.0.lock().unwrap().records.stale_revision = true;
    let error = board
        .transact(|commands, receipts| {
            receipts.push("stale".into());
            commands.execute(&post("rejected"))
        })
        .unwrap_err();
    assert_eq!(error.code, "no_store");
    {
        let mut db = backend.0.lock().unwrap();
        assert!(db.receipts.is_empty());
        assert!(db.records.board.events.is_empty());
        db.records.stale_revision = false;
    }
    board.transact(|commands, _| {
        commands.execute(&post("first"))?;
        commands.execute(&post("second"))
    })?;
    backend.0.lock().unwrap().records.board.events.swap(0, 1);
    let reopened = EmbeddedBoard::new(backend.clone());
    let error = reopened
        .transact(|_, receipts| {
            receipts.push("bad log".into());
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.code, "no_store");
    assert!(backend.0.lock().unwrap().receipts.is_empty());
    Ok(())
}

#[test]
fn host_panic_rolls_back_before_unwinding_and_releases_the_store() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        board.transact::<()>(|commands, receipts| {
            commands.execute(&post("discard"))?;
            receipts.push("discard".into());
            panic!("aborted host write")
        })
    }));
    assert!(panic.is_err());
    board.transact(|commands, receipts| {
        assert!(receipts.is_empty());
        commands.execute(&post("kept"))
    })?;
    assert_eq!(backend.0.lock().unwrap().records.revision, 1);
    Ok(())
}

#[test]
fn revision_regression_and_inconsistent_event_ids_are_rejected() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    board.transact(|commands, _| commands.execute(&post("test")))?;
    backend.0.lock().unwrap().records.revision = 0;
    assert!(board.transact(|_, _| Ok(())).is_err());
    {
        let mut db = backend.0.lock().unwrap();
        db.records.revision = 2;
        let bytes = &mut db.records.board.events[0].1;
        let mut event: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        event["id"] = json!("99");
        *bytes = serde_json::to_vec(&event).unwrap();
    }
    assert!(board.transact(|_, _| Ok(())).is_err());
    Ok(())
}

#[tokio::test]
async fn lost_ack_reloads_the_committed_result_without_duplicate_events() -> anyhow::Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let client = Client::local_as(board.local(), USER, None);
    let cursor = client.events("0", Duration::ZERO).await?.cursor;
    let mut request = post("once");
    request.body["id"] = json!("retry-1");
    backend.0.lock().unwrap().fault = Some(Fault::LoseAck);
    let submit = || {
        board.transact(|commands, receipts| {
            let reply = commands.execute(&request)?;
            if receipts.is_empty() {
                receipts.push(reply["message"]["id"].as_str().unwrap().to_owned());
            }
            Ok(reply)
        })
    };
    assert_eq!(submit().unwrap_err().code, "unknown");
    let saved = client.posted("retry-1").await?;
    assert_eq!(submit()?["message"]["id"], saved.id);
    let page = client.events(&cursor, Duration::ZERO).await?;
    assert_eq!(
        page.events
            .iter()
            .filter(|e| e.kind == EventKind::MessagePosted)
            .count(),
        1
    );
    assert_eq!(backend.0.lock().unwrap().receipts, [saved.id]);
    Ok(())
}

#[tokio::test]
async fn background_worker_advances_the_injected_backend() -> anyhow::Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let schedule = Request::new("POST", "/schedules")
        .as_user(USER, None)
        .with_body(json!({"channel": "later", "in": "0s", "text": "scheduled"}));
    board.transact(|commands, _| commands.execute(&schedule))?;
    let revision = backend.0.lock().unwrap().records.revision;
    let worker = board.local().start_background();
    // Issuing a normal request here would run the scheduler itself.
    let ticked = tokio::time::timeout(Duration::from_secs(5), async {
        while backend.0.lock().unwrap().records.revision == revision {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    worker.shutdown().await?;
    ticked?;
    let reopened = EmbeddedBoard::new(backend);
    let client = Client::local_as(reopened.local(), USER, None);
    let page = client.channel("later").await?;
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].text, "scheduled");
    Ok(())
}
