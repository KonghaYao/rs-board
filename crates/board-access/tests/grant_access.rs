//! Behavioral counterparts of grant-access, grant-change and grants.
use board_access::{allowed, explain_grants, grant_access, handle, summary};
use board_core::{Request, State};
use serde_json::{Value, json};

fn grant(who: Value, can: Value) -> Value {
    json!({"principals":[who],"can":can})
}
fn all() -> Value {
    json!(["read", "post", "react", "label", "sync", "manage"])
}
fn members() -> Value {
    grant(json!({"kind":"all-users"}), json!({"*":"all"}))
}
fn everyone(can: Value) -> Value {
    grant(json!({"kind":"everyone"}), can)
}
fn bob() -> Value {
    json!({"kind":"user","userId":"u_bob"})
}
fn person(path: &str, body: Value) -> Request {
    let mut r = Request::new("POST", path)
        .as_user("local:user:u_bob", None)
        .with_body(body);
    r.admin = false;
    r
}
fn owner(s: &mut State, body: Value) -> Value {
    handle(s, &Request::new("POST", "/grants").with_body(body)).unwrap()["grant"].clone()
}

#[test]
fn role_caps_apply_before_the_tokens_own_scope() {
    let mut facts =
        json!({"caller":bob(),"member":true,"grants":[members()],"cap":["read","react"]});
    let view = explain_grants(&facts, "dev");
    assert_eq!(view["permissions"], json!(["read", "react"]));
    assert_eq!(view["capped"], true);
    assert_eq!(view["level"], "group");
    assert_eq!(
        grant_access(&facts).unwrap(),
        json!({"caller":{"*":["read","react"]},"own":{"*":["read","react"]}})
    );
    facts["can"] = json!({"dev/":["read","post"]});
    let restricted = grant_access(&facts).unwrap();
    assert_eq!(restricted["caller"], json!({"dev/":["read"]}));
    assert_eq!(restricted["caller"], restricted["own"]);
    facts.as_object_mut().unwrap().remove("cap");
    assert_eq!(explain_grants(&facts, "dev/x")["capped"], false);
    assert_eq!(
        explain_grants(&facts, "dev/x")["permissions"],
        json!(["read", "post"])
    );
}

#[test]
fn member_grants_and_anonymous_rules_have_distinct_reach() {
    let lock = everyone(json!({"security/":[]}));
    let mut f = json!({"caller":bob(),"member":true,"grants":[members(),lock]});
    assert_eq!(
        grant_access(&f).unwrap(),
        json!({"caller":{"*":all(),"security/":[]},"own":{"*":all()}})
    );
    let decision = explain_grants(&f, "security/incidents");
    assert_eq!(decision["grants"], json!([lock]));
    assert_eq!(decision["over"], json!(["*"]));
    f["member"] = json!(false);
    assert!(grant_access(&f).is_none());
    assert_eq!(
        explain_grants(&f, "security/incidents"),
        json!({"pattern":null,"over":[],"level":null,"grants":[],"capped":false,"permissions":[]})
    );
    f["member"] = json!(true);
    let permit = grant(bob(), json!({"security/":"all"}));
    f["grants"] = json!([members(), lock, permit]);
    assert_eq!(grant_access(&f).unwrap()["caller"], json!({"*":all()}));
    assert_eq!(
        explain_grants(&f, "security/incidents")["grants"],
        json!([permit])
    );
}

#[test]
fn project_team_and_environment_apply_to_the_matching_grant() {
    let caller = json!({"kind":"project","projectId":"prj_web","environment":"production"});
    let named = grant(
        json!({"kind":"project","projectId":"prj_web","environments":["production"],"teamId":"team_a"}),
        json!({"*":["read"]}),
    );
    let mut f = json!({"caller":caller,"grants":[named]});
    assert_eq!(grant_access(&f).unwrap()["caller"], json!({"*":["read"]}));
    f["caller"]["teamId"] = json!("team_b");
    assert!(grant_access(&f).is_none());
    f["caller"]["teamId"] = json!("team_a");
    assert!(grant_access(&f).is_some());
    f["caller"]["environment"] = json!("preview");
    assert!(grant_access(&f).is_none());
    f["grants"] = json!([grant(
        json!({"kind":"all-projects","environments":["preview"]}),
        json!({"*":["post"]})
    )]);
    assert!(grant_access(&f).is_none());
    f["teamProject"] = json!(true);
    assert_eq!(grant_access(&f).unwrap()["caller"], json!({"*":["post"]}));
}

#[test]
fn app_scope_caps_a_named_principal_and_team_defaults() {
    let who = json!({"kind":"app","clientId":"cl_ship"});
    let team = grant(
        json!({"kind":"all-apps"}),
        json!({"*":["post","react","read","label"]}),
    );
    let mut f = json!({"caller":who,"teamApp":false,"grants":[team]});
    assert!(grant_access(&f).is_none());
    f["teamApp"] = json!(true);
    f["grants"] = json!([team, grant(who, json!({"ship/":"all"}))]);
    assert_eq!(grant_access(&f).unwrap()["caller"]["ship/"], all());
    f["cap"] = json!(["read", "post", "react", "label", "sync"]);
    assert_eq!(explain_grants(&f, "ship/ci")["permissions"], f["cap"]);
    assert_eq!(explain_grants(&f, "ship/ci")["capped"], true);
}

#[test]
fn workflow_matches_the_entire_file_and_ref() {
    let workflow = grant(
        json!({"kind":"github","repository":"acme/web","branch":"main","workflow":".github/workflows/ci.yml","event":"push"}),
        json!({"ci/":["post"]}),
    );
    let mut f = json!({"caller":{"kind":"github","repository":"acme/web","ref":"refs/heads/main","workflowRef":"acme/web/.github/workflows/ci.yml@refs/heads/main","event":"push"},"grants":[workflow]});
    assert_eq!(grant_access(&f).unwrap()["caller"], json!({"ci/":["post"]}));
    f["caller"]["workflowRef"] =
        json!("acme/web/.github/workflows/ci.yml@other.yml@refs/heads/main");
    assert!(grant_access(&f).is_none());
    f["caller"]["workflowRef"] = json!("acme/web/.github/workflows/ci.yml@refs/heads/main");
    f["caller"]["event"] = json!("pull_request");
    assert!(grant_access(&f).is_none());
}

#[test]
fn every_token_of_an_actor_gets_the_union_of_independent_decisions() {
    let general = grant(
        json!({"kind":"github","repository":"acme/web"}),
        json!({"ci/":["read"]}),
    );
    let limited = grant(
        json!({"kind":"github","repository":"acme/web","branch":"main"}),
        json!({"ci/secret":[],"build":["post"]}),
    );
    let mut f = json!({"caller":{"kind":"github","repository":"acme/web","branch":"main"},"grants":[general,limited]});
    assert_eq!(
        grant_access(&f).unwrap()["caller"],
        json!({"ci/":["read"],"ci/secret":[],"build":["post"]})
    );
    f["caller"]["every"] = json!(true);
    assert_eq!(
        grant_access(&f).unwrap()["caller"],
        json!({"ci/":["read"],"build":["post"]})
    );
}

#[test]
fn each_token_audience_and_subject_prefix_matches_independently() {
    let p = json!({"kind":"oidc","issuer":"https://ci.example.com","claims":{"sub":["project:app:*","deploy"],"ref":"release/*"}});
    let mut audience = p.clone();
    audience["audience"] = json!("api://ci");
    let mut f = json!({"caller":{"kind":"oidc","issuer":"https://ci.example.com","claims":{"sub":"project:app:branch:main","ref":"release/*"}},"grants":[grant(p,json!({"*":["read"]})),grant(audience,json!({"ci/":["post"]}))]});
    assert_eq!(
        grant_access(&f).unwrap()["caller"],
        json!({"*":["read"],"ci/":["post"]})
    );
    f["caller"]["audiences"] = json!(["api://ci", "api://other"]);
    assert_eq!(grant_access(&f).unwrap()["caller"], json!({"ci/":["post"]}));
    f["caller"]["claims"]["sub"] = json!("project:app-evil:branch:main");
    assert!(grant_access(&f).is_none());
    f["caller"]["claims"] = json!({"sub":"deploy","ref":"release/alpha"});
    assert!(grant_access(&f).is_none());
}

#[test]
fn lockout_is_judged_on_the_entire_batch_in_either_order() {
    let lock = everyone(json!({"factory/":[],"factory/memory/":[]}));
    let keep = grant(bob(), json!({"factory/":"all","factory/memory/":"all"}));
    for rows in [json!([lock, keep]), json!([keep, lock])] {
        let mut s = State::default();
        let r = person("/grants/batch", json!({"grants":rows}));
        assert_eq!(
            handle(&mut s, &r).unwrap()["grants"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(allowed(&s, &r, "factory/memory/one", "manage"));
    }
    let mut s = State::default();
    let r = person(
        "/grants/batch",
        json!({"grants":[lock,grant(bob(),json!({"factory/":"all"}))]}),
    );
    let err = handle(&mut s, &r).unwrap_err();
    assert_eq!(err.code, "grant_lockout");
    assert!(err.message.contains("factory/memory/"));
    assert!(s.extra["access"].is_null());
}

#[test]
fn revocation_and_narrowing_require_explicit_lockout_consent() {
    let mut s = State::default();
    let made =
        json!({"grants":[everyone(json!({"factory/":[]})),grant(bob(),json!({"factory/":"all"}))]});
    handle(&mut s, &person("/grants/batch", made)).unwrap();
    for (action, body) in [
        ("revoke", json!({})),
        ("update", json!({"can":{"factory/":["read"]}})),
        (
            "update",
            json!({"remove":[bob()],"add":[{"kind":"user","userId":"u_ada"}]}),
        ),
    ] {
        let r = person(&format!("/grants/g5/{action}"), body);
        assert_eq!(handle(&mut s, &r).unwrap_err().code, "grant_lockout");
        assert!(allowed(&s, &r, "factory", "manage"));
    }
    let mut scoped = person("/grants/g5/revoke", json!({}));
    scoped.headers = json!({"x-board-can":"factory/=all"});
    let refusal = handle(&mut s, &scoped).unwrap_err();
    assert_eq!(refusal.code, "grant_lockout");
    assert!(!refusal.json().to_string().contains("factory"));
    let consent = person("/grants/g5/revoke", json!({"lockMeOut":true}));
    assert_eq!(handle(&mut s, &consent).unwrap()["revoked"], true);
    assert_eq!(summary(&s, &consent)["factory/"], json!([]));
    assert_eq!(
        handle(
            &mut s,
            &person("/grants/g4/revoke", json!({"lockMeOut":true}))
        )
        .unwrap_err()
        .status,
        403
    );
    assert_eq!(
        handle(&mut s, &Request::new("POST", "/grants/g4/revoke")).unwrap()["revoked"],
        true
    );
}

#[test]
fn an_owners_scoped_token_cannot_delegate_past_an_own_limit() {
    let mut s = State::default();
    let mut r = Request::new("POST", "/grants").with_body(grant(bob(), json!({"dev/":["read"]})));
    r.headers = json!({"x-board-can":"*=all;dev/secret/="});
    assert_eq!(handle(&mut s, &r).unwrap_err().status, 403);
    owner(&mut s, everyone(json!({"dev/secret/":[]})));
    assert_eq!(handle(&mut s, &r).unwrap_err().status, 403);
    r.body = grant(bob(), json!({"dev/public/":["post"]}));
    handle(&mut s, &r).unwrap();
    owner(&mut s, everyone(json!({"open/":["read"]})));
    r.headers = json!({"x-board-can":"*=all;open/="});
    assert_eq!(handle(&mut s, &r).unwrap_err().status, 403);
}

#[test]
fn someone_who_cannot_list_grants_cannot_distinguish_missing_from_unreachable() {
    let mut s = State::default();
    owner(&mut s, grant(bob(), json!({"security/incidents/":"all"})));
    for path in ["revoke", "update"] {
        let mut guess = person(
            &format!("/grants/g4/{path}"),
            if path == "update" {
                json!({"can":{"dev/":["read"]}})
            } else {
                json!({})
            },
        );
        guess.headers = json!({"x-board-can":"*=read,post;dev/=all"});
        let denied = handle(&mut s, &guess).unwrap_err();
        let mut copy = s.clone();
        handle(&mut copy, &Request::new("POST", "/grants/g4/revoke")).unwrap();
        let missing = handle(&mut copy, &guess).unwrap_err();
        assert_eq!(denied.status, 403);
        assert_eq!(denied.json(), missing.json());
        assert!(!denied.message.contains("security"));
    }
}

#[test]
fn issuer_names_do_not_alias_when_normalized() {
    let mut s = State::default();
    let issuer =
        |url: &str| json!({"kind":"oidc","issuer":url,"claims":{"sub":"repo:acme/tool:*"}});
    owner(
        &mut s,
        grant(issuer("https://login.example.org"), json!({"ci":["post"]})),
    );
    let bad = person(
        "/grants",
        grant(issuer("https://login.example.org/"), json!({"ci":["read"]})),
    );
    assert_eq!(handle(&mut s, &bad).unwrap_err().code, "invalid_grant");
    let invalid = person(
        "/grants",
        grant(
            json!({"kind":"github","repository":"acme/web","workflows":"ci.yml"}),
            json!({"ci":["post"]}),
        ),
    );
    assert_eq!(
        handle(&mut s, &invalid).unwrap_err().code,
        "invalid_request"
    );
}
