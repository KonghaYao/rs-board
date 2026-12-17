//! A transaction locks one board, then commits its materialized view and new events together.
//! The event log is append-only. Values handed to a failed transaction never become visible.
mod legacy;
use board_core::{Error, Event, Result, State};
#[cfg(feature = "postgres")]
use postgres::{Client, NoTls, types::Json};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
fn io(e: impl std::fmt::Display) -> Error {
    Error::new(500, "no_store", e.to_string())
}

enum Backend {
    Memory(HashMap<String, Vec<u8>>),
    Sqlite {
        db: Connection,
        files: PathBuf,
        revision: i64,
    },
    #[cfg(feature = "postgres")]
    Pg {
        db: Option<Client>,
        revision: i64,
    },
}
// postgres::Client owns its own runtime. A final handle can be dropped by
// an async HTTP worker, so finish the connection on a blocking thread.
#[cfg(feature = "postgres")]
impl Drop for Backend {
    fn drop(&mut self) {
        if let Self::Pg { db, .. } = self
            && let Some(client) = db.take()
        {
            let _ = std::thread::spawn(move || drop(client)).join();
        }
    }
}

struct Inner {
    backend: Backend,
    state: State,
}
#[derive(Clone)]
pub struct Store(Arc<Mutex<Inner>>);

const SQLITE: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
"#;
#[cfg(feature = "postgres")]
const POSTGRES: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INT PRIMARY KEY, revision BIGINT NOT NULL, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq BIGINT PRIMARY KEY, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_files (id TEXT PRIMARY KEY, body BYTEA NOT NULL);
INSERT INTO board_state VALUES (1,0,'{}') ON CONFLICT DO NOTHING;
"#;

// A typing lease is local to the running process. Serialize the same
// snapshot directly to SQLite bytes or a PostgreSQL JSONB parameter.
fn persistent<T>(state: &mut State, write: impl FnOnce(&State) -> Result<T>) -> Result<T> {
    let typing = state.extra.messages.get_mut("typing").map(Value::take);
    let output = write(state);
    if let Some(value) = typing {
        state.extra.messages["typing"] = value;
    }
    output
}

fn encode(state: &mut State) -> Result<Vec<u8>> {
    persistent(state, |snapshot| serde_json::to_vec(snapshot).map_err(io))
}
// The prefix of the log is immutable. Transfer it to the candidate while
// applying the command. A failed command or commit only drops its appended
// suffix, without copying the entire event history on every request.
fn update<T>(
    state: &mut State,
    apply: impl FnOnce(&mut State) -> Result<T>,
    commit: impl FnOnce(&mut State, &[Event]) -> Result<()>,
) -> Result<T> {
    let mut log = std::mem::take(&mut state.events);
    let old_len = log.len();
    let mut next = state.clone();
    next.events = log;
    let output = apply(&mut next);
    log = std::mem::take(&mut next.events);
    let result = output.and_then(|out| {
        if log.len() != old_len || next != *state {
            commit(&mut next, &log[old_len..])?;
            *state = next;
        }
        Ok(out)
    });
    if result.is_err() {
        log.truncate(old_len);
    }
    state.events = log;
    result
}

fn refresh(state: &mut State, mut current: State) {
    if let Some(typing) = state.extra.messages.get_mut("typing") {
        current.extra.messages["typing"] = typing.take();
    }
    *state = current;
}

fn sequence(event: &Event) -> Result<i64> {
    event.cursor.parse().map_err(io)
}

fn sqlite_load(db: &Connection) -> Result<State> {
    let body: Vec<u8> = db
        .query_row("SELECT body FROM board_state WHERE id=1", [], |r| r.get(0))
        .map_err(io)?;
    let mut state: State = serde_json::from_slice(&body).map_err(io)?;
    let mut stmt = db
        .prepare("SELECT body FROM board_events ORDER BY seq")
        .map_err(io)?;
    let events = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).map_err(io)?;
    for e in events {
        state
            .events
            .push(serde_json::from_slice(&e.map_err(io)?).map_err(io)?)
    }
    Ok(state)
}
impl Store {
    fn from_backend(backend: Backend) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            backend,
            state: State::default(),
        })))
    }
    pub fn memory() -> Self {
        Self::from_backend(Backend::Memory(HashMap::new()))
    }
    pub fn sqlite(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir).map_err(io)?;
        if dir.join("board.db").exists() && !dir.join("local.db").exists() {
            for suffix in ["", "-wal", "-shm"] {
                let old = dir.join(format!("board.db{suffix}"));
                if old.exists() {
                    std::fs::rename(old, dir.join(format!("local.db{suffix}"))).map_err(io)?;
                }
            }
            if dir.join("attachments").exists() && !dir.join("local").exists() {
                std::fs::rename(dir.join("attachments"), dir.join("local")).map_err(io)?;
            }
        }
        let mut db = Connection::open(dir.join("local.db")).map_err(io)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(io)?;
        db.execute_batch(SQLITE).map_err(io)?;
        legacy::import(&mut db, &dir.join("local/board/attachments"))?;
        Ok(Self::from_backend(Backend::Sqlite {
            db,
            files: dir.join("local/board/attachments"),
            revision: -1,
        }))
    }
    /// Use from a blocking thread, as for SQLite.
    #[cfg(feature = "postgres")]
    pub fn postgres(url: &str) -> Result<Self> {
        let mut db = Client::connect(url, NoTls).map_err(io)?;
        // Two applications may connect to an empty schema together. Even
        // CREATE TABLE IF NOT EXISTS can race on the catalog's type name.
        // Serialize only schema setup, releasing the lock at transaction end.
        let mut setup = db.transaction().map_err(io)?;
        setup
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtext('rs-board:setup'), hashtext(current_schema()))",
                &[],
            )
            .map_err(io)?;
        setup.batch_execute(POSTGRES).map_err(io)?;
        setup.commit().map_err(io)?;
        Ok(Self::from_backend(Backend::Pg {
            db: Some(db),
            revision: -1,
        }))
    }
    pub fn transaction<T>(&self, apply: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut inner = self.0.lock().map_err(io)?;
        let Inner { backend, state } = &mut *inner;
        match backend {
            Backend::Memory(_) => update(state, apply, |_, _| Ok(())),
            Backend::Sqlite { db, revision, .. } => {
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(io)?;
                let current: i64 = tx
                    .query_row("SELECT revision FROM board_state WHERE id=1", [], |r| {
                        r.get(0)
                    })
                    .map_err(io)?;
                if *revision != current {
                    refresh(state, sqlite_load(&tx)?);
                    *revision = current;
                }
                update(state, apply, |next, events| {
                    tx.execute(
                        "UPDATE board_state SET revision=revision+1,body=? WHERE id=1",
                        [encode(next)?],
                    )
                    .map_err(io)?;
                    {
                        let mut insert = tx
                            .prepare_cached("INSERT INTO board_events VALUES (?1,?2)")
                            .map_err(io)?;
                        for e in events {
                            insert
                                .execute(params![sequence(e)?, serde_json::to_vec(e).map_err(io)?])
                                .map_err(io)?;
                        }
                    }
                    tx.commit().map_err(io)?;
                    *revision = current + 1;
                    Ok(())
                })
            }
            #[cfg(feature = "postgres")]
            Backend::Pg { db, revision } => {
                let mut tx = db.as_mut().unwrap().transaction().map_err(io)?;
                let current: i64 = tx
                    .query_one(
                        "SELECT revision FROM board_state WHERE id=1 FOR UPDATE",
                        &[],
                    )
                    .map_err(io)?
                    .get(0);
                if *revision != current {
                    let Json(mut loaded): Json<State> = tx
                        .query_one("SELECT body FROM board_state WHERE id=1", &[])
                        .map_err(io)?
                        .try_get(0)
                        .map_err(io)?;
                    for row in tx
                        .query("SELECT body FROM board_events ORDER BY seq", &[])
                        .map_err(io)?
                    {
                        let Json(event): Json<Event> = row.try_get(0).map_err(io)?;
                        loaded.events.push(event);
                    }
                    refresh(state, loaded);
                    *revision = current;
                }
                update(state, apply, |next, events| {
                    persistent(next, |snapshot| {
                        tx.execute(
                            "UPDATE board_state SET revision=revision+1,body=$1 WHERE id=1",
                            &[&Json(snapshot)],
                        )
                        .map_err(io)
                    })?;
                    for e in events {
                        tx.execute(
                            "INSERT INTO board_events VALUES ($1,$2)",
                            &[&sequence(e)?, &Json(e)],
                        )
                        .map_err(io)?;
                    }
                    tx.commit().map_err(io)?;
                    *revision = current + 1;
                    Ok(())
                })
            }
        }
    }
    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let mut db = self.0.lock().map_err(io)?;
        match &mut db.backend {
            Backend::Memory(files) => {
                files.insert(key.into(), bytes.into());
            }
            Backend::Sqlite { files, .. } => {
                std::fs::create_dir_all(&files).map_err(io)?;
                std::fs::write(files.join(key), bytes).map_err(io)?;
            }
            #[cfg(feature = "postgres")]
            Backend::Pg { db, .. } => {
                db.as_mut()
                    .unwrap()
                    .execute("INSERT INTO board_files VALUES($1,$2)", &[&key, &bytes])
                    .map_err(io)?;
            }
        }
        Ok(())
    }
    pub fn get(&self, key: &str) -> Result<Vec<u8>> {
        let mut db = self.0.lock().map_err(io)?;
        let bytes = match &mut db.backend {
            Backend::Memory(files) => files.get(key).cloned(),
            Backend::Sqlite { files, .. } => std::fs::read(files.join(key)).ok(),
            #[cfg(feature = "postgres")]
            Backend::Pg { db, .. } => db
                .as_mut()
                .unwrap()
                .query_opt("SELECT body FROM board_files WHERE id=$1", &[&key])
                .map_err(io)?
                .map(|r| r.get(0)),
        };
        bytes.ok_or_else(|| Error::new(404, "attachment_not_found", "attachment not found"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn exercise(store: Store) {
        let failed: Result<()> = store.transaction(|s| {
            s.emit("message.posted", json!({}), None);
            Err(Error::new(409, "conflict", "abort"))
        });
        assert!(failed.is_err());
        store
            .transaction(|s| {
                assert_eq!(s.seq, 0);
                s.emit("message.posted", json!({}), None);
                Ok(())
            })
            .unwrap();
        store.put("a", b"upload").unwrap();
        assert_eq!(store.get("a").unwrap(), b"upload");
    }
    #[test]
    fn rollback() {
        exercise(Store::memory())
    }
    #[test]
    fn reopened() {
        let d = tempfile::tempdir().unwrap();
        let other = Store::sqlite(d.path()).unwrap();
        exercise(Store::sqlite(d.path()).unwrap());
        other
            .transaction(|s| {
                assert_eq!(s.events.len(), 1);
                assert_eq!(s.seq, 1);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            Store::sqlite(d.path()).unwrap().get("a").unwrap(),
            b"upload"
        );
    }
    #[test]
    fn typing_expires_with_the_process() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).unwrap();
        a.transaction(|s| {
            s.extra.messages["typing"] = json!([1]);
            Ok(())
        })
        .unwrap();
        let b = Store::sqlite(d.path()).unwrap();
        b.transaction(|s| {
            assert!(s.extra.messages["typing"].is_null());
            s.emit("write", json!({}), None);
            Ok(())
        })
        .unwrap();
        a.transaction(|s| {
            assert_eq!(s.extra.messages["typing"], json!([1]));
            assert_eq!(s.events.len(), 1);
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn rollback_keeps_committed_prefix() {
        let a = Store::memory();
        exercise(a.clone());
        let f: Result<()> = a.transaction(|s| {
            s.emit("write", json!({}), None);
            Err(io("rollback"))
        });
        assert!(f.is_err());
        a.transaction(|s| {
            assert_eq!(s.events.len(), 1);
            assert_eq!(s.seq, 1);
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn writers() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).unwrap();
        let b = Store::sqlite(d.path()).unwrap();
        let writers = [a.clone(), b].map(|db| {
            std::thread::spawn(move || {
                for _ in 0..15 {
                    db.transaction(|s| {
                        s.emit("write", json!({}), None);
                        Ok(())
                    })
                    .unwrap()
                }
            })
        });
        for w in writers {
            w.join().unwrap();
        }
        a.transaction(|s| {
            assert_eq!(s.seq, 30);
            assert_eq!(s.events.len(), 30);
            Ok(())
        })
        .unwrap();
    }
}
