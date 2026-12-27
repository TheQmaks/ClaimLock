use memchr::{memchr, memchr2, memmem};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptState {
    Normal,
    Escaped,
    DoubleEscaped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawTextKind {
    Script(ScriptState),
    Style,
    Textarea,
    Title,
    Xmp,
    Iframe,
    Noembed,
    Noframes,
    Plaintext,
}

impl RawTextKind {
    const fn close_tag_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::Script(_) => Some(b"</script"),
            Self::Style => Some(b"</style"),
            Self::Textarea => Some(b"</textarea"),
            Self::Title => Some(b"</title"),
            Self::Xmp => Some(b"</xmp"),
            Self::Iframe => Some(b"</iframe"),
            Self::Noembed => Some(b"</noembed"),
            Self::Noframes => Some(b"</noframes"),
            Self::Plaintext => None,
        }
    }
}

fn raw_text_kind_for_tag(tag_name: &[u8]) -> Option<RawTextKind> {
    const RAW_TEXT_TAGS: &[(&[u8], RawTextKind)] = &[
        (b"script", RawTextKind::Script(ScriptState::Normal)),
        (b"style", RawTextKind::Style),
        (b"textarea", RawTextKind::Textarea),
        (b"title", RawTextKind::Title),
        (b"xmp", RawTextKind::Xmp),
        (b"iframe", RawTextKind::Iframe),
        (b"noembed", RawTextKind::Noembed),
        (b"noframes", RawTextKind::Noframes),
        (b"plaintext", RawTextKind::Plaintext),
    ];
    RAW_TEXT_TAGS
        .iter()
        .find(|&&(name, _)| tag_name.eq_ignore_ascii_case(name))
        .map(|&(_, kind)| kind)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagAttrState {
    ExpectName,
    InName,
    BeforeAttrVal,
    InUnquotedVal,
    Quoted(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoctypeInner {
    None,
    Quote(u8),
    Comment,
    Pi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlLexMode {
    Normal,
    Comment,
    Cdata,
    Tag {
        attr_state: TagAttrState,
        raw_text_after_gt: Option<RawTextKind>,
    },
    Pi,
    BogusComment,
    Doctype {
        inner: DoctypeInner,
        bracket_depth: usize,
    },
    RawText(RawTextKind),
}

/// Stateful O(N) lexical scanner for HTML and XML documents.
///
/// Tracks `<![CDATA[...]]>`, quoted attribute values (`"..."`/`'...'`) inside `<tag ...>`,
/// `<?...?>`, and `<!...>` declarations, and `<script>`/`<style>` raw text elements (HTML mode)
/// across lines so embedded `<!-- ... -->` sequences never trigger false comments or directives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HtmlLexState {
    is_xml: bool,
    mode: HtmlLexMode,
}

impl HtmlLexState {
    pub(crate) const fn new(is_xml: bool) -> Self {
        Self {
            is_xml,
            mode: HtmlLexMode::Normal,
        }
    }

    pub(crate) const fn is_in_comment(&self) -> bool {
        matches!(self.mode, HtmlLexMode::Comment)
    }

    /// Scans a single line, invoking `on_outside` for non-comment slices and `on_comment` for
    /// interior comment slices (`<!-- ... -->` or HTML abrupt-close `<!-->`/`<!--->`).
    /// Returns `true` if any part of the line belonged to a comment.
    pub(crate) fn scan_line(
        &mut self,
        line: &str,
        mut on_outside: impl FnMut(&str),
        mut on_comment: impl FnMut(&str),
    ) -> bool {
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        let mut outside_start = 0usize;
        let mut saw_comment = self.mode == HtmlLexMode::Comment;

        while pos < bytes.len() {
            match self.mode {
                HtmlLexMode::Comment => {
                    saw_comment = true;
                    (pos, outside_start) = self.step_comment(line, pos, &mut on_comment);
                }
                HtmlLexMode::Cdata => pos = self.step_cdata(bytes, pos),
                HtmlLexMode::RawText(kind) => pos = self.step_raw_text(bytes, pos, kind),
                HtmlLexMode::Tag {
                    attr_state,
                    raw_text_after_gt,
                } => pos = self.step_tag(bytes, pos, attr_state, raw_text_after_gt),
                HtmlLexMode::Pi => pos = self.step_pi(bytes, pos),
                HtmlLexMode::BogusComment => pos = self.step_bogus_comment(bytes, pos),
                HtmlLexMode::Doctype {
                    inner,
                    bracket_depth,
                } => pos = self.step_doctype(bytes, pos, inner, bracket_depth),
                HtmlLexMode::Normal => {
                    let Some(next) = self.step_normal(
                        line,
                        pos,
                        &mut outside_start,
                        &mut saw_comment,
                        &mut on_outside,
                        &mut on_comment,
                    ) else {
                        break;
                    };
                    pos = next;
                }
            }
        }

        if outside_start < bytes.len() && self.mode != HtmlLexMode::Comment {
            on_outside(&line[outside_start..]);
        }
        saw_comment
    }

    fn step_comment(
        &mut self,
        line: &str,
        pos: usize,
        on_comment: &mut impl FnMut(&str),
    ) -> (usize, usize) {
        let bytes = line.as_bytes();
        let close = if self.is_xml {
            memmem::find(&bytes[pos..], b"-->").map(|rel| (rel, 3))
        } else {
            find_html_comment_close(&bytes[pos..])
        };
        if let Some((rel, close_len)) = close {
            on_comment(&line[pos..pos + rel]);
            let next = pos + rel + close_len;
            self.mode = HtmlLexMode::Normal;
            (next, next)
        } else {
            on_comment(&line[pos..]);
            (bytes.len(), bytes.len())
        }
    }

    fn step_cdata(&mut self, bytes: &[u8], pos: usize) -> usize {
        if let Some(rel) = memmem::find(&bytes[pos..], b"]]>") {
            self.mode = HtmlLexMode::Normal;
            pos + rel + 3
        } else {
            bytes.len()
        }
    }

    fn step_raw_text(&mut self, bytes: &[u8], pos: usize, kind: RawTextKind) -> usize {
        if let RawTextKind::Script(state) = kind {
            return self.step_script_raw_text(bytes, pos, state);
        }
        let Some(close_tag) = kind.close_tag_bytes() else {
            return bytes.len();
        };
        let Some(rel) = memchr(b'<', &bytes[pos..]) else {
            return bytes.len();
        };
        let hit = pos + rel;
        if matches_raw_tag_boundary(bytes, hit, close_tag) {
            self.mode = HtmlLexMode::Tag {
                attr_state: TagAttrState::ExpectName,
                raw_text_after_gt: None,
            };
            hit + close_tag.len()
        } else {
            hit + 1
        }
    }

    /// WHATWG HTML5 §13.2.5.17–31 `<script>` data state machine: tracks `<!--` escaped and
    /// `<script>` double-escaped states so `<!-- <script></script> -->` cannot close `<script>` early.
    fn step_script_raw_text(&mut self, bytes: &[u8], pos: usize, state: ScriptState) -> usize {
        match state {
            ScriptState::Normal => {
                let Some(rel) = memchr(b'<', &bytes[pos..]) else {
                    return bytes.len();
                };
                let hit = pos + rel;
                if bytes[hit..].starts_with(b"<!--") {
                    let mut after = hit + 4;
                    while bytes.get(after) == Some(&b'-') {
                        after += 1;
                    }
                    if bytes.get(after) == Some(&b'>') {
                        return after + 1;
                    }
                    self.mode = HtmlLexMode::RawText(RawTextKind::Script(ScriptState::Escaped));
                    return after;
                }
                if matches_raw_tag_boundary(bytes, hit, b"</script") {
                    self.mode = HtmlLexMode::Tag {
                        attr_state: TagAttrState::ExpectName,
                        raw_text_after_gt: None,
                    };
                    return hit + b"</script".len();
                }
                hit + 1
            }
            ScriptState::Escaped | ScriptState::DoubleEscaped => {
                let Some(rel) = memchr2(b'<', b'-', &bytes[pos..]) else {
                    return bytes.len();
                };
                let hit = pos + rel;
                if bytes[hit] == b'-' {
                    let dashes = bytes[hit..].iter().take_while(|&&b| b == b'-').count();
                    if dashes >= 2 && bytes.get(hit + dashes) == Some(&b'>') {
                        self.mode = HtmlLexMode::RawText(RawTextKind::Script(ScriptState::Normal));
                        return hit + dashes + 1;
                    }
                    return hit + dashes;
                }
                if matches_raw_tag_boundary(bytes, hit, b"</script") {
                    if state == ScriptState::DoubleEscaped {
                        self.mode = HtmlLexMode::RawText(RawTextKind::Script(ScriptState::Escaped));
                    } else {
                        self.mode = HtmlLexMode::Tag {
                            attr_state: TagAttrState::ExpectName,
                            raw_text_after_gt: None,
                        };
                    }
                    return hit + b"</script".len();
                }
                if state == ScriptState::Escaped && matches_raw_tag_boundary(bytes, hit, b"<script")
                {
                    self.mode =
                        HtmlLexMode::RawText(RawTextKind::Script(ScriptState::DoubleEscaped));
                    return hit + b"<script".len();
                }
                hit + 1
            }
        }
    }

    fn step_tag(
        &mut self,
        bytes: &[u8],
        pos: usize,
        mut attr_state: TagAttrState,
        raw_text_after_gt: Option<RawTextKind>,
    ) -> usize {
        if let TagAttrState::Quoted(q) = attr_state {
            return if let Some(rel) = memchr(q, &bytes[pos..]) {
                self.mode = HtmlLexMode::Tag {
                    attr_state: TagAttrState::ExpectName,
                    raw_text_after_gt,
                };
                pos + rel + 1
            } else {
                bytes.len()
            };
        }
        for (rel, &b) in bytes[pos..].iter().enumerate() {
            if b == b'>' {
                self.mode = match raw_text_after_gt {
                    Some(kind) => HtmlLexMode::RawText(kind),
                    None => HtmlLexMode::Normal,
                };
                return pos + rel + 1;
            }
            attr_state = match attr_state {
                TagAttrState::ExpectName => {
                    if b.is_ascii_whitespace() || b == b'/' {
                        TagAttrState::ExpectName
                    } else {
                        TagAttrState::InName
                    }
                }
                TagAttrState::InName => match b {
                    b'=' => TagAttrState::BeforeAttrVal,
                    b'/' => TagAttrState::ExpectName,
                    _ => TagAttrState::InName,
                },
                TagAttrState::BeforeAttrVal => match b {
                    b'"' | b'\'' => {
                        self.mode = HtmlLexMode::Tag {
                            attr_state: TagAttrState::Quoted(b),
                            raw_text_after_gt,
                        };
                        return pos + rel + 1;
                    }
                    _ if b.is_ascii_whitespace() => TagAttrState::BeforeAttrVal,
                    _ => TagAttrState::InUnquotedVal,
                },
                TagAttrState::InUnquotedVal => {
                    if b.is_ascii_whitespace() {
                        TagAttrState::ExpectName
                    } else {
                        TagAttrState::InUnquotedVal
                    }
                }
                TagAttrState::Quoted(_) => unreachable!(),
            };
        }
        self.mode = HtmlLexMode::Tag {
            attr_state,
            raw_text_after_gt,
        };
        bytes.len()
    }

    fn step_pi(&mut self, bytes: &[u8], pos: usize) -> usize {
        if let Some(rel) = memmem::find(&bytes[pos..], b"?>") {
            self.mode = HtmlLexMode::Normal;
            pos + rel + 2
        } else {
            bytes.len()
        }
    }

    fn step_bogus_comment(&mut self, bytes: &[u8], pos: usize) -> usize {
        if let Some(rel) = memchr(b'>', &bytes[pos..]) {
            self.mode = HtmlLexMode::Normal;
            pos + rel + 1
        } else {
            bytes.len()
        }
    }

    fn step_doctype_inner(
        &mut self,
        bytes: &[u8],
        pos: usize,
        inner: DoctypeInner,
        bracket_depth: usize,
    ) -> usize {
        let end = match inner {
            DoctypeInner::Quote(q) => memchr(q, &bytes[pos..]).map(|rel| pos + rel + 1),
            DoctypeInner::Comment => memmem::find(&bytes[pos..], b"-->").map(|rel| pos + rel + 3),
            DoctypeInner::Pi => memmem::find(&bytes[pos..], b"?>").map(|rel| pos + rel + 2),
            DoctypeInner::None => unreachable!(),
        };
        if let Some(next) = end {
            self.mode = HtmlLexMode::Doctype {
                inner: DoctypeInner::None,
                bracket_depth,
            };
            next
        } else {
            bytes.len()
        }
    }

    fn step_doctype(
        &mut self,
        bytes: &[u8],
        pos: usize,
        inner: DoctypeInner,
        bracket_depth: usize,
    ) -> usize {
        if inner != DoctypeInner::None {
            return self.step_doctype_inner(bytes, pos, inner, bracket_depth);
        }

        let Some(rel) = bytes[pos..]
            .iter()
            .position(|&b| matches!(b, b'"' | b'\'' | b'[' | b']' | b'>' | b'<'))
        else {
            return bytes.len();
        };
        let hit = pos + rel;
        match bytes[hit] {
            b'"' | b'\'' => {
                self.mode = HtmlLexMode::Doctype {
                    inner: DoctypeInner::Quote(bytes[hit]),
                    bracket_depth,
                };
                hit + 1
            }
            b'[' => {
                self.mode = HtmlLexMode::Doctype {
                    inner: DoctypeInner::None,
                    bracket_depth: bracket_depth.saturating_add(1),
                };
                hit + 1
            }
            b']' => {
                self.mode = HtmlLexMode::Doctype {
                    inner: DoctypeInner::None,
                    bracket_depth: bracket_depth.saturating_sub(1),
                };
                hit + 1
            }
            b'>' if bracket_depth == 0 => {
                self.mode = HtmlLexMode::Normal;
                hit + 1
            }
            b'<' if bracket_depth > 0 && bytes[hit..].starts_with(b"<!--") => {
                self.mode = HtmlLexMode::Doctype {
                    inner: DoctypeInner::Comment,
                    bracket_depth,
                };
                hit + 4
            }
            b'<' if self.is_xml && bracket_depth > 0 && bytes[hit..].starts_with(b"<?") => {
                self.mode = HtmlLexMode::Doctype {
                    inner: DoctypeInner::Pi,
                    bracket_depth,
                };
                hit + 2
            }
            _ => hit + 1,
        }
    }

    fn step_normal(
        &mut self,
        line: &str,
        pos: usize,
        outside_start: &mut usize,
        saw_comment: &mut bool,
        on_outside: &mut impl FnMut(&str),
        on_comment: &mut impl FnMut(&str),
    ) -> Option<usize> {
        let bytes = line.as_bytes();
        let rel = memchr(b'<', &bytes[pos..])?;
        let hit = pos + rel;
        let tail = &bytes[hit..];
        if tail.starts_with(b"<!--") {
            if hit > *outside_start {
                on_outside(&line[*outside_start..hit]);
            }
            *saw_comment = true;
            if !self.is_xml
                && let Some(abrupt_len) = abrupt_html_comment_len(tail)
            {
                on_comment("");
                let next = hit + abrupt_len;
                *outside_start = next;
                return Some(next);
            }
            let next = hit + 4;
            *outside_start = next;
            self.mode = HtmlLexMode::Comment;
            return Some(next);
        }
        if tail.starts_with(b"<![CDATA[") {
            self.mode = HtmlLexMode::Cdata;
            return Some(hit + 9);
        }
        if tail.starts_with(b"<?") {
            self.mode = if self.is_xml {
                HtmlLexMode::Pi
            } else {
                HtmlLexMode::BogusComment
            };
            return Some(hit + 2);
        }
        if tail.starts_with(b"<!") {
            let is_doctype = self.is_xml
                || (tail
                    .get(2..9)
                    .is_some_and(|s| s.eq_ignore_ascii_case(b"doctype"))
                    && tail.get(9).is_none_or(|&b| !b.is_ascii_alphanumeric()));
            self.mode = if is_doctype {
                HtmlLexMode::Doctype {
                    inner: DoctypeInner::None,
                    bracket_depth: 0,
                }
            } else {
                HtmlLexMode::BogusComment
            };
            return Some(hit + 2);
        }
        if tail.get(1).is_some_and(u8::is_ascii_alphabetic) {
            let name_end = tag_name_end(tail, 1);
            let raw_text_after_gt = (!self.is_xml)
                .then(|| raw_text_kind_for_tag(&tail[1..name_end]))
                .flatten();
            self.mode = HtmlLexMode::Tag {
                attr_state: TagAttrState::ExpectName,
                raw_text_after_gt,
            };
            return Some(hit + name_end);
        }
        if tail.get(1) == Some(&b'/') && tail.get(2).is_some_and(u8::is_ascii_alphabetic) {
            let name_end = tag_name_end(tail, 2);
            self.mode = HtmlLexMode::Tag {
                attr_state: TagAttrState::ExpectName,
                raw_text_after_gt: None,
            };
            return Some(hit + name_end);
        }
        Some(hit + 1)
    }
}

fn matches_raw_tag_boundary(bytes: &[u8], hit: usize, tag: &[u8]) -> bool {
    bytes.len() >= hit + tag.len()
        && bytes[hit..hit + tag.len()].eq_ignore_ascii_case(tag)
        && bytes
            .get(hit + tag.len())
            .is_none_or(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
}

fn tag_name_end(tail: &[u8], start: usize) -> usize {
    tail[start..]
        .iter()
        .position(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.')))
        .map_or(tail.len(), |i| start + i)
}

fn find_html_comment_close(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut search = 0usize;
    while let Some(rel) = memmem::find(&bytes[search..], b"--") {
        let idx = search + rel;
        if bytes.get(idx + 2) == Some(&b'>') {
            return Some((idx, 3));
        }
        if bytes.get(idx + 2) == Some(&b'!') && bytes.get(idx + 3) == Some(&b'>') {
            return Some((idx, 4));
        }
        search = idx + 1;
    }
    None
}

fn abrupt_html_comment_len(bytes_from_open: &[u8]) -> Option<usize> {
    if bytes_from_open.starts_with(b"<!-->") {
        Some(5)
    } else if bytes_from_open.starts_with(b"<!--->") {
        Some(6)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/html_scan.rs"]
mod tests;
