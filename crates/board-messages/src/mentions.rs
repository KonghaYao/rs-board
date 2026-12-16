use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(crate) use board_access::mentions::tokens;

/// Only a full, unambiguous handle resolves by itself. A bare agent name
/// suggests all candidates but never silently addresses one of them.
pub(crate) fn settle(
    text: &str,
    actors: &[&Value],
    participants: &HashSet<&str>,
) -> (String, Vec<Value>) {
    let external: HashSet<_> = actors
        .iter()
        .filter(|a| a["kind"] == "external")
        .filter_map(|a| a["id"].as_str())
        .collect();
    let mut found = BTreeMap::<String, usize>::new();
    let mut mentions = Vec::<Value>::new();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for t in tokens(text).into_iter().filter(|t| !t.exact) {
        let name = t.name.to_ascii_lowercase();
        let index = *found.entry(name.clone()).or_insert_with(|| {
            let mut full = vec![];
            let mut bare = vec![];
            for a in actors {
                let (Some(id), Some(handle)) = (a["id"].as_str(), a["handle"].as_str()) else {
                    continue;
                };
                if id.chars().any(|c| c.is_whitespace() || c == ']') {
                    continue;
                }
                if handle.eq_ignore_ascii_case(&name) {
                    full.push(json!({"id":id,"handle":handle,"name":a["name"]}));
                } else if !name.contains('/')
                    && handle
                        .split_once('/')
                        .is_some_and(|(_, v)| v.eq_ignore_ascii_case(&name))
                {
                    bare.push(json!({"id":id,"handle":handle,"name":a["name"]}));
                }
            }
            let mut local: Vec<_> = full
                .iter()
                .filter(|a| !external.contains(a["id"].as_str().unwrap_or("")))
                .collect();
            if local.is_empty() {
                local.extend(full.iter());
            }
            let here: Vec<_> = local
                .iter()
                .copied()
                .filter(|a| participants.contains(a["id"].as_str().unwrap_or("")))
                .collect();
            let chosen = if local.len() == 1 {
                Some(local[0])
            } else if here.len() == 1 {
                Some(here[0])
            } else {
                None
            };
            let candidates = if chosen.is_some() {
                &[][..]
            } else if full.is_empty() {
                &bare[..]
            } else {
                &full[..]
            };
            mentions.push(
                json!({"written":&text[t.start..t.end],"actor":chosen,"candidates":candidates}),
            );
            mentions.len() - 1
        });
        if let Some(id) = mentions[index]["actor"]["id"].as_str() {
            out.push_str(&text[at..t.start]);
            out.push_str("@[");
            out.push_str(id);
            out.push(']');
            at = t.end;
        }
    }
    out.push_str(&text[at..]);
    if out.encode_utf16().count() > 10_000 && text.encode_utf16().count() <= 10_000 {
        for mention in &mut mentions {
            if !mention["actor"].is_null() {
                let actor = mention["actor"].take();
                mention["candidates"] = json!([actor]);
            }
        }
        return (text.to_owned(), mentions);
    }
    (out, mentions)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mentions_respect_markdown_and_authors() {
        let ada = json!({"id":"local:user:a","handle":"Ada","name":"Ada"});
        let bot = json!({"id":"local:user:a+bot","handle":"Ada/Bot","name":"Bot"});
        let text = "你好 @ADA: @bot (@ada/Bot.) `@ada` x@ada.test\n```json#x@1\n{\"x\":\"@ada\"}\n```\n@[z] @ada";
        let (out, mentions) = settle(text, &[&ada, &bot], &HashSet::new());
        assert_eq!(
            out,
            "你好 @[local:user:a]: @bot (@[local:user:a+bot].) `@ada` x@ada.test\n```json#x@1\n{\"x\":\"@ada\"}\n```\n@[z] @[local:user:a]"
        );
        assert_eq!(mentions.len(), 3);
        assert_eq!(mentions[1]["actor"], Value::Null);
        assert_eq!(mentions[1]["candidates"][0]["id"], bot["id"]);
    }
}
