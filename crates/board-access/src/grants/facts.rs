//! Pure grant resolution shared with embedders. Membership, role caps, and
//! identity claims come from the host. There is no remote directory lookup.
use super::*;

fn identity(facts: &Value) -> Value {
    let mut who = facts["caller"].clone();
    for field in ["member", "teamProject", "teamApp"] {
        who[field] = json!(facts[field] == true)
    }
    who
}

fn cap(facts: &Value) -> u8 {
    facts.get("cap").map_or(ALL, expanded)
}

pub(super) fn decision(
    rules: &Rules<'_>,
    channel: &str,
    can: Option<&Value>,
    cap: u8,
    show: bool,
) -> Value {
    let mut covering: Vec<_> = rules
        .keys()
        .copied()
        .filter(|p| covers(p, channel))
        .collect();
    covering.sort_by_key(|p| std::cmp::Reverse(specificity(p)));
    let pattern = covering.first().copied();
    let winner = pattern.and_then(|p| rules.get(p));
    let level = winner.map(|rule| LEVELS[rule.level]);
    let rows = winner
        .filter(|_| show)
        .map_or(&[][..], |rule| rule.rows.as_slice());
    let gives = winner.map_or(0, |rule| rule.mask);
    let final_mask = gives & cap & scope(can, channel);
    json!({"pattern":pattern,"over":covering.get(1..).unwrap_or_default(),"level":level,"grants":rows,
        "capped":gives&cap!=gives,"permissions":permissions(final_mask)})
}

/// Explain how one channel resolves for the caller in a GrantFacts object.
pub fn explain_grants(facts: &Value, channel: &str) -> Value {
    let rules = rules(items(&facts["grants"]), &identity(facts), false);
    decision(&rules, channel, facts.get("can"), cap(facts), true)
}

/// Return the caller and own summaries for an admitted identity. The own
/// summary omits everyone grants, as used to decide changes to grants.
pub fn grant_access(facts: &Value) -> Option<Value> {
    let who = identity(facts);
    let rows = items(&facts["grants"]);
    let mut caller = vec![];
    let mut own = vec![];
    let mut add = |rule: &dyn Fn(&Value) -> Option<usize>| {
        if let Some(full) = compile(rows, &who, false, rule) {
            caller.push(full);
            own.push(compile(rows, &who, true, rule).unwrap_or_default())
        }
    };
    if who["every"] != true || !matches!(who["kind"].as_str(), Some("github" | "oidc")) {
        add(&|row| best(row, &who));
    } else {
        // A restriction on one workflow or one token audience should never
        // hide a message readable by another token of the same actor.
        let mut audiences = BTreeSet::from([None]);
        for p in rows.iter().flat_map(|row| items(&row["principals"])) {
            if let Some(a) = p["audience"].as_str() {
                audiences.insert(Some(a));
            }
        }
        for audience in audiences {
            let mut any = who.clone();
            any["audience"] = json!(audience);
            let mut bare = if who["kind"] == "github" {
                json!({"kind":"github","repository":who["repository"],"repositoryId":who["repositoryId"]})
            } else {
                json!({"kind":"oidc","issuer":who["issuer"],"claims":{"sub":who["claims"]["sub"]}})
            };
            bare["audience"] = json!(audience);
            add(&|row| best(row, &bare));
            for extra in rows {
                let rank = best(extra, &any);
                if rank.is_none() || rank == best(extra, &bare) {
                    continue;
                }
                add(&|row| {
                    if std::ptr::eq(row, extra) {
                        rank
                    } else {
                        best(row, &bare)
                    }
                })
            }
        }
    }
    if caller.is_empty() {
        return None;
    }
    let limited = |variants: &[Rules<'_>]| canonical(variants, facts.get("can"), cap(facts), false);
    Some(json!({"caller":limited(&caller),"own":limited(&own)}))
}
