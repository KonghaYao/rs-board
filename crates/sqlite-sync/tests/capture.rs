//! Failure atomicity of application SQL, captured rows, and queue metadata.
use anyhow::Result;
use rusqlite::Connection;
use sqlite_sync::{MAX_CHANGES_BYTES, Schema, client::Client};
use tempfile::tempdir;

const SEED: &str = "INSERT INTO notes(id,title,body,color) VALUES('a','start','text','gray')";

#[test]
fn outer_rollback_cannot_escape_capture_through_a_new_savepoint() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a.db");
    let mut client = Client::open(&path, Schema::notes(), "notes")?;
    let result = client.write(|db| {
        db.execute(SEED, [])?;
        let duplicate = SEED.replace("INSERT", "INSERT OR ROLLBACK");
        assert!(db.execute(&duplicate, []).is_err());
        assert!(db.is_autocommit());
        db.execute_batch("SAVEPOINT retry")?;
        db.execute(SEED, [])?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(client.status()?.pending, 0);
    assert!(
        !Connection::open(path)?
            .prepare("SELECT 1 FROM notes")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn net_effect_is_atomic_with_private_state_and_outbox() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a.db");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE local(value TEXT)")?;
    let mut client = Client::open(&path, Schema::notes(), "notes")?;
    let op = client
        .write(|tx| {
            tx.execute("INSERT INTO local VALUES('never publish')", [])?;
            tx.execute(SEED, [])?;
            tx.execute_batch(
                "SAVEPOINT x; UPDATE notes SET title='wrong'; ROLLBACK TO x; RELEASE x;
                          UPDATE notes SET title='end';",
            )?;
            Ok(())
        })?
        .unwrap();
    let body: String = db.query_row("SELECT changes FROM _sync_outbox WHERE op=?", [&op], |r| {
        r.get(0)
    })?;
    assert!(!body.contains("never publish"));
    assert!(!body.contains("wrong"));
    assert!(body.contains("end"));
    let noop = client.write(|tx| {
        tx.execute_batch("UPDATE notes SET title='ignore'; UPDATE notes SET title='end';")?;
        Ok(())
    })?;
    assert!(noop.is_none());
    assert_eq!(client.status()?.pending, 1);
    db.execute_batch(
        "CREATE TRIGGER fail_queue BEFORE INSERT ON _sync_outbox
                      BEGIN SELECT RAISE(ABORT,'full'); END;",
    )?;
    let mut client = Client::open(&path, Schema::notes(), "notes")?;
    let err = client
        .write(|tx| {
            tx.execute("DELETE FROM local", [])?;
            tx.execute("DELETE FROM notes", [])?;
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("full"), "{err}");
    assert!(db.prepare("SELECT * FROM local")?.exists([])?);
    assert!(db.prepare("SELECT * FROM notes")?.exists([])?);
    assert_eq!(client.status()?.pending, 1);
    Ok(())
}

#[test]
fn rejects_unrepresentable_edits_and_binding_drift() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("a.db");
    let mut client = Client::open(&path, Schema::notes(), "notes")?;
    for sql in [
        "COMMIT",
        "DELETE FROM _sync_outbox",
        "PRAGMA recursive_triggers=OFF",
        "UPDATE notes SET id='b'",
        "ALTER TABLE notes ADD COLUMN extra TEXT",
    ] {
        assert!(
            client
                .write(|tx| {
                    tx.execute(SEED, [])?;
                    tx.execute_batch(sql)?;
                    Ok(())
                })
                .is_err(),
            "{sql}"
        );
    }
    assert!(
        client
            .write(|tx| {
                tx.execute(SEED, [])?;
                tx.execute("UPDATE notes SET body=?", ["x".repeat(MAX_CHANGES_BYTES)])?;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(client.status()?.pending, 0);
    assert!(Client::open(&path, Schema::notes(), "other").is_err());
    let mut different = Schema::notes();
    different.tables.get_mut("notes").unwrap().append_only = true;
    assert!(Client::open(&path, different, "notes").is_err());
    let db = Connection::open(&path)?;
    assert!(!db.prepare("SELECT 1 FROM notes")?.exists([])?);
    db.execute_batch("ALTER TABLE notes ADD COLUMN extra TEXT")?;
    assert!(Client::open(&path, Schema::notes(), "notes").is_err());
    Ok(())
}
