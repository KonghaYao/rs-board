//! An offline-first CLI backed by ordinary SQLite notes and a durable outbox.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::json;
use sqlite_sync::{Row, Schema, client::Client};
use std::{
    env,
    io::{self, Write},
};

const USAGE: &str = "usage: notes DATABASE add ID TITLE BODY COLOR | set ID FIELD VALUE | delete ID | import SOURCE_DB | list | status | conflicts | dismiss OP | sync BASE_URL | reseed BASE_URL";
const ADD: &str = "INSERT INTO notes(id,title,body,color) VALUES(?,?,?,?)";

#[derive(Serialize)]
struct Note {
    id: String,
    title: String,
    body: String,
    color: String,
}

fn read(path: &str, mut consume: impl FnMut(Note) -> Result<()>) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare("SELECT id,title,body,color FROM notes ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        consume(Note {
            id: row.get(0)?,
            title: row.get(1)?,
            body: row.get(2)?,
            color: row.get(3)?,
        })?;
    }
    Ok(())
}

// Stream JSON arrays so inspecting a large replica or draft queue does
// not require constructing the entire response in memory.
fn array<T: Serialize>(
    walk: impl FnOnce(&mut dyn FnMut(T) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    out.write_all(b"[")?;
    let mut first = true;
    walk(&mut |item| {
        if !first {
            out.write_all(b",")?;
        }
        first = false;
        serde_json::to_writer(&mut out, &item)?;
        Ok(())
    })?;
    out.write_all(b"]\n")?;
    out.flush()?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [path, action, params @ ..] = args.as_slice() else {
        anyhow::bail!(USAGE);
    };
    let dataset = env::var("SYNC_DATASET").unwrap_or_else(|_| "notes".into());
    let mut client = Client::open(path, Schema::notes(), &dataset)?;
    let result = match (action.as_str(), params) {
        ("add", [id, title, body, color]) => {
            let op = client.write(|tx| {
                tx.execute(ADD, (id, title, body, color))?;
                Ok(())
            })?;
            json!({"op":op})
        }
        ("import", [source]) => {
            // An explicit, insert-only batch. Never interpret absent rows as deletes.
            let db = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut stmt = db.prepare("SELECT id,title,body,color FROM notes ORDER BY id")?;
            let source = stmt.query_map([], |r| {
                let mut row = Row::new();
                for field in ["title", "body", "color"] {
                    row.insert(field.to_owned(), Some(r.get::<_, String>(field)?));
                }
                Ok((r.get::<_, String>(0)?, row))
            })?;
            json!(client.import("notes", source.map(|r| r.map_err(Into::into)))?)
        }
        ("set", [id, field, value]) => {
            ensure!(
                matches!(field.as_str(), "title" | "body" | "color"),
                "expected title, body or color"
            );
            let op = client.write(|tx| {
                ensure!(
                    tx.execute(
                        &format!("UPDATE notes SET {field}=? WHERE id=?"),
                        (value, id)
                    )? == 1,
                    "no such note"
                );
                Ok(())
            })?;
            json!({"op":op})
        }
        ("delete", [id]) => {
            let op = client.write(|tx| {
                ensure!(
                    tx.execute("DELETE FROM notes WHERE id=?", [id])? == 1,
                    "no such note"
                );
                Ok(())
            })?;
            json!({"op":op})
        }
        ("list", []) => return array(|consume| read(path, consume)),
        ("status", []) => json!(client.status()?),
        ("conflicts", []) => return array(|consume| client.visit_conflicts(consume)),
        ("dismiss", [op]) => {
            client.dismiss(op)?;
            json!(client.status()?)
        }
        ("reseed", [url]) => {
            let token = env::var("SYNC_TOKEN").context("set SYNC_TOKEN")?;
            json!(client.reseed(url, &token).await?)
        }
        ("sync", [url]) => {
            let token = env::var("SYNC_TOKEN").context("set SYNC_TOKEN")?;
            json!(client.sync(url, &token).await?)
        }
        _ => anyhow::bail!(USAGE),
    };
    println!("{result}");
    Ok(())
}
