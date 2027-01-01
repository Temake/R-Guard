//! Scenario files: what flows to run against the app under test.
//!
//! ```yaml
//! name: signup with SMS OTP
//! target: http://localhost:3000
//! count: 500           # identities (simulated users)
//! concurrency: 50      # flows in flight at once
//! steps:
//!   - name: signup
//!     request:
//!       method: POST
//!       path: /auth/signup
//!       json: { phone: "{{phone}}", email: "{{email}}" }
//!   - wait_otp: sms
//!   - name: verify
//!     request:
//!       method: POST
//!       path: /auth/verify
//!       json: { phone: "{{phone}}", code: "{{otp}}" }
//!     extract: { token: json.token }
//! ```

use std::{collections::BTreeMap, net::IpAddr, path::Path, time::Duration};

use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::template;
use crate::store::Channel;

/// A duration written as `"30s"`, `"500ms"`, `"2m"` or a number of seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dur(pub Duration);

impl<'de> Deserialize<'de> for Dur {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(f64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Num(n) if n.is_finite() && n >= 0.0 => Ok(Dur(Duration::from_secs_f64(n))),
            Raw::Num(n) => Err(serde::de::Error::custom(format!("invalid duration {n}"))),
            Raw::Text(s) => crate::parse_duration(&s).map(Dur).map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: Option<String>,
    /// Base URL of the app under test, e.g. `http://localhost:3000`.
    pub target: String,
    #[serde(default = "one")]
    pub count: usize,
    #[serde(default = "ten")]
    pub concurrency: usize,
    /// Reach full concurrency gradually over this long. Default: none for
    /// up to 50 concurrent flows, then 1 s per 50 flows (at most 30 s).
    pub ramp_up: Option<Dur>,
    /// At most this many HTTP requests per second to the app, across all flows.
    pub rate: Option<f64>,
    /// Stop the run when this many flows in a row have failed (the app is
    /// probably down). Default 50; 0 never stops.
    pub stop_after_failures: Option<usize>,
    /// Hold back new flows while this machine is out of CPU or memory.
    #[serde(default)]
    pub guard: GuardSpec,
    /// Per-request timeout (default 30s).
    pub timeout: Option<Dur>,
    /// Default time to wait for an OTP (default 30s).
    pub otp_wait: Option<Dur>,
    /// Headers sent with every request.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Extra variables available as `{{name}}`.
    #[serde(default)]
    pub vars: serde_json::Map<String, Value>,
    pub steps: Vec<Step>,
}

/// `guard:` settings; see [`super::limits::GuardConfig`] for the defaults.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardSpec {
    pub enabled: Option<bool>,
    /// CPU percentage (whole machine) above which new flows wait. Default 90.
    pub max_cpu: Option<f32>,
    /// Free memory below which new flows wait. Default: 512 MB or 5% of RAM.
    pub min_free_memory_mb: Option<u64>,
    /// Stop the run if new flows have waited this long without a break. Default 60s.
    pub max_pause: Option<Dur>,
}

fn one() -> usize {
    1
}
fn ten() -> usize {
    10
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: Option<String>,
    pub request: Option<RequestSpec>,
    pub wait_otp: Option<WaitSpec>,
    pub wait_message: Option<WaitSpec>,
    pub sleep: Option<Dur>,
    pub expect: Option<Expect>,
    /// `var: expression`, see [`super::exec`] for the expression forms.
    #[serde(default)]
    pub extract: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Request,
    WaitOtp,
    WaitMessage,
    Sleep,
}

impl StepKind {
    pub fn label(self) -> &'static str {
        match self {
            StepKind::Request => "request",
            StepKind::WaitOtp => "wait_otp",
            StepKind::WaitMessage => "wait_message",
            StepKind::Sleep => "sleep",
        }
    }
}

impl Step {
    pub fn kind(&self) -> StepKind {
        if self.request.is_some() {
            StepKind::Request
        } else if self.wait_otp.is_some() {
            StepKind::WaitOtp
        } else if self.wait_message.is_some() {
            StepKind::WaitMessage
        } else {
            StepKind::Sleep
        }
    }

    /// Display name: the given name, else something descriptive.
    pub fn display_name(&self, i: usize) -> String {
        if let Some(n) = &self.name {
            return n.clone();
        }
        match (&self.request, &self.wait_otp, &self.wait_message) {
            (Some(r), _, _) => format!("{} {}", r.method.to_ascii_uppercase(), r.path.as_deref().or(r.url.as_deref()).unwrap_or("")),
            (_, Some(w), _) => format!("wait_otp{}", w.channel.map(|c| format!(" ({})", channel_name(c))).unwrap_or_default()),
            (_, _, Some(_)) => "wait_message".into(),
            _ => format!("step {}", i + 1),
        }
    }
}

pub fn channel_name(c: Channel) -> &'static str {
    match c {
        Channel::Sms => "sms",
        Channel::Email => "email",
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSpec {
    #[serde(default = "get")]
    pub method: String,
    /// Path appended to `target`.
    pub path: Option<String>,
    /// Absolute URL, instead of `path`.
    pub url: Option<String>,
    #[serde(default)]
    pub query: BTreeMap<String, Value>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub json: Option<Value>,
    pub form: Option<BTreeMap<String, Value>>,
    pub body: Option<String>,
    pub timeout: Option<Dur>,
}

fn get() -> String {
    "GET".into()
}

/// `wait_otp: sms` or `wait_otp: { channel: sms, timeout: 30s, as: code }`.
#[derive(Debug, Default)]
pub struct WaitSpec {
    pub channel: Option<Channel>,
    pub timeout: Option<Dur>,
    /// Variable to store the result in (`otp` for wait_otp, `link` for wait_message).
    pub var: Option<String>,
    /// Custom regex for the code; first capture group wins.
    pub pattern: Option<String>,
    /// wait_message: pick the first link containing this text.
    pub link_contains: Option<String>,
}

impl<'de> Deserialize<'de> for WaitSpec {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Full {
            channel: Option<Channel>,
            timeout: Option<Dur>,
            #[serde(rename = "as")]
            var: Option<String>,
            pattern: Option<String>,
            link_contains: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Channel(Channel),
            Full(Full),
            Any(Option<String>),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Channel(c) => WaitSpec { channel: Some(c), ..Default::default() },
            Raw::Full(f) => WaitSpec { channel: f.channel, timeout: f.timeout, var: f.var, pattern: f.pattern, link_contains: f.link_contains },
            Raw::Any(None) => WaitSpec::default(),
            Raw::Any(Some(s)) if s == "any" => WaitSpec::default(),
            Raw::Any(Some(s)) => return Err(serde::de::Error::custom(format!("expected `sms`, `email`, `any` or a map, got `{s}`"))),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// One status or a list. Default: any 2xx.
    pub status: Option<StatusSpec>,
    pub body_contains: Option<String>,
    /// `path: expected value`, e.g. `data.verified: true`.
    #[serde(default)]
    pub json: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum StatusSpec {
    One(u16),
    Many(Vec<u16>),
}

impl StatusSpec {
    pub fn allows(&self, s: u16) -> bool {
        match self {
            StatusSpec::One(x) => *x == s,
            StatusSpec::Many(v) => v.contains(&s),
        }
    }
}

// ---- loading & validation ------------------------------------------------------------

pub fn load(path: &Path) -> Result<Scenario, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse(text: &str) -> Result<Scenario, String> {
    // JSON is valid YAML, so one parser covers both.
    yaml_serde::from_str(text).map_err(|e| e.to_string())
}

/// Built-in per-identity variables.
pub const BUILTINS: &[&str] = &["phone", "phone_digits", "email", "index", "run_id"];

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

pub const EXTRACT_FORMS: &str =
    "status, body, json, json.<path>, header.<name>, cookie.<name>, regex:<pattern>; alternatives a|b, optional with a trailing ?";

impl Scenario {
    pub fn request_timeout(&self) -> Duration {
        self.timeout.map_or(Duration::from_secs(30), |d| d.0)
    }

    pub fn otp_timeout(&self) -> Duration {
        self.otp_wait.map_or(Duration::from_secs(30), |d| d.0)
    }

    /// The ramp-up actually used: the configured one, or a default that
    /// grows with concurrency so big runs do not start all at once.
    pub fn effective_ramp_up(&self) -> Duration {
        match self.ramp_up {
            Some(d) => d.0,
            None if self.concurrency > 50 => Duration::from_secs_f64((self.concurrency as f64 / 50.0).min(30.0)),
            None => Duration::ZERO,
        }
    }

    pub fn stop_after(&self) -> usize {
        self.stop_after_failures.unwrap_or(50)
    }

    /// Checks everything that can be checked before sending a request.
    pub fn validate(&self, allow_hosts: &[String]) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();

        match reqwest::Url::parse(&self.target) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => {
                if let Some(host) = u.host_str()
                    && !host_allowed(host, allow_hosts)
                {
                    errs.push(not_allowed_msg(host));
                }
            }
            Ok(u) => errs.push(format!("target: unsupported scheme `{}`", u.scheme())),
            Err(e) => errs.push(format!("target `{}`: {e}", self.target)),
        }
        if self.count == 0 {
            errs.push("count must be at least 1".into());
        }
        if self.concurrency == 0 {
            errs.push("concurrency must be at least 1".into());
        }
        if self.steps.is_empty() {
            errs.push("steps: at least one step is required".into());
        }
        if self.rate.is_some_and(|r| !(r > 0.0 && r.is_finite())) {
            errs.push("rate must be a positive number of requests per second".into());
        }
        if self.guard.max_cpu.is_some_and(|c| !(10.0..=100.0).contains(&c)) {
            errs.push("guard.max_cpu must be between 10 and 100".into());
        }

        let mut defined: Vec<String> = BUILTINS.iter().map(|s| s.to_string()).collect();
        defined.extend(self.vars.keys().cloned());
        let mut refs = Vec::new();
        for v in self.headers.values() {
            refs.extend(template::refs(v));
        }
        check_refs("headers", &refs, &defined, &mut errs);

        for (i, step) in self.steps.iter().enumerate() {
            let at = format!("step {} ({})", i + 1, step.display_name(i));
            let actions = [step.request.is_some(), step.wait_otp.is_some(), step.wait_message.is_some(), step.sleep.is_some()]
                .iter()
                .filter(|x| **x)
                .count();
            if actions != 1 {
                errs.push(format!("{at}: needs exactly one of request, wait_otp, wait_message, sleep"));
                continue;
            }
            let mut refs = Vec::new();
            if let Some(r) = &step.request {
                if !METHODS.contains(&r.method.to_ascii_uppercase().as_str()) {
                    errs.push(format!("{at}: unknown method `{}`", r.method));
                }
                match (&r.path, &r.url) {
                    (Some(_), Some(_)) | (None, None) => errs.push(format!("{at}: give exactly one of path or url")),
                    (_, Some(url)) if template::refs(url).is_empty() => match reqwest::Url::parse(url) {
                        Ok(u) => {
                            if let Some(host) = u.host_str()
                                && !host_allowed(host, allow_hosts)
                            {
                                errs.push(format!("{at}: {}", not_allowed_msg(host)));
                            }
                        }
                        Err(e) => errs.push(format!("{at}: url `{url}`: {e}")),
                    },
                    _ => {}
                }
                if [r.json.is_some(), r.form.is_some(), r.body.is_some()].iter().filter(|x| **x).count() > 1 {
                    errs.push(format!("{at}: use only one of json, form, body"));
                }
                for s in r.path.iter().chain(&r.url).chain(r.headers.values()).chain(&r.body) {
                    refs.extend(template::refs(s));
                }
                for v in r.query.values().chain(r.form.iter().flat_map(|f| f.values())).chain(&r.json) {
                    template::refs_in_value(v, &mut refs);
                }
                if let Some(e) = &step.expect {
                    if let Some(s) = &e.body_contains {
                        refs.extend(template::refs(s));
                    }
                    e.json.values().for_each(|v| template::refs_in_value(v, &mut refs));
                }
                for (var, expr) in &step.extract {
                    if let Err(e) = check_extract(expr) {
                        errs.push(format!("{at}: extract `{var}`: {e}"));
                    }
                }
            } else {
                if step.expect.is_some() || !step.extract.is_empty() {
                    errs.push(format!("{at}: expect and extract only apply to request steps"));
                }
                if let Some(p) = step.wait_otp.as_ref().or(step.wait_message.as_ref()).and_then(|w| w.pattern.as_ref())
                    && let Err(e) = Regex::new(p)
                {
                    errs.push(format!("{at}: pattern: {e}"));
                }
            }
            check_refs(&at, &refs, &defined, &mut errs);

            // Variables this step defines, for the steps after it.
            defined.extend(step.extract.keys().cloned());
            if let Some(w) = &step.wait_otp {
                defined.push(w.var.clone().unwrap_or_else(|| "otp".into()));
            }
            if let Some(w) = &step.wait_message {
                defined.push(w.var.clone().unwrap_or_else(|| "link".into()));
            }
        }

        if errs.is_empty() { Ok(()) } else { Err(errs) }
    }
}

fn check_refs(at: &str, refs: &[String], defined: &[String], errs: &mut Vec<String>) {
    for r in refs {
        let root = r.split('.').next().unwrap_or(r);
        if root == "env" || template::DYNAMIC.contains(&root) || defined.iter().any(|d| d == root) {
            continue;
        }
        errs.push(format!(
            "{at}: `{{{{{r}}}}}` is not defined here (available: {})",
            defined.join(", ")
        ));
    }
}

/// Splits an extraction expression into its `|` alternatives and whether it
/// ends in `?` (optional). A `regex:` expression is never split, since `|` is
/// part of regex syntax.
pub fn split_extract(expr: &str) -> (Vec<&str>, bool) {
    let expr = expr.trim();
    let (expr, optional) = match expr.strip_suffix('?') {
        Some(e) if !expr.starts_with("regex:") => (e, true),
        _ => (expr, false),
    };
    if expr.starts_with("regex:") {
        return (vec![expr], optional);
    }
    (expr.split('|').map(str::trim).filter(|s| !s.is_empty()).collect(), optional)
}

fn check_extract(expr: &str) -> Result<(), String> {
    let (alternatives, _) = split_extract(expr);
    if alternatives.is_empty() {
        return Err("empty expression".into());
    }
    alternatives.into_iter().try_for_each(check_one_extract)
}

fn check_one_extract(expr: &str) -> Result<(), String> {
    let ok = matches!(expr, "status" | "body" | "json")
        || expr.starts_with("json.")
        || expr.starts_with("header.")
        || expr.starts_with("cookie.");
    if let Some(p) = expr.strip_prefix("regex:") {
        return Regex::new(p).map(|_| ()).map_err(|e| e.to_string());
    }
    if ok { Ok(()) } else { Err(format!("unknown expression `{expr}` (use {EXTRACT_FORMS})")) }
}

fn not_allowed_msg(host: &str) -> String {
    format!(
        "host `{host}` is not local or private. R-Guard only sends load to apps you run yourself; \
         if this is your own server, pass --allow-host {host}"
    )
}

/// Loopback, private networks and reserved local names are always allowed;
/// anything else must be listed explicitly.
pub fn host_allowed(host: &str, allow: &[String]) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if allow.iter().any(|a| a.eq_ignore_ascii_case(&h)) {
        return true;
    }
    if h == "localhost" || h == "host.docker.internal" {
        return true;
    }
    if [".localhost", ".local", ".test", ".internal", ".lan"].iter().any(|s| h.ends_with(s)) {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name: signup
target: http://localhost:3000
count: 5
concurrency: 2
vars: { password: "Secret123!" }
steps:
  - name: signup
    request:
      method: POST
      path: /auth/signup
      json: { phone: "{{phone}}", email: "{{email}}", password: "{{password}}" }
    expect: { status: [200, 201] }
    extract: { user_id: json.id }
  - wait_otp: sms
  - request:
      method: post
      path: /auth/verify/{{user_id}}
      json: { code: "{{otp}}" }
    extract: { token: json.token }
  - wait_message: { channel: email, link_contains: /confirm }
  - sleep: 100ms
  - request:
      path: /me
      headers: { Authorization: "Bearer {{token}}", X-Link: "{{link}}", X-Key: "{{env.API_KEY}}" }
"#;

    #[test]
    fn parses_and_validates() {
        let s = parse(GOOD).unwrap();
        assert_eq!(s.count, 5);
        assert_eq!(s.steps[1].wait_otp.as_ref().unwrap().channel, Some(Channel::Sms));
        assert_eq!(s.steps[4].sleep, Some(Dur(Duration::from_millis(100))));
        assert_eq!(s.steps[2].display_name(2), "POST /auth/verify/{{user_id}}");
        s.validate(&[]).unwrap();
    }

    #[test]
    fn undefined_variable_and_order() {
        let s = parse(
            r#"
target: http://127.0.0.1:3000
steps:
  - request: { method: POST, path: /verify, json: { code: "{{otp}}" } }
  - wait_otp: {}
"#,
        )
        .unwrap();
        let errs = s.validate(&[]).unwrap_err();
        assert!(errs[0].contains("{{otp}}") && errs[0].contains("not defined"), "{errs:?}");
    }

    #[test]
    fn rejects_public_hosts_unless_allowed() {
        let s = parse("target: https://api.example.com\nsteps: [ { sleep: 1 } ]").unwrap();
        assert!(s.validate(&[]).unwrap_err()[0].contains("--allow-host api.example.com"));
        s.validate(&["api.example.com".into()]).unwrap();
    }

    #[test]
    fn rejects_bad_steps() {
        let s = parse(
            r#"
target: http://localhost
steps:
  - { request: { path: /a }, sleep: 1 }
  - { request: { method: FETCH, path: /a } }
  - { request: { path: /a }, extract: { x: foo.bar } }
  - { wait_otp: sms, extract: { x: json } }
"#,
        )
        .unwrap();
        let errs = s.validate(&[]).unwrap_err();
        assert_eq!(errs.len(), 4, "{errs:?}");
    }

    #[test]
    fn extract_alternatives_and_optional() {
        assert_eq!(split_extract("json.a | json.b?"), (vec!["json.a", "json.b"], true));
        assert_eq!(split_extract("json.token"), (vec!["json.token"], false));
        assert_eq!(split_extract("regex:a|b"), (vec!["regex:a|b"], false));
        assert!(check_extract("json.a|nope.b").is_err());
        assert!(check_extract("json.a|header.x?").is_ok());
    }

    #[test]
    fn unknown_fields_are_errors() {
        assert!(parse("target: http://localhost\nconcurency: 5\nsteps: []").unwrap_err().contains("concurency"));
    }

    #[test]
    fn hosts() {
        for h in ["localhost", "127.0.0.1", "10.1.2.3", "192.168.0.10", "172.20.0.5", "[::1]", "api.test", "app.local", "host.docker.internal"] {
            assert!(host_allowed(h, &[]), "{h}");
        }
        for h in ["example.com", "8.8.8.8", "172.32.0.1", "localhost.evil.com"] {
            assert!(!host_allowed(h, &[]), "{h}");
        }
    }
}
