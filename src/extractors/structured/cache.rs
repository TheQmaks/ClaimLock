use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value as JsonValue;

use crate::errors::ClaimLockError;
use crate::extractors::{MAX_EXTRACTED_MEMO_ENTRIES, make_evidence, make_evidence_self};
use crate::models::{CompactEvidence, EvidenceResult, IssueKind, SliceKind};

use super::prescan::pretty_json_snapshot_prefix;
use super::query::{FieldLookup, json_scalar_as_cow, lookup_json_path_cached};
use super::selector::parse_key_path;

const MAX_REGEX_SIZE_BYTES: usize = 64 * 1024;
pub(super) const MAX_DISTINCT_REGEXES_PER_FILE: usize = 256;
pub(super) const MAX_PREDICATE_SCAN_STEPS_PER_FILE: usize = 2_000_000;
pub(super) const MAX_PREDICATE_SCAN_BYTES_PER_FILE: usize = 32 * 1024 * 1024;
pub(super) const MAX_LOOKUP_STEPS_PER_FILE: usize = 2_000_000;
pub(super) const MAX_LOOKUP_BYTES_PER_FILE: usize = 32 * 1024 * 1024;
pub(super) const PREDICATE_EQ_INDEX_MIN_LEN: usize = 32;
pub(super) const MAX_EQ_INDEX_ENTRIES: usize = 200_000;
pub(super) const MAX_EQ_INDEX_TABLES: usize = 64;
const MAX_TRACKED_EQ_SCAN_KEYS: usize = 1_024;
const MAX_REGEX_SCAN_MEMO_ENTRIES: usize = 4_096;
const PREDICATE_BYTE_CHARGE_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EqBucket {
    One(usize),
    Many { first: usize, count: usize },
}

pub(super) fn bucket_to_match(
    arr: &[JsonValue],
    bucket: Option<EqBucket>,
) -> (Option<&JsonValue>, usize) {
    match bucket {
        None => (None, 0),
        Some(EqBucket::One(idx)) => (arr.get(idx), 1),
        Some(EqBucket::Many { first, count }) => (arr.get(first), count),
    }
}

pub(super) fn scan_predicate_matches(
    arr: &[JsonValue],
    mut pred: impl FnMut(&JsonValue) -> Result<bool, ClaimLockError>,
) -> Result<Option<EqBucket>, ClaimLockError> {
    let mut bucket = None;
    for (idx, elem) in arr.iter().enumerate() {
        if pred(elem)? {
            bucket = Some(match bucket {
                None => EqBucket::One(idx),
                Some(EqBucket::One(first)) => EqBucket::Many { first, count: 2 },
                Some(EqBucket::Many { first, count }) => EqBucket::Many {
                    first,
                    count: count + 1,
                },
            });
        }
    }
    Ok(bucket)
}

#[derive(Debug)]
pub(super) enum PredicateEqLookup {
    Indexed(Option<EqBucket>),
    FallbackScan,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum RegexScanMemo {
    Hit(Option<EqBucket>),
    Miss,
}

#[derive(Debug)]
enum EqIndexState {
    ScannedOnce,
    Indexed(HashMap<String, EqBucket>),
    Ambiguous(String),
    Unindexed,
}

#[derive(Debug, Default)]
struct StructuredQueryCacheInner {
    regexes: HashMap<String, Result<Arc<regex::Regex>, String>>,
    regex_scan_results: HashMap<(usize, usize, Option<String>, String), Option<EqBucket>>,
    eq_indices: HashMap<(usize, usize, String), EqIndexState>,
    eq_indexed_tables: usize,
    eq_indexed_entries: usize,
    predicate_scan_steps: usize,
    predicate_scan_bytes: usize,
    lookup_steps: usize,
    lookup_bytes: usize,
    extracted_memo: HashMap<usize, CompactEvidence>,
}

/// Per-file query cache shared across directives targeting the same parsed structured document:
/// memoizes compiled regexes, lazily indexes repeated `PredicateEq` array scans, bounds aggregate
/// predicate scans and selector lookups, and memoizes canonical `CompactEvidence` per `JsonValue`.
#[derive(Debug)]
pub(crate) struct StructuredQueryCache {
    has_typed_yaml_keys: bool,
    inner: Mutex<StructuredQueryCacheInner>,
}

impl Default for StructuredQueryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl StructuredQueryCache {
    pub(crate) fn new() -> Self {
        Self::with_typed_yaml_keys(true)
    }

    pub(crate) fn with_typed_yaml_keys(has_typed_yaml_keys: bool) -> Self {
        Self {
            has_typed_yaml_keys,
            inner: Mutex::new(StructuredQueryCacheInner::default()),
        }
    }

    pub(super) const fn has_typed_yaml_keys(&self) -> bool {
        self.has_typed_yaml_keys
    }

    pub(super) fn get_memo(&self, node_ptr: usize) -> Option<CompactEvidence> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extracted_memo
            .get(&node_ptr)
            .cloned()
    }

    pub(super) fn insert_memo(&self, node_ptr: usize, ev: CompactEvidence) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.extracted_memo.len() < MAX_EXTRACTED_MEMO_ENTRIES {
            guard.extracted_memo.insert(node_ptr, ev);
        }
    }

    pub(super) fn charge_predicate_scan(
        &self,
        steps: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        charge_scan_steps_locked(&mut guard, steps, target_label)
    }

    pub(super) fn charge_predicate_bytes(
        &self,
        bytes: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        charge_scan_bytes_locked(&mut guard, bytes, target_label)
    }

    pub(super) fn charge_lookup_work(
        &self,
        steps: usize,
        bytes: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.lookup_steps = guard.lookup_steps.saturating_add(steps);
        if guard.lookup_steps > MAX_LOOKUP_STEPS_PER_FILE {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "structured config selector lookup exceeds maximum of {MAX_LOOKUP_STEPS_PER_FILE} steps per file"
                ),
            ));
        }
        guard.lookup_bytes = guard.lookup_bytes.saturating_add(bytes);
        if guard.lookup_bytes > MAX_LOOKUP_BYTES_PER_FILE {
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "structured config selector lookup exceeds maximum of {MAX_LOOKUP_BYTES_PER_FILE} bytes per file"
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn lookup_regex_scan(
        &self,
        arr: &[JsonValue],
        key: Option<&str>,
        pattern: &str,
        target_label: &str,
    ) -> Result<RegexScanMemo, ClaimLockError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let lookup_key = (
            arr.as_ptr() as usize,
            arr.len(),
            key.map(str::to_owned),
            pattern.to_owned(),
        );
        if let Some(&bucket) = guard.regex_scan_results.get(&lookup_key) {
            charge_scan_steps_locked(&mut guard, 1, target_label)?;
            return Ok(RegexScanMemo::Hit(bucket));
        }
        Ok(RegexScanMemo::Miss)
    }

    pub(super) fn insert_regex_scan(
        &self,
        arr: &[JsonValue],
        key: Option<&str>,
        pattern: &str,
        bucket: Option<EqBucket>,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.regex_scan_results.len() < MAX_REGEX_SCAN_MEMO_ENTRIES {
            guard.regex_scan_results.insert(
                (
                    arr.as_ptr() as usize,
                    arr.len(),
                    key.map(str::to_owned),
                    pattern.to_owned(),
                ),
                bucket,
            );
        }
    }

    pub(super) fn get_or_compile_regex(
        &self,
        pattern: &str,
        target_label: &str,
        predicate_desc: &str,
    ) -> Result<Arc<regex::Regex>, ClaimLockError> {
        {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = guard.regexes.get(pattern) {
                return format_regex_result(cached, target_label, predicate_desc);
            }
            if guard.regexes.len() >= MAX_DISTINCT_REGEXES_PER_FILE {
                return Err(regex_budget_error(target_label));
            }
        }

        let compiled = compile_bounded_regex_raw(pattern);
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.regexes.get(pattern) {
            return format_regex_result(existing, target_label, predicate_desc);
        }
        if guard.regexes.len() >= MAX_DISTINCT_REGEXES_PER_FILE {
            return Err(regex_budget_error(target_label));
        }
        let result = format_regex_result(&compiled, target_label, predicate_desc);
        guard.regexes.insert(pattern.to_owned(), compiled);
        result
    }

    pub(super) fn mark_predicate_eq_ambiguous(&self, arr: &[JsonValue], key: &str, detail: &str) {
        if arr.len() < PREDICATE_EQ_INDEX_MIN_LEN {
            return;
        }
        let map_key = (arr.as_ptr() as usize, arr.len(), key.to_owned());
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.eq_indices.contains_key(&map_key)
            || guard.eq_indices.len() < MAX_TRACKED_EQ_SCAN_KEYS
        {
            guard
                .eq_indices
                .insert(map_key, EqIndexState::Ambiguous(detail.to_owned()));
        }
    }

    pub(super) fn lookup_or_build_predicate_eq(
        &self,
        arr: &[JsonValue],
        key: &str,
        expected: &str,
        target_label: &str,
    ) -> Result<PredicateEqLookup, ClaimLockError> {
        if arr.len() < PREDICATE_EQ_INDEX_MIN_LEN {
            return Ok(PredicateEqLookup::FallbackScan);
        }
        let map_key = (arr.as_ptr() as usize, arr.len(), key.to_owned());
        let should_build = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.eq_indices.get(&map_key) {
                Some(EqIndexState::Indexed(index)) => {
                    let hit = index.get(expected).copied();
                    charge_scan_steps_locked(&mut guard, 1, target_label)?;
                    return Ok(PredicateEqLookup::Indexed(hit));
                }
                Some(EqIndexState::Ambiguous(detail)) => {
                    return Err(ClaimLockError::target_resolution(
                        IssueKind::AmbiguousTarget,
                        target_label,
                        detail.clone(),
                    ));
                }
                Some(EqIndexState::Unindexed) => {
                    return Ok(PredicateEqLookup::FallbackScan);
                }
                Some(EqIndexState::ScannedOnce) => {
                    let can_build = guard.eq_indexed_tables < MAX_EQ_INDEX_TABLES
                        && guard.eq_indexed_entries.saturating_add(arr.len())
                            <= MAX_EQ_INDEX_ENTRIES;
                    if can_build {
                        charge_scan_steps_locked(&mut guard, arr.len(), target_label)?;
                        true
                    } else {
                        guard.eq_indices.insert(map_key, EqIndexState::Unindexed);
                        return Ok(PredicateEqLookup::FallbackScan);
                    }
                }
                None => {
                    if guard.eq_indices.len() < MAX_TRACKED_EQ_SCAN_KEYS {
                        guard.eq_indices.insert(map_key, EqIndexState::ScannedOnce);
                    }
                    return Ok(PredicateEqLookup::FallbackScan);
                }
            }
        };

        if !should_build {
            return Ok(PredicateEqLookup::FallbackScan);
        }

        let built = match build_predicate_eq_index(arr, key, self, target_label) {
            Ok(index) => index,
            Err(ClaimLockError::TargetResolution {
                kind: IssueKind::AmbiguousTarget,
                target,
                detail,
            }) => {
                let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                guard
                    .eq_indices
                    .insert(map_key, EqIndexState::Ambiguous(detail.clone()));
                return Err(ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    target,
                    detail,
                });
            }
            Err(err) => return Err(err),
        };
        let hit = built.get(expected).copied();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(
            guard.eq_indices.get(&map_key),
            Some(EqIndexState::Indexed(_))
        ) && guard.eq_indexed_tables < MAX_EQ_INDEX_TABLES
            && guard.eq_indexed_entries.saturating_add(built.len()) <= MAX_EQ_INDEX_ENTRIES
        {
            guard.eq_indexed_tables += 1;
            guard.eq_indexed_entries = guard.eq_indexed_entries.saturating_add(built.len().max(1));
            guard
                .eq_indices
                .insert(map_key, EqIndexState::Indexed(built));
        }
        Ok(PredicateEqLookup::Indexed(hit))
    }
}

pub(super) struct PredicateByteCharger<'a> {
    cache: Option<&'a StructuredQueryCache>,
    target_label: &'a str,
    pending: usize,
}

impl<'a> PredicateByteCharger<'a> {
    pub(super) const fn new(
        cache: Option<&'a StructuredQueryCache>,
        target_label: &'a str,
    ) -> Self {
        Self {
            cache,
            target_label,
            pending: 0,
        }
    }

    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), ClaimLockError> {
        let Some(cache) = self.cache else {
            return Ok(());
        };
        self.pending = self.pending.saturating_add(bytes);
        if self.pending >= PREDICATE_BYTE_CHARGE_CHUNK {
            let to_charge = std::mem::take(&mut self.pending);
            cache.charge_predicate_bytes(to_charge, self.target_label)?;
        }
        Ok(())
    }

    pub(super) fn flush(mut self) -> Result<(), ClaimLockError> {
        if self.pending > 0
            && let Some(cache) = self.cache
        {
            let to_charge = std::mem::take(&mut self.pending);
            cache.charge_predicate_bytes(to_charge, self.target_label)?;
        }
        Ok(())
    }
}

fn charge_scan_steps_locked(
    guard: &mut StructuredQueryCacheInner,
    steps: usize,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    guard.predicate_scan_steps = guard.predicate_scan_steps.saturating_add(steps);
    if guard.predicate_scan_steps > MAX_PREDICATE_SCAN_STEPS_PER_FILE {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!(
                "structured config predicate scan exceeds maximum of {MAX_PREDICATE_SCAN_STEPS_PER_FILE} element evaluations per file"
            ),
        ));
    }
    Ok(())
}

fn charge_scan_bytes_locked(
    guard: &mut StructuredQueryCacheInner,
    bytes: usize,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    guard.predicate_scan_bytes = guard.predicate_scan_bytes.saturating_add(bytes);
    if guard.predicate_scan_bytes > MAX_PREDICATE_SCAN_BYTES_PER_FILE {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!(
                "structured config predicate scan exceeds maximum of {MAX_PREDICATE_SCAN_BYTES_PER_FILE} bytes per file"
            ),
        ));
    }
    Ok(())
}

fn regex_budget_error(target_label: &str) -> ClaimLockError {
    ClaimLockError::broken_target(
        target_label,
        format!(
            "structured config exceeds maximum of {MAX_DISTINCT_REGEXES_PER_FILE} distinct regex predicates per file"
        ),
    )
}

fn format_regex_result(
    res: &Result<Arc<regex::Regex>, String>,
    target_label: &str,
    predicate_desc: &str,
) -> Result<Arc<regex::Regex>, ClaimLockError> {
    match res {
        Ok(re) => Ok(Arc::clone(re)),
        Err(raw_err) => Err(ClaimLockError::broken_target(
            target_label,
            format!("invalid regex predicate {predicate_desc}: {raw_err}"),
        )),
    }
}

pub(super) fn compile_bounded_regex_raw(pattern: &str) -> Result<Arc<regex::Regex>, String> {
    regex::RegexBuilder::new(pattern)
        .size_limit(MAX_REGEX_SIZE_BYTES)
        .dfa_size_limit(MAX_REGEX_SIZE_BYTES)
        .build()
        .map(Arc::new)
        .map_err(|err| err.to_string())
}

fn build_predicate_eq_index(
    arr: &[JsonValue],
    key: &str,
    cache: &StructuredQueryCache,
    target_label: &str,
) -> Result<HashMap<String, EqBucket>, ClaimLockError> {
    let field_lookup = FieldLookup::new(key, cache.has_typed_yaml_keys());
    let key_cost = key.len();
    let mut byte_budget = PredicateByteCharger::new(Some(cache), target_label);
    let mut index = HashMap::new();
    for (idx, elem) in arr.iter().enumerate() {
        if elem.as_object().is_some_and(|o| !o.is_empty()) {
            byte_budget.charge(key_cost)?;
        }
        let Some(field) = field_lookup.get(elem, target_label)? else {
            continue;
        };
        let Some(val_str) = json_scalar_as_cow(field) else {
            continue;
        };
        byte_budget.charge(val_str.len())?;
        match index.entry(val_str.into_owned()) {
            Entry::Vacant(vacant) => {
                vacant.insert(EqBucket::One(idx));
            }
            Entry::Occupied(mut occupied) => match *occupied.get() {
                EqBucket::One(first) => {
                    *occupied.get_mut() = EqBucket::Many { first, count: 2 };
                }
                EqBucket::Many { first, count } => {
                    *occupied.get_mut() = EqBucket::Many {
                        first,
                        count: count + 1,
                    };
                }
            },
        }
    }
    byte_budget.flush()?;
    Ok(index)
}

#[derive(Debug)]
pub(crate) struct StructuredCachedFile {
    root: Box<JsonValue>,
    cache: StructuredQueryCache,
}

impl StructuredCachedFile {
    #[cfg(test)]
    pub(crate) fn new(root: JsonValue) -> Self {
        Self::with_typed_yaml_keys(root, true)
    }

    pub(crate) fn with_typed_yaml_keys(root: JsonValue, has_typed_yaml_keys: bool) -> Self {
        Self {
            root: Box::new(root),
            cache: StructuredQueryCache::with_typed_yaml_keys(has_typed_yaml_keys),
        }
    }

    pub(crate) fn extract(
        &self,
        target_label: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
        allow_singleton_predicate: bool,
    ) -> Result<EvidenceResult, ClaimLockError> {
        extract_from_json_with_cache(
            &self.root,
            Some(&self.cache),
            target_label,
            selector,
            slice_kind,
            allow_singleton_predicate,
        )
    }

    pub(crate) fn extract_compact(
        &self,
        target_label: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
        allow_singleton_predicate: bool,
    ) -> Result<CompactEvidence, ClaimLockError> {
        let selected = select_json_target(
            &self.root,
            Some(&self.cache),
            target_label,
            selector,
            slice_kind,
            allow_singleton_predicate,
        )?;
        if slice_kind == SliceKind::Exists {
            return Ok(CompactEvidence::from(make_evidence(
                "exists".to_owned(),
                None,
            )));
        }
        let ptr = std::ptr::from_ref(selected) as usize;
        if let Some(hit) = self.cache.get_memo(ptr) {
            return Ok(hit);
        }
        let ev = materialize_json_evidence(selected, target_label)?;
        let compact = CompactEvidence::from(ev);
        self.cache.insert_memo(ptr, compact.clone());
        Ok(compact)
    }
}

fn select_json_target<'a>(
    root_val: &'a JsonValue,
    cache: Option<&StructuredQueryCache>,
    target_label: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    allow_singleton_predicate: bool,
) -> Result<&'a JsonValue, ClaimLockError> {
    match selector {
        Some(sel) => {
            let segments = parse_key_path(sel)
                .map_err(|detail| ClaimLockError::broken_target(target_label, detail))?;
            lookup_json_path_cached(
                root_val,
                &segments,
                slice_kind,
                target_label,
                allow_singleton_predicate,
                cache,
            )
        }
        None => Ok(root_val),
    }
}

fn materialize_json_evidence(
    selected: &JsonValue,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    let canonical = serde_json::to_string(selected).map_err(|err| {
        ClaimLockError::broken_target(target_label, format!("failed to canonicalize value: {err}"))
    })?;
    if (selected.is_object() || selected.is_array())
        && let Some(pretty) = pretty_json_snapshot_prefix(selected)
    {
        return Ok(make_evidence(canonical, Some(pretty)));
    }
    Ok(make_evidence_self(canonical))
}

pub(super) fn extract_from_json_with_cache(
    root_val: &JsonValue,
    cache: Option<&StructuredQueryCache>,
    target_label: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    allow_singleton_predicate: bool,
) -> Result<EvidenceResult, ClaimLockError> {
    let selected = select_json_target(
        root_val,
        cache,
        target_label,
        selector,
        slice_kind,
        allow_singleton_predicate,
    )?;

    if slice_kind == SliceKind::Exists {
        return Ok(make_evidence("exists".to_owned(), None));
    }

    materialize_json_evidence(selected, target_label)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/cache.rs"]
mod tests;
