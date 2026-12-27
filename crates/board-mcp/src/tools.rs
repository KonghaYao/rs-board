//! Native board operations for trusted local stdio clients.
mod args;
mod claims;
#[cfg(test)]
mod tests;

pub use args::list;
pub(super) use args::parse;
use rs_board::Client;
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;

type Result<T> = std::result::Result<T, Value>;

// rmcp transports allow 16 MiB lines. Its structured results carry both
// the object and an escaped JSON fallback. Leave room for both and framing.
const READ_BYTES: usize = 4 * 1024 * 1024;

struct Budget(usize);

impl std::io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(std::io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn oversized() -> Value {
    json!({"code":"page_too_large","message":"Board page exceeds the stdio budget. Request fewer items."})
}

fn invalid(message: impl AsRef<str>) -> Value {
    json!({"code":"invalid_arguments","message":message.as_ref()})
}

fn board_error(err: rs_board::Error) -> Value {
    match err.code() {
        Some(code) => json!({"code":code,"message":err.to_string()}),
        None => json!({"code":"board_error","message":"Board request failed"}),
    }
}

// A local SDK request decodes percent escapes before routing. Never interpolate
// an externally supplied id into a path before checking it's a message id.
fn message_id(id: &str) -> Result<&str> {
    if !(1..=16).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("expected a numeric message id"));
    }
    Ok(id)
}

fn actor(client: &Client, profile: &str) -> Result<String> {
    let binding = client.local_request("GET", "/me").map_err(board_error)?;
    let principal = binding.principal();
    let profile = profile
        .strip_prefix(&format!("{principal}+"))
        .unwrap_or(profile);
    Ok(format!("{principal}+{}", profile.to_ascii_lowercase()))
}

#[cfg(test)]
pub async fn call(client: &Client, name: &str, args: Value) -> Result<Value> {
    execute(client, name, parse(name, args)?).await
}

pub(super) async fn execute(client: &Client, name: &str, mut args: Value) -> Result<Value> {
    if client.local_board().is_none() {
        return Err(invalid("expected a local board"));
    }
    if let Some(s) = args["assignee"].as_str() {
        let target = actor(client, s)?;
        args.as_object_mut().unwrap().remove("assignee");
        args["for"] = json!(target);
    }
    match name {
        "channels" | "read" | "search" | "inbox" | "tasks" | "activity" => {
            read(client, name, args).await
        }
        "events" | "wait" => events(client, name, &args).await,
        "post" | "reply" => client.send("/messages", args).await.map_err(board_error),
        "task_create" => client.send("/tasks", args).await.map_err(board_error),
        "task_update" => {
            let body = args.as_object_mut().unwrap();
            let id = body.remove("id").unwrap();
            let action = body.remove("action").unwrap();
            let action = match action.as_str().unwrap() {
                "unassign" => {
                    body.insert("for".into(), Value::Null);
                    "assign"
                }
                action => action,
            };
            let id = message_id(id.as_str().unwrap())?;
            client
                .send(&format!("/tasks/{id}/{action}"), args)
                .await
                .map_err(board_error)
        }
        _ => claims::run(client, name, &args).await,
    }
}

async fn read(client: &Client, name: &str, mut args: Value) -> Result<Value> {
    let path = match name {
        "channels" => "/channels".to_owned(),
        "read" => match args.as_object_mut().unwrap().remove("id") {
            Some(id) => format!("/messages/{}", message_id(id.as_str().unwrap())?),
            None => "/messages".to_owned(),
        },
        "search" => "/threads".to_owned(),
        "inbox" => "/me/inbox".to_owned(),
        "tasks" => "/tasks".to_owned(),
        "activity" => "/tasks/activity".to_owned(),
        _ => unreachable!(),
    };
    let query = {
        let mut params = Serializer::new(String::new());
        params.append_pair("limit", &args["limit"].as_u64().unwrap_or(25).to_string());
        for (key, v) in args.as_object().unwrap() {
            if key == "limit" {
                continue;
            }
            let key = if key == "needsId" { "needs" } else { key };
            if let Some(v) = v.as_str() {
                params.append_pair(key, v);
            } else {
                params.append_pair(key, &v.to_string());
            }
        }
        params.finish()
    };
    let page = client
        .get(&format!("{path}?{query}"))
        .await
        .map_err(board_error)?;
    serde_json::to_writer(Budget(READ_BYTES), &page).map_err(|_| oversized())?;
    Ok(page)
}

async fn events(client: &Client, name: &str, args: &Value) -> Result<Value> {
    let limit = args["limit"].as_u64().unwrap_or(25) as usize;
    let ms = args["waitMs"]
        .as_u64()
        .unwrap_or(if name == "wait" { 30_000 } else { 0 });
    let query = {
        let mut params = Serializer::new(String::new());
        params.append_pair("after", args["after"].as_str().unwrap());
        if let Some(ch) = args["channel"].as_str() {
            params.append_pair("channel", ch);
        }
        params.append_pair("wait", &(ms as f64 / 1_000.0).to_string());
        params.finish()
    };
    let page = client
        .get(&format!("/events?{query}"))
        .await
        .map_err(board_error)?;
    event_page(page, limit, Budget(READ_BYTES))
}

fn event_page(mut page: Value, limit: usize, mut budget: Budget) -> Result<Value> {
    // The native feed scans up to 200 records, including hidden records.
    // Advance to its cursor unless there are visible entries still to deliver.
    if let Some(rows) = page["events"].as_array_mut() {
        let count = rows
            .iter()
            .take(limit)
            .take_while(|row| serde_json::to_writer(&mut budget, row).is_ok())
            .count();
        if count < rows.len() {
            if count == 0 {
                return Err(oversized());
            }
            rows.truncate(count);
            page["cursor"] = rows[count - 1]["cursor"].clone();
        }
    }
    Ok(page)
}
