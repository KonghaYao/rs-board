//! Build a plan in topological order. The server applies each chunk atomically.
//! After a partial failure the caller can retry with the same idempotency ID.
use super::*;
use std::collections::HashMap;

#[derive(Debug)]
pub struct ChunkError {
    pub cause: anyhow::Error,
    pub created: Vec<Option<Value>>,
}
impl std::fmt::Display for ChunkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.cause)
    }
}
impl std::error::Error for ChunkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl Board {
    pub async fn create_many(
        &self,
        channel: &str,
        tasks: &[Value],
        id: Option<&str>,
    ) -> Result<Vec<Value>> {
        let mut body = json!({"channel":channel,"tasks":tasks});
        if let Some(id) = id {
            body["id"] = json!(id)
        }
        for task in body["tasks"].as_array_mut().unwrap() {
            attachment_ids(task, false);
        }
        let mut response = self.send("/tasks/batch", body).await?;
        Ok(serde_json::from_value(response["tasks"].take())?)
    }

    pub async fn create_tasks_in_chunks(
        &self,
        channel: &str,
        tasks: &[Value],
        id: Option<&str>,
    ) -> std::result::Result<Vec<Value>, ChunkError> {
        let mut created: Vec<Option<Value>> = vec![None; tasks.len()];
        let order = board_core::batch::plan(tasks)
            .map_err(|problem| ChunkError {
                cause: board_core::Error::new(400, "invalid_needs", format!("needs: {problem}"))
                    .into(),
                created: created.clone(),
            })?
            .order;
        let places: HashMap<_, _> = tasks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| Some((t["key"].as_str()?, i)))
            .collect();
        let (mut from, mut size) = (0, 100usize);
        while from < tasks.len() {
            let picked = &order[from..(from + size).min(order.len())];
            let names: HashMap<_, _> = picked
                .iter()
                .enumerate()
                .map(|(n, &i)| {
                    (
                        i,
                        if from + n + 1 == order.len() {
                            "end".into()
                        } else {
                            n.to_string()
                        },
                    )
                })
                .collect();
            let mut chunk = Vec::with_capacity(picked.len());
            for &at in picked {
                let mut row = tasks[at].clone();
                row["key"] = json!(names[&at]);
                if let Some(needs) = row.get_mut("needs").and_then(Value::as_array_mut) {
                    for need in needs {
                        if let Some(key) = need["key"].as_str() {
                            let prev = places[key];
                            *need = if let Some(t) = &created[prev] {
                                t["id"].clone()
                            } else {
                                json!({"key":names[&prev]})
                            };
                        }
                    }
                }
                chunk.push(row)
            }
            let key = id.map(|k| format!("{k}/{from}"));
            match self.create_many(channel, &chunk, key.as_deref()).await {
                Ok(rows) if rows.len() == picked.len() => {
                    for (&i, row) in picked.iter().zip(rows) {
                        created[i] = Some(row)
                    }
                    from += picked.len();
                }
                Ok(_) => {
                    return Err(ChunkError {
                        cause: anyhow::anyhow!("incomplete batch response"),
                        created,
                    });
                }
                Err(cause) => {
                    let split = cause.downcast_ref::<board_core::Error>().is_some_and(|e| {
                        e.code == "batch_too_large" || (e.code == "duplicate_id" && id.is_some())
                    });
                    if !split || picked.len() == 1 {
                        return Err(ChunkError { cause, created });
                    }
                    while size >= picked.len() {
                        size = size.div_ceil(2);
                    }
                }
            }
        }
        Ok(created.into_iter().flatten().collect())
    }
}
