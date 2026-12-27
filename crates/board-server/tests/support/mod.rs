#![allow(dead_code)]
//! Shared test backend: a real SQLite board transaction plus instrumented
//! attachment storage.
use board_core::{Error, Result, State};
use board_store::{Backend, BoardTx, ChangeSet, StoredBoard};
use serde_json::json;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
CREATE TABLE IF NOT EXISTS host_items (id TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

fn io(e: impl std::fmt::Display) -> Error {
    Error::new(500, "no_store", e.to_string())
}

#[derive(Clone)]
pub struct Gate {
    arrived: Arc<Notify>,
    release: Arc<Notify>,
}
impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}
impl Gate {
    pub fn new() -> Self {
        Self {
            arrived: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }
    pub async fn hold(&self) {
        self.arrived.notify_one();
        self.release.notified().await;
    }
    pub async fn wait_arrived(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.arrived.notified())
            .await
            .expect("gate was never reached");
    }
    pub fn open(&self) {
        self.release.notify_one();
    }
}

#[derive(Clone, Default)]
pub struct Config {
    pub fail_put: bool,
    pub gate_get: Option<Gate>,
    pub gate_put: Option<Gate>,
    pub initial: Option<State>,
}

#[derive(Clone)]
pub struct SqliteBackend {
    pub pool: SqlitePool,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    puts: Arc<AtomicUsize>,
    gets: Arc<AtomicUsize>,
    fail_put: bool,
    gate_get: Option<Gate>,
    gate_put: Option<Gate>,
}

impl SqliteBackend {
    pub async fn open(dir: &Path, config: Config) -> Result<Self> {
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
        sqlx::raw_sql(SCHEMA).execute(&pool).await.map_err(io)?;
        if let Some(state) = config.initial {
            let body = serde_json::to_vec(&state).map_err(io)?;
            sqlx::query("UPDATE board_state SET body=?1 WHERE id=1")
                .bind(body)
                .execute(&pool)
                .await
                .map_err(io)?;
        }
        Ok(Self {
            pool,
            files: Arc::new(Mutex::new(HashMap::new())),
            puts: Arc::new(AtomicUsize::new(0)),
            gets: Arc::new(AtomicUsize::new(0)),
            fail_put: config.fail_put,
            gate_get: config.gate_get,
            gate_put: config.gate_put,
        })
    }

    pub async fn host_rows(&self) -> Vec<(String, String)> {
        let rows = sqlx::query("SELECT id, value FROM host_items ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .unwrap();
        rows.into_iter()
            .map(|row| (row.get::<String, _>(0), row.get::<String, _>(1)))
            .collect()
    }

    pub async fn revision(&self) -> u64 {
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        u64::try_from(revision).unwrap()
    }

    pub async fn event_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub async fn state(&self) -> State {
        let body: Vec<u8> = sqlx::query_scalar("SELECT body FROM board_state WHERE id=1")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    pub fn puts(&self) -> usize {
        self.puts.load(Ordering::SeqCst)
    }

    pub fn gets(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }

    pub fn stored(&self) -> HashMap<String, Vec<u8>> {
        self.files.lock().unwrap().clone()
    }
}

pub struct SqliteTx {
    tx: Option<Transaction<'static, Sqlite>>,
}

impl Backend for SqliteBackend {
    type Tx = SqliteTx;

    fn begin(&self) -> impl Future<Output = Result<Self::Tx>> + Send {
        let backend = self.clone();
        async move {
            let tx = backend.pool.begin().await.map_err(io)?;
            Ok(SqliteTx { tx: Some(tx) })
        }
    }

    fn put(&self, key: &str, bytes: &[u8]) -> impl Future<Output = Result<()>> + Send {
        let backend = self.clone();
        let key = key.to_owned();
        let bytes = bytes.to_vec();
        async move {
            backend.puts.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &backend.gate_put {
                gate.hold().await;
            }
            if backend.fail_put {
                return Err(Error::new(
                    507,
                    "insufficient_storage",
                    "injected attachment write failure",
                ));
            }
            let mut files = backend.files.lock().unwrap();
            if files.contains_key(&key) {
                return Err(Error::new(
                    409,
                    "attachment_exists",
                    "attachment already exists",
                ));
            }
            files.insert(key, bytes);
            Ok(())
        }
    }

    fn get(&self, key: &str) -> impl Future<Output = Result<Vec<u8>>> + Send {
        let backend = self.clone();
        let key = key.to_owned();
        async move {
            backend.gets.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &backend.gate_get {
                gate.hold().await;
            }
            backend
                .files
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .ok_or_else(|| Error::new(404, "attachment_not_found", "attachment not found"))
        }
    }
}

impl BoardTx for SqliteTx {
    type Host<'a>
        = SqliteConnection
    where
        Self: 'a;

    fn host(&mut self) -> &mut SqliteConnection {
        self.tx.as_mut().expect("transaction already finished")
    }

    async fn revision(&mut self) -> Result<u64> {
        let tx = self.tx.as_mut().expect("transaction already finished");
        let value: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
            .fetch_one(&mut **tx)
            .await
            .map_err(io)?;
        u64::try_from(value).map_err(io)
    }

    async fn load(&mut self) -> Result<StoredBoard> {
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

    async fn stage(&mut self, expected: u64, changes: ChangeSet) -> Result<u64> {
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

    async fn commit(mut self) -> Result<()> {
        let tx = self.tx.take().expect("transaction already finished");
        tx.commit().await.map_err(io)
    }

    async fn rollback(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.rollback().await;
        }
    }
}

pub fn message(channel: &str, text: &str) -> board_core::Request {
    board_core::Request::new("POST", "/messages").with_body(json!({"channel":channel,"text":text}))
}
