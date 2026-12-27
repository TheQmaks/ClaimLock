use super::multiline_scan::ActiveMultiline;

#[derive(Debug)]
pub(super) struct YamlScanState {
    flow_depth: usize,
    pending_parent_indent: Option<isize>,
    plain_scalar_parent_indent: Option<isize>,
    flow_in_plain_scalar: bool,
    after_json_like_close: bool,
    at_doc_start: bool,
}

impl Default for YamlScanState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum YamlLineNodeState {
    AtNodeStart,
    InPlainScalar,
    NonPlain,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct YamlLineCtx {
    state: YamlLineNodeState,
}

impl YamlLineCtx {
    pub(super) const fn at_node_start_ctx() -> Self {
        Self {
            state: YamlLineNodeState::AtNodeStart,
        }
    }

    pub(super) const fn at_node_start(self) -> bool {
        matches!(self.state, YamlLineNodeState::AtNodeStart)
    }

    pub(super) const fn is_in_plain_scalar(self) -> bool {
        matches!(self.state, YamlLineNodeState::InPlainScalar)
    }

    pub(super) const fn mark_non_plain(&mut self) {
        self.state = YamlLineNodeState::NonPlain;
    }
}

impl YamlScanState {
    pub(super) const fn new() -> Self {
        Self {
            flow_depth: 0,
            pending_parent_indent: None,
            plain_scalar_parent_indent: None,
            flow_in_plain_scalar: false,
            after_json_like_close: false,
            at_doc_start: true,
        }
    }

    pub(super) const fn clear_pending(&mut self) {
        self.pending_parent_indent = None;
        self.plain_scalar_parent_indent = None;
    }

    pub(super) const fn mark_json_like_close(&mut self) {
        self.after_json_like_close = true;
    }

    pub(super) const fn clear_json_like_close(&mut self) {
        self.after_json_like_close = false;
    }

    pub(super) fn begin_line(&mut self, line: &str, started_in_multiline: bool) -> YamlLineCtx {
        if started_in_multiline {
            return YamlLineCtx {
                state: YamlLineNodeState::NonPlain,
            };
        }
        if self.flow_depth > 0 {
            let state = if self.flow_in_plain_scalar {
                YamlLineNodeState::InPlainScalar
            } else {
                YamlLineNodeState::AtNodeStart
            };
            return YamlLineCtx { state };
        }
        let bytes = line.as_bytes();
        if is_yaml_doc_marker_prefix(bytes) {
            self.plain_scalar_parent_indent = None;
            return YamlLineCtx::at_node_start_ctx();
        }
        if let Some(parent) = self.plain_scalar_parent_indent {
            if bytes.iter().all(|&b| is_ws(b)) {
                return YamlLineCtx::at_node_start_ctx();
            }
            let leading = bytes.iter().take_while(|&&b| b == b' ').count();
            if isize::try_from(leading).unwrap_or(isize::MAX) > parent {
                return YamlLineCtx {
                    state: YamlLineNodeState::InPlainScalar,
                };
            }
            self.plain_scalar_parent_indent = None;
        }
        YamlLineCtx::at_node_start_ctx()
    }

    pub(super) fn try_consume_doc_marker_prefix(
        &mut self,
        line: &str,
        code_outside: &mut String,
    ) -> Option<usize> {
        if !is_yaml_doc_marker_prefix(line.as_bytes()) {
            return None;
        }
        self.flow_depth = 0;
        self.pending_parent_indent = None;
        self.plain_scalar_parent_indent = None;
        self.flow_in_plain_scalar = false;
        self.after_json_like_close = false;
        self.at_doc_start = true;
        code_outside.push_str(&line[..3]);
        Some(3)
    }

    pub(super) fn step_non_quote_byte(
        &mut self,
        line: &str,
        pos: usize,
        ctx: &mut YamlLineCtx,
        code_outside: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if matches!(b, b' ' | b'\t') {
            code_outside.push(char::from(b));
            return pos + 1;
        }
        if ctx.at_node_start() {
            return self.step_at_node_start(line, pos, ctx, code_outside);
        }
        if b == b':'
            && is_yaml_mapping_colon(bytes, pos, self.flow_depth > 0, self.after_json_like_close)
        {
            code_outside.push(':');
            ctx.state = YamlLineNodeState::AtNodeStart;
            self.after_json_like_close = false;
            return pos + 1;
        }
        if self.flow_depth > 0 && b == b',' {
            code_outside.push(',');
            ctx.state = YamlLineNodeState::AtNodeStart;
            self.after_json_like_close = false;
            return pos + 1;
        }
        if self.flow_depth > 0 && matches!(b, b']' | b'}') {
            self.flow_depth -= 1;
            ctx.state = YamlLineNodeState::NonPlain;
            self.after_json_like_close = true;
            code_outside.push(char::from(b));
            return pos + 1;
        }
        self.after_json_like_close = false;
        let ch = line[pos..].chars().next().unwrap_or(' ');
        code_outside.push(ch);
        pos + ch.len_utf8()
    }

    fn step_at_node_start(
        &mut self,
        line: &str,
        pos: usize,
        ctx: &mut YamlLineCtx,
        code_outside: &mut String,
    ) -> usize {
        let bytes = line.as_bytes();
        let b = bytes[pos];
        if matches!(b, b'[' | b'{') {
            self.flow_depth += 1;
            self.pending_parent_indent = None;
            self.plain_scalar_parent_indent = None;
            self.after_json_like_close = false;
            code_outside.push(char::from(b));
            return pos + 1;
        }
        if matches!(b, b']' | b'}') {
            self.flow_depth = self.flow_depth.saturating_sub(1);
            ctx.state = YamlLineNodeState::NonPlain;
            self.after_json_like_close = true;
            code_outside.push(char::from(b));
            return pos + 1;
        }
        if self.flow_depth > 0 && b == b',' {
            self.after_json_like_close = false;
            code_outside.push(',');
            return pos + 1;
        }
        if is_yaml_indicator_at_start(bytes, pos, self.flow_depth > 0, self.after_json_like_close) {
            self.after_json_like_close = false;
            code_outside.push(char::from(b));
            return pos + 1;
        }
        if b == b'!' || (b == b'&' && bytes.get(pos + 1).is_some_and(|&n| !is_ws(n))) {
            let end = scan_yaml_property_token_end(bytes, pos, self.flow_depth > 0);
            self.after_json_like_close = false;
            code_outside.push_str(&line[pos..end]);
            return end;
        }
        ctx.state = YamlLineNodeState::InPlainScalar;
        self.after_json_like_close = false;
        let ch = line[pos..].chars().next().unwrap_or(' ');
        code_outside.push(ch);
        pos + ch.len_utf8()
    }

    pub(super) fn finish_line(
        &mut self,
        non_comment: &str,
        started_in_multiline: bool,
        line_ctx: YamlLineCtx,
        saw_comment: bool,
    ) -> Option<ActiveMultiline> {
        if self.flow_depth > 0 {
            self.pending_parent_indent = None;
            self.plain_scalar_parent_indent = None;
            self.flow_in_plain_scalar = !saw_comment && line_ctx.is_in_plain_scalar();
            self.at_doc_start = false;
            return None;
        }
        self.flow_in_plain_scalar = false;
        self.after_json_like_close = false;
        if started_in_multiline {
            self.pending_parent_indent = None;
            self.plain_scalar_parent_indent = None;
            self.at_doc_start = false;
        }
        if non_comment.bytes().all(is_ws) {
            if saw_comment {
                self.plain_scalar_parent_indent = None;
            }
            return None;
        }
        let bytes = non_comment.as_bytes();
        let was_doc_start = self.at_doc_start;
        if !is_yaml_doc_marker_prefix(bytes) {
            self.at_doc_start = false;
        }
        let prev_pending = self.pending_parent_indent;
        if let Some(pending) = prev_pending {
            let leading = bytes.iter().take_while(|&&b| b == b' ').count();
            let leading_i = isize::try_from(leading).unwrap_or(isize::MAX);
            if leading_i > pending && !is_yaml_doc_marker_prefix(bytes) {
                let after_props = skip_yaml_node_properties(bytes, leading);
                if after_props > leading && after_props >= bytes.len() {
                    return None;
                }
                if matches!(bytes.get(after_props), Some(b'|' | b'>'))
                    && let Some(indicator) = parse_yaml_block_indicators(&bytes[after_props + 1..])
                {
                    self.pending_parent_indent = None;
                    self.plain_scalar_parent_indent = None;
                    return Some(make_yaml_block_scalar(pending, indicator));
                }
            }
            self.pending_parent_indent = None;
        }

        match classify_yaml_header_line(non_comment, was_doc_start) {
            YamlHeaderOutcome::BlockScalar(mode) => {
                self.plain_scalar_parent_indent = None;
                Some(mode)
            }
            YamlHeaderOutcome::PendingParent(parent) => {
                self.plain_scalar_parent_indent = None;
                self.pending_parent_indent = Some(parent);
                None
            }
            YamlHeaderOutcome::None => {
                self.plain_scalar_parent_indent = if saw_comment || !line_ctx.is_in_plain_scalar() {
                    None
                } else {
                    plain_scalar_parent_indent_for_line(
                        bytes,
                        prev_pending,
                        was_doc_start,
                        self.plain_scalar_parent_indent,
                    )
                };
                None
            }
        }
    }
}

pub(super) fn try_consume_yaml_block_scalar_line(mode: &mut ActiveMultiline, line: &str) -> bool {
    let ActiveMultiline::YamlBlockScalar {
        parent_indent,
        mut block_indent,
        mut max_blank_spaces,
    } = *mode
    else {
        return false;
    };
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces == line.len() {
        max_blank_spaces = max_blank_spaces.max(leading_spaces);
        *mode = ActiveMultiline::YamlBlockScalar {
            parent_indent,
            block_indent,
            max_blank_spaces,
        };
        return true;
    }
    let is_doc_marker = leading_spaces == 0 && is_yaml_doc_marker_prefix(line.as_bytes());
    if !is_doc_marker {
        let leading_i = isize::try_from(leading_spaces).unwrap_or(isize::MAX);
        if let Some(req) = block_indent {
            if leading_spaces >= req {
                return true;
            }
        } else if leading_i > parent_indent && leading_spaces >= max_blank_spaces {
            block_indent = Some(leading_spaces);
            *mode = ActiveMultiline::YamlBlockScalar {
                parent_indent,
                block_indent,
                max_blank_spaces,
            };
            return true;
        }
    }
    *mode = ActiveMultiline::None;
    false
}

#[cfg(test)]
pub(super) fn parse_yaml_block_scalar_header(non_comment: &str) -> Option<ActiveMultiline> {
    match classify_yaml_header_line(non_comment, true) {
        YamlHeaderOutcome::BlockScalar(mode) => Some(mode),
        YamlHeaderOutcome::PendingParent(_) | YamlHeaderOutcome::None => None,
    }
}

enum YamlHeaderOutcome {
    BlockScalar(ActiveMultiline),
    PendingParent(isize),
    None,
}

#[derive(Clone, Copy)]
enum YamlBlockIndicator {
    Auto,
    Explicit(usize),
}

fn make_yaml_block_scalar(parent_indent: isize, indicator: YamlBlockIndicator) -> ActiveMultiline {
    let block_indent = match indicator {
        YamlBlockIndicator::Auto => None,
        YamlBlockIndicator::Explicit(d) => {
            let base = usize::try_from(parent_indent.max(0)).unwrap_or(0);
            Some(base + d)
        }
    };
    ActiveMultiline::YamlBlockScalar {
        parent_indent,
        block_indent,
        max_blank_spaces: 0,
    }
}

fn classify_yaml_header_line(non_comment: &str, at_doc_start: bool) -> YamlHeaderOutcome {
    let bytes = non_comment.as_bytes();
    if is_yaml_doc_marker_prefix(bytes) {
        return classify_yaml_doc_marker_line(bytes);
    }
    let leading_spaces = bytes.iter().take_while(|&&b| b == b' ').count();
    let (pos_after_ind, parent_indent_usize, _) = skip_yaml_block_indicators(bytes);
    let had_indicator = pos_after_ind > leading_spaces;
    let parent_indent = isize::try_from(parent_indent_usize).unwrap_or(isize::MAX);
    if pos_after_ind >= bytes.len() {
        return if had_indicator {
            YamlHeaderOutcome::PendingParent(parent_indent)
        } else {
            YamlHeaderOutcome::None
        };
    }
    let after_props = skip_yaml_node_properties(bytes, pos_after_ind);
    if after_props >= bytes.len() {
        return if had_indicator {
            YamlHeaderOutcome::PendingParent(parent_indent)
        } else if leading_spaces == 0 || at_doc_start {
            YamlHeaderOutcome::PendingParent(-1)
        } else {
            YamlHeaderOutcome::None
        };
    }
    if matches!(bytes.get(after_props), Some(b'|' | b'>')) {
        let eff_parent = if had_indicator {
            parent_indent
        } else if leading_spaces == 0 || at_doc_start {
            -1
        } else {
            return YamlHeaderOutcome::None;
        };
        return parse_yaml_block_indicators(&bytes[after_props + 1..])
            .map_or(YamlHeaderOutcome::None, |ind| {
                YamlHeaderOutcome::BlockScalar(make_yaml_block_scalar(eff_parent, ind))
            });
    }
    let Some(val_pos) = find_yaml_colon_value_start(bytes, after_props) else {
        return YamlHeaderOutcome::None;
    };
    let val_after_props = skip_yaml_node_properties(bytes, val_pos);
    if val_after_props >= bytes.len() {
        return YamlHeaderOutcome::PendingParent(parent_indent);
    }
    if matches!(bytes.get(val_after_props), Some(b'|' | b'>')) {
        return parse_yaml_block_indicators(&bytes[val_after_props + 1..])
            .map_or(YamlHeaderOutcome::None, |ind| {
                YamlHeaderOutcome::BlockScalar(make_yaml_block_scalar(parent_indent, ind))
            });
    }
    YamlHeaderOutcome::None
}

fn classify_yaml_doc_marker_line(bytes: &[u8]) -> YamlHeaderOutcome {
    if bytes.starts_with(b"...") {
        return YamlHeaderOutcome::None;
    }
    let mut pos = 3;
    while bytes.get(pos).is_some_and(|&b| is_ws(b)) {
        pos += 1;
    }
    if pos >= bytes.len() {
        return YamlHeaderOutcome::PendingParent(-1);
    }
    let after_props = skip_yaml_node_properties(bytes, pos);
    if after_props >= bytes.len() {
        return YamlHeaderOutcome::PendingParent(-1);
    }
    if matches!(bytes.get(after_props), Some(b'|' | b'>'))
        && let Some(ind) = parse_yaml_block_indicators(&bytes[after_props + 1..])
    {
        return YamlHeaderOutcome::BlockScalar(make_yaml_block_scalar(-1, ind));
    }
    YamlHeaderOutcome::None
}

const fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn is_yaml_blank_or_eol(bytes: &[u8], idx: usize) -> bool {
    bytes.get(idx).is_none_or(|&b| is_ws(b))
}

fn is_yaml_mapping_colon(
    bytes: &[u8],
    pos: usize,
    in_flow: bool,
    after_json_like_close: bool,
) -> bool {
    is_yaml_blank_or_eol(bytes, pos + 1)
        || (in_flow
            && (after_json_like_close || matches!(bytes.get(pos + 1), Some(b',' | b']' | b'}'))))
}

fn is_yaml_doc_marker_prefix(bytes: &[u8]) -> bool {
    (bytes.starts_with(b"---") || bytes.starts_with(b"...")) && is_yaml_blank_or_eol(bytes, 3)
}

fn is_yaml_indicator_at_start(
    bytes: &[u8],
    pos: usize,
    in_flow: bool,
    after_json_like_close: bool,
) -> bool {
    match bytes[pos] {
        b'-' => !in_flow && is_yaml_blank_or_eol(bytes, pos + 1),
        b'?' => {
            is_yaml_blank_or_eol(bytes, pos + 1)
                || (in_flow && matches!(bytes.get(pos + 1), Some(b',' | b']' | b'}')))
        }
        b':' => is_yaml_mapping_colon(bytes, pos, in_flow, after_json_like_close),
        _ => false,
    }
}

fn scan_yaml_property_token_end(bytes: &[u8], start: usize, in_flow: bool) -> usize {
    if bytes[start..].starts_with(b"!<") {
        let mut pos = start + 2;
        while pos < bytes.len() {
            if bytes[pos] == b'>' {
                return pos + 1;
            }
            if is_ws(bytes[pos]) {
                return pos;
            }
            pos += 1;
        }
        return pos;
    }
    let mut pos = start + 1;
    while pos < bytes.len() && !is_ws(bytes[pos]) {
        if in_flow && matches!(bytes[pos], b',' | b'[' | b']' | b'{' | b'}') {
            break;
        }
        pos += 1;
    }
    pos
}

fn skip_yaml_node_properties(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        let is_tag = bytes[pos] == b'!';
        let is_anchor = bytes[pos] == b'&' && bytes.get(pos + 1).is_some_and(|&b| !is_ws(b));
        if !is_tag && !is_anchor {
            break;
        }
        while pos < bytes.len() && !is_ws(bytes[pos]) {
            pos += 1;
        }
        while bytes.get(pos).is_some_and(|&b| is_ws(b)) {
            pos += 1;
        }
    }
    pos
}

fn plain_scalar_parent_indent_for_line(
    bytes: &[u8],
    prev_pending: Option<isize>,
    was_doc_start: bool,
    existing_plain_parent: Option<isize>,
) -> Option<isize> {
    if is_yaml_doc_marker_prefix(bytes) {
        return (!bytes.starts_with(b"...")).then_some(-1);
    }
    let leading_spaces = bytes.iter().take_while(|&&b| b == b' ').count();
    let leading_i = isize::try_from(leading_spaces).unwrap_or(isize::MAX);
    let (pos_after_ind, key_parent, last_indicator_col) = skip_yaml_block_indicators(bytes);
    let after_props = skip_yaml_node_properties(bytes, pos_after_ind);
    if after_props < bytes.len() && find_yaml_colon_value_start(bytes, after_props).is_some() {
        return Some(isize::try_from(key_parent).unwrap_or(isize::MAX));
    }
    if let Some(ind_col) = last_indicator_col
        && pos_after_ind > leading_spaces
    {
        return Some(isize::try_from(ind_col).unwrap_or(isize::MAX));
    }
    if existing_plain_parent.is_some() {
        return existing_plain_parent;
    }
    if let Some(pending) = prev_pending
        && leading_i > pending
    {
        return Some(pending);
    }
    (was_doc_start && bytes.first() != Some(&b'%')).then_some(-1)
}

fn skip_yaml_block_indicators(bytes: &[u8]) -> (usize, usize, Option<usize>) {
    let mut pos = bytes.iter().take_while(|&&b| b == b' ').count();
    let mut parent_indent = pos;
    let mut last_indicator_col = None;
    while pos < bytes.len()
        && matches!(bytes[pos], b'-' | b'?')
        && is_yaml_blank_or_eol(bytes, pos + 1)
    {
        parent_indent = pos;
        last_indicator_col = Some(pos);
        pos += 1;
        let ws = bytes[pos..].iter().take_while(|&&b| is_ws(b)).count();
        if ws == 0 {
            break;
        }
        pos += ws;
        if pos < bytes.len() {
            let after_props = skip_yaml_node_properties(bytes, pos);
            // Keep the indicator's column as parent_indent only when properties lead directly
            // to a block scalar or end-of-line; a following mapping key rolls indent to `pos`.
            if after_props < bytes.len() && !matches!(bytes[after_props], b'|' | b'>') {
                parent_indent = pos;
            }
        }
    }
    (pos, parent_indent, last_indicator_col)
}

fn find_yaml_colon_value_start(bytes: &[u8], key_start: usize) -> Option<usize> {
    let mut idx = key_start;
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;
    let mut flow_depth = 0usize;
    let mut at_flow_node_start = false;
    let mut after_json_close = false;
    while idx < bytes.len() {
        let b = bytes[idx];
        if in_quote.is_some() {
            if escaped {
                escaped = false;
            } else if in_quote == Some(b'"') && b == b'\\' {
                escaped = true;
            } else if in_quote == Some(b'\'') && b == b'\'' && bytes.get(idx + 1) == Some(&b'\'') {
                idx += 2;
                continue;
            } else if Some(b) == in_quote {
                in_quote = None;
                at_flow_node_start = false;
                after_json_close = true;
            }
        } else if flow_depth > 0 {
            match b {
                b' ' | b'\t' => {}
                b'{' | b'[' => {
                    flow_depth += 1;
                    at_flow_node_start = true;
                    after_json_close = false;
                }
                b'}' | b']' => {
                    flow_depth -= 1;
                    at_flow_node_start = false;
                    after_json_close = true;
                }
                b',' => {
                    at_flow_node_start = true;
                    after_json_close = false;
                }
                b':' if is_yaml_mapping_colon(bytes, idx, true, after_json_close) => {
                    at_flow_node_start = true;
                    after_json_close = false;
                }
                b'"' | b'\'' if at_flow_node_start => {
                    in_quote = Some(b);
                    at_flow_node_start = false;
                    after_json_close = false;
                }
                _ => {
                    at_flow_node_start = false;
                    after_json_close = false;
                }
            }
        } else if idx == key_start && matches!(b, b'"' | b'\'') {
            in_quote = Some(b);
        } else if idx == key_start && matches!(b, b'{' | b'[') {
            flow_depth = 1;
            at_flow_node_start = true;
        } else if b == b':' && (is_yaml_blank_or_eol(bytes, idx + 1) || after_json_close) {
            let mut val_pos = idx + 1;
            while bytes.get(val_pos).is_some_and(|&c| is_ws(c)) {
                val_pos += 1;
            }
            return Some(val_pos);
        } else if !is_ws(b) {
            after_json_close = false;
        }
        idx += 1;
    }
    None
}

fn parse_yaml_block_indicators(tail: &[u8]) -> Option<YamlBlockIndicator> {
    let mut pos = 0usize;
    let mut chomp = false;
    let mut explicit_indent: Option<usize> = None;
    for _ in 0..2 {
        match tail.get(pos) {
            Some(b'+' | b'-') if !chomp => {
                chomp = true;
                pos += 1;
            }
            Some(&d @ b'1'..=b'9') if explicit_indent.is_none() => {
                explicit_indent = Some(usize::from(d - b'0'));
                pos += 1;
            }
            _ => break,
        }
    }
    if !tail[pos..].iter().all(|&b| is_ws(b)) {
        return None;
    }
    Some(match explicit_indent {
        Some(d) => YamlBlockIndicator::Explicit(d),
        None => YamlBlockIndicator::Auto,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/yaml_scan.rs"]
mod tests;
