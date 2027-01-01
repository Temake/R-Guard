//! Discovery on the fixture projects in tests/fixtures: what is found, which
//! flow is picked, and that the generated scenario is valid.

use std::path::Path;

use r_guard::{
    discover::{self, Overrides, generate},
    runner::scenario,
};

fn fixture(name: &str) -> discover::model::Discovery {
    discover::discover_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name))
}

fn labels(d: &discover::model::Discovery) -> Vec<String> {
    d.endpoints.iter().map(|e| format!("{}{}", e.label(), if e.auth { " [auth]" } else { "" })).collect()
}

fn scenario_for(d: &discover::model::Discovery) -> (generate::Generated, scenario::Scenario) {
    let target = d.target.clone().unwrap();
    let g = generate::generate(d, &target, "fixture", &Overrides::default()).unwrap();
    let sc = scenario::parse(&g.yaml).unwrap();
    sc.validate(&[]).unwrap();
    (g, sc)
}

fn flow(g: &generate::Generated) -> Vec<&str> {
    g.flow.iter().map(|(_, l)| l.as_str()).collect()
}

#[test]
fn nestjs_fixture() {
    let d = fixture("nest-app");
    assert_eq!(d.sources, ["nestjs"]);
    assert_eq!(d.target.as_deref(), Some("http://localhost:3100"));
    assert_eq!(
        labels(&d),
        [
            "POST /api/auth/register",
            "POST /api/auth/otp/resend",
            "POST /api/auth/otp/verify",
            "GET /api/users/me [auth]",
            "GET /api/users/{id} [auth]",
            "PATCH /api/users/me [auth]",
        ]
    );
    let reg = d.endpoints[0].body.as_ref().unwrap();
    assert_eq!(reg.properties.len(), 8);
    assert_eq!(reg.field("country").unwrap().schema.enum_values.len(), 3);
    assert!(reg.field("password").unwrap().schema.pattern.is_some(), "regex with parentheses survives");

    let (g, sc) = scenario_for(&d);
    assert_eq!(flow(&g), ["POST /api/auth/register", "wait for sms code", "POST /api/auth/otp/verify", "GET /api/users/me"]);
    assert_eq!(sc.steps.len(), 4);
    let y = &g.yaml;
    for expected in [
        r#"phoneNumber: "{{phone}}""#,
        r#"email: "{{email}}""#,
        r#"country: "NG""#,
        "acceptTerms: true",
        r#"otp: "{{otp}}""#,
        r#"token: "json.accessToken""#,
        r#"Authorization: "Bearer {{token}}""#,
    ] {
        assert!(y.contains(expected), "missing {expected} in\n{y}");
    }
    assert!(!y.contains("referralCode"), "optional non-identity fields are left out");
    assert!(y.contains("  # - name: \"send OTP\""), "resend offered as a commented alternative");
}

#[test]
fn fastapi_fixture() {
    let d = fixture("fastapi-app");
    assert_eq!(d.sources, ["fastapi"]);
    assert_eq!(d.target.as_deref(), Some("http://localhost:8765"));
    assert_eq!(
        labels(&d),
        [
            "GET /health",
            "POST /api/v1/auth/signup",
            "POST /api/v1/auth/verify/{user_id}",
            "GET /api/v1/users/me [auth]",
            "GET /api/v1/users/{user_id} [auth]",
        ],
        "{:?}",
        d.warnings
    );
    let (g, _) = scenario_for(&d);
    assert_eq!(flow(&g), ["POST /api/v1/auth/signup", "wait for sms code", "POST /api/v1/auth/verify/{user_id}", "GET /api/v1/users/me"]);
    let y = &g.yaml;
    for expected in [
        r#"path: "/api/v1/auth/verify/{{user_id}}""#,
        r#"user_id: "json.user_id|json.data.user_id|json.id|json.data.id|json.user.id|json.data.user.id""#,
        r#"code: "{{otp}}""#,
        r#"token: "json.access_token""#,
        "accept_terms: true",
        r#"full_name: "Test User""#,
    ] {
        assert!(y.contains(expected), "missing {expected} in\n{y}");
    }
}

#[test]
fn express_fixture() {
    let d = fixture("express-app");
    assert_eq!(d.sources, ["express"]);
    assert_eq!(d.target.as_deref(), Some("http://localhost:4765"));
    assert_eq!(
        labels(&d),
        ["GET /api/account/me [auth]", "PATCH /api/account/me [auth]", "POST /api/auth/otp/request", "POST /api/auth/otp/verify"],
        "{:?}",
        d.warnings
    );
    let verify_ep = d.endpoints.iter().find(|e| e.path == "/api/auth/otp/verify").unwrap();
    let verify = verify_ep.body.as_ref().unwrap();
    assert_eq!(verify.field("code").unwrap().schema.max_length, Some(6));
    assert_eq!(verify_ep.token_paths, ["data.token"]);

    let (g, _) = scenario_for(&d);
    assert_eq!(flow(&g), ["POST /api/auth/otp/request", "wait for email code", "POST /api/auth/otp/verify", "GET /api/account/me"]);
    assert!(g.yaml.contains(r#"token: "json.data.token""#), "{}", g.yaml);
    assert!(g.yaml.contains("name: \"send OTP\""), "{}", g.yaml);
}

#[test]
fn openapi_file() {
    let dir = std::env::temp_dir().join(format!("rguard-spec-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let spec = dir.join("openapi.yaml");
    std::fs::write(
        &spec,
        r#"
openapi: 3.0.3
servers: [{ url: "http://localhost:5050" }]
paths:
  /otp/send:
    post:
      requestBody:
        content:
          application/json:
            schema: { type: object, required: [phone], properties: { phone: { type: string } } }
  /otp/check:
    post:
      requestBody:
        content:
          application/json:
            schema: { type: object, required: [phone, pin], properties: { phone: { type: string }, pin: { type: string, pattern: "^[0-9]{4}$" } } }
      responses:
        "200": { content: { application/json: { schema: { type: object, properties: { jwt: { type: string } } } } } }
  /me:
    get:
      security: [{ bearer: [] }]
"#,
    )
    .unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let d = rt.block_on(discover::discover(spec.to_str().unwrap(), &[])).unwrap();
    assert_eq!(d.target.as_deref(), Some("http://localhost:5050"));
    let (g, _) = scenario_for(&d);
    assert_eq!(flow(&g), ["POST /otp/send", "wait for sms code", "POST /otp/check", "GET /me"]);
    assert!(g.yaml.contains(r#"pin: "{{otp}}""#));
    assert!(g.yaml.contains(r#"token: "json.jwt""#));
}
