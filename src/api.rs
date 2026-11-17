//! REST API used by tests and SDKs, plus the web UI.

use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    parse_duration, providers,
    store::{Channel, Message, Store, StoreError, WaitQuery},
};

type AppState = State<Arc<Store>>;

pub fn router(store: Arc<Store>) -> Router {
    Router::new()
        .route("/", get(ui).post(providers::aws_sns))
        .route("/health", get(health))
        .route("/api/messages", get(list_messages).delete(clear_messages))
        .route("/api/runs", get(list_runs).post(create_run))
        .route("/api/runs/{run}", get(get_run).delete(delete_run))
        .route("/api/runs/{run}/report", get(run_report))
        .route("/api/runs/{run}/identities/{index}", get(get_identity))
        .route("/api/runs/{run}/identities/{index}/otp", get(identity_otp))
        .route("/api/runs/{run}/identities/{index}/latest", get(identity_latest))
        .route("/api/inbox/{address}", get(inbox_messages).delete(delete_inbox))
        .route("/api/inbox/{address}/otp", get(inbox_otp))
        .route("/api/inbox/{address}/latest", get(inbox_latest))
        .merge(providers::routes())
        .with_state(store)
}

// ---- errors ---------------------------------------------------------------------

pub struct ApiError(StatusCode, Value);

impl ApiError {
    fn new(status: StatusCode, error: &str, detail: impl Into<String>) -> Self {
        ApiError(status, json!({ "error": error, "detail": detail.into() }))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        let (status, code) = match e {
            StoreError::InvalidCount(_) => (StatusCode::BAD_REQUEST, "invalid_count"),
            StoreError::PoolExhausted => (StatusCode::CONFLICT, "pool_exhausted"),
            StoreError::RunNotFound => (StatusCode::NOT_FOUND, "run_not_found"),
            StoreError::RunExpired => (StatusCode::GONE, "run_expired"),
            StoreError::IdentityNotFound => (StatusCode::NOT_FOUND, "identity_not_found"),
        };
        ApiError::new(status, code, e.to_string())
    }
}

type ApiResult<T = Json<Value>> = Result<T, ApiError>;

// ---- misc -------------------------------------------------------------------------

async fn ui() -> Html<&'static str> {
    Html(include_str!("ui.html"))
}

async fn health(State(store): AppState) -> Json<Value> {
    let (inboxes, runs) = store.counts();
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "inboxes": inboxes,
        "runs": runs,
        "message_ttl_secs": store.cfg.message_ttl.as_secs(),
        "run_ttl_secs": store.cfg.run_ttl.as_secs(),
        "max_wait_secs": store.cfg.max_wait.as_secs(),
        "max_run_size": store.cfg.max_run_size,
        "email_domain": store.cfg.email_domain,
    }))
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<usize>,
    channel: Option<Channel>,
}

async fn list_messages(State(store): AppState, Query(q): Query<ListQuery>) -> Json<Value> {
    let msgs = store.recent(q.limit.unwrap_or(100).min(10_000), q.channel);
    Json(json!({ "count": msgs.len(), "messages": msgs }))
}

async fn clear_messages(State(store): AppState) -> Json<Value> {
    Json(json!({ "deleted": store.clear_messages() }))
}

// ---- runs ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CreateRun {
    count: usize,
    label: Option<String>,
}

async fn create_run(State(store): AppState, Json(req): Json<CreateRun>) -> ApiResult<(StatusCode, Json<Value>)> {
    let run = store.create_run(req.count, req.label)?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(&*run).unwrap_or_default())))
}

async fn list_runs(State(store): AppState) -> Json<Value> {
    let runs: Vec<Value> = store
        .runs()
        .iter()
        .map(|r| json!({ "id": r.id, "label": r.label, "count": r.count, "created_at": r.created_at, "expires_at": r.expires_at }))
        .collect();
    Json(json!({ "runs": runs }))
}

async fn get_run(State(store): AppState, Path(run): Path<String>) -> ApiResult {
    Ok(Json(serde_json::to_value(&*store.run(&run)?).unwrap_or_default()))
}

async fn delete_run(State(store): AppState, Path(run): Path<String>) -> ApiResult {
    if store.delete_run(&run) {
        Ok(Json(json!({ "deleted": run })))
    } else {
        Err(store.run(&run).err().unwrap_or(StoreError::RunNotFound).into())
    }
}

async fn run_report(State(store): AppState, Path(run): Path<String>) -> ApiResult {
    Ok(Json(serde_json::to_value(store.report(&run)?).unwrap_or_default()))
}

async fn get_identity(State(store): AppState, Path((run, index)): Path<(String, usize)>) -> ApiResult {
    let (_, ident) = store.identity(&run, index)?;
    let msgs = |a: &str| store.inbox(a).map(|i| i.messages()).unwrap_or_default();
    Ok(Json(json!({
        "run_id": run,
        "index": ident.index,
        "phone": ident.phone,
        "email": ident.email,
        "sms": msgs(&ident.phone),
        "email_messages": msgs(&ident.email),
    })))
}

// ---- waiting for codes ----------------------------------------------------------------

/// Query string for `/otp` and `/latest`.
///
/// * `wait`: how long to block, e.g. `30`, `30s`, `500ms` (default 0 = return immediately)
/// * `channel`: `sms` or `email`
/// * `pattern`: custom regex; first capture group is the code
/// * `mark_read` (default true), `include_read` (default false)
#[derive(Deserialize, Default)]
struct WaitParams {
    wait: Option<String>,
    channel: Option<Channel>,
    pattern: Option<String>,
    mark_read: Option<bool>,
    include_read: Option<bool>,
}

impl WaitParams {
    fn to_query(&self, require_code: bool) -> Result<WaitQuery, ApiError> {
        let wait = match &self.wait {
            Some(w) => parse_duration(w).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_wait", e))?,
            None => Duration::ZERO,
        };
        let pattern = match &self.pattern {
            Some(p) => Some(Regex::new(p).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_pattern", e.to_string()))?),
            None => None,
        };
        Ok(WaitQuery {
            channel: self.channel,
            pattern,
            wait,
            require_code,
            mark_read: self.mark_read.unwrap_or(true),
            include_read: self.include_read.unwrap_or(false),
        })
    }
}

fn found(address: &str, msg: Message, code: Option<String>, started: std::time::Instant) -> Json<Value> {
    Json(json!({
        "address": address,
        "code": code,
        "links": msg.links,
        "waited_ms": started.elapsed().as_millis() as u64,
        "message": msg,
    }))
}

fn timed_out(store: &Store, addresses: &[&str], q: &WaitQuery, what: &str) -> ApiError {
    let expired: u64 = addresses.iter().filter_map(|a| store.inbox(a)).map(|i| i.expired_count()).sum();
    let mut v = json!({
        "error": "timeout",
        "detail": format!("no {what} for {} within {:?}", addresses.join(" / "), q.wait.min(store.cfg.max_wait)),
    });
    if expired > 0 {
        v["expired_messages"] = json!(expired);
    }
    ApiError(StatusCode::NOT_FOUND, v)
}

async fn wait_one(store: &Store, address: &str, q: WaitQuery, what: &str) -> ApiResult {
    let started = std::time::Instant::now();
    match store.wait(address, &q).await {
        Some((msg, code)) => Ok(found(&msg.to.clone(), msg, code, started)),
        None => Err(timed_out(store, &[address], &q, what)),
    }
}

async fn inbox_otp(State(store): AppState, Path(address): Path<String>, Query(p): Query<WaitParams>) -> ApiResult {
    wait_one(&store, &address, p.to_query(true)?, "OTP").await
}

async fn inbox_latest(State(store): AppState, Path(address): Path<String>, Query(p): Query<WaitParams>) -> ApiResult {
    wait_one(&store, &address, p.to_query(false)?, "message").await
}

async fn identity_wait(store: &Store, run: &str, index: usize, p: WaitParams, require_code: bool) -> ApiResult {
    let (_, ident) = store.identity(run, index)?;
    let q = p.to_query(require_code)?;
    let what = if require_code { "OTP" } else { "message" };
    match q.channel {
        Some(Channel::Sms) => wait_one(store, &ident.phone, q, what).await,
        Some(Channel::Email) => wait_one(store, &ident.email, q, what).await,
        None => {
            // Whichever of the identity's phone or email gets a code first.
            let started = std::time::Instant::now();
            let result = tokio::select! {
                r = store.wait(&ident.phone, &q) => r,
                r = store.wait(&ident.email, &q) => r,
            };
            match result {
                Some((msg, code)) => Ok(found(&msg.to.clone(), msg, code, started)),
                None => Err(timed_out(store, &[&ident.phone, &ident.email], &q, what)),
            }
        }
    }
}

async fn identity_otp(State(store): AppState, Path((run, index)): Path<(String, usize)>, Query(p): Query<WaitParams>) -> ApiResult {
    identity_wait(&store, &run, index, p, true).await
}

async fn identity_latest(State(store): AppState, Path((run, index)): Path<(String, usize)>, Query(p): Query<WaitParams>) -> ApiResult {
    identity_wait(&store, &run, index, p, false).await
}

// ---- inboxes ---------------------------------------------------------------------------

async fn inbox_messages(State(store): AppState, Path(address): Path<String>) -> Json<Value> {
    let inbox = store.inbox(&address);
    let msgs = inbox.as_ref().map(|i| i.messages()).unwrap_or_default();
    Json(json!({
        "address": crate::phone::normalize_address(&address),
        "run": inbox.as_ref().and_then(|i| i.run.clone()),
        "count": msgs.len(),
        "messages": msgs,
    }))
}

async fn delete_inbox(State(store): AppState, Path(address): Path<String>) -> ApiResult {
    if store.delete_inbox(&address) {
        Ok(Json(json!({ "deleted": crate::phone::normalize_address(&address) })))
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "inbox_not_found", "no inbox for that address"))
    }
}
