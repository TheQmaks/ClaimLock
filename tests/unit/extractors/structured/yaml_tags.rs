use super::*;

#[test]
fn test_double_quoted_decodes_to_merge_handles_escapes_and_continuations() {
    // Arrange & Act & Assert
    assert!(double_quoted_decodes_to_merge(b"<<"));
    assert!(double_quoted_decodes_to_merge(br"\x3c\x3c"));
    assert!(double_quoted_decodes_to_merge(br"\u003c<"));
    assert!(double_quoted_decodes_to_merge(br"\U0000003C\x3C"));
    assert!(double_quoted_decodes_to_merge(b"<\\\n  <"));
    assert!(double_quoted_decodes_to_merge(b"\\\n<<"));

    assert!(!double_quoted_decodes_to_merge(b"<"));
    assert!(!double_quoted_decodes_to_merge(b"<<<"));
    assert!(!double_quoted_decodes_to_merge(b"< <"));
    assert!(!double_quoted_decodes_to_merge(br"a\nb"));
    assert!(!double_quoted_decodes_to_merge(br"\x3c\x3c\x3c"));
}

#[test]
fn test_yaml_tag_directives_classify_merge_str_non_specific_and_custom_tags() {
    // Arrange
    let mut dirs = YamlTagDirectives::new();
    dirs.parse_directive(b"%TAG !m! tag:yaml.org,2002:")
        .unwrap();
    dirs.parse_directive(b"%TAG !loc! !local/").unwrap();

    // Act & Assert
    assert_eq!(dirs.classify_tag(b"!!merge"), YamlScalarTag::Merge);
    assert_eq!(
        dirs.classify_tag(b"!<tag:yaml.org,2002:merge>"),
        YamlScalarTag::Merge
    );
    assert_eq!(dirs.classify_tag(b"!m!merge"), YamlScalarTag::Merge);
    assert_eq!(dirs.classify_tag(b"!!str"), YamlScalarTag::ExemptNonMerge);
    assert_eq!(
        dirs.classify_tag(b"!<tag:yaml.org,2002:str>"),
        YamlScalarTag::ExemptNonMerge
    );
    assert_eq!(dirs.classify_tag(b"!"), YamlScalarTag::NonSpecific);
    assert_eq!(dirs.classify_tag(b"!foo"), YamlScalarTag::Other);
    assert_eq!(dirs.classify_tag(b"!loc!merge"), YamlScalarTag::Other);
    assert!(YamlScalarTag::Merge.is_overwide_int_exempt());
    assert!(YamlScalarTag::ExemptNonMerge.is_overwide_int_exempt());
    assert!(!YamlScalarTag::NonSpecific.is_overwide_int_exempt());
    assert!(!YamlScalarTag::Other.is_overwide_int_exempt());
}

#[test]
fn test_is_overwide_yaml_int_scalar_distinguishes_boundaries() {
    // Arrange & Act & Assert
    assert!(!is_overwide_yaml_int_scalar(
        "340282366920938463463374607431768211455"
    )); // u128::MAX
    assert!(is_overwide_yaml_int_scalar(
        "340282366920938463463374607431768211456"
    )); // u128::MAX + 1
    assert!(is_overwide_yaml_int_scalar(
        "-170141183460469231731687303715884105729"
    )); // i128::MIN - 1
    assert!(!is_overwide_yaml_int_scalar(
        "0340282366920938463463374607431768211457"
    )); // leading zero kept as string
    assert!(!is_overwide_yaml_int_scalar(
        "340282366920938463463374607431768211457 "
    )); // trailing whitespace is rejected by caller before check
}

#[test]
fn test_yaml_tag_directives_decode_percent_escapes_split_merge_and_reject_overflow() {
    // Arrange (S1 + S2)
    let mut dirs = YamlTagDirectives::new();
    assert!(dirs.parse_directive(b"%TAG !e! %21").is_ok());
    assert!(
        dirs.parse_directive(b"%TAG !m! tag:yaml.org,2002:mer")
            .is_ok()
    );
    assert!(
        dirs.parse_directive(b"%TAG !pm! tag:yaml.org,2002:%6d")
            .is_ok()
    );

    // Assert: percent-encoded local tags are classified as Other (not exempt)
    assert_eq!(dirs.classify_tag(b"!<%21foo>"), YamlScalarTag::Other);
    assert_eq!(dirs.classify_tag(b"!e!foo"), YamlScalarTag::Other);
    assert_eq!(
        dirs.classify_tag(b"!<tag:yaml.org,2002:%6derge>"),
        YamlScalarTag::Merge
    );
    assert_eq!(dirs.classify_tag(b"!!%6derge"), YamlScalarTag::Merge);
    assert_eq!(dirs.classify_tag(b"!m!ge"), YamlScalarTag::Merge);
    assert_eq!(dirs.classify_tag(b"!pm!erge"), YamlScalarTag::Merge);
    assert_eq!(
        dirs.classify_tag(b"!<tag:yaml.org,2002:%73tr>"),
        YamlScalarTag::ExemptNonMerge
    );
    assert_eq!(dirs.classify_tag(b"!<%ZZbad>"), YamlScalarTag::Unknown);

    // Assert: >128 distinct %TAG directives trigger overflow and fail closed
    let mut overflow = YamlTagDirectives::new();
    let lines: Vec<String> = (0..129)
        .map(|i| format!("%TAG !a{i}! tag:example.com,2000:"))
        .collect();
    for line in &lines[..128] {
        assert!(overflow.parse_directive(line.as_bytes()).is_ok());
    }
    assert!(overflow.parse_directive(lines[128].as_bytes()).is_err());
    assert_eq!(overflow.classify_tag(b"!!str"), YamlScalarTag::Unknown);
    overflow.clear();
    assert_eq!(
        overflow.classify_tag(b"!!str"),
        YamlScalarTag::ExemptNonMerge
    );
}

#[test]
fn test_yaml_tag_directives_reject_nul_invalid_utf8_overlong_pct_and_non_alpha_handle() {
    // Arrange (Pass 35 #6, #8)
    let mut dirs = YamlTagDirectives::new();
    assert!(dirs.parse_directive(b"%TAG !a! tag:yaml.org,2002:").is_ok());
    let overlong_valid_pct = format!("!<tag:yaml.org,2002:{}>", "%61".repeat(5_000));
    let overlong_bad_utf8 = format!("!{}%ed%a0%80", "a".repeat(5_000));

    // Act & Assert: NUL (%00) and invalid UTF-8 (%C0%AF, >4KiB surrogate %ed%a0%80) fail closed
    assert_eq!(dirs.classify_tag(b"!!str%00x"), YamlScalarTag::Unknown);
    assert_eq!(dirs.classify_tag(b"!!merge%00x"), YamlScalarTag::Unknown);
    assert_eq!(dirs.classify_tag(b"!%C0%AF"), YamlScalarTag::Unknown);
    assert_eq!(
        dirs.classify_tag_checked(overlong_bad_utf8.as_bytes()),
        Err("YAML tag contains invalid UTF-8")
    );
    // Valid >4KiB %-encoded URI tag is streamed cleanly without losing ExemptNonMerge
    assert_eq!(
        dirs.classify_tag(overlong_valid_pct.as_bytes()),
        YamlScalarTag::ExemptNonMerge
    );
    // %TAG directive with invalid UTF-8 %-escape fails closed
    assert!(dirs.parse_directive(b"%TAG !bad! !%ed%a0%80").is_err());
    // `!a/!b` must NOT split at the second `!` because `/` is not a YAML handle word char
    assert_eq!(dirs.classify_tag(b"!a/!b"), YamlScalarTag::Other);
    assert!(!YamlScalarTag::Unknown.is_overwide_int_exempt());
}
