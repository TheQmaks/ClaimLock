use std::borrow::Cow;
use std::sync::Arc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::errors::ClaimLockError;
use crate::models::{IssueKind, SliceKind};

use super::cache::{
    PredicateByteCharger, PredicateEqLookup, RegexScanMemo, StructuredQueryCache, bucket_to_match,
    compile_bounded_regex_raw, scan_predicate_matches,
};
#[cfg(test)]
use super::selector::MAX_REGEX_PREDICATES;
use super::selector::{KeySegment, MAX_KEY_PATH_SEGMENTS};
#[cfg(test)]
use super::selector::{MAX_SELECTOR_BYTES, parse_key_path};

const MAX_LOOKUP_BACKTRACK_STEPS: usize = 256;
const MAX_LOOKUP_STEPS_PER_QUERY: usize = 16_384;
const MAX_LOOKUP_BYTES_PER_QUERY: usize = 1024 * 1024;
const LOOKUP_STEP_CHARGE_CHUNK: usize = 256;
const LOOKUP_BYTE_CHARGE_CHUNK: usize = 16 * 1024;

pub(super) struct FieldLookup<'a> {
    key: &'a str,
    yaml_typed: Option<Cow<'static, str>>,
}

impl<'a> FieldLookup<'a> {
    pub(super) fn new(key: &'a str, allow_typed_yaml_keys: bool) -> Self {
        let yaml_typed = allow_typed_yaml_keys
            .then(|| typed_yaml_key_alias(key))
            .flatten();
        Self { key, yaml_typed }
    }

    pub(super) fn get<'v>(
        &self,
        elem: &'v JsonValue,
        target_label: &str,
    ) -> Result<Option<&'v JsonValue>, ClaimLockError> {
        let Some(obj) = elem.as_object().filter(|o| !o.is_empty()) else {
            return Ok(None);
        };
        let str_hit = obj.get(self.key);
        let typed_hit = self
            .yaml_typed
            .as_deref()
            .filter(|_| obj_may_have_typed_yaml_key(obj))
            .and_then(|yk| obj.get(yk));
        if str_hit.is_some() && typed_hit.is_some() {
            let k = self.key;
            return Err(ClaimLockError::target_resolution(
                IssueKind::AmbiguousTarget,
                target_label,
                format!(
                    "predicate key '{k}' matches both string key \"{k}\" and typed YAML key in the same mapping"
                ),
            ));
        }
        Ok(str_hit.or(typed_hit))
    }
}

pub(super) fn json_scalar_as_cow(field: &JsonValue) -> Option<Cow<'_, str>> {
    match field {
        JsonValue::String(s) => Some(Cow::Borrowed(s.as_str())),
        JsonValue::Number(n) => Some(Cow::Borrowed(n.as_str())),
        JsonValue::Bool(b) => Some(Cow::Borrowed(if *b { "true" } else { "false" })),
        JsonValue::Null => Some(Cow::Borrowed("null")),
        JsonValue::Array(_) | JsonValue::Object(_) => None,
    }
}

fn is_yaml_numeric_key(key: &str) -> bool {
    key.as_bytes()
        .first()
        .is_some_and(|&b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'))
        || key.eq_ignore_ascii_case("nan")
        || key.eq_ignore_ascii_case("inf")
}

fn typed_yaml_key_alias(key: &str) -> Option<Cow<'static, str>> {
    match key {
        "null" => Some(Cow::Borrowed("$yaml_null")),
        "true" => Some(Cow::Borrowed("$yaml_bool:true")),
        "false" => Some(Cow::Borrowed("$yaml_bool:false")),
        _ if is_yaml_numeric_key(key) => Some(Cow::Owned(format!("$yaml_number:{key}"))),
        _ => None,
    }
}

fn obj_may_have_typed_yaml_key(obj: &JsonMap<String, JsonValue>) -> bool {
    obj.keys()
        .next()
        .is_some_and(|first| first.as_bytes().first().is_none_or(|&b| b <= b'$'))
}

fn lookup_typed_yaml_key_with_buf<'a>(
    obj: &'a JsonMap<String, JsonValue>,
    key: &str,
    buf: &mut String,
) -> Option<&'a JsonValue> {
    if !obj_may_have_typed_yaml_key(obj) {
        return None;
    }
    match key {
        "null" => obj.get("$yaml_null"),
        "true" => obj.get("$yaml_bool:true"),
        "false" => obj.get("$yaml_bool:false"),
        _ if is_yaml_numeric_key(key) => {
            buf.clear();
            buf.push_str("$yaml_number:");
            buf.push_str(key);
            obj.get(buf.as_str())
        }
        _ => None,
    }
}

fn lookup_typed_yaml_key<'a>(
    obj: &'a JsonMap<String, JsonValue>,
    key: &str,
) -> Option<&'a JsonValue> {
    obj_may_have_typed_yaml_key(obj)
        .then(|| typed_yaml_key_alias(key).and_then(|yk| obj.get(yk.as_ref())))
        .flatten()
}

#[derive(Clone, Copy)]
struct LookupContext<'a> {
    segments: &'a [KeySegment],
    slice_kind: SliceKind,
    target_label: &'a str,
    allow_singleton_predicate: bool,
}

struct LookupState<'c> {
    backtrack_budget: usize,
    allow_typed_yaml_keys: bool,
    lookup_steps: usize,
    lookup_bytes: usize,
    pending_steps: usize,
    pending_bytes: usize,
    budget_exceeded: bool,
    compiled_regexes: Vec<Option<Result<Arc<regex::Regex>, String>>>,
    shared_cache: Option<&'c StructuredQueryCache>,
    #[cfg(test)]
    regex_compilations: usize,
}

impl<'c> LookupState<'c> {
    #[cfg(test)]
    fn new(segment_count: usize) -> Self {
        Self::with_cache(segment_count, None)
    }

    fn with_cache(segment_count: usize, shared_cache: Option<&'c StructuredQueryCache>) -> Self {
        Self {
            backtrack_budget: MAX_LOOKUP_BACKTRACK_STEPS,
            allow_typed_yaml_keys: shared_cache
                .is_none_or(StructuredQueryCache::has_typed_yaml_keys),
            lookup_steps: 0,
            lookup_bytes: 0,
            pending_steps: 0,
            pending_bytes: 0,
            budget_exceeded: false,
            compiled_regexes: vec![None; segment_count],
            shared_cache,
            #[cfg(test)]
            regex_compilations: 0,
        }
    }

    fn charge_lookup_work(
        &mut self,
        steps: usize,
        bytes: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        self.lookup_steps = self.lookup_steps.saturating_add(steps);
        if self.lookup_steps > MAX_LOOKUP_STEPS_PER_QUERY {
            self.budget_exceeded = true;
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "structured config selector lookup exceeds maximum of {MAX_LOOKUP_STEPS_PER_QUERY} steps"
                ),
            ));
        }
        self.lookup_bytes = self.lookup_bytes.saturating_add(bytes);
        if self.lookup_bytes > MAX_LOOKUP_BYTES_PER_QUERY {
            self.budget_exceeded = true;
            return Err(ClaimLockError::broken_target(
                target_label,
                format!(
                    "structured config selector lookup exceeds maximum of {MAX_LOOKUP_BYTES_PER_QUERY} bytes"
                ),
            ));
        }
        if let Some(cache) = self.shared_cache {
            self.pending_steps = self.pending_steps.saturating_add(steps);
            self.pending_bytes = self.pending_bytes.saturating_add(bytes);
            if self.pending_steps >= LOOKUP_STEP_CHARGE_CHUNK
                || self.pending_bytes >= LOOKUP_BYTE_CHARGE_CHUNK
            {
                let flush_steps = std::mem::take(&mut self.pending_steps);
                let flush_bytes = std::mem::take(&mut self.pending_bytes);
                if let Err(err) = cache.charge_lookup_work(flush_steps, flush_bytes, target_label) {
                    self.budget_exceeded = true;
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn flush_lookup_work(&mut self, target_label: &str) -> Result<(), ClaimLockError> {
        if let Some(cache) = self.shared_cache
            && (self.pending_steps > 0 || self.pending_bytes > 0)
        {
            let flush_steps = std::mem::take(&mut self.pending_steps);
            let flush_bytes = std::mem::take(&mut self.pending_bytes);
            if let Err(err) = cache.charge_lookup_work(flush_steps, flush_bytes, target_label) {
                self.budget_exceeded = true;
                return Err(err);
            }
        }
        Ok(())
    }

    fn get_or_compile_regex(
        &mut self,
        seg_idx: usize,
        pattern: &str,
        target_label: &str,
        predicate_desc: &str,
    ) -> Result<Arc<regex::Regex>, ClaimLockError> {
        let slot = self.compiled_regexes.get_mut(seg_idx).ok_or_else(|| {
            ClaimLockError::broken_target(
                target_label,
                format!("regex cache index {seg_idx} out of bounds"),
            )
        })?;
        if let Some(cached) = slot {
            return match cached {
                Ok(re) => Ok(Arc::clone(re)),
                Err(detail) => Err(ClaimLockError::broken_target(target_label, detail.clone())),
            };
        }
        if let Some(cache) = self.shared_cache {
            let res = cache.get_or_compile_regex(pattern, target_label, predicate_desc);
            if let Ok(ref re) = res {
                *slot = Some(Ok(Arc::clone(re)));
            }
            return res;
        }
        #[cfg(test)]
        {
            self.regex_compilations += 1;
        }
        let compiled = compile_bounded_regex_raw(pattern)
            .map_err(|err| format!("invalid regex predicate {predicate_desc}: {err}"));
        let result = match &compiled {
            Ok(re) => Ok(Arc::clone(re)),
            Err(detail) => Err(ClaimLockError::broken_target(target_label, detail.clone())),
        };
        *slot = Some(compiled);
        result
    }
}

#[cfg(test)]
pub(super) fn lookup_json_path<'a>(
    root: &'a JsonValue,
    segments: &[KeySegment],
    slice_kind: SliceKind,
    target_label: &str,
    allow_singleton_predicate: bool,
) -> Result<&'a JsonValue, ClaimLockError> {
    lookup_json_path_cached(
        root,
        segments,
        slice_kind,
        target_label,
        allow_singleton_predicate,
        None,
    )
}

pub(super) fn lookup_json_path_cached<'a>(
    root: &'a JsonValue,
    segments: &[KeySegment],
    slice_kind: SliceKind,
    target_label: &str,
    allow_singleton_predicate: bool,
    shared_cache: Option<&StructuredQueryCache>,
) -> Result<&'a JsonValue, ClaimLockError> {
    if segments.len() > MAX_KEY_PATH_SEGMENTS {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("key path exceeds maximum of {MAX_KEY_PATH_SEGMENTS} segments"),
        ));
    }
    let ctx = LookupContext {
        segments,
        slice_kind,
        target_label,
        allow_singleton_predicate,
    };
    let mut state = LookupState::with_cache(segments.len(), shared_cache);
    let result = lookup_json_path_from(root, 0, ctx, &mut state);
    state.flush_lookup_work(target_label)?;
    result
}

fn is_broken_resolution(err: &ClaimLockError) -> bool {
    matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    )
}

fn lookup_json_path_from<'a>(
    current: &'a JsonValue,
    seg_idx: usize,
    ctx: LookupContext<'_>,
    state: &mut LookupState<'_>,
) -> Result<&'a JsonValue, ClaimLockError> {
    let Some(segment) = ctx.segments.get(seg_idx) else {
        return Ok(current);
    };
    state.charge_lookup_work(1, 0, ctx.target_label)?;
    let is_last = seg_idx + 1 == ctx.segments.len();
    match segment {
        KeySegment::QuotedKey(key) => {
            let next = current
                .as_object()
                .and_then(|obj| {
                    obj.get(key).or_else(|| {
                        state
                            .allow_typed_yaml_keys
                            .then(|| lookup_typed_yaml_key(obj, key))
                            .flatten()
                    })
                })
                .ok_or_else(|| {
                    ClaimLockError::broken_target(
                        ctx.target_label,
                        format!("key '{key}' not found"),
                    )
                })?;
            lookup_json_path_from(next, seg_idx + 1, ctx, state)
        }
        KeySegment::Key(key) => {
            lookup_unquoted_key_with_backtrack(current, key, seg_idx, ctx, state)
        }
        KeySegment::Index(idx) => {
            let Some(next) = current.as_array().and_then(|arr| arr.get(*idx)) else {
                return Err(ClaimLockError::broken_target(
                    ctx.target_label,
                    format!("array index [{idx}] out of bounds"),
                ));
            };
            lookup_json_path_from(next, seg_idx + 1, ctx, state)
        }
        predicate => {
            let next = eval_predicate(current, predicate, seg_idx, is_last, ctx, state)?;
            lookup_json_path_from(next, seg_idx + 1, ctx, state)
        }
    }
}

fn lookup_unquoted_key_with_backtrack<'a>(
    current: &'a JsonValue,
    key: &str,
    seg_idx: usize,
    ctx: LookupContext<'_>,
    state: &mut LookupState<'_>,
) -> Result<&'a JsonValue, ClaimLockError> {
    let Some(obj) = current.as_object() else {
        return Err(ClaimLockError::broken_target(
            ctx.target_label,
            format!("key '{key}' not found"),
        ));
    };

    let mut first_err: Option<ClaimLockError> = None;
    let str_hit = obj.get(key);
    let typed_hit = state
        .allow_typed_yaml_keys
        .then(|| lookup_typed_yaml_key(obj, key))
        .flatten();
    let mut direct_ambig = false;
    let direct_hit = if str_hit.is_some() && typed_hit.is_some() {
        direct_ambig = true;
        first_err = Some(ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            ctx.target_label,
            format!(
                "key '{key}' matches both string key \"{key}\" and typed YAML key in the same mapping; quote the key (e.g. [\"{key}\"]) to select the string key"
            ),
        ));
        false
    } else if let Some(next) = str_hit.or(typed_hit) {
        match lookup_json_path_from(next, seg_idx + 1, ctx, state) {
            Ok(found) => return Ok(found),
            Err(err) if state.budget_exceeded || !is_broken_resolution(&err) => return Err(err),
            Err(err) => first_err = Some(err),
        }
        true
    } else {
        false
    };

    if obj.is_empty() || (obj.len() == 1 && direct_hit) {
        return Err(first_err.unwrap_or_else(|| {
            ClaimLockError::broken_target(ctx.target_label, format!("key '{key}' not found"))
        }));
    }

    for cand in dotted_key_candidates_budgeted(obj, ctx.segments, seg_idx, ctx.target_label, state)?
    {
        match cand {
            DottedCandidate::Ambiguous(ambig_key) => {
                return Err(ClaimLockError::target_resolution(
                    IssueKind::AmbiguousTarget,
                    ctx.target_label,
                    format!(
                        "key '{ambig_key}' matches both string key \"{ambig_key}\" and typed YAML key in the same mapping"
                    ),
                ));
            }
            DottedCandidate::Found(next, next_idx) => {
                if state.backtrack_budget == 0 {
                    break;
                }
                state.backtrack_budget -= 1;
                match lookup_json_path_from(next, next_idx, ctx, state) {
                    Ok(found) => return Ok(found),
                    Err(err) if state.budget_exceeded || !is_broken_resolution(&err) => {
                        return Err(err);
                    }
                    Err(err) if !direct_ambig && first_err.is_none() => first_err = Some(err),
                    Err(_) => {}
                }
            }
        }
    }

    Err(first_err.unwrap_or_else(|| {
        ClaimLockError::broken_target(ctx.target_label, format!("key '{key}' not found"))
    }))
}

enum DottedCandidate<'a> {
    Found(&'a JsonValue, usize),
    Ambiguous(String),
}

#[cfg(test)]
fn dotted_key_candidates<'a>(
    obj: &'a JsonMap<String, JsonValue>,
    segments: &[KeySegment],
    start_idx: usize,
) -> Vec<(&'a JsonValue, usize)> {
    let mut state = LookupState::new(segments.len());
    dotted_key_candidates_budgeted(obj, segments, start_idx, "test", &mut state)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| match c {
            DottedCandidate::Found(v, i) => Some((v, i)),
            DottedCandidate::Ambiguous(_) => None,
        })
        .collect()
}

fn dotted_key_candidates_budgeted<'a>(
    obj: &'a JsonMap<String, JsonValue>,
    segments: &[KeySegment],
    start_idx: usize,
    target_label: &str,
    state: &mut LookupState<'_>,
) -> Result<Vec<DottedCandidate<'a>>, ClaimLockError> {
    let Some(KeySegment::Key(first)) = segments.get(start_idx) else {
        return Ok(Vec::new());
    };
    if !matches!(segments.get(start_idx + 1), Some(KeySegment::Key(_))) {
        return Ok(Vec::new());
    }

    let check_yaml = state.allow_typed_yaml_keys && obj_may_have_typed_yaml_key(obj);
    let mut yaml_buf = String::new();
    let mut joined = String::with_capacity(first.len().saturating_add(16));
    joined.push_str(first);
    let mut matches = Vec::new();
    for (offset, seg) in segments[start_idx + 1..]
        .iter()
        .take(MAX_KEY_PATH_SEGMENTS)
        .enumerate()
    {
        let KeySegment::Key(part) = seg else {
            break;
        };
        joined.push('.');
        joined.push_str(part);
        state.charge_lookup_work(1, joined.len(), target_label)?;
        let str_hit = obj.get(&joined);
        let typed_hit = check_yaml
            .then(|| lookup_typed_yaml_key_with_buf(obj, &joined, &mut yaml_buf))
            .flatten();
        if str_hit.is_some() && typed_hit.is_some() {
            matches.push(DottedCandidate::Ambiguous(joined.clone()));
        } else if let Some(val) = str_hit.or(typed_hit) {
            matches.push(DottedCandidate::Found(val, start_idx + offset + 2));
        }
    }
    matches.reverse();
    Ok(matches)
}

fn eval_predicate<'a>(
    current: &'a JsonValue,
    predicate: &KeySegment,
    seg_idx: usize,
    is_last: bool,
    ctx: LookupContext<'_>,
    state: &mut LookupState<'_>,
) -> Result<&'a JsonValue, ClaimLockError> {
    let desc = match predicate {
        KeySegment::PredicateEq { key, value } => format!("[{key}={value:?}]"),
        KeySegment::PredicateRegex(pattern) => format!("[~={pattern:?}]"),
        KeySegment::PredicateKeyRegex { key, pattern } => format!("[{key}~={pattern:?}]"),
        KeySegment::Key(_) | KeySegment::QuotedKey(_) | KeySegment::Index(_) => unreachable!(),
    };
    let arr = predicate_candidates(current, ctx, &desc)?;
    let (first, count) = match predicate {
        KeySegment::PredicateEq { key, value } => {
            eval_predicate_eq(arr, key, value, ctx.target_label, state)?
        }
        KeySegment::PredicateRegex(pattern) => {
            eval_predicate_regex(arr, None, pattern, seg_idx, ctx.target_label, &desc, state)?
        }
        KeySegment::PredicateKeyRegex { key, pattern } => eval_predicate_regex(
            arr,
            Some(key),
            pattern,
            seg_idx,
            ctx.target_label,
            &desc,
            state,
        )?,
        KeySegment::Key(_) | KeySegment::QuotedKey(_) | KeySegment::Index(_) => unreachable!(),
    };
    resolve_predicate_match_summary(first, count, is_last, ctx, &desc)
}

fn eval_predicate_eq<'a>(
    arr: &'a [JsonValue],
    key: &str,
    value: &str,
    target_label: &str,
    state: &mut LookupState<'_>,
) -> Result<(Option<&'a JsonValue>, usize), ClaimLockError> {
    if arr.is_empty() {
        return Ok((None, 0));
    }
    if let Some(cache) = state.shared_cache
        && let PredicateEqLookup::Indexed(bucket) =
            cache.lookup_or_build_predicate_eq(arr, key, value, target_label)?
    {
        return Ok(bucket_to_match(arr, bucket));
    }
    if let Some(cache) = state.shared_cache {
        cache.charge_predicate_scan(arr.len(), target_label)?;
    }
    let field_lookup = FieldLookup::new(key, state.allow_typed_yaml_keys);
    let key_cost = key.len();
    let mut byte_budget = PredicateByteCharger::new(state.shared_cache, target_label);
    let bucket = scan_predicate_matches(arr, |elem| {
        if elem.as_object().is_some_and(|o| !o.is_empty()) {
            byte_budget.charge(key_cost)?;
        }
        let Some(v) = field_lookup
            .get(elem, target_label)?
            .and_then(json_scalar_as_cow)
        else {
            return Ok(false);
        };
        byte_budget.charge(v.len().min(value.len()))?;
        Ok(v == value)
    })
    .inspect_err(|err| {
        if let ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            detail,
            ..
        } = err
            && let Some(cache) = state.shared_cache
        {
            cache.mark_predicate_eq_ambiguous(arr, key, detail);
        }
    })?;
    byte_budget.flush()?;
    Ok(bucket_to_match(arr, bucket))
}

fn eval_predicate_regex<'a>(
    arr: &'a [JsonValue],
    key: Option<&str>,
    pattern: &str,
    seg_idx: usize,
    target_label: &str,
    desc: &str,
    state: &mut LookupState<'_>,
) -> Result<(Option<&'a JsonValue>, usize), ClaimLockError> {
    let re = state.get_or_compile_regex(seg_idx, pattern, target_label, desc)?;
    if arr.is_empty() {
        return Ok((None, 0));
    }
    if let Some(cache) = state.shared_cache {
        if let RegexScanMemo::Hit(bucket) =
            cache.lookup_regex_scan(arr, key, pattern, target_label)?
        {
            return Ok(bucket_to_match(arr, bucket));
        }
        cache.charge_predicate_scan(arr.len(), target_label)?;
    }
    let field_lookup = key.map(|k| FieldLookup::new(k, state.allow_typed_yaml_keys));
    let key_cost = key.map_or(0, str::len);
    let mut byte_budget = PredicateByteCharger::new(state.shared_cache, target_label);
    let bucket = scan_predicate_matches(arr, |elem| {
        let scalar = match &field_lookup {
            Some(lookup) => {
                if elem.as_object().is_some_and(|o| !o.is_empty()) {
                    byte_budget.charge(key_cost)?;
                }
                lookup.get(elem, target_label)?.and_then(json_scalar_as_cow)
            }
            None => json_scalar_as_cow(elem),
        };
        let Some(v) = scalar else {
            return Ok(false);
        };
        byte_budget.charge(v.len())?;
        Ok(re.is_match(&v))
    })?;
    byte_budget.flush()?;
    if let Some(cache) = state.shared_cache {
        cache.insert_regex_scan(arr, key, pattern, bucket);
    }
    Ok(bucket_to_match(arr, bucket))
}

fn predicate_candidates<'a>(
    val: &'a JsonValue,
    ctx: LookupContext<'_>,
    predicate_desc: &str,
) -> Result<&'a [JsonValue], ClaimLockError> {
    if let Some(arr) = val.as_array() {
        return Ok(arr.as_slice());
    }
    if ctx.allow_singleton_predicate {
        return Ok(std::slice::from_ref(val));
    }
    Err(ClaimLockError::broken_target(
        ctx.target_label,
        format!("predicate {predicate_desc} requires an array"),
    ))
}

fn resolve_predicate_match_summary<'a>(
    first: Option<&'a JsonValue>,
    count: usize,
    is_last: bool,
    ctx: LookupContext<'_>,
    predicate_desc: &str,
) -> Result<&'a JsonValue, ClaimLockError> {
    match (first, count) {
        (Some(matched), 1) => Ok(matched),
        (Some(matched), _) if is_last && ctx.slice_kind == SliceKind::Exists => Ok(matched),
        (None, _) | (_, 0) => Err(ClaimLockError::broken_target(
            ctx.target_label,
            format!("no array element matched predicate {predicate_desc}"),
        )),
        (_, total) => Err(ClaimLockError::target_resolution(
            IssueKind::AmbiguousTarget,
            ctx.target_label,
            format!("predicate {predicate_desc} matched {total} array elements (expected 1)"),
        )),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/query.rs"]
mod tests;
