use board_core::{Actor, ActorKind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(crate) use board_access::mentions::tokens;

/// Only a full, unambiguous handle resolves by itself. A bare agent name
/// suggests all candidates but never silently addresses one of them.
pub(crate) fn settle(
    text: &str,
    actors: &[(&str, &Actor)],
    participants: &HashSet<&str>,
) -> (String, Vec<Value>) {
    let mut found = BTreeMap::<String, Option<&str>>::new();
    let mut mentions = Vec::<Value>::new();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for t in tokens(text).into_iter().filter(|t| !t.exact) {
        let name = t.name.to_ascii_lowercase();
        let resolved = *found.entry(name.clone()).or_insert_with(|| {
            let mut full = vec![];
            let mut bare = vec![];
            for &(id, a) in actors {
                if id.chars().any(|c| c.is_whitespace() || c == ']') {
                    continue;
                }
                if a.handle.eq_ignore_ascii_case(&name) {
                    full.push((id, a));
                } else if !name.contains('/')
                    && a.handle
                        .split_once('/')
                        .is_some_and(|(_, v)| v.eq_ignore_ascii_case(&name))
                {
                    bare.push((id, a));
                }
            }
            let mut local: Vec<_> = full
                .iter()
                .copied()
                .filter(|(_, a)| a.kind != ActorKind::External)
                .collect();
            if local.is_empty() {
                local.extend_from_slice(&full);
            }
            let mut here = local
                .iter()
                .copied()
                .filter(|(id, _)| participants.contains(*id));
            let chosen = if local.len() == 1 {
                Some(local[0])
            } else {
                here.next().filter(|_| here.next().is_none())
            };
            let candidates = if chosen.is_some() {
                &[][..]
            } else if full.is_empty() {
                &bare[..]
            } else {
                &full[..]
            };
            let brief = |(id, a): (&str, &Actor)| json!({"id":id,"handle":a.handle,"name":a.name});
            mentions.push(
                json!({"written":&text[t.start..t.end],"actor":chosen.map(brief),
                "candidates":candidates.iter().copied().map(brief).collect::<Vec<_>>() }),
            );
            chosen.map(|(id, _)| id)
        });
        if let Some(id) = resolved {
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
        let ada = Actor {
            handle: "Ada".into(),
            name: "Ada".into(),
            ..Default::default()
        };
        let bot = Actor {
            handle: "Ada/Bot".into(),
            name: "Bot".into(),
            ..Default::default()
        };
        let text = "你好 @ADA: @bot (@ada/Bot.) `@ada` x@ada.test\n```json#x@1\n{\"x\":\"@ada\"}\n```\n@[z] @ada";
        let (out, mentions) = settle(
            text,
            &[("local:user:a", &ada), ("local:user:a+bot", &bot)],
            &HashSet::new(),
        );
        assert_eq!(
            out,
            "你好 @[local:user:a]: @bot (@[local:user:a+bot].) `@ada` x@ada.test\n```json#x@1\n{\"x\":\"@ada\"}\n```\n@[z] @[local:user:a]"
        );
        assert_eq!(mentions.len(), 3);
        assert_eq!(mentions[1]["actor"], Value::Null);
        assert_eq!(mentions[1]["candidates"][0]["id"], "local:user:a+bot");
    }
}
