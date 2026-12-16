use board_access::{allowed, blocks, handle, parse_can, rename_by, summary};
use board_core::{Request, State};
use serde_json::{Value, json};

fn get(s: &mut State, path: &str) -> Value {
    handle(s, &Request::new("GET", path)).unwrap()
}
fn post(s: &mut State, path: &str, body: Value) -> Value {
    handle(s, &Request::new("POST", path).with_body(body)).unwrap()
}
fn grant(s: &mut State, p: Value, can: Value) -> Value {
    post(s, "/grants", json!({"principals":[p],"can":can}))["grant"].clone()
}
fn project() -> Value {
    json!({"kind":"project","project":"prj_Port","environments":["production"]})
}

#[test]
fn scopes_are_intersections_and_remove_redundancy() {
    let mut r = Request::default();
    let s = State::default();
    r.headers = json!({"x-board-can":"*=post;dev/=label;dev/ok=read,label;dev/x=;public=all"});
    assert!(!allowed(&s, &r, "other", "read"));
    assert!(allowed(&s, &r, "other", "post"));
    assert!(allowed(&s, &r, "dev", "read"));
    assert!(allowed(&s, &r, "dev/foo", "label"));
    assert!(!allowed(&s, &r, "dev/x", "read"));
    assert!(allowed(&s, &r, "public", "manage"));
    assert_eq!(
        summary(&s, &r),
        json!({"*":["post"],"dev/":["read","label"],"dev/x":[],"public":["read","post","react","label","sync","manage"]})
    );
    for text in ["a/*=all", "*=read;*=post", "dev=read,bad", "UPPER=post", ""] {
        assert_eq!(parse_can(text).unwrap_err().code, "invalid_can");
    }
}

#[test]
fn closest_principal_then_union_at_most_specific_pattern() {
    let mut s = State::default();
    let route = "/grants/explain?channel=dev/ci/code&project=prj_Port";
    grant(&mut s, json!({"kind":"everyone"}), json!({"dev/ci/":[]}));
    assert_eq!(get(&mut s, route)["pattern"], Value::Null);
    grant(&mut s, project(), json!({"dev/":"all"}));
    let locked = get(&mut s, route);
    assert_eq!(locked["can"], json!([]));
    assert_eq!(locked["level"], "everyone");
    for perm in ["post", "react"] {
        grant(&mut s, project(), json!({"dev/ci/":[perm]}));
    }
    let explanation = get(&mut s, route);
    assert_eq!(explanation["can"], json!(["read", "post", "react"]));
    assert_eq!(explanation["over"], json!(["dev/"]));
    assert_eq!(explanation["grants"].as_array().unwrap().len(), 2);
    assert_eq!(
        get(&mut s, &format!("{route}&environment=preview"))["can"],
        json!([])
    );
    assert_eq!(s.seq, 0);
}

#[test]
fn atomic_grants_and_owners_have_recovery_access() {
    let mut s = State::default();
    let before = get(&mut s, "/grants");
    let failed = Request::new("POST", "/grants/batch").with_body(json!({"grants":[
        {"principals":[project()],"can":{"ci/":["read"]}},
        {"principals":[project()],"can":{"ci/*":["post"]}}
    ]}));
    assert_eq!(handle(&mut s, &failed).unwrap_err().code, "invalid_grant");
    assert_eq!(before, get(&mut s, "/grants"));
    let lock = json!({"principals":[{"kind":"everyone"}],"can":{"ci/":[]}});
    let mut ordinary = Request::new("POST", "/grants").with_body(lock.clone());
    ordinary.admin = false;
    assert_eq!(handle(&mut s, &ordinary).unwrap_err().code, "grant_lockout");
    let row = post(&mut s, "/grants", lock);
    assert_eq!(row["grant"]["id"], "g4");
    assert!(!allowed(&s, &Request::default(), "ci", "read"));
    let mut narrow = ordinary;
    narrow.admin = true;
    narrow.headers = json!({"x-board-can":"*=all;ci/priv/="});
    assert_eq!(handle(&mut s, &narrow).unwrap_err().status, 403);
    assert_eq!(
        post(&mut s, "/grants/g4/revoke", json!({}))["revoked"],
        true
    );
    assert_eq!(
        post(&mut s, "/grants/g4/revoke", json!({}))["revoked"],
        false
    );
    assert!(allowed(&s, &Request::default(), "ci", "read"));
}

#[test]
fn update_and_rename_keep_rules_in_place() {
    let mut s = State::default();
    grant(&mut s, project(), json!({"a/":["read"],"a/x":["post"]}));
    let row = post(
        &mut s,
        "/grants/g4/update",
        json!({"add":[{"kind":"project","project":"prj_Port","environments":["preview","development"]},{"kind":"github","repository":"acme/tool","workflow":"ci.yml"}]}),
    );
    assert_eq!(
        row["grant"]["principals"][0]["environments"],
        json!(["production", "preview", "development"])
    );
    assert_eq!(
        get(
            &mut s,
            "/grants/explain?github=acme/tool&workflow=ci.yml&channel=a/x"
        )["can"],
        json!(["post"])
    );
    let row = post(
        &mut s,
        "/grants/g4/update",
        json!({"remove":[{"kind":"github","repository":"acme/tool"}]}),
    );
    assert_eq!(row["grant"]["principals"].as_array().unwrap().len(), 1);
    rename_by(&mut s, &Request::default(), "a/x", "b/new").unwrap();
    let renamed = get(&mut s, "/grants");
    assert_eq!(
        renamed["grants"][3]["can"],
        json!({"a/":["read"],"b/new":["post"],"b/new/":["read"]})
    );
    grant(&mut s, project(), json!({"taken":["read"]}));
    let before = get(&mut s, "/grants");
    assert_eq!(
        rename_by(&mut s, &Request::default(), "b/new", "taken")
            .unwrap_err()
            .code,
        "channel_granted"
    );
    assert_eq!(before, get(&mut s, "/grants"));
}

#[test]
fn issuer_claims_are_matched_by_subject_and_audience() {
    let mut s = State::default();
    grant(
        &mut s,
        json!({"kind":"oidc","issuer":"https://id.example.org","claims":{"sub":"org:team:*","env":["dev","test"]},"audience":"deploy"}),
        json!({"ci":"all"}),
    );
    let route = "/grants/explain?channel=ci&oidc=https://id.example.org&claim=env=dev&audience=deploy&claim=sub=";
    assert_eq!(
        get(&mut s, &format!("{route}org:team:abc"))["pattern"],
        "ci"
    );
    assert_eq!(
        get(&mut s, &format!("{route}org:team-other:abc"))["pattern"],
        Value::Null
    );
}

#[test]
fn immutable_schemas_and_fences() {
    let mut s = State::default();
    let body = json!({"name":"job","version":1,"schema":{"type":"object","properties":{"status":{"enum":["ok","bad"]},"count":{"type":"integer","minimum":0}},"required":["status"],"additionalProperties":false}});
    assert_eq!(post(&mut s, "/schemas", body.clone())["created"], true);
    assert_eq!(post(&mut s, "/schemas", body.clone())["created"], false);
    assert_eq!(
        get(&mut s, "/schemas/job@1")["schema"]["schema"],
        body["schema"]
    );
    let mut other = body;
    other["description"] = json!("changed");
    assert_eq!(
        handle(&mut s, &Request::new("POST", "/schemas").with_body(other))
            .unwrap_err()
            .code,
        "schema_immutable"
    );
    let text = "Taking a look\n~~~json#job@1\n{\"status\":\"ok\",\"count\":1}\n~~~";
    assert_eq!(
        blocks(&s, text).unwrap(),
        vec![json!({"schema":"job","version":1,"data":{"status":"ok","count":1}})]
    );
    assert_eq!(
        blocks(&s, &text.replace("\"ok\"", "\"unknown\""))
            .unwrap_err()
            .code,
        "invalid_block"
    );
    assert_eq!(
        blocks(&s, &text.replace("@1", "@2")).unwrap_err().code,
        "schema_not_found"
    );
    assert!(
        blocks(&s, &format!("~~~~\n{text}\n~~~~"))
            .unwrap()
            .is_empty()
    );
    assert!(
        blocks(
            &s,
            &text.lines().map(|l| format!("> {l}\n")).collect::<String>()
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(s.seq, 0);
}

#[test]
fn schema_dialect_rejects_unavailable_keywords_and_checks_nested_values() {
    for keyword in ["$ref", "pattern", "uniqueItems"] {
        let schema = json!({"type":"object","properties":{"x":{(keyword):true}}});
        assert!(board_access::check_definition(&schema).is_err());
    }
    let schema = json!({"type":"object","required":["tests"],"properties":{"tests":{"type":"array","minItems":1,"items":{"type":"object","required":["name"],"properties":{"name":{"type":"string","minLength":1}}}}}});
    board_access::check_definition(&schema).unwrap();
    board_access::check_value(&schema, &json!({"tests":[{"name":"成功"}]})).unwrap();
    assert!(board_access::check_value(&schema, &json!({"tests":[{"name":false}]})).is_err());
}

#[test]
fn login_grants_match_tailscale_members_when_configured() {
    let mut s = State::default();
    let mut request = Request::new("POST", "/grants").with_body(json!({
        "principals":[{"kind":"user","email":"Ada@Example.com"}],
        "can":{"ops/":["read"]}
    }));
    let err = handle(&mut s, &request).unwrap_err();
    assert_eq!(err.code, "invalid_grant");
    assert!(err.message.contains("can't look up Ada@Example.com"));
    request.logins = true;
    let mut ada = Request::default().as_user("tailscale:user:ada@example.com", None);
    ada.admin = false;
    ada.logins = true;
    assert!(allowed(&s, &ada, "ops/deploys", "post"));
    let created = handle(&mut s, &request).unwrap();
    assert_eq!(
        created["grant"]["principals"],
        json!([{"kind":"user","userId":"ada@example.com","email":null}])
    );
    assert!(!allowed(&s, &ada, "ops/deploys", "post"));
    assert!(allowed(&s, &ada, "ops/deploys", "read"));
    assert!(allowed(&s, &ada, "dev", "post"));
    let mut explain = Request::new(
        "GET",
        "/grants/explain?channel=ops/deploys&user=ADA%40example.com",
    );
    assert_eq!(handle(&mut s, &explain).unwrap_err().status, 400);
    explain.logins = true;
    let why = handle(&mut s, &explain).unwrap();
    assert_eq!(why["can"], json!(["read"]));
    assert_eq!(why["pattern"], "ops/");
    assert_eq!(why["level"], "principal");
    let mut update = Request::new("POST", "/grants/g4/update").with_body(json!({
        "remove":[{"kind":"user","userId":"ADA@EXAMPLE.COM"}],
        "add":[{"kind":"user","userId":"Bob@Example.Com"}]
    }));
    update.logins = true;
    assert_eq!(
        handle(&mut s, &update).unwrap()["grant"]["principals"][0]["userId"],
        "bob@example.com"
    );
    assert!(allowed(&s, &ada, "ops/deploys", "post"));
    for invalid in [
        "ada+impersonator@example.com",
        "@missing-user",
        "bad@example_com",
        "bad@-domain",
    ] {
        request.body["principals"][0]["email"] = json!(invalid);
        assert_eq!(handle(&mut s, &request).unwrap_err().code, "invalid_grant");
    }
}
