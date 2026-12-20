//! One shared, durable copy-on-write view. A page only holds the writer lock
//! for its indexed range. There is no long-lived reader pinning a WAL.
use super::*;
use crate::{
    Row,
    protocol::{SNAPSHOT_BYTES, SNAPSHOT_ROWS, Snapshot, SnapshotPage},
    store::quote,
};

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS _sync_pin(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), seq INTEGER NOT NULL, anchor TEXT NOT NULL, touched INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS _sync_shadow(
    tbl TEXT NOT NULL, id TEXT NOT NULL, image TEXT,
    PRIMARY KEY(tbl,id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _sync_version_expiry ON _sync_versions(seq);
";

// A long-idle reader should not force every later bootstrap through an
// old suffix. A lease can never extend the server retention window.
pub(super) fn expire(db: &Connection) -> Result<()> {
    if db.execute("DELETE FROM _sync_pin WHERE touched<unixepoch()-300", [])? > 0 {
        db.execute("DELETE FROM _sync_shadow", [])?;
    }
    Ok(())
}

pub(super) fn preserve(db: &Connection, schema: &Schema, change: &Change) -> Result<()> {
    let mut insert = db.prepare_cached("INSERT OR IGNORE INTO _sync_shadow VALUES(?,?,?)")?;
    let image = if change.before.is_some() {
        store::read_row(
            db,
            &change.table,
            &change.id,
            schema.tables[&change.table].columns.keys(),
        )?
        .map(|r| serde_json::to_string(&r))
        .transpose()?
    } else {
        None
    };
    // NULL means the key did not exist at the pin, even after delete/reinsert.
    insert.execute((&change.table, &change.id, image))?;
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct Seek {
    epoch: String,
    anchor: String,
    table: String,
    after: String,
}

pub(super) async fn snapshot(
    State(s): State<Server>,
    Query(seek): Query<Seek>,
) -> Result<Json<SnapshotPage>, StatusCode> {
    if seek.epoch != s.0.epoch
        || !s.0.schema.tables.contains_key(&seek.table)
        || seek.after.len() > 512
        || seek.after.contains('\0')
        || (seek.anchor.is_empty() && !seek.after.is_empty())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let shared = s.0.clone();
    let data = s
        .run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            store::check_version(&tx, shared.cookie)?;
            if seek.anchor.is_empty() {
                expire(&tx)?;
            }
            let pin: Option<(i64, String)> = tx
                .query_row("SELECT seq,anchor FROM _sync_pin", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let (seq, anchor) = match pin {
                Some(pair) if seek.anchor.is_empty() || pair.1 == seek.anchor => {
                    tx.execute(
                        "UPDATE _sync_pin SET touched=unixepoch() WHERE touched<>unixepoch()",
                        [],
                    )?;
                    pair
                }
                None if seek.anchor.is_empty() => {
                    let pair = head(&tx)?;
                    if pair.0 == 0 {
                        return Ok(None);
                    }
                    tx.execute(
                        "INSERT INTO _sync_pin VALUES(1,?,?,unixepoch())",
                        (pair.0, &pair.1),
                    )?;
                    pair
                }
                _ => return Ok(None),
            };
            let mut data = Snapshot {
                epoch: seek.epoch,
                seq,
                anchor,
                table: seek.table,
                after: seek.after,
                rows: vec![],
                done: true,
            };
            range(&tx, &shared.schema, &mut data)?;
            tx.commit()?;
            Ok(Some(data))
        })
        .await?
        .ok_or(StatusCode::GONE)?;
    let checksum = data
        .digest()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(SnapshotPage { data, checksum }))
}

// Merge the ordered primary keys. Rows touched since the pin come exclusively
// from their first preimage, including rows since deleted from the live table.
fn range(db: &Connection, schema: &Schema, page: &mut Snapshot) -> Result<()> {
    let table = quote(&page.table);
    let fields = schema.tables[&page.table]
        .columns
        .keys()
        .map(|k| format!("'{k}',t.{}", quote(k)))
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = db.prepare_cached(&format!(
        "SELECT t.id AS id,json_object({fields}) FROM {table} t
         WHERE t.id>?1 AND NOT EXISTS
          (SELECT 1 FROM _sync_shadow s WHERE s.tbl=?2 AND s.id=t.id)
         UNION ALL SELECT id,image FROM _sync_shadow
          WHERE tbl=?2 AND id>?1 AND image IS NOT NULL
         ORDER BY id LIMIT ?3"
    ))?;
    let mut rows = stmt.query((&page.after, &page.table, SNAPSHOT_ROWS + 1))?;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let image: Row = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
        let item = (id, image);
        bytes += serde_json::to_vec(&item)?.len() + 1;
        if page.rows.len() == SNAPSHOT_ROWS || (bytes > SNAPSHOT_BYTES && !page.rows.is_empty()) {
            page.done = false;
            break;
        }
        page.rows.push(item);
    }
    Ok(())
}
