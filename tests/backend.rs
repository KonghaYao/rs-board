//! Exercise the embedding API from outside the SDK, using only public types.
#![cfg(feature = "local")]

use rs_board::{
    Backend, BoardTx, ChangeSet, Client, EmbeddedBoard, EventKind, StoredBoard, TaskState,
    core::{Error, Request, Result},
};
use serde_json::json;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
struct Records {
    revision: u64,
    board: StoredBoard,
    stale_revision: bool,
}

struct TestTx {
    db: Arc<Mutex<Database>>,
    records: Records,
    receipts: Vec<String>,
}

impl BoardTx for TestTx {
    type Host<'a>
        = Vec<String>
    where
        Self: 'a;

    fn host(&mut self) -> &mut Self::Host<'_> {
        &mut self.receipts
    }

    fn revision(&mut self) -> impl Future<Output = Result<u64>> + Send {
        let revision = self.records.revision;
        async move { Ok(revision) }
    }

    fn load(&mut self) -> impl Future<Output = Result<StoredBoard>> + Send {
        let board = self.records.board.clone();
        async move { Ok(board) }
    }

    fn stage(
        &mut self,
        expected: u64,
        changes: ChangeSet,
    ) -> impl Future<Output = Result<u64>> + Send {
        let records = &mut self.records;
        async move {
            assert_eq!(records.revision, expected);
            records.board.snapshot = changes.snapshot;
            for (seq, bytes) in changes.events {
                assert!(
                    records
                        .board
                        .events
                        .last()
                        .is_none_or(|(last, _)| *last < seq)
                );
                records.board.events.push((seq, bytes));
            }
            if !records.stale_revision {
                records.revision += 1;
            }
            Ok(records.revision)
        }
    }

    async fn commit(self) -> Result<()> {
        let records = self.records;
        let receipts = self.receipts;
        let mut db = self.db.lock().unwrap();
        let fault = db.fault.take();
        if matches!(fault, Some(Fault::RejectCommit)) {
            return Err(Error::new(500, "commit_failed", "injected commit failure"));
        }
        db.records = records;
        db.receipts = receipts;
        if matches!(fault, Some(Fault::LoseAck)) {
            return Err(Error::new(500, "unknown", "commit response lost"));
        }
        Ok(())
    }

    async fn rollback(self) {}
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
    type Tx = TestTx;

    fn begin(&self) -> impl Future<Output = Result<Self::Tx>> + Send {
        let shared = self.0.clone();
        async move {
            let (records, receipts) = {
                let db = shared.lock().unwrap();
                (db.records.clone(), db.receipts.clone())
            };
            Ok(TestTx {
                db: shared,
                records,
                receipts,
            })
        }
    }

    fn put(&self, key: &str, bytes: &[u8]) -> impl Future<Output = Result<()>> + Send {
        let shared = self.0.clone();
        let key = key.to_owned();
        let bytes = bytes.to_vec();
        async move {
            let mut db = shared.lock().unwrap();
            match db.files.entry(key) {
                std::collections::hash_map::Entry::Occupied(_) => Err(Error::new(
                    409,
                    "attachment_exists",
                    "attachment already exists",
                )),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(bytes);
                    Ok(())
                }
            }
        }
    }

    fn get(&self, key: &str) -> impl Future<Output = Result<Vec<u8>>> + Send {
        let shared = self.0.clone();
        let key = key.to_owned();
        async move {
            let db = shared.lock().unwrap();
            db.files
                .get(&key)
                .cloned()
                .ok_or_else(|| Error::new(404, "missing", "no bytes for key"))
        }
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
    let aborted: Result<()> = async {
        let mut tx = board.begin().await?;
        tx.commands(|commands| {
            commands.execute(&reply)?;
            commands.execute(&finish)?;
            Ok(())
        })?;
        tx.host().push(task.id.clone());
        tx.rollback().await;
        Err(Error::new(500, "receipt_failed", "host aborted"))
    }
    .await;
    assert_eq!(aborted.unwrap_err().code, "receipt_failed");
    let unchanged = client.thread(&task.id).await?;
    assert!(unchanged.replies.is_empty());
    assert_eq!(unchanged.message.task.unwrap().state, TaskState::Claimed);
    assert!(backend.0.lock().unwrap().receipts.is_empty());

    let mut tx = board.begin().await?;
    tx.commands(|commands| {
        commands.execute(&reply)?;
        commands.execute(&finish)?;
        Ok(())
    })?;
    tx.host().push(task.id.clone());
    tx.commit().await?;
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
    let mut tx = board.begin().await?;
    tx.host().push("must not survive".into());
    tx.commands(|commands| {
        commands.execute(&post("uncommitted"))?;
        Ok(())
    })?;
    let failure = tx.commit().await;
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

#[tokio::test]
async fn host_only_write_commits_without_a_board_revision() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let mut tx = board.begin().await?;
    tx.host().push("ack".into());
    tx.commit().await?;
    let db = backend.0.lock().unwrap();
    assert_eq!(db.receipts, ["ack"]);
    assert_eq!(db.records.revision, 0);
    assert!(db.records.board.events.is_empty());
    Ok(())
}

#[tokio::test]
async fn command_errors_cannot_be_caught_to_commit_partial_work() {
    for invalid in [
        Request::new("POST", "/tasks/999/complete"),
        Request::new("GET", "/events?wait=1"),
    ] {
        let backend = TestBackend::default();
        let board = EmbeddedBoard::new(backend.clone());
        let mut tx = board.begin().await.unwrap();
        tx.host().push("ack".into());
        let result = tx.commands(|commands| {
            commands.execute(&post("must roll back"))?;
            assert!(commands.execute(&invalid).is_err());
            Ok(())
        });
        assert!(result.is_err());
        assert!(tx.commit().await.is_err());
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

#[tokio::test]
async fn invalid_storage_records_cannot_commit_host_changes() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    backend.0.lock().unwrap().records.stale_revision = true;
    let mut tx = board.begin().await?;
    tx.host().push("stale".into());
    tx.commands(|commands| commands.execute(&post("rejected")))?;
    let error = tx.commit().await.unwrap_err();
    assert_eq!(error.code, "no_store");
    {
        let mut db = backend.0.lock().unwrap();
        assert!(db.receipts.is_empty());
        assert!(db.records.board.events.is_empty());
        db.records.stale_revision = false;
    }
    let mut tx = board.begin().await?;
    tx.commands(|commands| {
        commands.execute(&post("first"))?;
        commands.execute(&post("second"))?;
        Ok(())
    })?;
    tx.commit().await?;
    backend.0.lock().unwrap().records.board.events.swap(0, 1);
    let reopened = EmbeddedBoard::new(backend.clone());
    let error = match reopened.begin().await {
        Ok(mut tx) => {
            tx.host().push("bad log".into());
            tx.commit().await.unwrap_err()
        }
        Err(error) => error,
    };
    assert_eq!(error.code, "no_store");
    assert!(backend.0.lock().unwrap().receipts.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_panic_rolls_back_before_unwinding_and_releases_the_store() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let panicking = board.clone();
    let join = tokio::spawn(async move {
        let mut tx = panicking.begin().await.unwrap();
        tx.host().push("discard".into());
        tx.commands::<()>(|commands| {
            commands.execute(&post("discard")).unwrap();
            panic!("aborted host write")
        })
        .unwrap();
    })
    .await;
    assert!(join.is_err());
    let mut tx = board.begin().await?;
    assert!(tx.host().is_empty());
    tx.commands(|commands| commands.execute(&post("kept")))?;
    tx.commit().await?;
    assert_eq!(backend.0.lock().unwrap().records.revision, 1);
    Ok(())
}

#[tokio::test]
async fn revision_regression_and_inconsistent_event_ids_are_rejected() -> Result<()> {
    let backend = TestBackend::default();
    let board = EmbeddedBoard::new(backend.clone());
    let mut tx = board.begin().await?;
    tx.commands(|commands| commands.execute(&post("test")))?;
    tx.commit().await?;
    backend.0.lock().unwrap().records.revision = 0;
    assert!(board.begin().await.is_err());
    {
        let mut db = backend.0.lock().unwrap();
        db.records.revision = 2;
        let bytes = &mut db.records.board.events[0].1;
        let mut event: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        event["id"] = json!("99");
        *bytes = serde_json::to_vec(&event).unwrap();
    }
    assert!(board.begin().await.is_err());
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
    let submit = || async {
        let mut tx = board.begin().await?;
        let reply = tx.commands(|commands| commands.execute(&request))?;
        if tx.host().is_empty() {
            tx.host()
                .push(reply["message"]["id"].as_str().unwrap().to_owned());
        }
        tx.commit().await?;
        Ok::<_, Error>(reply)
    };
    assert_eq!(submit().await.unwrap_err().code, "unknown");
    let saved = client.posted("retry-1").await?;
    assert_eq!(submit().await?["message"]["id"], saved.id);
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
    let mut tx = board.begin().await?;
    tx.commands(|commands| commands.execute(&schedule))?;
    tx.commit().await?;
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
