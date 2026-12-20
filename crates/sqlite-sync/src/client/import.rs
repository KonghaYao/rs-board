use super::*;
use crate::{MAX_CHANGES, Row};

#[derive(Debug, Serialize)]
pub struct Import {
    pub rows: usize,
    pub batches: usize,
    /// Compatibility with a single small Notes import.
    pub op: Option<String>,
}

impl Client {
    /// Stream an insert-only source. One local transaction, multiple bounded,
    /// independently acknowledged wire operations. A bad final row rolls back
    /// all earlier batches, including their outbox entries.
    pub fn import(
        &mut self,
        table: &str,
        source: impl IntoIterator<Item = Result<(String, Row)>>,
    ) -> Result<Import> {
        ensure!(self.schema.tables.contains_key(table), "unregistered table");
        let tx = self.db.transaction_with_behavior(Immediate)?;
        store::check_version(&tx, self.cookie)?;
        let mut report = Import {
            rows: 0,
            batches: 0,
            op: None,
        };
        let mut batch = Vec::new();
        let mut bytes = 2;
        let mut flush = |batch: &mut Vec<Change>| -> Result<()> {
            self.schema.check(batch)?;
            for change in batch.iter() {
                ensure!(store::apply(&tx, change)?, "duplicate import key");
            }
            let op = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO _sync_outbox(op,changes) VALUES(?,?)",
                (&op, serde_json::to_string(batch)?),
            )?;
            report.rows += batch.len();
            report.batches += 1;
            report.op = (report.batches == 1).then_some(op);
            batch.clear();
            Ok(())
        };
        for item in source {
            let (id, row) = item?;
            let change = Change {
                table: table.into(),
                id,
                before: None,
                after: Some(row),
            };
            let size = serde_json::to_vec(&change)?.len();
            ensure!(
                size + 2 <= MAX_CHANGES_BYTES,
                "one row exceeds transaction limit"
            );
            if batch.len() == MAX_CHANGES
                || bytes + size + usize::from(!batch.is_empty()) > MAX_CHANGES_BYTES
            {
                flush(&mut batch)?;
                bytes = 2;
            }
            bytes += size + usize::from(!batch.is_empty());
            batch.push(change);
        }
        if !batch.is_empty() {
            flush(&mut batch)?;
        }
        tx.commit()?;
        Ok(report)
    }
}
