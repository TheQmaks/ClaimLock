use std::fs;

use tempfile::TempDir;

use super::*;
use crate::scanner::tests::scan_file;

#[test]
fn test_closing_and_opening_fence_marker_helpers() {
    assert_eq!(closing_fence_marker("```"), Some((b'`', 3)));
    assert_eq!(closing_fence_marker("  ~~~~  "), Some((b'~', 4)));
    assert_eq!(closing_fence_marker("```toml"), None);
    assert_eq!(closing_fence_marker("---"), None);
    assert!(is_matching_open_fence("```toml", b'`', 3));
    assert!(is_matching_open_fence("```toml", b'`', 4));
    assert!(!is_matching_open_fence("````toml", b'`', 3));
    assert!(!is_matching_open_fence("```a`b", b'`', 3));
    assert!(is_matching_open_fence("~~~bash", b'~', 3));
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
