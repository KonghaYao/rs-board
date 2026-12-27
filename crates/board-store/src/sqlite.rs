use super::files;
use super::{
    Apply, BoxFuture, Cached, Candidate, ChangeSet, Driver, State, decode_snapshot, io,
    merge_refresh, preserve_typing, revision_conflict,
};
use board_core::Result;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::Mutex;

const SQLITE: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
"#;

const RETRY_MS: [u64; 7] = [5, 10, 20, 40, 80, 160, 320];

pub(super) struct SqliteStore {
    pool: SqlitePool,
    files: PathBuf,
    cache: Mutex<Cached>,
}

impl SqliteStore {
    pub(super) async fn open(dir: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(dir).await.map_err(io)?;
        let pool = open_pool(&dir.join("local.db")).await?;
        init_schema(&pool).await?;
        Ok(Self {
            pool,
            files: dir.join("local/board/attachments"),
            cache: Mutex::new(Cached::default()),
        })
    }
}

impl Driver for SqliteStore {
    fn cache_matches<'a>(
        &'a self,
        check: &'a (dyn Fn(&State) -> bool + Send + Sync),
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let cache = self.cache.lock().await;
            let Some(cached) = cache.revision else {
                return Ok(false);
            };
            let value: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
                .fetch_one(&self.pool)
                .await
                .map_err(io)?;
            let current = u64::try_from(value).map_err(io)?;
            Ok(current == cached && check(&cache.state))
        })
    }

    fn apply<'a>(&'a self, apply: Apply<'a>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut guard = self.cache.lock().await;
            let cached = &mut *guard;
            let mut tx = begin_immediate(&self.pool).await?;
            let mut candidate = Candidate::new(&mut cached.state);
            let worked: Result<(u64, Option<u64>)> = async {
                let current = revision(&mut tx).await?;
                if cached.revision != Some(current) {
                    refresh_from_db(&mut tx, &mut candidate.next).await?;
                    candidate.refreshed()?;
                }
                apply(&mut candidate.next)?;
                let changes = candidate.changes()?;
                let updated = match changes {
                    Some(changes) => Some(stage(&mut tx, current, &changes).await?),
                    None => None,
                };
                Ok((current, updated))
            }
            .await;
            let (current, updated) = match worked {
                Ok(value) => value,
                Err(err) => {
                    let _ = tx.rollback().await;
                    return Err(err);
                }
            };
            if let Err(err) = tx.commit().await {
                return Err(io(err));
            }
            candidate.publish();
            cached.revision = Some(updated.unwrap_or(current));
            Ok(())
        })
    }

    fn put<'a>(&'a self, key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, ()> {
        Box::pin(async move { files::put(&self.files, key, bytes).await })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Vec<u8>> {
        Box::pin(async move { files::get(&self.files, key).await })
    }
}

fn is_busy(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db| db.code())
        .and_then(|code| code.parse::<i64>().ok())
        .is_some_and(|code| matches!(code & 0xff, 5 | 6))
}

async fn open_pool(path: &Path) -> Result<SqlitePool> {
    let mut delays = RETRY_MS.into_iter();
    loop {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5));
        match SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
        {
            Ok(pool) => return Ok(pool),
            Err(err) if is_busy(&err) => match delays.next() {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => return Err(io(err)),
            },
            Err(err) => return Err(io(err)),
        }
    }
}

async fn init_schema(pool: &SqlitePool) -> Result<()> {
    let mut delays = RETRY_MS.into_iter();
    loop {
        match init_schema_once(pool).await {
            Ok(()) => return Ok(()),
            Err(err) if is_busy(&err) => match delays.next() {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => return Err(io(err)),
            },
            Err(err) => return Err(io(err)),
        }
    }
}

async fn init_schema_once(pool: &SqlitePool) -> std::result::Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(SQLITE).execute(&mut *tx).await?;
    tx.commit().await
}

async fn begin_immediate(pool: &SqlitePool) -> Result<Transaction<'static, Sqlite>> {
    let mut delays = RETRY_MS.into_iter();
    loop {
        match pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => return Ok(tx),
            Err(err) if is_busy(&err) => match delays.next() {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => return Err(io(err)),
            },
            Err(err) => return Err(io(err)),
        }
    }
}

async fn revision(conn: &mut SqliteConnection) -> Result<u64> {
    let value: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
        .fetch_one(&mut *conn)
        .await
        .map_err(io)?;
    u64::try_from(value).map_err(io)
}

async fn refresh_from_db(conn: &mut SqliteConnection, state: &mut State) -> Result<()> {
    let body: Vec<u8> = sqlx::query_scalar("SELECT body FROM board_state WHERE id=1")
        .fetch_one(&mut *conn)
        .await
        .map_err(io)?;
    let mut next = decode_snapshot(&body)?;
    preserve_typing(state, &mut next);
    let cached = i64::try_from(state.seq).map_err(io)?;
    let rows = sqlx::query("SELECT seq, body FROM board_events WHERE seq > ?1 ORDER BY seq")
        .bind(cached)
        .fetch_all(&mut *conn)
        .await
        .map_err(io)?;
    let mut suffix = Vec::with_capacity(rows.len());
    for row in rows {
        let seq: i64 = row.try_get(0).map_err(io)?;
        let body: Vec<u8> = row.try_get(1).map_err(io)?;
        let event = serde_json::from_slice(&body).map_err(io)?;
        suffix.push((u64::try_from(seq).map_err(io)?, event));
    }
    merge_refresh(state, next, suffix)
}

async fn stage(conn: &mut SqliteConnection, expected: u64, changes: &ChangeSet) -> Result<u64> {
    let expected_i64 = i64::try_from(expected).map_err(io)?;
    let updated = sqlx::query(
        "UPDATE board_state SET revision=revision+1, body=?1 WHERE id=1 AND revision=?2",
    )
    .bind(changes.snapshot.as_slice())
    .bind(expected_i64)
    .execute(&mut *conn)
    .await
    .map_err(io)?;
    if updated.rows_affected() != 1 {
        return Err(revision_conflict());
    }
    for (seq, body) in &changes.events {
        let seq = i64::try_from(*seq).map_err(io)?;
        sqlx::query("INSERT INTO board_events (seq, body) VALUES (?1, ?2)")
            .bind(seq)
            .bind(body.as_slice())
            .execute(&mut *conn)
            .await
            .map_err(io)?;
    }
    expected
        .checked_add(1)
        .ok_or_else(|| io("board revision overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex as TokioMutex;

    fn test_options(path: &Path) -> SqliteConnectOptions {
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::ZERO)
    }

    #[tokio::test]
    async fn init_schema_retries_busy_begin() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("local.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(test_options(&db))
            .await
            .unwrap();
        let blocker = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(test_options(&db))
            .await
            .unwrap();
        let lock = blocker.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            lock.rollback().await.unwrap();
        });
        init_schema(&pool).await.unwrap();
        release.await.unwrap();
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='board_state'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(exists, 1);
    }

    #[tokio::test]
    async fn apply_retries_only_begin_and_runs_closure_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("local.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(test_options(&db))
            .await
            .unwrap();
        init_schema(&pool).await.unwrap();
        let store = SqliteStore {
            pool,
            files: dir.path().join("local/board/attachments"),
            cache: TokioMutex::new(Cached::default()),
        };
        let blocker = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(test_options(&db))
            .await
            .unwrap();
        let lock = blocker.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            lock.rollback().await.unwrap();
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        store
            .apply(Box::new(move |state| {
                counted.fetch_add(1, Ordering::SeqCst);
                state.emit("write", serde_json::json!({}), None);
                Ok(())
            }))
            .await
            .unwrap();
        release.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn sqlite_pragmas_and_cas() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(dir.path()).await.unwrap();

        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(journal.to_lowercase(), "wal");
        let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(synchronous, 1);
        let busy: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(busy, 5000);

        let changes = ChangeSet {
            snapshot: b"{\"seq\":1}".to_vec(),
            events: vec![(1, b"event".to_vec())],
        };
        let mut tx = begin_immediate(&store.pool).await.unwrap();
        let err = stage(&mut tx, 7, &changes).await.unwrap_err();
        assert_eq!(err.code, "revision_conflict");
        assert_eq!(err.status, 409);
        tx.rollback().await.unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        let rev: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rev, 0);

        let mut tx = begin_immediate(&store.pool).await.unwrap();
        assert_eq!(stage(&mut tx, 0, &changes).await.unwrap(), 1);
        tx.commit().await.unwrap();
        let rev: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rev, 1);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn busy_classification_accepts_base_and_extended_codes() {
        // Extended SQLITE_BUSY/LOCKED codes share the low byte with 5/6.
        for code in [5_i64, 6, 261, 262, 517, 773] {
            assert!(matches!(code & 0xff, 5 | 6));
        }
        assert!(!matches!(1_i64 & 0xff, 5 | 6));
    }
}
