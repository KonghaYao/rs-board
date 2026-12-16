//! Read the caller's permissions and local projections before contacting a
//! provider. A channel looked up by name is queried again by ID, so the board
//! doesn't have to copy every raw event to resolve one channel.
use super::*;

enum Operation {
    Source {
        key: String,
        options: Value,
    },
    Synced {
        targets: Value,
        providers: Value,
    },
    Channel {
        key: String,
        input: String,
        options: Value,
    },
}
pub struct ProviderRead(Operation);

pub fn prepare_read(s: &State, r: &Request) -> Result<Option<ProviderRead>> {
    let path: Vec<_> = r.path.trim_matches('/').split('/').collect();
    let operation = match (r.method.as_str(), path.as_slice()) {
        ("GET", ["messages", id, "sync"]) => Operation::Synced {
            targets: receipts::synced(s, r, id)?,
            providers: config(s),
        },
        ("GET", ["sources", key, "read"]) | ("POST", ["sources", key, "join"]) => {
            let options = config(s)[key].take();
            if options.is_null() {
                let verb = if r.method == "GET" { "read" } else { "join" };
                return Err(Error::new(
                    404,
                    "not_synced_here",
                    format!(
                        "this board doesn't run sync entry {key}: {verb} it where its sync runs"
                    ),
                ));
            }
            if !everywhere(s, r, "manage") || !r.headers["x-board-can"].is_null() {
                return Err(forbidden("a source requires manage in every channel"));
            }
            Operation::Source {
                key: (*key).into(),
                options,
            }
        }
        ("GET", ["inbox", key]) if r.q("channel").is_some_and(|v| v.starts_with('#')) => {
            let options = config(s)[key].take();
            if options.is_null() {
                return Ok(None);
            }
            if !can_sync(s, r) || !r.headers["x-board-can"].is_null() {
                return Err(forbidden("this token can't read a sync inbox"));
            }
            Operation::Channel {
                key: (*key).into(),
                input: required(&r.query, "channel")?.into(),
                options,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(ProviderRead(operation)))
}

impl ProviderRead {
    pub fn execute(
        self,
        r: &Request,
        read_inbox: impl FnOnce(&Request) -> Result<Value>,
    ) -> Result<Value> {
        match self.0 {
            Operation::Source { key, options } => providers::source(&key, &options, r),
            Operation::Synced {
                mut targets,
                providers,
            } => {
                for row in targets["targets"].as_array_mut().into_iter().flatten() {
                    if let Some(options) = row["key"].as_str().and_then(|key| providers.get(key)) {
                        row["url"] = json!(providers::permalink(options, row))
                    }
                }
                Ok(targets)
            }
            Operation::Channel {
                key,
                input,
                options,
            } => {
                let id = providers::channel(&key, &options, &input)
                    .map_err(|err| bad(format!("can't resolve inbox channel: {err}")))?;
                let mut request = r.clone();
                request.query["channel"] = json!(id);
                read_inbox(&request)
            }
        }
    }
}
