//! Picks the OTP flow out of the discovered endpoints and writes a scenario.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use super::{
    mockdata::{self, Kind},
    model::{BodyKind, Discovery, Endpoint, Schema},
};
use crate::runner::scenario;

#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub signup: Option<String>,
    pub send_otp: Option<String>,
    pub verify: Option<String>,
    pub me: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Signup,
    SendOtp,
    Verify,
    Login,
    Me,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Signup => "signup",
            Role::SendOtp => "send OTP",
            Role::Verify => "verify OTP",
            Role::Login => "login",
            Role::Me => "authenticated check",
        }
    }
}

#[derive(Debug)]
pub struct Generated {
    pub yaml: String,
    /// The chosen flow: (role, endpoint label).
    pub flow: Vec<(Role, String)>,
    pub notes: Vec<String>,
}

fn words(ep: &Endpoint) -> String {
    ep.path.to_ascii_lowercase()
}

fn any(s: &str, keys: &[&str]) -> bool {
    keys.iter().any(|k| s.contains(k))
}

fn has_kind(ep: &Endpoint, k: Kind, verify_ctx: bool) -> bool {
    ep.body_fields().iter().any(|f| mockdata::kind(&f.name, &f.schema, verify_ctx) == k)
        || ep.query.iter().any(|f| mockdata::kind(&f.name, &f.schema, verify_ctx) == k)
}

fn is_write(ep: &Endpoint) -> bool {
    matches!(ep.method.as_str(), "POST" | "PUT" | "PATCH")
}

pub fn score(ep: &Endpoint, role: Role) -> i32 {
    let w = words(ep);
    let contact = has_kind(ep, Kind::Phone, false) || has_kind(ep, Kind::Email, false);
    let otp = has_kind(ep, Kind::Otp, true);
    match role {
        Role::Verify => {
            if !is_write(ep) || !otp {
                return 0;
            }
            let mut s = 10;
            if any(&w, &["verify", "confirm", "validate", "otp", "activate", "2fa", "mfa", "check", "code"]) { s += 10 }
            if any(&w, &["resend", "send", "request"]) { s -= 15 }
            if any(&w, &["reset", "forgot", "password", "change"]) { s -= 6 }
            if ep.auth { s -= 5 }
            s.max(0)
        }
        Role::Signup => {
            if ep.method != "POST" || !contact || otp || ep.auth {
                return 0;
            }
            let mut s = 5;
            if any(&w, &["register", "signup", "sign-up", "sign_up", "create-account", "createaccount", "join", "onboard", "enroll"]) { s += 20 }
            if w.ends_with("/users") || w.ends_with("/accounts") || w.ends_with("/customers") { s += 8 }
            if any(&w, &["admin", "invite"]) { s -= 10 }
            if any(&w, &["login", "signin", "sign-in", "otp", "send", "resend"]) { s -= 4 }
            s.max(0)
        }
        Role::SendOtp => {
            if ep.method != "POST" || !contact || otp || ep.auth {
                return 0;
            }
            let mut s = 3;
            if !any(&w, &["otp", "send", "request", "code", "login", "signin", "sign-in", "magic", "passwordless", "start", "initiate"]) {
                return 0;
            }
            s += 10;
            if w.contains("otp") && any(&w, &["send", "request", "generate"]) { s += 5 }
            if w.contains("resend") { s -= 5 }
            if has_kind(ep, Kind::Password, false) { s -= 6 }
            if any(&w, &["register", "signup", "sign-up"]) { s -= 3 }
            s.max(0)
        }
        Role::Login => {
            if ep.method != "POST" || ep.auth || !has_kind(ep, Kind::Password, false) {
                return 0;
            }
            if !(contact || has_kind(ep, Kind::Username, false)) {
                return 0;
            }
            let mut s = 5;
            if any(&w, &["login", "signin", "sign-in", "token", "session", "authenticate"]) { s += 20 }
            if any(&w, &["register", "signup"]) { s -= 10 }
            s.max(0)
        }
        Role::Me => {
            if ep.method != "GET" || !ep.auth || !ep.path_params.is_empty() {
                return 0;
            }
            let last = w.rsplit('/').next().unwrap_or("");
            let mut s = 5;
            if matches!(last, "me" | "profile" | "account" | "whoami" | "session" | "user" | "current" | "current-user") { s += 20 }
            s - (w.matches('/').count() as i32).min(4)
        }
    }
}

fn find<'a>(d: &'a Discovery, spec: &str) -> Result<&'a Endpoint, String> {
    let spec = spec.trim();
    let (method, path) = match spec.split_once(' ') {
        Some((m, p)) => (Some(m.to_ascii_uppercase()), p.trim()),
        None => (None, spec),
    };
    let path = super::model::normalize_path(path);
    d.endpoints
        .iter()
        .find(|e| e.path == path && method.as_ref().is_none_or(|m| *m == e.method))
        .ok_or_else(|| format!("no endpoint `{spec}` was discovered (see the list above)"))
}

fn best<'a>(d: &'a Discovery, role: Role, exclude: &[&Endpoint]) -> Option<&'a Endpoint> {
    d.endpoints
        .iter()
        .filter(|e| !exclude.iter().any(|x| std::ptr::eq(*x, *e)))
        .map(|e| (score(e, role), e))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, e)| e)
}

fn pick<'a>(d: &'a Discovery, role: Role, over: &Option<String>, exclude: &[&Endpoint]) -> Result<Option<&'a Endpoint>, String> {
    match over {
        Some(spec) => find(d, spec).map(Some),
        None => Ok(best(d, role, exclude)),
    }
}

/// A scenario variable name from a field name: `userId` → `user_id`.
fn var_name(field: &str) -> String {
    let mut out = String::new();
    for (i, c) in field.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' });
    }
    out
}

fn is_ref_field(name: &str) -> bool {
    let n = name.to_ascii_lowercase().replace(['_', '-'], "");
    (n.ends_with("id") && n.len() > 2 && !n.ends_with("deviceid") && !n.ends_with("requestid"))
        || matches!(n.as_str(), "id" | "reference" | "ref" | "requestref" | "verificationsid" | "sid" | "pinid")
}

/// Extraction alternatives for a reference value returned by an earlier step.
fn ref_extract(field: &str) -> String {
    let mut alts = vec![format!("json.{field}"), format!("json.data.{field}")];
    if !matches!(field, "id") {
        alts.extend(["json.id".to_string(), "json.data.id".to_string(), "json.user.id".to_string(), "json.data.user.id".to_string()]);
    }
    alts.join("|")
}

const TOKEN_FALLBACK: &str = "json.access_token|json.accessToken|json.token|json.data.token|json.data.access_token|json.data.accessToken|json.tokens.accessToken|json.tokens.access_token|json.jwt";

struct StepOut {
    yaml: String,
}

struct Builder {
    notes: Vec<String>,
    /// Variables extracted so far → the field names they satisfy.
    refs: Vec<(String, String)>,
}

impl Builder {
    fn request(&mut self, name: &str, ep: &Endpoint, verify_ctx: bool, extract: &[(String, String)], auth_header: bool) -> StepOut {
        let mut y = String::new();
        let _ = writeln!(y, "  - name: {}", q(name));
        let _ = writeln!(y, "    # {}", ep.source);
        let _ = writeln!(y, "    request:");
        let _ = writeln!(y, "      method: {}", ep.method);

        // Path parameters come from earlier extractions.
        let mut path = ep.path.clone();
        for p in &ep.path_params {
            let var = self.ref_var(p);
            path = path.replace(&format!("{{{p}}}"), &format!("{{{{{var}}}}}"));
        }
        let _ = writeln!(y, "      path: {}", q(&path));

        let required_query: Vec<_> = ep.query.iter().filter(|f| f.required).collect();
        if !required_query.is_empty() {
            let _ = writeln!(y, "      query:");
            for f in required_query {
                let v = mockdata::value(&f.name, &f.schema, verify_ctx, &mut self.notes);
                let _ = writeln!(y, "        {}: {}", key(&f.name), v);
            }
        }
        if auth_header {
            let _ = writeln!(y, "      headers:");
            let _ = writeln!(y, "        Authorization: {}", q("Bearer {{token}}"));
        }
        if let Some(body) = &ep.body {
            let mut v = mockdata::object(body, verify_ctx, &mut self.notes);
            self.link_refs(body, &mut v);
            let label = if ep.body_kind == BodyKind::Form { "form" } else { "json" };
            match v.as_object().filter(|o| !o.is_empty()) {
                Some(o) => {
                    let _ = writeln!(y, "      {label}:");
                    for (k, val) in o {
                        let _ = writeln!(y, "        {}: {}", key(k), val);
                    }
                }
                None if label == "json" => {
                    let _ = writeln!(y, "      json: {{}}");
                }
                None => {}
            }
        }
        if !extract.is_empty() {
            let _ = writeln!(y, "    extract:");
            for (var, expr) in extract {
                let _ = writeln!(y, "      {var}: {}", q(expr));
            }
        }
        StepOut { yaml: y }
    }

    /// Replaces id-like fields with values extracted from earlier steps.
    fn link_refs(&mut self, body: &Schema, v: &mut Value) {
        let Some(obj) = v.as_object_mut() else { return };
        for f in &body.properties {
            if obj.contains_key(&f.name) && is_ref_field(&f.name) && mockdata::kind(&f.name, &f.schema, true) == Kind::Other {
                let var = self.ref_var(&f.name);
                obj.insert(f.name.clone(), Value::String(format!("{{{{{var}}}}}")));
            }
        }
    }

    fn ref_var(&mut self, field: &str) -> String {
        if let Some((v, _)) = self.refs.iter().find(|(_, f)| f == field) {
            return v.clone();
        }
        // Not extracted yet: the caller's starter step will extract it.
        let v = var_name(field);
        self.refs.push((v.clone(), field.to_string()));
        v
    }
}

/// The fields of later steps that need a value from the starter response.
fn needed_refs(eps: &[&Endpoint]) -> Vec<String> {
    let mut out = Vec::new();
    for ep in eps {
        for p in &ep.path_params {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        for f in ep.body_fields() {
            if (f.required || mockdata::worth_sending(f, true)) && is_ref_field(&f.name) && mockdata::kind(&f.name, &f.schema, true) == Kind::Other && !out.contains(&f.name) {
                out.push(f.name.clone());
            }
        }
    }
    out
}

pub fn generate(d: &Discovery, target: &str, source: &str, over: &Overrides) -> Result<Generated, String> {
    let verify = pick(d, Role::Verify, &over.verify, &[])?;
    // "Send OTP" first: an endpoint like POST /otp/request also looks a bit
    // like a signup, but should not be mistaken for one.
    let send = pick(d, Role::SendOtp, &over.send_otp, &verify.into_iter().collect::<Vec<_>>())?;
    let mut exclude: Vec<&Endpoint> = verify.into_iter().chain(send).collect();
    let signup = pick(d, Role::Signup, &over.signup, &exclude)?;
    exclude.extend(signup);
    let login = best(d, Role::Login, &exclude);
    let me = pick(d, Role::Me, &over.me, &[])?;

    let mut b = Builder { notes: Vec::new(), refs: Vec::new() };
    let mut flow = Vec::new();
    let mut steps = String::new();

    let token_expr = |ep: &Endpoint| -> String {
        if ep.token_paths.is_empty() {
            format!("{TOKEN_FALLBACK}?")
        } else {
            ep.token_paths.iter().map(|p| format!("json.{p}")).collect::<Vec<_>>().join("|")
        }
    };

    if let Some(verify) = verify {
        // Starter: what makes the app send the code.
        let starter = match (signup, send) {
            (_, Some(s)) if over.send_otp.is_some() => (Role::SendOtp, s),
            (Some(su), _) if over.signup.is_some() => (Role::Signup, su),
            (Some(su), Some(s)) if score(s, Role::SendOtp) > score(su, Role::Signup) => (Role::SendOtp, s),
            (Some(su), _) => (Role::Signup, su),
            (None, Some(s)) => (Role::SendOtp, s),
            (None, None) => {
                return Err(format!(
                    "found a verify endpoint ({}) but nothing that sends the code (a POST with a phone or email field). \
                     Name it with --signup or --send-otp",
                    verify.label()
                ));
            }
        };
        let later: Vec<&Endpoint> = [Some(verify), me].into_iter().flatten().collect();
        let refs = needed_refs(&later);
        let extract: Vec<(String, String)> = refs.iter().map(|f| (var_name(f), ref_extract(f))).collect();
        b.refs.extend(refs.iter().map(|f| (var_name(f), f.clone())));
        steps += &b.request(starter.0.label(), starter.1, false, &extract, false).yaml;
        flow.push((starter.0, starter.1.label()));

        if starter.0 == Role::Signup
            && let Some(s) = send.filter(|s| !std::ptr::eq(*s, starter.1))
        {
            let _ = writeln!(steps, "  # If signup does not send the code by itself, also call {} here:", s.label());
            for line in b.request("send OTP", s, false, &[], false).yaml.lines() {
                let _ = writeln!(steps, "  # {}", line.strip_prefix("  ").unwrap_or(line));
            }
        }

        let channel = if has_kind(starter.1, Kind::Phone, false) || has_kind(verify, Kind::Phone, true) {
            "sms"
        } else if has_kind(starter.1, Kind::Email, false) || has_kind(verify, Kind::Email, true) {
            "email"
        } else {
            "any"
        };
        let _ = writeln!(steps, "  - wait_otp: {channel}");
        flow.push((Role::Verify, format!("wait for {channel} code")));

        let tok = vec![("token".to_string(), token_expr(verify))];
        steps += &b.request("verify OTP", verify, true, if me.is_some() { &tok } else { &[] }, false).yaml;
        flow.push((Role::Verify, verify.label()));
        if verify.token_paths.is_empty() && me.is_some() {
            b.notes.push(format!(
                "the token field of {}'s response is unknown, so several common names are tried; if you use cookies only, this is fine",
                verify.label()
            ));
        }
    } else if let (Some(su), Some(lg)) = (signup, login) {
        b.notes.push("no OTP verify endpoint was found, so this scenario signs up and logs in with a password".into());
        steps += &b.request("signup", su, false, &[], false).yaml;
        flow.push((Role::Signup, su.label()));
        let tok = vec![("token".to_string(), token_expr(lg))];
        steps += &b.request("login", lg, false, if me.is_some() { &tok } else { &[] }, false).yaml;
        flow.push((Role::Login, lg.label()));
    } else {
        return Err("could not find an OTP flow (an endpoint that takes a phone/email, and one that takes a code). \
                    Point R-Guard at the right endpoints with --signup/--send-otp and --verify"
            .into());
    }

    if let Some(me) = me {
        steps += &b.request("authenticated check", me, false, &[], true).yaml;
        flow.push((Role::Me, me.label()));
    }

    let yaml = render(d, target, source, &flow, &b.notes, &steps);
    // The generated file must load and validate like a hand-written one.
    let sc = scenario::parse(&yaml).map_err(|e| format!("internal error: generated scenario does not parse: {e}\n{yaml}"))?;
    let host = reqwest::Url::parse(target).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    sc.validate(&[host]).map_err(|e| format!("internal error: generated scenario is invalid: {e:?}\n{yaml}"))?;
    Ok(Generated { yaml, flow, notes: b.notes })
}

fn render(d: &Discovery, target: &str, source: &str, flow: &[(Role, String)], notes: &[String], steps: &str) -> String {
    let mut y = String::new();
    let _ = writeln!(y, "# Generated by `rguard discover {source}` on {}.", chrono::Utc::now().format("%Y-%m-%d"));
    let _ = writeln!(y, "# Found: {} ({} endpoints). Review it, then:", d.sources.join(", "), d.endpoints.len());
    let _ = writeln!(y, "#   rguard run <this file> --dry-run");
    let _ = writeln!(y, "#   rguard run <this file> -n 1000 -c 100");
    let _ = writeln!(y, "#");
    let _ = writeln!(y, "# Flow: {}", flow.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("  ->  "));
    if !notes.is_empty() {
        let _ = writeln!(y, "#\n# Check:");
        for n in notes {
            let _ = writeln!(y, "#   - {n}");
        }
    }
    let _ = writeln!(y, "#\n# All endpoints found:");
    for e in &d.endpoints {
        let _ = writeln!(y, "#   {:<7}{:<45}{:<7}{}", e.method, e.path, if e.auth { "auth" } else { "" }, e.source);
    }
    let _ = writeln!(y);
    let _ = writeln!(y, "name: {}", q("OTP flow (discovered)"));
    let _ = writeln!(y, "target: {}", q(target));
    let _ = writeln!(y, "count: 10          # raise with -n when it passes");
    let _ = writeln!(y, "concurrency: 5     # raise with -c");
    let _ = writeln!(y, "steps:");
    y.push_str(steps);
    y
}

/// A YAML-safe scalar (JSON string syntax is valid YAML).
fn q(s: &str) -> String {
    Value::String(s.to_string()).to_string()
}

fn key(k: &str) -> String {
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.chars().next().unwrap().is_ascii_digit() {
        k.to_string()
    } else {
        q(k)
    }
}

/// For `--json`: the discovery plus the role scores, for tooling.
pub fn roles_json(d: &Discovery) -> Value {
    let mut out = Vec::new();
    for e in &d.endpoints {
        let mut roles = Map::new();
        for r in [Role::Signup, Role::SendOtp, Role::Verify, Role::Login, Role::Me] {
            let s = score(e, r);
            if s > 0 {
                roles.insert(r.label().into(), s.into());
            }
        }
        let mut v = serde_json::to_value(e).unwrap_or_default();
        v["role_scores"] = Value::Object(roles);
        out.push(v);
    }
    serde_json::json!({ "sources": d.sources, "target": d.target, "warnings": d.warnings, "endpoints": out })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::model::{Field, SType};

    fn ep(method: &str, path: &str, fields: &[(&str, bool)], auth: bool) -> Endpoint {
        let mut e = Endpoint::new(method, path, "test".into());
        if !fields.is_empty() {
            e.body = Some(Schema::object(fields.iter().map(|(n, r)| Field::new(*n, *r, Schema::of(SType::String))).collect()));
        }
        e.auth = auth;
        e
    }

    fn disc(eps: Vec<Endpoint>) -> Discovery {
        Discovery { sources: vec!["test".into()], endpoints: eps, target: None, warnings: vec![] }
    }

    #[test]
    fn picks_signup_verify_me() {
        let d = disc(vec![
            ep("POST", "/auth/login", &[("email", true), ("password", true)], false),
            ep("POST", "/auth/register", &[("phone", true), ("email", true), ("password", true)], false),
            ep("POST", "/auth/otp/resend", &[("phone", true)], false),
            ep("POST", "/auth/verify/{userId}", &[("code", true), ("deviceId", false)], false),
            ep("GET", "/users/{id}", &[], true),
            ep("GET", "/users/me", &[], true),
        ]);
        let g = generate(&d, "http://localhost:3000", "./app", &Overrides::default()).unwrap();
        let labels: Vec<_> = g.flow.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["POST /auth/register", "wait for sms code", "POST /auth/verify/{userId}", "GET /users/me"]);
        assert!(g.yaml.contains(r#"path: "/auth/verify/{{user_id}}""#), "{}", g.yaml);
        assert!(g.yaml.contains("user_id: \"json.userId|json.data.userId|json.id|json.data.id|json.user.id|json.data.user.id\""), "{}", g.yaml);
        assert!(g.yaml.contains(r#"code: "{{otp}}""#));
        assert!(g.yaml.contains(r#"Authorization: "Bearer {{token}}""#));
        assert!(g.yaml.contains("- wait_otp: sms"));
        // The resend endpoint is offered as a commented-out alternative.
        assert!(g.yaml.contains("  # - name: \"send OTP\""), "{}", g.yaml);
    }

    #[test]
    fn email_only_send_otp_flow_and_overrides() {
        let d = disc(vec![
            ep("POST", "/login/email", &[("email", true)], false),
            ep("POST", "/login/email/confirm", &[("email", true), ("otp", true)], false),
            ep("POST", "/weird", &[("email", true)], false),
        ]);
        let g = generate(&d, "http://localhost:8000", "spec.json", &Overrides::default()).unwrap();
        assert_eq!(g.flow[0].1, "POST /login/email");
        assert!(g.yaml.contains("- wait_otp: email"));
        let over = Overrides { send_otp: Some("POST /weird".into()), ..Default::default() };
        let g = generate(&d, "http://localhost:8000", "spec.json", &over).unwrap();
        assert_eq!(g.flow[0].1, "POST /weird");
        assert!(generate(&d, "http://localhost:8000", "x", &Overrides { verify: Some("/nope".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn nothing_found_is_an_error() {
        let d = disc(vec![ep("GET", "/health", &[], false)]);
        assert!(generate(&d, "http://localhost", "x", &Overrides::default()).unwrap_err().contains("--verify"));
    }
}
