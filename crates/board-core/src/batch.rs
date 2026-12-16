//! Intra-batch dependencies and stable ordering, shared by the service and clients.
use serde_json::Value;
use std::collections::HashMap;
#[derive(Debug, Clone)]
pub struct Plan {
    pub inside: Vec<Vec<usize>>,
    pub order: Vec<usize>,
}
/// Resolve batch keys and check cycles iteratively. Return edges in declaration order,
/// with duplicates removed. Numeric prerequisites are checked against existing roots.
pub fn plan(rows: &[Value]) -> Result<Plan, String> {
    let mut names = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if let Some(key) = row["key"].as_str()
            && names.insert(key, i).is_some()
        {
            return Err(format!(
                "two tasks of the batch have the key {}",
                row["key"]
            ));
        }
    }
    let mut deps = vec![Vec::new(); rows.len()];
    for (i, row) in rows.iter().enumerate() {
        for need in row["needs"].as_array().into_iter().flatten() {
            if need.is_string() {
                continue;
            }
            let key = need["key"].as_str().unwrap_or_default();
            let Some(&j) = names.get(key) else {
                return Err(format!("no task of the batch has the key {}", need["key"]));
            };
            if i == j {
                return Err(format!(
                    "the task with the key {} waits for itself",
                    need["key"]
                ));
            }
            if !deps[i].contains(&j) {
                deps[i].push(j);
            }
        }
    }
    let mut order = Vec::with_capacity(rows.len());
    let mut seen = vec![0u8; rows.len()];
    for start in 0..rows.len() {
        if seen[start] != 0 {
            continue;
        }
        seen[start] = 1;
        let mut stack = vec![(start, 0usize)];
        while let Some((at, next)) = stack.last_mut() {
            let Some(&j) = deps[*at].get(*next) else {
                seen[*at] = 2;
                order.push(*at);
                stack.pop();
                continue;
            };
            *next += 1;
            match seen[j] {
                0 => {
                    seen[j] = 1;
                    stack.push((j, 0));
                }
                1 => {
                    let cycle: Vec<_> = stack
                        .iter()
                        .skip_while(|(n, _)| *n != j)
                        .map(|(n, _)| rows[*n]["key"].to_string())
                        .collect();
                    return Err(format!(
                        "the tasks with the keys {} wait for each other",
                        cycle.join(", ")
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(Plan {
        inside: deps,
        order,
    })
}
