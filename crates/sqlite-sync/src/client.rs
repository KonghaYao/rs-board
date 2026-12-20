//! A single-dataset replica. The application reads its own SQLite tables, and
//! sends all shared writes through [Client::write].
use crate::{Change, Commit, MAX_CHANGES_BYTES, Open, Page, Push, Receipt, Schema, store};
use anyhow::{Context, Result, ensure};
use reqwest::{RequestBuilder, Url};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate};
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::HashMap, path::Path, time::Duration};
use uuid::Uuid;

pub struct Client {
    db: Connection,
    cookie: i64,
    schema: Schema,
    dataset: String,
    replica: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Cursor {
    seq: i64,
    anchor: String,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub cursor: i64,
    pub pending: usize,
    pub conflicts: usize,
}

#[derive(Debug, Serialize)]
pub struct Conflict {
    pub op: String,
    pub reason: String,
    pub changes: Vec<Change>,
}

impl Client {
    pub fn open(path: impl AsRef<Path>, schema: Schema, dataset: &str) -> Result<Self> {
        let (mut db, cookie) = store::open(
            path.as_ref(),
            &schema,
            dataset,
            "client",
            "CREATE TABLE IF NOT EXISTS _sync_client(
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                replica TEXT NOT NULL, epoch TEXT, cursor INTEGER NOT NULL, anchor TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS _sync_outbox(
                serial INTEGER PRIMARY KEY, op TEXT UNIQUE NOT NULL, changes TEXT NOT NULL,
                frozen TEXT, reason TEXT, CHECK(frozen IS NULL OR reason IS NULL)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS _sync_single_flight ON _sync_outbox((1))
                WHERE frozen IS NOT NULL;
            CREATE TEMP TABLE _sync_stage(page TEXT NOT NULL);",
        )?;
        let tx = db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, cookie)?;
        tx.execute(
            "INSERT OR IGNORE INTO _sync_client VALUES(1,?1,NULL,0,'')",
            [Uuid::new_v4().to_string()],
        )?;
        let replica = tx.query_row("SELECT replica FROM _sync_client", [], |r| r.get(0))?;
        tx.commit()?;
        Ok(Self {
            db,
            cookie,
            schema,
            dataset: dataset.into(),
            replica,
        })
    }

    /// Commit a local edit and enqueue its net changes atomically. Returns None
    /// for an edit without shared changes. The closure must not escape the transaction.
    pub fn write(&mut self, f: impl FnOnce(&Connection) -> Result<()>) -> Result<Option<String>> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        let changes = store::capture(&tx, &self.schema, f)?;
        let op = if changes.is_empty() {
            None
        } else {
            let op = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO _sync_outbox(op,changes) VALUES(?1,?2)",
                (&op, serde_json::to_string(&changes)?),
            )?;
            Some(op)
        };
        tx.commit()?;
        Ok(op)
    }

    pub fn status(&self) -> Result<Status> {
        Ok(self.db.query_row(
            "SELECT cursor, (SELECT count(*) FROM _sync_outbox WHERE reason IS NULL),
                (SELECT count(*) FROM _sync_outbox WHERE reason IS NOT NULL) FROM _sync_client",
            [],
            |r| {
                Ok(Status {
                    cursor: r.get(0)?,
                    pending: r.get(1)?,
                    conflicts: r.get(2)?,
                })
            },
        )?)
    }

    pub fn conflicts(&self) -> Result<Vec<Conflict>> {
        let mut stmt = self.db.prepare(
            "SELECT op,reason,changes FROM _sync_outbox WHERE reason IS NOT NULL ORDER BY serial",
        )?;
        let mut rows = stmt.query([])?;
        let mut conflicts = vec![];
        while let Some(row) = rows.next()? {
            conflicts.push(Conflict {
                op: row.get(0)?,
                reason: row.get(1)?,
                changes: serde_json::from_str(&row.get::<_, String>(2)?)?,
            });
        }
        Ok(conflicts)
    }

    /// Forget a quarantined draft. To resolve it with a new edit, use write().
    pub fn dismiss(&mut self, op: &str) -> Result<()> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        ensure!(
            tx.execute(
                "DELETE FROM _sync_outbox WHERE op=?1 AND reason IS NOT NULL",
                [op],
            )? == 1,
            "unknown conflict"
        );
        tx.commit()?;
        Ok(())
    }

    /// Sync a bounded round. On transport failure, call again with the same
    /// server. Even a successful push stays pending until its exact commit lands.
    pub async fn sync(&mut self, base_url: &str, token: &str) -> Result<Status> {
        let remote = Remote::new(base_url, &self.dataset, token)?;
        let budget = self.status()?.pending.max(1);
        let mut open = remote.open().await?;
        ensure!(
            open.schema == self.schema.digest(),
            "remote schema mismatch"
        );
        for _ in 0..budget {
            let (cursor, frozen) = self.freeze(&open)?;
            let result = match frozen {
                None => Outcome::Pull,
                Some(body) => {
                    let push: Push = serde_json::from_str(&body)?;
                    let receipt = remote.push(body).await?;
                    ensure!(receipt.op == push.op, "wrong receipt operation");
                    match (receipt.seq, receipt.conflict) {
                        (Some(seq), None) if seq > cursor.seq => Outcome::Accepted(push, seq),
                        (None, Some(reason)) if !reason.is_empty() => {
                            // A competing edit could have landed since /open.
                            let latest = remote.open().await?;
                            ensure!(
                                latest.epoch == open.epoch
                                    && latest.schema == open.schema
                                    && (latest.head > open.head || latest == open),
                                "remote changed during push"
                            );
                            open = latest;
                            Outcome::Rejected(push, reason)
                        }
                        _ => anyhow::bail!("invalid receipt"),
                    }
                }
            };
            if cursor.seq == open.head && matches!(result, Outcome::Pull) {
                break;
            }
            remote
                .stage(&mut self.db, &self.schema, &cursor, &mut open, &result)
                .await?;
            self.integrate(&cursor, &open, &result)?;
            if !matches!(result, Outcome::Accepted(..)) {
                break;
            }
        }
        self.status()
    }

    // Only the queue head can be in flight. Persist its exact request before I/O.
    fn freeze(&mut self, open: &Open) -> Result<(Cursor, Option<String>)> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        let (cursor, epoch): (Cursor, Option<String>) =
            tx.query_row("SELECT cursor,anchor,epoch FROM _sync_client", [], |r| {
                Ok((
                    Cursor {
                        seq: r.get(0)?,
                        anchor: r.get(1)?,
                    },
                    r.get(2)?,
                ))
            })?;
        ensure!(open.head >= cursor.seq, "remote history regressed");
        ensure!(
            open.head != cursor.seq || open.anchor == cursor.anchor,
            "remote history diverged"
        );
        if let Some(epoch) = epoch {
            ensure!(epoch == open.epoch, "remote epoch mismatch");
        } else {
            tx.execute("UPDATE _sync_client SET epoch=?1", [&open.epoch])?;
        }
        let head = tx.query_row(
            "SELECT op,changes,frozen FROM _sync_outbox WHERE reason IS NULL ORDER BY serial LIMIT 1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
        ).optional()?;
        let body = if let Some((op, changes, frozen)) = head {
            let push = Push {
                epoch: open.epoch.clone(),
                schema: open.schema.clone(),
                replica: self.replica.clone(),
                op,
                base: cursor.seq,
                anchor: cursor.anchor.clone(),
                changes: serde_json::from_str(&changes)?,
            };
            self.schema.check(&push.changes)?;
            if let Some(body) = frozen {
                ensure!(
                    serde_json::from_str::<Push>(&body)? == push,
                    "inconsistent pending request"
                );
                Some(body)
            } else {
                let body = serde_json::to_string(&push)?;
                tx.execute(
                    "UPDATE _sync_outbox SET frozen=?1 WHERE op=?2",
                    (&body, &push.op),
                )?;
                Some(body)
            }
        } else {
            None
        };
        tx.commit()?;
        Ok((cursor, body))
    }

    fn integrate(&mut self, cursor: &Cursor, open: &Open, result: &Outcome) -> Result<()> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        // Another process may have synchronized the same file while we waited.
        // Concurrent writes at the tail are fine. Read them inside this transaction.
        let (current, flight): (bool, Option<String>) = tx.query_row(
            "SELECT cursor=? AND anchor=? AND epoch=?,
                (SELECT op FROM _sync_outbox WHERE frozen IS NOT NULL) FROM _sync_client",
            (cursor.seq, &cursor.anchor, &open.epoch),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            current && flight.as_ref() == result.op(),
            "concurrent sync, retry"
        );

        // An exact echo is already visible. This avoids replaying an entire
        // offline queue for each acknowledgement in the common uncontended case.
        if let Outcome::Accepted(push, _) = result
            && open.head == cursor.seq + 1
        {
            tx.execute("DELETE FROM _sync_outbox WHERE op=?1", [&push.op])?;
        } else {
            reconcile(&tx, &self.schema, result)?;
        }
        tx.execute(
            "UPDATE _sync_client SET cursor=?,anchor=?",
            (open.head, &open.anchor),
        )?;
        tx.execute("DELETE FROM temp._sync_stage", [])?;
        tx.commit()?;
        Ok(())
    }
}

enum Outcome {
    Pull,
    Accepted(Push, i64),
    Rejected(Push, String),
}

impl Outcome {
    fn op(&self) -> Option<&String> {
        match self {
            Self::Pull => None,
            Self::Accepted(push, _) | Self::Rejected(push, _) => Some(&push.op),
        }
    }

    // The stage must contain the accepted operation exactly at the promised
    // sequence. Nothing else may use its identity, including after a rejection.
    fn is_echo(&self, c: &Commit) -> Result<bool> {
        let (push, seq) = match self {
            Self::Pull => return Ok(false),
            Self::Accepted(push, seq) => (push, Some(*seq)),
            Self::Rejected(push, _) => (push, None),
        };
        let same_op = c.replica == push.replica && c.op == push.op;
        ensure!(
            same_op == (seq == Some(c.seq)),
            "receipt disagrees with log"
        );
        ensure!(
            !same_op || c.changes == push.changes,
            "wrong commit contents"
        );
        Ok(same_op)
    }
}

struct Pending {
    op: String,
    changes: Vec<Change>,
}

fn reconcile(db: &Connection, schema: &Schema, result: &Outcome) -> Result<()> {
    let mut stmt =
        db.prepare("SELECT op,changes FROM _sync_outbox WHERE reason IS NULL ORDER BY serial")?;
    let mut rows = stmt.query([])?;
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        let changes: Vec<Change> = serde_json::from_str(&row.get::<_, String>(1)?)?;
        schema.check(&changes)?;
        pending.push(Pending {
            op: row.get(0)?,
            changes,
        });
    }
    if let Some(op) = result.op() {
        ensure!(
            pending.first().is_some_and(|p| &p.op == op),
            "unexpected queue head"
        );
    }
    for edit in pending.iter().rev() {
        for change in edit.changes.iter().rev() {
            ensure!(
                store::apply(db, &change.inverse())?,
                "cannot undo local edit"
            );
        }
    }
    let mut blocked = match result {
        Outcome::Rejected(_, reason) => Some((0, reason.clone())),
        Outcome::Accepted(push, _) => {
            db.execute("DELETE FROM _sync_outbox WHERE op=?1", [&push.op])?;
            pending.remove(0);
            None
        }
        Outcome::Pull => None,
    };
    // Limit overlap checks to pending edits on the incoming row.
    let mut touched = HashMap::new();
    for (i, edit) in pending.iter().enumerate() {
        for c in &edit.changes {
            touched
                .entry((&c.table, &c.id))
                .or_insert_with(Vec::new)
                .push((i, c));
        }
    }
    let mut pages = db.prepare("SELECT page FROM temp._sync_stage ORDER BY rowid")?;
    for page in pages.query_map([], |r| r.get::<_, String>(0))? {
        for commit in serde_json::from_str::<Page>(&page?)?.commits {
            let echo = result.is_echo(&commit)?;
            for change in &commit.changes {
                ensure!(store::apply(db, change)?, "remote preimage mismatch");
                // Check every intervening write, even when a value was changed
                // and then changed back. Only our acknowledged edit is exempt.
                if !echo && let Some(edits) = touched.get(&(&change.table, &change.id)) {
                    let end = blocked.as_ref().map_or(pending.len(), |(index, _)| *index);
                    if let Some(&(i, _)) = edits
                        .iter()
                        .take_while(|(i, _)| *i < end)
                        .find(|(_, c)| c.overlaps(change))
                    {
                        blocked = Some((i, format!("overlap with commit {}", commit.seq)));
                    }
                }
            }
        }
    }
    for (i, edit) in pending.iter().enumerate() {
        if let Some((start, reason)) = &blocked
            && i >= *start
        {
            let reason = if i == *start {
                reason.clone()
            } else {
                format!("depends on {}", pending[*start].op)
            };
            db.execute(
                "UPDATE _sync_outbox SET reason=?1,frozen=NULL WHERE op=?2",
                (reason, &edit.op),
            )?;
        } else {
            for change in &edit.changes {
                ensure!(store::apply(db, change)?, "cannot replay local edit");
            }
        }
    }
    Ok(())
}

struct Remote<'a> {
    http: reqwest::Client,
    base: String,
    token: &'a str,
}

impl<'a> Remote<'a> {
    fn new(base_url: &str, dataset: &str, token: &'a str) -> Result<Self> {
        let url = Url::parse(base_url)?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        ensure!(
            (url.scheme() == "https" || (url.scheme() == "http" && local))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "expected HTTPS or loopback HTTP base URL"
        );
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none());
        if local {
            builder = builder.no_proxy();
        }
        Ok(Self {
            http: builder.build()?,
            base: format!(
                "{}/v1/datasets/{dataset}",
                url.as_str().trim_end_matches('/')
            ),
            token,
        })
    }

    async fn open(&self) -> Result<Open> {
        let open: Open = self
            .json(self.http.post(format!("{}/open", self.base)))
            .await?;
        ensure!(
            !open.epoch.is_empty() && open.epoch.len() <= 128,
            "invalid epoch"
        );
        ensure!(
            (open.head == 0 && open.anchor.is_empty())
                || (open.head > 0 && Uuid::try_parse(&open.anchor).is_ok()),
            "invalid remote anchor"
        );
        Ok(open)
    }

    async fn push(&self, body: String) -> Result<Receipt> {
        self.json(
            self.http
                .post(format!("{}/push", self.base))
                .header("content-type", "application/json")
                .body(body),
        )
        .await
    }

    // Store pages on the connection, outside the business transaction. Losing
    // them at process exit is safe. Nothing advances until a complete range lands.
    async fn stage(
        &self,
        db: &mut Connection,
        schema: &Schema,
        start: &Cursor,
        open: &mut Open,
        result: &Outcome,
    ) -> Result<()> {
        let through = match result {
            Outcome::Accepted(_, seq) => open.head.max(*seq),
            _ => open.head,
        };
        let mut cursor = start.seq;
        let mut anchor = start.anchor.clone();
        db.execute("DELETE FROM temp._sync_stage", [])?;
        while cursor < through {
            let request = self
                .http
                .get(format!("{}/changes", self.base))
                .query(&[("after", cursor), ("through", through)])
                .query(&[("epoch", &open.epoch)]);
            let page: Page = self.json(request).await?;
            ensure!(
                page.epoch == open.epoch
                    && page.through == through
                    && (1..=32).contains(&page.commits.len()),
                "invalid change page"
            );
            ensure!(
                page.previous == anchor
                    && page.anchor != anchor
                    && Uuid::try_parse(&page.anchor).is_ok(),
                "remote history diverged"
            );
            for c in &page.commits {
                ensure!(
                    cursor < through && c.seq == cursor + 1,
                    "non-contiguous commit"
                );
                schema.check(&c.changes)?;
                result.is_echo(c)?;
                cursor = c.seq;
            }
            db.execute(
                "INSERT INTO temp._sync_stage VALUES(?1)",
                [serde_json::to_string(&page)?],
            )?;
            anchor = page.anchor;
        }
        ensure!(
            through > open.head || anchor == open.anchor,
            "remote head changed"
        );
        // A push may have extended the prefix advertised by /open.
        open.head = through;
        open.anchor = anchor;
        Ok(())
    }

    async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let mut response = request.bearer_auth(self.token).send().await?;
        ensure!(
            response.status().is_success(),
            "sync HTTP {}",
            response.status()
        );
        let mut body = vec![];
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len() + chunk.len() <= 32 * (MAX_CHANGES_BYTES + 1024),
                "response too large"
            );
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).context("invalid sync JSON")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enqueue(client: &mut Client) -> Result<()> {
        client.write(|db| {
            db.execute(
                "INSERT INTO notes(id,title,body,color) VALUES('x','draft','','blue')",
                [],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn origin() -> Open {
        Open {
            epoch: Uuid::new_v4().to_string(),
            schema: Schema::notes().digest(),
            head: 0,
            anchor: String::new(),
        }
    }

    #[test]
    fn concurrent_sync_cannot_consume_a_different_head_at_the_same_cursor() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("client.db");
        let mut a = Client::open(&path, Schema::notes(), "notes")?;
        let mut b = Client::open(&path, Schema::notes(), "notes")?;
        enqueue(&mut a)?;
        let server = origin();
        let (cursor, body) = a.freeze(&server)?;
        assert!(b.freeze(&origin()).is_err());
        assert_eq!(body, b.freeze(&server)?.1);
        let rejected = Outcome::Rejected(serde_json::from_str(&body.unwrap())?, "conflict".into());
        b.integrate(&cursor, &server, &rejected)?;
        enqueue(&mut b)?;
        let new = b.freeze(&server)?;
        // A late reply has the right cursor but belongs to the previous draft.
        assert!(a.integrate(&cursor, &server, &rejected).is_err());
        assert_eq!(a.freeze(&server)?, new);
        assert_eq!((a.status()?.pending, a.status()?.conflicts), (1, 1));
        Ok(())
    }

    #[test]
    fn failed_replay_rolls_back_the_whole_transfer_and_preserves_request() -> Result<()> {
        let mut client = Client::open(":memory:", Schema::notes(), "notes")?;
        enqueue(&mut client)?;
        let server = origin();
        let frozen = client.freeze(&server)?;
        let push: Push = serde_json::from_str(frozen.1.as_ref().unwrap())?;
        let echo = Commit {
            seq: 1,
            replica: push.replica.clone(),
            op: push.op.clone(),
            changes: push.changes.clone(),
        };
        let ack = Outcome::Accepted(push, 1);
        let mut wrong = echo.clone();
        wrong.changes[0].id = "missing".into();
        assert!(ack.is_echo(&wrong).is_err());

        // A later, well-formed commit with an impossible preimage must roll
        // back the local undo, the echo, and the outbox deletion together.
        wrong.seq = 2;
        wrong.op = Uuid::new_v4().to_string();
        wrong.changes[0] = wrong.changes[0].inverse();
        let page = Page {
            epoch: server.epoch.clone(),
            through: 2,
            previous: String::new(),
            anchor: Uuid::new_v4().to_string(),
            commits: vec![echo, wrong],
        };
        client.db.execute(
            "INSERT INTO temp._sync_stage VALUES(?)",
            [serde_json::to_string(&page)?],
        )?;
        let latest = Open {
            head: 2,
            anchor: page.anchor,
            ..server.clone()
        };
        assert!(client.integrate(&frozen.0, &latest, &ack).is_err());
        assert_eq!(client.freeze(&server)?, frozen);
        let title: String =
            client
                .db
                .query_row("SELECT title FROM notes WHERE id='x'", [], |row| row.get(0))?;
        assert_eq!(title, "draft");
        Ok(())
    }
}
