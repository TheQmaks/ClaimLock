use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::errors::{ClaimLockError, MAX_AMBIGUOUS_LINE_SAMPLES, format_ambiguous_lines};
use crate::extractors::{MAX_EXTRACTED_MEMO_ENTRIES, make_evidence, make_evidence_self};
use crate::models::{CompactEvidence, EvidenceResult, IssueKind, SliceKind};

use super::{
    github_slug, normalize_plain_text, parse_atx_heading, parse_markdown_selector,
    scan_markdown_line_mask,
};

const MAX_ATX_HEADING_DEPTH: usize = 6;
const MAX_ATX_ANCESTORS: usize = MAX_ATX_HEADING_DEPTH - 1;
const LEAF_PATH_INDEX_THRESHOLD: usize = 8;

/// Up to 5 ancestor `slug_id`s above a leaf heading, ordered child-to-root with trailing `0`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AncestorPathKey {
    len: u8,
    ids: [u32; MAX_ATX_ANCESTORS],
}

#[derive(Debug)]
struct AmbiguousHeading {
    count: usize,
    sample_lines: Vec<usize>,
}

#[derive(Debug)]
enum HeadingBucket {
    Unique(usize),
    Ambiguous(Box<AmbiguousHeading>),
}

#[derive(Debug)]
enum LeafHeadings {
    Unique(usize),
    Many {
        indices: Vec<usize>,
        by_ancestors: OnceLock<HashMap<AncestorPathKey, HeadingBucket>>,
    },
}

#[derive(Debug)]
pub(crate) struct MarkdownHeadingIndex {
    headings: Vec<HeadingInfo>,
    slug_ids: HashMap<String, u32>,
    by_leaf: HashMap<u32, LeafHeadings>,
}

#[derive(Debug)]
pub(crate) struct HeadingInfo {
    line_idx: usize,
    slug_id: Option<u32>,
    parent_idx: Option<usize>,
    start_byte: usize,
    end_byte: usize,
}

#[derive(Debug)]
pub(crate) struct MarkdownCachedFile {
    content: String,
    headings: MarkdownHeadingIndex,
    memo: Mutex<HashMap<Option<usize>, CompactEvidence>>,
}

impl MarkdownCachedFile {
    pub(crate) fn new(mut content: String) -> Self {
        if content.starts_with('\u{FEFF}') {
            content.drain(..'\u{FEFF}'.len_utf8());
        }
        let lines: Vec<&str> = content.split('\n').collect();
        let headings = collect_markdown_headings(&lines);
        Self {
            content,
            headings,
            memo: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn extract(
        &self,
        selector: Option<&str>,
        slice_kind: SliceKind,
        target_label: &str,
    ) -> Result<EvidenceResult, ClaimLockError> {
        extract_from_markdown(
            &self.content,
            &self.headings,
            selector,
            slice_kind,
            target_label,
        )
    }

    pub(crate) fn extract_compact(
        &self,
        selector: Option<&str>,
        slice_kind: SliceKind,
        target_label: &str,
    ) -> Result<CompactEvidence, ClaimLockError> {
        let (heading_idx, raw_section) = match selector {
            Some(sel) => {
                let idx = resolve_markdown_heading_idx(&self.headings, sel, target_label)?;
                let section =
                    slice_markdown_heading(&self.content, &self.headings, idx, sel, target_label)?;
                (Some(idx), section)
            }
            None => (None, self.content.as_str()),
        };

        if slice_kind == SliceKind::Exists {
            return Ok(CompactEvidence::from(make_evidence(
                "exists".to_owned(),
                None,
            )));
        }

        if let Some(hit) = self
            .memo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&heading_idx)
        {
            return Ok(hit.clone());
        }

        let compact = CompactEvidence::from(make_evidence_self(normalize_plain_text(raw_section)));
        let mut guard = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() < MAX_EXTRACTED_MEMO_ENTRIES {
            guard.insert(heading_idx, compact.clone());
        }
        Ok(compact)
    }
}

pub(crate) fn extract_from_markdown(
    content: &str,
    headings: &MarkdownHeadingIndex,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    let raw_section = match selector {
        Some(sel) => {
            let idx = resolve_markdown_heading_idx(headings, sel, target_label)?;
            slice_markdown_heading(content, headings, idx, sel, target_label)?
        }
        None => content,
    };

    if slice_kind == SliceKind::Exists {
        return Ok(make_evidence("exists".to_owned(), None));
    }

    let normalized = normalize_plain_text(raw_section);
    Ok(make_evidence_self(normalized))
}

fn heading_not_found(target_label: &str, selector: &str) -> ClaimLockError {
    ClaimLockError::broken_target(target_label, format!("heading '#{selector}' not found"))
}

fn heading_ambiguous(
    target_label: &str,
    selector: &str,
    sample_lines: &[usize],
    match_count: usize,
) -> ClaimLockError {
    let line_nums = format_ambiguous_lines(sample_lines, match_count);
    ClaimLockError::target_resolution(
        IssueKind::AmbiguousTarget,
        target_label,
        format!(
            "heading '#{selector}' matches multiple sections at lines {line_nums}; disambiguate with '#parent-slug/{selector}'"
        ),
    )
}

fn heading_matches_path(headings: &[HeadingInfo], heading_idx: usize, selector: &[u32]) -> bool {
    if selector.is_empty() {
        return false;
    }
    let mut cur = Some(heading_idx);
    for &expected in selector.iter().rev() {
        let Some(heading) = cur.and_then(|idx| headings.get(idx)) else {
            return false;
        };
        if heading.slug_id != Some(expected) {
            return false;
        }
        cur = heading.parent_idx;
    }
    true
}

fn record_heading_bucket(
    map: &mut HashMap<AncestorPathKey, HeadingBucket>,
    key: AncestorPathKey,
    heading_idx: usize,
    headings: &[HeadingInfo],
) {
    let line_no = headings[heading_idx].line_idx + 1;
    match map.entry(key) {
        Entry::Vacant(vacant) => {
            vacant.insert(HeadingBucket::Unique(heading_idx));
        }
        Entry::Occupied(mut occupied) => match occupied.get_mut() {
            HeadingBucket::Unique(first_idx) => {
                let first_line = headings[*first_idx].line_idx + 1;
                let mut sample_lines = Vec::with_capacity(MAX_AMBIGUOUS_LINE_SAMPLES);
                sample_lines.push(first_line);
                if sample_lines.len() < MAX_AMBIGUOUS_LINE_SAMPLES {
                    sample_lines.push(line_no);
                }
                *occupied.get_mut() = HeadingBucket::Ambiguous(Box::new(AmbiguousHeading {
                    count: 2,
                    sample_lines,
                }));
            }
            HeadingBucket::Ambiguous(amb) => {
                amb.count += 1;
                if amb.sample_lines.len() < MAX_AMBIGUOUS_LINE_SAMPLES {
                    amb.sample_lines.push(line_no);
                }
            }
        },
    }
}

fn build_ancestor_index(
    headings: &[HeadingInfo],
    indices: &[usize],
) -> HashMap<AncestorPathKey, HeadingBucket> {
    let mut map = HashMap::new();
    for &idx in indices {
        let mut key = AncestorPathKey {
            len: 0,
            ids: [0; MAX_ATX_ANCESTORS],
        };
        let mut cur = headings[idx].parent_idx;
        while let Some(anc_idx) = cur {
            let Some(anc_slug_id) = headings[anc_idx].slug_id else {
                break;
            };
            let pos = usize::from(key.len);
            if pos >= MAX_ATX_ANCESTORS {
                break;
            }
            key.ids[pos] = anc_slug_id;
            key.len += 1;
            record_heading_bucket(&mut map, key, idx, headings);
            cur = headings[anc_idx].parent_idx;
        }
    }
    map
}

fn build_ancestor_query_key(ancestors: &[u32]) -> AncestorPathKey {
    let mut key = AncestorPathKey {
        len: 0,
        ids: [0; MAX_ATX_ANCESTORS],
    };
    for &id in ancestors.iter().rev() {
        let pos = usize::from(key.len);
        if pos >= MAX_ATX_ANCESTORS {
            break;
        }
        key.ids[pos] = id;
        key.len += 1;
    }
    key
}

fn resolve_small_candidates(
    headings: &[HeadingInfo],
    indices: &[usize],
    sel_ids: &[u32],
    selector: &str,
    target_label: &str,
) -> Result<usize, ClaimLockError> {
    let mut first_match: Option<usize> = None;
    let mut match_count = 0usize;
    let mut sample_lines = Vec::new();
    for &idx in indices {
        if heading_matches_path(headings, idx, sel_ids) {
            match_count += 1;
            if first_match.is_none() {
                first_match = Some(idx);
            }
            if sample_lines.len() < MAX_AMBIGUOUS_LINE_SAMPLES {
                sample_lines.push(headings[idx].line_idx + 1);
            }
        }
    }
    let Some(matched_idx) = first_match else {
        return Err(heading_not_found(target_label, selector));
    };
    if match_count > 1 {
        return Err(heading_ambiguous(
            target_label,
            selector,
            &sample_lines,
            match_count,
        ));
    }
    Ok(matched_idx)
}

fn resolve_markdown_heading_idx(
    index: &MarkdownHeadingIndex,
    selector: &str,
    target_label: &str,
) -> Result<usize, ClaimLockError> {
    let Some(normalized_sel) = parse_markdown_selector(selector) else {
        return Err(heading_not_found(target_label, selector));
    };
    if normalized_sel.len() > MAX_ATX_HEADING_DEPTH {
        return Err(heading_not_found(target_label, selector));
    }

    let mut sel_buf = [0u32; MAX_ATX_HEADING_DEPTH];
    for (slot, seg) in normalized_sel.iter().enumerate() {
        let Some(&id) = index.slug_ids.get(seg) else {
            return Err(heading_not_found(target_label, selector));
        };
        sel_buf[slot] = id;
    }
    let sel_ids = &sel_buf[..normalized_sel.len()];
    let leaf_id = sel_ids[sel_ids.len() - 1];

    match index.by_leaf.get(&leaf_id) {
        None => Err(heading_not_found(target_label, selector)),
        Some(LeafHeadings::Unique(idx)) => {
            if heading_matches_path(&index.headings, *idx, sel_ids) {
                Ok(*idx)
            } else {
                Err(heading_not_found(target_label, selector))
            }
        }
        Some(LeafHeadings::Many {
            indices,
            by_ancestors,
        }) => {
            if sel_ids.len() == 1 {
                let sample_lines: Vec<usize> = indices
                    .iter()
                    .take(MAX_AMBIGUOUS_LINE_SAMPLES)
                    .map(|&idx| index.headings[idx].line_idx + 1)
                    .collect();
                return Err(heading_ambiguous(
                    target_label,
                    selector,
                    &sample_lines,
                    indices.len(),
                ));
            }
            if indices.len() <= LEAF_PATH_INDEX_THRESHOLD {
                return resolve_small_candidates(
                    &index.headings,
                    indices,
                    sel_ids,
                    selector,
                    target_label,
                );
            }
            let ancestor_map =
                by_ancestors.get_or_init(|| build_ancestor_index(&index.headings, indices));
            let key = build_ancestor_query_key(&sel_ids[..sel_ids.len() - 1]);
            match ancestor_map.get(&key) {
                None => Err(heading_not_found(target_label, selector)),
                Some(HeadingBucket::Unique(idx)) => Ok(*idx),
                Some(HeadingBucket::Ambiguous(amb)) => Err(heading_ambiguous(
                    target_label,
                    selector,
                    &amb.sample_lines,
                    amb.count,
                )),
            }
        }
    }
}

fn slice_markdown_heading<'a>(
    content: &'a str,
    index: &MarkdownHeadingIndex,
    heading_idx: usize,
    selector: &str,
    target_label: &str,
) -> Result<&'a str, ClaimLockError> {
    let start_heading = &index.headings[heading_idx];
    content
        .get(start_heading.start_byte..start_heading.end_byte)
        .ok_or_else(|| {
            ClaimLockError::broken_target(
                target_label,
                format!("heading '#{selector}' byte range out of bounds"),
            )
        })
}

fn intern_slug(slug_ids: &mut HashMap<String, u32>, slug: String) -> Option<u32> {
    if slug.is_empty() {
        return None;
    }
    if let Some(&id) = slug_ids.get(&slug) {
        return Some(id);
    }
    let next_id = u32::try_from(slug_ids.len()).ok()?;
    slug_ids.insert(slug, next_id);
    Some(next_id)
}

fn record_leaf_heading(by_leaf: &mut HashMap<u32, LeafHeadings>, slug_id: u32, heading_idx: usize) {
    match by_leaf.entry(slug_id) {
        Entry::Vacant(vacant) => {
            vacant.insert(LeafHeadings::Unique(heading_idx));
        }
        Entry::Occupied(mut occupied) => match occupied.get_mut() {
            LeafHeadings::Unique(first_idx) => {
                let first = *first_idx;
                *occupied.get_mut() = LeafHeadings::Many {
                    indices: vec![first, heading_idx],
                    by_ancestors: OnceLock::new(),
                };
            }
            LeafHeadings::Many { indices, .. } => {
                indices.push(heading_idx);
            }
        },
    }
}

pub(crate) fn collect_markdown_headings(lines: &[&str]) -> MarkdownHeadingIndex {
    let mask = scan_markdown_line_mask(lines);
    let mut headings: Vec<HeadingInfo> = Vec::new();
    let mut slug_ids: HashMap<String, u32> = HashMap::new();
    let mut by_leaf: HashMap<u32, LeafHeadings> = HashMap::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut byte_offset = 0usize;

    for (idx, &raw_line) in lines.iter().enumerate() {
        let line_start = byte_offset;
        byte_offset += raw_line.len() + usize::from(idx + 1 < lines.len());

        if mask.code_or_frontmatter[idx]
            || mask.in_raw_html_block[idx]
            || mask.inside_html_comment[idx]
            || mask.bq_depths[idx] > 0
        {
            continue;
        }
        let heading_line = if idx == 0 {
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        if let Some((level, title)) = parse_atx_heading(heading_line) {
            let slug_id = intern_slug(&mut slug_ids, github_slug(title));
            let prev_section_end = line_start.saturating_sub(1);
            while let Some(&(lvl, open_idx)) = stack.last() {
                if lvl < level {
                    break;
                }
                headings[open_idx].end_byte = prev_section_end;
                stack.pop();
            }
            let parent_idx = stack.last().map(|&(_, open_idx)| open_idx);
            let heading_idx = headings.len();
            stack.push((level, heading_idx));
            if let Some(id) = slug_id {
                record_leaf_heading(&mut by_leaf, id, heading_idx);
            }
            headings.push(HeadingInfo {
                line_idx: idx,
                slug_id,
                parent_idx,
                start_byte: line_start,
                end_byte: 0,
            });
        }
    }

    let total_bytes = byte_offset;
    for (_, open_idx) in stack {
        headings[open_idx].end_byte = total_bytes;
    }

    MarkdownHeadingIndex {
        headings,
        slug_ids,
        by_leaf,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/markdown_text/headings.rs"]
mod tests;
