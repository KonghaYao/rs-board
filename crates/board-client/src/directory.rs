//! Multi-request channel creation and actor lookup.
use super::*;
use board_core::Error;
use std::collections::HashSet;

fn unique(values: &Value, lower: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .as_array()
        .map_or_else(|| vec![values], |v| v.iter().collect())
        .into_iter()
        .filter_map(Value::as_str)
        .map(|v| {
            if lower {
                v.to_lowercase()
            } else {
                v.to_owned()
            }
        })
        .filter(|v| seen.insert(v.clone()))
        .collect()
}
fn page(mut body: Value) -> Value {
    if body.get("next").is_none() {
        body["next"] = Value::Null
    }
    body
}
impl Board {
    pub async fn channels(&self, filter: Value) -> Result<Value> {
        Ok(page(self.query("/channels", filter).await?))
    }
    /// A name query returns every match, de-duplicated across IDs and handles.
    pub async fn actors(&self, mut filter: Value) -> Result<Value> {
        if ["id", "handle", "bare"]
            .iter()
            .all(|k| filter.get(k).is_none())
        {
            return Ok(page(self.query("/actors", filter).await?));
        }
        let ids = unique(&filter["id"], false);
        let handles = unique(&filter["handle"], true);
        let names = unique(&filter["bare"], true);
        if let Some(obj) = filter.as_object_mut() {
            obj.retain(|k, _| k == "prefix");
        }
        let wanted: HashSet<_> = ids.iter().map(String::as_str).collect();
        let mut results = vec![];
        let mut seen = HashSet::new();
        let mut cursor = Value::Null;
        if ids.is_empty() && handles.is_empty() && names.is_empty() {
            cursor = self.query("/actors", json!({"limit":1})).await?["cursor"].take();
        }
        for (key, items) in [("id", &ids), ("handle", &handles), ("bare", &names)] {
            'batches: for batch in items.chunks(100) {
                let mut query = filter.clone();
                if key != "id" {
                    query["limit"] = json!(500);
                }
                query[key] = json!(batch);
                loop {
                    let response = self.query("/actors", query.clone()).await?;
                    cursor = response["cursor"].clone();
                    let mut unfiltered = false;
                    for actor in response["actors"].as_array().into_iter().flatten() {
                        let Some(id) = actor["id"].as_str() else {
                            continue;
                        };
                        if key == "id" {
                            // Old servers return the directory even for a filtered request.
                            unfiltered |= !batch.iter().any(|name| name == id);
                            if !wanted.contains(id) {
                                continue;
                            }
                        }
                        if seen.insert(id.to_owned()) {
                            results.push(actor.clone());
                        }
                    }
                    if unfiltered {
                        break 'batches;
                    }
                    if key == "id" || response["next"].is_null() {
                        break;
                    }
                    query["after"] = response["next"].clone();
                }
            }
        }
        Ok(json!({"actors":results,"cursor":cursor,"next":null}))
    }
    /// Grant access to the caller, then close the subtree to everyone else.
    /// Re-read after both writes so concurrent changes are detected.
    pub async fn create_private_channel(&self, path: &str) -> Result<Value> {
        let me = self.whoami().await?;
        let name = me["principal"].as_str().unwrap_or_default();
        let creator = if let Some((_, user)) =
            name.split_once(":user:").filter(|(_, id)| !id.is_empty())
        {
            json!({"kind":"user","userId":user})
        } else if let Some((project, env)) = name
            .split_once(":project:")
            .and_then(|(_, v)| v.split_once(':'))
        {
            json!({"kind":"project","project":project,"environments":[env]})
        } else {
            return Err(Error::new(400,"no_own_principal",format!("A private channel lets its creator in, as a person or a project's deployment, and {name} is neither, so {path} wasn't made."))
                  .with(json!({"hint":"Make it as a person or a deployment, or make it and its grants yourself."})).into());
        };
        let pattern = format!("{path}/");
        let mut made: Vec<Value> = vec![];
        for stage in 0..=2 {
            let grants = self.grants().await?;
            let mut changed = vec![];
            let mut others = vec![];
            for g in grants.as_array().into_iter().flatten() {
                if !g["can"]
                    .as_object()
                    .is_some_and(|can| can.keys().any(|k| k == path || k.starts_with(&pattern)))
                {
                    continue;
                }
                let id = g["id"].as_str().context("Missing grant ID")?;
                if let Some(ours) = made.iter().find(|v| v["id"] == id) {
                    if ours["principals"] != g["principals"] || ours["can"] != g["can"] {
                        changed.push(id);
                    }
                } else {
                    others.push(id);
                }
            }
            if !others.is_empty() || !changed.is_empty() {
                for grant in made.iter().rev() {
                    let id = grant["id"].as_str().context("Missing own grant ID")?;
                    if let Err(e) = self.revoke_grant(id, json!({})).await {
                        if !e
                            .downcast_ref::<Error>()
                            .is_some_and(|e| e.code == "grant_lockout")
                        {
                            return Err(e);
                        }
                        self.revoke_grant(id, json!({"lockMeOut":true})).await?;
                    }
                }
                let Some((last, rest)) = others.split_last() else {
                    return Err(Error::new(409,"channel_granted",format!("{} changed while {path} was being made, so a private {path} wouldn't be yours alone: nothing was made.",changed.join(" and "))).into());
                };
                let (who, hint) = if rest.is_empty() {
                    (
                        format!("{last} already grants"),
                        format!("Revoke it first: vb grants revoke {last}"),
                    )
                } else {
                    (
                        format!("{} and {last} already grant", rest.join(", ")),
                        "Revoke them first, each with vb grants revoke <id>.".to_owned(),
                    )
                };
                return Err(Error::new(409,"channel_granted",format!("{who} in {path}, so a private {path} wouldn't be yours alone: nothing was made.")).with(json!({"hint":hint})).into());
            }
            if stage == 0 {
                for prefix in [path, &pattern] {
                    let list = self.channels(json!({"prefix":prefix,"limit":1})).await?;
                    for found in list["channels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c["path"].as_str())
                    {
                        if found == path || found.starts_with(&pattern) {
                            let message = if found == path {
                                format!("{path} is a channel already, so it stays as it is.")
                            } else {
                                format!(
                                    "{found} is a channel already, and a private {path} would close it too, so nothing was made."
                                )
                            };
                            return Err(Error::new(409,"channel_exists",message).with(json!({"hint":format!("Close it with a grant: everyone at {pattern} with 'none'.")})).into());
                        }
                    }
                }
            }
            if stage < 2 {
                let body = if stage == 0 {
                    json!({"principals":[creator],"can":{(&pattern):"all"}})
                } else {
                    json!({"principals":[{"kind":"everyone"}],"can":{(&pattern):[]}})
                };
                made.push(self.create_grant(body).await?["grant"].take());
            }
        }
        let mut result = self.create_channel(path).await?;
        result["grants"] = json!(made);
        Ok(result)
    }
}
