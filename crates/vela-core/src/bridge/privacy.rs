use url::Url;

const SENSITIVE_EXACT_HOSTS: &[&str] = &[
    "accounts.google.com",
    "mail.google.com",
    "myaccount.google.com",
    "pay.google.com",
    "wallet.google.com",
    "login.microsoftonline.com",
    "login.live.com",
    "account.live.com",
    "appleid.apple.com",
    "icloud.com",
    "proton.me",
    "protonmail.com",
    "tutanota.com",
    "turkiye.gov.tr",
    "paypal.com",
    "stripe.com",
    "iyzico.com",
    "paytr.com",
    "papara.com",
    "wise.com",
    "revolut.com",
    "klarna.com",
    "adyen.com",
    "1password.com",
    "bitwarden.com",
    "lastpass.com",
    "dashlane.com",
    "garantibbva.com.tr",
    "yapikredi.com.tr",
    "akbank.com",
    "isbank.com.tr",
    "ziraatbank.com.tr",
    "vakifbank.com.tr",
    "halkbank.com.tr",
    "denizbank.com",
    "qnbfinansbank.com",
    "enpara.com",
    "teb.com.tr",
    "kuveytturk.com.tr",
    "albaraka.com.tr",
    "bkm.com.tr",
    "chase.com",
    "wellsfargo.com",
    "bankofamerica.com",
    "citibank.com",
    "hsbc.com",
    "barclays.co.uk",
    "auth0.com",
    "okta.com",
    "duosecurity.com",
];

const SENSITIVE_FIRST_LABELS: &[&str] = &[
    "login",
    "signin",
    "sign-in",
    "auth",
    "oauth",
    "sso",
    "account",
    "accounts",
    "mail",
    "webmail",
    "outlook",
    "banking",
    "ebanking",
    "internetbanking",
    "checkout",
    "pay",
    "payment",
    "payments",
    "billing",
    "wallet",
    "identity",
];

const BENIGN_BANK_LABELS: &[&str] = &[
    "softbank",
    "soundbank",
    "foodbank",
    "riverbank",
    "databank",
    "powerbank",
    "bloodbank",
    "seedbank",
    "wordbank",
    "codebank",
];

pub fn is_sensitive_host(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }

    if SENSITIVE_EXACT_HOSTS
        .iter()
        .any(|d| normalized == *d || normalized.ends_with(&format!(".{d}")))
    {
        return true;
    }

    if normalized.ends_with(".gov")
        || normalized.ends_with(".gov.tr")
        || normalized.ends_with(".gov.uk")
        || normalized.ends_with(".mil")
        || normalized.ends_with(".bel.tr")
        || normalized.ends_with(".pol.tr")
    {
        return true;
    }

    if normalized
        .split('.')
        .any(|label| label.contains("bank") && !BENIGN_BANK_LABELS.contains(&label))
        || normalized.contains("webmail")
        || normalized.contains("e-devlet")
    {
        return true;
    }

    let first_label = normalized.split('.').next().unwrap_or("");
    if SENSITIVE_FIRST_LABELS.contains(&first_label) {
        return true;
    }

    normalized
        .split('.')
        .any(|label| label == "outlook" || label == "auth0" || label == "okta")
}

pub fn is_sensitive_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return true;
    };

    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme == "blob" {
        let inner = parsed.path();
        if let Ok(inner_url) = Url::parse(inner) {
            let inner_scheme = inner_url.scheme().to_ascii_lowercase();
            if inner_scheme != "http" && inner_scheme != "https" {
                return true;
            }
            return inner_url.host_str().is_none_or(is_sensitive_host);
        }
        return true;
    }

    if scheme != "http" && scheme != "https" {
        return true;
    }

    parsed.host_str().is_none_or(is_sensitive_host)
}

/// Strips userinfo, query parameters, and fragment from a URL before logging.
pub fn redact_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = Url::parse(trimmed) {
        if parsed.scheme().eq_ignore_ascii_case("blob") {
            let inner = redact_url_for_log(parsed.path());
            return format!("blob:{inner}");
        }
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return parsed.into();
    }
    trimmed.split(['?', '#']).next().unwrap_or("").to_string()
}

/// Redacts query parameters and fragments from any `http://`, `https://`, or `blob:` URLs inside free-form text.
pub fn redact_urls_in_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = find_url_prefix(rest) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ',' | ';')
            })
            .unwrap_or(tail.len());
        out.push_str(&redact_url_for_log(&tail[..end]));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn find_url_prefix(s: &str) -> Option<usize> {
    ["https://", "http://", "blob:https://", "blob:http://"]
        .iter()
        .filter_map(|needle| s.find(needle))
        .min()
}

/// Redacts URL query/fragment/userinfo, authorization/cookie values, and embedded manifest bodies from log text.
pub fn redact_sensitive_log_text(text: &str) -> String {
    let urls_redacted = redact_urls_in_text(text);
    let manifests_redacted = redact_manifest_markers(&urls_redacted);
    redact_header_secrets(&manifests_redacted)
}

fn redact_manifest_markers(text: &str) -> String {
    for marker in ["#EXTM3U", "<MPD", "<?xml"] {
        if let Some(pos) = text.find(marker) {
            let mut out = String::with_capacity(pos + 20);
            out.push_str(&text[..pos]);
            out.push_str("[redacted-manifest]");
            return out;
        }
    }
    text.to_string()
}

fn redact_header_secrets(text: &str) -> String {
    let mut current = text.to_string();
    for needle in [
        "authorization:",
        "set-cookie:",
        "cookie:",
        "bearer ",
        "x-auth-token:",
    ] {
        current = redact_case_insensitive_value(&current, needle);
    }
    current
}

fn redact_case_insensitive_value(text: &str, lower_needle: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.len() != text.len() || !lower.contains(lower_needle) {
        return redact_case_insensitive_unicode(text, lower_needle);
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(lower_needle) {
        let start = cursor + rel;
        let val_start = start + lower_needle.len();
        out.push_str(&text[cursor..val_start]);
        out.push_str("[redacted]");
        let rest = &text[val_start..];
        let trimmed_ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let after_ws = &rest[trimmed_ws..];
        let val_len = if lower_needle == "bearer " {
            after_ws
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']')
                })
                .unwrap_or(after_ws.len())
        } else {
            after_ws
                .find(['\n', '\r', '"', '\''])
                .unwrap_or(after_ws.len())
        };
        cursor = val_start + trimmed_ws + val_len;
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_case_insensitive_unicode(text: &str, lower_needle: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let needle_len = lower_needle.len();
    while !rest.is_empty() {
        if rest.len() >= needle_len
            && rest.is_char_boundary(needle_len)
            && rest[..needle_len].eq_ignore_ascii_case(lower_needle)
        {
            out.push_str(&rest[..needle_len]);
            out.push_str("[redacted]");
            let tail = &rest[needle_len..];
            let trimmed = tail.trim_start_matches([' ', '\t']);
            let val_len = if lower_needle == "bearer " {
                trimmed
                    .find(|c: char| {
                        c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']')
                    })
                    .unwrap_or(trimmed.len())
            } else {
                trimmed
                    .find(['\n', '\r', '"', '\''])
                    .unwrap_or(trimmed.len())
            };
            rest = &trimmed[val_len..];
        } else {
            let Some(ch) = rest.chars().next() else {
                break;
            };
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}
