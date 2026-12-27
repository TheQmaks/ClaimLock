//! Evidence extraction across source code, structured configuration files, Markdown, and plain text.

mod io;
pub(crate) mod languages;
pub(crate) mod markdown_text;
pub(crate) mod structured;
pub(crate) mod treesitter;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::{VerifiedDirCache, canonicalize_repo_root};
use crate::errors::ClaimLockError;
use crate::extractors::languages::{LanguageId, language_for_path, parse_source};
use crate::extractors::markdown_text::{
    MarkdownCachedFile, extract_from_text, validate_markdown_slice, validate_text_fallback_request,
};
use crate::extractors::structured::{
    StructuredCachedFile, extract_from_env, parse_dotenv_bounded, parse_structured_document,
    validate_structured_slice,
};
use crate::extractors::treesitter::{
    ParsedSource, extract_compact_from_tree_cached, extract_from_tree_cached,
};
use crate::models::{
    CompactEvidence, DEFAULT_MAX_FILE_BYTES, EvidenceResult, IssueKind, SliceKind,
};

#[cfg(all(test, unix))]
use self::io::open_target_file;
use self::io::{
    check_regular_file_exists, check_regular_file_exists_compact, read_utf8_normalized_with_limit,
    resolve_extract_target,
};
pub(crate) use self::io::{extension_lowercase, normalize_newlines};

/// Maximum number of lines retained in a stored readable snapshot.
pub const MAX_SNAPSHOT_LINES: usize = 40;
/// Maximum UTF-8 byte length retained in a stored readable snapshot.
pub const MAX_SNAPSHOT_BYTES: usize = 2048;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_EXTRACTED_MEMO_ENTRIES: usize = 8_192;

fn format_target_label(rel_path: &str, selector: Option<&str>) -> String {
    crate::models::format_target(rel_path, selector)
}

/// Computes the canonical `ClaimLock` signature (`sha256:` followed by 32 lowercase hex characters).
pub fn compute_sig(canonical: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(canonical.as_bytes());
    let mut hex = String::with_capacity(7 + 32);
    hex.push_str("sha256:");
    for &byte in &digest[..16] {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

pub(crate) fn truncate_snapshot(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    if max_lines == 0 {
        return (String::new(), true);
    }
    let scan_end = text.len().min(max_bytes.saturating_add(1));
    let mut truncated = false;
    let mut end = text.len();
    if let Some(nl_pos) =
        memchr::memchr_iter(b'\n', &text.as_bytes()[..scan_end]).nth(max_lines - 1)
    {
        truncated = true;
        end = nl_pos;
    }

    if end > max_bytes {
        truncated = true;
        let mut cut = max_bytes;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        if text.as_bytes().get(cut) != Some(&b'\n')
            && let Some(last_nl) = text[..cut].rfind('\n')
            && !text[..last_nl].trim().is_empty()
        {
            cut = last_nl;
            if cut > 0 && text.as_bytes()[cut - 1] == b'\r' {
                cut -= 1;
            }
        }
        end = cut;
    }

    (text[..end].to_owned(), truncated)
}

fn finish_evidence(canonical: String, snap: Option<(String, bool)>) -> EvidenceResult {
    let sig = compute_sig(&canonical);
    let (snapshot, snapshot_truncated) = snap.map_or((None, false), |(b, t)| (Some(b), t));
    EvidenceResult {
        canonical,
        sig,
        snapshot,
        snapshot_truncated,
    }
}

pub(crate) fn make_evidence(
    canonical: String,
    readable_snapshot: Option<String>,
) -> EvidenceResult {
    let snap =
        readable_snapshot.map(|s| truncate_snapshot(&s, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES));
    finish_evidence(canonical, snap)
}

pub(crate) fn make_evidence_self(canonical: String) -> EvidenceResult {
    let snap = truncate_snapshot(&canonical, MAX_SNAPSHOT_LINES, MAX_SNAPSHOT_BYTES);
    finish_evidence(canonical, Some(snap))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Code(LanguageId),
    Structured { is_xml: bool },
    DotEnv,
    Markdown,
    Text,
}

fn is_dotenv_filename(rel_path: &str) -> bool {
    let name = Path::new(rel_path)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(rel_path);
    name == ".env" || name.starts_with(".env.")
}

fn classify_target(rel_path: &str) -> TargetKind {
    if let Some(lang_id) = language_for_path(rel_path) {
        return TargetKind::Code(lang_id);
    }
    let ext = Path::new(rel_path).extension().and_then(OsStr::to_str);
    if let Some(ext) = ext {
        if ext.eq_ignore_ascii_case("xml") {
            return TargetKind::Structured { is_xml: true };
        }
        if ["json", "yaml", "yml", "toml"]
            .iter()
            .any(|k| ext.eq_ignore_ascii_case(k))
        {
            return TargetKind::Structured { is_xml: false };
        }
    }
    if is_dotenv_filename(rel_path) {
        return TargetKind::DotEnv;
    }
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("mdx")) {
        return TargetKind::Markdown;
    }
    TargetKind::Text
}

/// Returns `true` when `rel_path` resolves to a structured configuration file
/// (JSON, YAML, TOML, XML, or `.env`).
pub fn is_structured_config_path(rel_path: &str) -> bool {
    matches!(
        classify_target(rel_path),
        TargetKind::Structured { .. } | TargetKind::DotEnv
    )
}

pub(crate) fn is_markdown_path(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("mdx"))
}

/// Returns the default [`SliceKind`] for `rel_path` and an optional `selector`.
///
/// Structured configuration targets with a `#selector` default to [`SliceKind::Value`];
/// all other targets default to [`SliceKind::Body`].
pub fn default_slice_for(rel_path: &str, selector: Option<&str>) -> SliceKind {
    if selector.is_some() && is_structured_config_path(rel_path) {
        SliceKind::Value
    } else {
        SliceKind::Body
    }
}

#[derive(Debug)]
enum CachedFile {
    TreeSitter(Box<ParsedSource>),
    StructuredJson(StructuredCachedFile),
    DotEnv(BTreeMap<String, String>),
    Markdown(MarkdownCachedFile),
    Text(String),
    Error { kind: IssueKind, detail: String },
}

#[derive(Debug)]
struct CachedEntry {
    file: CachedFile,
    approx_bytes: usize,
    last_access: u64,
}

#[derive(Clone, Copy)]
struct ResolvedTarget<'a> {
    canon_root: &'a Path,
    norm_rel: &'a str,
    file_path: &'a Path,
    selector: Option<&'a str>,
    slice_kind: SliceKind,
}

/// Stateful evidence extractor with a bounded single-snapshot parse cache.
/// Call [`Self::clear`] if target files change on disk while reusing the same instance.
#[derive(Debug)]
pub struct ExtractorRegistry {
    max_file_bytes: usize,
    max_cache_bytes: usize,
    canonical_roots: HashMap<PathBuf, PathBuf>,
    dir_cache: VerifiedDirCache,
    file_cache: HashMap<(PathBuf, String), CachedEntry>,
    cache_order: VecDeque<((PathBuf, String), u64)>,
    cached_bytes: usize,
    access_clock: u64,
}

impl Default for ExtractorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtractorRegistry {
    /// Creates an extractor registry with [`DEFAULT_MAX_FILE_BYTES`] and the default parse-cache budget.
    pub fn new() -> Self {
        Self::with_max_file_bytes(DEFAULT_MAX_FILE_BYTES)
    }

    /// Creates an extractor registry enforcing a custom maximum file size in bytes.
    ///
    /// Scales the LRU parse-cache budget to at least `4 * max_file_bytes` (minimum `64 MiB`)
    /// so valid files within `max_file_bytes` remain cacheable across repeated queries.
    pub fn with_max_file_bytes(max_file_bytes: usize) -> Self {
        let cache_budget = MAX_CACHE_BYTES.max(max_file_bytes.saturating_mul(4));
        Self::with_limits(max_file_bytes, cache_budget)
    }

    fn with_limits(max_file_bytes: usize, max_cache_bytes: usize) -> Self {
        Self {
            max_file_bytes,
            max_cache_bytes,
            canonical_roots: HashMap::new(),
            dir_cache: VerifiedDirCache::new(),
            file_cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cached_bytes: 0,
            access_clock: 0,
        }
    }

    /// Drops all cached parsed files and verified path metadata so subsequent extractions
    /// re-verify containment and re-read from disk.
    pub fn clear(&mut self) {
        self.evict_file_cache();
        self.dir_cache.clear();
        self.canonical_roots.clear();
    }

    fn evict_file_cache(&mut self) {
        self.file_cache.clear();
        self.cache_order.clear();
        self.cached_bytes = 0;
        self.access_clock = 0;
    }

    fn compact_cache_order(&mut self) {
        let cache = &self.file_cache;
        self.cache_order
            .retain(|(k, tick)| cache.get(k).is_some_and(|e| e.last_access == *tick));
    }

    fn touch_cached(&mut self, key: &(PathBuf, String)) -> bool {
        let Some(entry) = self.file_cache.get_mut(key) else {
            return false;
        };
        if self
            .cache_order
            .back()
            .is_some_and(|(k, tick)| k == key && *tick == entry.last_access)
        {
            return true;
        }
        self.access_clock = self.access_clock.saturating_add(1);
        let tick = self.access_clock;
        entry.last_access = tick;
        self.cache_order.push_back((key.clone(), tick));
        if self.cache_order.len() > self.file_cache.len().saturating_mul(2).saturating_add(64) {
            self.compact_cache_order();
        }
        true
    }

    fn insert_cached(
        &mut self,
        key: (PathBuf, String),
        file: CachedFile,
        approx_bytes: usize,
    ) -> &CachedFile {
        if let Some(prev) = self.file_cache.remove(&key) {
            self.cached_bytes = self.cached_bytes.saturating_sub(prev.approx_bytes);
        }
        while self.cached_bytes.saturating_add(approx_bytes) > self.max_cache_bytes {
            let Some((oldest_key, tick)) = self.cache_order.pop_front() else {
                break;
            };
            if self
                .file_cache
                .get(&oldest_key)
                .is_some_and(|e| e.last_access == tick)
                && let Some(evicted) = self.file_cache.remove(&oldest_key)
            {
                self.cached_bytes = self.cached_bytes.saturating_sub(evicted.approx_bytes);
            }
        }
        self.access_clock = self.access_clock.saturating_add(1);
        let tick = self.access_clock;
        self.cache_order.push_back((key.clone(), tick));
        self.cached_bytes = self.cached_bytes.saturating_add(approx_bytes);
        let occupied = self.file_cache.entry(key).insert_entry(CachedEntry {
            file,
            approx_bytes,
            last_access: tick,
        });
        &occupied.into_mut().file
    }

    fn canonical_root(&mut self, repo_root: &Path) -> Result<PathBuf, ClaimLockError> {
        if let Some(cached) = self.canonical_roots.get(repo_root) {
            return Ok(cached.clone());
        }
        let canon = canonicalize_repo_root(repo_root)?;
        self.canonical_roots
            .insert(repo_root.to_path_buf(), canon.clone());
        Ok(canon)
    }

    /// Extracts canonical evidence and an optional readable snapshot for a repository target.
    pub fn extract(
        &mut self,
        repo_root: &Path,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<EvidenceResult, ClaimLockError> {
        let canon_root = self.canonical_root(repo_root)?;
        let resolved =
            resolve_extract_target(&canon_root, rel_path, selector, Some(&self.dir_cache))?;
        self.extract_resolved_with(
            ResolvedTarget {
                canon_root: &canon_root,
                norm_rel: &resolved.rel_posix,
                file_path: &resolved.resolved_path,
                selector,
                slice_kind,
            },
            check_regular_file_exists,
            extract_from_cached,
        )
    }

    pub(crate) fn extract_with_verified_root(
        &mut self,
        canonical_root: &Path,
        dir_cache: &VerifiedDirCache,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<CompactEvidence, ClaimLockError> {
        let resolved = resolve_extract_target(canonical_root, rel_path, selector, Some(dir_cache))?;
        self.extract_resolved_with(
            ResolvedTarget {
                canon_root: canonical_root,
                norm_rel: &resolved.rel_posix,
                file_path: &resolved.resolved_path,
                selector,
                slice_kind,
            },
            check_regular_file_exists_compact,
            extract_compact_from_cached,
        )
    }

    fn extract_resolved_with<T>(
        &mut self,
        req: ResolvedTarget<'_>,
        on_exists: impl FnOnce(&Path, &str) -> Result<T, ClaimLockError>,
        on_cached: impl FnOnce(
            &CachedFile,
            TargetKind,
            Option<&str>,
            SliceKind,
            &str,
        ) -> Result<T, ClaimLockError>,
    ) -> Result<T, ClaimLockError> {
        let target_label = format_target_label(req.norm_rel, req.selector);
        if req.selector.is_none() && req.slice_kind == SliceKind::Exists {
            return on_exists(req.file_path, &target_label);
        }

        let kind = classify_target(req.norm_rel);
        validate_target_request(
            kind,
            req.norm_rel,
            req.selector,
            req.slice_kind,
            &target_label,
        )?;

        let cache_key = (req.canon_root.to_path_buf(), req.norm_rel.to_owned());
        if self.touch_cached(&cache_key)
            && let Some(entry) = self.file_cache.get(&cache_key)
        {
            return on_cached(
                &entry.file,
                kind,
                req.selector,
                req.slice_kind,
                &target_label,
            );
        }

        let (loaded, approx_bytes) = load_cached_file(
            kind,
            req.file_path,
            req.norm_rel,
            &target_label,
            self.max_file_bytes,
        );
        if approx_bytes > self.max_cache_bytes {
            return on_cached(&loaded, kind, req.selector, req.slice_kind, &target_label);
        }
        let entry = self.insert_cached(cache_key, loaded, approx_bytes);
        on_cached(entry, kind, req.selector, req.slice_kind, &target_label)
    }
}

pub(crate) type TargetQuery = (Option<String>, SliceKind);
type TargetExtractKey = (String, Option<String>, SliceKind);
type TargetExtractResult = Result<CompactEvidence, (IssueKind, String)>;

/// Extracts multiple `(selector, slice_kind)` queries against a single target file in one load,
/// sharing the parsed AST, symbol index, and import table across every query on that file.
pub(crate) fn extract_many_for_target_file(
    canonical_root: &Path,
    rel_path: &str,
    queries: &[TargetQuery],
    max_file_bytes: usize,
    dir_cache: &VerifiedDirCache,
) -> Vec<(TargetExtractKey, TargetExtractResult)> {
    let resolved = match resolve_extract_target(canonical_root, rel_path, None, Some(dir_cache)) {
        Ok(r) => r,
        Err(err) => {
            let mapped = err.into_target_issue();
            return queries
                .iter()
                .map(|(sel, slice)| {
                    (
                        (rel_path.to_owned(), sel.clone(), *slice),
                        Err(mapped.clone()),
                    )
                })
                .collect();
        }
    };
    let (norm_rel, file_path) = (resolved.rel_posix, resolved.resolved_path);

    let kind = classify_target(&norm_rel);
    let mut out = Vec::with_capacity(queries.len());
    let mut cached: Option<CachedFile> = None;

    for (selector_opt, slice_kind) in queries {
        let res = extract_one_from_slot(
            &mut cached,
            kind,
            &file_path,
            &norm_rel,
            selector_opt.as_deref(),
            *slice_kind,
            max_file_bytes,
        );
        out.push((
            (rel_path.to_owned(), selector_opt.clone(), *slice_kind),
            res.map_err(ClaimLockError::into_target_issue),
        ));
    }

    out
}

fn extract_one_from_slot(
    cached: &mut Option<CachedFile>,
    kind: TargetKind,
    file_path: &Path,
    norm_rel: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    max_file_bytes: usize,
) -> Result<CompactEvidence, ClaimLockError> {
    let target_label = format_target_label(norm_rel, selector);
    if selector.is_none() && slice_kind == SliceKind::Exists {
        return check_regular_file_exists_compact(file_path, &target_label);
    }
    validate_target_request(kind, norm_rel, selector, slice_kind, &target_label)?;
    let entry = cached.get_or_insert_with(|| {
        load_cached_file(kind, file_path, norm_rel, &target_label, max_file_bytes).0
    });
    extract_compact_from_cached(entry, kind, selector, slice_kind, &target_label)
}

fn validate_target_request(
    kind: TargetKind,
    norm_rel: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    match kind {
        TargetKind::Code(_) => {
            if selector.is_none() && matches!(slice_kind, SliceKind::Signature | SliceKind::Value) {
                return Err(ClaimLockError::unsupported_slice(
                    target_label,
                    format!("slice '{slice_kind}' requires a #selector on source code files"),
                ));
            }
            Ok(())
        }
        TargetKind::Structured { .. } | TargetKind::DotEnv => {
            validate_structured_slice(slice_kind, target_label)
        }
        TargetKind::Markdown => validate_markdown_slice(slice_kind, target_label),
        TargetKind::Text => {
            validate_text_fallback_request(norm_rel, selector, slice_kind, target_label)
        }
    }
}

fn load_cached_file(
    kind: TargetKind,
    file_path: &Path,
    norm_rel: &str,
    target_label: &str,
    max_bytes: usize,
) -> (CachedFile, usize) {
    let mut content = match read_utf8_normalized_with_limit(file_path, target_label, max_bytes) {
        Ok(text) => text,
        Err(err) => return cache_error(err),
    };
    match kind {
        TargetKind::Code(lang_id) => {
            if content.starts_with('\u{FEFF}') {
                content.drain(..'\u{FEFF}'.len_utf8());
            }
            let weight = content.len().saturating_mul(4).max(1024);
            match parse_source(lang_id, &content) {
                Ok(tree) => (
                    CachedFile::TreeSitter(Box::new(ParsedSource::new(lang_id, content, tree))),
                    weight,
                ),
                Err(err) => cache_error(err),
            }
        }
        TargetKind::DotEnv => match parse_dotenv_bounded(&content, target_label) {
            Ok((entries, expanded_bytes)) => {
                let weight = expanded_bytes
                    .max(content.len().saturating_mul(2))
                    .max(1024);
                (CachedFile::DotEnv(entries), weight)
            }
            Err(err) => cache_error(err),
        },
        TargetKind::Structured { .. } => {
            match parse_structured_document(&content, norm_rel, target_label) {
                Ok(parsed) => {
                    let weight = parsed
                        .expanded_bytes
                        .max(content.len().saturating_mul(2))
                        .max(1024);
                    (
                        CachedFile::StructuredJson(StructuredCachedFile::with_typed_yaml_keys(
                            parsed.root,
                            parsed.has_typed_yaml_keys,
                        )),
                        weight,
                    )
                }
                Err(err) => cache_error(err),
            }
        }
        TargetKind::Markdown => {
            let weight = content.len().saturating_mul(3).max(1024);
            (
                CachedFile::Markdown(MarkdownCachedFile::new(content)),
                weight,
            )
        }
        TargetKind::Text => {
            let weight = content.len().max(1024);
            (CachedFile::Text(content), weight)
        }
    }
}

fn extract_from_cached(
    cached: &CachedFile,
    kind: TargetKind,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    match (kind, cached) {
        (TargetKind::Code(_), CachedFile::TreeSitter(p)) => {
            extract_from_tree_cached(p, selector, slice_kind, target_label)
        }
        (TargetKind::DotEnv, CachedFile::DotEnv(e)) => {
            extract_from_env(e, target_label, selector, slice_kind)
        }
        (TargetKind::Structured { is_xml }, CachedFile::StructuredJson(f)) => {
            f.extract(target_label, selector, slice_kind, is_xml)
        }
        (TargetKind::Markdown, CachedFile::Markdown(f)) => {
            f.extract(selector, slice_kind, target_label)
        }
        (TargetKind::Text, CachedFile::Text(c)) => Ok(extract_from_text(c)),
        (_, CachedFile::Error { kind, detail }) => Err(ClaimLockError::target_resolution(
            *kind,
            target_label,
            detail.clone(),
        )),
        _ => Err(ClaimLockError::broken_target(
            target_label,
            "internal extractor cache mismatch",
        )),
    }
}

fn extract_compact_from_cached(
    cached: &CachedFile,
    kind: TargetKind,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<CompactEvidence, ClaimLockError> {
    match (kind, cached) {
        (TargetKind::Code(_), CachedFile::TreeSitter(p)) => {
            extract_compact_from_tree_cached(p, selector, slice_kind, target_label)
        }
        (TargetKind::DotEnv, CachedFile::DotEnv(e)) => {
            extract_from_env(e, target_label, selector, slice_kind).map(CompactEvidence::from)
        }
        (TargetKind::Structured { is_xml }, CachedFile::StructuredJson(f)) => {
            f.extract_compact(target_label, selector, slice_kind, is_xml)
        }
        (TargetKind::Markdown, CachedFile::Markdown(f)) => {
            f.extract_compact(selector, slice_kind, target_label)
        }
        (TargetKind::Text, CachedFile::Text(c)) => Ok(CompactEvidence::from(extract_from_text(c))),
        (_, CachedFile::Error { kind, detail }) => Err(ClaimLockError::target_resolution(
            *kind,
            target_label,
            detail.clone(),
        )),
        _ => Err(ClaimLockError::broken_target(
            target_label,
            "internal extractor cache mismatch",
        )),
    }
}

fn cache_error(err: ClaimLockError) -> (CachedFile, usize) {
    let (kind, detail) = err.into_target_issue();
    (CachedFile::Error { kind, detail }, 256)
}

#[cfg(test)]
#[path = "../../tests/unit/extractors/mod.rs"]
pub(crate) mod tests;
