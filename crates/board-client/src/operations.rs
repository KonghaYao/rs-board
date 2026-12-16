//! Higher-level operations. JSON values use the public Board wire fields.
use super::*;

pub(crate) fn query_string(query: &Value) -> String {
    let mut out = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in query.as_object().into_iter().flatten() {
        match value {
            Value::Null => (),
            Value::Object(fields) => {
                for (k, v) in fields {
                    out.append_pair(
                        key,
                        &format!(
                            "{k}={}",
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.to_string())
                        ),
                    );
                }
            }
            Value::Array(v) => {
                for item in v {
                    if let Some(item) = item.as_str() {
                        out.append_pair(key, item);
                    }
                }
            }
            Value::String(v) => {
                out.append_pair(key, v);
            }
            other => {
                out.append_pair(key, &other.to_string());
            }
        }
    }
    out.finish()
}
impl Board {
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }
    pub fn url(&self) -> &str {
        &self.base
    }
    pub async fn query(&self, path: &str, query: Value) -> Result<Value> {
        self.get(&format!("{path}?{}", query_string(&query))).await
    }
    pub async fn whoami(&self) -> Result<Value> {
        self.get("/me").await
    }
    pub async fn discovery(&self) -> Result<Value> {
        self.get("").await
    }
    pub async fn create_channel(&self, path: &str) -> Result<Value> {
        self.send("/channels", json!({"path":path})).await
    }
    pub async fn rename_channel(&self, from: &str, to: &str) -> Result<Value> {
        self.send("/channels/rename", json!({"from":from,"to":to}))
            .await
    }
    pub async fn threads(&self, filter: Value) -> Result<Value> {
        self.query("/threads", filter).await
    }
    pub async fn messages(&self, filter: Value) -> Result<Value> {
        self.query("/messages", filter).await
    }
    pub async fn posted(&self, id: &str) -> Result<Value> {
        Ok(self.get(&format!("/posts/{}", part(id))).await?["message"].take())
    }
    async fn change(&self, id: &str, action: &str, body: Value) -> Result<Value> {
        self.send(&format!("/messages/{}/{action}", part(id)), body)
            .await
    }
    pub async fn edit(&self, id: &str, text: &str, revision: Option<u64>) -> Result<Value> {
        let mut body = json!({"text":text});
        if let Some(rev) = revision {
            body["revision"] = json!(rev)
        }
        self.change(id, "edit", body).await
    }
    pub async fn delete(&self, id: &str, revision: Option<u64>) -> Result<Value> {
        self.change(
            id,
            "delete",
            revision.map_or(json!({}), |v| json!({"revision":v})),
        )
        .await
    }
    pub async fn label(&self, id: &str, change: Value) -> Result<Value> {
        self.change(id, "labels", change).await
    }
    pub async fn react(&self, id: &str, emoji: &str, remove: bool) -> Result<Value> {
        let emoji = board_core::normalize_emoji(emoji).with_context(|| {
            format!("unknown emoji: {emoji} (use a short name like eyes or thumbs_up)")
        })?;
        self.change(id, "reactions", json!({"emoji":emoji,"remove":remove}))
            .await
    }
    pub async fn typing(&self, id: &str, fields: Value) -> Result<Value> {
        Ok(self.change(id, "typing", fields).await?["targets"].take())
    }
    pub async fn schedule(&self, mut fields: Value) -> Result<Value> {
        attachment_ids(&mut fields, true);
        Ok(written(self.send("/schedules", fields).await?, "schedule"))
    }
    pub async fn schedules(&self, filter: Value) -> Result<Value> {
        Ok(self.query("/schedules", filter).await?["schedules"].take())
    }
    pub async fn cancel_schedule(&self, id: &str) -> Result<Value> {
        self.send(&format!("/schedules/{}/cancel", part(id)), json!({}))
            .await
    }
    pub async fn create_task_with(&self, mut fields: Value) -> Result<Value> {
        attachment_ids(&mut fields, false);
        self.send("/tasks", fields).await
    }
    pub async fn task_action(&self, id: &str, action: &str, data: Value) -> Result<Value> {
        Ok(self
            .send(&format!("/tasks/{}/{}", part(id), part(action)), data)
            .await?["task"]
            .take())
    }
    pub async fn grants(&self) -> Result<Value> {
        Ok(self.get("/grants").await?["grants"].take())
    }
    pub async fn create_grant(&self, grant: Value) -> Result<Value> {
        self.send("/grants", grant).await
    }
    pub async fn create_grants(&self, body: Value) -> Result<Value> {
        self.send("/grants/batch", body).await
    }
    pub async fn update_grant(&self, id: &str, change: Value) -> Result<Value> {
        self.send(&format!("/grants/{}/update", part(id)), change)
            .await
    }
    pub async fn revoke_grant(&self, id: &str, options: Value) -> Result<Value> {
        self.send(&format!("/grants/{}/revoke", part(id)), options)
            .await
    }
    pub async fn explain(&self, options: Value) -> Result<Value> {
        self.query("/grants/explain", options).await
    }
    pub async fn schemas(&self) -> Result<Value> {
        Ok(self.get("/schemas").await?["schemas"].take())
    }
    pub async fn schema(&self, id: &str) -> Result<Value> {
        Ok(self.get(&format!("/schemas/{}", part(id))).await?["schema"].take())
    }
    pub async fn create_schema(&self, body: Value) -> Result<Value> {
        self.send("/schemas", body).await
    }
    pub async fn inbox(&self, filter: Value) -> Result<Value> {
        self.query("/me/inbox", filter).await
    }
    pub async fn inbox_add(&self, id: &str) -> Result<Value> {
        self.send("/me/inbox", json!({"id":id})).await
    }
    pub async fn inbox_remove(&self, id: &str) -> Result<Value> {
        self.send("/me/inbox/remove", json!({"id":id})).await
    }
    pub async fn mark(&self, id: &str, unread: bool) -> Result<Value> {
        self.send("/me/inbox/read", json!({"id":id,"unread":unread}))
            .await
    }
    pub async fn snooze(&self, id: &str, until: Option<&str>) -> Result<Value> {
        self.send("/me/inbox/snooze", json!({"id":id,"until":until}))
            .await
    }
    pub async fn follow(&self, target: Value) -> Result<Value> {
        self.send("/me/inbox/follow", target).await
    }
    pub async fn unfollow(&self, target: Value) -> Result<Value> {
        self.send("/me/inbox/unfollow", target).await
    }
    pub async fn follows(&self, filter: Value) -> Result<Value> {
        self.query("/me/inbox/follows", filter).await
    }
    pub async fn register(&self, body: Value) -> Result<Value> {
        self.send("/watchers", body).await
    }
    pub async fn watchers(&self) -> Result<Value> {
        Ok(self.get("/watchers").await?["watchers"].take())
    }
    pub async fn matches(&self, filter: Value) -> Result<Value> {
        Ok(self.query("/watchers/matches", filter).await?["matches"].take())
    }
    pub async fn ack(&self, id: &str, body: Value) -> Result<Value> {
        self.send(&format!("/watchers/matches/{}/ack", part(id)), body)
            .await
    }
    pub async fn sync(&self, id: &str) -> Result<Value> {
        self.get(&format!("/messages/{}/sync", part(id))).await
    }
    pub async fn linked(&self, url: &str) -> Result<Value> {
        self.query("/links", json!({"url":url})).await
    }
    pub async fn sync_import(&self, input: Value) -> Result<Value> {
        self.send("/sync/imports", input).await
    }
    pub async fn sync_receipt(&self, input: Value) -> Result<Value> {
        self.send("/sync/receipts", input).await
    }
    pub async fn sync_thread(&self, id: &str) -> Result<Value> {
        self.get(&format!("/sync/threads/{}", part(id))).await
    }
    pub async fn sync_find(&self, filter: Value) -> Result<Value> {
        self.query("/sync/find", filter).await
    }
    pub async fn sync_copies(&self, ids: &[&str]) -> Result<Value> {
        Ok(self.query("/sync/copies", json!({"message":ids})).await?["copies"].take())
    }
    pub async fn source_events(&self, key: &str, filter: Value) -> Result<Value> {
        self.query(&format!("/inbox/{}", part(key)), filter).await
    }
    pub async fn read_source(&self, key: &str, filter: Value) -> Result<Value> {
        self.query(&format!("/sources/{}/read", part(key)), filter)
            .await
    }
    pub async fn join_source(&self, key: &str, target: &str) -> Result<Value> {
        self.send(
            &format!("/sources/{}/join", part(key)),
            json!({"target":target}),
        )
        .await
    }
    pub async fn inbox_push(&self, key: &str, events: Value) -> Result<Value> {
        self.send(&format!("/inbox/{}", part(key)), json!({"events":events}))
            .await
    }
    pub async fn inbox_next(&self, key: &str, filter: Value) -> Result<Value> {
        self.query(&format!("/inbox/{}/next", part(key)), filter)
            .await
    }
    pub async fn inbox_ack(&self, key: &str, id: &str, body: Value) -> Result<Value> {
        self.send(&format!("/inbox/{}/{}/ack", part(key), part(id)), body)
            .await
    }
}
