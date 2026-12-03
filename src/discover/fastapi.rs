//! FastAPI: `FastAPI()` / `APIRouter()` objects, `include_router` prefixes,
//! route decorators, Pydantic models and `Depends(...)` authentication.

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use super::{
    SourceFile,
    model::{BodyKind, Endpoint, Field, SType, Schema, join_paths},
    openapi::token_paths,
    text::{inside, kwarg, line_of, literal, split_top, string_lit},
};

static CLASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^([ \t]*)class\s+(\w+)\s*(?:\(([^)]*)\))?\s*:").unwrap());
static ROUTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*(\w+)\s*(?::\s*\w+\s*)?=\s*(?:fastapi\.)?(FastAPI|APIRouter)\(").unwrap());
static INCLUDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\w+)\.include_router\(").unwrap());
static ROUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@(\w+)\.(get|post|put|patch|delete)\(").unwrap());
static DEF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:async\s+)?def\s+\w+\s*\(").unwrap());
static FROM_IMPORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*from\s+([\w.]+)\s+import\s+\(?([^)\n]+)\)?").unwrap());
static IMPORT_AS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*import\s+([\w.]+)(?:\s+as\s+(\w+))?").unwrap());
static ALIAS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(\w+)\s*(?::\s*\w+\s*)?=\s*(Annotated\[.*)$").unwrap());
static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"uvicorn\.run\([^)]*port\s*=\s*(\d{2,5})").unwrap());

const SKIP_TYPES: &[&str] = &["Request", "Response", "BackgroundTasks", "WebSocket", "Session", "AsyncSession", "UploadFile", "HTTPConnection"];

pub fn is_fastapi(files: &[SourceFile]) -> bool {
    files.iter().any(|f| f.rel.ends_with(".py") && (f.text.contains("from fastapi") || f.text.contains("import fastapi")))
}

pub fn port(files: &[SourceFile]) -> Option<u16> {
    files.iter().filter(|f| f.rel.ends_with(".py")).find_map(|f| PORT.captures(&f.text).and_then(|c| c[1].parse().ok()))
}

#[derive(Debug, Clone)]
struct PyClass {
    bases: Vec<String>,
    /// Raw `name: type = default` field lines.
    fields: Vec<(String, String, Option<String>)>,
    /// `NAME = value` lines (for enums).
    assigns: Vec<(String, String)>,
}

struct Models {
    classes: HashMap<String, PyClass>,
    aliases: HashMap<String, String>,
}

/// Every module-level router/app: (module, var) → (own prefix, auth).
type RouterKey = (String, String);

pub fn scan(files: &[SourceFile]) -> (Vec<Endpoint>, Vec<String>) {
    let py: Vec<&SourceFile> = files.iter().filter(|f| f.rel.ends_with(".py")).collect();
    let models = Models::build(&py);
    let mut warnings = Vec::new();

    // Routers and their own prefix/auth.
    let mut routers: HashMap<RouterKey, (String, bool)> = HashMap::new();
    let mut apps = Vec::new();
    for f in &py {
        for c in ROUTER.captures_iter(&f.text) {
            let open = c.get(0).unwrap().end() - 1;
            let args = inside(&f.text, open).unwrap_or("");
            let prefix = kwarg(args, "prefix").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            let key = (f.module(), c[1].to_string());
            if &c[2] == "FastAPI" {
                apps.push(key.clone());
            }
            routers.insert(key, (prefix, deps_auth(args, &models)));
        }
    }

    // include_router edges: child → (parent, prefix, auth).
    let mut parent_of: HashMap<RouterKey, (RouterKey, String, bool)> = HashMap::new();
    for f in &py {
        let imports = Imports::of(f, &py);
        for c in INCLUDE.captures_iter(&f.text) {
            let open = c.get(0).unwrap().end() - 1;
            let args = inside(&f.text, open).unwrap_or("");
            let parts = split_top(args, b',');
            let Some(child_ref) = parts.first() else { continue };
            let Some(child) = imports.resolve(child_ref.trim(), &f.module(), &routers) else {
                warnings.push(format!("{}: could not resolve router `{}`", f.rel, child_ref.trim()));
                continue;
            };
            let prefix = kwarg(args, "prefix").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            parent_of.entry(child).or_insert(((f.module(), c[1].to_string()), prefix, deps_auth(args, &models)));
        }
    }

    // Full prefix and inherited auth of each router.
    let full = |key: &RouterKey| -> (String, bool) {
        let mut parts = Vec::new();
        let mut auth = false;
        let mut cur = key.clone();
        for _ in 0..16 {
            let (own, own_auth) = routers.get(&cur).cloned().unwrap_or_default();
            parts.push(own);
            auth |= own_auth;
            match parent_of.get(&cur) {
                Some((parent, prefix, a)) => {
                    parts.push(prefix.clone());
                    auth |= *a;
                    cur = parent.clone();
                }
                None => break,
            }
        }
        parts.reverse();
        (join_paths(&parts.iter().map(String::as_str).collect::<Vec<_>>()), auth)
    };

    let mut eps = Vec::new();
    for f in &py {
        for c in ROUTE.captures_iter(&f.text) {
            let key = (f.module(), c[1].to_string());
            if !routers.contains_key(&key) {
                continue;
            }
            let open = c.get(0).unwrap().end() - 1;
            let Some(close) = super::text::matching(&f.text, open) else { continue };
            let args = &f.text[open + 1..close];
            let route = split_top(args, b',').first().and_then(|a| string_lit(a)).unwrap_or_default();
            let (prefix, router_auth) = full(&key);
            let line = line_of(&f.text, c.get(0).unwrap().start());
            let mut ep = Endpoint::new(&c[2], &join_paths(&[&prefix, &route]), format!("{}:{line}", f.rel));
            ep.auth = router_auth || deps_auth(args, &models);

            if let Some(rm) = kwarg_raw(args, "response_model") {
                token_paths(&models.py_type(rm.trim(), 0), "", &mut ep.token_paths);
            }

            // The handler signature.
            if let Some(d) = DEF.find_at(&f.text, close) {
                let params = inside(&f.text, d.end() - 1).unwrap_or("");
                handler_params(params, &models, &mut ep);
            }
            eps.push(ep);
        }
    }

    for key in routers.keys() {
        if !apps.contains(key) && !parent_of.contains_key(key) && eps.iter().any(|e| e.source.starts_with(&format!("{}.py:", key.0.replace('.', "/")))) {
            warnings.push(format!("router `{}` in {} is never included with include_router; its paths may be missing a prefix", key.1, key.0));
        }
    }
    (eps, warnings)
}

/// `dependencies=[Depends(get_current_user)]`-style arguments imply auth.
fn deps_auth(args: &str, models: &Models) -> bool {
    kwarg_raw(args, "dependencies").is_some_and(|d| has_auth_dep(d, models))
}

fn has_auth_dep(text: &str, models: &Models) -> bool {
    let mut from = 0;
    while let Some(p) = text[from..].find(['D', 'S']).map(|p| p + from) {
        from = p + 1;
        for kw in ["Depends(", "Security("] {
            if text[p..].starts_with(kw)
                && let Some(arg) = inside(text, p + kw.len() - 1)
                && is_auth_name(arg)
            {
                return true;
            }
        }
    }
    // An alias like `CurrentUser = Annotated[User, Depends(get_current_user)]`.
    models.aliases.iter().any(|(name, def)| text.contains(name.as_str()) && def.contains("Depends") && is_auth_name(def))
}

fn is_auth_name(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    ["user", "auth", "token", "login", "current", "jwt", "session", "require", "admin", "permission", "bearer", "oauth", "api_key", "apikey", "verify"]
        .iter()
        .any(|k| s.contains(k))
}

/// The raw text of `key=...` in an argument list.
fn kwarg_raw<'a>(args: &'a str, key: &str) -> Option<&'a str> {
    split_top(args, b',').into_iter().find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k.trim() == key).then_some(v.trim())
    })
}

fn handler_params(params: &str, models: &Models, ep: &mut Endpoint) {
    let mut body_models = Vec::new();
    let mut body_fields = Vec::new();
    let mut form_fields = Vec::new();
    for p in split_top(params, b',') {
        let p = p.trim();
        if p.is_empty() || p == "*" || p == "self" || p.starts_with("**") {
            continue;
        }
        let (decl, default) = match split_top(p, b'=').as_slice() {
            [d, rest @ ..] if !rest.is_empty() => (d.to_string(), Some(rest.join("="))),
            _ => (p.to_string(), None),
        };
        let (name, ty) = decl.split_once(':').map(|(n, t)| (n.trim().to_string(), t.trim().to_string())).unwrap_or((decl.trim().to_string(), String::new()));
        let default = default.as_deref().unwrap_or("").trim().to_string();

        if has_auth_dep(&default, models) || has_auth_dep(&ty, models) {
            ep.auth = true;
            continue;
        }
        if default.starts_with("Depends(") || default.starts_with("Security(") || ty.contains("Depends(") {
            continue;
        }
        let base = ty.split(['[', '|']).next().unwrap_or("").trim();
        if SKIP_TYPES.contains(&base) || ty.contains("UploadFile") || default.starts_with("File(") {
            continue;
        }
        if ep.path_params.contains(&name) || default.starts_with("Path(") {
            continue;
        }
        let mut schema = models.py_type(&ty, 0);
        let required = apply_field_default(&mut schema, &default, &ty);
        let field = Field::new(name.clone(), required, schema);

        if default.starts_with("Form(") {
            form_fields.push(field);
        } else if default.starts_with("Body(") {
            body_fields.push(field);
        } else if default.starts_with("Query(") || default.starts_with("Header(") || default.starts_with("Cookie(") {
            if default.starts_with("Query(") {
                ep.query.push(field);
            }
        } else if field.schema.ty == SType::Object && !field.schema.properties.is_empty() {
            body_models.push(field);
        } else if !matches!(field.schema.ty, SType::Object | SType::Any) {
            ep.query.push(field);
        }
    }
    if !form_fields.is_empty() {
        ep.body = Some(Schema::object(form_fields));
        ep.body_kind = BodyKind::Form;
    } else if body_models.len() == 1 && body_fields.is_empty() {
        ep.body = Some(body_models.remove(0).schema);
    } else if !body_models.is_empty() || !body_fields.is_empty() {
        // Several body parameters are embedded by name.
        let mut props: Vec<Field> = body_models;
        props.extend(body_fields);
        ep.body = Some(Schema::object(props));
    }
}

/// Applies `Field(...)`/`Query(...)` constraints from a default and returns
/// whether the field is required.
fn apply_field_default(s: &mut Schema, default: &str, ty: &str) -> bool {
    let optional_type = ty.starts_with("Optional[") || ty.contains("| None") || ty.contains("None |") || (ty.starts_with("Union[") && ty.contains("None"));
    if default.is_empty() {
        return !optional_type || ty.is_empty();
    }
    let call = ["Field(", "Query(", "Body(", "Form(", "Path("].iter().find(|c| default.starts_with(**c));
    let Some(c) = call else {
        if s.example.is_none() && default != "None" {
            s.example = literal(default);
        }
        return false;
    };
    let args = inside(default, c.len() - 1).unwrap_or("");
    apply_constraints(s, args);
    let first = split_top(args, b',').first().map(|x| x.trim().to_string()).unwrap_or_default();
    let has_default = !first.is_empty() && !first.contains('=') && first != "...";
    let has_kw_default = kwarg_raw(args, "default").is_some_and(|d| d != "...") || kwarg_raw(args, "default_factory").is_some();
    !(has_default || has_kw_default)
}

fn apply_constraints(s: &mut Schema, args: &str) {
    let num = |k: &str| kwarg(args, k).and_then(|v| v.as_f64());
    if let Some(n) = num("min_length") {
        s.min_length = Some(n as u64);
    }
    if let Some(n) = num("max_length") {
        s.max_length = Some(n as u64);
    }
    if let Some(n) = num("ge").or_else(|| num("gt").map(|g| g + 1.0)) {
        s.minimum = Some(n);
    }
    if let Some(n) = num("le").or_else(|| num("lt").map(|l| l - 1.0)) {
        s.maximum = Some(n);
    }
    if let Some(p) = kwarg(args, "pattern").or_else(|| kwarg(args, "regex")).and_then(|v| v.as_str().map(str::to_string)) {
        s.pattern = Some(p);
    }
    if let Some(ex) = kwarg(args, "example") {
        s.example = Some(ex);
    } else if let Some(Value::Array(a)) = kwarg(args, "examples") {
        s.example = a.into_iter().next();
    }
}

impl Models {
    fn build(files: &[&SourceFile]) -> Self {
        let mut classes = HashMap::new();
        let mut aliases = HashMap::new();
        for f in files {
            for c in CLASS.captures_iter(&f.text) {
                let indent = c[1].len();
                let bases = c.get(3).map(|b| split_top(b.as_str(), b',').iter().map(|s| s.trim().to_string()).collect()).unwrap_or_default();
                let body_start = c.get(0).unwrap().end();
                let (fields, assigns) = class_body(&f.text[body_start..], indent);
                classes.insert(c[2].to_string(), PyClass { bases, fields, assigns });
            }
            for c in ALIAS.captures_iter(&f.text) {
                aliases.insert(c[1].to_string(), c[2].to_string());
            }
        }
        Models { classes, aliases }
    }

    fn is_model(&self, name: &str, depth: usize) -> bool {
        let Some(c) = self.classes.get(name) else { return false };
        depth < 8
            && c.bases.iter().any(|b| {
                let b = b.rsplit('.').next().unwrap_or(b);
                matches!(b, "BaseModel" | "SQLModel" | "BaseSettings") || b.starts_with("BaseModel") || self.is_model(b, depth + 1)
            })
    }

    fn enum_values(&self, name: &str) -> Option<Vec<Value>> {
        let c = self.classes.get(name)?;
        c.bases.iter().any(|b| b.ends_with("Enum")).then(|| c.assigns.iter().filter_map(|(_, v)| literal(v)).collect())
    }

    fn model_schema(&self, name: &str, depth: usize) -> Schema {
        let mut fields = Vec::new();
        if let Some(c) = self.classes.get(name).filter(|_| depth < 6) {
            for b in &c.bases {
                if self.is_model(b, 0) {
                    fields.extend(self.model_schema(b, depth + 1).properties);
                }
            }
            for (fname, ty, default) in &c.fields {
                let mut s = self.py_type(ty, depth + 1);
                let required = apply_field_default(&mut s, default.as_deref().unwrap_or(""), ty);
                fields.retain(|f: &Field| &f.name != fname);
                fields.push(Field::new(fname.clone(), required, s));
            }
        }
        Schema::object(fields)
    }

    /// Python type annotation → schema.
    fn py_type(&self, ty: &str, depth: usize) -> Schema {
        let t = ty.trim().trim_matches(['"', '\'']);
        if depth > 8 {
            return Schema::default();
        }
        // X | None
        let union: Vec<&str> = split_top(t, b'|').into_iter().filter(|p| *p != "None").collect();
        if union.len() > 1 || (union.len() == 1 && union[0] != t) {
            return self.py_type(union.first().copied().unwrap_or(""), depth + 1);
        }
        let (head, args) = match t.find('[') {
            Some(i) if t.ends_with(']') => (&t[..i], split_top(&t[i + 1..t.len() - 1], b',')),
            _ => (t, Vec::new()),
        };
        let head = head.rsplit('.').next().unwrap_or(head);
        let arg = |i: usize| args.get(i).copied().unwrap_or("");
        match head {
            "Optional" => self.py_type(arg(0), depth + 1),
            "Union" => self.py_type(args.iter().copied().find(|a| *a != "None").unwrap_or(""), depth + 1),
            "Annotated" => {
                let mut s = self.py_type(arg(0), depth + 1);
                for meta in &args[1.min(args.len())..] {
                    if let Some(i) = meta.find('(') {
                        apply_constraints(&mut s, inside(meta, i).unwrap_or(""));
                    }
                }
                s
            }
            "List" | "list" | "Sequence" | "Set" | "set" | "Tuple" | "tuple" | "conlist" => {
                Schema { ty: SType::Array, items: Some(Box::new(self.py_type(arg(0), depth + 1))), ..Default::default() }
            }
            "Dict" | "dict" | "Mapping" => Schema::of(SType::Object),
            "Literal" => {
                let v: Vec<Value> = args.iter().filter_map(|a| literal(a)).collect();
                Schema { ty: if v.first().is_some_and(Value::is_string) { SType::String } else { SType::Integer }, enum_values: v, ..Default::default() }
            }
            "str" | "SecretStr" | "constr" | "StrictStr" => {
                let mut s = Schema::of(SType::String);
                if head == "constr" {
                    apply_constraints(&mut s, inside(t, t.find('(').unwrap_or(0)).unwrap_or(""));
                }
                s
            }
            "int" | "conint" | "StrictInt" | "PositiveInt" => {
                let mut s = Schema::of(SType::Integer);
                if head == "PositiveInt" {
                    s.minimum = Some(1.0);
                }
                s
            }
            "float" | "Decimal" | "confloat" | "condecimal" => Schema::of(SType::Number),
            "bool" | "StrictBool" => Schema::of(SType::Boolean),
            "EmailStr" | "NameEmail" => Schema { ty: SType::String, format: Some("email".into()), ..Default::default() },
            "PhoneNumber" => Schema { ty: SType::String, format: Some("phone".into()), ..Default::default() },
            "UUID" | "UUID4" | "UUID1" => Schema { ty: SType::String, format: Some("uuid".into()), ..Default::default() },
            "datetime" | "AwareDatetime" => Schema { ty: SType::String, format: Some("date-time".into()), ..Default::default() },
            "date" => Schema { ty: SType::String, format: Some("date".into()), ..Default::default() },
            "HttpUrl" | "AnyUrl" | "AnyHttpUrl" => Schema { ty: SType::String, format: Some("uri".into()), ..Default::default() },
            "Any" | "" => Schema::default(),
            _ if t.starts_with("constr(") || t.starts_with("conint(") => {
                let mut s = Schema::of(if t.starts_with("constr") { SType::String } else { SType::Integer });
                apply_constraints(&mut s, inside(t, t.find('(').unwrap_or(0)).unwrap_or(""));
                s
            }
            name if self.is_model(name, 0) => self.model_schema(name, depth + 1),
            name => match self.enum_values(name) {
                Some(v) => Schema { ty: if v.first().is_some_and(Value::is_string) { SType::String } else { SType::Integer }, enum_values: v, ..Default::default() },
                None => match self.aliases.get(name) {
                    Some(def) if !def.contains("Depends") => self.py_type(def, depth + 1),
                    _ => Schema::default(),
                },
            },
        }
    }
}

/// Field lines (`name: type = default`) and plain assignments of a class body.
#[allow(clippy::type_complexity)]
fn class_body(rest: &str, class_indent: usize) -> (Vec<(String, String, Option<String>)>, Vec<(String, String)>) {
    let mut fields = Vec::new();
    let mut assigns = Vec::new();
    let mut body_indent = None;
    let mut pending = String::new();
    let mut depth = 0i32;
    let mut skip_block: Option<usize> = None;

    for line in rest.lines().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if depth == 0 {
            if indent <= class_indent {
                break;
            }
            let bi = *body_indent.get_or_insert(indent);
            if let Some(si) = skip_block {
                if indent > si {
                    continue;
                }
                skip_block = None;
            }
            if indent != bi {
                continue;
            }
            let t = line.trim();
            if t.starts_with("def ") || t.starts_with("async def ") || t.starts_with("class ") || t.starts_with('@') {
                skip_block = Some(indent);
                continue;
            }
        }
        pending.push_str(line.trim());
        pending.push(' ');
        depth += line.matches(['(', '[', '{']).count() as i32 - line.matches([')', ']', '}']).count() as i32;
        if depth > 0 {
            continue;
        }
        depth = 0;
        let stmt = std::mem::take(&mut pending);
        let stmt = stmt.trim();
        let parts = split_top(stmt, b'=');
        let decl = parts.first().copied().unwrap_or("");
        let default = (parts.len() > 1).then(|| parts[1..].join("="));
        match decl.split_once(':') {
            Some((name, ty)) if is_ident(name.trim()) => {
                let name = name.trim();
                if name != "model_config" && !ty.trim().starts_with("ClassVar") {
                    fields.push((name.to_string(), ty.trim().to_string(), default));
                }
            }
            _ if is_ident(decl.trim()) => {
                if let Some(d) = default {
                    assigns.push((decl.trim().to_string(), d.trim().to_string()));
                }
            }
            _ => {}
        }
    }
    (fields, assigns)
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_') && !s.chars().next().unwrap().is_ascii_digit()
}

/// Import aliases of one file, to resolve `include_router(auth.router)` and friends.
struct Imports {
    /// local name → (module, attribute or "")
    names: HashMap<String, (String, String)>,
    modules: Vec<String>,
}

impl Imports {
    fn of(f: &SourceFile, all: &[&SourceFile]) -> Self {
        let modules: Vec<String> = all.iter().map(|x| x.module()).collect();
        let mut names = HashMap::new();
        let here = f.module();
        for c in FROM_IMPORT.captures_iter(&f.text) {
            let module = absolute_module(&c[1], &here);
            for item in c[2].split(',') {
                let mut it = item.split_whitespace();
                let Some(name) = it.next() else { continue };
                let local = match (it.next(), it.next()) {
                    (Some("as"), Some(a)) => a,
                    _ => name,
                };
                names.insert(local.to_string(), (module.clone(), name.to_string()));
            }
        }
        for c in IMPORT_AS.captures_iter(&f.text) {
            let local = c.get(2).map_or_else(|| c[1].rsplit('.').next().unwrap_or(&c[1]).to_string(), |a| a.as_str().to_string());
            names.insert(local, (c[1].to_string(), String::new()));
        }
        Imports { names, modules }
    }

    /// Finds the module whose dotted name ends with `m` (imports may be
    /// relative to a source root we do not know).
    fn find_module(&self, m: &str) -> Option<String> {
        let m = m.trim_start_matches('.');
        self.modules.iter().find(|x| *x == m || x.ends_with(&format!(".{m}")) || m.ends_with(&format!(".{x}"))).cloned()
    }

    fn resolve(&self, r: &str, here: &str, routers: &HashMap<RouterKey, (String, bool)>) -> Option<RouterKey> {
        let is_router = |k: &RouterKey| routers.contains_key(k);
        if let Some((obj, attr)) = r.rsplit_once('.') {
            // `auth.router`, `routers.auth.router`
            let module = match self.names.get(obj.split('.').next().unwrap_or(obj)) {
                Some((m, a)) if obj.contains('.') => format!("{m}.{a}.{}", obj.split_once('.').map_or("", |x| x.1)),
                Some((m, a)) if !a.is_empty() => format!("{m}.{a}"),
                Some((m, _)) => m.clone(),
                None => obj.to_string(),
            };
            let key = (self.find_module(&module)?, attr.to_string());
            return is_router(&key).then_some(key);
        }
        let local = (here.to_string(), r.to_string());
        if is_router(&local) {
            return Some(local);
        }
        let (m, a) = self.names.get(r)?;
        let key = (self.find_module(m)?, a.clone());
        if is_router(&key) {
            return Some(key);
        }
        // `from app.routers import auth` where `auth` is a module: its `router`.
        let key = (self.find_module(&format!("{m}.{a}"))?, "router".to_string());
        is_router(&key).then_some(key)
    }
}

/// Resolves `.auth` / `..routers.auth` relative to module `here`.
fn absolute_module(m: &str, here: &str) -> String {
    let dots = m.chars().take_while(|c| *c == '.').count();
    if dots == 0 {
        return m.to_string();
    }
    let mut base: Vec<&str> = here.split('.').collect();
    base.pop(); // the current module's own name
    for _ in 1..dots {
        base.pop();
    }
    let rest = &m[dots..];
    if !rest.is_empty() {
        base.push(rest);
    }
    base.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::SourceFile;

    #[test]
    fn routers_models_and_auth() {
        let files = vec![
            SourceFile::new("app/main.py", r#"
from fastapi import FastAPI
from app.routers import auth, users
from .routers.items import router as items_router

app = FastAPI(title="demo")
app.include_router(auth.router, prefix="/api/v1")
app.include_router(users.router, prefix="/api/v1", dependencies=[Depends(get_current_user)])
app.include_router(items_router)

if __name__ == "__main__":
    uvicorn.run("app.main:app", host="0.0.0.0", port=8080)
"#),
            SourceFile::new("app/schemas.py", r#"
from enum import Enum
from typing import Annotated, Literal, Optional
from pydantic import BaseModel, EmailStr, Field, constr

class Channel(str, Enum):
    SMS = "sms"
    EMAIL = "email"

class Base(BaseModel):
    phone: str = Field(..., examples=["+2348012345678"], pattern=r"^\+\d{10,15}$")

class SignupIn(Base):
    """Signup request."""
    email: EmailStr
    password: Annotated[str, Field(min_length=8, max_length=64)]
    full_name: Optional[str] = None
    channel: Channel = Channel.SMS
    plan: Literal["free", "pro"] = "free"

    class Config:
        extra = "forbid"

    def normalized(self) -> str:
        return self.phone

class VerifyIn(BaseModel):
    phone: str
    code: constr(min_length=6, max_length=6)

class TokenOut(BaseModel):
    access_token: str
    token_type: str = "bearer"

CurrentUser = Annotated[dict, Depends(get_current_user)]
"#),
            SourceFile::new("app/routers/auth.py", r#"
from fastapi import APIRouter, Depends, Form
from ..schemas import SignupIn, VerifyIn, TokenOut

router = APIRouter(prefix="/auth", tags=["auth"])

@router.post("/signup", status_code=201)
async def signup(body: SignupIn, db: Session = Depends(get_db)):
    ...

@router.post(
    "/verify",
    response_model=TokenOut,
)
def verify(payload: VerifyIn):
    ...

@router.post("/token")
def token(username: str = Form(...), password: str = Form(...)):
    ...
"#),
            SourceFile::new("app/routers/users.py", r#"
router = APIRouter(prefix="/users")

@router.get("/me")
def me():
    ...

@router.get("/{user_id}")
def get_user(user_id: int, expand: bool = False):
    ...
"#),
            SourceFile::new("app/routers/items.py", r#"
router = APIRouter()

@router.get("/items")
def items(user: CurrentUser, q: str | None = Query(None, max_length=50)):
    ...
"#),
        ];
        assert!(is_fastapi(&[SourceFile::new("m.py", "from fastapi import FastAPI")]));
        assert_eq!(port(&files), Some(8080));
        let (eps, warnings) = scan(&files);
        let labels: Vec<_> = eps.iter().map(|e| format!("{} auth={}", e.label(), e.auth)).collect();
        assert_eq!(
            labels,
            [
                "POST /api/v1/auth/signup auth=false",
                "POST /api/v1/auth/verify auth=false",
                "POST /api/v1/auth/token auth=false",
                "GET /api/v1/users/me auth=true",
                "GET /api/v1/users/{user_id} auth=true",
                "GET /items auth=true",
            ],
            "{warnings:?}"
        );

        let signup = eps[0].body.as_ref().unwrap();
        let names: Vec<_> = signup.properties.iter().map(|f| (f.name.as_str(), f.required)).collect();
        assert_eq!(names, [("phone", true), ("email", true), ("password", true), ("full_name", false), ("channel", false), ("plan", false)]);
        let phone = &signup.field("phone").unwrap().schema;
        assert_eq!(phone.example, Some(Value::from("+2348012345678")));
        assert!(phone.pattern.is_some());
        assert_eq!(signup.field("email").unwrap().schema.format.as_deref(), Some("email"));
        assert_eq!(signup.field("password").unwrap().schema.min_length, Some(8));
        assert_eq!(signup.field("channel").unwrap().schema.enum_values, vec![Value::from("sms"), Value::from("email")]);

        let verify = &eps[1];
        assert_eq!(verify.body.as_ref().unwrap().field("code").unwrap().schema.max_length, Some(6));
        assert_eq!(verify.token_paths, ["access_token"]);

        assert_eq!(eps[2].body_kind, BodyKind::Form);
        assert_eq!(eps[2].body_fields().len(), 2);

        assert_eq!(eps[4].path_params, ["user_id"]);
        assert_eq!(eps[4].query[0].name, "expand");
        assert_eq!(eps[5].query[0].schema.max_length, Some(50));
    }

    #[test]
    fn relative_modules() {
        assert_eq!(absolute_module(".schemas", "app.routers.auth"), "app.routers.schemas");
        assert_eq!(absolute_module("..schemas", "app.routers.auth"), "app.schemas");
        assert_eq!(absolute_module("app.x", "a.b"), "app.x");
    }
}
