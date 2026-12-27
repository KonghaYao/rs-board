//! Signed provider HTTP deliveries. A delivery and all of its imports share the
//! enclosing board transaction. Redelivery is deduplicated by the provider ID.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use board_core::millis;
use ring::hmac;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

mod github;
mod jira;
pub use jira::jira_events;
mod linear;
mod plain;
mod slack;

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn id(v: &Value) -> String {
    v.as_str()
        .map(str::to_string)
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .unwrap_or_default()
}
fn nonempty<'a>(row: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| row[*k].as_str().filter(|s| !s.trim().is_empty()))
}
fn tag(labels: &mut Value, prefix: &str, name: &str) {
    let slug = providers::slug(name);
    if slug.is_empty() {
        return;
    }
    let key: String = format!("{prefix}.{slug}").chars().take(64).collect();
    labels[key] = json!(
        name.chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect::<String>()
    );
}
fn author(key: &str, user: &Value) -> Value {
    let raw = id(&user["id"]);
    let uid = if raw.is_empty() {
        nonempty(user, &["userId", "customerId", "machineUserId"]).unwrap_or("unknown")
    } else {
        &raw
    };
    let name = nonempty(
        user,
        &["name", "fullName", "displayName", "login", "username"],
    )
    .unwrap_or(uid);
    let handle = nonempty(user, &["handle", "login", "username", "displayName"]).unwrap_or(name);
    let avatar = nonempty(user, &["avatar_url", "avatarUrl", "avatar"]);
    let bot = user["isBot"] == true || user["type"] == "Bot" || user["machineUserId"].is_string();
    json!({"id":format!("{key}:user:{uid}"),"handle":handle,"name":name,"avatar":avatar,"isBot":bot})
}

fn unauthorized() -> Error {
    Error::new(401, "invalid_signature", "invalid signature")
}
fn basic_authorized(header: Option<&str>, credentials: &str) -> bool {
    let Some(value) = header else {
        return false;
    };
    let mut parts = value.split_whitespace();
    let (Some(scheme), Some(encoded), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Basic") {
        return false;
    }
    let expected = STANDARD.encode(credentials);
    encoded.as_bytes().ct_eq(expected.as_bytes()).into()
}
fn verify(platform: &str, options: &Value, r: &Request) -> Result<()> {
    let secret = providers::setting(options, "secret").ok_or_else(unauthorized)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut mac = hmac::Context::with_key(&key);
    let h = &r.headers;
    let signature = match platform {
        "slack" => {
            let ts = string(&h["x-slack-request-timestamp"]);
            let timestamp = ts.parse::<i64>().map_err(|_| unauthorized())?;
            if (millis() / 1000).abs_diff(timestamp) > 300 {
                return Err(unauthorized());
            }
            mac.update(format!("v0:{ts}:").as_bytes());
            string(&h["x-slack-signature"]).strip_prefix("v0=")
        }
        "github" => string(&h["x-hub-signature-256"]).strip_prefix("sha256="),
        "linear" => h["linear-signature"].as_str(),
        "jira" => string(&h["x-hub-signature"]).strip_prefix("sha256="),
        "plain" => {
            if let Some(credentials) = providers::setting(options, "basicAuth")
                && !basic_authorized(h["authorization"].as_str(), &credentials)
            {
                return Err(unauthorized());
            }
            let stamp = string(&r.body["webhookMetadata"]["webhookDeliveryAttemptTimestamp"]);
            let time = chrono::DateTime::parse_from_rfc3339(stamp)
                .map_err(|_| unauthorized())?
                .timestamp_millis();
            if millis().abs_diff(time) > 300_000 {
                return Err(Error::new(401, "stale_delivery", "stale delivery"));
            }
            h["plain-request-signature"].as_str()
        }
        _ => return Err(bad("unsupported provider")),
    }
    .ok_or_else(unauthorized)?;
    mac.update(&r.raw);
    let received = hex::decode(signature).map_err(|_| unauthorized())?;
    if mac.sign().as_ref().ct_eq(&received).into() {
        Ok(())
    } else {
        Err(unauthorized())
    }
}
fn external_text(event: &Value) -> String {
    let mut text = string(&event["title"]).to_owned();
    if let Some(url) = nonempty(event, &["url"]) {
        text.push('\n');
        text.push_str(url)
    }
    if let Some(body) = nonempty(event, &["body"]) {
        text.push_str("\n\n");
        text.push_str(body)
    }
    text
}
fn call(s: &mut State, key: &str, event: &Value, mut body: Value) -> Result<Value> {
    body["from"] = json!(key);
    body["author"] = event["author"].clone();
    if let Some(mentioned) = event.get("mentioned") {
        body["mentioned"] = mentioned.clone()
    }
    if let Some(input) = body["text"].as_str() {
        let mut text = input.replace('\0', "");
        if text.trim().is_empty()
            && !body["attachments"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            text = "(no text)".into();
        }
        if text.encode_utf16().count() > 10000 {
            let mut n = 0;
            text = text
                .chars()
                .take_while(|c| {
                    n += c.len_utf16();
                    n < 10000
                })
                .collect();
            text.push('…')
        }
        body["text"] = json!(text);
    }
    let request = Request::new("POST", "/sync/imports")
        .as_user("board:sync", None)
        .with_body(body);
    imports::apply(s, &request, true)
}

fn lifecycle(
    s: &mut State,
    key: &str,
    event: &Value,
    uid: &str,
    channel: &str,
    root: Option<String>,
) -> Result<()> {
    let ext = string(&event["thread"]);
    let root = if let Some(root) = root {
        let Some(m) = s.messages.get(&root).filter(|v| !v.deleted) else {
            return Ok(());
        };
        let mut set = json!({});
        for (k, v) in event["labels"].as_object().into_iter().flatten() {
            if m.labels.get(k).map(String::as_str) != v.as_str() {
                set[k] = v.clone()
            }
        }
        let unset: Vec<_> = m
            .labels
            .keys()
            .filter_map(|k| {
                let remove = strings(&event["unset"]).contains(&k.as_str())
                    || strings(&event["owns"]).iter().any(|p| k.starts_with(p));
                (remove && event["labels"][k].is_null()).then(|| k.to_string())
            })
            .collect();
        let edit = event["retitled"] == true
            && m.from.as_deref() == Some(key)
            && m.origin["thread"] == ext
            && m.text != external_text(event);
        let origin = m.origin.clone();
        if set != json!({}) || !unset.is_empty() {
            call(
                s,
                key,
                event,
                json!({"op":"labels","message":root,"set":set,"unset":unset}),
            )?;
        }
        if edit {
            call(
                s,
                key,
                event,
                json!({"op":"edit","origin":origin,"text":external_text(event)}),
            )?;
        }
        root
    } else {
        if event["createRoot"] != true || channel.is_empty() {
            return Ok(());
        }
        let origin = json!({"thread":ext,"channel":event["channel"],"message":format!("lifecycle:{uid}"),"context":null,"subthread":null});
        let response = call(
            s,
            key,
            event,
            json!({"op":"post","id":uid,"channel":channel,"text":external_text(event),"origin":origin,"labels":event["labels"]}),
        )?;
        required(&response, "message")?.to_owned()
    };
    if let Some(reply) = nonempty(event, &["reply"]) {
        call(
            s,
            key,
            event,
            json!({"op":"post","id":format!("{uid}:1"),"text":reply,"re":root}),
        )?;
    }
    Ok(())
}
fn mirror(s: &mut State, key: &str, event: &Value, uid: &str, channel: &str) -> Result<()> {
    let ext = required(event, "thread")?;
    let root = receipts::locate(s, ext, None);
    let kind = required(event, "kind")?;
    if kind == "lifecycle" {
        return lifecycle(s, key, event, uid, channel, root);
    }
    let msg = required(event, "message")?;
    let origin = json!({"channel":event["channel"],"thread":ext,"subthread":event["subthread"],"message":msg,"context":event["context"]});
    let found = receipts::locate(s, ext, Some(msg));
    match kind {
        "message" => {
            if found.is_some() {
                return Ok(());
            }
            let mut write = json!({"op":"post","id":uid,"text":event["text"],"origin":origin});
            if let Some(files) = event.get("attachments") {
                write["attachments"] = files.clone()
            }
            if let Some(id) = root {
                let parent = event["parent"]
                    .as_str()
                    .and_then(|parent| receipts::locate(s, ext, Some(parent)));
                write["re"] = json!(parent.unwrap_or(id))
            } else if !channel.is_empty() {
                write["channel"] = json!(channel)
            } else {
                return Ok(());
            }
            call(s, key, event, write)?;
        }
        "edited" if found.is_some() => {
            call(
                s,
                key,
                event,
                json!({"op":"edit","origin":origin,"text":event["text"]}),
            )?;
        }
        "deleted" if found.is_some() => {
            call(s, key, event, json!({"op":"delete","origin":origin}))?;
        }
        "reaction" if found.is_some() => {
            call(
                s,
                key,
                event,
                json!({"op":"react","origin":origin,"emoji":event["emoji"],"remove":event["added"]!=true}),
            )?;
        }
        _ => {}
    }
    Ok(())
}
struct Pending {
    id: String,
    event: Value,
    channel: String,
    following: bool,
    attachments: Vec<Attachment>,
}

/// The verified provider payload and its pending events. Only the installation
/// being called and the relevant thread lookups leave the storage transaction.
pub struct Webhook {
    key: String,
    platform: String,
    options: Value,
    raw: Value,
    answer: Value,
    events: Vec<Pending>,
    files: BTreeMap<String, Vec<u8>>,
}
impl Webhook {
    pub fn read(s: &State, r: &Request, key: &str) -> Result<Self> {
        let cfg = config(s);
        let options = cfg
            .get(key)
            .ok_or_else(|| Error::new(404, "not_found", "unknown webhook"))?;
        let platform = options["platform"].as_str().unwrap_or(key);
        verify(platform, options, r)?;
        let b = &r.body;
        if !b.is_object() {
            return Err(bad("invalid body"));
        }
        let mut webhook = Self {
            key: key.into(),
            platform: platform.into(),
            options: options.clone(),
            raw: b.clone(),
            answer: json!({"ok":true}),
            events: Vec::new(),
            files: BTreeMap::new(),
        };
        if platform == "slack" && b["type"] == "url_verification" {
            webhook.answer = json!({"challenge":b["challenge"]});
            return Ok(webhook);
        }
        let (dedupe, events) = match platform {
            "github" => (
                r.headers["x-github-delivery"].as_str(),
                github::events(s, key, b, string(&r.headers["x-github-event"])),
            ),
            "slack" => (
                b["event_id"].as_str(),
                slack::event(s, key, b).into_iter().collect(),
            ),
            "linear" => (
                r.headers["linear-delivery"].as_str(),
                linear::events(s, key, b),
            ),
            "plain" => (b["id"].as_str(), plain::events(s, key, b)),
            "jira" => (
                r.headers["x-atlassian-webhook-identifier"].as_str(),
                jira_events(key, options["site"].as_str().unwrap_or(key), b),
            ),
            _ => return Err(bad("unsupported provider")),
        };
        let delivery = dedupe
            .map(str::to_string)
            .unwrap_or_else(|| hex::encode(Sha256::digest(&r.raw)));
        for (n, event) in events.into_iter().enumerate() {
            if let Some(bot) = options["botUserId"].as_str()
                && event["author"]["id"] == format!("{key}:user:{bot}")
            {
                continue;
            }
            let source = required(&event, "channel")?
                .split_once(':')
                .map(|v| v.1)
                .unwrap_or_default();
            let route = &options["channels"][source];
            let channel = route
                .as_str()
                .or_else(|| route["channel"].as_str())
                .or_else(|| options["channel"].as_str())
                .unwrap_or_default();
            let following = receipts::owner(s, required(&event, "thread")?).is_some();
            let id = if n == 0 {
                delivery.clone()
            } else {
                format!("{delivery}:{n}")
            };
            let uid = inbox::event_id(key, &id);
            if s.extra.sync["inboxes"]["board:sync"][key]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| row["id"] == uid)
            {
                continue;
            }
            webhook.events.push(Pending {
                id,
                event,
                channel: channel.into(),
                following,
                attachments: Vec::new(),
            });
        }
        Ok(webhook)
    }
    /// Resolve channels, enrich events and download attachments without
    /// touching board state. Downloaded bytes stay here until the caller has
    /// written them to the attachment store outside its transaction.
    pub async fn prepare(&mut self) -> Result<()> {
        let mut files = BTreeMap::new();
        for pending in &mut self.events {
            if pending.channel.is_empty() && self.platform == "slack" {
                for (key, value) in self.options["channels"].as_object().into_iter().flatten() {
                    if key.starts_with('#')
                        && providers::channel(&self.key, &self.options, key).await?
                            == pending.event["channel"]
                    {
                        pending.channel = value
                            .as_str()
                            .or_else(|| value["channel"].as_str())
                            .unwrap_or_default()
                            .to_string();
                        break;
                    }
                }
            }
            if pending.channel.is_empty() && !pending.following {
                continue;
            }
            providers::enrich(&self.key, &self.platform, &self.options, &mut pending.event).await;
            let prepared =
                providers::prepare_files(&self.platform, &self.options, &mut pending.event).await?;
            pending.attachments = prepared.attachments;
            for (id, data) in prepared.writes {
                files.insert(id, data);
            }
        }
        self.files = files;
        Ok(())
    }
    /// Attachment bytes ready to be written by the caller outside the board
    /// transaction, keyed by attachment id.
    pub fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }
    pub fn apply(self, s: &mut State) -> Result<Value> {
        for Pending {
            id,
            event,
            channel,
            attachments,
            ..
        } in self.events
        {
            if channel.is_empty() && receipts::owner(s, required(&event, "thread")?).is_none() {
                continue;
            }
            let rows = inbox::push(
                s,
                "board:sync",
                &self.key,
                &[json!({"id":id,"event":event,"raw":self.raw})],
                true,
            )?;
            if let Some(row) = rows.first() {
                for file in attachments {
                    s.extra.uploaded_by[&file.id] = json!("board:sync");
                    s.attachments.insert(file.id.clone(), file);
                }
                mirror(s, &self.key, &event, required(row, "id")?, &channel)?
            }
        }
        Ok(self.answer)
    }
}
pub(crate) fn receive(s: &mut State, r: &Request, key: &str) -> Result<Value> {
    Webhook::read(s, r, key)?.apply(s)
}

/// Find the platform thread when a reaction only names the individual message.
fn thread_of<'a>(s: &'a State, channel: &str, message: &str) -> Option<&'a str> {
    let prefix = format!("{channel}:");
    s.extra.sync["byMessage"]
        .as_object()?
        .iter()
        .find_map(|(thread, ids)| {
            (thread.starts_with(&prefix) && ids[message].is_string()).then_some(thread.as_str())
        })
}
