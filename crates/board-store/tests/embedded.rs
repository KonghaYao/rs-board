use board_core::{Error, Result, State};
use board_store::{Backend, BoardTx, ChangeSet, EmbeddedStore, StoredBoard};
use serde_json::json;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const BOARD_HOST: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
CREATE TABLE IF NOT EXISTS host_items (id TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

fn io(e: impl std::fmt::Display) -> Error {
    Error::new(500, "no_store", e.to_string())
}

type RevisionQueue = Arc<Mutex<VecDeque<u64>>>;

#[derive(Default)]
struct Config {
    pause: Option<Arc<Notify>>,
    fail_commit: bool,
    lose_ack: bool,
    conflict_stage: bool,
    invalid_load: Option<StoredBoard>,
    revisions: Vec<u64>,
}

#[derive(Clone)]
struct SqliteBackend {
    pool: SqlitePool,
    pause: Option<Arc<Notify>>,
    pause_next: Arc<AtomicBool>,
    fail_commit: Arc<AtomicBool>,
    lose_ack: Arc<AtomicBool>,
    conflict_stage: bool,
    invalid_load: Option<StoredBoard>,
    revisions: Option<RevisionQueue>,
}

impl SqliteBackend {
    async fn open(dir: &Path, config: Config) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(dir.join("embedded.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(io)?;
        sqlx::raw_sql(BOARD_HOST).execute(&pool).await.map_err(io)?;
        let pause_next = config.pause.is_some();
        let revisions = if config.revisions.is_empty() {
            None
        } else {
            Some(Arc::new(Mutex::new(config.revisions.into())))
        };
        Ok(Self {
            pool,
            pause: config.pause,
            pause_next: Arc::new(AtomicBool::new(pause_next)),
            fail_commit: Arc::new(AtomicBool::new(config.fail_commit)),
            lose_ack: Arc::new(AtomicBool::new(config.lose_ack)),
            conflict_stage: config.conflict_stage,
            invalid_load: config.invalid_load,
            revisions,
        })
    }
}

struct SqliteTx {
    tx: Option<Transaction<'static, Sqlite>>,
    pause: Option<Arc<Notify>>,
    fail_commit: Arc<AtomicBool>,
    lose_ack: Arc<AtomicBool>,
    conflict_stage: bool,
    invalid_load: Option<StoredBoard>,
    revisions: Option<RevisionQueue>,
}

impl Backend for SqliteBackend {
    type Tx = SqliteTx;

    fn begin(&self) -> impl Future<Output = Result<Self::Tx>> + Send {
        let backend = self.clone();
        async move {
            let tx = backend.pool.begin().await.map_err(io)?;
            let pause = if backend.pause_next.swap(false, Ordering::SeqCst) {
                backend.pause.clone()
            } else {
                None
            };
            Ok(SqliteTx {
                tx: Some(tx),
                pause,
                fail_commit: backend.fail_commit.clone(),
                lose_ack: backend.lose_ack.clone(),
                conflict_stage: backend.conflict_stage,
                invalid_load: backend.invalid_load.clone(),
                revisions: backend.revisions.clone(),
            })
        }
    }
}

impl BoardTx for SqliteTx {
    // The equivalent executable handle is the connection itself, so host SQL
    // can call `query(...).execute(tx.host()).await` directly.
    type Host<'a>
        = SqliteConnection
    where
        Self: 'a;

    fn host(&mut self) -> &mut SqliteConnection {
        self.tx.as_mut().expect("transaction already finished")
    }

    fn revision(&mut self) -> impl Future<Output = Result<u64>> + Send {
        let revisions = self.revisions.clone();
        async move {
            if let Some(queue) = revisions
                && let Some(value) = queue.lock().unwrap().pop_front()
            {
                return Ok(value);
            }
            let tx = self.tx.as_mut().expect("transaction already finished");
            let value: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
                .fetch_one(&mut **tx)
                .await
                .map_err(io)?;
            u64::try_from(value).map_err(io)
        }
    }

    fn load(&mut self) -> impl Future<Output = Result<StoredBoard>> + Send {
        let invalid = self.invalid_load.clone();
        async move {
            if let Some(invalid) = invalid {
                return Ok(invalid);
            }
            let tx = self.tx.as_mut().expect("transaction already finished");
            let snapshot: Vec<u8> = sqlx::query_scalar("SELECT body FROM board_state WHERE id=1")
                .fetch_one(&mut **tx)
                .await
                .map_err(io)?;
            let rows = sqlx::query("SELECT seq, body FROM board_events ORDER BY seq")
                .fetch_all(&mut **tx)
                .await
                .map_err(io)?;
            let mut events = Vec::with_capacity(rows.len());
            for row in rows {
                let seq: i64 = row.try_get(0).map_err(io)?;
                let body: Vec<u8> = row.try_get(1).map_err(io)?;
                events.push((u64::try_from(seq).map_err(io)?, body));
            }
            Ok(StoredBoard { snapshot, events })
        }
    }

    fn stage(
        &mut self,
        expected: u64,
        changes: ChangeSet,
    ) -> impl Future<Output = Result<u64>> + Send {
        let conflict = self.conflict_stage;
        async move {
            if conflict {
                return Err(Error::new(409, "revision_conflict", "injected conflict"));
            }
            let expected_i64 = i64::try_from(expected).map_err(io)?;
            let tx = self.tx.as_mut().expect("transaction already finished");
            let updated = sqlx::query(
                "UPDATE board_state SET revision=revision+1, body=?1 WHERE id=1 AND revision=?2",
            )
            .bind(changes.snapshot.as_slice())
            .bind(expected_i64)
            .execute(&mut **tx)
            .await
            .map_err(io)?;
            if updated.rows_affected() != 1 {
                return Err(Error::new(409, "revision_conflict", "stale revision"));
            }
            for (seq, body) in &changes.events {
                sqlx::query("INSERT INTO board_events (seq, body) VALUES (?1, ?2)")
                    .bind(i64::try_from(*seq).map_err(io)?)
                    .bind(body.as_slice())
                    .execute(&mut **tx)
                    .await
                    .map_err(io)?;
            }
            expected
                .checked_add(1)
                .ok_or_else(|| io("revision overflow"))
        }
    }

    async fn commit(mut self) -> Result<()> {
        if let Some(pause) = self.pause.take() {
            pause.notified().await;
        }
        if self.fail_commit.swap(false, Ordering::SeqCst) {
            if let Some(tx) = self.tx.take() {
                let _ = tx.rollback().await;
            }
            return Err(io("simulated commit failure"));
        }
        let tx = self.tx.take().expect("transaction already finished");
        let result = tx.commit().await.map_err(io);
        if result.is_ok() && self.lose_ack.swap(false, Ordering::SeqCst) {
            return Err(io("simulated lost commit acknowledgement"));
        }
        result
    }

    async fn rollback(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.rollback().await;
        }
    }
}

async fn host_rows(backend: &SqliteBackend) -> Vec<(String, String)> {
    let rows = sqlx::query("SELECT id, value FROM host_items ORDER BY id")
        .fetch_all(&backend.pool)
        .await
        .unwrap();
    rows.into_iter()
        .map(|row| (row.get::<String, _>(0), row.get::<String, _>(1)))
        .collect()
}

async fn board_counts(backend: &SqliteBackend) -> (i64, i64) {
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
        .fetch_one(&backend.pool)
        .await
        .unwrap();
    let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
        .fetch_one(&backend.pool)
        .await
        .unwrap();
    (revision, events)
}

async fn insert_host(tx: &mut board_store::EmbeddedTransaction<SqliteBackend>, id: &str) {
    sqlx::query("INSERT INTO host_items (id, value) VALUES (?1, ?2)")
        .bind(id)
        .bind("value")
        .execute(tx.host())
        .await
        .unwrap();
}

async fn assert_cache_seq(store: &EmbeddedStore<SqliteBackend>, expected: u64) {
    store
        .local()
        .transaction(move |state| {
            assert_eq!(
                (state.seq, state.events.len()),
                (expected, expected as usize)
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn host_sql_and_board_commands_commit_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "before").await;
    tx.commands(|state| {
        assert_eq!(state.emit("write", json!({}), None), "1");
        Ok(())
    })
    .unwrap();
    insert_host(&mut tx, "after").await;

    // Another connection cannot observe the uncommitted host or board writes.
    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    tx.commit().await.unwrap();

    assert_eq!(
        host_rows(&backend).await,
        vec![
            ("after".to_owned(), "value".to_owned()),
            ("before".to_owned(), "value".to_owned())
        ]
    );
    assert_eq!(board_counts(&backend).await, (1, 1));
    assert_cache_seq(&store, 1).await;

    // The local Store facade shares the same cache and commits through a guard.
    let local = store.local();
    let seq = local
        .transaction(|state| {
            state.emit("write", json!({}), None);
            Ok(state.seq)
        })
        .await
        .unwrap();
    assert_eq!(seq, 2);
    assert_eq!(board_counts(&backend).await, (2, 2));
    let mut tx = store.begin().await.unwrap();
    tx.commands(|state| {
        assert_eq!((state.seq, state.events.len()), (2, 2));
        Ok(())
    })
    .unwrap();
    tx.rollback().await;
}

#[tokio::test]
async fn host_only_commit_does_not_advance_board_revision() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "host").await;
    tx.commit().await.unwrap();

    assert_eq!(
        host_rows(&backend).await,
        vec![("host".to_owned(), "value".to_owned())]
    );
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;

    let mut tx = store.begin().await.unwrap();
    tx.commands(|state| {
        assert_eq!(state.seq, 0);
        Ok(())
    })
    .unwrap();
    tx.rollback().await;
}

#[tokio::test]
async fn command_error_poisons_guard_and_rolls_back_host_and_board() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "pending").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    let err = tx
        .commands(|state| -> Result<()> {
            state.emit("write", json!({}), None);
            Err(Error::new(400, "bad_command", "rejected"))
        })
        .unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (400, "bad_command"));
    let poisoned = tx
        .commands(|state| {
            state.emit("write", json!({}), None);
            Ok(())
        })
        .unwrap_err();
    assert_eq!(poisoned.code, "bad_command");
    let commit = tx.commit().await.unwrap_err();
    assert_eq!(commit.code, "bad_command");

    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;
}

#[tokio::test]
async fn explicit_rollback_and_drop_discard_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());

    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "explicit").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    tx.rollback().await;
    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;

    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "dropped").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    drop(tx);
    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;

    // The guard released its lock and the backend can still commit.
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "after").await;
    tx.commit().await.unwrap();
    assert_eq!(
        host_rows(&backend).await,
        vec![("after".to_owned(), "value".to_owned())]
    );
    assert_eq!(board_counts(&backend).await, (0, 0));
}

#[tokio::test]
async fn panic_in_commands_rolls_back_and_poisons_guard() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "panic").await;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = tx.commands(|state| -> Result<()> {
            state.emit("write", json!({}), None);
            panic!("command panicked");
        });
    }));
    let payload = panicked.unwrap_err();
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"command panicked"));
    let commit = tx.commit().await.unwrap_err();
    assert_eq!((commit.status, commit.code.as_str()), (500, "no_store"));

    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;
}

#[tokio::test]
async fn stage_conflict_does_not_advance_cache() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(
        dir.path(),
        Config {
            conflict_stage: true,
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "conflict").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    let err = tx.commit().await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (409, "revision_conflict"));

    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;
}

#[tokio::test]
async fn commit_failure_does_not_advance_cache_or_leave_partial_state() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(
        dir.path(),
        Config {
            fail_commit: true,
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "failed").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    let err = tx.commit().await.unwrap_err();
    assert_eq!((err.status, err.code.as_str()), (500, "no_store"));

    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;

    // The failed commit only occurs once; the next transaction succeeds and
    // sees the still-unmodified board revision.
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "retry").await;
    tx.commands(|state| {
        assert_eq!(state.seq, 0);
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        host_rows(&backend).await,
        vec![("retry".to_owned(), "value".to_owned())]
    );
    assert_eq!(board_counts(&backend).await, (1, 1));
    assert_cache_seq(&store, 1).await;
}

#[tokio::test]
async fn lost_ack_reloads_committed_result_without_duplicate_events() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "first").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(board_counts(&backend).await, (1, 1));

    backend.lose_ack.store(true, Ordering::SeqCst);
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "ack").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    let lost = tx.commit().await.unwrap_err();
    assert_eq!(lost.code, "no_store");
    // The commit did reach the database even though the caller saw an error.
    assert_eq!(board_counts(&backend).await, (2, 2));
    assert_eq!(
        host_rows(&backend).await,
        vec![
            ("ack".to_owned(), "value".to_owned()),
            ("first".to_owned(), "value".to_owned())
        ]
    );

    // The next transaction reloads the committed result and does not
    // duplicate the event whose acknowledgement was lost.
    assert_cache_seq(&store, 2).await;
    let mut tx = store.begin().await.unwrap();
    tx.commands(|state| {
        assert_eq!((state.seq, state.events.len()), (2, 2));
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(board_counts(&backend).await, (3, 3));
    assert_cache_seq(&store, 3).await;
}

#[tokio::test]
async fn cancelled_commit_rolls_back_host_and_board_changes() {
    let dir = tempfile::tempdir().unwrap();
    let pause = Arc::new(Notify::new());
    let backend = SqliteBackend::open(
        dir.path(),
        Config {
            pause: Some(pause),
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let store = EmbeddedStore::new(backend.clone());
    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "cancelled").await;
    tx.commands(|state| {
        state.emit("write", json!({}), None);
        Ok(())
    })
    .unwrap();
    let timed = tokio::time::timeout(Duration::from_millis(50), tx.commit()).await;
    assert!(timed.is_err(), "commit should still be paused");
    // The timeout dropped the commit future, cancelling the request.

    assert!(host_rows(&backend).await.is_empty());
    assert_eq!(board_counts(&backend).await, (0, 0));
    assert_cache_seq(&store, 0).await;

    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "after-cancel").await;
    tx.commit().await.unwrap();
    assert_eq!(
        host_rows(&backend).await,
        vec![("after-cancel".to_owned(), "value".to_owned())]
    );
    assert_eq!(board_counts(&backend).await, (0, 0));
}

#[tokio::test]
async fn invalid_loaded_storage_is_rejected_without_publishing_cache() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = State::default();
    state.emit("write", json!({}), None);
    let mut event = state.events.remove(0);
    event.id = "2".into();
    event.cursor = "2".into();
    let invalid_snapshot = StoredBoard {
        snapshot: br#"{"seq":1}"#.to_vec(),
        events: vec![(1, serde_json::to_vec(&event).unwrap())],
    };
    let backend = SqliteBackend::open(
        dir.path(),
        Config {
            invalid_load: Some(invalid_snapshot),
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let store = EmbeddedStore::new(backend);
    let err = match store.begin().await {
        Ok(_) => panic!("invalid stored board must not begin"),
        Err(err) => err,
    };
    assert_eq!((err.status, err.code.as_str()), (500, "no_store"));
    assert!(err.message.contains("invalid board event sequence"));
    let err = store.local().transaction(|_| Ok(())).await.unwrap_err();
    assert_eq!(err.code, "no_store");
}

#[tokio::test]
async fn revision_moving_backwards_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(
        dir.path(),
        Config {
            revisions: vec![5, 4, 6, 7],
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let store = EmbeddedStore::new(backend.clone());

    let mut tx = store.begin().await.unwrap();
    insert_host(&mut tx, "first").await;
    tx.commit().await.unwrap();
    assert_eq!(board_counts(&backend).await, (0, 0));

    let err = match store.begin().await {
        Ok(_) => panic!("revision regression must not begin"),
        Err(err) => err,
    };
    assert_eq!((err.status, err.code.as_str()), (500, "no_store"));
    assert!(err.message.contains("board revision moved backwards"));

    // The cache is still usable once the backend revision stops regressing.
    let mut tx = store.begin().await.unwrap();
    tx.commands(|state| {
        assert_eq!(state.seq, 0);
        Ok(())
    })
    .unwrap();
    tx.commit().await.unwrap();
    assert_cache_seq(&store, 0).await;
}

#[tokio::test]
async fn default_backend_attachments_are_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::open(dir.path(), Config::default())
        .await
        .unwrap();
    let local = EmbeddedStore::new(backend).local();
    let put = local.put("a", b"bytes").await.unwrap_err();
    assert_eq!(
        (put.status, put.code.as_str()),
        (501, "attachments_unsupported")
    );
    let get = local.get("a").await.unwrap_err();
    assert_eq!(
        (get.status, get.code.as_str()),
        (501, "attachments_unsupported")
    );
    let invalid = local.put("../a", b"bytes").await.unwrap_err();
    assert_eq!(
        (invalid.status, invalid.code.as_str()),
        (400, "invalid_attachment_id")
    );
}
