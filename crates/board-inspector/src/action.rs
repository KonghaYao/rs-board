//! Translate native form controls to the same HTTP requests as Board clients.
use super::*;
use axum::{
    extract::{FromRequest, Multipart},
    response::Redirect,
};
use std::collections::BTreeMap;

fn invalid(e: impl ToString) -> Error {
    Error::new(400, "invalid_form", e.to_string())
}
#[derive(Default)]
struct Form {
    fields: BTreeMap<String, String>,
    files: Vec<(String, String, axum::body::Bytes)>,
}
impl Form {
    fn get(&self, key: &str) -> &str {
        self.fields.get(key).map(String::as_str).unwrap_or("")
    }
    fn flag(&self, key: &str) -> bool {
        !self.get(key).is_empty()
    }
    fn set(&self, body: &mut Value, keys: &[&str]) {
        for k in keys {
            if self.flag(k) {
                body[k] = json!(self.get(k))
            }
        }
    }
    fn number(&self, body: &mut Value, k: &str) -> Result<()> {
        if self.flag(k) {
            body[k] = json!(self.get(k).parse::<u64>().map_err(invalid)?)
        }
        Ok(())
    }
    fn json(&self, key: &str) -> Result<Value> {
        serde_json::from_str(self.get(key)).map_err(invalid)
    }
    fn needs(&self) -> Vec<&str> {
        self.get("needs")
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .collect()
    }
    fn labels(&self) -> Result<Value> {
        let mut labels = json!({});
        for part in self
            .get("labels")
            .split([',', '\n'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            let (key, value) = part
                .split_once('=')
                .ok_or_else(|| invalid("labels look like status=open, team=ops"))?;
            labels[key.trim()] = json!(value.trim())
        }
        Ok(labels)
    }
    async fn read(req: Request) -> Result<Self> {
        let mut form = Self::default();
        if header_value(req.headers(), "content-type").starts_with("multipart/form-data") {
            let mut data = Multipart::from_request(req, &()).await.map_err(invalid)?;
            while let Some(part) = data.next_field().await.map_err(invalid)? {
                let key = part.name().unwrap_or("").to_owned();
                if key == "file" {
                    let name = part.file_name().unwrap_or("").to_owned();
                    if !name.is_empty() {
                        let mime = part
                            .content_type()
                            .unwrap_or("application/octet-stream")
                            .to_owned();
                        form.files
                            .push((name, mime, part.bytes().await.map_err(invalid)?));
                    }
                } else {
                    form.fields.insert(key, part.text().await.map_err(invalid)?);
                }
            }
        } else {
            let data = to_bytes(req.into_body(), MAX_JSON).await.map_err(invalid)?;
            form.fields = url::form_urlencoded::parse(&data).into_owned().collect();
        }
        Ok(form)
    }

    async fn compose(&mut self, s: &Session) -> Result<Value> {
        let mut data = json!({"text":self.get("text").replace("\r\n","\n")});
        self.set(&mut data, &["channel", "re", "id"]);
        if self.flag("noSync") {
            data["noSync"] = json!(true)
        }
        if self.flag("labels") {
            data["labels"] = self.labels()?
        }
        let route = match self.get("action") {
            "schedule" => {
                self.set(&mut data, &["in", "at", "every", "until", "for"]);
                self.number(&mut data, "times")?;
                "/schedules"
            }
            "task" => {
                self.set(&mut data, &["for"]);
                data["needs"] = json!(self.needs());
                "/tasks"
            }
            _ => "/messages",
        };
        let attachments = self.upload(s).await?;
        if !attachments.is_empty() {
            data["attachments"] = json!(attachments)
        }
        s.post(route, data).await
    }

    async fn upload(&mut self, s: &Session) -> Result<Vec<Value>> {
        let mut attachments = Vec::new();
        for (name, mime, data) in std::mem::take(&mut self.files) {
            let uploaded = s
                .send(
                    s.request(Method::POST, "/attachments")
                        .header("x-board-filename", enc(&name))
                        .header("content-type", mime)
                        .body(data),
                )
                .await?;
            attachments.push(uploaded["attachment"]["id"].clone())
        }
        Ok(attachments)
    }

    // Uploading a Board file and attaching it to the project are separate
    // transactions. Reject stale or forbidden forms before creating a file.
    async fn project_upload(&mut self, s: &Session, version: &Value) -> Result<Value> {
        if self.files.len() != 1 || self.flag("value") {
            return Err(invalid("select one file or enter one attachment ID"));
        }
        let id = projects::segment(self.get("id"))?;
        let data = s.get(&format!("/projects/{id}")).await?;
        let p = &data["project"];
        if p["archived"] == true {
            return Err(Error::new(
                409,
                "project_archived",
                "restore the project before editing",
            ));
        }
        if !projects::editable(p) {
            return Err(Error::new(
                403,
                "forbidden",
                "insufficient project permissions",
            ));
        }
        if p["version"] != *version {
            return Err(Error::new(
                409,
                "project_conflict",
                "project changed, reload before editing",
            ));
        }
        if self.flag("resource")
            && !list(p, "resources")
                .iter()
                .any(|r| r["id"] == self.get("resource"))
        {
            return Err(Error::new(
                404,
                "resource_not_found",
                "project resource not found",
            ));
        }
        Ok(self.upload(s).await?.remove(0))
    }

    async fn project(&mut self, s: &Session, action: &str) -> Result<Option<String>> {
        let mut path = "/projects".to_owned();
        let mut uploaded = None;
        let mut body = json!({});
        if action != "create" {
            let id = projects::segment(self.get("id"))?;
            path.push_str(&format!("/{id}"));
            body["ifVersion"] = json!(self.get("ifVersion").parse::<u64>().map_err(invalid)?);
        }
        match action {
            "create" | "edit" => {
                for key in ["name", "description", "instructions"] {
                    body[key] = json!(self.get(key).replace("\r\n", "\n"));
                }
            }
            "archive" | "restore" | "pin" | "unpin" => path.push_str(&format!("/{action}")),
            "members" => {
                path.push_str("/members");
                self.set(&mut body, &["principal", "role"]);
            }
            "move" => {
                let rid = projects::segment(self.get("resource"))?;
                let (destination, version) = self
                    .get("destination")
                    .split_once(':')
                    .ok_or_else(|| invalid("choose a destination project"))?;
                let destination = projects::segment(destination)?;
                body["destination"] = json!(destination);
                body["destinationVersion"] = json!(version.parse::<u64>().map_err(invalid)?);
                s.post(&format!("{path}/resources/{rid}/move"), body)
                    .await?;
                return Ok(Some(format!("/projects/{destination}")));
            }
            "resource" | "remove" => {
                path.push_str("/resources");
                if self.flag("resource") || action == "remove" {
                    let rid = projects::segment(self.get("resource"))?;
                    path.push_str(&format!("/{rid}"));
                }
                if action == "remove" {
                    path.push_str("/remove");
                } else {
                    self.set(&mut body, &["name", "kind"]);
                    body["value"] = match self.get("kind") {
                        "attachment" if !self.files.is_empty() => {
                            let file = self.project_upload(s, &body["ifVersion"]).await?;
                            uploaded = file.as_str().map(str::to_owned);
                            file
                        }
                        "attachment" if !self.flag("value") => json!(self.get("current")),
                        "thread" => json!(self.get("value").trim().trim_start_matches('#')),
                        _ => json!(self.get("value").replace("\r\n", "\n")),
                    };
                    if self.get("kind") == "rule" {
                        body["globs"] = json!(
                            self.get("globs")
                                .lines()
                                .map(str::trim)
                                .filter(|g| !g.is_empty())
                                .collect::<Vec<_>>()
                        );
                    }
                }
            }
            _ => return Err(invalid("unknown project action")),
        }
        let result = s.post(&path, body).await.map_err(|mut e| {
            if let Some(id) = uploaded {
                e.details = Box::new(json!({"hint":format!("Board uploaded attachment {id}. Refresh the project and reuse this ID if the file is missing.")}));
            }
            e
        })?;
        if action == "create" || self.flag("openProject") {
            let id = projects::segment(field(&result["project"], "id"))?;
            if action == "create" && self.flag("attach") {
                return Ok(Some(format!(
                    "/projects/{id}?attach={}",
                    enc(self.get("attach"))
                )));
            }
            return Ok(Some(format!("/projects/{id}")));
        }
        Ok(None)
    }

    async fn task(&self, s: &Session, id: &str, action: &str) -> Result<()> {
        let mut data = json!({});
        let claim = s.claim(id);
        if matches!(action, "renew" | "release" | "complete" | "fail" | "block") && !claim.is_null()
        {
            data["epoch"] = claim["epoch"].clone();
            data["token"] = claim["token"].clone();
        }
        match action {
            "renew" | "claim" => self.number(&mut data, "lease")?,
            "complete" => self.set(&mut data, &["result"]),
            "block" | "cancel" | "fail" => self.set(&mut data, &["reason", "kind"]),
            "assign" => {
                data["for"] = if self.flag("for") {
                    json!(self.get("for"))
                } else {
                    Value::Null
                }
            }
            "needs" => data["needs"] = json!(self.needs()),
            "reopen" | "release" | "unblock" => {}
            _ => return Err(invalid("unknown task action")),
        }
        let answer = s
            .post(&format!("/tasks/{}/{action}", enc(id)), data)
            .await?;
        let key = s.claim_key(id);
        let mut claims = s.inspector.claims.lock().unwrap();
        if action == "claim" {
            claims.insert(key, answer["claim"].clone());
        } else if matches!(action, "block" | "cancel" | "release" | "fail" | "complete") {
            claims.remove(&key);
        }
        Ok(())
    }

    async fn attachment(&self, s: &Session) -> Result<Response> {
        let response = s
            .request(
                Method::GET,
                &format!("/attachments/{}", enc(self.get("id"))),
            )
            .send()
            .await
            .map_err(unreachable)?;
        let name = enc(self.get("name"));
        let mime = header_value(response.headers(), "content-type").to_owned();
        Ok((
            response.status(),
            [
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename*=UTF-8''{name}"),
                ),
                (header::CONTENT_TYPE, mime),
            ],
            Body::from_stream(response.bytes_stream()),
        )
            .into_response())
    }
}

pub(super) async fn handle(s: &Session, req: Request) -> Result<Response> {
    let mut form = Form::read(req).await?;
    if !s.authorized(form.get("token")) {
        return Err(Error::new(403, "forbidden", DENIED));
    }
    let mut next = form.get("next").to_owned();
    if !next.starts_with('/')
        || next.starts_with("//")
        || next.contains(['\r', '\n', '\\'])
        || HeaderValue::from_str(&next).is_err()
    {
        next = "/".into()
    }
    let id = form.get("id").to_owned();
    let op = form.get("action").to_owned();
    if !matches!(op.as_str(), "profile" | "attachment") {
        s.writer()?;
    }
    let message = |verb: &str| format!("/messages/{}/{verb}", enc(&id));
    let mut body = json!({});
    match op.as_str() {
        "profile" => {
            let mut profile = form.get("profile").trim().to_string();
            if !profile.is_empty() && form.flag("avatar") {
                profile.push_str(";avatar=");
                profile.push_str(&json!(form.get("avatar")).to_string());
            }
            let mut response = Redirect::to(&next).into_response();
            let value = URL_SAFE_NO_PAD.encode(profile);
            response.headers_mut().append(
                header::SET_COOKIE,
                HeaderValue::from_str(&format!(
                    "board-profile={value}; Path={}; SameSite=Strict; HttpOnly",
                    s.cookie_path()
                ))
                .unwrap(),
            );
            return Ok(response);
        }
        "channel" | "rename" => {
            let channel = form.get("channel");
            if op == "rename" {
                s.post(
                    "/channels/rename",
                    json!({"from":form.get("from"),"to":channel}),
                )
                .await?;
            } else {
                s.post("/channels", json!({"path":channel})).await?;
            }
            next = format!("/c/{}", enc(channel));
        }
        "post" | "schedule" | "task" => {
            let sent = form.compose(s).await?;
            if op == "schedule" {
                next = "/schedules".into()
            } else if !form.flag("re") {
                let root = if op == "task" {
                    &sent["task"]
                } else {
                    &sent["message"]
                };
                next = format!(
                    "/c/{}?thread={}",
                    enc(form.get("channel")),
                    enc(field(root, "id"))
                );
            }
        }
        "attachment" => return form.attachment(s).await,
        "edit" | "delete" => {
            form.number(&mut body, "revision")?;
            if op == "edit" {
                body["text"] = json!(form.get("text").replace("\r\n", "\n"));
            }
            s.post(&message(&op), body).await?;
        }
        "react" | "unreact" => {
            s.post(
                &message("reactions"),
                json!({"emoji":form.get("emoji"),"remove":op=="unreact"}),
            )
            .await?;
        }
        "set" | "unset" => {
            let key = form.get("key");
            if op == "set" {
                body["set"] = json!({(key):form.get("value")})
            } else {
                body["unset"] = json!([key]);
            }
            s.post(&message("labels"), body).await?;
        }
        "follow" | "unfollow" => {
            form.set(&mut body, &["thread", "channel"]);
            s.post(&format!("/me/inbox/{op}"), body).await?;
        }
        "add" | "remove" | "read" | "unread" | "snooze" | "wake" => {
            let mut data = json!({"id":id});
            let route = match op.as_str() {
                "add" => "/me/inbox",
                "remove" => "/me/inbox/remove",
                "read" | "unread" => {
                    data["unread"] = json!(op == "unread");
                    "/me/inbox/read"
                }
                _ => {
                    data["until"] = if op == "wake" {
                        Value::Null
                    } else {
                        let minutes = form.get("minutes").parse::<u32>().map_err(invalid)?;
                        json!(
                            (chrono::Utc::now() + chrono::Duration::minutes(minutes.into()))
                                .to_rfc3339()
                        )
                    };
                    "/me/inbox/snooze"
                }
            };
            s.post(route, data).await?;
        }
        "unschedule" => {
            s.post(&format!("/schedules/{}/cancel", enc(&id)), body)
                .await?;
        }
        "make-task" => {
            s.post("/tasks", json!({"re":id})).await?;
        }
        "schema" => {
            form.set(&mut body, &["name", "description"]);
            form.number(&mut body, "version")?;
            body["schema"] = form.json("schema")?;
            s.post("/schemas", body).await?;
        }
        "grant" | "update" | "revoke" => {
            let mut body = if op == "revoke" {
                json!({})
            } else {
                form.json("grant")?
            };
            if form.flag("lockMeOut") {
                body["lockMeOut"] = json!(true)
            }
            let path = if op == "grant" {
                "/grants".to_string()
            } else {
                format!("/grants/{}/{op}", enc(&id))
            };
            s.post(&path, body).await?;
        }
        op if op.starts_with("project-") => {
            if let Some(location) = form.project(s, &op[8..]).await? {
                next = location;
            }
        }
        op if op.starts_with("task-") => form.task(s, &id, &op[5..]).await?,
        _ => return Err(invalid("unknown action")),
    }
    Ok(Redirect::to(&next).into_response())
}
