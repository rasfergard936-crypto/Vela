use super::types::ByteRange;
use crate::error::CoreError;

#[derive(Debug, Clone, Copy)]
pub(crate) struct TemplateVars<'a> {
    pub representation_id: &'a str,
    pub number: Option<u64>,
    pub bandwidth: Option<u64>,
    pub time: Option<u64>,
}

pub(crate) fn expand_dash_template(template: &str, vars: &TemplateVars<'_>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;

    while let Some(dollar_idx) = rest.find('$') {
        out.push_str(&rest[..dollar_idx]);
        let after_dollar = &rest[dollar_idx + 1..];
        if let Some(after_escaped) = after_dollar.strip_prefix('$') {
            out.push('$');
            rest = after_escaped;
            continue;
        }
        if let Some(close_idx) = after_dollar.find('$') {
            let token = &after_dollar[..close_idx];
            if let Some(expanded) = expand_token(token, vars) {
                out.push_str(&expanded);
                rest = &after_dollar[close_idx + 1..];
                continue;
            }
        }
        out.push('$');
        rest = after_dollar;
    }
    out.push_str(rest);
    out
}

fn expand_token(token: &str, vars: &TemplateVars<'_>) -> Option<String> {
    let (name, fmt_spec) = match token.split_once('%') {
        Some((n, f)) => (n, Some(f)),
        None => (token, None),
    };
    let width = fmt_spec.and_then(parse_printf_width);

    match name {
        "RepresentationID" => Some(vars.representation_id.to_string()),
        "Number" => vars.number.map(|n| format_u64(n, width)),
        "Bandwidth" => vars.bandwidth.map(|b| format_u64(b, width)),
        "Time" => vars.time.map(|t| format_u64(t, width)),
        _ => None,
    }
}

fn parse_printf_width(spec: &str) -> Option<usize> {
    let digits = spec.strip_prefix('0')?.strip_suffix('d')?;
    digits.parse::<usize>().ok().map(|w| w.min(32))
}

fn format_u64(val: u64, width: Option<usize>) -> String {
    match width {
        Some(w) if w > 0 => format!("{val:0>w$}"),
        _ => val.to_string(),
    }
}

pub(crate) fn parse_dash_byte_range(raw: &str) -> Result<ByteRange, CoreError> {
    let (start_s, end_s) = raw
        .trim()
        .split_once('-')
        .ok_or_else(|| CoreError::ManifestParseError(format!("invalid DASH byte range `{raw}`")))?;
    let start = start_s.trim().parse::<u64>().map_err(|_| {
        CoreError::ManifestParseError(format!("invalid DASH byte range start `{raw}`"))
    })?;
    let end = end_s.trim().parse::<u64>().map_err(|_| {
        CoreError::ManifestParseError(format!("invalid DASH byte range end `{raw}`"))
    })?;
    if end < start {
        return Err(CoreError::ManifestParseError(format!(
            "DASH byte range end < start: `{raw}`"
        )));
    }
    Ok(ByteRange {
        offset: start,
        length: end - start + 1,
    })
}
