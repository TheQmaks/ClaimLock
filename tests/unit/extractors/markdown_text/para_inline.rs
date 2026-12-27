use std::time::{Duration, Instant};

use super::*;

#[test]
fn test_para_inline_multiline_html_tags_cdata_pi_and_links() {
    // Multiline open tag with quoted attribute (#15)
    let lines1 = [
        ParaLineSlice {
            line_idx: 0,
            rest: "Hello <span",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 1,
            rest: "  title=\"<!-- claimlock: fake.txt -->\">world</span>",
            rel_offset: 0,
        },
    ];
    let mut spans1 = vec![Vec::new(); 2];
    populate_para_suppressed_spans(&lines1, &mut spans1);
    assert_eq!(spans1[0], vec![(6, 11)]);
    assert_eq!(spans1[1], vec![(0, 39), (44, 51)]);

    // Multiline CDATA (#15)
    let lines2 = [
        ParaLineSlice {
            line_idx: 0,
            rest: "Hello <![CDATA[",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 1,
            rest: "<!-- claimlock: fake.txt -->",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 2,
            rest: "]]>",
            rel_offset: 0,
        },
    ];
    let mut spans2 = vec![Vec::new(); 3];
    populate_para_suppressed_spans(&lines2, &mut spans2);
    assert_eq!(spans2[0], vec![(6, 15)]);
    assert_eq!(spans2[1], vec![(0, 28)]);
    assert_eq!(spans2[2], vec![(0, 3)]);

    // Unclosed tag / CDATA must NOT suppress later HTML comments
    let lines3 = [
        ParaLineSlice {
            line_idx: 0,
            rest: "Hello <span",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 1,
            rest: "  title=\"unclosed",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 2,
            rest: "<!-- claimlock: real.txt -->",
            rel_offset: 0,
        },
    ];
    let mut spans3 = vec![Vec::new(); 3];
    populate_para_suppressed_spans(&lines3, &mut spans3);
    assert!(spans3.iter().all(Vec::is_empty));

    // Inline link destination/title and link reference definition (#16)
    let lines4 = [
        ParaLineSlice {
            line_idx: 0,
            rest: "[ref]: https://example.com \"<!-- claimlock: fake1.txt -->\"",
            rel_offset: 0,
        },
        ParaLineSlice {
            line_idx: 1,
            rest: "See [docs](https://example.com \"<!-- claimlock: fake2.txt -->\").",
            rel_offset: 0,
        },
    ];
    let mut spans4 = vec![Vec::new(); 2];
    populate_para_suppressed_spans(&lines4, &mut spans4);
    assert_eq!(spans4[0], vec![(0, lines4[0].rest.len())]);
    assert_eq!(spans4[1], vec![(10, 63)]);
}

#[test]
fn test_para_inline_adversarial_unclosed_links_and_tags_linear() {
    let payload = format!(
        "{}{}{}<span title=\"<!-- claimlock: x.txt -->",
        "[".repeat(5_000),
        "](a ".repeat(5_000),
        "<a x=\"".repeat(5_000),
    );
    let slices = [ParaLineSlice {
        line_idx: 0,
        rest: &payload,
        rel_offset: 0,
    }];
    let mut spans = vec![Vec::new(); 1];
    let t0 = Instant::now();
    populate_para_suppressed_spans(&slices, &mut spans);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "expected O(N) para_inline scan, took {elapsed:?}"
    );
}
