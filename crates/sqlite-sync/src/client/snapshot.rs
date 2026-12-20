use super::*;
use crate::{
    Column,
    protocol::{MAX_SNAPSHOT_PAGE, SNAPSHOT_ROWS, SnapshotPage},
};
use std::ops::Bound::{Excluded, Unbounded};

// An immutable page chain is durable across network and process failures.
// Only a fully verified chain plus its log suffix replaces visible rows.
struct Progress {
    point: Cursor,
    table: Option<String>,
    after: String,
}

impl Progress {
    fn start(schema: &Schema) -> Self {
        Self {
            point: Cursor {
                seq: 0,
                anchor: String::new(),
            },
            table: schema.tables.keys().next().cloned(),
            after: String::new(),
        }
    }
    fn accept(&mut self, schema: &Schema, epoch: &str, page: &SnapshotPage) -> Result<()> {
        let p = &page.data;
        ensure!(
            p.digest()? == page.checksum
                && p.epoch == epoch
                && p.seq > 0
                && Uuid::try_parse(&p.anchor).is_ok(),
            "invalid snapshot identity or checksum"
        );
        ensure!(
            self.table.as_ref() == Some(&p.table)
                && self.after == p.after
                && p.rows.len() <= SNAPSHOT_ROWS
                && (p.done || !p.rows.is_empty()),
            "non-contiguous snapshot page"
        );
        if self.point.seq == 0 {
            self.point = Cursor {
                seq: p.seq,
                anchor: p.anchor.clone(),
            };
        }
        ensure!(
            p.seq == self.point.seq && p.anchor == self.point.anchor,
            "mixed snapshot generations"
        );
        let cols = &schema.tables[&p.table].columns;
        for (id, row) in &p.rows {
            ensure!(
                id > &self.after && id.len() <= 512 && !id.contains('\0'),
                "invalid snapshot key order"
            );
            ensure!(
                row.keys().eq(cols.keys())
                    && row
                        .iter()
                        .all(|(k, v)| v.is_some() || cols[k] == Column::NullableText),
                "invalid snapshot columns"
            );
            self.after.clone_from(id);
        }
        if p.done {
            self.table = schema
                .tables
                .range((Excluded(p.table.clone()), Unbounded))
                .next()
                .map(|(k, _)| k.clone());
            self.after.clear();
        }
        Ok(())
    }
}

impl Client {
    /// Explicit recovery after the retained window has passed. Verify the
    /// authoritative server first: an expired anchor can no longer prove ancestry.
    pub async fn reseed(&mut self, base_url: &str, token: &str) -> Result<Status> {
        let remote = Remote::new(base_url, &self.dataset, token)?;
        let (open, floor) = remote.open().await?;
        self.bootstrap(
            &remote,
            &open,
            floor.context("server lacks snapshot support")?,
            true,
        )
        .await
    }

    pub(super) async fn bootstrap(
        &mut self,
        remote: &Remote<'_>,
        start: &Open,
        floor: i64,
        explicit: bool,
    ) -> Result<Status> {
        let version = self
            .db
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?;
        let (cursor, epoch): (i64, Option<String>) =
            self.db
                .query_row("SELECT cursor,epoch FROM _sync_client", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        ensure!(
            start.schema == self.schema.digest()
                && start.head > 0
                && epoch.as_ref().is_none_or(|e| *e == start.epoch),
            "different or empty dataset"
        );
        let fresh = cursor == 0 && self.status()?.pending == 0;
        ensure!(
            fresh || (explicit && cursor < floor),
            "use incremental sync for an active replica"
        );
        let mut progress = Progress::start(&self.schema);
        // Recheck cached pages, including order and digest, after a restart.
        let valid = (|| -> Result<()> {
            let mut pages = self
                .db
                .prepare("SELECT page FROM _sync_download ORDER BY rowid")?;
            let mut pages = pages.query([])?;
            while let Some(row) = pages.next()? {
                let page: SnapshotPage = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
                progress.accept(&self.schema, &start.epoch, &page)?;
                ensure!(
                    (floor..=start.head).contains(&progress.point.seq),
                    "expired snapshot"
                );
            }
            Ok(())
        })();
        if valid.is_err() {
            self.db.execute("DELETE FROM _sync_download", [])?;
            progress = Progress::start(&self.schema);
        }
        while let Some(table) = &progress.table {
            let response = remote
                .http
                .get(format!("{}/snapshot", remote.base))
                .query(&[
                    ("epoch", &start.epoch),
                    ("anchor", &progress.point.anchor),
                    ("table", table),
                    ("after", &progress.after),
                ])
                .bearer_auth(remote.token)
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::GONE {
                self.db.execute("DELETE FROM _sync_download", [])?;
                anyhow::bail!("snapshot expired during transfer; retry sync");
            }
            let page: SnapshotPage = Remote::decode(response, MAX_SNAPSHOT_PAGE).await?;
            progress.accept(&self.schema, &start.epoch, &page)?;
            self.db.execute(
                "INSERT INTO _sync_download VALUES(?)",
                [serde_json::to_string(&page)?],
            )?;
        }
        let (mut latest, minimum) = remote.open().await?;
        let point = &progress.point;
        ensure!(
            latest.epoch == start.epoch
                && latest.schema == start.schema
                && (latest.head > start.head || latest == *start)
                && minimum.is_some_and(|m| m <= point.seq)
                && latest.head >= point.seq,
            "remote changed or snapshot expired; retry"
        );
        remote
            .stage(
                &mut self.db,
                &self.schema,
                point,
                &mut latest,
                &Outcome::Pull,
            )
            .await?;

        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        ensure!(
            version == tx.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?,
            "concurrent local change; retry"
        );
        // Do not guess whether a frozen request with a lost receipt landed.
        if !fresh {
            tx.execute("UPDATE _sync_outbox SET reason=CASE WHEN frozen IS NULL THEN 'history expired; review before resubmitting' ELSE 'receipt expired; verify publication before resubmitting' END, frozen=NULL WHERE reason IS NULL",[])?;
        }
        for table in self.schema.tables.keys() {
            tx.execute(&format!("DELETE FROM {}", store::quote(table)), [])?;
        }
        {
            let mut pages = tx.prepare("SELECT page FROM _sync_download ORDER BY rowid")?;
            let mut pages = pages.query([])?;
            while let Some(row) = pages.next()? {
                let page: SnapshotPage = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
                for (id, data) in page.data.rows {
                    let insert = Change {
                        table: page.data.table.clone(),
                        id,
                        before: None,
                        after: Some(data),
                    };
                    ensure!(store::apply(&tx, &insert)?, "duplicate snapshot key");
                }
            }
        }
        reconcile(&tx, &self.schema, &Outcome::Pull)?;
        tx.execute(
            "UPDATE _sync_client SET epoch=?,cursor=?,anchor=?",
            (&latest.epoch, latest.head, &latest.anchor),
        )?;
        tx.execute_batch("DELETE FROM _sync_download; DELETE FROM temp._sync_stage;")?;
        tx.commit()?;
        self.status()
    }
}
