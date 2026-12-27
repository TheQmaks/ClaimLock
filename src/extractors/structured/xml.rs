use std::collections::{BTreeMap, HashMap};

use serde_json::Value as JsonValue;

use crate::errors::ClaimLockError;
#[cfg(test)]
use crate::models::IssueKind;

use super::prescan::{format_parse_error, prescan_xml_bounds, xml_start_tag_has_xmlns};
use super::{MAX_STRUCTURED_NODES, StructuredBudget, sorted_object};

const XML_NAMESPACE_URI: &str = "http://www.w3.org/XML/1998/namespace";

struct NamespaceScope<'a> {
    ns_count: usize,
    default_ns: Option<&'a str>,
    prefixes: HashMap<&'a str, &'a str>,
}

impl<'a> NamespaceScope<'a> {
    /// Builds an $O(1)$ lookup table of the active default namespace and nearest named prefix
    /// per URI (default `xmlns="..."` declarations never bind attributes per XML Namespaces §6.2).
    fn from_node(node: roxmltree::Node<'a, 'a>) -> Self {
        let namespaces = node.namespaces();
        let ns_count = namespaces.len();
        if ns_count == 0 {
            return Self {
                ns_count: 0,
                default_ns: None,
                prefixes: HashMap::new(),
            };
        }
        let mut default_ns = None;
        let mut prefixes = HashMap::with_capacity(ns_count);
        for ns in namespaces {
            match ns.name() {
                None => {
                    if default_ns.is_none() {
                        default_ns = Some(ns.uri());
                    }
                }
                Some(name) if !name.is_empty() => {
                    prefixes.entry(ns.uri()).or_insert(name);
                }
                Some(_) => {}
            }
        }
        Self {
            ns_count,
            default_ns,
            prefixes,
        }
    }

    fn lookup_prefix(&self, uri: &str) -> Option<&'a str> {
        if uri == XML_NAMESPACE_URI {
            return Some("xml");
        }
        self.prefixes.get(uri).copied()
    }
}

fn node_needs_own_scope(node: roxmltree::Node<'_, '_>, parent: &NamespaceScope<'_>) -> bool {
    let ns_count = node.namespaces().len();
    if ns_count != parent.ns_count {
        return true;
    }
    if ns_count == 0 {
        return false;
    }
    // Same count can still shadow a parent prefix or default namespace (`xmlns:a="..."` / `xmlns="..."`).
    node.document()
        .input_text()
        .as_bytes()
        .get(node.range())
        .is_none_or(xml_start_tag_has_xmlns)
}

pub(super) fn parse_xml_to_json(
    content: &str,
    target_label: &str,
) -> Result<(JsonValue, usize), ClaimLockError> {
    prescan_xml_bounds(content, target_label)?;

    let doc = roxmltree::Document::parse_with_options(
        content,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: u32::try_from(MAX_STRUCTURED_NODES).unwrap_or(u32::MAX),
            entity_resolver: None,
        },
    )
    .map_err(|err| {
        ClaimLockError::broken_target(target_label, format_parse_error("invalid XML", &err))
    })?;

    let root_el = doc.root_element();
    let root_ns = NamespaceScope::from_node(root_el);
    let root_tag = xml_element_key(root_el, &root_ns);
    let mut budget = StructuredBudget::new("XML");
    budget.charge_target(root_tag.len(), 0, target_label)?;
    let root_val = xml_element_to_json(root_el, &root_ns, &mut budget, 1, target_label)?;
    let mut top = BTreeMap::new();
    top.insert(root_tag, root_val);
    Ok((sorted_object(top), budget.bytes()))
}

fn xml_element_key(node: roxmltree::Node<'_, '_>, ns: &NamespaceScope<'_>) -> String {
    let tag = node.tag_name();
    let local = tag.name();
    if let Some(uri) = tag.namespace()
        && ns.default_ns != Some(uri)
        && let Some(prefix) = ns.lookup_prefix(uri)
    {
        return format!("{prefix}:{local}");
    }
    local.to_owned()
}

fn xml_attribute_key(attr: roxmltree::Attribute<'_, '_>, ns: &NamespaceScope<'_>) -> String {
    let local = attr.name();
    if let Some(uri) = attr.namespace()
        && let Some(prefix) = ns.lookup_prefix(uri)
    {
        return format!("@{prefix}:{local}");
    }
    format!("@{local}")
}

/// Projects an XML element into a canonical JSON object by grouping child elements by tag name
/// (preserving order within same-tag sibling arrays, making differently-named sibling order
/// invariant like JSON/YAML/TOML objects, and concatenating mixed-content text into `#text`).
fn xml_element_to_json<'a>(
    node: roxmltree::Node<'a, 'a>,
    ns: &NamespaceScope<'a>,
    budget: &mut StructuredBudget,
    depth: usize,
    target_label: &str,
) -> Result<JsonValue, ClaimLockError> {
    budget.charge_target(node.tag_name().name().len(), depth, target_label)?;

    let mut entries: BTreeMap<String, JsonValue> = BTreeMap::new();
    for attr in node.attributes() {
        let key = xml_attribute_key(attr, ns);
        let val = attr.value();
        budget.charge_target(key.len().saturating_add(val.len()), depth, target_label)?;
        entries.insert(key, JsonValue::String(val.to_owned()));
    }

    let mut grouped_children: BTreeMap<String, Vec<JsonValue>> = BTreeMap::new();
    let mut raw_text = String::new();
    for child in node.children() {
        if child.is_element() {
            let owned_ns;
            let child_ns = if node_needs_own_scope(child, ns) {
                owned_ns = NamespaceScope::from_node(child);
                &owned_ns
            } else {
                ns
            };
            let tag = xml_element_key(child, child_ns);
            let child_val = xml_element_to_json(child, child_ns, budget, depth + 1, target_label)?;
            grouped_children.entry(tag).or_default().push(child_val);
        } else if child.is_text()
            && let Some(text) = child.text()
        {
            raw_text.push_str(text);
        }
    }

    let trimmed = raw_text.trim();
    if entries.is_empty() && grouped_children.is_empty() {
        if !trimmed.is_empty() {
            budget.charge_target(trimmed.len(), depth, target_label)?;
        }
        return Ok(JsonValue::String(trimmed.to_owned()));
    }

    for (tag, mut vals) in grouped_children {
        let val = if vals.len() == 1 {
            vals.remove(0)
        } else {
            JsonValue::Array(vals)
        };
        entries.insert(tag, val);
    }
    if !trimmed.is_empty() {
        budget.charge_target(
            "#text".len().saturating_add(trimmed.len()),
            depth,
            target_label,
        )?;
        entries.insert("#text".to_owned(), JsonValue::String(trimmed.to_owned()));
    }
    Ok(sorted_object(entries))
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/structured/xml.rs"]
mod tests;
