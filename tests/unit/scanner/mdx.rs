use std::fs;

use tempfile::TempDir;

use crate::models::SliceKind;
use crate::scanner::tests::scan_file;

#[test]
fn test_mdx_jsx_comments_single_multiline_inline_and_code_exclusions() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("guide.mdx"),
        concat!(
            "---\n",
            "title: Context Length\n",
            "{/* claimlock: fake/frontmatter.go (exists) */}\n",
            "---\n\n",
            "Default context length is 4096 tokens.\n",
            "{/* claimlock: envconfig/config.go#ContextLength (value) */}\n\n",
            "Inline claim on heading. {/* claimlock: api/types.go#Metrics (signature) */}\n\n",
            "Multi-line JSX directive.\n",
            "{/*\n",
            "claimlock: server/routes.go#Server.PsHandler (exists)\n",
            "*/}\n\n",
            "> Quoted MDX claim.\n",
            "> {/* claimlock: envconfig/config.go#Host (body) */}\n\n",
            "Inline code ignored: `{/* claimlock: fake/inline.go (exists) */}`\n",
            "Escaped brace ignored: \\{/* claimlock: fake/escaped.go (exists) */}\n\n",
            "```mdx\n",
            "{/* claimlock: fake/fenced.go (exists) */}\n",
            "```\n\n",
            "Legacy HTML comment still works in MDX.\n",
            "<!-- claimlock: legacy/still_works.go (exists) -->\n\n",
            "Unclosed JSX comment ignored:\n",
            "{/* claimlock: fake/unclosed.go (exists)\n",
        ),
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "guide.mdx").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    let pairs: Vec<(String, SliceKind, String)> = res
        .directives
        .iter()
        .map(|d| (d.target(), d.slice, d.claim_text.clone()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (
                "envconfig/config.go#ContextLength".to_owned(),
                SliceKind::Value,
                "Default context length is 4096 tokens.".to_owned(),
            ),
            (
                "api/types.go#Metrics".to_owned(),
                SliceKind::Signature,
                "Inline claim on heading.".to_owned(),
            ),
            (
                "server/routes.go#Server.PsHandler".to_owned(),
                SliceKind::Exists,
                "Multi-line JSX directive.".to_owned(),
            ),
            (
                "envconfig/config.go#Host".to_owned(),
                SliceKind::Body,
                "> Quoted MDX claim.".to_owned(),
            ),
            (
                "legacy/still_works.go".to_owned(),
                SliceKind::Exists,
                "Legacy HTML comment still works in MDX.".to_owned(),
            ),
        ]
    );
}

#[test]
fn test_plain_md_does_not_treat_jsx_comments_as_directives() {
    // Arrange: standard .md files must ignore `{/* ... */}` to avoid false positives in prose
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("plain.md"),
        "{/* claimlock: should/not/parse.go (exists) */}\n",
    )
    .unwrap();

    // Act
    let res = scan_file(dir.path(), "plain.md").unwrap();

    // Assert
    assert_eq!(res.errors, Vec::new());
    assert_eq!(res.directives, Vec::new());
}

#[test]
fn test_mdx_heading_slug_strips_inline_jsx_comments() {
    // Arrange
    let slug = crate::extractors::markdown_text::github_slug(
        "Context Length {/* claimlock: envconfig/config.go#ContextLength (value) */}",
    );

    // Assert
    assert_eq!(slug, "context-length");
}
