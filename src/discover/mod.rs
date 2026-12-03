//! Phase C: understand the app under test without running it, and write a
//! scenario for it.
//!
//! Sources: a project folder (NestJS, FastAPI and Express code, plus any
//! OpenAPI/Swagger files in it), a spec file, or a running app's URL (its
//! OpenAPI document). Everything is read locally; nothing is uploaded.

pub mod express;
pub mod fastapi;
pub mod generate;
pub mod mockdata;
pub mod model;
pub mod nest;
pub mod openapi;
pub mod text;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::Value;

pub use generate::Overrides;
use model::Discovery;

/// A source file with comments blanked out (offsets and lines preserved).
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Path relative to the project root, with `/` separators.
    pub rel: String,
    pub text: String,
}

impl SourceFile {
    pub fn new(rel: &str, raw: &str) -> Self {
        let text = if rel.ends_with(".py") { text::strip_py_comments(raw) } else { text::strip_c_comments(raw) };
        SourceFile { rel: rel.replace('\\', "/"), text }
    }

    pub fn is_ts_js(&self) -> bool {
        [".ts", ".js", ".mjs", ".cjs", ".mts", ".cts"].iter().any(|e| self.rel.ends_with(e))
    }

    /// Python module name: `app/routers/auth.py` → `app.routers.auth`.
    pub fn module(&self) -> String {
        let m = self.rel.trim_end_matches(".py").replace('/', ".");
        m.strip_suffix(".__init__").map(str::to_string).unwrap_or(m)
    }
}

const SKIP_DIRS: &[&str] = &[
    "node_modules", ".git", "dist", "build", "out", "coverage", ".next", ".nuxt", ".svelte-kit", "venv", ".venv", "env",
    ".env", "__pycache__", ".pytest_cache", ".mypy_cache", "site-packages", "target", ".idea", ".vscode", "vendor", ".turbo",
];
const MAX_FILES: usize = 20_000;
const MAX_SIZE: u64 = 1_000_000;

/// Source files under `root` (skipping dependencies and build output) and
/// any OpenAPI/Swagger documents found among them.
pub fn walk(root: &Path) -> (Vec<SourceFile>, Vec<(String, Value)>) {
    let mut files = Vec::new();
    let mut specs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
                continue;
            }
            if files.len() >= MAX_FILES || e.metadata().map_or(true, |m| m.len() > MAX_SIZE) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            let lower = name.to_ascii_lowercase();
            let code = [".ts", ".js", ".mjs", ".cjs", ".mts", ".cts", ".py"].iter().any(|x| lower.ends_with(x)) && !lower.ends_with(".d.ts") && !lower.ends_with(".min.js");
            let spec_like = (lower.contains("openapi") || lower.contains("swagger")) && [".json", ".yaml", ".yml"].iter().any(|x| lower.ends_with(x));
            if !(code || spec_like) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else { continue };
            if spec_like {
                if let Some(doc) = parse_doc(&raw).filter(openapi::is_spec) {
                    specs.push((rel, doc));
                }
            } else {
                files.push(SourceFile::new(&rel, &raw));
            }
        }
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    (files, specs)
}

fn parse_doc(raw: &str) -> Option<Value> {
    serde_json::from_str(raw).ok().or_else(|| yaml_serde::from_str(raw).ok())
}

/// Discovers endpoints from a folder, a spec file, or a URL.
pub async fn discover(source: &str, allow_hosts: &[String]) -> Result<Discovery, String> {
    if source.starts_with("http://") || source.starts_with("https://") {
        return discover_url(source, allow_hosts).await;
    }
    let path = PathBuf::from(source);
    if path.is_file() {
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {source}: {e}"))?;
        let doc = parse_doc(&raw).filter(openapi::is_spec).ok_or_else(|| format!("{source} is not an OpenAPI/Swagger document"))?;
        return Ok(Discovery { sources: vec!["openapi".into()], endpoints: openapi::parse(&doc, source), target: spec_target(&doc), warnings: Vec::new() });
    }
    if !path.is_dir() {
        return Err(format!("{source} is not a folder, file or URL"));
    }
    Ok(discover_dir(&path))
}

pub fn discover_dir(root: &Path) -> Discovery {
    let (files, specs) = walk(root);
    let mut d = Discovery { sources: Vec::new(), endpoints: Vec::new(), target: None, warnings: Vec::new() };
    let mut port = None;

    if nest::is_nest(&files) {
        let (eps, w) = nest::scan(&files);
        d.sources.push("nestjs".into());
        d.endpoints.extend(eps);
        d.warnings.extend(w);
        port = port.or_else(|| express::port(&files)).or(Some(3000));
    } else if express::is_express(&files) {
        let (eps, w) = express::scan(&files);
        d.sources.push("express".into());
        d.endpoints.extend(eps);
        d.warnings.extend(w);
        port = port.or_else(|| express::port(&files)).or(Some(3000));
    }
    if fastapi::is_fastapi(&files) {
        let (eps, w) = fastapi::scan(&files);
        d.sources.push("fastapi".into());
        d.endpoints.extend(eps);
        d.warnings.extend(w);
        port = port.or_else(|| fastapi::port(&files)).or(Some(8000));
    }
    for (rel, doc) in &specs {
        let eps = openapi::parse(doc, rel);
        if !eps.is_empty() {
            d.sources.push(format!("openapi ({rel})"));
        }
        for e in eps {
            // Code tells us where a route lives; the spec often has better types.
            match d.endpoints.iter_mut().find(|x| x.method == e.method && x.path == e.path) {
                Some(x) => {
                    if x.body.as_ref().is_none_or(|b| b.properties.iter().all(|f| f.schema.ty == model::SType::Any)) && e.body.is_some() {
                        x.body = e.body;
                        x.body_kind = e.body_kind;
                    }
                    if x.token_paths.is_empty() {
                        x.token_paths = e.token_paths;
                    }
                }
                None => d.endpoints.push(e),
            }
        }
        if d.target.is_none() {
            d.target = spec_target(doc);
        }
    }
    if d.target.is_none() {
        d.target = port.map(|p| format!("http://localhost:{p}"));
    }
    if d.sources.is_empty() {
        d.warnings.push("no NestJS, FastAPI or Express code and no OpenAPI/Swagger file was found".into());
    }
    d
}

/// `servers[0].url` origin (OpenAPI 3) or `host` (Swagger 2).
fn spec_target(doc: &Value) -> Option<String> {
    if let Some(host) = doc.get("host").and_then(Value::as_str) {
        let scheme = doc.get("schemes").and_then(|s| s.get(0)).and_then(Value::as_str).unwrap_or("http");
        return Some(format!("{scheme}://{host}"));
    }
    let url = doc.get("servers")?.get(0)?.get("url")?.as_str()?;
    let u = reqwest::Url::parse(url).ok()?;
    Some(u.origin().ascii_serialization())
}

async fn discover_url(source: &str, allow_hosts: &[String]) -> Result<Discovery, String> {
    let url = reqwest::Url::parse(source).map_err(|e| format!("{source}: {e}"))?;
    let host = url.host_str().unwrap_or_default();
    if !crate::runner::scenario::host_allowed(host, allow_hosts) {
        return Err(format!("host `{host}` is not local or private; if this is your own server, pass --allow-host {host}"));
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
    let origin = url.origin().ascii_serialization();
    let mut tried = Vec::new();
    let candidates: Vec<String> = if url.path() == "/" || url.path().is_empty() {
        openapi::WELL_KNOWN.iter().map(|p| format!("{origin}{p}")).collect()
    } else {
        vec![source.to_string()]
    };
    for c in candidates {
        tried.push(c.clone());
        let Ok(resp) = client.get(&c).send().await else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(body) = resp.text().await else { continue };
        if let Some(doc) = parse_doc(&body).filter(openapi::is_spec) {
            let mut eps = openapi::parse(&doc, &c);
            // Relative server URLs are relative to where the spec was served.
            if spec_target(&doc).is_none() {
                for e in &mut eps {
                    e.source = c.clone();
                }
            }
            return Ok(Discovery { sources: vec![format!("openapi ({c})")], endpoints: eps, target: Some(origin), warnings: Vec::new() });
        }
    }
    Err(format!("no OpenAPI/Swagger document found; tried:\n  {}", tried.join("\n  ")))
}

/// Prints a table of what was found.
pub fn print_summary(d: &Discovery) {
    println!("Found: {} ({} endpoints)", if d.sources.is_empty() { "nothing".into() } else { d.sources.join(", ") }, d.endpoints.len());
    for e in &d.endpoints {
        let fields: Vec<String> = e
            .body_fields()
            .iter()
            .map(|f| format!("{}{}", f.name, if f.required { "" } else { "?" }))
            .collect();
        println!(
            "  {:<7}{:<40}{:<6}{}",
            e.method,
            e.path,
            if e.auth { "auth" } else { "" },
            if fields.is_empty() { String::new() } else { format!("{{{}}}", fields.join(", ")) }
        );
    }
    for w in &d.warnings {
        println!("  warning: {w}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_names() {
        assert_eq!(SourceFile::new("app/routers/auth.py", "").module(), "app.routers.auth");
        assert_eq!(SourceFile::new("app/__init__.py", "").module(), "app");
        assert_eq!(SourceFile::new("src\\x.ts", "").rel, "src/x.ts");
    }

    #[test]
    fn spec_targets() {
        assert_eq!(spec_target(&serde_json::json!({ "servers": [{ "url": "http://localhost:8080/api" }] })).as_deref(), Some("http://localhost:8080"));
        assert_eq!(spec_target(&serde_json::json!({ "swagger": "2.0", "host": "localhost:5000" })).as_deref(), Some("http://localhost:5000"));
        assert_eq!(spec_target(&serde_json::json!({ "servers": [{ "url": "/api" }] })), None);
    }
}
