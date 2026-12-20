use super::*;

// Scan the outbox twice in primary-key order. Keep at most one transaction
// decoded at a time; the index of intervening writes lives in SQLite TEMP.
pub(super) fn reconcile(db: &Connection, schema: &Schema, result: &Outcome) -> Result<()> {
    let mut undo = db
        .prepare("SELECT op,changes FROM _sync_outbox WHERE reason IS NULL ORDER BY serial DESC")?;
    let mut pending = undo.query([])?;
    let mut first = None;
    while let Some(row) = pending.next()? {
        let changes: Vec<Change> = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
        schema.check(&changes)?;
        first = Some(row.get::<_, String>(0)?);
        for change in changes.iter().rev() {
            ensure!(
                store::apply(db, &change.inverse())?,
                "cannot undo local edit"
            );
        }
    }
    if let Some(op) = result.op() {
        ensure!(first.as_ref() == Some(op), "unexpected queue head");
    }
    if let Outcome::Accepted(push, _) = result {
        db.execute("DELETE FROM _sync_outbox WHERE op=?", [&push.op])?;
    }
    let replay = db
        .prepare("SELECT 1 FROM _sync_outbox WHERE reason IS NULL")?
        .exists([])?;
    let mut mark = db.prepare_cached("INSERT OR IGNORE INTO temp._sync_touched VALUES(?,?,?,?)")?;
    let mut pages = db.prepare("SELECT page FROM temp._sync_stage ORDER BY rowid")?;
    let mut pages = pages.query([])?;
    while let Some(page) = pages.next()? {
        for commit in serde_json::from_str::<Page>(page.get_ref(0)?.as_str()?)?.commits {
            let echo = result.is_echo(&commit)?;
            for change in &commit.changes {
                ensure!(store::apply(db, change)?, "remote preimage mismatch");
                if replay && !echo {
                    if let (Some(fields), Some(_)) = (&change.before, &change.after) {
                        for col in fields.keys() {
                            mark.execute((&change.table, &change.id, col, commit.seq))?;
                        }
                    } else {
                        mark.execute((&change.table, &change.id, "", commit.seq))?;
                    }
                }
            }
        }
    }
    if !replay {
        return Ok(());
    }
    let mut overlap =
        db.prepare_cached("SELECT col,seq FROM temp._sync_touched WHERE tbl=? AND id=?")?;
    let mut edits = db.prepare(
        "SELECT serial,op,changes FROM _sync_outbox WHERE reason IS NULL ORDER BY serial",
    )?;
    let mut edits = edits.query([])?;
    let mut rejected = match result {
        Outcome::Rejected(_, reason) => Some(reason.clone()),
        _ => None,
    };
    while let Some(row) = edits.next()? {
        let changes: Vec<Change> = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
        'edit: for c in &changes {
            let mut newer = overlap.query((&c.table, &c.id))?;
            while let Some(other) = newer.next()? {
                let col = other.get_ref(0)?.as_str()?;
                if col.is_empty()
                    || c.after.is_none()
                    || c.before.as_ref().is_none_or(|f| f.contains_key(col))
                {
                    let seq: i64 = other.get(1)?;
                    rejected.get_or_insert(format!("overlap with commit {seq}"));
                    break 'edit;
                }
            }
        }
        if let Some(reason) = rejected {
            let serial: i64 = row.get(0)?;
            let op: String = row.get(1)?;
            drop(edits);
            db.execute(
                "UPDATE _sync_outbox SET reason=CASE WHEN serial=?1 THEN ?2 ELSE ?3 END,frozen=NULL
                 WHERE serial>=?1 AND reason IS NULL",
                (serial, reason, format!("depends on {op}")),
            )?;
            break;
        }
        for c in &changes {
            ensure!(store::apply(db, c)?, "cannot replay local edit");
        }
    }
    db.execute("DELETE FROM temp._sync_touched", [])?;
    Ok(())
}

// With a long import in flight, unrelated remote writes between pushes must
// not cause quadratic undo/replay. Lazily index each local operation once per
// sync round. Stale keys can only select the conservative full replay path.
pub(super) fn disjoint(db: &Connection, result: &Outcome) -> Result<bool> {
    if matches!(result, Outcome::Rejected(..))
        || !db
            .prepare("SELECT 1 FROM _sync_outbox WHERE reason IS NULL")?
            .exists([])?
    {
        return Ok(false);
    }
    let mut index = db.prepare_cached("INSERT OR IGNORE INTO temp._sync_keys VALUES(?,?)")?;
    let mut remember = db.prepare_cached("INSERT INTO temp._sync_indexed VALUES(?)")?;
    // Materialize only the IDs so that adding to _sync_indexed cannot change
    // the scan in progress. The large change payloads stay on disk.
    let mut pending = db.prepare(
        "WITH missing AS MATERIALIZED (
           SELECT serial FROM _sync_outbox o WHERE reason IS NULL
             AND NOT EXISTS(SELECT 1 FROM temp._sync_indexed i WHERE i.op=o.op)
         )
         SELECT op,changes FROM missing JOIN _sync_outbox USING(serial)",
    )?;
    let mut pending = pending.query([])?;
    while let Some(row) = pending.next()? {
        for change in serde_json::from_str::<Vec<Change>>(row.get_ref(1)?.as_str()?)? {
            index.execute((&change.table, &change.id))?;
        }
        remember.execute([row.get_ref(0)?.as_str()?])?;
    }
    let mut touched = db.prepare_cached("SELECT 1 FROM temp._sync_keys WHERE tbl=? AND id=?")?;
    let mut pages = db.prepare("SELECT page FROM temp._sync_stage ORDER BY rowid")?;
    let mut rows = pages.query([])?;
    db.execute_batch("SAVEPOINT disjoint")?;
    while let Some(row) = rows.next()? {
        for commit in serde_json::from_str::<Page>(row.get_ref(0)?.as_str()?)?.commits {
            if result.is_echo(&commit)? {
                continue;
            }
            for change in &commit.changes {
                if touched.exists((&change.table, &change.id))? {
                    db.execute_batch("ROLLBACK TO disjoint; RELEASE disjoint")?;
                    return Ok(false);
                }
                ensure!(store::apply(db, change)?, "remote preimage mismatch");
            }
        }
    }
    db.execute_batch("RELEASE disjoint")?;
    if let Outcome::Accepted(push, _) = result {
        db.execute("DELETE FROM _sync_outbox WHERE op=?", [&push.op])?;
    }
    Ok(true)
}
