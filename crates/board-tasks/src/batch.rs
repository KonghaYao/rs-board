//! A batch can refer to its own threads before their post IDs have been allocated.
//! Validate every edge first. The server still posts the roots in request order.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The digest is over the request, independent of the state of its tasks on retry.
pub(super) fn digest(channel: &str, rows: &[Value]) -> String {
    let tuples: Vec<_> = rows
        .iter()
        .map(|t| {
            let mut labels: Vec<_> = t["labels"].as_object().into_iter().flatten().collect();
            labels.sort_unstable_by_key(|(k, _)| k.as_str());
            let empty = json!([]);
            json!([
                t["key"],
                t["text"],
                labels,
                t["noSync"].as_bool().unwrap_or(false),
                t.get("attachments").unwrap_or(&empty),
                t.get("needs").unwrap_or(&empty),
                t["for"]
            ])
        })
        .collect();
    let serialized = json!([channel, tuples]).to_string();
    format!("{:x}", Sha256::digest(serialized))[..32].to_owned()
}

pub(super) fn plan(rows: &[Value]) -> Result<Vec<Vec<usize>>, String> {
    board_core::batch::plan(rows).map(|plan| plan.inside)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_refs_keep_order_and_detect_cycles() {
        let mut rows = vec![
            json!({"key":"A","needs":[{"key":"C"},{"key":"B"},{"key":"C"}]}),
            json!({"key":"B","needs":["37"]}),
            json!({"key":"C","needs":[{"key":"B"}]}),
        ];
        assert_eq!(plan(&rows).unwrap(), vec![vec![2, 1], vec![], vec![1]]);
        rows[1]["needs"] = json!([{"key":"A"}]);
        assert_eq!(
            plan(&rows).unwrap_err(),
            r#"the tasks with the keys "A", "C", "B" wait for each other"#
        );
    }

    #[test]
    fn omitted_fields_have_stable_defaults() {
        let rows = [json!({"key":"fix","text":"fix"})];
        let full = [
            json!({"key":"fix","text":"fix","labels":{},"noSync":false,"attachments":[],"needs":[],"for":null}),
        ];
        assert_eq!(digest("work", &rows), digest("work", &full));
        assert_ne!(digest("work", &rows), digest("ops", &full));
    }
}
