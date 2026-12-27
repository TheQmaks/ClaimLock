mod cache;
mod dotenv;
mod prescan;
mod query;
mod selector;
mod toml_lexer;
mod toml_prescan;
mod xml;
mod yaml;
mod yaml_prescan;
mod yaml_tags;

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/mod.rs"]
mod tests;

use std::collections::BTreeMap;

use serde::de;
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use toml::de::{DeTable, DeValue};

use crate::errors::ClaimLockError;
use crate::extractors::extension_lowercase;
#[cfg(test)]
use crate::models::EvidenceResult;
use crate::models::SliceKind;

pub(crate) use self::cache::StructuredCachedFile;
pub(crate) use self::dotenv::{extract_from_env, parse_dotenv_bounded};
pub(crate) use self::toml_prescan::{TomlPrescanLimits, parse_bounded_toml};

#[cfg(test)]
use self::cache::extract_from_json_with_cache;
#[cfg(test)]
use self::prescan::pretty_json_snapshot_prefix;
use self::prescan::{format_parse_error, format_toml_error, parse_canonical_json_number};
use self::toml_prescan::prescan_toml_bounds;
use self::xml::parse_xml_to_json;
use self::yaml::parse_yaml_to_json;

pub(super) const MAX_STRUCTURED_NODES: usize = 100_000;
pub(super) const MAX_STRUCTURED_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_STRUCTURED_DEPTH: usize = 128;

pub(crate) struct ParsedStructured {
    pub(crate) root: JsonValue,
    pub(crate) expanded_bytes: usize,
    pub(crate) has_typed_yaml_keys: bool,
}

pub(crate) fn validate_structured_slice(
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<(), ClaimLockError> {
    if matches!(slice_kind, SliceKind::Signature | SliceKind::Deps) {
        return Err(ClaimLockError::unsupported_slice(
            target_label,
            format!("slice '{slice_kind}' is not supported for structured config files"),
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn extract_from_json(
    root_val: &JsonValue,
    target_label: &str,
    selector: Option<&str>,
    slice_kind: SliceKind,
    allow_singleton_predicate: bool,
) -> Result<EvidenceResult, ClaimLockError> {
    extract_from_json_with_cache(
        root_val,
        None,
        target_label,
        selector,
        slice_kind,
        allow_singleton_predicate,
    )
}

#[cfg(test)]
pub(crate) fn parse_structured_to_json(
    content: &str,
    rel_path: &str,
    target_label: &str,
) -> Result<(JsonValue, usize), ClaimLockError> {
    let parsed = parse_structured_document(content, rel_path, target_label)?;
    Ok((parsed.root, parsed.expanded_bytes))
}

pub(crate) fn parse_structured_document(
    content: &str,
    rel_path: &str,
    target_label: &str,
) -> Result<ParsedStructured, ClaimLockError> {
    match extension_lowercase(rel_path).as_deref() {
        Some("json") => {
            let (root, expanded_bytes) = parse_json_bounded(content, target_label)?;
            Ok(ParsedStructured {
                root,
                expanded_bytes,
                has_typed_yaml_keys: false,
            })
        }
        Some("yaml" | "yml") => {
            let (root, expanded_bytes, has_typed_yaml_keys) =
                parse_yaml_to_json(content, target_label)?;
            Ok(ParsedStructured {
                root,
                expanded_bytes,
                has_typed_yaml_keys,
            })
        }
        Some("toml") => {
            let (root, expanded_bytes) = parse_toml_bounded(content, target_label)?;
            Ok(ParsedStructured {
                root,
                expanded_bytes,
                has_typed_yaml_keys: false,
            })
        }
        Some("xml") => {
            let (root, expanded_bytes) = parse_xml_to_json(content, target_label)?;
            Ok(ParsedStructured {
                root,
                expanded_bytes,
                has_typed_yaml_keys: false,
            })
        }
        _ => Err(ClaimLockError::broken_target(
            target_label,
            "unsupported structured config format",
        )),
    }
}

pub(super) struct StructuredBudget {
    format: &'static str,
    nodes: usize,
    bytes: usize,
}

impl StructuredBudget {
    pub(super) const fn new(format: &'static str) -> Self {
        Self {
            format,
            nodes: 0,
            bytes: 0,
        }
    }

    pub(super) const fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn check_depth(&self, depth: usize) -> Result<(), String> {
        if depth > MAX_STRUCTURED_DEPTH {
            return Err(format!(
                "{} nesting depth exceeds limit of {MAX_STRUCTURED_DEPTH}",
                self.format
            ));
        }
        Ok(())
    }

    pub(super) fn charge_bytes(&mut self, extra_bytes: usize) -> Result<(), String> {
        self.bytes = self.bytes.saturating_add(extra_bytes);
        if self.bytes > MAX_STRUCTURED_BYTES {
            return Err(format!(
                "{} expanded size exceeds maximum budget of {MAX_STRUCTURED_BYTES} bytes",
                self.format
            ));
        }
        Ok(())
    }

    pub(super) fn charge_node(&mut self, extra_bytes: usize, depth: usize) -> Result<(), String> {
        self.check_depth(depth)?;
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_STRUCTURED_NODES {
            return Err(format!(
                "structured config exceeds maximum node count of {MAX_STRUCTURED_NODES}"
            ));
        }
        self.charge_bytes(extra_bytes.saturating_add(16))
    }

    pub(super) fn charge_target(
        &mut self,
        extra_bytes: usize,
        depth: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        self.charge_node(extra_bytes, depth)
            .map_err(|detail| ClaimLockError::broken_target(target_label, detail))
    }

    pub(super) fn charge_bytes_target(
        &mut self,
        extra_bytes: usize,
        target_label: &str,
    ) -> Result<(), ClaimLockError> {
        self.charge_bytes(extra_bytes)
            .map_err(|detail| ClaimLockError::broken_target(target_label, detail))
    }

    pub(super) fn charge_de<E: de::Error>(
        &mut self,
        extra_bytes: usize,
        depth: usize,
    ) -> Result<(), E> {
        self.charge_node(extra_bytes, depth)
            .map_err(de::Error::custom)
    }
}

fn de_table_to_json(
    table: DeTable<'_>,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
) -> Result<JsonValue, ClaimLockError> {
    budget.charge_target(0, depth, target_label)?;
    let mut entries = BTreeMap::new();
    for (k, v) in table {
        let key = k.into_inner().into_owned();
        budget.charge_bytes_target(key.len().saturating_add(16), target_label)?;
        let val = de_value_to_json(v.into_inner(), budget, depth + 1, target_label)?;
        entries.insert(key, val);
    }
    if entries.len() == 1
        && (entries.contains_key("$toml_datetime") || entries.contains_key("$float"))
    {
        return Err(ClaimLockError::broken_target(
            target_label,
            "invalid TOML: TOML table collides with reserved internal sentinel",
        ));
    }
    Ok(sorted_object(entries))
}

fn de_value_to_json(
    value: DeValue<'_>,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
) -> Result<JsonValue, ClaimLockError> {
    match value {
        DeValue::String(s) => {
            budget.charge_target(s.len(), depth, target_label)?;
            Ok(JsonValue::String(s.into_owned()))
        }
        DeValue::Boolean(b) => {
            budget.charge_target(1, depth, target_label)?;
            Ok(JsonValue::Bool(b))
        }
        DeValue::Integer(int) => {
            let n = i64::from_str_radix(int.as_str(), int.radix()).map_err(|_| {
                ClaimLockError::broken_target(
                    target_label,
                    "invalid TOML: integer number overflowed",
                )
            })?;
            budget.charge_target(8, depth, target_label)?;
            Ok(JsonValue::Number(JsonNumber::from(n)))
        }
        DeValue::Float(fl) => {
            let raw = fl.as_str();
            let f: f64 = raw.parse().map_err(|_| {
                ClaimLockError::broken_target(target_label, "invalid TOML: invalid float literal")
            })?;
            if f.is_infinite() && !raw.contains("inf") {
                return Err(ClaimLockError::broken_target(
                    target_label,
                    "invalid TOML: floating-point number overflowed",
                ));
            }
            budget.charge_target(8, depth, target_label)?;
            Ok(float_to_json(f))
        }
        DeValue::Datetime(dt) => {
            let text = dt.to_string();
            budget.charge_target(text.len(), depth, target_label)?;
            let mut obj = JsonMap::with_capacity(1);
            obj.insert("$toml_datetime".to_owned(), JsonValue::String(text));
            Ok(JsonValue::Object(obj))
        }
        DeValue::Array(arr) => {
            budget.charge_target(0, depth, target_label)?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(de_value_to_json(
                    item.into_inner(),
                    budget,
                    depth + 1,
                    target_label,
                )?);
            }
            Ok(JsonValue::Array(out))
        }
        DeValue::Table(tbl) => de_table_to_json(tbl, budget, depth, target_label),
    }
}

enum JsonFrame {
    Array(Vec<JsonValue>),
    Object {
        entries: BTreeMap<String, JsonValue>,
        pending_key: String,
    },
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    budget: StructuredBudget,
}

impl<'a> JsonParser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            budget: StructuredBudget::new("JSON"),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn parse_string_raw(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected string at byte offset {}", self.pos));
        }
        let quote_start = self.pos;
        self.pos += 1;
        let content_start = self.pos;
        let mut has_escape = false;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let end = self.pos;
                    self.pos += 1;
                    if !has_escape {
                        return Ok(self.src[content_start..end].to_owned());
                    }
                    return serde_json::from_str::<String>(&self.src[quote_start..self.pos])
                        .map_err(|err| err.to_string());
                }
                b'\\' => {
                    has_escape = true;
                    self.pos += 1;
                    if self.pos >= self.bytes.len() {
                        return Err("EOF while parsing a string".to_owned());
                    }
                    self.pos += 1;
                }
                0..=0x1f => return Err("control character found in string".to_owned()),
                _ => self.pos += 1,
            }
        }
        Err("EOF while parsing a string".to_owned())
    }

    fn parse_object_key(&mut self) -> Result<String, String> {
        let key = self.parse_string_raw()?;
        self.budget.charge_bytes(key.len().saturating_add(16))?;
        self.skip_ws();
        if self.peek() != Some(b':') {
            return Err(format!("expected ':' at byte offset {}", self.pos));
        }
        self.pos += 1;
        Ok(key)
    }

    fn parse_scalar(&mut self, depth: usize) -> Result<JsonValue, String> {
        match self.peek() {
            Some(b'"') => {
                let s = self.parse_string_raw()?;
                self.budget.charge_node(s.len(), depth)?;
                Ok(JsonValue::String(s))
            }
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                self.budget.charge_node(1, depth)?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                self.budget.charge_node(1, depth)?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                self.budget.charge_node(0, depth)?;
                Ok(JsonValue::Null)
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.pos;
                while matches!(
                    self.peek(),
                    Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                ) {
                    self.pos += 1;
                }
                let raw = &self.src[start..self.pos];
                self.budget.charge_node(raw.len().max(8), depth)?;
                parse_canonical_json_number(raw)?
                    .ok_or_else(|| format!("invalid JSON number at byte offset {start}"))
            }
            Some(_) => Err(format!("expected value at byte offset {}", self.pos)),
            None => Err("EOF while parsing a value".to_owned()),
        }
    }

    fn complete_value(
        &mut self,
        stack: &mut Vec<JsonFrame>,
        mut val: JsonValue,
    ) -> Result<Option<JsonValue>, String> {
        loop {
            match stack.pop() {
                None => {
                    self.skip_ws();
                    if self.pos != self.bytes.len() {
                        return Err("trailing characters".to_owned());
                    }
                    return Ok(Some(val));
                }
                Some(JsonFrame::Array(mut arr)) => {
                    arr.push(val);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            stack.push(JsonFrame::Array(arr));
                            return Ok(None);
                        }
                        Some(b']') => {
                            self.pos += 1;
                            val = JsonValue::Array(arr);
                        }
                        _ => return Err("expected ',' or ']' in array".to_owned()),
                    }
                }
                Some(JsonFrame::Object {
                    mut entries,
                    pending_key,
                }) => {
                    if entries.insert(pending_key, val).is_some() {
                        return Err("duplicate key in JSON object".to_owned());
                    }
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            self.skip_ws();
                            let next_key = self.parse_object_key()?;
                            stack.push(JsonFrame::Object {
                                entries,
                                pending_key: next_key,
                            });
                            return Ok(None);
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            val = sorted_object(entries);
                        }
                        _ => return Err("expected ',' or '}' in object".to_owned()),
                    }
                }
            }
        }
    }

    fn parse_document(&mut self) -> Result<JsonValue, String> {
        let mut stack: Vec<JsonFrame> = Vec::new();
        loop {
            self.skip_ws();
            let depth = stack.len();
            let val = match self.peek() {
                Some(b'[') => {
                    self.budget.charge_node(0, depth)?;
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        JsonValue::Array(Vec::new())
                    } else {
                        stack.push(JsonFrame::Array(Vec::new()));
                        continue;
                    }
                }
                Some(b'{') => {
                    self.budget.charge_node(0, depth)?;
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        JsonValue::Object(JsonMap::new())
                    } else {
                        let key = self.parse_object_key()?;
                        stack.push(JsonFrame::Object {
                            entries: BTreeMap::new(),
                            pending_key: key,
                        });
                        continue;
                    }
                }
                _ => self.parse_scalar(depth)?,
            };
            if let Some(root) = self.complete_value(&mut stack, val)? {
                return Ok(root);
            }
        }
    }
}

fn parse_json_bounded(
    content: &str,
    target_label: &str,
) -> Result<(JsonValue, usize), ClaimLockError> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut parser = JsonParser::new(content);
    let value = parser.parse_document().map_err(|err| {
        ClaimLockError::broken_target(target_label, format_parse_error("invalid JSON", &err))
    })?;
    Ok((value, parser.budget.bytes()))
}

fn parse_toml_bounded(
    content: &str,
    target_label: &str,
) -> Result<(JsonValue, usize), ClaimLockError> {
    prescan_toml_bounds(content, target_label)?;
    let table = DeTable::parse(content)
        .map_err(|err| {
            ClaimLockError::broken_target(
                target_label,
                format!("invalid TOML: {}", format_toml_error(err, content)),
            )
        })?
        .into_inner();
    let mut budget = StructuredBudget::new("TOML");
    let value = de_table_to_json(table, &mut budget, 0, target_label)?;
    Ok((value, budget.bytes()))
}

pub(super) fn float_to_json(f: f64) -> JsonValue {
    if let Some(num) = JsonNumber::from_f64(f) {
        return JsonValue::Number(num);
    }
    let tag = if f.is_nan() {
        "nan"
    } else if f.is_sign_negative() {
        "-inf"
    } else {
        "inf"
    };
    let mut obj = JsonMap::new();
    obj.insert("$float".to_owned(), JsonValue::String(tag.to_owned()));
    JsonValue::Object(obj)
}

pub(super) fn sorted_object(entries: BTreeMap<String, JsonValue>) -> JsonValue {
    let mut out = JsonMap::with_capacity(entries.len());
    for (k, v) in entries {
        out.insert(k, v);
    }
    JsonValue::Object(out)
}
