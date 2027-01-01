//! Small, dependency-free helpers for reading JavaScript, TypeScript and
//! Python source text. Not a parser: just enough to find balanced brackets,
//! skip strings and comments, and split argument lists.

/// Replaces `//` and `/* */` comments with spaces (newlines kept, so offsets
/// and line numbers stay valid). Strings, template literals and regex-free
/// code are handled; `//` inside a string is left alone.
pub fn strip_c_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => i = skip_string(b, i, q),
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    if b[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
                for c in out.iter_mut().take((i + 2).min(b.len())).skip(i) {
                    *c = b' ';
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

/// Replaces `#` comments with spaces, leaving strings alone.
pub fn strip_py_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => i = skip_string(b, i, q),
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

/// Index just past the string starting at `start` (which holds quote `q`).
/// Handles Python triple quotes and backslash escapes.
fn skip_string(b: &[u8], start: usize, q: u8) -> usize {
    let triple = q != b'`' && b.get(start + 1) == Some(&q) && b.get(start + 2) == Some(&q);
    let mut i = start + if triple { 3 } else { 1 };
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            if !triple {
                return i + 1;
            }
            if b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) {
                return i + 3;
            }
        }
        if b[i] == b'\n' && !triple && q != b'`' {
            return i; // unterminated single-line string
        }
        i += 1;
    }
    b.len()
}

/// Index just past the string literal whose opening quote is at `i`.
pub fn matching_quote(s: &str, i: usize) -> usize {
    skip_string(s.as_bytes(), i, s.as_bytes()[i])
}

/// Given the index of an opening `(`, `[` or `{`, returns the index of the
/// matching closer, skipping strings.
pub fn matching(src: &str, open: usize) -> Option<usize> {
    let b = src.as_bytes();
    let (o, c) = match *b.get(open)? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        b'<' => (b'<', b'>'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') if o != b'<' => {
                i = skip_string(b, i, q);
                continue;
            }
            x if x == o => depth += 1,
            x if x == c => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The text between the bracket at `open` and its match (exclusive).
pub fn inside(src: &str, open: usize) -> Option<&str> {
    matching(src, open).map(|close| &src[open + 1..close])
}

/// Splits on `sep` at nesting depth 0 (outside brackets and strings).
pub fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let b = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i = skip_string(b, i, q);
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'<' if sep == b',' && generic_open(b, i) => depth += 1,
            b'>' if sep == b',' && depth > 0 && b.get(i.wrapping_sub(1)) != Some(&b'=') => depth -= 1,
            x if x == sep && depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        parts.push(last);
    }
    parts
}

/// `Array<` / `Record<`: a `<` directly after an identifier character.
fn generic_open(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') && b.get(i + 1).is_some_and(|c| *c != b'=' && *c != b' ')
}

/// Parses a string literal at the start of `s` ('…', "…", `…`, with an
/// optional Python f/r/b prefix). Returns the unescaped contents.
pub fn string_lit(s: &str) -> Option<String> {
    let s = s.trim_start();
    let s = s.strip_prefix(['r', 'f', 'b', 'u']).filter(|r| r.starts_with(['\'', '"'])).unwrap_or(s);
    let q = s.chars().next()?;
    if !matches!(q, '\'' | '"' | '`') {
        return None;
    }
    let end = skip_string(s.as_bytes(), 0, q as u8);
    let triple = s.starts_with(&format!("{q}{q}{q}"));
    let (a, z) = if triple { (3, 3) } else { (1, 1) };
    if end < a + z {
        return None;
    }
    Some(s[a..end - z].replace("\\'", "'").replace("\\\"", "\""))
}

/// 1-based line number of byte offset `idx`.
pub fn line_of(src: &str, idx: usize) -> usize {
    src[..idx.min(src.len())].bytes().filter(|b| *b == b'\n').count() + 1
}

/// Reads an identifier (`[A-Za-z0-9_$]`) starting at `i`.
pub fn ident_at(s: &str, i: usize) -> &str {
    let rest = &s[i..];
    let end = rest
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '$'))
        .map_or(rest.len(), |(j, _)| j);
    &rest[..end]
}

/// Index of the first non-whitespace byte at or after `i`.
pub fn skip_ws(s: &str, mut i: usize) -> usize {
    let b = s.as_bytes();
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Value of `key: <literal>` / `key=<literal>` inside an argument list, for
/// strings, numbers and booleans.
pub fn kwarg(args: &str, key: &str) -> Option<serde_json::Value> {
    for part in split_top(args, b',') {
        let Some((k, v)) = part.split_once([':', '=']) else { continue };
        if k.trim().trim_matches(['\'', '"']) == key {
            return literal(v.trim());
        }
    }
    None
}

/// A JS/Python literal: string, number, true/false/True/False, or a list of those.
pub fn literal(v: &str) -> Option<serde_json::Value> {
    let v = v.trim();
    if let Some(s) = string_lit(v) {
        return Some(serde_json::Value::String(s));
    }
    match v {
        "true" | "True" => return Some(true.into()),
        "false" | "False" => return Some(false.into()),
        _ => {}
    }
    if let Ok(n) = v.replace('_', "").parse::<i64>() {
        return Some(n.into());
    }
    if let Ok(f) = v.parse::<f64>() {
        return serde_json::Number::from_f64(f).map(serde_json::Value::Number);
    }
    if v.starts_with('[') && v.ends_with(']') {
        let items: Vec<_> = split_top(&v[1..v.len() - 1], b',').into_iter().filter_map(literal).collect();
        return Some(serde_json::Value::Array(items));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_but_not_strings() {
        let s = "a = 'http://x' // c\n/* b\n c */ d";
        let out = strip_c_comments(s);
        assert!(out.contains("'http://x'"));
        assert!(!out.contains("// c") && !out.contains("b\n c"));
        assert_eq!(out.lines().count(), s.lines().count());
        assert_eq!(strip_py_comments("x = '#no' # yes").trim_end(), "x = '#no'");
    }

    #[test]
    fn brackets_and_splits() {
        let s = "f(a, g(b, c), 'x,)', [1, 2], { k: (v) })";
        let close = matching(s, 1).unwrap();
        assert_eq!(close, s.len() - 1);
        assert_eq!(split_top(inside(s, 1).unwrap(), b','), vec!["a", "g(b, c)", "'x,)'", "[1, 2]", "{ k: (v) }"]);
        assert_eq!(split_top("a: Map<string, number>, b: string", b','), vec!["a: Map<string, number>", "b: string"]);
    }

    #[test]
    fn literals() {
        assert_eq!(string_lit(r#""a\"b" rest"#).unwrap(), "a\"b");
        assert_eq!(string_lit("f'/users/{id}'").unwrap(), "/users/{id}");
        assert_eq!(kwarg("prefix='/auth', tags=['x']", "prefix").unwrap(), "/auth");
        assert_eq!(kwarg("{ example: 42, min: 1 }".trim_matches(['{', '}']), "example").unwrap(), 42);
        assert_eq!(literal("['a', 'b']").unwrap(), serde_json::json!(["a", "b"]));
        assert_eq!(line_of("a\nb\nc", 4), 3);
    }
}
