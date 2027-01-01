//! NestJS: `@Controller` classes, route decorators, guards, and DTO classes
//! validated with class-validator (plus `@ApiProperty` examples).

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use super::{
    SourceFile,
    model::{Endpoint, Field, SType, Schema, join_paths},
    openapi::token_paths,
    text::{ident_at, inside, kwarg, line_of, literal, matching, skip_ws, split_top, string_lit},
};

static CLASS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)(?:\s*<[^>{]*>)?(?:\s+extends\s+([^{]+?))?(?:\s+implements\s+[^{]+?)?\s*\{").unwrap()
});
static ENUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:export\s+)?(?:const\s+)?enum\s+([A-Za-z_$][\w$]*)\s*\{").unwrap());
static GLOBAL_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"setGlobalPrefix\(\s*['"`]([^'"`]*)['"`]"#).unwrap());
static APP_GUARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"provide:\s*APP_GUARD\s*,\s*useClass:\s*(\w+)").unwrap());
static HTTP: &[(&str, &str)] = &[("Get", "GET"), ("Post", "POST"), ("Put", "PUT"), ("Patch", "PATCH"), ("Delete", "DELETE")];
static PUBLIC: &[&str] = &["Public", "SkipAuth", "AllowAnonymous", "IsPublic", "NoAuth", "Anonymous"];

#[derive(Debug, Clone)]
struct Decorator {
    name: String,
    args: String,
}

#[derive(Debug)]
enum Member {
    Prop { name: String, optional: bool, ty: String, decorators: Vec<Decorator> },
    Method { params: String, ret: String, decorators: Vec<Decorator>, offset: usize },
}

#[derive(Debug)]
struct TsClass {
    extends: Option<String>,
    members: Vec<Member>,
}

/// Classes and enums from every TypeScript file, by name.
pub struct TsIndex {
    classes: HashMap<String, TsClass>,
    enums: HashMap<String, Vec<Value>>,
}

pub fn is_nest(files: &[SourceFile]) -> bool {
    files.iter().any(|f| f.text.contains("@nestjs/") && f.text.contains("@Controller("))
}

pub fn scan(files: &[SourceFile]) -> (Vec<Endpoint>, Vec<String>) {
    let ts: Vec<&SourceFile> = files.iter().filter(|f| f.is_ts_js() && !f.rel.ends_with(".spec.ts") && !f.rel.ends_with(".d.ts")).collect();
    let index = TsIndex::build(&ts);
    let global_prefix = ts.iter().find_map(|f| GLOBAL_PREFIX.captures(&f.text).map(|c| c[1].to_string())).unwrap_or_default();
    let global_guard = ts
        .iter()
        .flat_map(|f| APP_GUARD.captures_iter(&f.text).map(|c| c[1].to_string()).collect::<Vec<_>>())
        .any(|g| is_auth_guard(&g));

    let mut eps = Vec::new();
    let mut warnings = Vec::new();
    for f in &ts {
        let mut from = 0;
        while let Some(pos) = f.text[from..].find("@Controller(").map(|p| p + from) {
            from = pos + 1;
            let open = pos + "@Controller".len();
            let args = inside(&f.text, open).unwrap_or("");
            let prefix = controller_path(args);
            let Some(cm) = CLASS.find_at(&f.text, open) else { continue };
            let class_decos = &f.text[pos..cm.start()];
            let class_guarded = has_auth_guard_text(class_decos);
            let class_public = PUBLIC.iter().any(|p| class_decos.contains(&format!("@{p}(")));
            let body_open = cm.end() - 1;
            let Some(body) = inside(&f.text, body_open) else { continue };

            for m in parse_members(body) {
                let Member::Method { params, ret, decorators, offset } = m else { continue };
                let Some((method, route)) = decorators.iter().find_map(|d| {
                    HTTP.iter().find(|(n, _)| *n == d.name).map(|(_, m)| (*m, controller_path(&d.args)))
                }) else {
                    continue;
                };
                let path = join_paths(&[&global_prefix, &prefix, &route]);
                let line = line_of(&f.text, body_open + 1 + offset);
                let mut ep = Endpoint::new(method, &path, format!("{}:{line}", f.rel));

                let public = class_public || decorators.iter().any(|d| PUBLIC.contains(&d.name.as_str()));
                let guarded = decorators.iter().any(|d| d.name == "UseGuards" && has_auth_guard_args(&d.args));
                ep.auth = !public && (guarded || class_guarded || global_guard);

                for p in split_top(&params, b',') {
                    apply_param(&index, p, &mut ep);
                }
                if let Some(cls) = return_class(&ret) {
                    let s = index.class_schema(&cls, 0);
                    token_paths(&s, "", &mut ep.token_paths);
                }
                eps.push(ep);
            }
        }
    }
    if eps.is_empty() {
        warnings.push("NestJS detected but no @Controller routes were found".into());
    }
    (eps, warnings)
}

fn controller_path(args: &str) -> String {
    let args = args.trim();
    if let Some(s) = string_lit(args) {
        return s;
    }
    if args.starts_with('[') {
        return literal(args).and_then(|v| v.get(0).and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
    }
    if args.starts_with('{') {
        return kwarg(&args[1..args.len().saturating_sub(1)], "path").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    }
    String::new()
}

fn is_auth_guard(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !n.contains("throttl") && (n.contains("auth") || n.contains("jwt") || n.contains("session") || n.contains("role") || n.contains("passport") || n.contains("login"))
}

fn has_auth_guard_args(args: &str) -> bool {
    split_top(args, b',').iter().any(|g| is_auth_guard(g))
}

fn has_auth_guard_text(decos: &str) -> bool {
    let mut from = 0;
    while let Some(p) = decos[from..].find("@UseGuards(").map(|p| p + from) {
        let open = p + "@UseGuards".len();
        if inside(decos, open).is_some_and(has_auth_guard_args) {
            return true;
        }
        from = open;
    }
    false
}

/// `Promise<AuthResponse>` / `AuthResponse` / `Observable<X>` → class name.
fn return_class(ret: &str) -> Option<String> {
    let mut t = ret.trim();
    for wrap in ["Promise<", "Observable<"] {
        if let Some(inner) = t.strip_prefix(wrap) {
            t = inner.strip_suffix('>').unwrap_or(inner).trim();
        }
    }
    let name = ident_at(t, 0);
    (!name.is_empty() && name.len() == t.len() && name.chars().next().is_some_and(char::is_uppercase)).then(|| name.to_string())
}

/// One handler parameter: `@Body() dto: SignupDto`, `@Query('page') page: number`, ...
fn apply_param(index: &TsIndex, p: &str, ep: &mut Endpoint) {
    let (decos, rest) = take_decorators(p);
    let Some(d) = decos.first() else { return };
    let (_, ty) = rest.split_once(':').unwrap_or((rest, ""));
    let ty = ty.split('=').next().unwrap_or("").trim();
    let key = string_lit(&d.args);
    match (d.name.as_str(), key) {
        ("Body", None) => {
            let s = index.ts_type(ty, 0);
            ep.body = Some(if s.ty == SType::Object { s } else { Schema::object(Vec::new()) });
        }
        ("Body", Some(k)) => {
            let field = Field::new(k, true, index.ts_type(ty, 0));
            ep.body.get_or_insert_with(|| Schema::object(Vec::new())).properties.push(field);
        }
        ("Query", None) => ep.query.extend(index.ts_type(ty, 0).properties),
        ("Query", Some(k)) => ep.query.push(Field::new(k, false, index.ts_type(ty, 0))),
        _ => {}
    }
}

/// Leading `@Name(args)` decorators of a declaration, and the rest.
fn take_decorators(s: &str) -> (Vec<Decorator>, &str) {
    let mut decos = Vec::new();
    let mut i = skip_ws(s, 0);
    while s[i..].starts_with('@') {
        let name = ident_at(s, i + 1);
        let mut j = i + 1 + name.len();
        let mut args = String::new();
        let k = skip_ws(s, j);
        if s[k..].starts_with('(') {
            let close = matching(s, k).unwrap_or(s.len() - 1);
            args = s[k + 1..close].to_string();
            j = close + 1;
        }
        decos.push(Decorator { name: name.to_string(), args });
        i = skip_ws(s, j);
    }
    (decos, &s[i..])
}

/// Splits a class body into properties and methods.
fn parse_members(body: &str) -> Vec<Member> {
    let b = body.as_bytes();
    let mut out = Vec::new();
    let mut decorators = Vec::new();
    let mut i = 0;
    while i < b.len() {
        i = skip_ws(body, i);
        if i >= b.len() {
            break;
        }
        if b[i] == b';' || b[i] == b',' {
            i += 1;
            continue;
        }
        if b[i] == b'@' {
            let name = ident_at(body, i + 1).to_string();
            let mut j = i + 1 + name.len();
            let mut args = String::new();
            let k = skip_ws(body, j);
            if body[k..].starts_with('(') {
                let close = matching(body, k).unwrap_or(b.len() - 1);
                args = body[k + 1..close].to_string();
                j = close + 1;
            }
            decorators.push(Decorator { name, args });
            i = j;
            continue;
        }

        // A member: read to the end of the declaration.
        let start = i;
        let mut depth = 0i32;
        let mut j = i;
        let mut paren_at = None;
        let mut colon_at = None;
        while j < b.len() {
            match b[j] {
                b'\'' | b'"' | b'`' => {
                    j = super::text::matching_quote(body, j);
                    continue;
                }
                b'(' if depth == 0 && paren_at.is_none() && colon_at.is_none() => {
                    paren_at = Some(j);
                    j = matching(body, j).unwrap_or(b.len() - 1) + 1;
                    continue;
                }
                b'{' if depth == 0 && paren_at.is_some() => break,
                b'(' | b'[' | b'{' | b'<' => depth += 1,
                b')' | b']' | b'}' | b'>' => depth -= 1,
                b':' if depth == 0 && colon_at.is_none() => colon_at = Some(j),
                b'=' if depth == 0 && b.get(j + 1) == Some(&b'>') => j += 1,
                b';' if depth == 0 => break,
                b'\n' if depth == 0 && paren_at.is_none() && (colon_at.is_some() || body[start..j].contains('=')) => break,
                _ => {}
            }
            j += 1;
        }
        let decl = &body[start..j.min(b.len())];
        let decos = std::mem::take(&mut decorators);

        if let Some(p) = paren_at {
            // Method (or constructor/getter): skip its body.
            let close = matching(body, p).unwrap_or(p);
            let params = body[p + 1..close].to_string();
            let ret = body[close + 1..j.min(b.len())].trim().trim_start_matches(':').trim().to_string();
            out.push(Member::Method { params, ret, decorators: decos, offset: start });
            if j < b.len() && b[j] == b'{' {
                i = matching(body, j).map_or(b.len(), |c| c + 1);
            } else {
                i = j + 1;
            }
            continue;
        }

        let decl = decl.trim().trim_end_matches(';');
        let mut words = decl;
        for m in ["public ", "private ", "protected ", "readonly ", "static ", "declare ", "override ", "abstract "] {
            while let Some(r) = words.trim_start().strip_prefix(m) {
                words = r;
            }
        }
        let words = words.trim();
        let name = ident_at(words, 0).to_string();
        if !name.is_empty() {
            let after = &words[name.len()..];
            let optional = after.trim_start().starts_with('?');
            let ty = after.split_once(':').map(|(_, t)| t.split('=').next().unwrap_or("").trim().to_string()).unwrap_or_default();
            out.push(Member::Prop { name, optional, ty, decorators: decos });
        }
        i = j + 1;
    }
    out
}

impl TsIndex {
    fn build(files: &[&SourceFile]) -> Self {
        let mut classes = HashMap::new();
        let mut enums = HashMap::new();
        for f in files {
            for c in CLASS.captures_iter(&f.text) {
                let m = c.get(0).unwrap();
                let Some(body) = inside(&f.text, m.end() - 1) else { continue };
                classes.insert(c[1].to_string(), TsClass { extends: c.get(2).map(|e| e.as_str().trim().to_string()), members: parse_members(body) });
            }
            for c in ENUM.captures_iter(&f.text) {
                let m = c.get(0).unwrap();
                let Some(body) = inside(&f.text, m.end() - 1) else { continue };
                let mut values = Vec::new();
                for (n, item) in split_top(body, b',').into_iter().enumerate() {
                    match item.split_once('=') {
                        Some((_, v)) => values.extend(literal(v)),
                        None if !item.is_empty() => values.push(Value::from(n)),
                        None => {}
                    }
                }
                enums.insert(c[1].to_string(), values);
            }
        }
        TsIndex { classes, enums }
    }

    /// The fields of a DTO class, including inherited and mapped-type ones.
    fn class_schema(&self, name: &str, depth: usize) -> Schema {
        let Some(cls) = self.classes.get(name).filter(|_| depth < 6) else { return Schema::of(SType::Object) };
        let mut fields: Vec<Field> = match &cls.extends {
            Some(e) => self.mapped(e.trim(), depth + 1),
            None => Vec::new(),
        };
        for m in &cls.members {
            let Member::Prop { name, optional, ty, decorators } = m else { continue };
            let field = self.prop_field(name, *optional, ty, decorators, depth);
            fields.retain(|f| f.name != field.name);
            fields.push(field);
        }
        Schema::object(fields)
    }

    /// `PartialType(X)`, `PickType(X, ['a'])`, `OmitType(...)`, `IntersectionType(A, B)`, `X`.
    fn mapped(&self, expr: &str, depth: usize) -> Vec<Field> {
        let name = ident_at(expr, 0);
        let rest = expr[name.len()..].trim();
        let args: Vec<&str> = if rest.starts_with('(') { inside(rest, 0).map(|a| split_top(a, b',')).unwrap_or_default() } else { Vec::new() };
        let base = |i: usize| args.get(i).map(|a| self.mapped(a, depth + 1)).unwrap_or_default();
        let names = |i: usize| -> Vec<String> {
            args.get(i)
                .map(|a| a.trim_end_matches("as const").trim())
                .and_then(literal)
                .and_then(|v| v.as_array().cloned())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        match name {
            "PartialType" => base(0).into_iter().map(|mut f| { f.required = false; f }).collect(),
            "PickType" => { let keep = names(1); base(0).into_iter().filter(|f| keep.contains(&f.name)).collect() }
            "OmitType" => { let drop = names(1); base(0).into_iter().filter(|f| !drop.contains(&f.name)).collect() }
            "IntersectionType" => (0..args.len()).flat_map(base).collect(),
            _ => self.class_schema(name, depth).properties,
        }
    }

    fn prop_field(&self, name: &str, optional: bool, ty: &str, decorators: &[Decorator], depth: usize) -> Field {
        let mut s = self.ts_type(ty, depth + 1);
        let mut required = !optional;
        for d in decorators {
            let a = d.args.as_str();
            let num = |i: usize| split_top(a, b',').get(i).and_then(|x| x.trim().parse::<f64>().ok());
            match d.name.as_str() {
                "IsOptional" | "ApiPropertyOptional" | "ApiHideProperty" => required = false,
                "IsEmail" => { s.ty = SType::String; s.format = Some("email".into()) }
                "IsPhoneNumber" | "IsMobilePhone" => { s.ty = SType::String; s.format = Some("phone".into()) }
                "IsString" | "IsNotEmpty" | "IsAlpha" | "IsAlphanumeric" | "IsLowercase" | "IsUppercase" if s.ty == SType::Any => s.ty = SType::String,
                "IsNumberString" | "IsNumeric" => { s.ty = SType::String; s.pattern.get_or_insert_with(|| r"^\d+$".into()); }
                "IsInt" => s.ty = SType::Integer,
                "IsNumber" | "IsDecimal" => if s.ty != SType::Integer { s.ty = SType::Number },
                "IsPositive" => { s.minimum.get_or_insert(1.0); }
                "IsBoolean" => s.ty = SType::Boolean,
                "IsUUID" => { s.ty = SType::String; s.format = Some("uuid".into()) }
                "IsDateString" | "IsISO8601" | "IsDate" => { s.ty = SType::String; s.format = Some("date-time".into()) }
                "IsUrl" | "IsURL" => { s.ty = SType::String; s.format = Some("uri".into()) }
                "IsStrongPassword" => { s.ty = SType::String; s.format = Some("password".into()) }
                "IsEnum" => {
                    let e = split_top(a, b',').first().map(|x| x.trim().to_string()).unwrap_or_default();
                    if let Some(v) = self.enums.get(&e) { s.enum_values = v.clone(); s.ty = SType::String; }
                }
                "IsIn" => if let Some(Value::Array(v)) = split_top(a, b',').first().and_then(|x| literal(x)) { s.enum_values = v },
                "MinLength" => s.min_length = num(0).map(|n| n as u64),
                "MaxLength" => s.max_length = num(0).map(|n| n as u64),
                "Length" => { s.min_length = num(0).map(|n| n as u64); s.max_length = num(1).map(|n| n as u64).or(s.max_length) }
                "Min" => s.minimum = num(0),
                "Max" => s.maximum = num(0),
                "Matches" => {
                    let raw = split_top(a, b',').first().map(|x| x.trim().to_string()).unwrap_or_default();
                    s.pattern = match (raw.find('/'), raw.rfind('/')) {
                        (Some(i), Some(j)) if j > i => Some(raw[i + 1..j].to_string()),
                        _ => string_lit(&raw),
                    };
                }
                "IsArray" if s.ty != SType::Array => {
                    let item = std::mem::take(&mut s);
                    s = Schema { ty: SType::Array, items: Some(Box::new(item)), ..Default::default() };
                }
                "ApiProperty" => {
                    let inner = a.trim().trim_start_matches('{').trim_end_matches('}');
                    if let Some(ex) = kwarg(inner, "example") { s.example = Some(ex) }
                    if kwarg(inner, "required") == Some(Value::Bool(false)) { required = false }
                    if let Some(f) = kwarg(inner, "format").and_then(|v| v.as_str().map(str::to_string)) { s.format.get_or_insert(f); }
                }
                _ => {}
            }
        }
        Field::new(name, required, s)
    }

    /// TypeScript type text → schema.
    fn ts_type(&self, ty: &str, depth: usize) -> Schema {
        let parts: Vec<&str> = split_top(ty, b'|').into_iter().filter(|p| !matches!(*p, "null" | "undefined")).collect();
        if parts.len() > 1 {
            let lits: Vec<Value> = parts.iter().filter_map(|p| literal(p)).collect();
            if lits.len() == parts.len() {
                return Schema { ty: if lits[0].is_string() { SType::String } else { SType::Number }, enum_values: lits, ..Default::default() };
            }
        }
        let t = parts.first().copied().unwrap_or("").trim();
        if let Some(inner) = t.strip_suffix("[]") {
            return Schema { ty: SType::Array, items: Some(Box::new(self.ts_type(inner, depth))), ..Default::default() };
        }
        if let Some(inner) = t.strip_prefix("Array<").and_then(|r| r.strip_suffix('>')) {
            return Schema { ty: SType::Array, items: Some(Box::new(self.ts_type(inner, depth))), ..Default::default() };
        }
        if let Some(v) = literal(t) {
            return Schema { ty: if v.is_string() { SType::String } else { SType::Any }, enum_values: vec![v], ..Default::default() };
        }
        match t {
            "string" => Schema::of(SType::String),
            "number" | "bigint" => Schema::of(SType::Number),
            "boolean" => Schema::of(SType::Boolean),
            "Date" => Schema { ty: SType::String, format: Some("date-time".into()), ..Default::default() },
            "" | "any" | "unknown" => Schema::default(),
            _ if t.starts_with("Record<") || t == "object" || t.starts_with('{') => Schema::of(SType::Object),
            name if self.enums.contains_key(name) => {
                let v = self.enums[name].clone();
                Schema { ty: if v.first().is_some_and(Value::is_string) { SType::String } else { SType::Number }, enum_values: v, ..Default::default() }
            }
            name if self.classes.contains_key(name) && depth < 6 => self.class_schema(name, depth + 1),
            _ => Schema::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::SourceFile;

    fn file(rel: &str, text: &str) -> SourceFile {
        SourceFile::new(rel, text)
    }

    #[test]
    fn controller_dto_guards() {
        let files = vec![
            file("src/main.ts", "async function bootstrap() { const app = await NestFactory.create(AppModule); app.setGlobalPrefix('api'); await app.listen(process.env.PORT ?? 3000); }"),
            file("src/auth/dto.ts", r#"
import { IsEmail, IsPhoneNumber, IsString, Length, MinLength, IsOptional, IsEnum } from 'class-validator';
export enum Role { User = 'user', Admin = 'admin' }
export class SignupDto {
  @ApiProperty({ example: '+2348012345678' })
  @IsPhoneNumber()
  phone: string;

  @IsEmail()
  email: string

  @IsString() @MinLength(8)
  password: string;

  @IsOptional() @IsEnum(Role)
  role?: Role;
}
export class VerifyOtpDto extends PickType(SignupDto, ['phone'] as const) {
  @Length(6, 6)
  code: string;
}
export class TokenDto { accessToken: string; refreshToken: string; }
"#),
            file("src/auth/auth.controller.ts", r#"
@ApiTags('auth')
@Controller('auth')
export class AuthController {
  constructor(private readonly auth: AuthService) {}

  @Post('signup')
  @HttpCode(201)
  signup(@Body() dto: SignupDto) {
    return this.auth.signup(dto);
  }

  @Post('verify-otp')
  async verify(@Body() dto: VerifyOtpDto): Promise<TokenDto> {
    return this.auth.verify(dto);
  }

  @UseGuards(JwtAuthGuard)
  @Get('me')
  me(@Req() req) { return req.user; }

  @Get(':id')
  find(@Param('id') id: string, @Query('expand') expand?: boolean) {}
}
"#),
        ];
        assert!(is_nest(&[file("a.ts", "import { Controller } from '@nestjs/common'; @Controller('x') class A {}")]));
        let (eps, _) = scan(&files);
        let labels: Vec<_> = eps.iter().map(|e| e.label()).collect();
        assert_eq!(labels, ["POST /api/auth/signup", "POST /api/auth/verify-otp", "GET /api/auth/me", "GET /api/auth/{id}"]);

        let signup = &eps[0];
        let b = signup.body.as_ref().unwrap();
        assert_eq!(b.properties.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["phone", "email", "password", "role"]);
        assert_eq!(b.field("phone").unwrap().schema.format.as_deref(), Some("phone"));
        assert_eq!(b.field("phone").unwrap().schema.example, Some(Value::from("+2348012345678")));
        assert_eq!(b.field("password").unwrap().schema.min_length, Some(8));
        assert!(!b.field("role").unwrap().required);
        assert_eq!(b.field("role").unwrap().schema.enum_values.len(), 2);
        assert!(!signup.auth);

        let verify = &eps[1];
        let names: Vec<_> = verify.body_fields().iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["phone", "code"]);
        assert_eq!(verify.body.as_ref().unwrap().field("code").unwrap().schema.max_length, Some(6));
        assert_eq!(verify.token_paths, ["accessToken"]);

        assert!(eps[2].auth);
        assert_eq!(eps[3].query[0].name, "expand");
        assert!(eps[0].source.starts_with("src/auth/auth.controller.ts:"));
    }

    #[test]
    fn global_guard_and_public() {
        let files = vec![
            file("src/app.module.ts", "providers: [{ provide: APP_GUARD, useClass: JwtAuthGuard }]"),
            file("src/u.controller.ts", "@Controller({ path: 'users' }) export class U { @Public() @Post() create(@Body('email') email: string) {} @Get('me') me() {} }"),
        ];
        let (eps, _) = scan(&files);
        assert!(!eps[0].auth && eps[1].auth);
        assert_eq!(eps[0].path, "/users");
        assert_eq!(eps[0].body_fields()[0].name, "email");
    }
}
