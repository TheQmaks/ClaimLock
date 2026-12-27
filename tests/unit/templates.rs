use super::*;
use crate::models::Config;

#[test]
fn test_default_config_toml_parses_to_config_default() {
    let parsed: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
    assert_eq!(parsed, Config::default());
}

#[test]
fn test_snippets_match_hooks_version_and_strict_check() {
    let hooks = include_str!("../../.pre-commit-hooks.yaml");
    assert!(hooks.contains("id: claimlock-check"));
    assert!(PRE_COMMIT_SNIPPET.contains("id: claimlock-check"));
    assert!(PRE_COMMIT_SNIPPET.contains(&format!("rev: v{}", env!("CARGO_PKG_VERSION"))));
    assert!(PRE_COMMIT_SNIPPET.contains("https://github.com/TheQmaks/ClaimLock"));
    assert!(!PRE_COMMIT_SNIPPET.contains("<owner>"));
    assert!(!PRE_COMMIT_SNIPPET.contains("OWNER"));
    assert!(GITHUB_ACTIONS_SNIPPET.contains("permissions:\n  contents: read"));
    assert!(GITHUB_ACTIONS_SNIPPET.contains("persist-credentials: false"));
    assert!(GITHUB_ACTIONS_SNIPPET.contains(&format!(
        "cargo install --locked --git https://github.com/TheQmaks/ClaimLock --tag v{}",
        env!("CARGO_PKG_VERSION")
    )));
    assert!(GITHUB_ACTIONS_SNIPPET.contains("claimlock check --strict"));
    assert!(GITHUB_ACTIONS_SNIPPET.contains("toolchain: stable"));
    assert!(!GITHUB_ACTIONS_SNIPPET.contains("actions/checkout@v4"));
    assert!(!GITHUB_ACTIONS_SNIPPET.contains("dtolnay/rust-toolchain@stable"));
    assert!(!GITHUB_ACTIONS_SNIPPET.contains("fetch-depth: 0"));
}
