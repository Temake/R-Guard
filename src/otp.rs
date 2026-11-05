//! Extraction of one-time codes and links from message text.

use std::sync::LazyLock;

use regex::Regex;

/// A 4–8 digit code, or a 3+3 code split by a hyphen ("123-456").
static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:\d{3}-\d{3}|\d{4,8})\b").unwrap());

/// Words that usually sit next to the real code in an OTP message.
static KEYWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:code|otp|pin|passcode|password|token|verification|verify|one[- ]?time|2fa|mfa|login|sign[- ]?in)\b",
    )
    .unwrap()
});

static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s"'<>()\[\]]+"#).unwrap());

static STYLE_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<(?:style|script)[^>]*>.*?</(?:style|script)>").unwrap());
static BLOCK_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>|</(?:p|div|tr|li|h[1-6]|table)>").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t\u{a0}]+").unwrap());

/// Finds the most likely one-time code in `text`.
///
/// Every 4–8 digit number is a candidate; the one closest to a keyword such as
/// "code" or "OTP" wins, so a year in a footer or an order number does not beat
/// the real code. Without any keyword the first candidate is returned.
pub fn extract_otp(text: &str) -> Option<String> {
    let candidates: Vec<_> = CODE.find_iter(text).collect();
    let first = candidates.first()?;
    let keywords: Vec<_> = KEYWORD.find_iter(text).collect();
    if keywords.is_empty() {
        return Some(first.as_str().replace('-', ""));
    }
    let distance = |c: &regex::Match| {
        keywords
            .iter()
            .map(|k| {
                if k.end() <= c.start() {
                    c.start() - k.end()
                } else {
                    k.start().saturating_sub(c.end())
                }
            })
            .min()
            .unwrap_or(usize::MAX)
    };
    // min_by_key keeps the first of equal elements, so ties go to the earlier code.
    let best = candidates.iter().min_by_key(|c| distance(c))?;
    Some(best.as_str().replace('-', ""))
}

/// Applies a caller-supplied pattern. The first capture group is the code if the
/// pattern has one, otherwise the whole match.
pub fn extract_with(pattern: &Regex, text: &str) -> Option<String> {
    let caps = pattern.captures(text)?;
    caps.get(1)
        .or_else(|| caps.get(0))
        .map(|m| m.as_str().to_string())
}

/// All distinct http(s) links in `text`, in order of appearance.
pub fn extract_links(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in LINK.find_iter(text) {
        let link = m
            .as_str()
            .replace("&amp;", "&")
            .trim_end_matches(['.', ',', ';', ':', '!', '?'])
            .to_string();
        if !out.contains(&link) {
            out.push(link);
        }
    }
    out
}

/// Crude HTML to text conversion, good enough to find codes in HTML-only email.
pub fn html_to_text(html: &str) -> String {
    let s = STYLE_SCRIPT.replace_all(html, " ");
    let s = BLOCK_END.replace_all(&s, "\n");
    let s = TAG.replace_all(&s, " ");
    let s = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    s.lines()
        .map(|l| SPACES.replace_all(l, " ").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_code() {
        assert_eq!(extract_otp("Your code is 483920").as_deref(), Some("483920"));
    }

    #[test]
    fn code_before_keyword() {
        assert_eq!(extract_otp("482913 is your Acme code").as_deref(), Some("482913"));
    }

    #[test]
    fn prefers_code_near_keyword_over_year() {
        let t = "Welcome to Acme 2026!\n\nYour verification code is 771234.\n\n© 2026 Acme";
        assert_eq!(extract_otp(t).as_deref(), Some("771234"));
    }

    #[test]
    fn hyphenated_code() {
        assert_eq!(extract_otp("Use code 123-456 to log in").as_deref(), Some("123456"));
    }

    #[test]
    fn ignores_long_numbers() {
        assert_eq!(extract_otp("Call +12015550123 now"), None);
    }

    #[test]
    fn no_code() {
        assert_eq!(extract_otp("Hello there"), None);
    }

    #[test]
    fn custom_pattern() {
        let re = Regex::new(r"token: ([A-Z0-9]{6})").unwrap();
        assert_eq!(extract_with(&re, "your token: AB12CD").as_deref(), Some("AB12CD"));
    }

    #[test]
    fn links_from_html() {
        let h = r#"<a href="https://app.test/verify?t=abc&amp;u=1">Verify</a>. See https://app.test/help."#;
        assert_eq!(
            extract_links(h),
            vec!["https://app.test/verify?t=abc&u=1", "https://app.test/help"]
        );
    }

    #[test]
    fn html_text() {
        let h = "<html><style>p{color:red}</style><p>Your code:&nbsp;<b>5512</b></p></html>";
        assert_eq!(html_to_text(h), "Your code: 5512");
        assert_eq!(extract_otp(&html_to_text(h)).as_deref(), Some("5512"));
    }
}
