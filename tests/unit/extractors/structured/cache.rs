use std::time::{Duration, Instant};

use serde_json::{Map as JsonMap, Value as JsonValue};

use super::*;
use crate::extractors::structured::parse_structured_to_json;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_structured_query_cache_memoizes_and_caps_distinct_regexes_and_rejects_heavy_unicode() {
    // Arrange: small JSON array with repeated + over-cap regex queries and heavy Unicode `\w{20}`
    let root = serde_json::json!({"items": [{"id": "svc-01"}, {"id": "svc-02"}]});
    let unicode_cached = StructuredCachedFile::new(root.clone());
    let cached = StructuredCachedFile::new(root);

    // Act: heavy Unicode NFA exceeds tightened 64 KiB regex size limit quickly
    let unicode_start = Instant::now();
    let unicode_err = unicode_cached
        .extract_compact(
            "cfg.json",
            Some(r#"items[id~="\w{20}"]"#),
            SliceKind::Value,
            false,
        )
        .unwrap_err();
    let unicode_elapsed = unicode_start.elapsed();

    // Act: repeated pattern compiles once and stays cached; exceeding MAX_DISTINCT_REGEXES_PER_FILE fails closed
    for i in 0..MAX_DISTINCT_REGEXES_PER_FILE {
        let sel = format!(r#"items[id~="^svc-01$|pat-{i}$"]"#);
        let ev = cached
            .extract_compact("cfg.json", Some(&sel), SliceKind::Value, false)
            .unwrap();
        assert!(ev.sig.starts_with("sha256:"));
    }
    // Re-querying an already-cached pattern still succeeds at the cap
    let cached_hit = cached
        .extract_compact(
            "cfg.json",
            Some(r#"items[id~="^svc-01$|pat-0$"]"#),
            SliceKind::Value,
            false,
        )
        .unwrap();
    // Introducing one more distinct pattern beyond the cap fails closed
    let over_cap_err = cached
        .extract_compact(
            "cfg.json",
            Some(r#"items[id~="^svc-01$|pat-over-cap$"]"#),
            SliceKind::Value,
            false,
        )
        .unwrap_err();

    // Assert
    assert!(matches!(
        unicode_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("invalid regex predicate")
    ));
    assert!(
        unicode_elapsed < Duration::from_millis(200),
        "heavy Unicode regex rejection took too long: {unicode_elapsed:?}"
    );
    assert!(cached_hit.sig.starts_with("sha256:"));
    assert!(matches!(
        over_cap_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("distinct regex predicates per file")
    ));
}

#[test]
fn test_structured_query_cache_lazy_predicate_eq_index_scales_and_preserves_ambiguity_and_yaml_keys()
 {
    // Arrange: 20,000-element array with unique IDs + 2 duplicate IDs + typed YAML-encoded keys
    let mut items = Vec::with_capacity(20_004);
    for i in 0..20_000usize {
        let mut obj = JsonMap::new();
        obj.insert("id".to_owned(), JsonValue::String(format!("k{i}")));
        obj.insert("$yaml_bool:true".to_owned(), JsonValue::from(i));
        items.push(JsonValue::Object(obj));
    }
    items.push(serde_json::json!({"id": "dup", "n": 1}));
    items.push(serde_json::json!({"id": "dup", "n": 2}));
    let cached = StructuredCachedFile::new(serde_json::json!({"items": items}));

    // Act: 2,000 PredicateEq lookups over 20,002 elements
    let start = Instant::now();
    for i in (0..20_000usize).step_by(10) {
        let sel = format!(r#"items[id="k{i}"].id"#);
        let ev = cached
            .extract_compact("big.json", Some(&sel), SliceKind::Value, false)
            .unwrap();
        assert_eq!(ev.snapshot.as_deref(), Some(format!("\"k{i}\"").as_str()));
    }
    let elapsed = start.elapsed();
    let dup_val_err = cached
        .extract_compact(
            "big.json",
            Some(r#"items[id="dup"]"#),
            SliceKind::Value,
            false,
        )
        .unwrap_err();
    let dup_exists_ok = cached
        .extract_compact(
            "big.json",
            Some(r#"items[id="dup"]"#),
            SliceKind::Exists,
            false,
        )
        .unwrap();
    let missing_err = cached
        .extract_compact(
            "big.json",
            Some(r#"items[id="absent"]"#),
            SliceKind::Value,
            false,
        )
        .unwrap_err();
    let yaml_first = cached
        .extract_compact(
            "big.yaml",
            Some(r#"items[true="7"].id"#),
            SliceKind::Value,
            false,
        )
        .unwrap();
    let yaml_second = cached
        .extract_compact(
            "big.yaml",
            Some(r#"items[true="42"].id"#),
            SliceKind::Value,
            false,
        )
        .unwrap();

    // Assert
    assert!(
        elapsed < Duration::from_millis(400),
        "took too long: {elapsed:?}"
    );
    assert!(
        matches!(dup_val_err, ClaimLockError::TargetResolution { kind: IssueKind::AmbiguousTarget, ref detail, .. } if detail.contains("matched 2 array elements"))
    );
    assert_eq!(dup_exists_ok.snapshot, None);
    assert!(
        matches!(missing_err, ClaimLockError::TargetResolution { kind: IssueKind::Broken, ref detail, .. } if detail.contains("no array element matched predicate"))
    );
    assert_eq!(yaml_first.snapshot.as_deref(), Some("\"k7\""));
    assert_eq!(yaml_second.snapshot.as_deref(), Some("\"k42\""));
}

#[test]
fn test_structured_cached_file_memoizes_aliased_raw_selectors_and_bounds_unindexed_scans() {
    // Arrange: large JSON payload under key `a` queried through distinct raw selector encodings
    let big_arr: Vec<JsonValue> = (0..10_000).map(JsonValue::from).collect();
    let raw = serde_json::to_string(&serde_json::json!({"a": big_arr})).unwrap();
    let (parsed, _) = parse_structured_to_json(&raw, "big.json", "big.json").unwrap();
    let cached = StructuredCachedFile::new(parsed);

    // Act: distinct raw selectors all normalizing to the exact same `a` node
    let baseline = CompactEvidence::from(
        cached
            .extract("big.json#a", Some("a"), SliceKind::Value, false)
            .unwrap(),
    );
    let variants = ["a", r#"["a"]"#, r"['a']", r#"["\a"]"#, r"['\a']"];
    for sel in variants {
        let ev = cached
            .extract_compact("big.json", Some(sel), SliceKind::Value, false)
            .unwrap();
        assert_eq!(ev, baseline);
    }

    // Assert: all raw selector variants coalesced onto 1 canonical node memo entry
    let memo_len = cached
        .cache
        .inner
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extracted_memo
        .len();
    assert_eq!(memo_len, 1);

    // Arrange & Act: predicate scan budget fails closed on adversarial unindexed scans
    let budget_cache = StructuredQueryCache::new();
    budget_cache
        .charge_predicate_scan(MAX_PREDICATE_SCAN_STEPS_PER_FILE, "scan.json")
        .unwrap();
    let over_budget = budget_cache
        .charge_predicate_scan(1, "scan.json")
        .unwrap_err();
    assert!(matches!(
        over_budget,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("predicate scan exceeds maximum")
    ));
}

#[test]
fn test_structured_query_cache_caps_scanned_bytes_and_memoizes_whitespace_permuted_regexes() {
    // Arrange: 1-element array holding a 4 MiB string
    let huge = "a".repeat(4 * 1024 * 1024);
    let cached_distinct = StructuredCachedFile::new(serde_json::json!({"a": [&huge]}));
    let cached_ws = StructuredCachedFile::new(serde_json::json!({"a": [huge]}));

    // Act 1: distinct regexes against 4 MiB string hit MAX_PREDICATE_SCAN_BYTES_PER_FILE fast
    let t_distinct = Instant::now();
    let mut byte_budget_err = None;
    for i in 0..50usize {
        let sel = format!(r#"a[~="(?:a|b){{{}}}c"]"#, i + 1);
        match cached_distinct.extract_compact("big.json", Some(&sel), SliceKind::Exists, false) {
            Err(err) => {
                if let ClaimLockError::TargetResolution { ref detail, .. } = err
                    && detail.contains("bytes per file")
                {
                    byte_budget_err = Some(err);
                    break;
                }
            }
            Ok(_) => panic!("pattern should not match"),
        }
    }
    let distinct_elapsed = t_distinct.elapsed();

    // Act 2: 200 whitespace-varied raw selectors with identical parsed regex scan 4 MiB only ONCE
    let t_ws = Instant::now();
    for mask in 0..200usize {
        let mut pad = String::with_capacity(8);
        for bit in 0..8 {
            pad.push(if (mask >> bit) & 1 == 1 { '\t' } else { ' ' });
        }
        let sel = format!("a[~={pad}\"(?:a|b)+c\"]");
        let err = cached_ws
            .extract_compact("big.json", Some(&sel), SliceKind::Exists, false)
            .unwrap_err();
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("no array element matched predicate")
        ));
    }
    let ws_elapsed = t_ws.elapsed();

    // Assert
    assert!(
        byte_budget_err.is_some(),
        "expected scanned-byte budget error well before 50 distinct 4 MiB regex scans"
    );
    assert!(
        distinct_elapsed < Duration::from_secs(2),
        "distinct 4 MiB regex budget enforcement took too long: {distinct_elapsed:?}"
    );
    assert!(
        ws_elapsed < Duration::from_secs(1),
        "200 whitespace-permuted regex selectors should reuse 1 scan, took: {ws_elapsed:?}"
    );
}

#[test]
fn test_xml_singleton_regex_memo_does_not_alias_array_pointer() {
    // Arrange: XML-shaped repeated elements (`allow_singleton_predicate = true`)
    let items_distinct = serde_json::json!({
        "root": {"item": [{"@name": "foo", "v": 1}, {"@name": "bar", "v": 2}]}
    });
    let items_ambig = serde_json::json!({
        "root": {"item": [{"@name": "foo", "v": 1}, {"@name": "foobar", "v": 2}]}
    });

    // Order A: singleton miss first must NOT poison subsequent array match
    let c1 = StructuredCachedFile::new(items_distinct);
    assert!(
        c1.extract_compact(
            "c.xml",
            Some(r#"root.item[0][@name~="bar"]"#),
            SliceKind::Value,
            true
        )
        .is_err()
    );
    let matched = c1
        .extract_compact(
            "c.xml",
            Some(r#"root.item[@name~="bar"]"#),
            SliceKind::Value,
            true,
        )
        .unwrap();
    assert!(matched.snapshot.as_deref().unwrap().contains("\"bar\""));

    // Order B: singleton hit first must NOT suppress AmbiguousTarget on full array
    let c2 = StructuredCachedFile::new(items_ambig.clone());
    c2.extract_compact(
        "c.xml",
        Some(r#"root.item[0][@name~="foo"]"#),
        SliceKind::Value,
        true,
    )
    .unwrap();
    let ambig = c2
        .extract_compact(
            "c.xml",
            Some(r#"root.item[@name~="foo"]"#),
            SliceKind::Value,
            true,
        )
        .unwrap_err();
    assert!(matches!(
        ambig,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));

    // Order C: array AmbiguousTarget first must NOT poison singleton item[0]
    let c3 = StructuredCachedFile::new(items_ambig);
    assert!(
        c3.extract_compact(
            "c.xml",
            Some(r#"root.item[@name~="foo"]"#),
            SliceKind::Value,
            true
        )
        .is_err()
    );
    let single = c3
        .extract_compact(
            "c.xml",
            Some(r#"root.item[0][@name~="foo"]"#),
            SliceKind::Value,
            true,
        )
        .unwrap();
    assert!(single.snapshot.as_deref().unwrap().contains("\"foo\""));
}

#[test]
fn test_predicate_key_miss_charges_byte_budget_and_skips_empty_yaml_alloc() {
    // Arrange: 1,600 non-empty objects with 3 KiB key misses must hit scanned-byte cap quickly
    let long_obj_key = format!("k{}", "a".repeat(3_000));
    let non_empty: Vec<JsonValue> = (0..1_600)
        .map(|_| {
            let mut m = JsonMap::new();
            m.insert(long_obj_key.clone(), JsonValue::from(1));
            JsonValue::Object(m)
        })
        .collect();
    let cached_miss = StructuredCachedFile::new(serde_json::json!({"a": non_empty}));

    let start_miss = Instant::now();
    let mut hit_byte_cap = false;
    for i in 0..40usize {
        let sel = format!("a[0{}{i:02}=x]", "a".repeat(3_000));
        let err = cached_miss
            .extract_compact("big.json", Some(&sel), SliceKind::Exists, false)
            .unwrap_err();
        if matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("bytes per file")
        ) {
            hit_byte_cap = true;
            break;
        }
    }
    let miss_elapsed = start_miss.elapsed();

    // Arrange: 20,000 empty `{}` objects with digit-prefixed 3 KiB key must skip per-element alloc
    let empty_objs: Vec<JsonValue> = (0..20_000)
        .map(|_| JsonValue::Object(JsonMap::new()))
        .collect();
    let cached_empty = StructuredCachedFile::new(serde_json::json!({"a": empty_objs}));
    let start_empty = Instant::now();
    for i in 0..20usize {
        let sel = format!("a[0{}{i:02}=x]", "a".repeat(3_000));
        assert!(
            cached_empty
                .extract_compact("empty.json", Some(&sel), SliceKind::Exists, false)
                .is_err()
        );
    }
    let empty_elapsed = start_empty.elapsed();

    // Assert
    assert!(hit_byte_cap, "expected key-miss scans to trip byte cap");
    assert!(
        miss_elapsed < Duration::from_millis(500),
        "key-miss byte cap took too long: {miss_elapsed:?}"
    );
    assert!(
        empty_elapsed < Duration::from_millis(500),
        "empty-object digit-key scan took too long: {empty_elapsed:?}"
    );
}

#[test]
fn test_predicate_eq_caches_ambiguous_yaml_key_without_draining_file_budget() {
    // Arrange: YAML with 300 x 50KB values + 1 string/typed key collision alongside a valid list
    let big = "a".repeat(50_000);
    let mut items: Vec<JsonValue> = (0..300)
        .map(|_| serde_json::json!({"$yaml_number:1": big}))
        .collect();
    items.push(serde_json::json!({"$yaml_number:1": "a", "1": "b"}));
    let root = serde_json::json!({
        "valid_list": [{"id": "ok", "val": 42}],
        "items": items,
    });

    // Act: Order B (4 distinct ambiguous queries first, then unrelated valid_list query)
    let cached = StructuredCachedFile::with_typed_yaml_keys(root, true);
    for q in ["q1", "q2", "q3", "q4"] {
        let sel = format!("items[1={q}].val");
        let err = cached
            .extract_compact("a.yaml", Some(&sel), SliceKind::Value, false)
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::AmbiguousTarget,
                    ..
                }
            ),
            "expected AmbiguousTarget for {sel}, got {err:?}"
        );
    }
    let valid = cached
        .extract_compact(
            "a.yaml",
            Some("valid_list[id=ok].val"),
            SliceKind::Value,
            false,
        )
        .unwrap();

    // Assert: unrelated valid claim succeeds without being poisoned by byte budget exhaustion
    assert_eq!(valid.snapshot.as_deref(), Some("42"));
}
