use std::time::Instant;

use super::*;

#[test]
fn test_csharp_verbatim_prefix_and_step_scanner() {
    assert_eq!(
        csharp_verbatim_kind(b"@\"hi\"", 1),
        Some(CSharpVerbatimKind::Plain)
    );
    assert_eq!(
        csharp_verbatim_kind(b"$@\"hi\"", 2),
        Some(CSharpVerbatimKind::Interpolated)
    );
    assert_eq!(
        csharp_verbatim_kind(b"@$\"hi\"", 2),
        Some(CSharpVerbatimKind::Interpolated)
    );
    assert_eq!(csharp_verbatim_kind(b"foo@\"hi\"", 4), None);
    assert_eq!(csharp_verbatim_kind(b"foo$@\"hi\"", 5), None);
    assert_eq!(csharp_verbatim_kind(b"$\"hi\"", 1), None);

    let mut out = String::new();
    assert_eq!(
        scan_csharp_verbatim_step("$@\"a {{b}} \"\" {x}\"", 3, true, &mut out),
        CSharpStringStep::InterpOpen(15)
    );
    let mut out2 = String::new();
    assert_eq!(
        scan_csharp_verbatim_step("$@\"a {{b}} \"\"\"", 3, true, &mut out2),
        CSharpStringStep::Closed(14)
    );
}

#[test]
fn test_csharp_raw_string_opener_closer_and_interpolation_holes() {
    let mut out = String::new();
    assert_eq!(
        try_open_csharp_raw_string("var s = \"\"\"\"hello\"\"\"\";", 8, &mut out),
        Some(CSharpRawOpen {
            quote_count: 4,
            dollar_count: 0,
            next_pos: 12,
        })
    );
    assert_eq!(out, "\"\"\"\"");

    let mut out2 = String::new();
    assert_eq!(
        try_open_csharp_raw_string("var s = $$\"\"\"hi\"\"\";", 10, &mut out2),
        Some(CSharpRawOpen {
            quote_count: 3,
            dollar_count: 2,
            next_pos: 13,
        })
    );

    // 3 quotes inside a 4-quote raw string do not close it; 4 quotes close it.
    let mut scan_out = String::new();
    assert_eq!(
        scan_csharp_raw_step("\"\"\"\"a\"\"\" b \"\"\"\";", 4, 4, 0, false, &mut scan_out),
        CSharpStringStep::Closed(15)
    );

    // `$$"""` treats `{` as literal and `{{` / `{{{` as interpolation opener.
    let mut interp_out = String::new();
    assert_eq!(
        scan_csharp_raw_step("$$\"\"\"{lit} {{x}}\"\"\"", 5, 3, 2, true, &mut interp_out),
        CSharpStringStep::InterpOpen(13)
    );
    let mut triple_brace_out = String::new();
    assert_eq!(
        scan_csharp_raw_step(
            "$$\"\"\"{{{x}}}\"\"\"",
            5,
            3,
            2,
            true,
            &mut triple_brace_out
        ),
        CSharpStringStep::InterpOpen(8)
    );

    // O(N) performance on long runs of `$`, `"`, `{`, `}`.
    let long_line = format!(
        "{}{}{}{}x{}",
        "$".repeat(20_000),
        "\"".repeat(20_000),
        "{".repeat(19_999),
        "\"".repeat(19_999),
        "\"".repeat(20_000)
    );
    let mut perf_out = String::new();
    let t0 = Instant::now();
    let opened = try_open_csharp_raw_string(&long_line, 20_000, &mut perf_out).unwrap();
    assert_eq!(opened.quote_count, 20_000);
    assert_eq!(opened.dollar_count, 20_000);
    let step = scan_csharp_raw_step(
        &long_line,
        opened.next_pos,
        opened.quote_count,
        opened.dollar_count,
        true,
        &mut perf_out,
    );
    let elapsed = t0.elapsed();
    assert_eq!(step, CSharpStringStep::Closed(long_line.len()));
    assert!(
        elapsed.as_millis() < 3_000,
        "expected O(N) C# raw string scan, took {elapsed:?}"
    );
}

#[test]
fn test_csharp_pass48_regular_interp_and_format_specifier_helpers() {
    assert!(is_csharp_regular_interp(b"$\"hi\"", 1));
    assert!(!is_csharp_regular_interp(b"$@\"hi\"", 2));
    assert!(!is_csharp_regular_interp(b"$$\"hi\"", 2));
    assert!(!is_csharp_regular_interp(b"foo$\"hi\"", 4));

    let mut out = String::new();
    assert_eq!(
        scan_csharp_regular_step("$\"a {{b}} \\\" {x}\"", 2, true, &mut out),
        CSharpStringStep::InterpOpen(14)
    );

    let mut stack = CSharpInterpStack::new();
    let mut mode = ActiveMultiline::CSharpVerbatimInterp;
    let mut code = String::new();
    let line = "{x: // fake}";
    let next = stack.step_verbatim(line, 0, &mut mode, &mut code).unwrap();
    assert_eq!(next, 1);
    assert_eq!(mode, ActiveMultiline::None);
    // `:` at depth 0 enters CSharpInterpFormat
    let after_colon = stack
        .try_step_interp_token(line, 2, &mut mode, &mut code)
        .unwrap();
    assert_eq!(after_colon, 3);
    assert_eq!(mode, ActiveMultiline::CSharpInterpFormat);
    let after_fmt = stack.step_format(line, 3, &mut mode, &mut code).unwrap();
    assert_eq!(after_fmt, line.len());
    assert_eq!(mode, ActiveMultiline::CSharpVerbatimInterp);
}
