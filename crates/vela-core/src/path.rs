use std::fmt;
use std::path::{Path, PathBuf};

use crate::error::CoreError;

const MAX_FILENAME_CHARS: usize = 120;
const MAX_STEM_BYTES: usize = 180;
const MAX_SIDECAR_LANG_BYTES: usize = 16;
const MAX_SUFFIX_UNITS: usize = " (9999).".len() + MAX_SIDECAR_LANG_BYTES + "_9999.srt".len();
const FALLBACK_FILENAME: &str = "vela_video";
const RESERVED_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SanitizedFilename(String);

impl SanitizedFilename {
    pub fn from_raw(raw: &str) -> Self {
        let deduped = dedupe_repeated_title_phrases(raw);
        let cleaned = strip_forbidden_chars(&deduped);
        let collapsed = collapse_spaces(&cleaned);
        let trimmed = collapsed.trim_matches([' ', '.']);

        if trimmed.is_empty() {
            return Self(FALLBACK_FILENAME.to_string());
        }

        let prefix = is_windows_reserved_name(trimmed).then_some('_');
        let mut final_name: String = prefix
            .into_iter()
            .chain(trimmed.chars())
            .take(MAX_FILENAME_CHARS)
            .collect();
        final_name.truncate(final_name.floor_char_boundary(MAX_STEM_BYTES.min(final_name.len())));
        final_name.truncate(final_name.trim_end_matches([' ', '.']).len());
        Self(final_name)
    }

    /// Leave room for the path separator, video counter, language, subtitle counter and extension.
    pub fn output_stem(&self, windows_dir_units: Option<usize>) -> Result<&str, CoreError> {
        let Some(dir_units) = windows_dir_units else {
            return Ok(self.as_str());
        };
        let mut budget = 259usize.saturating_sub(dir_units.saturating_add(1 + MAX_SUFFIX_UNITS));
        let mut end = 0;
        for c in self.0.chars() {
            if c.len_utf16() > budget {
                break;
            }
            end += c.len_utf8();
            budget -= c.len_utf16();
        }
        let stem = self.0[..end].trim_end_matches([' ', '.']);
        if stem.is_empty() {
            return Err(CoreError::InvalidPath(
                "Hedef klasörün yolu çok uzun.".into(),
            ));
        }
        if is_windows_reserved_name(stem) {
            return Ok("_");
        }
        Ok(stem)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn sanitize_lang_tag(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_SIDECAR_LANG_BYTES)
        .collect();
    if cleaned.is_empty() {
        "und".to_string()
    } else {
        cleaned.to_ascii_lowercase()
    }
}

impl fmt::Display for SanitizedFilename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeDownloadDir(PathBuf);

impl SafeDownloadDir {
    pub fn parse(path: &Path, forbidden_prefixes: &[&Path]) -> Result<Self, CoreError> {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        let trimmed_path = Path::new(trimmed);
        validate_download_dir_rules(trimmed_path, forbidden_prefixes)?;
        Ok(Self(trimmed_path.to_path_buf()))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

pub fn validate_download_dir_rules(
    path: &Path,
    forbidden_prefixes: &[&Path],
) -> Result<(), CoreError> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidPath(
            "download directory path cannot be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CoreError::InvalidPath(
            "download directory path contains control characters".to_string(),
        ));
    }

    #[cfg(windows)]
    {
        validate_windows_download_dir(trimmed, forbidden_prefixes)
    }
    #[cfg(not(windows))]
    {
        validate_unix_download_dir(trimmed, forbidden_prefixes)
    }
}

#[cfg(windows)]
fn validate_windows_download_dir(
    trimmed: &str,
    forbidden_prefixes: &[&Path],
) -> Result<(), CoreError> {
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err(CoreError::InvalidPath(
            "UNC or extended device paths are not allowed".to_string(),
        ));
    }

    let norm = normalize_windows_path(trimmed);
    if !is_windows_drive_path(&norm) {
        return Err(CoreError::InvalidPath(
            "download directory must be an absolute local drive path".to_string(),
        ));
    }

    if is_drive_root(&norm) {
        return Err(CoreError::InvalidPath(
            "drive root directory cannot be used as download folder".to_string(),
        ));
    }

    validate_path_segments(&norm)?;

    for prefix in forbidden_prefixes {
        let prefix_raw = prefix.to_string_lossy();
        let norm_prefix = normalize_windows_path(prefix_raw.trim());
        if norm_prefix.is_empty() {
            continue;
        }
        if norm == norm_prefix || norm.starts_with(&format!("{norm_prefix}/")) {
            return Err(CoreError::InvalidPath(format!(
                "forbidden system or application directory: {}",
                path.display()
            )));
        }
    }

    Ok(())
}

#[cfg(not(windows))]
const UNIX_SYSTEM_ROOTS: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/root",
    "/run", "/sbin", "/sys", "/usr", "/var",
];

#[cfg(not(windows))]
fn validate_unix_download_dir(
    trimmed: &str,
    forbidden_prefixes: &[&Path],
) -> Result<(), CoreError> {
    if !trimmed.starts_with('/') {
        return Err(CoreError::InvalidPath(
            "download directory must be an absolute path".to_string(),
        ));
    }
    let norm = normalize_unix_path(trimmed);
    if norm == "/" {
        return Err(CoreError::InvalidPath(
            "filesystem root cannot be used as download folder".to_string(),
        ));
    }
    for segment in norm.split('/').filter(|s| !s.is_empty()) {
        if segment == "." || segment == ".." {
            return Err(CoreError::InvalidPath(
                "relative dot segments are not allowed in download directory".to_string(),
            ));
        }
    }
    for root in UNIX_SYSTEM_ROOTS {
        if norm == *root || norm.starts_with(&format!("{root}/")) {
            return Err(CoreError::InvalidPath(format!(
                "system directory cannot be used as download folder: {}",
                trimmed
            )));
        }
    }
    for prefix in forbidden_prefixes {
        let prefix_raw = prefix.to_string_lossy();
        let prefix_trimmed = prefix_raw.trim();
        if !prefix_trimmed.starts_with('/') {
            continue;
        }
        let norm_prefix = normalize_unix_path(prefix_trimmed);
        if norm_prefix == "/" || norm_prefix.is_empty() {
            continue;
        }
        if norm == norm_prefix || norm.starts_with(&format!("{norm_prefix}/")) {
            return Err(CoreError::InvalidPath(format!(
                "forbidden system or application directory: {}",
                prefix.display()
            )));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn normalize_unix_path(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    let trimmed = collapsed.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(windows)]
fn validate_path_segments(norm: &str) -> Result<(), CoreError> {
    // Skip drive prefix "x:/"
    let rest = norm.get(3..).unwrap_or("");
    for segment in rest.split('/').filter(|s| !s.is_empty()) {
        if segment == "." || segment == ".." {
            return Err(CoreError::InvalidPath(
                "relative dot segments are not allowed in download directory".to_string(),
            ));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(CoreError::InvalidPath(format!(
                "trailing dot or space is not allowed in directory segment `{segment}`"
            )));
        }
        if segment
            .chars()
            .any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        {
            return Err(CoreError::InvalidPath(format!(
                "forbidden character in directory segment `{segment}`"
            )));
        }
        if is_windows_reserved_name(segment) {
            return Err(CoreError::InvalidPath(format!(
                "forbidden Windows device name in directory path: `{segment}`"
            )));
        }
    }
    Ok(())
}

fn strip_forbidden_chars(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !is_bidi_or_format_char(*c))
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

fn dedupe_repeated_title_phrases(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_or_format_char(*c))
        .collect();
    // 1) Deduplicate consecutive identical separator-split parts (e.g. "Film | Film").
    let mut parts: Vec<String> = Vec::new();
    for part in stripped.split('|') {
        let t = collapse_spaces(part.trim());
        if t.is_empty() {
            continue;
        }
        if parts
            .last()
            .is_some_and(|prev| prev.to_lowercase() == t.to_lowercase())
        {
            continue;
        }
        parts.push(t);
    }
    let joined = parts.join(" ");
    // 2) Deduplicate repeated trailing word n-grams (2..=8 words, case-insensitive).
    let mut words: Vec<&str> = joined.split_whitespace().collect();
    let max_n = (words.len() / 2).min(8);
    let mut changed = true;
    while changed {
        changed = false;
        let cur_max = (words.len() / 2).min(max_n);
        for n in (2..=cur_max).rev() {
            let tail_start = words.len() - n;
            let prev_start = tail_start - n;
            let matches = (0..n).all(|i| {
                words[prev_start + i].to_lowercase() == words[tail_start + i].to_lowercase()
            });
            if matches {
                words.truncate(tail_start);
                changed = true;
                break;
            }
        }
    }
    words.join(" ")
}

fn collapse_spaces(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim();
    RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

#[cfg(windows)]
fn normalize_windows_path(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        let mapped = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if mapped == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(mapped);
            prev_slash = false;
        }
    }
    let trimmed = collapsed.trim_end_matches('/');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}/")
    } else {
        trimmed.to_string()
    }
}

#[cfg(windows)]
fn is_windows_drive_path(norm: &str) -> bool {
    let bytes = norm.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

#[cfg(windows)]
fn is_drive_root(norm: &str) -> bool {
    let bytes = norm.as_bytes();
    bytes.len() == 3 && is_windows_drive_path(norm)
}
