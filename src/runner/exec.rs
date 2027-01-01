//! Executes one flow (all steps of a scenario) for one identity.
//!
//! Extraction expressions (`extract: { var: expr }`):
//! `status`, `body`, `json`, `json.<path>`, `header.<name>`, `cookie.<name>`,
//! `regex:<pattern>` (first capture group, or the whole match, of the body).

use std::{collections::BTreeMap, time::Instant};

use chrono::{DateTime, Utc};
use regex::Regex;
use reqwest::header::{COOKIE, HeaderMap, SET_COOKIE};
use serde::Serialize;
use serde_json::Value;

use super::{
    catcher::{Catcher, WaitFor},
    scenario::{RequestSpec, Scenario, Step, StepKind, host_allowed},
    template::{Vars, json_path, render_text, render_value, to_text},
};
use crate::store::{Channel, Identity};

pub struct Shared {
    pub scenario: Scenario,
    pub catcher: Catcher,
    pub client: reqwest::Client,
    pub run_id: String,
    pub allow_hosts: Vec<String>,
    /// Shared request-rate limit (`rate:`), if any.
    pub limiter: Option<super::limits::RateLimiter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepOutcome {
    pub step: usize,
    pub ok: bool,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Short, groupable reason ("unexpected status 500", "no OTP within 30s").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Specifics for this flow (response body excerpt, actual values).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// For wait steps: time from the previous request being sent to the message arriving.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FlowResult {
    pub index: usize,
    pub phone: String,
    pub email: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub steps: Vec<StepOutcome>,
}

struct Fail {
    error: String,
    detail: Option<String>,
    status: Option<u16>,
}

impl Fail {
    fn new(error: impl Into<String>) -> Self {
        Fail { error: error.into(), detail: None, status: None }
    }
    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
}

#[derive(Default)]
struct Done {
    status: Option<u16>,
    delivery_ms: Option<u64>,
}

struct Flow<'a> {
    sh: &'a Shared,
    ident: Identity,
    vars: Vars,
    cookies: BTreeMap<String, String>,
    last_sent: Option<DateTime<Utc>>,
}

pub fn identity_vars(scenario: &Scenario, run_id: &str, ident: &Identity) -> Vars {
    let mut vars = Vars::default();
    for (k, v) in &scenario.vars {
        vars.set(k.clone(), v.clone());
    }
    vars.set("phone", Value::String(ident.phone.clone()));
    vars.set("phone_digits", Value::String(ident.phone.trim_start_matches('+').to_string()));
    vars.set("email", Value::String(ident.email.clone()));
    vars.set("index", Value::from(ident.index));
    vars.set("run_id", Value::String(run_id.to_string()));
    vars
}

pub async fn run_flow(sh: &Shared, ident: Identity) -> FlowResult {
    let started = Instant::now();
    let vars = identity_vars(&sh.scenario, &sh.run_id, &ident);
    let mut flow = Flow { sh, ident, vars, cookies: BTreeMap::new(), last_sent: None };
    let mut steps = Vec::with_capacity(sh.scenario.steps.len());
    let mut ok = true;

    for (i, step) in sh.scenario.steps.iter().enumerate() {
        // Wait for a rate-limit slot before timing, so throttling does not
        // show up as app latency.
        if step.kind() == StepKind::Request
            && let Some(l) = &sh.limiter
        {
            l.acquire().await;
        }
        let t0 = Instant::now();
        let result = match step.kind() {
            StepKind::Request => flow.request(step, step.request.as_ref().expect("validated")).await,
            StepKind::WaitOtp | StepKind::WaitMessage => flow.wait(step).await,
            StepKind::Sleep => {
                tokio::time::sleep(step.sleep.expect("validated").0).await;
                Ok(Done::default())
            }
        };
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        match result {
            Ok(d) => steps.push(StepOutcome { step: i, ok: true, elapsed_ms, status: d.status, error: None, detail: None, delivery_ms: d.delivery_ms }),
            Err(f) => {
                steps.push(StepOutcome { step: i, ok: false, elapsed_ms, status: f.status, error: Some(f.error), detail: f.detail, delivery_ms: None });
                ok = false;
                break;
            }
        }
    }

    FlowResult {
        index: flow.ident.index,
        phone: flow.ident.phone,
        email: flow.ident.email,
        ok,
        elapsed_ms: started.elapsed().as_millis() as u64,
        steps,
    }
}

fn excerpt(body: &str) -> String {
    let one_line: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 300 {
        format!("{}…", one_line.chars().take(300).collect::<String>())
    } else {
        one_line
    }
}

impl Flow<'_> {
    async fn request(&mut self, step: &Step, r: &RequestSpec) -> Result<Done, Fail> {
        let sc = &self.sh.scenario;
        let render = |s: &str, vars: &Vars| render_text(s, vars).map_err(Fail::new);

        let url = match (&r.url, &r.path) {
            (Some(u), _) => render(u, &self.vars)?,
            (None, Some(p)) => {
                let p = render(p, &self.vars)?;
                let sep = if p.starts_with('/') { "" } else { "/" };
                format!("{}{sep}{p}", sc.target.trim_end_matches('/'))
            }
            (None, None) => unreachable!("validated"),
        };
        let mut url = reqwest::Url::parse(&url).map_err(|e| Fail::new("invalid url").detail(format!("{url}: {e}")))?;
        let host = url.host_str().unwrap_or_default().to_string();
        if !host_allowed(&host, &self.sh.allow_hosts) {
            return Err(Fail::new(format!("host `{host}` not allowed (use --allow-host)")));
        }
        if !r.query.is_empty() {
            let mut pairs = Vec::new();
            for (k, v) in &r.query {
                pairs.push((k.clone(), to_text(&render_value(v, &self.vars).map_err(Fail::new)?)));
            }
            url.query_pairs_mut().extend_pairs(pairs);
        }

        let method = reqwest::Method::from_bytes(r.method.to_ascii_uppercase().as_bytes()).expect("validated");
        let timeout = r.timeout.map_or(sc.request_timeout(), |d| d.0);
        let mut req = self.sh.client.request(method, url).timeout(timeout);

        let mut has_cookie_header = false;
        for (k, v) in sc.headers.iter().chain(&r.headers) {
            has_cookie_header |= k.eq_ignore_ascii_case("cookie");
            req = req.header(k.as_str(), render(v, &self.vars)?);
        }
        if !has_cookie_header && !self.cookies.is_empty() {
            let jar = self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
            req = req.header(COOKIE, jar);
        }
        if let Some(j) = &r.json {
            req = req.json(&render_value(j, &self.vars).map_err(Fail::new)?);
        } else if let Some(f) = &r.form {
            let mut pairs = Vec::new();
            for (k, v) in f {
                pairs.push((k.clone(), to_text(&render_value(v, &self.vars).map_err(Fail::new)?)));
            }
            req = req.form(&pairs);
        } else if let Some(b) = &r.body {
            req = req.body(render(b, &self.vars)?);
        }

        self.last_sent = Some(Utc::now());
        let resp = req.send().await.map_err(|e| {
            let reason = if e.is_timeout() {
                format!("timeout after {timeout:?}")
            } else if e.is_connect() {
                "connection failed".to_string()
            } else {
                "request failed".to_string()
            };
            Fail::new(reason).detail(e.to_string())
        })?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        self.store_cookies(&headers);
        let body = resp.text().await.unwrap_or_default();
        let json: Option<Value> = serde_json::from_str(&body).ok();
        let fail = |error: String| Fail { error, detail: Some(excerpt(&body)), status: Some(status) };

        // Expectations.
        let expect = step.expect.as_ref();
        match expect.and_then(|e| e.status.as_ref()) {
            Some(s) if !s.allows(status) => return Err(fail(format!("unexpected status {status}"))),
            None if !(200..300).contains(&status) => return Err(fail(format!("unexpected status {status}"))),
            _ => {}
        }
        if let Some(e) = expect {
            if let Some(needle) = &e.body_contains {
                let needle = render(needle, &self.vars)?;
                if !body.contains(&needle) {
                    return Err(fail(format!("body does not contain `{needle}`")));
                }
            }
            for (path, want) in &e.json {
                let want = render_value(want, &self.vars).map_err(Fail::new)?;
                let path = path.strip_prefix("json.").unwrap_or(path);
                let got = json.as_ref().and_then(|j| json_path(j, path));
                if got != Some(&want) {
                    return Err(Fail {
                        error: format!("json `{path}` mismatch"),
                        detail: Some(format!(
                            "expected {want}, got {}",
                            got.map_or("nothing".to_string(), |g| g.to_string())
                        )),
                        status: Some(status),
                    });
                }
            }
        }

        // Extraction.
        // `a|b|c` tries each alternative in turn; a trailing `?` makes the
        // value optional (unset becomes an empty string instead of a failure).
        for (var, expr) in &step.extract {
            let (alternatives, optional) = super::scenario::split_extract(expr);
            let value = alternatives.iter().find_map(|e| self.eval(e, status, &headers, &body, json.as_ref()));
            match value {
                Some(v) => self.vars.set(var.clone(), v),
                None if optional => self.vars.set(var.clone(), Value::Null),
                None => return Err(fail(format!("could not extract `{var}` from {expr}"))),
            }
        }
        Ok(Done { status: Some(status), delivery_ms: None })
    }

    fn eval(&self, expr: &str, status: u16, headers: &HeaderMap, body: &str, json: Option<&Value>) -> Option<Value> {
        match expr {
            "status" => return Some(Value::from(status)),
            "body" => return Some(Value::String(body.to_string())),
            "json" => return json.cloned(),
            _ => {}
        }
        if let Some(path) = expr.strip_prefix("json.") {
            return json.and_then(|j| json_path(j, path)).cloned();
        }
        if let Some(name) = expr.strip_prefix("header.") {
            return headers.get(name).and_then(|v| v.to_str().ok()).map(|v| Value::String(v.to_string()));
        }
        if let Some(name) = expr.strip_prefix("cookie.") {
            return self.cookies.get(name).map(|v| Value::String(v.clone()));
        }
        if let Some(p) = expr.strip_prefix("regex:") {
            let re = Regex::new(p).ok()?;
            let c = re.captures(body)?;
            return c.get(1).or_else(|| c.get(0)).map(|m| Value::String(m.as_str().to_string()));
        }
        None
    }

    /// A minimal per-flow cookie jar: name → value, ignoring domain and path.
    fn store_cookies(&mut self, headers: &HeaderMap) {
        for h in headers.get_all(SET_COOKIE) {
            let Ok(h) = h.to_str() else { continue };
            let mut parts = h.split(';');
            let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { continue };
            let name = name.trim().to_string();
            let expired = parts.any(|a| {
                let a = a.trim().to_ascii_lowercase();
                a == "max-age=0" || a.starts_with("max-age=-") || a.contains("1970")
            });
            if expired || value.trim().is_empty() {
                self.cookies.remove(&name);
            } else {
                self.cookies.insert(name, value.trim().to_string());
            }
        }
    }

    async fn wait(&mut self, step: &Step) -> Result<Done, Fail> {
        let sc = &self.sh.scenario;
        let (w, want_code) = match (&step.wait_otp, &step.wait_message) {
            (Some(w), _) => (w, true),
            (_, Some(w)) => (w, false),
            _ => unreachable!("validated"),
        };
        let wait = w.timeout.map_or(sc.otp_timeout(), |d| d.0);
        let found = self
            .sh
            .catcher
            .wait(
                &self.sh.run_id,
                &self.ident,
                &WaitFor { channel: w.channel, wait, pattern: w.pattern.as_deref(), require_code: want_code },
            )
            .await
            .map_err(|e| Fail::new("R-Guard error").detail(e))?;

        let to = match w.channel {
            Some(Channel::Sms) => self.ident.phone.clone(),
            Some(Channel::Email) => self.ident.email.clone(),
            None => format!("{} / {}", self.ident.phone, self.ident.email),
        };
        let what = if want_code { "OTP" } else { "message" };
        let Some(c) = found else {
            return Err(Fail::new(format!("no {what} received within {wait:?}")).detail(format!("sent to {to}")));
        };

        let delivery_ms = match (c.received_at, self.last_sent) {
            (Some(rx), Some(tx)) => Some((rx - tx).num_milliseconds().max(0) as u64),
            _ => None,
        };
        if want_code {
            let code = c.code.unwrap_or_default();
            self.vars.set(w.var.clone().unwrap_or_else(|| "otp".into()), Value::String(code));
        } else {
            let link = c.links.iter().find(|l| w.link_contains.as_ref().is_none_or(|needle| l.contains(needle.as_str())));
            let Some(link) = link else {
                let detail = match &w.link_contains {
                    Some(n) => format!("no link containing `{n}` in {:?}", c.links),
                    None => "message has no links".into(),
                };
                return Err(Fail::new("no matching link in message").detail(detail));
            };
            self.vars.set(w.var.clone().unwrap_or_else(|| "link".into()), Value::String(link.clone()));
        }
        Ok(Done { status: None, delivery_ms })
    }
}
