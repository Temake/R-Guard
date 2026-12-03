//! What discovery produces: a framework-neutral description of the API.

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SType {
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
    #[default]
    Any,
}

/// A simplified JSON-Schema: just what is needed to generate valid test data.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Schema {
    #[serde(rename = "type")]
    pub ty: SType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<Schema>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<Field>,
}

impl Schema {
    pub fn of(ty: SType) -> Self {
        Schema { ty, ..Default::default() }
    }

    pub fn object(properties: Vec<Field>) -> Self {
        Schema { ty: SType::Object, properties, ..Default::default() }
    }

    pub fn field(&self, name: &str) -> Option<&Field> {
        self.properties.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Field {
    pub name: String,
    pub required: bool,
    pub schema: Schema,
}

impl Field {
    pub fn new(name: impl Into<String>, required: bool, schema: Schema) -> Self {
        Field { name: name.into(), required, schema }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    Json,
    Form,
}

#[derive(Debug, Clone, Serialize)]
pub struct Endpoint {
    /// Upper-case HTTP method.
    pub method: String,
    /// Normalised path with `{param}` placeholders.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Schema>,
    pub body_kind: BodyKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<Field>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path_params: Vec<String>,
    /// Requires a logged-in user (guard, dependency, middleware or security scheme).
    pub auth: bool,
    /// JSON paths in the success response that hold a token, when known.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub token_paths: Vec<String>,
    /// Where it was found: `src/auth/auth.controller.ts:42` or `openapi.json`.
    pub source: String,
}

impl Endpoint {
    pub fn new(method: &str, path: &str, source: String) -> Self {
        let path = normalize_path(path);
        Endpoint {
            method: method.to_ascii_uppercase(),
            path_params: path_params(&path),
            path,
            body: None,
            body_kind: BodyKind::Json,
            query: Vec::new(),
            auth: false,
            token_paths: Vec::new(),
            source,
        }
    }

    pub fn label(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    pub fn body_fields(&self) -> &[Field] {
        self.body.as_ref().map_or(&[], |b| &b.properties)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Discovery {
    /// "nestjs", "fastapi", "express", "openapi".
    pub sources: Vec<String>,
    pub endpoints: Vec<Endpoint>,
    /// Best guess at where the app listens, e.g. `http://localhost:3000`.
    pub target: Option<String>,
    pub warnings: Vec<String>,
}

/// Joins path pieces and converts `:id` / `<id>` to `{id}`.
pub fn normalize_path(p: &str) -> String {
    let mut out = String::new();
    for seg in p.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        if let Some(name) = seg.strip_prefix(':') {
            let name = name.trim_end_matches('?');
            out.push_str(&format!("{{{name}}}"));
        } else if seg.starts_with('<') && seg.ends_with('>') {
            let inner = &seg[1..seg.len() - 1];
            let name = inner.rsplit(':').next().unwrap_or(inner);
            out.push_str(&format!("{{{name}}}"));
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() { "/".into() } else { out }
}

pub fn join_paths(parts: &[&str]) -> String {
    normalize_path(&parts.join("/"))
}

pub fn path_params(path: &str) -> Vec<String> {
    path.split('/')
        .filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')))
        .map(|s| s.split(':').next().unwrap_or(s).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(normalize_path("users/:id/posts/:postId?"), "/users/{id}/posts/{postId}");
        assert_eq!(join_paths(&["/api/", "/auth", "", "verify-otp/"]), "/api/auth/verify-otp");
        assert_eq!(join_paths(&["", ""]), "/");
        assert_eq!(normalize_path("/items/<int:item_id>"), "/items/{item_id}");
        assert_eq!(path_params("/a/{id}/b/{slug}"), vec!["id", "slug"]);
    }
}
