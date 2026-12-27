const MAX_PHP_HEREDOC_LABEL_BYTES: usize = 256;

const fn is_php_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

const fn is_php_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Matches a PHP heredoc (`<<<EOF`, `<<<"EOF"`) or nowdoc (`<<<'NOW'`) opener at
/// `bytes[pos] == b'<'`, allowing optional horizontal whitespace between `<<<` and the label
/// (capped at 256 bytes) and requiring only optional horizontal whitespace / `\r` until EOL.
pub(super) fn try_open_php_heredoc(
    line: &str,
    pos: usize,
    out: &mut String,
) -> Option<(String, usize)> {
    let bytes = line.as_bytes();
    if !bytes[pos..].starts_with(b"<<<") {
        return None;
    }
    let mut p = pos + 3;
    while bytes.get(p).is_some_and(|&b| matches!(b, b' ' | b'\t')) {
        p += 1;
    }
    let quote = match bytes.get(p).copied()? {
        q @ (b'\'' | b'"') => {
            p += 1;
            Some(q)
        }
        _ => None,
    };
    let label_start = p;
    if !bytes
        .get(label_start)
        .copied()
        .is_some_and(is_php_ident_start)
    {
        return None;
    }
    let mut scan = label_start + 1;
    let limit = (label_start + MAX_PHP_HEREDOC_LABEL_BYTES).min(bytes.len());
    while scan < bytes.len() && is_php_ident_cont(bytes[scan]) {
        if scan >= limit {
            return None;
        }
        scan += 1;
    }
    let label_end = scan;
    let mut after = label_end;
    if let Some(q) = quote {
        if bytes.get(after) != Some(&q) {
            return None;
        }
        after += 1;
    }
    if !bytes[after..]
        .iter()
        .all(|&b| matches!(b, b' ' | b'\t' | b'\r'))
    {
        return None;
    }
    let label = line[label_start..label_end].to_owned();
    out.push_str(&line[pos..]);
    Some((label, bytes.len()))
}

/// Matches a PHP 7.3+ flexible heredoc/nowdoc closing marker at column 0 (preceded by optional
/// spaces/tabs and followed by EOL or any byte outside `[A-Za-z0-9_\x80-\xff]`), resuming normal
/// PHP scanning on the same line immediately after the closing label.
pub(super) fn scan_php_heredoc_close(
    line: &str,
    pos: usize,
    label: &str,
    out: &mut String,
) -> Option<usize> {
    if pos > 0 {
        out.push_str(&line[pos..]);
        return None;
    }
    let bytes = line.as_bytes();
    let ws = bytes
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();
    let rest = &bytes[ws..];
    let label_bytes = label.as_bytes();
    if rest.starts_with(label_bytes)
        && rest
            .get(label_bytes.len())
            .is_none_or(|&b| !is_php_ident_cont(b))
    {
        let end = ws + label_bytes.len();
        out.push_str(&line[..end]);
        Some(end)
    } else {
        out.push_str(line);
        None
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/php_strings.rs"]
mod tests;
