use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use url::Url;

use crate::error::CoreError;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl FromStr for Origin {
    type Err = CoreError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(SafeHttpUrl::parse(raw)?.origin())
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        write!(f, "{}://{}:{}/", self.scheme, host, self.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeHttpUrl {
    parsed: Url,
    origin: Origin,
}

impl SafeHttpUrl {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        validate_raw_reference(trimmed)?;

        let parsed = Url::parse(trimmed).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
        Self::from_parsed(parsed)
    }

    pub fn resolve(&self, reference: &str) -> Result<Self, CoreError> {
        let trimmed = reference.trim();
        validate_raw_reference(trimmed)?;

        if let Some((scheme, _)) = trimmed.split_once(':') {
            if !trimmed.starts_with('/')
                && !trimmed.starts_with('.')
                && !scheme.eq_ignore_ascii_case("http")
                && !scheme.eq_ignore_ascii_case("https")
                && is_valid_scheme_prefix(scheme)
            {
                return Err(CoreError::UnsafeScheme(scheme.to_ascii_lowercase()));
            }
        }

        let joined = self
            .parsed
            .join(trimmed)
            .map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
        Self::from_parsed(joined)
    }

    fn from_parsed(parsed: Url) -> Result<Self, CoreError> {
        let scheme = parsed.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(CoreError::UnsafeScheme(scheme));
        }

        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or(CoreError::MissingHost)?
            .to_ascii_lowercase();

        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| CoreError::InvalidUrl("unknown port".to_string()))?;

        Ok(Self {
            origin: Origin { scheme, host, port },
            parsed,
        })
    }

    pub fn as_str(&self) -> &str {
        self.parsed.as_str()
    }

    pub fn scheme(&self) -> &str {
        &self.origin.scheme
    }

    pub fn host(&self) -> &str {
        &self.origin.host
    }

    pub fn path(&self) -> &str {
        self.parsed.path()
    }

    pub fn port(&self) -> u16 {
        self.origin.port
    }

    pub fn origin(&self) -> Origin {
        self.origin.clone()
    }
}

impl fmt::Display for SafeHttpUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for SafeHttpUrl {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SafeHttpUrl {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedHeaders {
    allowed_origin: Origin,
    sensitive: Vec<(String, String)>,
    public: Vec<(String, String)>,
}

impl ScopedHeaders {
    pub fn new(allowed_origin: Origin) -> Self {
        Self {
            allowed_origin,
            sensitive: Vec::new(),
            public: Vec::new(),
        }
    }

    pub fn with_sensitive(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.sensitive.push((name.into(), value.into()));
        self
    }

    pub fn with_public(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.public.push((name.into(), value.into()));
        self
    }

    pub fn headers_for(&self, target: &SafeHttpUrl) -> Vec<(String, String)> {
        let mut out = self.public.clone();
        if target.origin == self.allowed_origin {
            out.extend(self.sensitive.iter().cloned());
        }
        out
    }

    pub fn is_same_origin(&self, target: &SafeHttpUrl) -> bool {
        target.origin == self.allowed_origin
    }

    pub fn all_pairs(&self) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(self.public.len() + self.sensitive.len());
        out.extend(self.public.iter().cloned());
        out.extend(self.sensitive.iter().cloned());
        out
    }
}

fn validate_raw_reference(raw: &str) -> Result<(), CoreError> {
    if raw.is_empty() {
        return Err(CoreError::InvalidUrl("empty URL".to_string()));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(CoreError::ForbiddenControlChar);
    }
    if raw.starts_with(r"\\") {
        return Err(CoreError::UnsafeScheme("unc".to_string()));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let next = bytes.get(2).copied();
        if next == Some(b'\\') || next == Some(b'/') {
            return Err(CoreError::UnsafeScheme("windows-drive".to_string()));
        }
    }
    Ok(())
}

fn is_valid_scheme_prefix(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}
