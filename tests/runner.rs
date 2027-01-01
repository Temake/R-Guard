//! End-to-end test of `rguard run`: a fake app under test sends OTPs through
//! the Twilio API (pointed at R-Guard), and the runner drives N signups.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use r_guard::{
    Config, StoreConfig,
    runner::{self, RunError, RunOptions},
};
use serde_json::{Value, json};

/// The "app under test".
#[derive(Clone)]
struct App {
    twilio_base: String,
    http: reqwest::Client,
    codes: Arc<Mutex<HashMap<String, String>>>,
    sessions: Arc<Mutex<HashMap<String, String>>>,
}

async fn signup(State(app): State<App>, Json(body): Json<Value>) -> Response {
    let phone = body["phone"].as_str().unwrap_or_default().to_string();
    let email = body["email"].as_str().unwrap_or_default();
    if !email.ends_with("@rguard.test") {
        return (StatusCode::BAD_REQUEST, "bad email").into_response();
    }
    // Simulated bug: every 10th user (by number) breaks.
    if phone.ends_with('9') {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "db timeout" }))).into_response();
    }
    let code = format!("{:06}", phone.bytes().map(u32::from).sum::<u32>() * 7919 % 1_000_000);
    app.codes.lock().unwrap().insert(phone.clone(), code.clone());
    let sent = app
        .http
        .post(format!("{}/2010-04-01/Accounts/ACtest/Messages.json", app.twilio_base))
        .form(&[("To", phone.as_str()), ("From", "+15005550006"), ("Body", &format!("Your Acme code is {code}"))])
        .send()
        .await;
    match sent {
        Ok(r) if r.status().is_success() => (StatusCode::CREATED, Json(json!({ "id": format!("user-{phone}") }))).into_response(),
        _ => (StatusCode::BAD_GATEWAY, "sms failed").into_response(),
    }
}

async fn verify(State(app): State<App>, Json(body): Json<Value>) -> Response {
    let phone = body["phone"].as_str().unwrap_or_default();
    let code = body["code"].as_str().unwrap_or_default();
    if app.codes.lock().unwrap().get(phone).map(String::as_str) != Some(code) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "wrong code" }))).into_response();
    }
    let token = format!("tok-{phone}");
    let session = uuid::Uuid::new_v4().to_string();
    app.sessions.lock().unwrap().insert(session.clone(), token.clone());
    (
        [(header::SET_COOKIE, format!("sid={session}; Path=/; HttpOnly"))],
        Json(json!({ "data": { "token": token, "verified": true } })),
    )
        .into_response()
}

async fn me(State(app): State<App>, headers: HeaderMap) -> Response {
    let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let sid = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| c.split("; ").find_map(|p| p.strip_prefix("sid=")));
    let ok = match (bearer, sid) {
        (Some(b), Some(s)) => app.sessions.lock().unwrap().get(s).map(String::as_str) == Some(b),
        _ => false,
    };
    if ok { Json(json!({ "ok": true })).into_response() } else { StatusCode::UNAUTHORIZED.into_response() }
}

async fn start_app(twilio_base: String) -> String {
    let app = App { twilio_base, http: reqwest::Client::new(), codes: Default::default(), sessions: Default::default() };
    let router = Router::new()
        .route("/auth/signup", post(signup))
        .route("/auth/verify", post(verify))
        .route("/me", get(me))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

async fn start_rguard() -> r_guard::Server {
    r_guard::start(Config {
        http_addr: ([127, 0, 0, 1], 0).into(),
        smtp_addr: ([127, 0, 0, 1], 0).into(),
        sweep_interval: Duration::from_secs(1),
        store: StoreConfig::default(),
    })
    .await
    .unwrap()
}

fn write_scenario(name: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rguard-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

fn opts(scenario: PathBuf, server: &r_guard::Server) -> RunOptions {
    RunOptions {
        scenario,
        count: None,
        concurrency: None,
        rate: None,
        stop_after_failures: None,
        allow_hosts: vec![],
        report: None,
        dry_run: false,
        server: Some(server.http_url()),
        serve: Config::default(),
        quiet: true,
        yes: false,
        // Tests share a busy machine; the guard is tested on its own.
        no_guard: true,
        normal_priority: true,
    }
}

const SCENARIO: &str = r#"
name: signup + verify + profile
target: "{TARGET}"
count: 200
concurrency: 40
otp_wait: 5s
steps:
  - name: signup
    request:
      method: POST
      path: /auth/signup
      json: { phone: "{{phone}}", email: "{{email}}" }
    expect: { status: 201 }
    extract: { user_id: json.id }
  - wait_otp: sms
  - name: verify
    request:
      method: POST
      path: /auth/verify
      json: { phone: "{{phone}}", code: "{{otp}}" }
    expect:
      json: { data.verified: true }
    extract: { token: json.data.token }
  - name: profile
    request:
      path: /me
      headers: { Authorization: "Bearer {{token}}" }
    expect: { body_contains: '"ok":true' }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_scenario_with_failures_is_reported() {
    let rg = start_rguard().await;
    let target = start_app(rg.http_url()).await;
    let path = write_scenario("signup.yaml", &SCENARIO.replace("{TARGET}", &target));
    let report_path = path.with_file_name("report.json");

    let mut o = opts(path, &rg);
    o.report = Some(report_path.clone());
    let report = runner::run(o).await.unwrap().unwrap();

    // Numbers end in 00..99; those ending in 9 fail at signup: 20 of 200.
    assert_eq!(report.flows_completed, 200);
    assert_eq!(report.flows_failed, 20, "{:#?}", report.failures);
    assert_eq!(report.flows_ok, 180);
    assert_eq!(report.steps[0].failed, 20);
    assert_eq!(report.steps[1].skipped, 20);
    assert_eq!(report.steps[3].ok, 180, "cookie + bearer token carried to /me");
    assert_eq!(report.failures.len(), 1);
    let f = &report.failures[0];
    assert_eq!((f.step, f.reason.as_str(), f.count), (1, "unexpected status 500", 20));
    assert!(f.sample_detail.as_deref().unwrap().contains("db timeout"));
    assert_eq!(report.otp_delivery.as_ref().unwrap().count, 180);

    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(saved["flows_ok"], 180);
    // Per-flow detail is streamed to <report>.flows.jsonl instead of kept in memory.
    let flows = std::fs::read_to_string(report_path.with_file_name("report.flows.jsonl")).unwrap();
    assert_eq!(flows.lines().count(), 200);
    let first: Value = serde_json::from_str(flows.lines().next().unwrap()).unwrap();
    assert!(first["index"].is_u64() && first["steps"].is_array());
}

#[tokio::test]
async fn missing_otp_times_out_with_reason() {
    let rg = start_rguard().await;
    let target = start_app(rg.http_url()).await;
    // Waits on email, but the app only sends SMS.
    let path = write_scenario(
        "email.yaml",
        &format!(
            r#"
target: {target}
count: 3
steps:
  - request: {{ method: POST, path: /auth/signup, json: {{ phone: "{{{{phone}}}}", email: "{{{{email}}}}" }} }}
  - wait_otp: {{ channel: email, timeout: 300ms }}
"#
        ),
    );
    let report = runner::run(opts(path, &rg)).await.unwrap().unwrap();
    assert_eq!(report.flows_failed, 3);
    assert_eq!(report.failures[0].reason, "no OTP received within 300ms");
}

#[tokio::test]
async fn validation_errors_are_reported_before_sending() {
    let rg = start_rguard().await;
    let path = write_scenario(
        "bad.yaml",
        r#"
target: https://api.example.com
steps:
  - request: { method: POST, path: /verify, json: { code: "{{otp}}" } }
"#,
    );
    let err = runner::run(opts(path, &rg)).await.unwrap_err();
    let RunError::Config(msg) = err else { panic!("expected config error") };
    assert!(msg.contains("--allow-host api.example.com"), "{msg}");
    assert!(msg.contains("{{otp}}"), "{msg}");
    // Nothing was created on the server.
    assert_eq!(rg.store.counts(), (0, 0));
}

#[tokio::test]
async fn unreachable_app_is_a_connection_failure() {
    let rg = start_rguard().await;
    let path = write_scenario(
        "down.yaml",
        "target: http://127.0.0.1:9\ncount: 2\ntimeout: 15s\nsteps:\n  - request: { path: /health }\n",
    );
    let report = runner::run(opts(path, &rg)).await.unwrap().unwrap();
    assert_eq!(report.flows_failed, 2);
    assert_eq!(report.failures[0].reason, "connection failed");
}

#[tokio::test]
async fn stops_after_consecutive_failures() {
    let rg = start_rguard().await;
    let path = write_scenario(
        "down2.yaml",
        "target: http://127.0.0.1:9\ncount: 500\nconcurrency: 5\ntimeout: 15s\nsteps:\n  - request: { path: /health }\n",
    );
    let mut o = opts(path, &rg);
    o.stop_after_failures = Some(10);
    let report = runner::run(o).await.unwrap().unwrap();
    assert!(report.interrupted);
    assert!(report.stopped_reason.as_deref().unwrap().contains("in a row failed"), "{:?}", report.stopped_reason);
    assert!(report.flows_completed >= 10 && report.flows_completed < 50, "{}", report.flows_completed);
}

#[tokio::test]
async fn rate_limit_spaces_requests() {
    let rg = start_rguard().await;
    let target = start_app(rg.http_url()).await;
    let path = write_scenario(
        "rate.yaml",
        &format!("target: {target}\ncount: 20\nconcurrency: 20\nrate: 50\nsteps:\n  - request: {{ path: /me }}\n    expect: {{ status: 401 }}\n"),
    );
    let report = runner::run(opts(path, &rg)).await.unwrap().unwrap();
    assert_eq!(report.flows_ok, 20);
    // Machine figures are either absent (run shorter than the guard's first
    // reading) or real: never placeholder values.
    if let Some(m) = &report.machine {
        assert!(m.samples > 0 && m.free_memory_min_mb <= m.total_memory_mb, "{m:?}");
    }
    // 20 requests at 50/s take at least ~380 ms.
    assert!(report.duration_ms >= 370, "{} ms", report.duration_ms);
    assert_eq!(report.rate_per_sec, Some(50.0));
}

#[tokio::test]
async fn very_high_concurrency_needs_yes() {
    let rg = start_rguard().await;
    let path = write_scenario("big.yaml", "target: http://127.0.0.1:9\ncount: 1000\nconcurrency: 600\nsteps:\n  - request: { path: /x }\n");
    let err = runner::run(opts(path, &rg)).await.unwrap_err();
    let RunError::Config(msg) = err else { panic!("expected config error") };
    assert!(msg.contains("--yes"), "{msg}");
    assert_eq!(rg.store.counts(), (0, 0), "nothing started");
}
