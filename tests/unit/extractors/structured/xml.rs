use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::extractors::structured::MAX_STRUCTURED_DEPTH;
use crate::extractors::structured::tests::StructuredConfigExtractor;
use crate::models::SliceKind;

#[test]
fn test_xml_maven_pom_dotted_keys_predicates_and_attributes() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let pom = dir.path().join("pom.xml");
    fs::write(
        &pom,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"\n",
            "         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n",
            "  <version>2.11.0</version>\n",
            "  <properties>\n",
            "    <maven.compiler.release>8</maven.compiler.release>\n",
            "    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>\n",
            "  </properties>\n",
            "  <scm child.scm.url.inherit.append.path=\"false\"><url>https://example.org</url></scm>\n",
            "  <modules><module>app-core</module><module>test-suite</module></modules>\n",
            "  <dependencies>\n",
            "    <dependency><artifactId>junit</artifactId><version>4.13.2</version></dependency>\n",
            "    <dependency><artifactId>guava</artifactId><version>33.0.0</version></dependency>\n",
            "  </dependencies>\n",
            "  <build><plugins><plugin id=\"surefire\" enabled=\"true\"><version>3.2.5</version></plugin></plugins></build>\n",
            "  <note id=\"n1\">pinned release</note>\n",
            "  <empty/>\n",
            "</project>\n",
        ),
    )
    .unwrap();
    let get = |sel: &str| {
        StructuredConfigExtractor::extract(&pom, "pom.xml", Some(sel), SliceKind::Value).unwrap()
    };

    // Act
    let version = get("project.version");
    let release_quoted = get(r#"project.properties["maven.compiler.release"]"#);
    let release_unquoted = get("project.properties.maven.compiler.release");
    let encoding = get("project.properties.project.build.sourceEncoding");
    let junit_ver = get(r#"project.dependencies.dependency[artifactId="junit"].version"#);
    let test_mod = get(r#"project.modules.module[~="^test-"]"#);
    let plugin_id = get("project.build.plugins.plugin.@id");
    let scm_quoted = get(r#"project.scm["@child.scm.url.inherit.append.path"]"#);
    let scm_unquoted = get("project.scm.@child.scm.url.inherit.append.path");
    let note_text = get(r##"project.note["#text"]"##);
    let empty = get("project.empty");
    let exists = StructuredConfigExtractor::extract(
        &pom,
        "pom.xml",
        Some("project.version"),
        SliceKind::Exists,
    )
    .unwrap();
    let unsupported = StructuredConfigExtractor::extract(
        &pom,
        "pom.xml",
        Some("project.version"),
        SliceKind::Signature,
    )
    .unwrap_err();

    // Assert
    assert_eq!(version.canonical, "\"2.11.0\"");
    assert_eq!(release_quoted.canonical, "\"8\"");
    assert_eq!(release_unquoted.sig, release_quoted.sig);
    assert_eq!(encoding.canonical, "\"UTF-8\"");
    assert_eq!(junit_ver.canonical, "\"4.13.2\"");
    assert_eq!(test_mod.canonical, "\"test-suite\"");
    assert_eq!(plugin_id.canonical, "\"surefire\"");
    assert_eq!(scm_quoted.canonical, "\"false\"");
    assert_eq!(scm_unquoted.sig, scm_quoted.sig);
    assert_eq!(note_text.canonical, "\"pinned release\"");
    assert_eq!(empty.canonical, "\"\"");
    assert_eq!(exists.canonical, "exists");
    assert_eq!(exists.snapshot, None);
    assert!(matches!(
        unsupported,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
}

#[test]
fn test_xml_comment_whitespace_and_attribute_order_invariance() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let pom_a = dir.path().join("a.xml");
    let pom_b = dir.path().join("b.xml");
    fs::write(
        &pom_a,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<?custom pi?>\n",
            "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n",
            "  <!-- comment -->\n",
            "  <groupId>com.example</groupId>\n",
            "  <version>2.11.0</version>\n",
            "  <plugin id=\"surefire\" enabled=\"true\"><version>3.2.5</version></plugin>\n",
            "  <emptyWs>  <!-- comment -->  </emptyWs>\n",
            "</project>\n",
        ),
    )
    .unwrap();
    fs::write(
        &pom_b,
        concat!(
            "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\r\n",
            "  <version>  2.11.0 <!-- inline --> </version>\r\n",
            "  <groupId>com.example</groupId>\r\n",
            "  <plugin enabled=\"true\" id=\"surefire\"><version>3.2.5</version></plugin>\r\n",
            "  <emptyWs/>\r\n",
            "</project>\r\n",
        ),
    )
    .unwrap();

    // Act
    let body_a =
        StructuredConfigExtractor::extract(&pom_a, "a.xml", None, SliceKind::Body).unwrap();
    let body_b =
        StructuredConfigExtractor::extract(&pom_b, "b.xml", None, SliceKind::Body).unwrap();

    // Assert
    assert_eq!(body_a.sig, body_b.sig);
}

#[test]
fn test_xml_singleton_predicate_ergonomics_vs_strict_json_array_predicates() {
    // Arrange: single-item XML lists map to a scalar/object, whereas JSON arrays are explicit.
    let dir = TempDir::new().unwrap();
    let pom_single = dir.path().join("single.xml");
    let pom_multi = dir.path().join("multi.xml");
    let json_obj = dir.path().join("single.json");
    fs::write(
        &pom_single,
        concat!(
            "<project>",
            "  <dependencies>",
            "    <dependency><artifactId>junit</artifactId><version>4.13.2</version></dependency>",
            "  </dependencies>",
            "  <modules><module>test-core</module></modules>",
            "</project>",
        ),
    )
    .unwrap();
    fs::write(
        &pom_multi,
        concat!(
            "<project>",
            "  <dependencies>",
            "    <dependency><artifactId>junit</artifactId><version>4.13.2</version></dependency>",
            "    <dependency><artifactId>guava</artifactId><version>33.0.0</version></dependency>",
            "  </dependencies>",
            "  <modules><module>app</module><module>test-core</module></modules>",
            "</project>",
        ),
    )
    .unwrap();
    fs::write(
        &json_obj,
        r#"{"dependencies":{"dependency":{"artifactId":"junit","version":"4.13.2"}}}"#,
    )
    .unwrap();
    let val = |path: &Path, rel: &str, sel: &str| {
        StructuredConfigExtractor::extract(path, rel, Some(sel), SliceKind::Value)
    };

    // Act
    let dep_sel = r#"project.dependencies.dependency[artifactId="junit"].version"#;
    let single_dep = val(&pom_single, "single.xml", dep_sel).unwrap();
    let multi_dep = val(&pom_multi, "multi.xml", dep_sel).unwrap();
    let single_miss = val(
        &pom_single,
        "single.xml",
        r#"project.dependencies.dependency[artifactId="mockito"].version"#,
    );
    let mod_sel = r#"project.modules.module[~="^test-"]"#;
    let single_mod = val(&pom_single, "single.xml", mod_sel).unwrap();
    let multi_mod = val(&pom_multi, "multi.xml", mod_sel).unwrap();
    let json_non_array = val(
        &json_obj,
        "single.json",
        r#"dependencies.dependency[artifactId="junit"].version"#,
    );

    // Assert
    assert_eq!(single_dep.canonical, "\"4.13.2\"");
    assert_eq!(single_dep.sig, multi_dep.sig);
    assert_eq!(single_mod.canonical, "\"test-core\"");
    assert_eq!(single_mod.sig, multi_mod.sig);
    assert!(matches!(
        single_miss,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        json_non_array,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        }) if detail.contains("requires an array")
    ));
}

#[test]
fn test_xml_rejects_dtd_xxe_entity_expansion_malformed_and_excessive_depth() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let xxe = dir.path().join("xxe.xml");
    let laughs = dir.path().join("laughs.xml");
    let doctype = dir.path().join("doctype.xml");
    let malformed = dir.path().join("bad.xml");
    let deep = dir.path().join("deep.xml");

    fs::write(
        &xxe,
        "<!DOCTYPE foo [ <!ENTITY xxe SYSTEM \"file:///etc/passwd\"> ]><root>&xxe;</root>",
    )
    .unwrap();
    fs::write(
        &laughs,
        "<!DOCTYPE lolz [ <!ENTITY a \"aaaa\"> <!ENTITY b \"&a;&a;\"> ]><root>&b;</root>",
    )
    .unwrap();
    fs::write(&doctype, "<!DOCTYPE project><project/>").unwrap();
    fs::write(&malformed, "<project><unclosed></project>").unwrap();
    let depth = MAX_STRUCTURED_DEPTH + 4;
    let deep_xml = format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
    fs::write(&deep, deep_xml).unwrap();

    // Act & Assert
    for (path, rel) in [
        (&xxe, "xxe.xml"),
        (&laughs, "laughs.xml"),
        (&doctype, "doctype.xml"),
        (&malformed, "bad.xml"),
        (&deep, "deep.xml"),
    ] {
        let err = StructuredConfigExtractor::extract(path, rel, None, SliceKind::Body).unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ..
                }
            ),
            "expected Broken error for {rel}, got {err:?}"
        );
    }
}

#[test]
fn test_xml_preserves_namespace_prefixes_on_colliding_attrs_and_elements() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let xml_f = dir.path().join("ns.xml");
    fs::write(
        &xml_f,
        concat!(
            "<root xmlns=\"urn:default\" xmlns:a=\"urn:a\" xmlns:b=\"urn:b\"",
            " id=\"plain\" a:id=\"from-a\" b:id=\"from-b\" xml:lang=\"en\">\n",
            "  <item>def</item>\n",
            "  <a:item>alpha</a:item>\n",
            "  <b:item>beta</b:item>\n",
            "</root>\n",
        ),
    )
    .unwrap();

    // Act
    let plain_id =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.@id"), SliceKind::Value)
            .unwrap();
    let a_id =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.@a:id"), SliceKind::Value)
            .unwrap();
    let b_id =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.@b:id"), SliceKind::Value)
            .unwrap();
    let xml_lang = StructuredConfigExtractor::extract(
        &xml_f,
        "ns.xml",
        Some("root.@xml:lang"),
        SliceKind::Value,
    )
    .unwrap();
    let def_item =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.item"), SliceKind::Value)
            .unwrap();
    let a_item =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.a:item"), SliceKind::Value)
            .unwrap();
    let b_item =
        StructuredConfigExtractor::extract(&xml_f, "ns.xml", Some("root.b:item"), SliceKind::Value)
            .unwrap();

    // Assert
    assert_eq!(plain_id.canonical, "\"plain\"");
    assert_eq!(a_id.canonical, "\"from-a\"");
    assert_eq!(b_id.canonical, "\"from-b\"");
    assert_eq!(xml_lang.canonical, "\"en\"");
    assert_eq!(def_item.canonical, "\"def\"");
    assert_eq!(a_item.canonical, "\"alpha\"");
    assert_eq!(b_item.canonical, "\"beta\"");
}

#[test]
fn test_xml_rejects_nested_20k_xmlns_and_flat_5k_namespaces_fast() {
    // Arrange
    let mut nested_20k = String::with_capacity(20_000 * 24);
    for idx in 0..20_000 {
        write!(nested_20k, "<a xmlns:n{idx}=\"urn:n{idx}\">").unwrap();
    }
    for _ in 0..20_000 {
        nested_20k.push_str("</a>");
    }

    let mut flat_5k = String::from("<root");
    for idx in 0..5_000 {
        write!(flat_5k, " xmlns:n{idx}=\"urn:n{idx}\"").unwrap();
    }
    flat_5k.push_str("/>");

    // Act
    let start = Instant::now();
    let nested_err = parse_xml_to_json(&nested_20k, "nested.xml").unwrap_err();
    let flat_err = parse_xml_to_json(&flat_5k, "flat.xml").unwrap_err();
    let elapsed = start.elapsed();

    // Assert
    assert!(matches!(
        nested_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("XML nesting depth exceeds limit")
    ));
    assert!(matches!(
        flat_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ref detail,
            ..
        } if detail.contains("XML namespace declaration count exceeds limit")
    ));
    assert!(
        elapsed < Duration::from_millis(100),
        "adversarial XML rejection took too long: {elapsed:?}"
    );
}

#[test]
fn test_xml_namespace_scope_matches_roxmltree_precedence_across_shadowing_and_redeclarations() {
    // Arrange: covers default namespace, prefix shadowing (same ns count!), same URI bound to
    // child prefix overriding parent prefix, default+prefixed same URI, undeclared default (`xmlns=""`),
    // xml:lang, and inherited scope without own xmlns.
    let xml = concat!(
        "<root xmlns=\"urn:def\" xmlns:a=\"urn:shared\" xmlns:b=\"urn:b\" xml:lang=\"en\" b:top=\"1\">\n",
        "  <plain a:attr=\"v1\"/>\n",
        "  <a:first/>\n",
        "  <shadow xmlns:a=\"urn:new-a\" a:k=\"rebound\">\n",
        "    <a:child b:attr=\"inherited\">ok</a:child>\n",
        "  </shadow>\n",
        "  <alias xmlns:c=\"urn:shared\">\n",
        "    <c:using_c a:also_shared=\"yes\"/>\n",
        "  </alias>\n",
        "  <def_override xmlns=\"urn:b\">\n",
        "    <b:as_default b:k=\"attr-on-def\"/>\n",
        "  </def_override>\n",
        "  <undeclared xmlns=\"\">\n",
        "    <bare>no-ns</bare>\n",
        "  </undeclared>\n",
        "  <p:self_decl xmlns:p=\"urn:p\" p:x=\"42\"/>\n",
        "</root>\n",
    );

    // Act
    let (json, _) = parse_xml_to_json(xml, "ns_shadow.xml").unwrap();
    let doc = roxmltree::Document::parse(xml).unwrap();

    // Assert: verify NamespaceScope matches roxmltree::Node::default_namespace & lookup_prefix
    // for every element and every URI in the document.
    let uris = [
        "urn:def",
        "urn:shared",
        "urn:b",
        "urn:new-a",
        "urn:p",
        "",
        XML_NAMESPACE_URI,
    ];
    for node in doc.descendants().filter(roxmltree::Node::is_element) {
        let scope = NamespaceScope::from_node(node);
        assert_eq!(
            scope.default_ns,
            node.default_namespace(),
            "default_namespace mismatch on {:?}",
            node.tag_name()
        );
        for uri in uris {
            let expected = if uri == XML_NAMESPACE_URI {
                Some("xml")
            } else {
                node.namespaces()
                    .find(|ns| ns.uri() == uri && ns.name().is_some_and(|n| !n.is_empty()))
                    .and_then(roxmltree::Namespace::name)
            };
            assert_eq!(
                scope.lookup_prefix(uri),
                expected,
                "lookup_prefix({uri:?}) mismatch on {:?}",
                node.tag_name()
            );
        }
    }

    // Assert: verify exact JSON keys produced by inherited NamespaceScope walk.
    let root = &json["root"];
    assert_eq!(root["@xml:lang"], "en");
    assert_eq!(root["@b:top"], "1");
    assert_eq!(root["plain"]["@a:attr"], "v1");
    assert_eq!(root["a:first"], "");
    assert_eq!(root["shadow"]["@a:k"], "rebound");
    assert_eq!(root["shadow"]["a:child"]["@b:attr"], "inherited");
    assert_eq!(root["shadow"]["a:child"]["#text"], "ok");
    // Child `xmlns:c="urn:shared"` precedes inherited `xmlns:a="urn:shared"` in roxmltree.
    assert_eq!(root["alias"]["c:using_c"]["@c:also_shared"], "yes");
    // `def_override` sets default namespace to `urn:b`, so element `<b:as_default>` uses local key,
    // while attribute `b:k` keeps its named prefix per XML Namespaces 1.0 §6.2.
    assert_eq!(root["def_override"]["as_default"]["@b:k"], "attr-on-def");
    assert_eq!(root["undeclared"]["bare"], "no-ns");
    assert_eq!(root["p:self_decl"]["@p:x"], "42");
}

#[test]
fn test_xml_parse_error_is_bounded_for_oversized_malformed_tag() {
    // Arrange: 100 KiB opening tag mismatched with `</B>` causes roxmltree to embed the tag name
    let huge_tag = "A".repeat(100_000);
    let malformed = format!("<{huge_tag}></B>");

    // Act
    let err = parse_xml_to_json(&malformed, "huge_tag.xml").unwrap_err();

    // Assert
    let ClaimLockError::TargetResolution {
        kind: IssueKind::Broken,
        detail,
        ..
    } = err
    else {
        panic!("expected Broken error, got {err:?}");
    };
    assert!(
        detail.starts_with("invalid XML: "),
        "unexpected prefix: {detail}"
    );
    assert!(
        detail.len() < 512,
        "XML error detail exceeded 512 bytes ({} bytes)",
        detail.len()
    );
    assert!(
        detail.ends_with("..."),
        "truncated XML error should end with ellipsis: {detail}"
    );
}

#[test]
fn test_xml_prefixed_attributes_preserve_prefix_when_default_namespace_shares_uri() {
    // Arrange: XML Namespaces 1.0 §6.2 — default namespace never applies to attributes
    let same_elem = r#"<root xmlns="urn:foo" xmlns:p="urn:foo" attr="1" p:attr="2" p:only="3"/>"#;
    let inherited =
        r#"<root xmlns:p="urn:foo"><child xmlns="urn:foo" attr="1" p:attr="2"/></root>"#;

    // Act
    let (same_json, _) = parse_xml_to_json(same_elem, "same.xml").unwrap();
    let (inh_json, _) = parse_xml_to_json(inherited, "inherited.xml").unwrap();

    // Assert: unprefixed and prefixed attributes stay distinct without silent collision
    assert_eq!(same_json["root"]["@attr"], "1");
    assert_eq!(same_json["root"]["@p:attr"], "2");
    assert_eq!(same_json["root"]["@p:only"], "3");
    assert_eq!(same_json["root"].get("@only"), None);

    assert_eq!(inh_json["root"]["child"]["@attr"], "1");
    assert_eq!(inh_json["root"]["child"]["@p:attr"], "2");
}

#[test]
fn test_xml_depth_128_boundary_allows_leaf_attribute_and_text_rejects_129() {
    // Arrange (#24): 128-deep XML with leaf attribute and mixed text passes; 129-deep fails closed
    let wrap_open = "<a>".repeat(MAX_STRUCTURED_DEPTH - 1);
    let wrap_close = "</a>".repeat(MAX_STRUCTURED_DEPTH - 1);
    let depth_128_attr = format!("{wrap_open}<leaf k=\"v\"/>{wrap_close}");
    let depth_128_attr_text = format!("{wrap_open}<leaf k=\"v\">hi</leaf>{wrap_close}");
    let depth_129_plain = format!("{wrap_open}<a><leaf/></a>{wrap_close}");
    let depth_129_attr = format!("{wrap_open}<a><leaf k=\"v\"/></a>{wrap_close}");

    // Act
    let (parsed_attr, _) = parse_xml_to_json(&depth_128_attr, "d128_attr.xml").unwrap();
    let (parsed_attr_text, _) =
        parse_xml_to_json(&depth_128_attr_text, "d128_attr_text.xml").unwrap();
    let err_129_plain = parse_xml_to_json(&depth_129_plain, "d129.xml").unwrap_err();
    let err_129_attr = parse_xml_to_json(&depth_129_attr, "d129_attr.xml").unwrap_err();

    // Assert
    let mut cur_attr = &parsed_attr;
    let mut cur_text = &parsed_attr_text;
    for _ in 0..(MAX_STRUCTURED_DEPTH - 1) {
        cur_attr = &cur_attr["a"];
        cur_text = &cur_text["a"];
    }
    assert_eq!(cur_attr["leaf"]["@k"], "v");
    assert_eq!(cur_text["leaf"]["@k"], "v");
    assert_eq!(cur_text["leaf"]["#text"], "hi");

    for err in [err_129_plain, err_129_attr] {
        assert!(matches!(
            err,
            ClaimLockError::TargetResolution {
                kind: IssueKind::Broken,
                ref detail,
                ..
            } if detail.contains("XML nesting depth exceeds limit")
        ));
    }
}
