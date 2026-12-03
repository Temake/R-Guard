//! OpenAPI 3.x and Swagger 2.0 documents → endpoints.

use serde_json::{Map, Value};

use super::model::{BodyKind, Endpoint, Field, SType, Schema, join_paths};

/// Paths that frameworks commonly serve their spec on.
pub const WELL_KNOWN: &[&str] = &[
    "/openapi.json",
    "/swagger.json",
    "/api-json",
    "/docs-json",
    "/api/docs-json",
    "/swagger-json",
    "/v3/api-docs",
    "/api/openapi.json",
    "/swagger/v1/swagger.json",
    "/api/swagger.json",
];

pub fn is_spec(doc: &Value) -> bool {
    (doc.get("openapi").is_some() || doc.get("swagger").is_some()) && doc.get("paths").is_some_and(Value::is_object)
}

pub fn parse(doc: &Value, source: &str) -> Vec<Endpoint> {
    let swagger2 = doc.get("swagger").is_some();
    let prefix = base_path(doc, swagger2);
    let global_security = doc.get("security").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let mut out = Vec::new();

    let Some(paths) = doc.get("paths").and_then(Value::as_object) else { return out };
    for (path, item) in paths {
        let item = resolve(doc, item);
        let shared_params = item.get("parameters").and_then(Value::as_array).cloned().unwrap_or_default();
        for method in ["get", "post", "put", "patch", "delete"] {
            let Some(op) = item.get(method) else { continue };
            let mut ep = Endpoint::new(method, &join_paths(&[&prefix, path]), source.to_string());

            let params: Vec<Value> = shared_params
                .iter()
                .chain(op.get("parameters").and_then(Value::as_array).into_iter().flatten())
                .map(|p| resolve(doc, p).clone())
                .collect();
            let mut form_fields = Vec::new();
            for p in &params {
                let name = p.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let required = p.get("required").and_then(Value::as_bool).unwrap_or(false);
                let schema = match p.get("schema") {
                    Some(s) => convert(doc, s, 0),
                    None => convert(doc, p, 0), // Swagger 2 keeps type/format on the parameter
                };
                match p.get("in").and_then(Value::as_str) {
                    Some("query") => ep.query.push(Field::new(name, required, schema)),
                    Some("body") => ep.body = Some(schema),
                    Some("formData") => form_fields.push(Field::new(name, required, schema)),
                    _ => {}
                }
            }
            if !form_fields.is_empty() {
                ep.body = Some(Schema::object(form_fields));
                ep.body_kind = BodyKind::Form;
            }

            if let Some(content) = op.get("requestBody").map(|b| resolve(doc, b)).and_then(|b| b.get("content")).and_then(Value::as_object) {
                let pick = content
                    .iter()
                    .find(|(ct, _)| ct.contains("json"))
                    .map(|(_, v)| (v, BodyKind::Json))
                    .or_else(|| content.iter().find(|(ct, _)| ct.contains("form")).map(|(_, v)| (v, BodyKind::Form)));
                if let Some((media, kind)) = pick
                    && let Some(s) = media.get("schema")
                {
                    ep.body = Some(convert(doc, s, 0));
                    ep.body_kind = kind;
                }
            }

            ep.auth = match op.get("security").and_then(Value::as_array) {
                Some(a) => !a.is_empty() && !a.iter().all(|s| s.as_object().is_some_and(Map::is_empty)),
                None => global_security,
            };

            for code in ["200", "201", "202"] {
                let Some(resp) = op.get("responses").and_then(|r| r.get(code)).map(|r| resolve(doc, r)) else { continue };
                let schema = resp
                    .get("content")
                    .and_then(Value::as_object)
                    .and_then(|c| c.iter().find(|(ct, _)| ct.contains("json")).map(|(_, v)| v))
                    .and_then(|m| m.get("schema"))
                    .or_else(|| resp.get("schema"));
                if let Some(s) = schema {
                    token_paths(&convert(doc, s, 0), "", &mut ep.token_paths);
                }
            }
            out.push(ep);
        }
    }
    out
}

/// `servers[0].url` (OpenAPI 3) or `basePath` (Swagger 2), as a path prefix.
fn base_path(doc: &Value, swagger2: bool) -> String {
    let raw = if swagger2 {
        doc.get("basePath").and_then(Value::as_str).unwrap_or("").to_string()
    } else {
        doc.get("servers")
            .and_then(Value::as_array)
            .and_then(|s| s.first())
            .and_then(|s| s.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match raw.find("://") {
        Some(i) => raw[i + 3..].find('/').map_or(String::new(), |j| raw[i + 3 + j..].to_string()),
        None => raw,
    }
}

/// Follows a local `$ref` (`#/components/schemas/X`, `#/definitions/X`).
fn resolve<'a>(doc: &'a Value, v: &'a Value) -> &'a Value {
    let mut cur = v;
    for _ in 0..10 {
        let Some(r) = cur.get("$ref").and_then(Value::as_str) else { return cur };
        let Some(ptr) = r.strip_prefix('#') else { return cur };
        match doc.pointer(ptr) {
            Some(t) => cur = t,
            None => return cur,
        }
    }
    cur
}

fn convert(doc: &Value, v: &Value, depth: usize) -> Schema {
    if depth > 8 {
        return Schema::default();
    }
    let v = resolve(doc, v);

    if let Some(all) = v.get("allOf").and_then(Value::as_array) {
        let mut merged = Schema::of(SType::Object);
        for part in all {
            let s = convert(doc, part, depth + 1);
            for f in s.properties {
                if merged.field(&f.name).is_none() {
                    merged.properties.push(f);
                }
            }
            if s.ty != SType::Object && s.ty != SType::Any {
                merged.ty = s.ty;
            }
        }
        return merged;
    }
    if let Some(first) = ["oneOf", "anyOf"].iter().find_map(|k| v.get(*k).and_then(Value::as_array)).and_then(|a| {
        a.iter().find(|x| resolve(doc, x).get("type").and_then(Value::as_str) != Some("null"))
    }) {
        let mut s = convert(doc, first, depth + 1);
        if s.example.is_none() {
            s.example = v.get("example").cloned();
        }
        return s;
    }

    let ty_name = match v.get("type") {
        Some(Value::String(t)) => t.as_str(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).find(|t| *t != "null").unwrap_or(""),
        _ if v.get("properties").is_some() => "object",
        _ => "",
    };
    let ty = match ty_name {
        "string" => SType::String,
        "integer" => SType::Integer,
        "number" => SType::Number,
        "boolean" => SType::Boolean,
        "array" => SType::Array,
        "object" => SType::Object,
        _ => SType::Any,
    };
    let num = |k: &str| v.get(k).and_then(Value::as_f64);
    let mut s = Schema {
        ty,
        format: v.get("format").and_then(Value::as_str).map(str::to_string),
        enum_values: v.get("enum").and_then(Value::as_array).cloned().unwrap_or_default(),
        min_length: v.get("minLength").and_then(Value::as_u64),
        max_length: v.get("maxLength").and_then(Value::as_u64),
        minimum: num("minimum").or_else(|| num("exclusiveMinimum").map(|m| m + 1.0)),
        maximum: num("maximum").or_else(|| num("exclusiveMaximum").map(|m| m - 1.0)),
        pattern: v.get("pattern").and_then(Value::as_str).map(str::to_string),
        example: v
            .get("example")
            .cloned()
            .or_else(|| v.get("examples").and_then(Value::as_array).and_then(|a| a.first().cloned()))
            .or_else(|| v.get("default").cloned()),
        items: None,
        properties: Vec::new(),
    };
    if let Some(items) = v.get("items") {
        s.items = Some(Box::new(convert(doc, items, depth + 1)));
    }
    if let Some(props) = v.get("properties").and_then(Value::as_object) {
        let required: Vec<&str> = v.get("required").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        for (name, p) in props {
            s.properties.push(Field::new(name.clone(), required.contains(&name.as_str()), convert(doc, p, depth + 1)));
        }
    }
    s
}

pub const TOKEN_NAMES: &[&str] = &["access_token", "accessToken", "token", "jwt", "id_token", "idToken", "authToken", "auth_token", "sessionToken"];

/// Collects JSON paths (`data.access_token`) of token-looking fields.
pub fn token_paths(s: &Schema, prefix: &str, out: &mut Vec<String>) {
    if prefix.matches('.').count() > 3 {
        return;
    }
    for f in &s.properties {
        let path = if prefix.is_empty() { f.name.clone() } else { format!("{prefix}.{}", f.name) };
        if TOKEN_NAMES.contains(&f.name.as_str()) && matches!(f.schema.ty, SType::String | SType::Any) {
            out.push(path.clone());
        }
        if f.schema.ty == SType::Object {
            token_paths(&f.schema, &path, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({
            "openapi": "3.0.3",
            "servers": [{ "url": "http://localhost:8080/api/v1" }],
            "security": [{ "bearer": [] }],
            "paths": {
                "/auth/register": { "post": {
                    "security": [],
                    "requestBody": { "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Register" } } } },
                    "responses": { "201": { "description": "ok" } }
                }},
                "/auth/verify": { "post": {
                    "security": [],
                    "requestBody": { "content": { "application/json": { "schema": {
                        "type": "object", "required": ["phone", "code"],
                        "properties": { "phone": { "type": "string" }, "code": { "type": "string", "pattern": "^\\d{6}$" } }
                    }}}},
                    "responses": { "200": { "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Tokens" } } } } }
                }},
                "/users/{id}": {
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "get": { "parameters": [{ "name": "expand", "in": "query", "schema": { "type": "boolean" } }] }
                }
            },
            "components": { "schemas": {
                "Register": { "allOf": [
                    { "$ref": "#/components/schemas/Base" },
                    { "type": "object", "required": ["password"], "properties": { "password": { "type": "string", "minLength": 8 } } }
                ]},
                "Base": { "type": "object", "required": ["phone"], "properties": {
                    "phone": { "type": "string", "example": "+2348000000000" },
                    "role": { "type": "string", "enum": ["user", "admin"] },
                    "email": { "type": ["string", "null"], "format": "email" }
                }},
                "Tokens": { "type": "object", "properties": { "data": { "type": "object", "properties": { "accessToken": { "type": "string" } } } } }
            }}
        })
    }

    #[test]
    fn parses_openapi3() {
        let eps = parse(&spec(), "spec.json");
        assert_eq!(eps.len(), 3);
        let reg = eps.iter().find(|e| e.path == "/api/v1/auth/register").unwrap();
        assert!(!reg.auth);
        let body = reg.body.as_ref().unwrap();
        let names: Vec<_> = body.properties.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["phone", "role", "email", "password"]);
        assert_eq!(body.field("password").unwrap().schema.min_length, Some(8));
        assert_eq!(body.field("email").unwrap().schema.format.as_deref(), Some("email"));
        assert_eq!(body.field("role").unwrap().schema.enum_values, vec![json!("user"), json!("admin")]);

        let verify = eps.iter().find(|e| e.path.ends_with("/verify")).unwrap();
        assert_eq!(verify.token_paths, vec!["data.accessToken"]);

        let user = eps.iter().find(|e| e.method == "GET").unwrap();
        assert!(user.auth, "global security applies");
        assert_eq!(user.path_params, vec!["id"]);
        assert_eq!(user.query[0].name, "expand");
    }

    #[test]
    fn parses_swagger2_form() {
        let doc = json!({
            "swagger": "2.0", "basePath": "/v2",
            "paths": { "/login": { "post": { "parameters": [
                { "name": "email", "in": "formData", "type": "string", "format": "email", "required": true },
                { "name": "password", "in": "formData", "type": "string", "required": true }
            ]}}}
        });
        let eps = parse(&doc, "swagger.json");
        assert_eq!(eps[0].path, "/v2/login");
        assert_eq!(eps[0].body_kind, BodyKind::Form);
        assert_eq!(eps[0].body_fields().len(), 2);
    }
}
