//! `{{variable}}` templates used in scenario files.
//!
//! * A string that is exactly one placeholder (`"{{user_id}}"`) keeps the
//!   variable's JSON type, so numbers and objects stay numbers and objects.
//! * Placeholders inside longer strings are replaced by their text form.
//! * `{{a.b.0}}` reads a field of a variable that holds JSON.
//! * Built-ins computed on every use: `uuid`, `timestamp`, `timestamp_ms`,
//!   `random_digits` (6 digits), and `env.NAME` (environment variable).

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

static VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z0-9_\-]+)*)\s*\}\}").unwrap());

/// Names that are always available without being defined.
pub const DYNAMIC: &[&str] = &["uuid", "timestamp", "timestamp_ms", "random_digits"];

/// Every placeholder name used in `s`.
pub fn refs(s: &str) -> Vec<String> {
    VAR.captures_iter(s).map(|c| c[1].to_string()).collect()
}

/// Every placeholder name used anywhere inside a JSON value (keys included).
pub fn refs_in_value(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.extend(refs(s)),
        Value::Array(a) => a.iter().for_each(|x| refs_in_value(x, out)),
        Value::Object(o) => {
            for (k, x) in o {
                out.extend(refs(k));
                refs_in_value(x, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Default)]
pub struct Vars(HashMap<String, Value>);

impl Vars {
    pub fn set(&mut self, name: impl Into<String>, value: Value) {
        self.0.insert(name.into(), value);
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        let mut parts = name.split('.');
        let root = parts.next()?;
        match root {
            "uuid" => return Some(Value::String(uuid::Uuid::new_v4().to_string())),
            "timestamp" => return Some(Value::from(chrono::Utc::now().timestamp())),
            "timestamp_ms" => return Some(Value::from(chrono::Utc::now().timestamp_millis())),
            "random_digits" => return Some(Value::String(crate::store::random_digits(6))),
            "env" => {
                let key = name.strip_prefix("env.")?;
                return std::env::var(key).ok().map(Value::String);
            }
            _ => {}
        }
        let mut cur = self.0.get(root)?.clone();
        for p in parts {
            cur = json_child(&cur, p)?.clone();
        }
        Some(cur)
    }

    pub fn is_defined(&self, name: &str) -> bool {
        self.0.contains_key(name.split('.').next().unwrap_or(name))
    }
}

/// `obj.key` or `array.3`.
pub fn json_child<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    }
}

/// Walks a dotted path (`data.items.0.id`); an empty path returns `v`.
pub fn json_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').filter(|p| !p.is_empty()).try_fold(v, json_child)
}

pub fn to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Renders a string. Fails on the first undefined variable.
pub fn render_str(s: &str, vars: &Vars) -> Result<Value, String> {
    if let Some(c) = VAR.captures(s)
        && c.get(0).is_some_and(|m| m.start() == 0 && m.end() == s.len())
    {
        return vars.get(&c[1]).ok_or_else(|| format!("variable `{}` is not set", &c[1]));
    }
    let mut err = None;
    let out = VAR.replace_all(s, |c: &regex::Captures| match vars.get(&c[1]) {
        Some(v) => to_text(&v),
        None => {
            err.get_or_insert_with(|| format!("variable `{}` is not set", &c[1]));
            String::new()
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok(Value::String(out.into_owned())),
    }
}

pub fn render_text(s: &str, vars: &Vars) -> Result<String, String> {
    render_str(s, vars).map(|v| to_text(&v))
}

/// Renders every string (and object key) inside a JSON value.
pub fn render_value(v: &Value, vars: &Vars) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => render_str(s, vars)?,
        Value::Array(a) => Value::Array(a.iter().map(|x| render_value(x, vars)).collect::<Result<_, _>>()?),
        Value::Object(o) => {
            let mut out = serde_json::Map::new();
            for (k, x) in o {
                out.insert(render_text(k, vars)?, render_value(x, vars)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vars() -> Vars {
        let mut v = Vars::default();
        v.set("phone", json!("+12015550100"));
        v.set("index", json!(7));
        v.set("user", json!({ "id": 42, "tags": ["a", "b"] }));
        v
    }

    #[test]
    fn whole_placeholder_keeps_type() {
        assert_eq!(render_str("{{index}}", &vars()).unwrap(), json!(7));
        assert_eq!(render_str("{{ user.id }}", &vars()).unwrap(), json!(42));
        assert_eq!(render_str("{{user}}", &vars()).unwrap(), json!({ "id": 42, "tags": ["a", "b"] }));
    }

    #[test]
    fn inline_placeholders() {
        assert_eq!(render_text("user {{index}} at {{phone}} tag {{user.tags.1}}", &vars()).unwrap(), "user 7 at +12015550100 tag b");
    }

    #[test]
    fn nested_values() {
        let v = json!({ "phone": "{{phone}}", "meta": [{ "n": "{{index}}" }], "{{phone}}": 1 });
        assert_eq!(
            render_value(&v, &vars()).unwrap(),
            json!({ "phone": "+12015550100", "meta": [{ "n": 7 }], "+12015550100": 1 })
        );
    }

    #[test]
    fn missing_variable_is_an_error() {
        assert!(render_text("hi {{nope}}", &vars()).unwrap_err().contains("nope"));
        assert!(render_str("{{user.missing}}", &vars()).is_err());
    }

    #[test]
    fn dynamic_builtins() {
        let a = render_text("{{uuid}}", &vars()).unwrap();
        let b = render_text("{{uuid}}", &vars()).unwrap();
        assert_ne!(a, b);
        assert_eq!(render_text("{{random_digits}}", &vars()).unwrap().len(), 6);
    }

    #[test]
    fn refs_found() {
        assert_eq!(refs("a {{x}} b {{ y.z }}"), vec!["x", "y.z"]);
    }
}
