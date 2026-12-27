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
/// Result of resolving provider reads outside the state transaction. A
/// follow-up request already carries platform IDs and needs only local state.
pub enum Resolution {
    Value(Value),
    FollowUp(Box<Request>),
}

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

fn local_synced(mut targets: Value, providers: &Value) -> Value {
    for row in targets["targets"].as_array_mut().into_iter().flatten() {
        if let Some(options) = row["key"].as_str().and_then(|key| providers.get(key)) {
            row["url"] = json!(providers::permalink_local(options, row))
        }
    }
    targets
}

/// Fill target URLs using provider lookups where needed. Slack permalinks are
/// awaited one row at a time; the state transaction is already closed.
async fn remote_synced(mut targets: Value, providers: &Value) -> Value {
    for row in targets["targets"].as_array_mut().into_iter().flatten() {
        if let Some(options) = row["key"].as_str().and_then(|key| providers.get(key)) {
            row["url"] = json!(providers::permalink(options, row).await)
        }
    }
    targets
}

impl ProviderRead {
    /// Answer a read that needs no provider network call. Slack permalinks
    /// need a provider lookup, so the synchronous path leaves their URLs null
    /// and [`ProviderRead::resolve`] fills them asynchronously.
    pub(crate) fn execute_local(self) -> Result<Value> {
        match self.0 {
            Operation::Synced { targets, providers } => Ok(local_synced(targets, &providers)),
            Operation::Source { .. } | Operation::Channel { .. } => Err(Error::new(
                501,
                "async_required",
                "provider reads must be resolved asynchronously",
            )),
        }
    }
    /// Do the provider network work outside the state transaction.
    pub async fn resolve(self, r: &Request) -> Result<Resolution> {
        match self.0 {
            Operation::Source { key, options } => providers::source(&key, &options, r)
                .await
                .map(Resolution::Value),
            Operation::Synced { targets, providers } => {
                Ok(Resolution::Value(remote_synced(targets, &providers).await))
            }
            Operation::Channel {
                key,
                input,
                options,
            } => {
                let id = providers::channel(&key, &options, &input)
                    .await
                    .map_err(|err| bad(format!("can't resolve inbox channel: {err}")))?;
                let mut request = r.clone();
                request.query["channel"] = json!(id);
                Ok(Resolution::FollowUp(Box::new(request)))
            }
        }
    }
}

/// Apply a follow-up produced by [`ProviderRead::resolve`] using only local
/// state. Follow-ups already carry platform channel IDs, so this never enters
/// provider lookup again.
pub fn apply_follow_up(s: &mut State, request: &Request) -> Result<Value> {
    debug_assert!(
        prepare_read(s, request).ok().flatten().is_none(),
        "resolved follow-up must not require another provider lookup"
    );
    handle(s, request)
}
