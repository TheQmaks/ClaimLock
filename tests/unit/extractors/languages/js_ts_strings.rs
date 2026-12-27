use super::{decode_js_string_literal, is_js_default_export_name};

#[test]
fn test_decode_js_string_literal_handles_es2022_escapes_and_fallbacks() {
    // Arrange & Act & Assert
    assert_eq!(decode_js_string_literal("default"), "default");
    assert_eq!(decode_js_string_literal("\"default\""), "default");
    assert_eq!(decode_js_string_literal("'\\u0064efault'"), "default");
    assert_eq!(decode_js_string_literal("\"\\u{64}efault\""), "default");
    assert_eq!(
        decode_js_string_literal("\"\\u{00000000000064}efault\""),
        "default"
    );
    assert_eq!(decode_js_string_literal("\"\\x64efault\""), "default");
    assert_eq!(decode_js_string_literal("\"\\default\""), "default");
    assert_eq!(decode_js_string_literal("\"\\uD83D\\uDE00\""), "😀");
    assert_eq!(decode_js_string_literal("\"a\\\nb\\\r\nc\""), "abc");
    assert_eq!(
        decode_js_string_literal("\"\\n\\r\\t\\b\\f\\v\\0\\\"\\\\\""),
        "\n\r\t\u{0008}\u{000C}\u{000B}\0\"\\"
    );
    assert_eq!(decode_js_string_literal("\"\\uD800\""), "\\uD800");
    assert_eq!(decode_js_string_literal("\"\\u{110000}\""), "\\u{110000}");
    assert_eq!(decode_js_string_literal("\"\\u12\""), "\\u12");
    assert_eq!(decode_js_string_literal("\"\\x1\""), "\\x1");
    assert_eq!(decode_js_string_literal("\"abc\\\""), "abc\\");
    assert_eq!(decode_js_string_literal(""), "");
    assert!(is_js_default_export_name("\"\\u0064efault\""));
    assert!(is_js_default_export_name("'\\u{64}efault'"));
    assert!(!is_js_default_export_name("\"other\""));
}

#[test]
fn test_js_ts_strings_pass42_braced_and_mixed_surrogate_pairs() {
    // Adjacent UTF-16 surrogates in \u{...} or mixed \uXXXX/\u{...} combine into scalar char.
    assert_eq!(decode_js_string_literal(r#""\u{D83D}\u{DE00}""#), "😀");
    assert_eq!(decode_js_string_literal(r#""\u{D83D}\uDE00""#), "😀");
    assert_eq!(decode_js_string_literal(r#""\uD83D\u{DE00}""#), "😀");
    // Paired surrogate followed by regular escape continues decoding cleanly.
    assert_eq!(
        decode_js_string_literal(r#""a\u{D83D}\u{DE00}\u{62}""#),
        "a😀b"
    );
    // Unpaired braced surrogates fall back cleanly without panicking.
    assert_eq!(decode_js_string_literal(r#""\u{D83D}x""#), "\\u{D83D}x");
    assert_eq!(decode_js_string_literal(r#""\u{DE00}x""#), "\\u{DE00}x");
}

#[test]
fn test_decode_js_string_literal_unclosed_unicode_braces_and_perf_120k_linear() {
    use std::time::{Duration, Instant};

    // Functional edge cases (#7)
    assert_eq!(decode_js_string_literal(r#""\u{""#), "\\u{");
    assert_eq!(decode_js_string_literal(r#""\u{}""#), "\\u{}");
    assert_eq!(decode_js_string_literal(r#""\u{64}x""#), "dx");
    assert_eq!(decode_js_string_literal(r#""\u{10FFFF}""#), "\u{10FFFF}");
    assert_eq!(decode_js_string_literal(r#""\u{110000}""#), "\\u{110000}");
    assert_eq!(decode_js_string_literal(r#""\u{12g}""#), "\\u{12g}");
    assert_eq!(decode_js_string_literal(r#""\u{000000000061}""#), "a");

    // Performance regression (#7): 120k unclosed `\u{` scans in O(N), never Theta(N^2)
    let raw = format!("\"{}\"", "\\u{".repeat(120_000));
    let start = Instant::now();
    let decoded = decode_js_string_literal(&raw);
    let elapsed = start.elapsed();
    assert_eq!(decoded.len(), 360_000);
    assert!(
        elapsed < Duration::from_millis(500),
        "decode_js_string_literal took too long on 120k unclosed \\u{{: {elapsed:?}"
    );
}
