use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::Request,
    http::StatusCode,
    response::Response,
};
use board_inspector::{Port, router_with_tailnet};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:4747";
const COOKIE: &str = "board-session=first";
type Calls = Arc<Mutex<Vec<Value>>>;

async fn board() -> (Router, Calls) {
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
