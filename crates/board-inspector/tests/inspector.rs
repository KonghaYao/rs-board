use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::Request,
    http::StatusCode,
    response::Response,
};
use board_inspector::{Port, StartProfile, router_with_tailnet};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:4747";
const COOKIE: &str = "board-session=first";
type Calls = Arc<Mutex<Vec<Value>>>;

async fn backend() -> (String, Calls) {
    let calls = Calls::default();
    let seen = calls.clone();
    let service=Router::new().fallback(move|request:Request|{
        let seen=seen.clone();
        async move {
            let (parts,data)=request.into_parts();
            let path=parts.uri.path().strip_prefix("/api/board").unwrap();
            let bytes=to_bytes(data,1024*1024).await.unwrap();
            let body=serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            let get=|key:&str|parts.headers.get(key).and_then(|v|v.to_str().ok()).unwrap_or_default();
            let call=json!({
                "method":parts.method.to_string(),"path":path,"query":parts.uri.query(),"body":body,
                "profile":get("x-board-profile"),"credential":get("authorization"),
                "visitor":get("tailscale-user-login"),"host":get("host"),"proto":get("x-forwarded-proto"),
                "cookie":get("cookie"),"token":get("x-inspect-token")
            });
            seen.lock().unwrap().push(call);
            let root=json!({"id":"2","channel":"dev","text":"**ship** <img> & check","author":{"name":"Sam"},"task":{"state":"claimed"}});
            Json(match (parts.method.as_str(),path){
                ("GET","/me")=>json!({"actor":"user:sam","handle":"sam"}),
                ("GET","/channels")=>json!({"channels":[{"path":"dev"}]}),
                ("GET","/events")=>json!({"events":[{"message":root}]}),
                ("GET","/messages/2")=>json!({"message":root,"replies":[]}),
                ("POST","/messages")=>json!({"message":{"id":"3"}}),
                ("POST","/tasks/2/claim")=>json!({"claim":{"epoch":7,"token":"not-for-page"}}),
                _=>json!({})
            })
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/board", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    (base, calls)
}

async fn board() -> (Router, Calls) {
    let (base, calls) = backend().await;
    let app = router_with_tailnet(
        base,
        Some("local-key".into()),
        vec!["public.test".into()],
        vec!["team.test:443".into()],
    )
    .layer(Extension(Port(4747)));
    (app, calls)
}

async fn body(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}
async fn get(app: &Router, path: &str, host: &str, headers: &[(&str, &str)]) -> Response {
    let mut req = Request::builder().uri(path).header("host", host);
    for (name, value) in headers {
        req = req.header(*name, *value)
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}
async fn page(app: &Router) -> (String, String) {
    let response = get(app, "/activity?thread=2", HOST, &[("cookie", COOKIE)]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let html = body(response).await;
    let token = html
        .split("name=\"inspect-token\" content=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    (token, html)
}
async fn action(app: &Router, token: &str, fields: &str, cookie: &str) -> Response {
    let request = Request::builder()
        .uri("/action")
        .method("POST")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("cookie", cookie)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "token={token}&next=%2Factivity&{fields}"
        )))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn direct_render_has_thread_and_composer_even_without_script() {
    let (app, calls) = board().await;
    let (token, html) = page(&app).await;
    assert!(html.contains("<strong>ship</strong> &lt;img&gt; &amp; check"));
    assert!(html.contains("reply to thread…"));
    assert!(html.contains("enctype=\"multipart/form-data\""));
    assert!(!html.contains("local-key"));
    assert!(token.len() >= 32);
    let post = action(
        &app,
        &token,
        "action=post&channel=dev&text=hello%0D%0Aworld&labels=tag%3Done%2C+kind%3Djob&noSync=on",
        COOKIE,
    )
    .await;
    assert_eq!(post.headers()["location"], "/c/dev?thread=3");
    let capture = calls.lock().unwrap();
    let request = capture.last().unwrap();
    assert_eq!(
        request["body"],
        json!({"channel":"dev","text":"hello\nworld","labels":{"tag":"one","kind":"job"},"noSync":true})
    );
    assert_eq!(request["credential"], "Bearer local-key");
    assert_eq!(request["cookie"], "");
    assert_eq!(request["token"], "");
}

#[tokio::test]
async fn proxy_distinguishes_inspector_and_board_credentials() {
    let (app, calls) = board().await;
    let (token, _) = page(&app).await;
    let before = calls.lock().unwrap().len();
    for (host, headers, status) in [
        (HOST, vec![], 403),
        (HOST, vec![("x-inspect-token", "local-key")], 403),
        (HOST, vec![("x-forwarded-host", "public.test")], 421),
        ("localhost:9999", vec![], 421),
        ("unknown.test", vec![], 421),
    ] {
        assert_eq!(
            get(&app, "/board/me", host, &headers)
                .await
                .status()
                .as_u16(),
            status
        );
    }
    assert_eq!(
        get(
            &app,
            "/board/%2F..%2Fme",
            HOST,
            &[("x-inspect-token", &token)]
        )
        .await
        .status(),
        400
    );
    assert_eq!(calls.lock().unwrap().len(), before);
    let headers = [
        ("x-inspect-token", token.as_str()),
        ("authorization", "Bearer incoming"),
        ("x-board-profile", "review"),
        ("cookie", COOKIE),
    ];
    let response = get(&app, "/board/me?text=%2F..%2F", HOST, &headers).await;
    assert_eq!(response.status(), 200);
    let capture = calls.lock().unwrap();
    let sent = capture.last().unwrap();
    assert_eq!(sent["credential"], "Bearer local-key");
    assert_eq!(sent["query"], "text=%2F..%2F");
    assert_eq!(sent["profile"], "review");
    assert_eq!(sent["cookie"], "");
}

#[tokio::test]
async fn tailnet_uses_the_visitor_without_a_local_bearer() {
    let (app, calls) = board().await;
    let (token, _) = page(&app).await;
    let headers = [
        ("x-inspect-token", token.as_str()),
        ("tailscale-user-login", "guest@example.com"),
    ];
    for name in ["team.test", "team.test:443"] {
        assert_eq!(
            get(&app, "/board/me", name, &headers[..1]).await.status(),
            401
        );
        assert_eq!(get(&app, "/board/me", name, &headers).await.status(), 200);
        let rows = calls.lock().unwrap();
        let last = rows.last().unwrap();
        assert_eq!(last["visitor"], "guest@example.com");
        assert_eq!(last["credential"], "");
        assert_eq!(last["host"], name);
        assert_eq!(last["proto"], "https");
    }
}

#[tokio::test]
async fn only_the_claiming_session_can_use_the_proof() {
    let (app, calls) = board().await;
    let (token, _) = page(&app).await;
    assert_eq!(
        action(&app, "wrong", "action=task-claim&id=2", COOKIE)
            .await
            .status(),
        403
    );
    assert_eq!(
        action(&app, &token, "action=task-claim&id=2", COOKIE)
            .await
            .status(),
        303
    );
    let (_, html) = page(&app).await;
    assert!(html.contains("task-complete"));
    assert!(!html.contains("not-for-page"));
    action(
        &app,
        &token,
        "action=task-renew&id=2",
        "board-session=other",
    )
    .await;
    assert!(calls.lock().unwrap().last().unwrap()["body"]["token"].is_null());
    action(
        &app,
        &token,
        "action=task-complete&id=2&result=green",
        COOKIE,
    )
    .await;
    assert_eq!(
        calls.lock().unwrap().last().unwrap()["body"],
        json!({"epoch":7,"token":"not-for-page","result":"green"})
    );
    let (_, html) = page(&app).await;
    assert!(!html.contains("task-complete"));
}

#[tokio::test]
async fn inspector_routes_preserve_the_host_fallback_and_prefix() {
    let (base, calls) = backend().await;
    let app = Router::new()
        .route("/health", axum::routing::get(|| async { "healthy" }))
        .fallback(|| async { StatusCode::IM_A_TEAPOT })
        .merge(board_inspector::routes(
            base,
            Some("app-key".into()),
            "/team/board/".into(),
            Some("editor".into()),
        ));
    assert_eq!(body(get(&app, "/health", HOST, &[]).await).await, "healthy");
    for path in [
        "/",
        "/team",
        "/team/boardwalk",
        "/app.js",
        "/action",
        "/board/me",
    ] {
        assert_eq!(
            get(&app, path, HOST, &[]).await.status(),
            StatusCode::IM_A_TEAPOT,
            "{path}"
        );
    }
    assert!(calls.lock().unwrap().is_empty());
    for path in [
        "/team/board",
        "/team/board/",
        "/team/board/activity?thread=2",
    ] {
        let res = get(&app, path, HOST, &[]).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert!(
            res.headers()["set-cookie"]
                .to_str()
                .unwrap()
                .contains("Path=/team/board")
        );
        let html = body(res).await;
        assert!(html.contains(r#"src="/team/board/app.js?"#));
        assert!(!html.contains("app-key"));
        assert!(html.contains("Who are you posting as?"));
    }
    let visitor = get(
        &app,
        "/team/board/activity?thread=2",
        HOST,
        &[("cookie", "board-profile=dmlzaXRvcg")],
    )
    .await;
    assert!(body(visitor).await.contains("<strong>ship</strong>"));
    let redirect = get(&app, "/team/board/t/2", HOST, &[]).await;
    assert_eq!(
        redirect.headers()["location"],
        "/team/board/activity?thread=2"
    );
    let script = get(&app, "/team/board/app.js", HOST, &[]).await;
    assert_eq!(script.status(), StatusCode::OK);
    assert!(
        script.headers()["content-type"]
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    let sent = calls.lock().unwrap();
    assert!(
        sent.iter()
            .any(|req| req["path"] == "/messages/2" && req["profile"] == "visitor")
    );
    assert!(sent.iter().any(|req| req["profile"] == "editor"));
    assert!(sent.iter().all(|req| req["credential"] == "Bearer app-key"));
}

#[tokio::test]
async fn scoped_and_fallback_inspectors_use_the_same_proxy_and_write_rules() {
    let (base, calls) = backend().await;
    for make in [board_inspector::routes, board_inspector::mount] {
        let app = make(base.clone(), Some("app-key".into()), "/ui".into(), None);
        let before = calls.lock().unwrap().len();
        let cross_site = get(
            &app,
            "/ui/board/me",
            HOST,
            &[
                ("x-inspect-token", "page"),
                ("sec-fetch-site", "cross-site"),
            ],
        )
        .await;
        assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
        let missing = get(&app, "/ui/board/me", HOST, &[]).await;
        assert_eq!(missing.status(), StatusCode::FORBIDDEN);
        let wrong_origin = Request::builder()
            .uri("/ui/action")
            .method("POST")
            .header("host", HOST)
            .header("origin", "https://other.test")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(wrong_origin).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(calls.lock().unwrap().len(), before);
        let allowed = get(
            &app,
            "/ui/board/me?text=test",
            HOST,
            &[("x-inspect-token", "page")],
        )
        .await;
        assert_eq!(allowed.status(), StatusCode::OK);
        let sent = calls.lock().unwrap();
        assert_eq!(sent.last().unwrap()["query"], "text=test");
    }
}

async fn hostile_board() -> Router {
    let service = Router::new().fallback(|request: Request| async move {
        let path = request
            .uri()
            .path()
            .strip_prefix("/api/board")
            .unwrap()
            .to_owned();
        let root = json!({
            "id": "2",
            "channel": "dev\"><img src=x onerror=alert(1)>",
            "text": "**bold** `code <x>` ~~old~~ ```pre & <y>``` <script>alert(\"text\")</script> & \"quoted\"",
            "createdAt": "2026-01-01T00:00:00Z",
            "author": {
                "name": "\"><svg onload=alert(2)>",
                "handle": "sam\" onmouseover=\"alert(3)",
                "via": {"name": "v&<>"}
            },
            "labels": {"k\"><b>": "<script>alert(4)</script>&"},
            "attachments": [{"id": "f1", "name": "\"><script>alert(5)</script>", "size": 10}],
            "task": {"state": "ready", "needs": ["2\" onclick=\"alert(6)"], "for": "\"><b>x"}
        });
        let me = json!({
            "actor": "user:\"><script>alert('actor')</script>&",
            "handle": "sam\" onmouseover=\"alert(7)",
            "profile": "\"><script>alert('profile')</script>",
            "avatar": "x\" onerror=\"alert(8)"
        });
        Json(match path.as_str() {
            "/me" => me,
            "/channels" => json!({"channels": [{"path": "dev\"><img src=x onerror=alert(1)>"}]}),
            "/me/inbox/follows" => json!({"follows": []}),
            "/me/inbox" => json!({"unread": 1, "items": []}),
            "/actors" => json!({"actors": [{"id": "a\"><script>alert(9)</script>", "handle": "h&<b>"}]}),
            "/events" => json!({"events": [{"message": root.clone()}]}),
            "/messages/2" => json!({
                "message": root,
                "replies": [],
                "schedules": [{
                    "id": "s1",
                    "channel": "c\"><b>",
                    "state": "pending",
                    "next": "n&\"",
                    "text": "<script>alert(10)</script>"
                }]
            }),
            _ => json!({}),
        })
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/board", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    router_with_tailnet(
        base,
        Some("local-key".into()),
        vec!["public.test".into()],
        vec![],
    )
    .layer(Extension(Port(4747)))
}

#[tokio::test]
async fn html_escaping_blocks_injection_in_text_and_attributes() {
    let app = hostile_board().await;
    let response = get(
        &app,
        "/activity?thread=2&text=%22%3E%3Cscript%3Ealert(99)%3C%2Fscript%3E%26",
        HOST,
        &[("cookie", COOKIE)],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-security-policy"],
        "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' https: data:; script-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    );
    let html = body(response).await;
    for raw in [
        "<script>alert(",
        "<svg onload",
        "<img src=x",
        "onmouseover=\"alert(",
        "onerror=\"alert(",
        "onload=\"alert(",
        "onclick=\"alert(",
    ] {
        assert!(!html.contains(raw), "raw payload leaked: {raw}");
    }
    assert!(html.contains(".shell{display:flex"));
    assert!(html.contains(".top>span"));
    assert!(html.contains(
        "<strong>bold</strong> <code>code &lt;x&gt;</code> <s>old</s> <pre>pre &amp; &lt;y&gt;</pre> &lt;script&gt;alert(&quot;text&quot;)&lt;/script&gt; &amp; &quot;quoted&quot;"
    ));
    assert!(html.contains("dev&quot;&gt;&lt;img src=x onerror=alert(1)&gt;"));
    assert!(html.contains(r#"title="sam&quot; onmouseover=&quot;alert(3)""#));
    assert!(html.contains("&quot;&gt;&lt;svg onload=alert(2)&gt;"));
    assert!(html.contains("k&quot;&gt;&lt;b&gt;=&lt;script&gt;alert(4)&lt;/script&gt;&amp;"));
    assert!(html.contains("&lt;script&gt;alert(5)&lt;/script&gt;"));
    assert!(html.contains("&lt;script&gt;alert('actor')&lt;/script&gt;&amp;"));
    assert!(html.contains("&lt;script&gt;alert('profile')&lt;/script&gt;"));
    assert!(html.contains("needs #2&quot; onclick=&quot;alert(6)"));
    assert!(html.contains("value=\"&quot;&gt;&lt;b&gt;x\""));
    assert!(html.contains("&lt;script&gt;alert(10)&lt;/script&gt;"));
    assert!(html.contains("value=\"&quot;&gt;&lt;script&gt;alert(99)&lt;/script&gt;&amp;\""));
    assert!(html.contains(r#"enctype="multipart/form-data""#));
    assert!(html.contains(r#"<form action="/action" method="post""#));

    let response = get(&app, "/settings/actors", HOST, &[("cookie", COOKIE)]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = body(response).await;
    assert!(!html.contains("<script>alert(9)"));
    assert!(html.contains("@h&amp;&lt;b&gt;"));
    assert!(html.contains("&lt;script&gt;alert(9)&lt;/script&gt;"));
}

#[tokio::test]
async fn cookie_parsing_handles_malformed_pairs_and_profile_fallback() {
    let (base, calls) = backend().await;
    let app = router_with_tailnet(base, Some("local-key".into()), vec![], vec![])
        .layer(Extension(Port(4747)))
        .layer(Extension(StartProfile("started".into())));
    for (cookie, expected) in [
        (
            "broken; =nope; board-profile=not*base64; board-session=s1",
            "started",
        ),
        (
            "broken; =nope; board-profile=dmlzaXRvcg; board-session=s2",
            "visitor",
        ),
        (
            "board-profile=dmlzaXRvcg; board-profile=c2Ft; board-session=s3",
            "visitor",
        ),
        ("board-profile=%%%; board-session=s4", "started"),
        ("board-profile=; board-session=s5", ""),
        ("; ; board-session=s6", "started"),
    ] {
        let before = calls.lock().unwrap().len();
        let response = get(&app, "/activity?thread=2", HOST, &[("cookie", cookie)]).await;
        assert_eq!(response.status(), StatusCode::OK, "{cookie}");
        let _ = body(response).await;
        let rows = calls.lock().unwrap();
        let new_calls = &rows[before..];
        assert!(
            new_calls
                .iter()
                .any(|call| call["path"] == "/messages/2" && call["profile"] == expected),
            "{cookie}: {new_calls:?}"
        );
        assert!(
            new_calls.iter().all(|call| call["profile"] == expected),
            "{cookie}: {new_calls:?}"
        );
    }
}
