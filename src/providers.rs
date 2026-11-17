//! Mock endpoints that imitate SMS and email provider HTTP APIs.
//!
//! The app under test keeps using its normal provider SDK or HTTP calls; in
//! the test environment its base URL points at R-Guard instead of the real
//! provider. Nothing is forwarded anywhere and no account is needed.
//!
//! | Provider        | Real host               | Path(s) imitated                                   |
//! |-----------------|-------------------------|----------------------------------------------------|
//! | Twilio SMS      | api.twilio.com          | POST /2010-04-01/Accounts/{sid}/Messages.json      |
//! | Twilio Verify   | verify.twilio.com       | POST /v2/Services/{sid}/Verifications, /VerificationCheck |
//! | Vonage          | rest.nexmo.com / api.nexmo.com | POST /sms/json, POST /v1/messages           |
//! | Termii          | api.ng.termii.com       | POST /api/sms/send                                 |
//! | Africa's Talking| api.africastalking.com  | POST /version1/messaging, /version1/messaging/bulk |
//! | AWS SNS         | sns.{region}.amazonaws.com | POST / (Action=Publish)                         |
//! | SendGrid        | api.sendgrid.com        | POST /v3/mail/send                                 |
//! | Resend          | api.resend.com          | POST /emails                                       |
//! | Generic         | -                       | POST /sms, POST /email                             |

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::Utc;
use serde_json::{Map, Value, json};

use crate::store::{Channel, NewMessage, Store, new_id, random_digits};

type AppState = State<Arc<Store>>;

pub fn routes() -> Router<Arc<Store>> {
    Router::new()
        .route("/2010-04-01/Accounts/{account}/Messages.json", post(twilio_message))
        .route("/v2/Services/{service}/Verifications", post(twilio_verify_start))
        .route("/v2/Services/{service}/VerificationCheck", post(twilio_verify_check))
        .route("/sms/json", post(vonage_sms))
        .route("/v1/messages", post(vonage_messages))
        .route("/api/sms/send", post(termii_send))
        .route("/version1/messaging", post(africastalking))
        .route("/version1/messaging/bulk", post(africastalking))
        .route("/v3/mail/send", post(sendgrid))
        .route("/emails", post(resend))
        .route("/sms", post(generic_sms))
        .route("/email", post(generic_email))
    // AWS SNS uses POST / and is mounted in api::router next to the UI.
}

// ---- request parameter helper ------------------------------------------------

/// Request parameters from the query string plus a form-encoded or JSON body,
/// looked up case-insensitively. Lenient on purpose: SDKs differ in what they send.
pub struct Params(Map<String, Value>);

impl Params {
    pub fn parse(headers: &HeaderMap, uri: &Uri, body: &[u8]) -> Params {
        let mut map = Map::new();
        if let Some(q) = uri.query() {
            add_form(&mut map, q.as_bytes());
        }
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let looks_json = body.trim_ascii_start().first() == Some(&b'{');
        if ct.contains("json") || looks_json {
            if let Ok(Value::Object(o)) = serde_json::from_slice(body) {
                map.extend(o);
            }
        } else if !body.is_empty() {
            add_form(&mut map, body);
        }
        Params(map)
    }

    pub fn value(&self, keys: &[&str]) -> Option<&Value> {
        keys.iter().find_map(|k| {
            self.0
                .iter()
                .find(|(name, v)| name.eq_ignore_ascii_case(k) && !v.is_null())
                .map(|(_, v)| v)
        })
    }

    pub fn str(&self, keys: &[&str]) -> Option<String> {
        self.value(keys).and_then(scalar).filter(|s| !s.is_empty())
    }

    /// A list given as a JSON array or a comma-separated string.
    pub fn list(&self, keys: &[&str]) -> Vec<String> {
        match self.value(keys) {
            Some(Value::Array(a)) => a.iter().filter_map(scalar).collect(),
            Some(v) => scalar(v)
                .map(|s| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn add_form(map: &mut Map<String, Value>, bytes: &[u8]) {
    let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(bytes).unwrap_or_default();
    for (k, v) in pairs {
        match map.get_mut(&k) {
            Some(Value::Array(a)) => a.push(Value::String(v)),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, Value::String(v)]);
            }
            None => {
                map.insert(k, Value::String(v));
            }
        }
    }
}

fn sms(store: &Store, provider: &'static str, to: &str, from: Option<String>, body: String) {
    store.deliver(NewMessage { channel: Channel::Sms, provider, to: to.to_string(), from, subject: None, body, html: None });
}

fn hex_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

// ---- Twilio ----------------------------------------------------------------------

fn twilio_error(status: StatusCode, code: u32, message: &str) -> Response {
    (
        status,
        Json(json!({
            "code": code,
            "message": message,
            "more_info": format!("https://www.twilio.com/docs/errors/{code}"),
            "status": status.as_u16(),
        })),
    )
        .into_response()
}

async fn twilio_message(State(store): AppState, Path(account): Path<String>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let Some(to) = p.str(&["To"]) else {
        return twilio_error(StatusCode::BAD_REQUEST, 21604, "A 'To' phone number is required.");
    };
    let text = p.str(&["Body"]).unwrap_or_default();
    if text.is_empty() && p.value(&["MediaUrl", "ContentSid"]).is_none() {
        return twilio_error(StatusCode::BAD_REQUEST, 21602, "Message body is required.");
    }
    let service = p.str(&["MessagingServiceSid"]);
    let from = p.str(&["From"]).or_else(|| service.clone());
    sms(&store, "twilio", &to, from.clone(), text.clone());

    let sid = format!("SM{}", hex_id());
    let now = Utc::now().to_rfc2822();
    let uri = format!("/2010-04-01/Accounts/{account}/Messages/{sid}.json");
    (
        StatusCode::CREATED,
        Json(json!({
            "sid": sid, "account_sid": account, "messaging_service_sid": service,
            "to": to, "from": from, "body": text,
            "status": "queued", "direction": "outbound-api", "api_version": "2010-04-01",
            "num_segments": "1", "num_media": "0", "price": null, "price_unit": "USD",
            "error_code": null, "error_message": null,
            "date_created": now, "date_updated": now, "date_sent": null,
            "uri": uri, "subresource_uris": { "media": uri.replace(".json", "/Media.json") },
        })),
    )
        .into_response()
}

fn verification_json(v: &crate::store::Verification, status: &str, valid: bool) -> Value {
    let created = v.created_at.to_rfc3339();
    json!({
        "sid": v.sid, "service_sid": v.service, "account_sid": "AC00000000000000000000000000000000",
        "to": v.to, "channel": v.channel, "status": status, "valid": valid,
        "amount": null, "payee": null, "lookup": { "carrier": null }, "sna": null,
        "send_code_attempts": [{ "attempt_sid": format!("VL{}", hex_id()), "channel": v.channel, "time": created }],
        "date_created": created, "date_updated": Utc::now().to_rfc3339(),
        "url": format!("https://verify.twilio.com/v2/Services/{}/Verifications/{}", v.service, v.sid),
    })
}

async fn twilio_verify_start(State(store): AppState, Path(service): Path<String>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let Some(to) = p.str(&["To"]) else {
        return twilio_error(StatusCode::BAD_REQUEST, 60200, "Invalid parameter `To`");
    };
    let channel = p.str(&["Channel"]).unwrap_or_else(|| "sms".into()).to_ascii_lowercase();
    let length = p.str(&["CodeLength"]).and_then(|s| s.parse().ok()).unwrap_or(6);
    let code = p.str(&["CustomCode"]).unwrap_or_else(|| random_digits(length));
    let v = store.start_verification(&service, &to, &channel, code.clone());

    let text = format!("Your verification code is: {code}");
    if channel == "email" {
        store.deliver(NewMessage {
            channel: Channel::Email,
            provider: "twilio-verify",
            to: to.clone(),
            from: None,
            subject: Some("Your verification code".into()),
            body: text,
            html: None,
        });
    } else {
        sms(&store, "twilio-verify", &to, None, text);
    }
    (StatusCode::CREATED, Json(verification_json(&v, "pending", false))).into_response()
}

async fn twilio_verify_check(State(store): AppState, Path(service): Path<String>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let Some(code) = p.str(&["Code"]) else {
        return twilio_error(StatusCode::BAD_REQUEST, 60200, "Invalid parameter: Code");
    };
    let to = p.str(&["To"]);
    let sid = p.str(&["VerificationSid"]);
    let Some((key, v)) = store.find_verification(&service, to.as_deref(), sid.as_deref()) else {
        return twilio_error(
            StatusCode::NOT_FOUND,
            20404,
            &format!("The requested resource /Services/{service}/VerificationCheck was not found"),
        );
    };
    if v.code == code {
        store.verifications.remove(&key);
        (StatusCode::OK, Json(verification_json(&v, "approved", true))).into_response()
    } else {
        (StatusCode::OK, Json(verification_json(&v, "pending", false))).into_response()
    }
}

// ---- Vonage ------------------------------------------------------------------------

async fn vonage_sms(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let Some(to) = p.str(&["to"]) else {
        return Json(json!({ "message-count": "1", "messages": [{ "status": "2", "error-text": "Missing to param" }] })).into_response();
    };
    let Some(text) = p.str(&["text"]) else {
        return Json(json!({ "message-count": "1", "messages": [{ "status": "2", "error-text": "Missing text param" }] })).into_response();
    };
    sms(&store, "vonage", &to, p.str(&["from"]), text);
    Json(json!({
        "message-count": "1",
        "messages": [{
            "to": to, "message-id": hex_id(), "status": "0",
            "remaining-balance": "100.00", "message-price": "0.00", "network": "00000",
        }],
    }))
    .into_response()
}

async fn vonage_messages(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let (Some(to), Some(text)) = (p.str(&["to"]), p.str(&["text"])) else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "title": "Invalid params", "detail": "`to` and `text` are required" })),
        )
            .into_response();
    };
    sms(&store, "vonage", &to, p.str(&["from"]), text);
    (StatusCode::ACCEPTED, Json(json!({ "message_uuid": uuid::Uuid::new_v4().to_string() }))).into_response()
}

// ---- Termii ------------------------------------------------------------------------

async fn termii_send(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let to = p.list(&["to"]);
    let Some(text) = p.str(&["sms"]) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "message": "sms is required" }))).into_response();
    };
    if to.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "message": "to is required" }))).into_response();
    }
    for t in &to {
        sms(&store, "termii", t, p.str(&["from"]), text.clone());
    }
    let id = random_digits(16);
    Json(json!({
        "code": "ok", "message_id": id, "message_id_str": id,
        "message": "Successfully Sent", "balance": 1000, "user": "R-Guard",
    }))
    .into_response()
}

// ---- Africa's Talking -------------------------------------------------------------

async fn africastalking(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let to = p.list(&["to", "phoneNumbers"]);
    let Some(text) = p.str(&["message"]) else {
        return (StatusCode::BAD_REQUEST, "Request is missing required form field 'message'").into_response();
    };
    let from = p.str(&["from", "senderId"]);
    let recipients: Vec<Value> = to
        .iter()
        .map(|t| {
            sms(&store, "africastalking", t, from.clone(), text.clone());
            json!({ "statusCode": 101, "number": t, "status": "Success", "cost": "USD 0.0000", "messageId": format!("ATXid_{}", hex_id()) })
        })
        .collect();
    (
        StatusCode::CREATED,
        Json(json!({ "SMSMessageData": {
            "Message": format!("Sent to {n}/{n} Total Cost: USD 0.0000", n = recipients.len()),
            "Recipients": recipients,
        }})),
    )
        .into_response()
}

// ---- AWS SNS ---------------------------------------------------------------------

pub async fn aws_sns(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let action = p.str(&["Action"]).unwrap_or_default();
    let request_id = uuid::Uuid::new_v4();
    let xml = |inner: String| {
        (
            [(header::CONTENT_TYPE, "text/xml")],
            format!(
                r#"<{action}Response xmlns="http://sns.amazonaws.com/doc/2010-03-31/">{inner}<ResponseMetadata><RequestId>{request_id}</RequestId></ResponseMetadata></{action}Response>"#
            ),
        )
            .into_response()
    };
    match action.as_str() {
        "Publish" => {
            let message_id = uuid::Uuid::new_v4();
            if let (Some(to), Some(text)) = (p.str(&["PhoneNumber"]), p.str(&["Message"])) {
                sms(&store, "aws-sns", &to, None, text);
            }
            xml(format!("<PublishResult><MessageId>{message_id}</MessageId></PublishResult>"))
        }
        "" => (StatusCode::BAD_REQUEST, "missing Action").into_response(),
        // SetSMSAttributes, CheckIfPhoneNumberIsOptedOut, ... succeed with an empty result.
        _ => xml(String::new()),
    }
}

// ---- Email APIs --------------------------------------------------------------------

fn email(store: &Store, provider: &'static str, to: &str, from: Option<String>, subject: Option<String>, text: String, html: Option<String>) {
    store.deliver(NewMessage { channel: Channel::Email, provider, to: to.to_string(), from, subject, body: text, html });
}

/// `{"email": "a@b"}` or `"a@b"` → address.
fn email_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o.get("email").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

async fn sendgrid(State(store): AppState, Json(req): Json<Value>) -> Response {
    let from = req.get("from").and_then(email_of);
    let top_subject = req.get("subject").and_then(Value::as_str).map(str::to_string);
    let (mut text, mut html) = (String::new(), None);
    for c in req.get("content").and_then(Value::as_array).into_iter().flatten() {
        let value = c.get("value").and_then(Value::as_str).unwrap_or_default().to_string();
        match c.get("type").and_then(Value::as_str) {
            Some("text/html") => html = Some(value),
            _ => text = value,
        }
    }
    let Some(personalizations) = req.get("personalizations").and_then(Value::as_array) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "errors": [{ "message": "The personalizations field is required.", "field": "personalizations" }] })),
        )
            .into_response();
    };
    for pz in personalizations {
        let subject = pz.get("subject").and_then(Value::as_str).map(str::to_string).or_else(|| top_subject.clone());
        // Dynamic templates are rendered by SendGrid, which we cannot do; the
        // template data usually holds the code, so store it as the body.
        let body = match pz.get("dynamic_template_data") {
            Some(data) if text.is_empty() && html.is_none() => serde_json::to_string_pretty(data).unwrap_or_default(),
            _ => text.clone(),
        };
        for field in ["to", "cc", "bcc"] {
            for r in pz.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(email_of) {
                email(&store, "sendgrid", &r, from.clone(), subject.clone(), body.clone(), html.clone());
            }
        }
    }
    (StatusCode::ACCEPTED, [("x-message-id", hex_id())]).into_response()
}

async fn resend(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let mut to = p.list(&["to"]);
    to.extend(p.list(&["cc"]));
    to.extend(p.list(&["bcc"]));
    if to.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "statusCode": 422, "name": "validation_error", "message": "Missing `to` field." })),
        )
            .into_response();
    }
    let text = p.str(&["text"]).unwrap_or_default();
    for r in &to {
        email(&store, "resend", r, p.str(&["from"]), p.str(&["subject"]), text.clone(), p.str(&["html"]));
    }
    Json(json!({ "id": uuid::Uuid::new_v4().to_string() })).into_response()
}

// ---- Generic -------------------------------------------------------------------------

async fn generic_sms(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let to = p.list(&["to"]);
    let Some(text) = p.str(&["body", "text", "message"]) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "`to` and `body` are required" }))).into_response();
    };
    if to.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "`to` and `body` are required" }))).into_response();
    }
    for t in &to {
        sms(&store, "generic", t, p.str(&["from"]), text.clone());
    }
    (StatusCode::CREATED, Json(json!({ "id": new_id("m"), "recipients": to.len() }))).into_response()
}

async fn generic_email(State(store): AppState, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let p = Params::parse(&headers, &uri, &body);
    let to = p.list(&["to"]);
    if to.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "`to` is required" }))).into_response();
    }
    let text = p.str(&["text", "body"]).unwrap_or_default();
    for t in &to {
        email(&store, "generic", t, p.str(&["from"]), p.str(&["subject"]), text.clone(), p.str(&["html"]));
    }
    (StatusCode::CREATED, Json(json!({ "id": new_id("m"), "recipients": to.len() }))).into_response()
}
