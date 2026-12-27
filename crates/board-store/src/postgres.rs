use super::{
    Apply, BoxFuture, Cached, Candidate, ChangeSet, Driver, State, attachment_exists,
    attachment_not_found, decode_snapshot, io, merge_refresh, preserve_typing, revision_conflict,
};
use board_core::Result;
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::str::FromStr;
use std::time::Duration;
use tokio::sync::Mutex;

const POSTGRES: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INT PRIMARY KEY, revision BIGINT NOT NULL, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq BIGINT PRIMARY KEY, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_files (id TEXT PRIMARY KEY, body BYTEA NOT NULL);
INSERT INTO board_state VALUES (1,0,'{}') ON CONFLICT DO NOTHING;
"#;

pub(super) struct PgStore {
    pool: PgPool,
    cache: Mutex<Cached>,
}

impl PgStore {
    pub(super) async fn open(url: &str) -> Result<Self> {
        let options = PgConnectOptions::from_str(url).map_err(io)?;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .map_err(io)?;
        init_schema(&pool).await?;
        Ok(Self {
            pool,
            cache: Mutex::new(Cached::default()),
        })
    }
}

impl Driver for PgStore {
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
            let Cached { state, revision } = &mut *guard;
            let mut tx = self.pool.begin().await.map_err(io)?;
            let mut candidate = Candidate::new(state);
            let worked: Result<(u64, Option<u64>)> = async {
                let current = locked_revision(&mut tx).await?;
                if *revision != Some(current) {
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
            *revision = Some(updated.unwrap_or(current));
            Ok(())
        })
    }

    fn put<'a>(&'a self, key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match sqlx::query("INSERT INTO board_files (id, body) VALUES ($1, $2)")
                .bind(key)
                .bind(bytes)
                .execute(&self.pool)
                .await
            {
                Ok(_) => Ok(()),
                Err(err)
                    if err
                        .as_database_error()
                        .is_some_and(|db| db.is_unique_violation()) =>
                {
                    Err(attachment_exists())
                }
                Err(err) => Err(io(err)),
            }
        })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let body: Option<Vec<u8>> =
                sqlx::query_scalar("SELECT body FROM board_files WHERE id=$1")
                    .bind(key)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(io)?;
            body.ok_or_else(attachment_not_found)
        })
    }
}

async fn init_schema(pool: &PgPool) -> Result<()> {
    let mut tx = pool.begin().await.map_err(io)?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('rs-board:setup'), hashtext(current_schema()))",
    )
    .execute(&mut *tx)
    .await
    .map_err(io)?;
    sqlx::raw_sql(POSTGRES)
        .execute(&mut *tx)
        .await
        .map_err(io)?;
    tx.commit().await.map_err(io)
}

async fn locked_revision(tx: &mut Transaction<'static, Postgres>) -> Result<u64> {
    let value: i64 = sqlx::query_scalar("SELECT revision FROM board_state WHERE id=1 FOR UPDATE")
        .fetch_one(&mut **tx)
        .await
        .map_err(io)?;
    u64::try_from(value).map_err(io)
}

fn row_pair(row: &sqlx::postgres::PgRow) -> Result<(u64, Vec<u8>)> {
    let seq: i64 = row.try_get(0).map_err(io)?;
    let body: Value = row.try_get(1).map_err(io)?;
    Ok((
        u64::try_from(seq).map_err(io)?,
        serde_json::to_vec(&body).map_err(io)?,
    ))
}

async fn load_snapshot(conn: &mut PgConnection) -> Result<State> {
    let snapshot: Value = sqlx::query_scalar("SELECT body FROM board_state WHERE id=1")
        .fetch_one(&mut *conn)
        .await
        .map_err(io)?;
    let bytes = serde_json::to_vec(&snapshot).map_err(io)?;
    decode_snapshot(&bytes)
}

async fn refresh_from_db(conn: &mut PgConnection, state: &mut State) -> Result<()> {
    let mut next = load_snapshot(conn).await?;
    preserve_typing(state, &mut next);
    let cached = i64::try_from(state.seq).map_err(io)?;
    let rows = sqlx::query("SELECT seq, body FROM board_events WHERE seq > $1 ORDER BY seq")
        .bind(cached)
        .fetch_all(&mut *conn)
        .await
        .map_err(io)?;
    let mut suffix = Vec::with_capacity(rows.len());
    for row in rows {
        let (seq, body) = row_pair(&row)?;
        suffix.push((seq, serde_json::from_slice(&body).map_err(io)?));
    }
    merge_refresh(state, next, suffix)
}

async fn stage(conn: &mut PgConnection, expected: u64, changes: &ChangeSet) -> Result<u64> {
    let expected_i64 = i64::try_from(expected).map_err(io)?;
    let snapshot: Value = serde_json::from_slice(&changes.snapshot).map_err(io)?;
    let updated = sqlx::query(
        "UPDATE board_state SET revision=revision+1, body=$1 WHERE id=1 AND revision=$2",
    )
    .bind(snapshot)
    .bind(expected_i64)
    .execute(&mut *conn)
    .await
    .map_err(io)?;
    if updated.rows_affected() != 1 {
        return Err(revision_conflict());
    }
    for (seq, body) in &changes.events {
        let seq = i64::try_from(*seq).map_err(io)?;
        let event: Value = serde_json::from_slice(body).map_err(io)?;
        sqlx::query("INSERT INTO board_events (seq, body) VALUES ($1, $2)")
            .bind(seq)
            .bind(event)
            .execute(&mut *conn)
            .await
            .map_err(io)?;
    }
    expected
        .checked_add(1)
        .ok_or_else(|| io("board revision overflow"))
}
