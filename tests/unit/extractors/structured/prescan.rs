use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::*;
use crate::extractors::structured::parse_structured_to_json;
use crate::models::IssueKind;

fn assert_broken_contains(err: &ClaimLockError, expected_substr: &str) {
    assert!(
        matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                detail,
                ..
            } if detail.contains(expected_substr)
        ),
        "expected Broken error containing {expected_substr:?}, got {err:?}"
    );
}

#[test]
fn test_prescan_xml_rejects_nested_xmlns_flat_namespaces_attr_flood_and_node_flood() {
    // Arrange: 20k nested XML with xmlns (triggers >4 GiB quadratic RAM in roxmltree without prescan)
    let mut nested_20k = String::with_capacity(20_000 * 24);
    for idx in 0..20_000 {
        write!(nested_20k, "<a xmlns:n{idx}=\"urn:n{idx}\">").unwrap();
    }
    for _ in 0..20_000 {
        nested_20k.push_str("</a>");
    }

    // Arrange: 5k flat XML namespaces on a single element + 5k across siblings
    let mut flat_5k_single = String::from("<root");
    for idx in 0..5_000 {
        write!(flat_5k_single, " xmlns:n{idx}=\"urn:n{idx}\"").unwrap();
    }
    flat_5k_single.push_str("/>");

    let mut flat_5k_siblings = String::from("<root>");
    for idx in 0..5_000 {
        write!(flat_5k_siblings, "<e xmlns:n{idx}=\"urn:n{idx}\"/>").unwrap();
    }
    flat_5k_siblings.push_str("</root>");

    // Arrange: >1024 attributes on a single element
    let mut wide_attrs = String::from("<root");
    for idx in 0..=MAX_XML_ATTRS_PER_ELEMENT {
        write!(wide_attrs, " a{idx}=\"1\"").unwrap();
    }
    wide_attrs.push_str("/>");

    // Arrange: > MAX_STRUCTURED_NODES elements
    let mut many_elems = String::with_capacity((MAX_STRUCTURED_NODES + 2) * 4);
    many_elems.push_str("<r>");
    for _ in 0..=MAX_STRUCTURED_NODES {
        many_elems.push_str("<e/>");
    }
    many_elems.push_str("</r>");

    // Act
    let start = Instant::now();
    let nested_err = prescan_xml_bounds(&nested_20k, "nested.xml").unwrap_err();
    let flat_single_err = prescan_xml_bounds(&flat_5k_single, "flat.xml").unwrap_err();
    let flat_siblings_err = prescan_xml_bounds(&flat_5k_siblings, "siblings.xml").unwrap_err();
    let wide_attrs_err = prescan_xml_bounds(&wide_attrs, "attrs.xml").unwrap_err();
    let many_elems_err = prescan_xml_bounds(&many_elems, "nodes.xml").unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert_broken_contains(&nested_err, "XML nesting depth exceeds limit");
    assert_broken_contains(
        &flat_single_err,
        "XML namespace declaration count exceeds limit",
    );
    assert_broken_contains(
        &flat_siblings_err,
        "XML namespace declaration count exceeds limit",
    );
    assert_broken_contains(&wide_attrs_err, "XML element attribute count exceeds limit");
    assert_broken_contains(&many_elems_err, "maximum node count");
    assert!(
        elapsed < Duration::from_millis(100),
        "XML prescan took too long: {elapsed:?}"
    );
}

#[test]
fn test_prescan_xml_allows_tricky_valid_comments_cdata_pis_quotes_and_exact_limits() {
    // Arrange: deep tags, fake xmlns=, and `>` hidden inside comments, CDATA, PIs, and quoted attrs
    let fake_deep = format!("{}{}", "<a>".repeat(250), "</a>".repeat(250));
    let mut fake_xmlns = String::new();
    for idx in 0..1_500 {
        write!(fake_xmlns, " xmlns:f{idx}=\"urn:fake\"").unwrap();
    }
    let tricky_xml = format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<?custom-pi {deep} {ns}?>\n",
            "<!-- {deep} {ns} -->\n",
            "<root xmlns=\"urn:ok\" xmlnsfoo=\"not-a-namespace\"",
            " expr=\"1 > 0 &amp;&amp; a > b\" single='a > b {ns}'>\n",
            "  <payload><![CDATA[{deep} <x {ns}/>]]></payload>\n",
            "</root>\n",
        ),
        deep = fake_deep,
        ns = fake_xmlns,
    );

    // Arrange: exact boundary XML (128 nested elements with leaf attr, 1024 attrs, 1024 namespaces)
    let exact_depth = format!(
        "{}<leaf k=\"v\"/>{}",
        "<a>".repeat(MAX_STRUCTURED_DEPTH - 1),
        "</a>".repeat(MAX_STRUCTURED_DEPTH - 1)
    );
    let over_depth = format!(
        "{}{}",
        "<a>".repeat(MAX_STRUCTURED_DEPTH + 1),
        "</a>".repeat(MAX_STRUCTURED_DEPTH + 1)
    );
    let mut exact_attrs = String::from("<root xmlns=\"urn:default\"");
    for idx in 0..MAX_XML_ATTRS_PER_ELEMENT {
        write!(exact_attrs, " a{idx}=\"1\"").unwrap();
    }
    exact_attrs.push_str("/>");

    let mut exact_ns = String::from("<root");
    for idx in 0..MAX_XML_NAMESPACES {
        write!(exact_ns, " xmlns:n{idx}=\"urn:n{idx}\"").unwrap();
    }
    exact_ns.push_str("/>");

    // Act & Assert: prescan and full parse succeed with zero false positives
    prescan_xml_bounds(&tricky_xml, "tricky.xml").unwrap();
    let (parsed, _) = parse_structured_to_json(&tricky_xml, "tricky.xml", "tricky.xml").unwrap();
    assert_eq!(parsed["root"]["@xmlnsfoo"], "not-a-namespace");
    assert!(parsed["root"]["payload"].as_str().unwrap().contains("<a>"));

    prescan_xml_bounds(&exact_depth, "depth.xml").unwrap();
    parse_structured_to_json(&exact_depth, "depth.xml", "depth.xml").unwrap();
    assert_broken_contains(
        &prescan_xml_bounds(&over_depth, "over.xml").unwrap_err(),
        "XML nesting depth exceeds limit",
    );
    assert_broken_contains(
        &parse_structured_to_json(&over_depth, "over.xml", "over.xml").unwrap_err(),
        "XML nesting depth exceeds limit",
    );
    prescan_xml_bounds(&exact_attrs, "attrs.xml").unwrap();
    parse_structured_to_json(&exact_attrs, "attrs.xml", "attrs.xml").unwrap();
    prescan_xml_bounds(&exact_ns, "ns.xml").unwrap();
    parse_structured_to_json(&exact_ns, "ns.xml", "ns.xml").unwrap();
}

#[test]
fn test_prescan_xml_rejects_excessive_equals_preallocation_bomb_and_allows_normal_large_xml() {
    // Arrange: >1 MiB XML filled with '=' bytes (roxmltree eager preallocation bomb)
    // vs >1 MiB normal XML text without excessive '=' bytes
    let eq_bomb = format!("<r>{}</r>", "=".repeat(MAX_XML_EQ_BYTES * 5 + 1024));
    let normal_large = format!("<r>{}</r>", "a".repeat(MAX_XML_EQ_BYTES * 5 + 1024));

    // Act
    let start = Instant::now();
    let bomb_err = prescan_xml_bounds(&eq_bomb, "bomb.xml").unwrap_err();
    prescan_xml_bounds(&normal_large, "normal.xml").unwrap();
    let elapsed = start.elapsed();

    // Assert
    assert_broken_contains(&bomb_err, "preallocation safety limit");
    assert!(
        elapsed < Duration::from_millis(100),
        "XML '=' preallocation guard took too long: {elapsed:?}"
    );
}
