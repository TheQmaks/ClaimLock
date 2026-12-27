pub(crate) const DEFAULT_CONFIG_TOML: &str = r#"[scan]
include = ["**/*"]
exclude = ["**/*.min.js", "**/*.min.css", "**/*.bundle.js"]
respect_gitignore = true

[check]
fail_on_orphan = true
fail_on_unlocked = true
"#;

pub(crate) const PRE_COMMIT_SNIPPET: &str = concat!(
    "# .pre-commit-config.yaml\n",
    "repos:\n",
    "  - repo: https://github.com/TheQmaks/ClaimLock\n",
    "    rev: v",
    env!("CARGO_PKG_VERSION"),
    "\n",
    "    hooks:\n",
    "      - id: claimlock-check\n",
);

// Keep pinned GitHub Actions SHAs aligned with this repository's CI workflow.
// claimlock: .github/workflows/ci.yml#jobs.check.steps[0].uses (value)
// claimlock: .github/workflows/ci.yml#jobs.check.steps[1].uses (value)
pub(crate) const GITHUB_ACTIONS_SNIPPET: &str = concat!(
    "# .github/workflows/claimlock.yml (GitHub Actions)\n",
    "name: ClaimLock\n",
    "on: [pull_request, push]\n",
    "permissions:\n",
    "  contents: read\n",
    "jobs:\n",
    "  claimlock:\n",
    "    runs-on: ubuntu-latest\n",
    "    steps:\n",
    "      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4.4.0\n",
    "        with:\n",
    "          persist-credentials: false\n",
    "      - uses: dtolnay/rust-toolchain@d915a31d3cb64096b97269d1c7dd6373c82e7d31 # master\n",
    "        with:\n",
    "          toolchain: stable\n",
    "      - name: Install claimlock\n",
    "        run: cargo install --locked --git https://github.com/TheQmaks/ClaimLock --tag v",
    env!("CARGO_PKG_VERSION"),
    "\n",
    "      - name: Check claims\n",
    "        run: claimlock check --strict\n",
);

pub(crate) const AGENT_SKILL_MD: &str = include_str!("../skills/claimlock/SKILL.md");

pub(crate) const ONBOARD_SKILL_MD: &str = include_str!("../skills/claimlock-onboard/SKILL.md");

#[cfg(test)]
#[path = "../tests/unit/templates.rs"]
mod tests;
