//! Test values for request fields: identity fields use R-Guard's per-user
//! variables; everything else gets a value that satisfies the field's
//! validation rules (type, format, enum, length, range, simple patterns).

use serde_json::{Map, Value, json};

use super::model::{Field, SType, Schema};

/// A strong password that passes common policies (upper, lower, digit, symbol, 12+).
pub const PASSWORD: &str = "Rg-Test-Passw0rd!";

/// How a field relates to the test identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Phone,
    Email,
    Otp,
    Password,
    Username,
    Other,
}

fn norm(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '-'], "")
}

pub fn kind(name: &str, s: &Schema, verify_context: bool) -> Kind {
    let n = norm(name);
    let fmt = s.format.as_deref().unwrap_or("");
    if fmt == "email" || matches!(n.as_str(), "email" | "emailaddress" | "mail" | "useremail") {
        return Kind::Email;
    }
    if fmt == "phone" || fmt == "tel" || matches!(n.as_str(), "phone" | "phonenumber" | "mobile" | "mobilenumber" | "msisdn" | "tel" | "telephone" | "cell" | "cellphone" | "userphone" | "whatsapp") {
        return Kind::Phone;
    }
    if matches!(n.as_str(), "otp" | "code" | "otpcode" | "verificationcode" | "verifycode" | "smscode" | "emailcode" | "pin" | "pincode" | "passcode" | "onetimepassword" | "onetimecode" | "authcode" | "confirmationcode" | "securitycode" | "mfacode" | "totp")
        || (verify_context && matches!(n.as_str(), "token" | "verificationtoken"))
    {
        return Kind::Otp;
    }
    if fmt == "password" || matches!(n.as_str(), "password" | "passwd" | "pass" | "newpassword" | "confirmpassword" | "passwordconfirmation" | "passwordconfirm" | "repeatpassword") {
        return Kind::Password;
    }
    if matches!(n.as_str(), "username" | "login" | "handle" | "nickname" | "screenname") {
        return Kind::Username;
    }
    Kind::Other
}

/// Whether an optional field is still worth sending (identity-related).
pub fn worth_sending(f: &Field, verify_context: bool) -> bool {
    f.required || kind(&f.name, &f.schema, verify_context) != Kind::Other || matches!(norm(&f.name).as_str(), "name" | "fullname" | "firstname" | "lastname")
}

/// A value for one field. `notes` collects anything the user should check.
pub fn value(name: &str, s: &Schema, verify_context: bool, notes: &mut Vec<String>) -> Value {
    match kind(name, s, verify_context) {
        Kind::Phone => return json!("{{phone}}"),
        Kind::Email => return json!("{{email}}"),
        Kind::Otp => return json!("{{otp}}"),
        Kind::Password => return json!(fit(PASSWORD, s)),
        Kind::Username => return json!(fit("u{{index}}{{run_id}}", s)),
        Kind::Other => {}
    }
    if let Some(ex) = &s.example {
        return ex.clone();
    }
    if let Some(first) = s.enum_values.first() {
        return first.clone();
    }
    let n = norm(name);
    match s.ty {
        SType::Boolean => {
            return json!(!(n.contains("marketing") || n.contains("newsletter")));
        }
        SType::Integer | SType::Number => return number(&n, s),
        SType::Array => {
            let item = s.items.as_deref().cloned().unwrap_or_default();
            return json!([value(&format!("{name}_item"), &item, verify_context, notes)]);
        }
        SType::Object if !s.properties.is_empty() => return object(s, verify_context, notes),
        SType::Object => return json!({}),
        _ => {}
    }

    // Strings (and untyped fields): format, then name, then constraints.
    let by_format = match s.format.as_deref() {
        Some("uuid") => Some("{{uuid}}".to_string()),
        Some("date") => Some("1990-01-15".into()),
        Some("date-time") => Some("2030-01-01T00:00:00Z".into()),
        Some("uri") | Some("url") => Some("https://example.test/rguard".into()),
        Some("ipv4") => Some("192.0.2.10".into()),
        _ => None,
    };
    let by_name = || -> Option<String> {
        Some(match n.as_str() {
            "firstname" | "givenname" | "fname" => "Test".into(),
            "lastname" | "surname" | "familyname" | "lname" => "User".into(),
            "name" | "fullname" | "displayname" => "Test User".into(),
            "dob" | "dateofbirth" | "birthdate" | "birthday" => "1990-01-15".into(),
            "country" | "countrycode" if s.max_length.is_some_and(|m| m <= 3) => "US".into(),
            "countrycode" | "dialcode" | "callingcode" => "+1".into(),
            "country" => "United States".into(),
            "city" => "Testville".into(),
            "state" | "region" => "NY".into(),
            "address" | "street" | "address1" | "addressline1" => "1 Test Street".into(),
            "zip" | "zipcode" | "postalcode" | "postcode" => "10001".into(),
            "gender" | "sex" => "other".into(),
            "deviceid" | "device" | "requestid" | "idempotencykey" => "{{uuid}}".into(),
            "devicename" => "rguard-test".into(),
            "timezone" | "tz" => "UTC".into(),
            "language" | "lang" | "locale" => "en".into(),
            "currency" => "USD".into(),
            "url" | "website" | "avatar" | "avatarurl" | "photo" | "image" | "imageurl" | "callbackurl" | "redirecturl" => "https://example.test/rguard".into(),
            _ if n.ends_with("id") && n.len() > 2 => "{{uuid}}".into(),
            _ => return None,
        })
    };
    if let Some(v) = by_format.or_else(by_name) {
        return json!(fit(&v, s));
    }
    if let Some(p) = &s.pattern {
        match from_pattern(p) {
            Some(v) => return json!(v),
            None => notes.push(format!("`{name}` must match /{p}/; check the generated value")),
        }
    }
    json!(fit("test", s))
}

/// The JSON body for a schema: required fields plus identity-related optional ones.
pub fn object(s: &Schema, verify_context: bool, notes: &mut Vec<String>) -> Value {
    let mut m = Map::new();
    for f in &s.properties {
        if worth_sending(f, verify_context) {
            m.insert(f.name.clone(), value(&f.name, &f.schema, verify_context, notes));
        }
    }
    Value::Object(m)
}

fn number(n: &str, s: &Schema) -> Value {
    let lo = s.minimum.unwrap_or(f64::MIN);
    let hi = s.maximum.unwrap_or(f64::MAX);
    let mut v: f64 = match n {
        "age" => 30.0,
        "page" => 1.0,
        "limit" | "pagesize" | "perpage" | "size" => 10.0,
        "year" => 1990.0,
        "amount" | "price" | "quantity" | "qty" | "count" => 1.0,
        _ => 1.0,
    };
    if v < lo {
        v = lo;
    }
    if v > hi {
        v = hi;
    }
    if s.ty == SType::Integer || v.fract() == 0.0 { json!(v.ceil() as i64) } else { json!(v) }
}

/// Pads or trims a value to the schema's length limits. Template
/// placeholders count as their typical rendered length.
fn fit(v: &str, s: &Schema) -> String {
    let rendered_len = |x: &str| x.replace("{{index}}", "1").replace("{{run_id}}", "r0123456789").replace("{{uuid}}", &"x".repeat(36)).chars().count() as u64;
    let mut out = v.to_string();
    if let Some(min) = s.min_length {
        while rendered_len(&out) < min {
            out.push('x');
        }
    }
    if let Some(max) = s.max_length
        && rendered_len(&out) > max
        && !out.contains("{{")
    {
        out = out.chars().take(max as usize).collect();
    }
    out
}

/// Values for a few very common pattern shapes: `^\d{6}$`, `^[0-9]{4,8}$`,
/// `^[A-Z]{3}$`, `^\+\d{10,15}$`. Anything else returns `None`.
pub fn from_pattern(p: &str) -> Option<String> {
    let core = p.trim_start_matches('^').trim_end_matches('$');
    let mut out = String::new();
    let mut rest = core;
    while !rest.is_empty() {
        let (class_char, len) = if let Some(r) = rest.strip_prefix(r"\d") {
            rest = r;
            ('1', 1)
        } else if let Some(r) = rest.strip_prefix("[0-9]") {
            rest = r;
            ('1', 1)
        } else if let Some(r) = rest.strip_prefix("[A-Z]") {
            rest = r;
            ('A', 1)
        } else if let Some(r) = rest.strip_prefix("[a-z]") {
            rest = r;
            ('a', 1)
        } else if let Some(r) = rest.strip_prefix("[A-Za-z0-9]").or_else(|| rest.strip_prefix("[a-zA-Z0-9]")).or_else(|| rest.strip_prefix(r"\w")) {
            rest = r;
            ('a', 1)
        } else if let Some(r) = rest.strip_prefix(r"\+").or_else(|| rest.strip_prefix(r"\+?")) {
            rest = r;
            ('+', 1)
        } else {
            return None;
        };
        let mut count = len;
        if let Some(r) = rest.strip_prefix('{') {
            let end = r.find('}')?;
            let spec = &r[..end];
            let min = spec.split(',').next()?.trim().parse::<usize>().ok()?;
            count = min.max(1);
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix('+') {
            rest = r;
        } else if let Some(r) = rest.strip_prefix('?') {
            rest = r;
        }
        for i in 0..count {
            out.push(match class_char {
                '1' => char::from(b'1' + (i % 9) as u8),
                c => c,
            });
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ty: SType) -> Schema {
        Schema::of(ty)
    }

    #[test]
    fn identity_fields() {
        let mut n = Vec::new();
        assert_eq!(value("phoneNumber", &s(SType::String), false, &mut n), json!("{{phone}}"));
        assert_eq!(value("contact", &Schema { format: Some("email".into()), ..s(SType::String) }, false, &mut n), json!("{{email}}"));
        assert_eq!(value("otp_code", &s(SType::String), true, &mut n), json!("{{otp}}"));
        assert_eq!(value("token", &s(SType::String), true, &mut n), json!("{{otp}}"));
        assert_eq!(value("token", &s(SType::String), false, &mut n), json!("test"));
        assert_eq!(value("password", &s(SType::String), false, &mut n), json!(PASSWORD));
        assert_eq!(value("user_name", &s(SType::String), false, &mut n), json!("u{{index}}{{run_id}}"));
    }

    #[test]
    fn constraints() {
        let mut n = Vec::new();
        let short = Schema { max_length: Some(10), ..s(SType::String) };
        assert_eq!(value("password", &short, false, &mut n), json!("Rg-Test-Pa"));
        let long = Schema { min_length: Some(20), ..s(SType::String) };
        assert_eq!(value("bio", &long, false, &mut n).as_str().unwrap().len(), 20);
        let age = Schema { minimum: Some(18.0), maximum: Some(25.0), ..s(SType::Integer) };
        assert_eq!(value("age", &age, false, &mut n), json!(25));
        let e = Schema { enum_values: vec![json!("free"), json!("pro")], ..s(SType::String) };
        assert_eq!(value("plan", &e, false, &mut n), json!("free"));
        let ex = Schema { example: Some(json!("NG")), ..s(SType::String) };
        assert_eq!(value("country", &ex, false, &mut n), json!("NG"));
        assert_eq!(value("terms", &s(SType::Boolean), false, &mut n), json!(true));
        assert_eq!(value("userId", &s(SType::String), false, &mut n), json!("{{uuid}}"));
        assert!(n.is_empty());
    }

    #[test]
    fn patterns() {
        assert_eq!(from_pattern(r"^\d{6}$").as_deref(), Some("123456"));
        assert_eq!(from_pattern(r"^[A-Z]{3}[0-9]{2}$").as_deref(), Some("AAA12"));
        assert_eq!(from_pattern(r"^\+\d{10,15}$").as_deref(), Some("+1234567891"));
        assert_eq!(from_pattern(r"^(foo|bar)$"), None);
        let mut n = Vec::new();
        let p = Schema { pattern: Some("^(a|b)+$".into()), ..s(SType::String) };
        value("weird", &p, false, &mut n);
        assert_eq!(n.len(), 1);
    }

    #[test]
    fn objects_skip_unimportant_optional_fields() {
        let body = Schema::object(vec![
            Field::new("phone", true, s(SType::String)),
            Field::new("nickname_color", false, s(SType::String)),
            Field::new("email", false, s(SType::String)),
            Field::new("terms", true, s(SType::Boolean)),
        ]);
        let v = object(&body, false, &mut Vec::new());
        assert_eq!(v, json!({ "phone": "{{phone}}", "email": "{{email}}", "terms": true }));
    }
}
