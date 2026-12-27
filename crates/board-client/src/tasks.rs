//! Task commands and lease handles. Only the holder receives the claim proof.
use super::*;
use tokio::time::{Instant, sleep};

/// Ask for the next task until the requested wait expires. Use the caller's
/// transport so the command line can preserve HTTP diagnostics and cancellation.
pub async fn poll_claim<F, Fut>(mut filter: Value, mut send: F) -> Result<Value>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let wait = filter
        .as_object_mut()
        .and_then(|f| f.remove("wait"))
        .and_then(|v| v.as_f64())
        .unwrap_or_default();
    let start = Instant::now();
    loop {
        let asked = Instant::now();
        let hold = (wait - (asked - start).as_secs_f64()).min(25.0);
        let mut body = filter.clone();
        if hold > 0.0 {
            body["wait"] = json!(hold);
        }
        let response = send(body).await?;
        let left = wait - start.elapsed().as_secs_f64();
        if !response["task"].is_null() || left <= 0.0 {
            return Ok(response);
        }
        // Boards without long polling can answer immediately. Space early
        // responses with the shared backoff's first step, capped by the wait.
        let pause = left.min(backoff_delay(1).as_secs_f64() - asked.elapsed().as_secs_f64());
        if pause > 0.0 {
            sleep(Duration::from_secs_f64(pause)).await;
        }
    }
}

impl Board {
    pub async fn tasks_with(&self, filter: Value) -> Result<Value> {
        self.query("/tasks", filter).await
    }
    pub async fn claim_with(&self, id: &str, options: Value) -> Result<Claim> {
        let v = self
            .send(&format!("/tasks/{}/claim", part(id)), options)
            .await?;
        self.claimed(v)
    }
    pub async fn create_claimed_task(&self, mut fields: Value) -> Result<Claim> {
        fields["claim"] = json!(true);
        self.claimed(self.create_task_with(fields).await?)
    }
    /// Waiting stops when this future is dropped, even during a held request.
    pub async fn claim_ready(&self, filter: Value) -> Result<Option<Claim>> {
        let v = poll_claim(filter, |body| self.send("/tasks/claim", body)).await?;
        if v["task"].is_null() {
            return Ok(None);
        }
        self.claimed(v).map(Some)
    }
    fn claimed(&self, mut v: Value) -> Result<Claim> {
        let proof = v["claim"].take();
        let task = written(v, "task");
        let id = task["id"]
            .as_str()
            .context("Missing claimed task ID")?
            .to_owned();
        Ok(self.held(&id, proof, task))
    }
    /// Reconstruct a handle for a proof saved by the holder between requests.
    pub fn held(&self, id: &str, proof: Value, task: Value) -> Claim {
        Claim {
            board: self.clone(),
            id: id.to_string(),
            until: proof["until"]
                .as_str()
                .or_else(|| task["task"]["claim"]["until"].as_str())
                .map(str::to_owned),
            proof: json!({"token":proof["token"],"epoch":proof["epoch"]}),
            task,
        }
    }
    pub async fn block_task(&self, id: &str, reason: &str, kind: Option<&str>) -> Result<Value> {
        self.task_action(id, "block", block_body(reason, kind))
            .await
    }
    pub async fn unblock_task(&self, id: &str) -> Result<Value> {
        self.task_action(id, "unblock", json!({})).await
    }
    pub async fn reopen_task(&self, id: &str) -> Result<Value> {
        self.task_action(id, "reopen", json!({})).await
    }

    /// Request a new attempt against a particular completed epoch.
    pub async fn revise_task(&self, id: &str, epoch: u64, reason: &str) -> Result<Value> {
        self.task_action(id, "revise", json!({"epoch":epoch,"reason":reason}))
            .await
    }
    pub async fn assign_task(&self, id: &str, actor: Option<&str>) -> Result<Value> {
        self.task_action(id, "assign", json!({"for":actor})).await
    }
    pub async fn set_task_needs(&self, id: &str, needs: &[&str]) -> Result<Value> {
        self.task_action(id, "needs", json!({"needs":needs})).await
    }
    pub async fn cancel_task(&self, id: &str, reason: &str) -> Result<Value> {
        self.task_action(id, "cancel", json!({"reason":reason}))
            .await
    }
}

fn block_body(reason: &str, kind: Option<&str>) -> Value {
    let mut body = json!({"reason":reason});
    if let Some(kind) = kind {
        body["kind"] = json!(kind);
    }
    body
}

/// A handle carries the private token separately from the public task.
pub struct Claim {
    board: Board,
    id: String,
    until: Option<String>,
    proof: Value,
    pub task: Value,
}
impl Claim {
    pub fn proof(&self) -> &Value {
        &self.proof
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn epoch(&self) -> Option<u64> {
        self.proof["epoch"].as_u64()
    }
    pub fn token(&self) -> Option<&str> {
        self.proof["token"].as_str()
    }
    pub fn until(&self) -> Option<&str> {
        self.until.as_deref()
    }
    async fn write(&self, action: &str, mut body: Value) -> Result<Value> {
        body["epoch"] = self.proof["epoch"].clone();
        body["token"] = self.proof["token"].clone();
        self.board.task_action(&self.id, action, body).await
    }
    async fn renewal(&self, lease: Option<f64>) -> Result<Value> {
        let mut body = self.proof.clone();
        if let Some(seconds) = lease {
            body["lease"] = json!(seconds);
        }
        self.board
            .send(&format!("/tasks/{}/renew", part(&self.id)), body)
            .await
    }
    /// Returns the renewal response with its updated task and deadline.
    pub async fn renew(&self, lease: u64) -> Result<Value> {
        self.renewal(Some(lease as f64)).await
    }
    /// Renew and keep the same claim proof, using the board's lease if omitted.
    pub async fn renewed(&self, lease: Option<f64>) -> Result<Claim> {
        let mut result = self.renewal(lease).await?;
        let mut proof = self.proof.clone();
        proof["until"] = result["until"].take();
        Ok(self.board.held(&self.id, proof, result["task"].take()))
    }
    pub async fn release(&self) -> Result<Value> {
        self.write("release", json!({})).await
    }
    pub async fn complete(&self, result: &str) -> Result<Value> {
        self.write("complete", json!({"result":result})).await
    }
    pub async fn complete_without_result(&self) -> Result<Value> {
        self.write("complete", json!({})).await
    }
    pub async fn fail(&self, reason: &str) -> Result<Value> {
        self.write("fail", json!({"reason":reason})).await
    }
    pub async fn block(&self, reason: &str) -> Result<Value> {
        self.write("block", json!({"reason":reason})).await
    }
    pub async fn block_with(&self, reason: &str, kind: &str) -> Result<Value> {
        self.write("block", block_body(reason, Some(kind))).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ready_wait_splits_long_holds_and_spaces_early_responses() {
        let start = Instant::now();
        let mut requests = vec![];
        let response = poll_claim(
            json!({"channel":"work/","wait":90,"label":{"x":"1"},"lease":60,"from":["one"]}),
            |body| {
                requests.push(body);
                std::future::ready(Ok(if requests.len() == 1 {
                    json!({"task":null})
                } else {
                    json!({"task":{"id":"7"}})
                }))
            },
        )
        .await
        .unwrap();
        assert_eq!(response["task"]["id"], "7");
        assert_eq!(requests.len(), 2);
        assert!(start.elapsed() >= Duration::from_secs(1));
        for mut req in requests {
            assert_eq!(
                req.as_object_mut()
                    .unwrap()
                    .remove("wait")
                    .unwrap()
                    .as_f64(),
                Some(25.0)
            );
            assert_eq!(
                req,
                json!({"channel":"work/","label":{"x":"1"},"lease":60,"from":["one"]})
            );
        }
    }
    #[tokio::test]
    async fn ready_wait_omits_zero_and_skips_retries_on_protocol_errors() {
        let mut calls = 0;
        let response = poll_claim(json!({"channel":"work","wait":0}), |body| {
            calls += 1;
            assert_eq!(body, json!({"channel":"work"}));
            std::future::ready(Ok(json!({"task":null})))
        })
        .await
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(response, json!({"task":null}));
        let error = poll_claim(json!({"channel":"work","wait":75}), |_| {
            calls += 1;
            std::future::ready(Err(anyhow::anyhow!("not allowed")))
        })
        .await
        .unwrap_err();
        assert_eq!(calls, 2);
        assert_eq!(error.to_string(), "not allowed");
    }
}
