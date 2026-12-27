use super::decode_go_string_literal;

#[test]
fn test_decode_go_string_literal_unescapes_interpreted_and_preserves_raw_strings() {
    // Arrange & Act & Assert (Pass 42 #8)
    assert_eq!(decode_go_string_literal(r#""f\x6dt""#), "fmt");
    assert_eq!(
        decode_go_string_literal(r#""p42r4go/\x69ota""#),
        "p42r4go/iota"
    );
    assert_eq!(decode_go_string_literal(r#""i\157""#), "io");
    assert_eq!(decode_go_string_literal(r#""\u0066\U0000006dt""#), "fmt");
    assert_eq!(decode_go_string_literal(r#""pkg/\xc3\xa9""#), "pkg/é");
    assert_eq!(
        decode_go_string_literal(r#""\a\b\f\n\r\t\v\\\"""#),
        "\x07\x08\x0c\n\r\t\x0b\\\""
    );
    // Raw strings stay verbatim (except stripping \r per Go spec)
    assert_eq!(decode_go_string_literal(r"`f\x6dt`"), r"f\x6dt");
    assert_eq!(decode_go_string_literal("`a\r\nb`"), "a\nb");
    // Invalid octal (> 255) and invalid UTF-8 fall back safely without panicking
    assert_eq!(decode_go_string_literal(r#""\400""#), r"\400");
    assert_eq!(decode_go_string_literal(r#""\xff""#), r"\xff");
    assert_ne!(
        decode_go_string_literal(r#""\xfe""#),
        decode_go_string_literal(r#""\xff""#)
    );
}
