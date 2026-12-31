use std::fmt::Write as _;
use std::fs;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::scanner::markdown::scan_markdown_or_html;
use crate::scanner::tests::scan_file;

#[test]
fn test_markdown_claim_text_handles_nested_4tick_fence_indented_ticks_and_indented_code() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("nested_fences.md"),
        concat!(
            "````markdown\n",
            "```toml\n",
            "request = 30\n",
            "```\n",
            "````\n",
            "<!-- claimlock: src/cfg.rs#REQ (value) -->\n\n",
            "```markdown\n",
            "intro\n",
            "    ```\n",
            "body\n",
            "```\n",
            "<!-- claimlock: src/cfg.rs#BODY (value) -->\n\n",
            "    indented code\n",
            "    ```\n",
            "<!-- claimlock: src/cfg.rs#AFTER_INDENTED (exists) -->\n",
            "Following paragraph after indented code.\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "nested_fences.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 3);
    assert_eq!(
        res.directives[0].claim_text,
        "````markdown\n```toml\nrequest = 30\n```\n````"
    );
    assert_eq!(
        res.directives[1].claim_text,
        "```markdown\nintro\n```\nbody\n```"
    );
    assert_eq!(
        res.directives[2].claim_text,
        "Following paragraph after indented code."
    );
}

#[test]
fn test_markdown_interleaved_fences_and_blank_directives_stay_linear_time() {
    // Arrange: 20,000-line paragraph + 1,000 interleaved blank-separated directives and 3-line
    // fenced blocks before a heading (would be O(N^2) if fences evicted `last_preceding_claim`).
    let mut adv = String::with_capacity(800_000);
    for _ in 0..20_000 {
        adv.push_str("Paragraph line content for linear cache verification.\n");
    }
    for i in 0..1_000 {
        writeln!(adv, "\n<!-- claimlock: src/a.rs (exists) id=p{i} -->").unwrap();
        writeln!(
            adv,
            "```txt\nx\n```\n<!-- claimlock: src/a.rs (exists) id=f{i} -->"
        )
        .unwrap();
    }
    adv.push_str("\n# Next Heading\n");

    // Act
    let t0 = Instant::now();
    let raw = scan_markdown_or_html(&adv, true);
    let elapsed = t0.elapsed();

    // Assert
    assert_eq!(raw.len(), 2_000);
    assert!(raw[0].claim_text.starts_with("Paragraph line content"));
    assert_eq!(raw[1].claim_text, "```txt\nx\n```");
    assert_eq!(raw[1_998].claim_text, raw[0].claim_text);
    assert!(
        elapsed < Duration::from_secs(2),
        "expected O(N) interleaved fence/paragraph scan, took {elapsed:?}"
    );
}

#[test]
fn test_markdown_claim_text_after_fenced_code_block_and_blockquote() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("fences_and_quotes.md"),
        concat!(
            "```toml\n",
            "[timeouts]\n",
            "request = 30\n",
            "```\n",
            "<!-- claimlock: src/cfg.rs#REQUEST_TIMEOUT (value) -->\n\n",
            "Unrelated paragraph after fence.\n\n",
            "~~~bash\n",
            "claimlock check --strict\n",
            "~~~\n",
            "<!-- claimlock: src/cli.rs#CheckArgs (signature) -->\n\n",
            "Unrelated paragraph after tilde fence.\n\n",
            "> [!NOTE]\n",
            "> Default concurrency is 4 workers.\n",
            "<!-- claimlock: src/worker.rs#DEFAULT_WORKERS (value) -->\n\n",
            "Unrelated paragraph after blockquote.\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "fences_and_quotes.md").unwrap();

    // Assert: each directive binds to its immediately preceding fence or blockquote
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives.len(), 3);
    assert_eq!(
        res.directives[0].claim_text,
        "```toml\n[timeouts]\nrequest = 30\n```"
    );
    assert_eq!(
        res.directives[1].claim_text,
        "~~~bash\nclaimlock check --strict\n~~~"
    );
    assert_eq!(
        res.directives[2].claim_text,
        "> [!NOTE]\n> Default concurrency is 4 workers."
    );
}
