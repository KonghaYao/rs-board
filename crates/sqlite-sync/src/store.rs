//! Physical tables and connection-local change capture. This module is the
//! only layer that translates validated identifiers into SQL.
use crate::{Change, Column, MAX_CHANGES, MAX_CHANGES_BYTES, Row, Schema, Table, valid_name};
use anyhow::{Context, Result, ensure};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior,
    hooks::{AuthAction, AuthContext, Authorization},
    params_from_iter,
};
use std::{path::Path, time::Duration};

pub(crate) fn quote(name: &str) -> String {
    debug_assert!(valid_name(name));
    format!(r#""{name}""#)
}

fn ddl(name: &str, table: &Table) -> String {
    let mut columns = vec!["id TEXT PRIMARY KEY NOT NULL".to_owned()];
    for (key, ty) in &table.columns {
        let suffix = if *ty == Column::Text { " NOT NULL" } else { "" };
        columns.push(format!("{} TEXT{suffix}", quote(key)));
    }
    format!("CREATE TABLE {}({}) STRICT", quote(name), columns.join(","))
}

pub(crate) fn open(
    path: &Path,
    schema: &Schema,
    dataset: &str,
    role: &str,
    init_sql: &str,
) -> Result<(Connection, i64)> {
    schema.validate()?;
    ensure!(valid_name(dataset), "invalid dataset name");
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA recursive_triggers=ON; PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS _sync_binding(
            singleton INTEGER PRIMARY KEY CHECK(singleton=1),
            dataset TEXT NOT NULL, role TEXT NOT NULL, digest TEXT NOT NULL
        );",
    )?;
    let digest = schema.digest();
    let fresh = tx.execute(
        "INSERT INTO _sync_binding VALUES(1,?,?,?) ON CONFLICT DO NOTHING",
        (dataset, role, &digest),
    )? == 1;
    ensure!(
        tx.prepare("SELECT 1 FROM _sync_binding WHERE dataset=? AND role=? AND digest=?")?
            .exists((dataset, role, &digest))?,
        "database belongs to another dataset, role or schema"
    );
    for (name, table) in &schema.tables {
        let sql = ddl(name, table);
        if fresh {
            // Never silently mark existing application rows as synchronized.
            tx.execute_batch(&sql)
                .context("use a fresh replica and explicitly import existing rows")?;
        }
        let actual: String = tx.query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name=?",
            [name],
            |r| r.get(0),
        )?;
        ensure!(actual == sql, "table definition changed for {name}");
        ensure!(
            !tx.prepare(
                "SELECT 1 FROM sqlite_schema WHERE tbl_name=? AND
                (type='trigger' OR (type='index' AND sql IS NOT NULL))"
            )?
            .exists([name])?,
            "unexpected trigger or index on {name}"
        );
    }
    // A private FK referencing shared state could prevent authoritative deletes.
    let mut stmt = tx.prepare(
        "SELECT f.\"table\" FROM sqlite_schema s, pragma_foreign_key_list(s.name) f
         WHERE s.type='table'",
    )?;
    for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
        ensure!(
            !schema.tables.contains_key(&name?.to_ascii_lowercase()),
            "foreign key into a shared table"
        );
    }
    drop(stmt);
    tx.execute_batch(init_sql)?;
    let cookie = version(&tx)?;
    tx.commit()?;
    if role == "client" {
        install_capture(&db, schema)?;
    }
    Ok((db, cookie))
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA main.schema_version", [], |r| r.get(0))?)
}

/// Reject DDL performed through another handle, including triggers installed
/// between a network round trip and the local application of remote changes.
pub(crate) fn check_version(db: &Connection, expected: i64) -> Result<()> {
    ensure!(
        version(db)? == expected,
        "SQLite schema changed; reopen the database for inspection"
    );
    Ok(())
}

fn install_capture(db: &Connection, schema: &Schema) -> Result<()> {
    // TEMP tables and triggers are unique to this managed SQLite connection.
    // A savepoint rollback also rolls back its first-touch records. No hooks
    // or triggers run on other connections, and pull/replay leaves the gate off.
    db.execute_batch(
        "CREATE TEMP TABLE _sync_recording(active INTEGER);
         CREATE TEMP TABLE _sync_first(
            tbl TEXT NOT NULL, id TEXT NOT NULL, original TEXT,
            PRIMARY KEY(tbl,id)
         ) WITHOUT ROWID;",
    )?;
    for (name, table) in &schema.tables {
        let pairs = table
            .columns
            .keys()
            .map(|k| format!("'{k}',OLD.{}", quote(k)))
            .collect::<Vec<_>>()
            .join(",");
        let old = format!("json_object({pairs})");
        for (action, id, image) in [
            ("INSERT", "NEW.id", "NULL"),
            ("UPDATE", "OLD.id", &old),
            ("DELETE", "OLD.id", &old),
        ] {
            // WHEN guards the first image even under an outer INSERT OR REPLACE.
            db.execute_batch(&format!(
                "CREATE TEMP TRIGGER _sync_{action}_{name} AFTER {action} ON main.{}
                 WHEN EXISTS (SELECT 1 FROM _sync_recording)
                   AND NOT EXISTS (SELECT 1 FROM _sync_first WHERE tbl='{name}' AND id={id})
                 BEGIN INSERT INTO _sync_first VALUES('{name}',{id},{image}); END;",
                quote(name)
            ))?;
        }
    }
    Ok(())
}

// Guard against accidental transaction control, schema edits, key changes
// and writes to the replication metadata in trusted application callbacks.
fn authorize(ctx: AuthContext<'_>) -> Authorization {
    use AuthAction::*;
    let allowed = match ctx.action {
        Insert {
            table_name: "_sync_first",
        } => {
            ctx.database_name == Some("temp")
                && ctx.accessor.is_some_and(|s| s.starts_with("_sync_"))
        }
        Update {
            column_name: "id", ..
        } => false,
        Insert { table_name } | Delete { table_name } | Update { table_name, .. } => {
            ctx.database_name == Some("main")
                && !table_name.starts_with("_sync_")
                && !table_name.starts_with("sqlite_")
        }
        Select | Read { .. } | Function { .. } | Recursive | Savepoint { .. } => true,
        _ => false,
    };
    if allowed {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

struct Guard<'a>(&'a Connection);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        self.0.commit_hook(None::<fn() -> bool>);
    }
}

pub(crate) fn capture(
    db: &Connection,
    schema: &Schema,
    f: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Vec<Change>> {
    ensure!(!db.is_autocommit(), "capture requires an outer transaction");
    db.execute("INSERT INTO _sync_recording VALUES(1)", [])?;
    {
        let _guard = Guard(db);
        db.authorizer(Some(authorize));
        // Even if the callback catches an INSERT OR ROLLBACK error, a
        // subsequent autocommit must not leak writes outside the outbox.
        db.commit_hook(Some(|| true));
        f(db)?;
        ensure!(
            !db.is_autocommit(),
            "application rolled back the transaction"
        );
    }
    // A new SAVEPOINT after a caught ROLLBACK can restore !is_autocommit()
    // without restoring the original transaction. Its marker must still exist.
    ensure!(
        db.execute("DELETE FROM _sync_recording", [])? == 1,
        "application replaced the managed transaction"
    );
    let mut changes = vec![];
    let mut bytes = 0;
    {
        let mut stmt = db.prepare("SELECT tbl,id,original FROM _sync_first ORDER BY tbl,id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let table: String = row.get(0)?;
            let id: String = row.get(1)?;
            let mut before: Option<Row> = row
                .get::<_, Option<String>>(2)?
                .map(|s| serde_json::from_str(&s))
                .transpose()?;
            let mut after = read_row(db, &table, &id, schema.tables[&table].columns.keys())?;
            if before == after {
                continue;
            }
            if let (Some(old), Some(new)) = (&mut before, &mut after) {
                old.retain(|k, v| new[k] != *v);
                new.retain(|k, _| old.contains_key(k));
            }
            // Bound accumulation before encoding the complete wire payload.
            bytes += before
                .iter()
                .chain(after.iter())
                .flat_map(|r| r.values())
                .flatten()
                .map(String::len)
                .sum::<usize>();
            ensure!(
                changes.len() < MAX_CHANGES && bytes <= MAX_CHANGES_BYTES,
                "transaction too large"
            );
            changes.push(Change {
                table,
                id,
                before,
                after,
            });
        }
    }
    db.execute("DELETE FROM _sync_first", [])?;
    if !changes.is_empty() {
        schema.check(&changes)?;
    }
    Ok(changes)
}

pub(crate) fn read_row<'a>(
    db: &Connection,
    table: &str,
    id: &str,
    keys: impl Iterator<Item = &'a String>,
) -> Result<Option<Row>> {
    let keys = keys.collect::<Vec<_>>();
    let cols = keys.iter().map(|k| quote(k)).collect::<Vec<_>>().join(",");
    let mut stmt = db.prepare_cached(&format!("SELECT {cols} FROM {} WHERE id=?", quote(table)))?;
    Ok(stmt
        .query_row([id], |r| {
            keys.into_iter()
                .enumerate()
                .map(|(i, k)| Ok((k.clone(), r.get(i)?)))
                .collect()
        })
        .optional()?)
}

/// Call only with schema-checked changes under the caller's write transaction.
/// Compare just the patch preimage, preserving unrelated concurrent columns.
pub(crate) fn apply(db: &Connection, c: &Change) -> Result<bool> {
    let table = quote(&c.table);
    if let Some(old) = &c.before
        && read_row(db, &c.table, &c.id, old.keys())?.as_ref() != Some(old)
    {
        return Ok(false);
    }
    let Some(row) = &c.after else {
        return Ok(db.execute(&format!("DELETE FROM {table} WHERE id=?"), [&c.id])? == 1);
    };
    let sql = if c.before.is_none() {
        let cols = row.keys().map(|k| quote(k)).collect::<Vec<_>>().join(",");
        format!(
            "INSERT INTO {table}({cols},id) VALUES({}?) ON CONFLICT(id) DO NOTHING",
            "?,".repeat(row.len())
        )
    } else {
        let assignments = row
            .keys()
            .map(|k| format!("{}=?", quote(k)))
            .collect::<Vec<_>>()
            .join(",");
        format!("UPDATE {table} SET {assignments} WHERE id=?")
    };
    let params = row
        .values()
        .map(Option::as_deref)
        .chain([Some(c.id.as_str())]);
    Ok(db.prepare_cached(&sql)?.execute(params_from_iter(params))? == 1)
}
