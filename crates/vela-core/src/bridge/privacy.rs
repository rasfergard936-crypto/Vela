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
