use std::collections::BTreeMap;
use std::fmt;

use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde_json::{Number as JsonNumber, Value as JsonValue};

use crate::errors::ClaimLockError;

use super::prescan::format_parse_error;
use super::yaml_prescan::prescan_yaml_bounds_checked;
use super::yaml_tags::{YamlPrescanFlags, YamlScalarTag};
use super::{
    MAX_STRUCTURED_DEPTH, MAX_STRUCTURED_NODES, StructuredBudget, float_to_json, sorted_object,
};

const YAML_INT128_TAG: &str = "!\0claimlock_int128";
const YAML_INT128_FLOAT_THRESHOLD: f64 = 1.7e38;

pub(super) fn parse_yaml_to_json(
    content: &str,
    target_label: &str,
) -> Result<(JsonValue, usize, bool), ClaimLockError> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let (mut val, saw_huge_float, flags) = parse_yaml_bounded(content, target_label)?;
    if saw_huge_float {
        prescan_yaml_bounds_checked(content, target_label, true)?;
    }
    if flags.has_plain_merge_key && flags.has_non_plain_merge_key {
        return Err(ClaimLockError::broken_target(
            target_label,
            "YAML file mixes plain '<<' merge keys with quoted or tagged '<<' keys",
        ));
    }
    if flags.has_plain_merge_key {
        let mut merge_copies = 0usize;
        resolve_yaml_merges(&mut val, 0, &mut merge_copies, target_label)?;
    }
    let mut budget = StructuredBudget::new("YAML");
    let mut has_typed_yaml_keys = false;
    let root = yaml_to_json(val, &mut budget, 0, target_label, &mut has_typed_yaml_keys)?;
    Ok((root, budget.bytes(), has_typed_yaml_keys))
}

struct BoundedYamlSeed<'a> {
    budget: &'a mut StructuredBudget,
    saw_huge_float: &'a mut bool,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for BoundedYamlSeed<'_> {
    type Value = serde_yaml_ng::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(BoundedYamlVisitor {
            budget: self.budget,
            saw_huge_float: self.saw_huge_float,
            depth: self.depth,
        })
    }
}

struct BoundedYamlVisitor<'a> {
    budget: &'a mut StructuredBudget,
    saw_huge_float: &'a mut bool,
    depth: usize,
}

impl<'de> Visitor<'de> for BoundedYamlVisitor<'_> {
    type Value = serde_yaml_ng::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any YAML value")
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<Self::Value, E> {
        self.budget.charge_de(1, self.depth)?;
        Ok(serde_yaml_ng::Value::Bool(b))
    }

    fn visit_i64<E: de::Error>(self, i: i64) -> Result<Self::Value, E> {
        self.budget.charge_de(8, self.depth)?;
        Ok(serde_yaml_ng::Value::Number(i.into()))
    }

    fn visit_u64<E: de::Error>(self, u: u64) -> Result<Self::Value, E> {
        self.budget.charge_de(8, self.depth)?;
        Ok(serde_yaml_ng::Value::Number(u.into()))
    }

    fn visit_i128<E: de::Error>(self, i: i128) -> Result<Self::Value, E> {
        let text = i.to_string();
        self.budget.charge_de(text.len(), self.depth)?;
        Ok(yaml_int128_value(text))
    }

    fn visit_u128<E: de::Error>(self, u: u128) -> Result<Self::Value, E> {
        let text = u.to_string();
        self.budget.charge_de(text.len(), self.depth)?;
        Ok(yaml_int128_value(text))
    }

    fn visit_f64<E: de::Error>(self, f: f64) -> Result<Self::Value, E> {
        self.budget.charge_de(8, self.depth)?;
        if !f.is_finite() || f.abs() >= YAML_INT128_FLOAT_THRESHOLD {
            *self.saw_huge_float = true;
        }
        Ok(serde_yaml_ng::Value::Number(f.into()))
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
        self.budget.charge_de(s.len(), self.depth)?;
        Ok(serde_yaml_ng::Value::String(s.to_owned()))
    }

    fn visit_string<E: de::Error>(self, s: String) -> Result<Self::Value, E> {
        self.budget.charge_de(s.len(), self.depth)?;
        Ok(serde_yaml_ng::Value::String(s))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.budget.charge_de(0, self.depth)?;
        Ok(serde_yaml_ng::Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.budget.charge_de(0, self.depth)?;
        Ok(serde_yaml_ng::Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        BoundedYamlSeed {
            budget: self.budget,
            saw_huge_float: self.saw_huge_float,
            depth: self.depth,
        }
        .deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut data: A) -> Result<Self::Value, A::Error> {
        self.budget.charge_de(0, self.depth)?;
        let mut seq = serde_yaml_ng::Sequence::new();
        while let Some(elem) = data.next_element_seed(BoundedYamlSeed {
            budget: self.budget,
            saw_huge_float: self.saw_huge_float,
            depth: self.depth + 1,
        })? {
            seq.push(elem);
        }
        Ok(serde_yaml_ng::Value::Sequence(seq))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut data: A) -> Result<Self::Value, A::Error> {
        self.budget.charge_de(0, self.depth)?;
        let mut map = serde_yaml_ng::Mapping::new();
        while let Some(key) = data.next_key_seed(BoundedYamlSeed {
            budget: self.budget,
            saw_huge_float: self.saw_huge_float,
            depth: self.depth + 1,
        })? {
            let val = data.next_value_seed(BoundedYamlSeed {
                budget: self.budget,
                saw_huge_float: self.saw_huge_float,
                depth: self.depth + 1,
            })?;
            if map.contains_key(&key) {
                return Err(de::Error::custom("duplicate key in YAML mapping"));
            }
            map.insert(key, val);
        }
        Ok(serde_yaml_ng::Value::Mapping(map))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        let (tag_str, contents) = data.variant::<String>()?;
        if tag_str.is_empty() || tag_str.contains('\0') {
            return Err(de::Error::custom("invalid YAML tag"));
        }
        self.budget.charge_de(tag_str.len(), self.depth)?;
        let tag = serde_yaml_ng::value::Tag::new(tag_str);
        let value = contents.newtype_variant_seed(BoundedYamlSeed {
            budget: self.budget,
            saw_huge_float: self.saw_huge_float,
            depth: self.depth + 1,
        })?;
        Ok(serde_yaml_ng::Value::Tagged(Box::new(
            serde_yaml_ng::value::TaggedValue { tag, value },
        )))
    }
}

/// Deserializes YAML with pre-scan bounds plus streaming node-count, expanded-byte, and depth
/// caps so eager event materialization and alias bombs abort before allocating unbounded memory.
fn parse_yaml_bounded(
    content: &str,
    target_label: &str,
) -> Result<(serde_yaml_ng::Value, bool, YamlPrescanFlags), ClaimLockError> {
    let flags = prescan_yaml_bounds_checked(content, target_label, false)?;
    let mut budget = StructuredBudget::new("YAML");
    let mut saw_huge_float = false;
    let val = BoundedYamlSeed {
        budget: &mut budget,
        saw_huge_float: &mut saw_huge_float,
        depth: 0,
    }
    .deserialize(serde_yaml_ng::Deserializer::from_str(content))
    .map_err(|err| {
        ClaimLockError::broken_target(target_label, format_parse_error("invalid YAML", &err))
    })?;
    Ok((val, saw_huge_float, flags))
}

fn resolve_yaml_merges(
    val: &mut serde_yaml_ng::Value,
    depth: usize,
    copied_entries: &mut usize,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(ClaimLockError::broken_target(
            target_label,
            format!("YAML nesting depth exceeds limit of {MAX_STRUCTURED_DEPTH}"),
        ));
    }
    match val {
        serde_yaml_ng::Value::Sequence(seq) => {
            for item in seq {
                resolve_yaml_merges(item, depth + 1, copied_entries, target_label)?;
            }
        }
        serde_yaml_ng::Value::Tagged(tagged) => {
            resolve_yaml_merges(&mut tagged.value, depth + 1, copied_entries, target_label)?;
        }
        serde_yaml_ng::Value::Mapping(map) => {
            // Post-order: resolve every nested mapping (including container keys and `<<` merge
            // sources) first so multi-level merge chains inherit transitively without leaving raw
            // `<<` keys behind or missing post-merge duplicate key collisions.
            let has_container_key = map.keys().any(|k| {
                matches!(
                    k,
                    serde_yaml_ng::Value::Mapping(_)
                        | serde_yaml_ng::Value::Sequence(_)
                        | serde_yaml_ng::Value::Tagged(_)
                )
            });
            if has_container_key {
                let mut rebuilt = serde_yaml_ng::Mapping::with_capacity(map.len());
                for (mut k, mut v) in std::mem::take(map) {
                    resolve_yaml_merges(&mut k, depth + 1, copied_entries, target_label)?;
                    resolve_yaml_merges(&mut v, depth + 1, copied_entries, target_label)?;
                    if rebuilt.contains_key(&k) {
                        return Err(ClaimLockError::broken_target(
                            target_label,
                            "duplicate key in YAML mapping",
                        ));
                    }
                    rebuilt.insert(k, v);
                }
                *map = rebuilt;
            } else {
                for (_, v) in map.iter_mut() {
                    resolve_yaml_merges(v, depth + 1, copied_entries, target_label)?;
                }
            }
            let merge_key = serde_yaml_ng::Value::String("<<".to_owned());
            if let Some(merge_val) = map.remove(&merge_key) {
                apply_yaml_merge_value(map, merge_val, copied_entries, target_label)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn apply_yaml_merge_value(
    dest: &mut serde_yaml_ng::Mapping,
    merge_val: serde_yaml_ng::Value,
    copied_entries: &mut usize,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    let mut copy_from = |src: serde_yaml_ng::Mapping| -> Result<(), ClaimLockError> {
        for (k, v) in src {
            if !dest.contains_key(&k) {
                *copied_entries = copied_entries.saturating_add(1);
                if *copied_entries > MAX_STRUCTURED_NODES {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        format!(
                            "structured config exceeds maximum node count of {MAX_STRUCTURED_NODES}"
                        ),
                    ));
                }
                dest.insert(k, v);
            }
        }
        Ok(())
    };
    match merge_val {
        serde_yaml_ng::Value::Mapping(src) => copy_from(src),
        serde_yaml_ng::Value::Sequence(seq) => {
            for item in seq {
                match item {
                    serde_yaml_ng::Value::Mapping(src) => copy_from(src)?,
                    _ => {
                        return Err(ClaimLockError::broken_target(
                            target_label,
                            "invalid YAML merge key: expected mapping or sequence of mappings",
                        ));
                    }
                }
            }
            Ok(())
        }
        _ => Err(ClaimLockError::broken_target(
            target_label,
            "invalid YAML merge key: expected mapping or sequence of mappings",
        )),
    }
}

fn yaml_int128_value(digits: String) -> serde_yaml_ng::Value {
    serde_yaml_ng::Value::Tagged(Box::new(serde_yaml_ng::value::TaggedValue {
        tag: serde_yaml_ng::value::Tag::new(YAML_INT128_TAG),
        value: serde_yaml_ng::Value::String(digits),
    }))
}

fn is_reserved_yaml_key_sentinel(key: &str) -> bool {
    key == "$yaml_null"
        || key.starts_with("$yaml_number:")
        || key.starts_with("$yaml_bool:")
        || key.starts_with("$yaml_complex:")
}

fn yaml_map_key_to_string(
    key: serde_yaml_ng::Value,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
    has_typed_yaml_keys: &mut bool,
) -> Result<String, ClaimLockError> {
    match key {
        serde_yaml_ng::Value::String(s) => {
            if is_reserved_yaml_key_sentinel(&s) {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "YAML mapping key collides with reserved internal sentinel",
                ));
            }
            Ok(s)
        }
        serde_yaml_ng::Value::Number(n) => {
            *has_typed_yaml_keys = true;
            Ok(format!("$yaml_number:{n}"))
        }
        serde_yaml_ng::Value::Tagged(tagged)
            if tagged.tag == YAML_INT128_TAG
                && matches!(tagged.value, serde_yaml_ng::Value::String(_)) =>
        {
            *has_typed_yaml_keys = true;
            match tagged.value {
                serde_yaml_ng::Value::String(digits) => Ok(format!("$yaml_number:{digits}")),
                _ => unreachable!(),
            }
        }
        serde_yaml_ng::Value::Bool(b) => {
            *has_typed_yaml_keys = true;
            Ok(format!("$yaml_bool:{b}"))
        }
        serde_yaml_ng::Value::Null => {
            *has_typed_yaml_keys = true;
            Ok("$yaml_null".to_owned())
        }
        other => {
            let complex = yaml_to_json(other, budget, depth, target_label, has_typed_yaml_keys)?;
            Ok(format!(
                "$yaml_complex:{}",
                serde_json::to_string(&complex).unwrap_or_default()
            ))
        }
    }
}

fn yaml_to_json(
    value: serde_yaml_ng::Value,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
    has_typed_yaml_keys: &mut bool,
) -> Result<JsonValue, ClaimLockError> {
    match value {
        serde_yaml_ng::Value::Null => {
            budget.charge_target(0, depth, target_label)?;
            Ok(JsonValue::Null)
        }
        serde_yaml_ng::Value::Bool(b) => {
            budget.charge_target(1, depth, target_label)?;
            Ok(JsonValue::Bool(b))
        }
        serde_yaml_ng::Value::Number(n) => {
            budget.charge_target(8, depth, target_label)?;
            if let Some(i) = n.as_i64() {
                Ok(JsonValue::Number(JsonNumber::from(i)))
            } else if let Some(u) = n.as_u64() {
                Ok(JsonValue::Number(JsonNumber::from(u)))
            } else if let Some(f) = n.as_f64() {
                Ok(float_to_json(f))
            } else {
                Ok(JsonValue::String(n.to_string()))
            }
        }
        serde_yaml_ng::Value::String(s) => {
            budget.charge_target(s.len(), depth, target_label)?;
            Ok(JsonValue::String(s))
        }
        serde_yaml_ng::Value::Sequence(seq) => {
            budget.charge_target(0, depth, target_label)?;
            let mut out = Vec::with_capacity(seq.len());
            for item in seq {
                out.push(yaml_to_json(
                    item,
                    budget,
                    depth + 1,
                    target_label,
                    has_typed_yaml_keys,
                )?);
            }
            Ok(JsonValue::Array(out))
        }
        serde_yaml_ng::Value::Mapping(map) => {
            budget.charge_target(0, depth, target_label)?;
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                let key = yaml_map_key_to_string(
                    k,
                    budget,
                    depth + 1,
                    target_label,
                    has_typed_yaml_keys,
                )?;
                budget.charge_bytes_target(key.len(), target_label)?;
                let val = yaml_to_json(v, budget, depth + 1, target_label, has_typed_yaml_keys)?;
                if sorted.insert(key, val).is_some() {
                    return Err(ClaimLockError::broken_target(
                        target_label,
                        "duplicate or colliding key in YAML mapping",
                    ));
                }
            }
            if (sorted.len() == 1 && sorted.contains_key("$float"))
                || (sorted.len() == 2
                    && sorted.contains_key("$yaml_tag")
                    && sorted.contains_key("$value"))
            {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "YAML mapping collides with reserved internal sentinel",
                ));
            }
            Ok(sorted_object(sorted))
        }
        serde_yaml_ng::Value::Tagged(tagged) => {
            yaml_tagged_to_json(*tagged, budget, depth, target_label, has_typed_yaml_keys)
        }
    }
}

fn yaml_tagged_to_json(
    tagged: serde_yaml_ng::value::TaggedValue,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
    has_typed_yaml_keys: &mut bool,
) -> Result<JsonValue, ClaimLockError> {
    if tagged.tag == YAML_INT128_TAG
        && let serde_yaml_ng::Value::String(digits) = tagged.value
    {
        budget.charge_target(digits.len(), depth, target_label)?;
        let num = serde_json::from_str::<JsonNumber>(&digits).map_err(|err| {
            ClaimLockError::broken_target(target_label, format!("invalid YAML integer: {err}"))
        })?;
        return Ok(JsonValue::Number(num));
    }
    let tag_str = tagged.tag.to_string();
    budget.charge_target(tag_str.len(), depth, target_label)?;
    let mut sorted = BTreeMap::new();
    sorted.insert("$yaml_tag".to_owned(), JsonValue::String(tag_str));
    sorted.insert(
        "$value".to_owned(),
        yaml_to_json(
            tagged.value,
            budget,
            depth + 1,
            target_label,
            has_typed_yaml_keys,
        )?,
    );
    Ok(sorted_object(sorted))
}

#[derive(Clone, Copy)]
pub(super) enum YamlScalarRole {
    NonKey,
    Key,
    ColonMapKey,
}

#[derive(Clone, Copy)]
pub(super) struct YamlScalarMeta {
    pub(super) is_merge: bool,
    pub(super) is_plain: bool,
    pub(super) role: YamlScalarRole,
    pub(super) flow_level: usize,
    pub(super) scalar_line: usize,
    pub(super) tag: YamlScalarTag,
}

#[derive(Default)]
pub(super) struct YamlMergeAnchors<'a> {
    pub(super) pending: Option<(&'a [u8], usize)>,
    anchors: std::collections::HashMap<&'a [u8], (bool, YamlScalarTag)>,
}

impl<'a> YamlMergeAnchors<'a> {
    pub(super) fn set_pending(&mut self, name: &'a [u8], line: usize) {
        self.drop_pending_binding();
        self.pending = Some((name, line));
    }

    pub(super) fn clear_all(&mut self) {
        self.pending = None;
        self.anchors.clear();
    }

    pub(super) fn drop_pending_binding(&mut self) {
        if let Some((anc, _)) = self.pending.take() {
            self.anchors.remove(anc);
        }
    }

    pub(super) fn record_anchored_scalar(
        &mut self,
        flags: &mut YamlPrescanFlags,
        meta: YamlScalarMeta,
        anchor: Option<(&'a [u8], usize)>,
    ) {
        let is_map_key = matches!(meta.role, YamlScalarRole::ColonMapKey);
        let effective = anchor.and_then(|(anc, anc_line)| {
            if meta.flow_level == 0 && anc_line < meta.scalar_line && is_map_key {
                self.anchors.remove(anc);
                None
            } else {
                Some(anc)
            }
        });
        self.record_scalar(
            flags,
            meta.is_merge,
            !matches!(meta.role, YamlScalarRole::NonKey),
            meta.is_plain,
            meta.tag,
            effective,
        );
    }

    pub(super) fn lookup(&self, name: &[u8]) -> Option<(bool, YamlScalarTag)> {
        self.anchors.get(name).copied()
    }

    pub(super) fn record_scalar(
        &mut self,
        flags: &mut YamlPrescanFlags,
        is_merge: bool,
        is_key: bool,
        is_plain: bool,
        tag: YamlScalarTag,
        anchor: Option<&'a [u8]>,
    ) {
        if is_merge {
            if is_key {
                flags.record_merge_key(is_plain, tag);
            }
            if let Some(anc) = anchor {
                if self.anchors.len() < 1_024 || self.anchors.contains_key(anc) {
                    self.anchors.insert(anc, (is_plain, tag));
                } else {
                    flags.record_merge_key(is_plain, tag);
                }
            }
        } else if let Some(anc) = anchor {
            self.anchors.remove(anc);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/yaml.rs"]
mod tests;
