//! An authoritative SQLite dataset with a bounded incremental history.
mod snapshot;
pub const DEFAULT_RETENTION: i64 = 4096;

use crate::{Change, Commit, MAX_CHANGES_BYTES, Open, Page, Push, Receipt, Schema, store};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex, Semaphore},
    task::spawn_blocking,
};
use uuid::Uuid;

/// One dataset per file. All holders of its bearer token have read and write access.
#[derive(Clone)]
pub struct Server(Arc<Dataset>);

struct Dataset {
    db: Arc<Mutex<Connection>>,
    permits: Arc<Semaphore>,
    cookie: i64,
    retention: i64,
    name: String,
    epoch: String,
    schema: Schema,
    digest: String,
    bearer: Vec<u8>,
}

impl Server {
    /// Initialize synchronously on a blocking thread. Rotate the token by reopening.
    pub fn open(
        path: impl AsRef<Path>,
        schema: Schema,
        dataset: &str,
        token: &str,
    ) -> Result<Self> {
        Self::with_retention(path, schema, dataset, token, DEFAULT_RETENTION)
    }

    /// Retain this many incremental commits plus one boundary anchor.
    pub fn with_retention(
        path: impl AsRef<Path>,
        schema: Schema,
        dataset: &str,
        token: &str,
        retention: i64,
    ) -> Result<Self> {
        ensure!(retention > 0, "retention must be positive");
        ensure!(
            token.len() >= 16 && token.bytes().all(|b| b.is_ascii_graphic()),
            "expected a bearer token of at least 16 printable ASCII characters without spaces"
        );
        let (mut db, cookie) = store::open(
            path.as_ref(),
            &schema,
            dataset,
            "server",
            "CREATE TABLE IF NOT EXISTS _sync_server(
               singleton INTEGER PRIMARY KEY CHECK(singleton=1), epoch TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS _sync_commits(
               seq INTEGER PRIMARY KEY, anchor TEXT NOT NULL, body TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS _sync_receipts(
               replica TEXT NOT NULL, op TEXT NOT NULL, digest BLOB NOT NULL, receipt TEXT NOT NULL,
               PRIMARY KEY(replica, op)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS _sync_versions(
               tbl TEXT NOT NULL, id TEXT NOT NULL, col TEXT NOT NULL, seq INTEGER NOT NULL,
               PRIMARY KEY(tbl, id, col)
             ) WITHOUT ROWID;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        store::check_version(&tx, cookie)?;
        tx.execute_batch(snapshot::DDL)?;
        // Legacy receipts did not record their base. Keep them until all
        // possible legacy bases have aged out of the window.
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info('_sync_receipts') WHERE name='base'")?
            .exists([])?
        {
            tx.execute_batch(
                "ALTER TABLE _sync_receipts ADD COLUMN base INTEGER NOT NULL DEFAULT 0;",
            )?;
            tx.execute("UPDATE _sync_receipts SET base=?", [head(&tx)?.0])?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS _sync_receipt_expiry ON _sync_receipts(base)",
        )?;
        let cookie = tx.query_row("PRAGMA main.schema_version", [], |r| r.get(0))?;
        compact(&tx, head(&tx)?.0, retention)?;
        tx.execute(
            "INSERT INTO _sync_server VALUES(1, ?) ON CONFLICT DO NOTHING",
            [Uuid::new_v4().to_string()],
        )?;
        let epoch = tx.query_row(
            "SELECT epoch FROM _sync_server WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(Self(Arc::new(Dataset {
            db: Arc::new(Mutex::new(db)),
            permits: Arc::new(Semaphore::new(32)),
            cookie,
            retention,
            name: dataset.to_owned(),
            epoch,
            digest: schema.digest(),
            schema,
            bearer: format!("Bearer {token}").into_bytes(),
        })))
    }

    /// Mount this router behind TLS for non-loopback use.
    pub fn router(self) -> Router {
        let routes = Router::new()
            .route("/open", post(open))
            .route("/push", post(push))
            .route("/changes", get(changes))
            .route("/snapshot", get(snapshot::snapshot))
            .layer(DefaultBodyLimit::max(MAX_CHANGES_BYTES + 2048))
            .route_layer(middleware::from_fn_with_state(self.clone(), authorize))
            .with_state(self.clone());
        Router::new().nest(&format!("/v1/datasets/{}", self.0.name), routes)
    }

    async fn run<T: Send + 'static>(
        self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T, StatusCode> {
        // Bound waiters even when clients time out while their write still runs.
        let permit = self
            .0
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        // Queue asynchronously. Only the active job needs a blocking thread.
        let mut db = self.0.db.clone().lock_owned().await;
        spawn_blocking(move || {
            let _permit = permit;
            store::check_version(&db, self.0.cookie)?;
            work(&mut db)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }
}

async fn authorize(
    State(s): State<Server>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mut values = req.headers().get_all(AUTHORIZATION).iter();
    let valid = values
        .next()
        .is_some_and(|v| bool::from(v.as_bytes().ct_eq(&s.0.bearer)));
    if !valid || values.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}

fn head(db: &Connection) -> Result<(i64, String)> {
    Ok(db
        .query_row(
            "SELECT seq,anchor FROM _sync_commits ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default())
}

// Restoring an old backup can reuse sequence numbers within one epoch.
// Every committed position carries its own fresh identity, even on replay.
fn anchor_at(db: &Connection, seq: i64) -> Result<String> {
    if seq == 0 {
        return Ok(String::new());
    }
    Ok(
        db.query_row("SELECT anchor FROM _sync_commits WHERE seq=?", [seq], |r| {
            r.get(0)
        })?,
    )
}

// Sequence zero is only a valid base while the entire prefix is retained.
// A larger retention setting after restart cannot resurrect a discarded prefix.
fn floor(db: &Connection) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT CASE WHEN body='' THEN seq ELSE 0 END FROM _sync_commits ORDER BY seq LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn compact(db: &Connection, head: i64, retention: i64) -> Result<()> {
    let cutoff = head - retention;
    if cutoff <= 0 {
        return Ok(());
    }
    // The empty body marks a boundary, including at sequence one.
    db.execute("DELETE FROM _sync_commits WHERE seq<?", [cutoff])?;
    db.execute(
        "UPDATE _sync_commits SET body='' WHERE seq=? AND body<>''",
        [cutoff],
    )?;
    db.execute("DELETE FROM _sync_versions WHERE seq<=?", [cutoff])?;
    db.execute("DELETE FROM _sync_receipts WHERE base<?", [cutoff])?;
    if db.execute("DELETE FROM _sync_pin WHERE seq<?", [cutoff])? > 0 {
        db.execute("DELETE FROM _sync_shadow", [])?;
    }
    Ok(())
}

async fn open(State(s): State<Server>) -> Result<impl axum::response::IntoResponse, StatusCode> {
    let ((head, anchor), floor) = s
        .clone()
        .run(|db| {
            let tx = db.transaction()?;
            Ok((head(&tx)?, floor(&tx)?))
        })
        .await?;
    Ok((
        [("x-sync-floor", floor.to_string())],
        Json(Open {
            epoch: s.0.epoch.clone(),
            schema: s.0.digest.clone(),
            head,
            anchor,
        }),
    ))
}

async fn push(State(s): State<Server>, Json(p): Json<Push>) -> Result<Json<Receipt>, StatusCode> {
    if p.epoch != s.0.epoch || p.schema != s.0.digest {
        return Err(StatusCode::CONFLICT);
    }
    let canonical_uuid = |id: &str| Uuid::try_parse(id).is_ok_and(|uuid| uuid.to_string() == id);
    if p.base < 0
        || !canonical_uuid(&p.replica)
        || !canonical_uuid(&p.op)
        || s.0.schema.check(&p.changes).is_err()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let shared = s.0.clone();
    s.run(move |db| submit(db, &shared, p))
        .await?
        .map(Json)
        .ok_or(StatusCode::CONFLICT)
}

// None indicates an invalid request (changed operation or impossible base).
// Application conflicts are durable receipts, even if a later write restores the value.
fn submit(db: &mut Connection, server: &Dataset, p: Push) -> Result<Option<Receipt>> {
    let digest = Sha256::digest(serde_json::to_vec(&p)?);
    let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    store::check_version(&tx, server.cookie)?;
    let (through, _) = head(&tx)?;
    if p.base < floor(&tx)? || p.base > through || p.anchor != anchor_at(&tx, p.base)? {
        return Ok(None);
    }
    let existing = tx
        .query_row(
            "SELECT digest,receipt FROM _sync_receipts WHERE replica=? AND op=?",
            (&p.replica, &p.op),
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((saved, receipt)) = existing {
        return if saved[..] == digest[..] {
            Ok(Some(serde_json::from_str(&receipt)?))
        } else {
            Ok(None)
        };
    }
    let seq = through.checked_add(1).context("sequence exhausted")?;
    let mut receipt = Receipt {
        op: p.op.clone(),
        seq: None,
        conflict: None,
    };
    snapshot::expire(&tx)?;
    let pinned = tx.prepare_cached("SELECT 1 FROM _sync_pin")?.exists([])?;
    let data = tx.savepoint()?;
    for change in &p.changes {
        if pinned {
            snapshot::preserve(&data, &server.schema, change)?;
        }
        if !apply(&data, change, p.base, seq)? {
            receipt.conflict = Some(format!(
                "concurrent change or preimage mismatch in {}:{}",
                change.table, change.id
            ));
            break;
        }
    }
    if receipt.conflict.is_some() {
        data.finish()?; // Roll back all previous rows and clocks in this batch.
    } else {
        data.commit()?;
        let commit = Commit {
            seq,
            replica: p.replica.clone(),
            op: p.op.clone(),
            changes: p.changes,
        };
        tx.execute(
            "INSERT INTO _sync_commits(seq,anchor,body) VALUES (?,?,?)",
            (
                seq,
                Uuid::new_v4().to_string(),
                serde_json::to_string(&commit)?,
            ),
        )?;
        receipt.seq = Some(seq);
    }
    tx.execute(
        "INSERT INTO _sync_receipts VALUES (?,?,?,?,?)",
        params![
            p.replica,
            p.op,
            &digest[..],
            serde_json::to_string(&receipt)?,
            p.base
        ],
    )?;
    if receipt.seq.is_some() {
        compact(&tx, seq, server.retention)?;
    }
    tx.commit()?;
    Ok(Some(receipt))
}

// The empty column marks an insert or delete, including a tombstone after deletion.
// Every patch checks that clock and the columns it writes. This catches ABA even
// when the current preimage matches and allows disjoint edits on one row.
fn apply(db: &Connection, c: &Change, base: i64, seq: i64) -> Result<bool> {
    let patch = match (&c.before, &c.after) {
        (Some(_), Some(after)) => Some(after),
        _ => None,
    };
    let mut clocks =
        db.prepare_cached("SELECT col FROM _sync_versions WHERE tbl=? AND id=? AND seq>?")?;
    let mut newer = clocks.query((&c.table, &c.id, base))?;
    while let Some(row) = newer.next()? {
        let col = row.get_ref(0)?.as_str()?;
        if col.is_empty() || patch.is_none_or(|fields| fields.contains_key(col)) {
            return Ok(false);
        }
    }
    if !store::apply(db, c)? {
        return Ok(false);
    }
    let mut stamp = db.prepare_cached(
        "INSERT INTO _sync_versions VALUES(?,?,?,?)
         ON CONFLICT(tbl,id,col) DO UPDATE SET seq=excluded.seq",
    )?;
    if let Some(fields) = patch {
        for col in fields.keys() {
            stamp.execute((&c.table, &c.id, col, seq))?;
        }
    } else {
        stamp.execute((&c.table, &c.id, "", seq))?;
    }
    Ok(true)
}

#[derive(Deserialize)]
struct Range {
    epoch: String,
    after: i64,
    through: i64,
}

async fn changes(
    State(s): State<Server>,
    Query(range): Query<Range>,
) -> Result<Json<Page>, StatusCode> {
    if range.epoch != s.0.epoch {
        return Err(StatusCode::CONFLICT);
    }
    s.run(move |db| {
        let tx = db.transaction()?;
        page(&tx, range)
    })
    .await?
    .map(Json)
    .ok_or(StatusCode::BAD_REQUEST)
}

fn page(db: &Connection, range: Range) -> Result<Option<Page>> {
    if range.after < floor(db)? || range.after > range.through || range.through > head(db)?.0 {
        return Ok(None);
    }
    let previous = anchor_at(db, range.after)?;
    let mut anchor = previous.clone();
    let mut query = db.prepare_cached(
        "SELECT body,anchor FROM _sync_commits WHERE seq>? AND seq<=? ORDER BY seq LIMIT 32",
    )?;
    let mut rows = query.query((range.after, range.through))?;
    let mut commits = Vec::new();
    let mut bytes = 1024; // Reserve space for page metadata and separators.
    while let Some(row) = rows.next()? {
        let body = row.get_ref(0)?.as_str()?;
        bytes += body.len();
        if bytes > 1024 * 1024 && !commits.is_empty() {
            break;
        }
        commits.push(serde_json::from_str(body)?);
        anchor = row.get(1)?;
    }
    Ok(Some(Page {
        epoch: range.epoch,
        through: range.through,
        previous,
        anchor,
        commits,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Row;

    fn server(path: &Path) -> Result<Server> {
        Server::open(path, Schema::notes(), "notes", "only-for-test-fixtures")
    }

    fn insert(id: &str) -> Change {
        Change {
            table: "notes".into(),
            id: id.into(),
            before: None,
            after: Some(Row::from([
                ("title".into(), Some("A".into())),
                ("body".into(), Some("text".into())),
                ("color".into(), Some("blue".into())),
            ])),
        }
    }

    fn patch(field: &str, before: &str, after: &str) -> Change {
        Change {
            table: "notes".into(),
            id: "n".into(),
            before: Some(Row::from([(field.into(), Some(before.into()))])),
            after: Some(Row::from([(field.into(), Some(after.into()))])),
        }
    }

    fn operation(s: &Server, db: &Connection, base: i64, changes: Vec<Change>) -> Push {
        Push {
            epoch: s.0.epoch.clone(),
            schema: s.0.digest.clone(),
            replica: Uuid::new_v4().to_string(),
            op: Uuid::new_v4().to_string(),
            base,
            anchor: anchor_at(db, base).unwrap(),
            changes,
        }
    }

    #[test]
    fn failed_receipt_rolls_back_the_log_data_and_clocks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("server.sqlite");
        let s = server(&path)?;
        let mut db = s.0.db.try_lock().unwrap();
        let p = operation(&s, &db, 0, vec![insert("n")]);
        db.execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON _sync_receipts
             BEGIN SELECT RAISE(ABORT, 'simulated storage failure'); END;",
        )?;
        assert!(submit(&mut db, &s.0, p.clone()).is_err());
        assert_eq!(head(&db)?.0, 0);
        db.execute_batch("DROP TRIGGER fail")?;
        let receipt = submit(&mut db, &s.0, p.clone())?.unwrap();
        assert_eq!(receipt.seq, Some(1));
        drop(db);
        drop(s);

        let reopened = server(&path)?;
        assert_eq!(reopened.0.epoch, p.epoch);
        let mut db = reopened.0.db.try_lock().unwrap();
        assert_eq!(submit(&mut db, &reopened.0, p.clone())?, Some(receipt));
        let mut tampered = p;
        tampered.changes[0].id = "other".into();
        assert!(submit(&mut db, &reopened.0, tampered)?.is_none());
        assert_eq!(head(&db)?.0, 1);
        Ok(())
    }

    #[test]
    fn changed_history_or_schema_stops_a_push_before_any_receipt() -> Result<()> {
        let s = server(Path::new(":memory:"))?;
        let mut db = s.0.db.try_lock().unwrap();
        let first = operation(&s, &db, 0, vec![insert("one")]);
        assert_eq!(submit(&mut db, &s.0, first)?.unwrap().seq, Some(1));
        let valid = operation(&s, &db, 1, vec![insert("two")]);
        let mut diverged = valid.clone();
        diverged.anchor = Uuid::new_v4().to_string();
        assert!(submit(&mut db, &s.0, diverged)?.is_none());
        let page = page(
            &db,
            Range {
                epoch: s.0.epoch.clone(),
                after: 1,
                through: 1,
            },
        )?
        .unwrap();
        assert!(page.commits.is_empty());
        assert_eq!(page.previous, valid.anchor);
        assert_eq!(page.anchor, valid.anchor);
        db.execute_batch("CREATE INDEX drift ON notes(color)")?;
        assert!(submit(&mut db, &s.0, valid).is_err());
        assert_eq!(head(&db)?.0, 1);
        let count: i64 = db.query_row("SELECT count(*) FROM _sync_receipts", [], |r| r.get(0))?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn aba_delete_and_recreate_preserve_disjoint_merges_and_atomic_rejection() -> Result<()> {
        let s = server(Path::new(":memory:"))?;
        let mut db = s.0.db.try_lock().unwrap();
        let mut push = |base, change| -> Result<Option<i64>> {
            let op = operation(&s, &db, base, vec![change]);
            Ok(submit(&mut db, &s.0, op)?.unwrap().seq)
        };
        assert_eq!(push(0, insert("n"))?, Some(1));
        assert_eq!(push(1, patch("title", "A", "B"))?, Some(2));
        assert_eq!(push(2, patch("title", "B", "A"))?, Some(3));
        assert_eq!(push(1, patch("title", "A", "C"))?, None);
        assert_eq!(push(1, insert("n").inverse())?, None);
        assert_eq!(push(1, patch("body", "text", "revised"))?, Some(4));
        assert_eq!(push(4, patch("body", "revised", "text"))?, Some(5));
        assert_eq!(push(5, insert("n").inverse())?, Some(6));
        assert_eq!(push(0, insert("n"))?, None);
        assert_eq!(push(6, insert("n"))?, Some(7));

        let stale = operation(
            &s,
            &db,
            5,
            vec![insert("new"), patch("color", "blue", "red")],
        );
        let conflict = submit(&mut db, &s.0, stale.clone())?.unwrap();
        assert!(conflict.conflict.is_some());
        // A partial rollback would leave the first insert or its clock behind.
        let fresh = operation(&s, &db, 7, vec![insert("new")]);
        assert_eq!(submit(&mut db, &s.0, fresh)?.unwrap().seq, Some(8));
        assert_eq!(submit(&mut db, &s.0, stale)?, Some(conflict));
        assert_eq!(head(&db)?.0, 8);
        Ok(())
    }

    #[test]
    fn compaction_keeps_boundary_aba_guards_and_expires_tombstones() -> Result<()> {
        let s = Server::with_retention(
            ":memory:",
            Schema::notes(),
            "notes",
            "only-for-test-fixtures",
            2,
        )?;
        let mut db = s.0.db.try_lock().unwrap();
        let first = operation(&s, &db, 0, vec![insert("n")]);
        submit(&mut db, &s.0, first.clone())?;
        let stale = operation(&s, &db, 1, vec![patch("title", "A", "new")]);
        for (base, change) in [(1, patch("title", "A", "B")), (2, patch("title", "B", "A"))] {
            let p = operation(&s, &db, base, vec![change]);
            submit(&mut db, &s.0, p)?;
        }
        assert_eq!(floor(&db)?, 1);
        assert!(submit(&mut db, &s.0, first)?.is_none());
        assert!(submit(&mut db, &s.0, stale)?.unwrap().conflict.is_some());
        let delete = operation(&s, &db, 3, vec![insert("n").inverse()]);
        submit(&mut db, &s.0, delete)?;
        for base in 4..=5 {
            let p = operation(&s, &db, base, vec![insert(&base.to_string())]);
            submit(&mut db, &s.0, p)?;
        }
        assert_eq!(floor(&db)?, 4);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM _sync_versions WHERE id='n'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let fresh = operation(&s, &db, 4, vec![insert("n")]);
        assert_eq!(submit(&mut db, &s.0, fresh)?.unwrap().seq, Some(7));
        Ok(())
    }
}
