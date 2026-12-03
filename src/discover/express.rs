//! Express: `express()` apps and `Router()`s, `app.use(prefix, router)`
//! mounts across files, auth middleware, and request-body fields taken from
//! zod / Joi / express-validator schemas and from `req.body` usage.

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use super::{
    SourceFile,
    model::{Endpoint, Field, SType, Schema, join_paths},
    openapi::TOKEN_NAMES,
    text::{ident_at, inside, kwarg, line_of, literal, matching, skip_ws, split_top, string_lit},
};

static ROUTER_VAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:const|let|var)\s+(\w+)\s*(?::\s*[\w.]+\s*)?=\s*(express\s*\(\s*\)|(?:express\s*\.\s*)?Router\s*\()").unwrap()
});
static ROUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\w+)\s*\.\s*(get|post|put|patch|delete)\s*\(").unwrap());
static ROUTE_CHAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\w+)\s*\.\s*route\s*\(").unwrap());
static USE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\w+)\s*\.\s*use\s*\(").unwrap());
static REQUIRE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:const|let|var)\s+(\w+)\s*=\s*require\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap());
static REQUIRE_NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:const|let|var)\s*\{([^}]+)\}\s*=\s*require\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap());
static IMPORT_DEFAULT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"import\s+(\w+)\s*(?:,\s*\{[^}]*\})?\s*from\s*['"]([^'"]+)['"]"#).unwrap());
static IMPORT_NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"import\s*(?:\w+\s*,\s*)?\{([^}]+)\}\s*from\s*['"]([^'"]+)['"]"#).unwrap());
static IMPORT_STAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"import\s*\*\s*as\s+(\w+)\s+from\s*['"]([^'"]+)['"]"#).unwrap());
static EXPORT_DEFAULT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:module\.exports\s*=|export\s+default)\s*(\w+)\s*;?").unwrap());
static DESTRUCTURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^{}]*)\}\s*=\s*req\.body\b").unwrap());
static BODY_DOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"req\.body(?:\.(\w+)|\[\s*['"](\w+)['"]\s*\])"#).unwrap());
static PARSE_BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\w+)\s*\.\s*(?:parse|safeParse|parseAsync|safeParseAsync|validate|validateAsync)\s*\(\s*req\.body").unwrap());
static RES_JSON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"res\s*(?:\.\s*status\s*\(\s*\d+\s*\))?\s*\.\s*(?:json|send)\s*\(\s*\{").unwrap());
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\.listen\(\s*(?:process\.env\.\w+\s*(?:\|\||\?\?)\s*)?|PORT\s*=\s*(?:process\.env\.PORT\s*(?:\|\||\?\?)\s*)?)(\d{2,5})").unwrap()
});

pub fn is_express(files: &[SourceFile]) -> bool {
    files.iter().any(|f| f.is_ts_js() && (f.text.contains("require('express')") || f.text.contains("require(\"express\")") || f.text.contains("from 'express'") || f.text.contains("from \"express\"")))
}

pub fn port(files: &[SourceFile]) -> Option<u16> {
    files.iter().filter(|f| f.is_ts_js()).find_map(|f| PORT.captures(&f.text).and_then(|c| c[1].parse().ok()))
}

type Key = (String, String); // (file, router variable)

struct Project<'a> {
    files: HashMap<&'a str, &'a SourceFile>,
    routers: HashMap<Key, bool>, // → is app
}

pub fn scan(all: &[SourceFile]) -> (Vec<Endpoint>, Vec<String>) {
    let js: Vec<&SourceFile> = all.iter().filter(|f| f.is_ts_js() && !f.rel.contains(".test.") && !f.rel.contains(".spec.")).collect();
    let mut p = Project { files: js.iter().map(|f| (f.rel.as_str(), *f)).collect(), routers: HashMap::new() };
    for f in &js {
        for c in ROUTER_VAR.captures_iter(&f.text) {
            p.routers.insert((f.rel.clone(), c[1].to_string()), c[2].starts_with("express"));
        }
    }
    let mut warnings = Vec::new();

    // Mounts and router-level middleware.
    let mut parent_of: HashMap<Key, (Key, String, bool)> = HashMap::new();
    let mut router_auth: HashMap<Key, Vec<usize>> = HashMap::new(); // offsets of `router.use(auth)`
    for f in &js {
        for c in USE.captures_iter(&f.text) {
            let parent = (f.rel.clone(), c[1].to_string());
            if !p.routers.contains_key(&parent) {
                continue;
            }
            let open = c.get(0).unwrap().end() - 1;
            let args = split_top(inside(&f.text, open).unwrap_or(""), b',');
            let (prefix, rest) = match args.first().and_then(|a| string_lit(a)) {
                Some(s) => (s, &args[1..]),
                None => (String::new(), &args[..]),
            };
            let mut auth = false;
            let mut mounted = false;
            for a in rest {
                if let Some(child) = p.resolve_router(f, a) {
                    parent_of.entry(child).or_insert((parent.clone(), prefix.clone(), auth));
                    mounted = true;
                } else if is_auth_middleware(a) {
                    auth = true;
                }
            }
            if auth && !mounted && prefix.is_empty() {
                router_auth.entry(parent).or_default().push(open);
            }
        }
    }

    let full = |key: &Key| -> (String, bool) {
        let mut parts = Vec::new();
        let mut auth = false;
        let mut cur = key.clone();
        for _ in 0..16 {
            match parent_of.get(&cur) {
                Some((parent, prefix, a)) => {
                    parts.push(prefix.clone());
                    auth |= *a || router_auth.contains_key(parent);
                    cur = parent.clone();
                }
                None => break,
            }
        }
        parts.reverse();
        (join_paths(&parts.iter().map(String::as_str).collect::<Vec<_>>()), auth)
    };

    let mut eps = Vec::new();
    for f in &js {
        let mut routes: Vec<(usize, String, String, Vec<&str>, String)> = Vec::new(); // offset, var, method, args, path
        for c in ROUTE.captures_iter(&f.text) {
            let var = c[1].to_string();
            if !p.routers.contains_key(&(f.rel.clone(), var.clone())) {
                continue;
            }
            let open = c.get(0).unwrap().end() - 1;
            let args = split_top(inside(&f.text, open).unwrap_or(""), b',');
            let Some(path) = args.first().and_then(|a| string_lit(a)) else { continue };
            routes.push((c.get(0).unwrap().start(), var, c[2].to_string(), args[1..].to_vec(), path));
        }
        // router.route('/x').get(...).post(...)
        for c in ROUTE_CHAIN.captures_iter(&f.text) {
            let var = c[1].to_string();
            if !p.routers.contains_key(&(f.rel.clone(), var.clone())) {
                continue;
            }
            let open = c.get(0).unwrap().end() - 1;
            let Some(path) = inside(&f.text, open).and_then(string_lit) else { continue };
            let mut i = matching(&f.text, open).map_or(f.text.len(), |c| c + 1);
            loop {
                i = skip_ws(&f.text, i);
                if !f.text[i..].starts_with('.') {
                    break;
                }
                let m = ident_at(&f.text, skip_ws(&f.text, i + 1));
                let po = skip_ws(&f.text, i + 1 + m.len());
                if !f.text[po..].starts_with('(') {
                    break;
                }
                if ["get", "post", "put", "patch", "delete"].contains(&m) {
                    let args = split_top(inside(&f.text, po).unwrap_or(""), b',');
                    routes.push((i, var.clone(), m.to_string(), args, path.clone()));
                }
                i = matching(&f.text, po).map_or(f.text.len(), |c| c + 1);
            }
        }

        for (offset, var, method, args, path) in routes {
            let key = (f.rel.clone(), var.clone());
            let (prefix, mount_auth) = full(&key);
            if !p.routers[&key] && !parent_of.contains_key(&key) {
                warnings.push(format!("{}: router `{var}` is never mounted with app.use(); its paths may be missing a prefix", f.rel));
            }
            let line = line_of(&f.text, offset);
            let mut ep = Endpoint::new(&method, &join_paths(&[&prefix, &path]), format!("{}:{line}", f.rel));
            let (middleware, handler) = match args.split_last() {
                Some((h, m)) => (m.to_vec(), *h),
                None => (Vec::new(), ""),
            };
            ep.auth = mount_auth
                || router_auth.get(&key).is_some_and(|offs| offs.iter().any(|o| *o < offset))
                || middleware.iter().any(|m| is_auth_middleware(m));

            let mut schema = Schema::object(Vec::new());
            for m in &middleware {
                p.schema_from_middleware(f, m, &mut schema);
            }
            let handler_text = p.handler_text(f, handler);
            p.schema_from_handler(f, &handler_text, &mut schema);
            if !schema.properties.is_empty() && method != "get" {
                ep.body = Some(schema);
            }
            ep.token_paths = response_tokens(&handler_text);
            eps.push(ep);
        }
    }
    warnings.sort();
    warnings.dedup();
    (eps, warnings)
}

fn is_auth_middleware(arg: &str) -> bool {
    let a = arg.to_ascii_lowercase();
    if a.contains("validat") || a.contains("ratelimit") || a.contains("limiter") || a.starts_with('[') || a.contains("=>") || a.contains("function") {
        return false;
    }
    ["auth", "protect", "requirelogin", "requireuser", "isloggedin", "loggedin", "verifytoken", "jwt", "passport.authenticate", "guard", "checktoken", "ensureuser"]
        .iter()
        .any(|k| a.contains(k))
}

impl Project<'_> {
    /// `./routes/auth` relative to `from` → a file in the project.
    fn resolve_file(&self, from: &str, spec: &str) -> Option<String> {
        if !spec.starts_with('.') {
            return None;
        }
        let mut parts: Vec<&str> = from.split('/').collect();
        parts.pop();
        for seg in spec.split('/') {
            match seg {
                "." | "" => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        let base = parts.join("/");
        let stem = base.trim_end_matches(".js").trim_end_matches(".ts");
        let candidates = [
            base.clone(),
            format!("{stem}.ts"),
            format!("{stem}.js"),
            format!("{stem}.mjs"),
            format!("{stem}.cjs"),
            format!("{base}/index.ts"),
            format!("{base}/index.js"),
        ];
        candidates.into_iter().find(|c| self.files.contains_key(c.as_str()))
    }

    /// What a local name in `f` refers to: (file, exported name or "default").
    fn import_of(&self, f: &SourceFile, name: &str) -> Option<(String, String)> {
        for c in REQUIRE.captures_iter(&f.text).chain(IMPORT_DEFAULT.captures_iter(&f.text)).chain(IMPORT_STAR.captures_iter(&f.text)) {
            if &c[1] == name {
                return Some((self.resolve_file(&f.rel, &c[2])?, "default".into()));
            }
        }
        for c in REQUIRE_NAMED.captures_iter(&f.text).chain(IMPORT_NAMED.captures_iter(&f.text)) {
            for item in c[1].split(',') {
                let (orig, local) = match item.split_once(" as ").or_else(|| item.split_once(':')) {
                    Some((o, l)) => (o.trim(), l.trim()),
                    None => (item.trim(), item.trim()),
                };
                if local == name {
                    return Some((self.resolve_file(&f.rel, &c[2])?, orig.to_string()));
                }
            }
        }
        None
    }

    /// The router a `use()` argument refers to, if any.
    fn resolve_router(&self, f: &SourceFile, arg: &str) -> Option<Key> {
        let arg = arg.trim();
        if let Some(spec) = arg.strip_prefix("require(").and_then(|r| r.strip_suffix(')')).and_then(string_lit) {
            let file = self.resolve_file(&f.rel, &spec)?;
            return self.exported_router(&file, "default");
        }
        let local = (f.rel.clone(), arg.to_string());
        if self.routers.contains_key(&local) {
            return Some(local);
        }
        let (obj, attr) = arg.split_once('.').unwrap_or((arg, ""));
        let (file, export) = self.import_of(f, obj)?;
        self.exported_router(&file, if attr.is_empty() { &export } else { attr })
    }

    fn exported_router(&self, file: &str, export: &str) -> Option<Key> {
        let text = &self.files.get(file)?.text;
        let var = if export == "default" {
            EXPORT_DEFAULT.captures(text).map(|c| c[1].to_string()).or_else(|| {
                let mine: Vec<&Key> = self.routers.keys().filter(|k| k.0 == file).collect();
                (mine.len() == 1).then(|| mine[0].1.clone())
            })?
        } else {
            export.to_string()
        };
        let key = (file.to_string(), var);
        self.routers.contains_key(&key).then_some(key)
    }

    /// Source text of a route handler: inline function, or a named function
    /// found in this file or the file it was imported from.
    fn handler_text(&self, f: &SourceFile, handler: &str) -> String {
        let h = handler.trim();
        if h.contains("=>") || h.starts_with("function") || h.starts_with("async") || h.contains('(') {
            return h.to_string();
        }
        let name = h.rsplit('.').next().unwrap_or(h);
        let obj = h.split('.').next().unwrap_or(h);
        let mut search: Vec<&SourceFile> = Vec::new();
        if let Some((file, _)) = self.import_of(f, obj) && let Some(sf) = self.files.get(file.as_str()) {
            search.push(sf);
        }
        search.push(f);
        search.extend(self.files.values().copied());
        let def = Regex::new(&format!(
            r"(?:function\s+{n}\s*\(|\b{n}\s*[:=]\s*(?:async\s*)?(?:function\s*)?\(|exports\.{n}\s*=\s*(?:async\s*)?(?:function\s*\w*\s*)?\(|(?:async\s+|static\s+)+{n}\s*\(|^\s*{n}\s*\([^)]*\)\s*\{{)",
            n = regex::escape(name)
        ));
        let Ok(def) = def else { return String::new() };
        for sf in search {
            for m in def.find_iter(&sf.text) {
                // From the definition to the end of its body.
                let Some(brace) = sf.text[m.end()..].find('{').map(|i| i + m.end()) else { continue };
                if let Some(end) = matching(&sf.text, brace) {
                    return sf.text[m.start()..=end].to_string();
                }
            }
        }
        String::new()
    }

    fn schema_from_middleware(&self, f: &SourceFile, m: &str, out: &mut Schema) {
        let m = m.trim();
        // express-validator: body('x').isEmail(), or an array of them, or a variable holding one.
        if m.starts_with('[') {
            for item in split_top(&m[1..m.len().saturating_sub(1)], b',') {
                self.schema_from_middleware(f, item, out);
            }
            return;
        }
        for kw in ["body(", "check("] {
            if let Some(rest) = m.strip_prefix(kw) {
                let name = string_lit(rest).unwrap_or_default();
                if !name.is_empty() {
                    merge(out, validator_chain(&name, &m[kw.len() - 1..]));
                }
                return;
            }
        }
        if m.starts_with("celebrate(") || m.starts_with("validate") || m.contains("Validat") {
            // validate(schema), validateBody(schema), celebrate({ body: Joi.object(...) })
            let Some(open) = m.find('(') else { return };
            let args = inside(m, open).unwrap_or("");
            for a in split_top(args, b',') {
                let a = a.trim();
                if a.starts_with('{') {
                    let obj = &a[1..a.len().saturating_sub(1)];
                    for part in split_top(obj, b',') {
                        if let Some((k, v)) = part.split_once(':') && k.to_ascii_lowercase().contains("body") {
                            self.schema_expr(f, v.trim(), out);
                        }
                    }
                } else {
                    self.schema_expr(f, a, out);
                }
            }
            return;
        }
        // A bare identifier: an array of validators or a schema variable.
        if ident_at(m, 0) == m
            && let Some(def) = self.var_def(f, m)
        {
            if def.starts_with('[') {
                self.schema_from_middleware(f, &def, out);
            }
        }
    }

    /// `z.object({...})`, `Joi.object({...})`, or a variable holding one.
    fn schema_expr(&self, f: &SourceFile, expr: &str, out: &mut Schema) {
        let e = expr.trim();
        if e.starts_with("z.object(") || e.starts_with("z.strictObject(") || e.starts_with("Joi.object(") || e.starts_with("joi.object(") {
            merge(out, object_schema(e, self, f, 0));
        } else if ident_at(e, 0) == e && !e.is_empty()
            && let Some(def) = self.var_def(f, e)
        {
            merge(out, object_schema(&def, self, f, 0));
        }
    }

    /// The initialiser of `const NAME = ...` in this file or any file.
    fn var_def(&self, f: &SourceFile, name: &str) -> Option<String> {
        let re = Regex::new(&format!(r"(?:const|let|var)\s+{}\s*(?::[^=]+)?=\s*", regex::escape(name))).ok()?;
        let mut files: Vec<&SourceFile> = vec![f];
        if let Some((file, _)) = self.import_of(f, name) && let Some(sf) = self.files.get(file.as_str()) {
            files.insert(0, sf);
        }
        files.extend(self.files.values().copied());
        for sf in files {
            if let Some(m) = re.find(&sf.text) {
                return Some(expression_at(&sf.text, m.end()).to_string());
            }
        }
        None
    }

    fn schema_from_handler(&self, f: &SourceFile, text: &str, out: &mut Schema) {
        for c in PARSE_BODY.captures_iter(text) {
            let var = &c[1];
            if let Some(def) = self.var_def(f, var) {
                merge(out, object_schema(&def, self, f, 0));
            }
        }
        let mut used = Vec::new();
        for c in DESTRUCTURE.captures_iter(text) {
            for item in split_top(&c[1], b',') {
                if item.starts_with("...") {
                    continue;
                }
                let name = ident_at(item.trim(), 0);
                if !name.is_empty() {
                    used.push(name.to_string());
                }
            }
        }
        for c in BODY_DOT.captures_iter(text) {
            used.push(c.get(1).or_else(|| c.get(2)).unwrap().as_str().to_string());
        }
        for name in used {
            if out.field(&name).is_none() {
                out.properties.push(Field::new(name, true, Schema::default()));
            }
        }
    }
}

/// The expression starting at `i`, up to a `;` or newline at depth 0.
fn expression_at(s: &str, i: usize) -> &str {
    let b = s.as_bytes();
    let mut j = i;
    while j < b.len() {
        match b[j] {
            b'(' | b'[' | b'{' => j = matching(s, j).map_or(b.len(), |c| c + 1),
            b'\'' | b'"' | b'`' => j = super::text::matching_quote(s, j),
            b';' => break,
            b'\n' if !s[j..].trim_start().starts_with('.') => break,
            _ => j += 1,
        }
    }
    s[i..j.min(b.len())].trim()
}

fn merge(out: &mut Schema, add: Schema) {
    for f in add.properties {
        match out.properties.iter_mut().find(|x| x.name == f.name) {
            Some(x) => *x = f,
            None => out.properties.push(f),
        }
    }
}

/// `z.object({...})` / `Joi.object({...})` / `Joi.object().keys({...})`.
fn object_schema(expr: &str, p: &Project, f: &SourceFile, depth: usize) -> Schema {
    let e = expr.trim();
    let Some(brace) = e.find('{') else { return Schema::object(Vec::new()) };
    let body = inside(e, brace).unwrap_or("");
    let mut fields = Vec::new();
    for part in split_top(body, b',') {
        let Some((k, v)) = part.split_once(':') else { continue };
        let name = k.trim().trim_matches(['\'', '"']).to_string();
        let (schema, required) = chain_schema(v.trim(), p, f, depth + 1);
        fields.push(Field::new(name, required, schema));
    }
    Schema::object(fields)
}

/// One zod or Joi chain → (schema, required).
fn chain_schema(v: &str, p: &Project, f: &SourceFile, depth: usize) -> (Schema, bool) {
    let joi = v.starts_with("Joi.") || v.starts_with("joi.");
    let mut s = Schema::default();
    let mut required = !joi;
    for (name, args) in calls(v) {
        let n1 = || literal(&args).and_then(|x| x.as_f64());
        match name.as_str() {
            "string" => s.ty = SType::String,
            "number" => s.ty = SType::Number,
            "boolean" | "bool" => s.ty = SType::Boolean,
            "date" => { s.ty = SType::String; s.format = Some("date-time".into()) }
            "int" | "integer" => s.ty = SType::Integer,
            "email" => { s.ty = SType::String; s.format = Some("email".into()) }
            "uuid" | "guid" => { s.ty = SType::String; s.format = Some("uuid".into()) }
            "url" | "uri" => { s.ty = SType::String; s.format = Some("uri".into()) }
            "min" => if s.ty == SType::String { s.min_length = n1().map(|n| n as u64) } else { s.minimum = n1() },
            "max" => if s.ty == SType::String { s.max_length = n1().map(|n| n as u64) } else { s.maximum = n1() },
            "length" => { let n = n1().map(|n| n as u64); s.min_length = n; s.max_length = n }
            "positive" => s.minimum = Some(1.0),
            "regex" | "pattern" => s.pattern = regex_literal(&args),
            "enum" | "valid" => {
                let vals = if name == "enum" { literal(&args).and_then(|x| x.as_array().cloned()).unwrap_or_default() } else { split_top(&args, b',').iter().filter_map(|a| literal(a)).collect() };
                if !vals.is_empty() { s.ty = SType::String; s.enum_values = vals }
            }
            "literal" => s.enum_values = literal(&args).into_iter().collect(),
            "array" => { s.ty = SType::Array; if !args.trim().is_empty() { s.items = Some(Box::new(chain_schema(&args, p, f, depth + 1).0)) } }
            "items" => s.items = Some(Box::new(chain_schema(&args, p, f, depth + 1).0)),
            "object" | "keys" if depth < 5 && args.trim_start().starts_with('{') => {
                s = object_schema(&format!("x({args})"), p, f, depth);
            }
            "optional" | "nullish" | "allow" => required = false,
            "default" => { required = false; if s.example.is_none() { s.example = literal(&args) } }
            "required" => required = true,
            "example" => s.example = literal(&args),
            _ => {}
        }
    }
    (s, required)
}

/// express-validator chain: `body('x').isEmail().isLength({ min: 8 })`.
fn validator_chain(name: &str, chain: &str) -> Schema {
    let mut s = Schema::default();
    let mut required = true;
    for (m, args) in calls(chain).into_iter().skip(1) {
        let inner = args.trim().trim_start_matches('{').trim_end_matches('}');
        match m.as_str() {
            "isEmail" | "normalizeEmail" => { s.ty = SType::String; s.format = Some("email".into()) }
            "isMobilePhone" | "isPhoneNumber" => { s.ty = SType::String; s.format = Some("phone".into()) }
            "isString" | "notEmpty" | "trim" | "escape" if s.ty == SType::Any => s.ty = SType::String,
            "isLength" => {
                s.ty = SType::String;
                s.min_length = kwarg(inner, "min").and_then(|v| v.as_u64());
                s.max_length = kwarg(inner, "max").and_then(|v| v.as_u64());
            }
            "isInt" => { s.ty = SType::Integer; s.minimum = kwarg(inner, "min").and_then(|v| v.as_f64()); s.maximum = kwarg(inner, "max").and_then(|v| v.as_f64()) }
            "isNumeric" => { s.ty = SType::String; s.pattern = Some(r"^\d+$".into()) }
            "isFloat" | "isDecimal" => s.ty = SType::Number,
            "isBoolean" => s.ty = SType::Boolean,
            "isUUID" => { s.ty = SType::String; s.format = Some("uuid".into()) }
            "isURL" => { s.ty = SType::String; s.format = Some("uri".into()) }
            "isISO8601" | "isDate" => { s.ty = SType::String; s.format = Some("date-time".into()) }
            "isStrongPassword" => { s.ty = SType::String; s.format = Some("password".into()) }
            "isIn" => if let Some(Value::Array(v)) = literal(&args) { s.enum_values = v },
            "matches" => s.pattern = regex_literal(&args),
            "optional" => required = false,
            _ => {}
        }
    }
    Schema::object(vec![Field::new(name, required, s)])
}

/// `/^\d{6}$/` or `'^\\d{6}$'` → pattern text.
fn regex_literal(args: &str) -> Option<String> {
    let a = split_top(args, b',').first().map(|x| x.trim().to_string())?;
    if a.starts_with('/') {
        let end = a.rfind('/')?;
        return (end > 0).then(|| a[1..end].to_string());
    }
    string_lit(&a)
}

/// `a.b(x).c().d(y, z)` → [("b", "x"), ("c", ""), ("d", "y, z")]; the
/// leading receiver (`z`, `Joi`, `body('x')`) is skipped or kept as the first call.
fn calls(chain: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    let s = chain.trim();
    while i < s.len() {
        i = skip_ws(s, i);
        if s[i..].starts_with('.') {
            i = skip_ws(s, i + 1);
        }
        let name = ident_at(s, i);
        if name.is_empty() {
            if s[i..].starts_with('(') {
                let close = matching(s, i).unwrap_or(s.len() - 1);
                out.push((String::new(), s[i + 1..close].to_string()));
                i = close + 1;
                continue;
            }
            break;
        }
        i += name.len();
        let j = skip_ws(s, i);
        if s[j..].starts_with('(') {
            let close = matching(s, j).unwrap_or(s.len() - 1);
            out.push((name.to_string(), s[j + 1..close].to_string()));
            i = close + 1;
        } else {
            i = j; // receiver like `z` or `Joi`
        }
    }
    out
}

/// Keys of `res.json({ ... })` that look like tokens.
fn response_tokens(handler: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in RES_JSON.find_iter(handler) {
        let Some(body) = inside(handler, m.end() - 1) else { continue };
        for part in split_top(body, b',') {
            let key = ident_at(part.trim().trim_start_matches(['\'', '"']), 0);
            if TOKEN_NAMES.contains(&key) && !out.iter().any(|k: &String| k == key) {
                out.push(key.to_string());
            }
            // { data: { token } }
            if let Some((k, v)) = part.split_once(':')
                && v.trim_start().starts_with('{')
            {
                let inner = v.trim();
                for p in split_top(&inner[1..inner.len().saturating_sub(1)], b',') {
                    let ik = ident_at(p.trim(), 0);
                    if TOKEN_NAMES.contains(&ik) {
                        out.push(format!("{}.{ik}", k.trim().trim_matches(['\'', '"'])));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<SourceFile> {
        vec![
            SourceFile::new("src/app.js", r#"
const express = require('express');
const authRoutes = require('./routes/auth');
const { router: userRoutes } = require('./routes/users');
const { requireAuth } = require('./middleware/auth');
const app = express();
app.use(express.json());
app.use('/api/auth', authRoutes);
app.use('/api/users', requireAuth, userRoutes);
const PORT = process.env.PORT || 4000;
app.listen(PORT);
"#),
            SourceFile::new("src/routes/auth.js", r#"
const express = require('express');
const { body } = require('express-validator');
const ctrl = require('../controllers/auth');
const { z } = require('zod');
const router = express.Router();

const VerifySchema = z.object({
  phone: z.string().min(10),
  code: z.string().length(6).regex(/^\d{6}$/),
});

router.post('/signup',
  [body('email').isEmail(), body('phone').isMobilePhone(), body('password').isLength({ min: 8 })],
  ctrl.signup);
router.post('/verify-otp', validate(VerifySchema), ctrl.verifyOtp);
router.post('/login', async (req, res) => {
  const { email, password } = req.body;
  res.json({ accessToken: 'x', user: {} });
});
module.exports = router;
"#),
            SourceFile::new("src/controllers/auth.js", r#"
exports.signup = async (req, res) => {
  const { email, phone, password, referralCode = null } = req.body;
  res.status(201).json({ id: 1 });
};
exports.verifyOtp = async function (req, res) {
  const token = sign(req.body.phone);
  return res.json({ data: { token } });
};
"#),
            SourceFile::new("src/routes/users.ts", r#"
import { Router } from 'express';
import Joi from 'joi';
export const router = Router();
const UpdateSchema = Joi.object({ name: Joi.string().min(2).required(), age: Joi.number().integer().min(18) });
router.get('/me', (req, res) => res.json(req.user));
router.route('/:id').get(getUser).patch(celebrate({ body: UpdateSchema }), updateUser);
"#),
        ]
    }

    #[test]
    fn mounts_handlers_and_schemas() {
        let f = files();
        assert!(is_express(&f));
        assert_eq!(port(&f), Some(4000));
        let (eps, warnings) = scan(&f);
        let labels: Vec<_> = eps.iter().map(|e| format!("{} auth={}", e.label(), e.auth)).collect();
        assert_eq!(
            labels,
            [
                "POST /api/auth/signup auth=false",
                "POST /api/auth/verify-otp auth=false",
                "POST /api/auth/login auth=false",
                "GET /api/users/me auth=true",
                "GET /api/users/{id} auth=true",
                "PATCH /api/users/{id} auth=true",
            ],
            "{warnings:?}"
        );

        let signup = eps[0].body.as_ref().unwrap();
        let names: Vec<_> = signup.properties.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["email", "phone", "password", "referralCode"]);
        assert_eq!(signup.field("phone").unwrap().schema.format.as_deref(), Some("phone"));
        assert_eq!(signup.field("password").unwrap().schema.min_length, Some(8));

        let verify = eps[1].body.as_ref().unwrap();
        let code = &verify.field("code").unwrap().schema;
        assert_eq!((code.min_length, code.max_length, code.pattern.as_deref()), (Some(6), Some(6), Some(r"^\d{6}$")));
        assert_eq!(eps[1].token_paths, ["data.token"]);

        assert_eq!(eps[2].token_paths, ["accessToken"]);
        assert_eq!(eps[2].body_fields().len(), 2);

        let update = eps[5].body.as_ref().unwrap();
        assert!(update.field("name").unwrap().required);
        let age = update.field("age").unwrap();
        assert!(!age.required);
        assert_eq!((age.schema.ty, age.schema.minimum), (SType::Integer, Some(18.0)));
    }

    #[test]
    fn router_level_auth_applies_after_use() {
        let f = vec![SourceFile::new("app.js", r#"
const express = require("express");
const app = express();
const r = express.Router();
r.post('/public', (req, res) => {});
r.use(authenticateJWT);
r.get('/private', (req, res) => {});
app.use('/v1', r);
"#)];
        let (eps, _) = scan(&f);
        assert_eq!((eps[0].path.as_str(), eps[0].auth), ("/v1/public", false));
        assert_eq!((eps[1].path.as_str(), eps[1].auth), ("/v1/private", true));
    }
}
