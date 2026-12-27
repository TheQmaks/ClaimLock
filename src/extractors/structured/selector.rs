pub(super) const MAX_SELECTOR_BYTES: usize = 4_096;
pub(super) const MAX_KEY_PATH_SEGMENTS: usize = 256;
pub(super) const MAX_REGEX_PREDICATES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum KeySegment {
    Key(String),
    QuotedKey(String),
    Index(usize),
    PredicateEq { key: String, value: String },
    PredicateRegex(String),
    PredicateKeyRegex { key: String, pattern: String },
}

pub(super) fn parse_key_path(selector: &str) -> Result<Vec<KeySegment>, String> {
    if selector.len() > MAX_SELECTOR_BYTES {
        return Err(format!(
            "selector exceeds maximum of {MAX_SELECTOR_BYTES} bytes"
        ));
    }
    let chars: Vec<char> = selector.chars().collect();
    let mut i = 0;
    let mut segments = Vec::new();
    let mut regex_predicates = 0usize;

    while i < chars.len() {
        match chars[i] {
            '.' => {
                if segments.is_empty() || i + 1 == chars.len() || chars[i + 1] == '.' {
                    return Err(format!("invalid dot in key path '{selector}'"));
                }
                i += 1;
            }
            '[' => {
                if segments.len() >= MAX_KEY_PATH_SEGMENTS {
                    return Err(format!(
                        "key path exceeds maximum of {MAX_KEY_PATH_SEGMENTS} segments"
                    ));
                }
                let seg = parse_bracket_segment(&chars, &mut i, selector)?;
                if matches!(
                    seg,
                    KeySegment::PredicateRegex(_) | KeySegment::PredicateKeyRegex { .. }
                ) {
                    regex_predicates += 1;
                    if regex_predicates > MAX_REGEX_PREDICATES {
                        return Err(format!(
                            "key path exceeds maximum of {MAX_REGEX_PREDICATES} regex predicates"
                        ));
                    }
                }
                segments.push(seg);
            }
            _ => {
                if segments.len() >= MAX_KEY_PATH_SEGMENTS {
                    return Err(format!(
                        "key path exceeds maximum of {MAX_KEY_PATH_SEGMENTS} segments"
                    ));
                }
                let start = i;
                while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                    i += 1;
                }
                let key: String = chars[start..i].iter().collect();
                if key.is_empty() {
                    return Err(format!("empty segment in key path '{selector}'"));
                }
                segments.push(KeySegment::Key(key));
            }
        }
    }

    if segments.is_empty() {
        return Err("selector cannot be empty".to_owned());
    }
    Ok(segments)
}

fn parse_bracket_segment(
    chars: &[char],
    i: &mut usize,
    selector: &str,
) -> Result<KeySegment, String> {
    *i += 1; // skip '['
    if *i >= chars.len() {
        return Err(format!("unclosed '[' in key path '{selector}'"));
    }

    if chars[*i] == '"' || chars[*i] == '\'' {
        let key = parse_quoted_bracket_str(chars, i, selector, false)?;
        if *i >= chars.len() || chars[*i] != ']' {
            return Err(format!("invalid quoted key bracket in '{selector}'"));
        }
        *i += 1;
        return Ok(KeySegment::QuotedKey(key));
    }

    // Scan ahead for '~=', '=', or ']' to distinguish predicates from numeric indices.
    let start = *i;
    let mut scan = start;
    while scan < chars.len() && chars[scan] != ']' && chars[scan] != '=' {
        if chars[scan] == '~' && scan + 1 < chars.len() && chars[scan + 1] == '=' {
            break;
        }
        scan += 1;
    }
    if scan >= chars.len() {
        return Err(format!("unclosed '[' in key path '{selector}'"));
    }

    if chars[scan] == ']' {
        let idx_str: String = chars[start..scan].iter().collect();
        let idx = idx_str
            .parse::<usize>()
            .map_err(|_| format!("invalid array index '{idx_str}' in '{selector}'"))?;
        *i = scan + 1;
        return Ok(KeySegment::Index(idx));
    }

    let key = chars[start..scan]
        .iter()
        .collect::<String>()
        .trim()
        .to_owned();
    if chars[scan] == '~' {
        *i = scan + 2; // skip "~="
        return parse_regex_predicate_segment(chars, i, key, selector);
    }

    // Keyed equality predicate `[key="val"]` or `[key=val]`.
    if key.is_empty() {
        return Err(format!("missing key before '=' in '{selector}'"));
    }
    *i = scan + 1; // skip '='
    parse_eq_predicate_segment(chars, i, key, selector)
}

fn parse_regex_predicate_segment(
    chars: &[char],
    i: &mut usize,
    key: String,
    selector: &str,
) -> Result<KeySegment, String> {
    skip_bracket_ws(chars, i);
    if *i >= chars.len() || (chars[*i] != '"' && chars[*i] != '\'') {
        return Err(format!(
            "regex predicate in '{selector}' requires a quoted pattern"
        ));
    }
    let pattern = parse_quoted_bracket_str(chars, i, selector, true)?;
    if pattern.is_empty() {
        return Err(format!("empty regex predicate in '{selector}'"));
    }
    skip_bracket_ws(chars, i);
    if *i >= chars.len() || chars[*i] != ']' {
        return Err(format!("unclosed regex predicate in '{selector}'"));
    }
    *i += 1;
    Ok(if key.is_empty() {
        KeySegment::PredicateRegex(pattern)
    } else {
        KeySegment::PredicateKeyRegex { key, pattern }
    })
}

fn parse_eq_predicate_segment(
    chars: &[char],
    i: &mut usize,
    key: String,
    selector: &str,
) -> Result<KeySegment, String> {
    skip_bracket_ws(chars, i);
    let value = if *i < chars.len() && (chars[*i] == '"' || chars[*i] == '\'') {
        let v = parse_quoted_bracket_str(chars, i, selector, true)?;
        skip_bracket_ws(chars, i);
        if *i >= chars.len() || chars[*i] != ']' {
            return Err(format!("unclosed predicate bracket in '{selector}'"));
        }
        *i += 1;
        v
    } else {
        let val_start = *i;
        while *i < chars.len() && chars[*i] != ']' {
            *i += 1;
        }
        if *i >= chars.len() {
            return Err(format!("unclosed '[' in key path '{selector}'"));
        }
        let v = chars[val_start..*i]
            .iter()
            .collect::<String>()
            .trim()
            .to_owned();
        if v.is_empty() {
            return Err(format!("empty predicate value in '{selector}'"));
        }
        *i += 1;
        v
    };
    Ok(KeySegment::PredicateEq { key, value })
}

fn skip_bracket_ws(chars: &[char], i: &mut usize) {
    while *i < chars.len() && matches!(chars[*i], ' ' | '\t') {
        *i += 1;
    }
}

/// Parses a single- or double-quoted string inside `[...]`.
/// When `preserve_unknown_escapes` is true (used for predicates/regexes), `\\` and `\<quote>`
/// unescape while `\b`, `\d`, `\.`, etc. keep their leading backslash intact.
fn parse_quoted_bracket_str(
    chars: &[char],
    i: &mut usize,
    selector: &str,
    preserve_unknown_escapes: bool,
) -> Result<String, String> {
    let quote = chars[*i];
    *i += 1;
    let mut out = String::new();
    while *i < chars.len() {
        if chars[*i] == '\\' && *i + 1 < chars.len() {
            let next = chars[*i + 1];
            if preserve_unknown_escapes && next != '\\' && next != quote {
                out.push('\\');
            }
            out.push(next);
            *i += 2;
        } else if chars[*i] == quote {
            *i += 1;
            return Ok(out);
        } else {
            out.push(chars[*i]);
            *i += 1;
        }
    }
    Err(format!("unclosed quoted string in '{selector}'"))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/selector.rs"]
mod tests;
