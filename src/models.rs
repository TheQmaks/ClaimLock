use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Evidence extraction slice determining which semantic view of a target is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SliceKind {
    /// Canonicalized body of a symbol, file, or Markdown section.
    Body,
    /// Normalized imports and call dependencies of a code symbol.
    Deps,
    /// Existence check for a file, symbol, config key, or heading.
    Exists,
    /// Public/declaration signature of a code symbol.
    Signature,
    /// Canonicalized value of a constant, variable, or structured config key.
    Value,
}

impl SliceKind {
    /// Returns the lowercase wire/directive representation of this slice kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Deps => "deps",
            Self::Exists => "exists",
            Self::Signature => "signature",
            Self::Value => "value",
        }
    }
}

impl fmt::Display for SliceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SliceKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "exists" => Ok(Self::Exists),
            "signature" => Ok(Self::Signature),
            "value" => Ok(Self::Value),
            "deps" => Ok(Self::Deps),
            "body" => Ok(Self::Body),
            other => Err(format!(
                "unsupported slice '{other}' (expected one of: exists, signature, value, deps, body)"
            )),
        }
    }
}

/// Classification of a verification, lock, or confirmation issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum IssueKind {
    /// Target evidence signature changed relative to `claimlock.lock`.
    Stale,
    /// Target file, symbol, key, heading, or oversized source could not be resolved.
    Broken,
    /// Live directive is not yet recorded in `claimlock.lock`.
    Unlocked,
    /// Lockfile entry has no matching live directive in the repository.
    Orphan,
    /// Directive syntax or target path/selector is invalid or escapes the repository.
    InvalidTarget,
    /// Selector matches multiple distinct symbols, overloads, or headings.
    AmbiguousTarget,
    /// Two directives in the same source file share an identical binding key (including `id`).
    DuplicateBinding,
    /// Requested slice kind is not supported for the target file or selector type.
    UnsupportedSlice,
}

impl fmt::Display for IssueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Stale => "STALE",
            Self::Broken => "BROKEN",
            Self::Unlocked => "UNLOCKED",
            Self::Orphan => "ORPHAN",
            Self::InvalidTarget => "INVALID_TARGET",
            Self::AmbiguousTarget => "AMBIGUOUS_TARGET",
            Self::DuplicateBinding => "DUPLICATE_BINDING",
            Self::UnsupportedSlice => "UNSUPPORTED_SLICE",
        };
        f.write_str(s)
    }
}

/// Verification status of a single binding in `status` or `refs` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum BindingStatus {
    /// Live directive matches the locked evidence signature.
    Ok,
    /// Live directive differs from the locked evidence signature.
    Stale,
    /// Directive or target failed to parse or resolve.
    Broken,
    /// Live directive is not recorded in `claimlock.lock`.
    Unlocked,
    /// Lockfile entry has no corresponding live directive.
    Orphan,
}

impl fmt::Display for BindingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Ok => "OK",
            Self::Stale => "STALE",
            Self::Broken => "BROKEN",
            Self::Unlocked => "UNLOCKED",
            Self::Orphan => "ORPHAN",
        };
        f.write_str(s)
    }
}

/// Unique deterministic identifier for a binding in `claimlock.lock`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BindingKey {
    /// Repo-relative POSIX path of the file containing the directive.
    pub source: String,
    /// Repo-relative POSIX target path, optionally followed by `#selector`.
    pub target: String,
    /// Evidence slice kind extracted from the target.
    pub slice: SliceKind,
    /// Optional disambiguation slug (`id=<slug>`), empty when unspecified.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Directive {
    pub(crate) source: String,
    pub(crate) line: usize,
    pub(crate) target_path: String,
    pub(crate) resolved_target_path: Option<String>,
    pub(crate) symlink_hops: Vec<String>,
    pub(crate) selector: Option<String>,
    pub(crate) slice: SliceKind,
    pub(crate) id: String,
    pub(crate) claim_text: String,
    pub(crate) raw_target: String,
}

/// Formats a canonical target string (`path` or `path#selector`), quoting `path` when it contains
/// `#`, begins with `"`, or has leading/trailing whitespace so lockfile keys and target queries
/// split unambiguously.
pub(crate) fn format_target(path: &str, selector: Option<&str>) -> String {
    let needs_quote = path.contains('#')
        || path.starts_with('"')
        || path.starts_with(char::is_whitespace)
        || path.ends_with(char::is_whitespace);
    if !needs_quote {
        return match selector {
            Some(sel) => format!("{path}#{sel}"),
            None => path.to_owned(),
        };
    }
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for ch in path.chars() {
        if matches!(ch, '\\' | '"') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    match selector {
        Some(sel) => format!("{quoted}#{sel}"),
        None => quoted,
    }
}

impl Directive {
    pub(crate) fn target(&self) -> String {
        format_target(&self.target_path, self.selector.as_deref())
    }

    pub(crate) fn resolved_target(&self) -> Option<String> {
        self.resolved_target_path
            .as_deref()
            .map(|phys| format_target(phys, self.selector.as_deref()))
    }

    pub(crate) fn key(&self) -> BindingKey {
        BindingKey {
            source: self.source.clone(),
            target: self.target(),
            slice: self.slice,
            id: self.id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirectiveErrorItem {
    pub(crate) source: String,
    pub(crate) line: usize,
    pub(crate) kind: IssueKind,
    pub(crate) raw_target: String,
    pub(crate) target_path: Option<String>,
    pub(crate) resolved_target_path: Option<String>,
    pub(crate) symlink_hops: Vec<String>,
    pub(crate) slice: Option<SliceKind>,
    pub(crate) id: String,
    pub(crate) detail: String,
    pub(crate) claim_text: String,
}

/// Persisted lockfile record binding a source directive to a target evidence signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Repo-relative POSIX path of the file containing the directive.
    pub source: String,
    /// Repo-relative POSIX target path, optionally followed by `#selector`.
    pub target: String,
    /// Evidence slice kind extracted from the target.
    pub slice: SliceKind,
    /// Content hash (`sha256:...`) of the canonicalized evidence.
    pub sig: String,
    /// Bounded human-readable snapshot used to render unified diffs on drift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// Whether `snapshot` was truncated by line or byte caps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snapshot_truncated: bool,
    /// Optional disambiguation slug (`id=<slug>`), empty when unspecified.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

impl Binding {
    /// Returns the [`BindingKey`] uniquely identifying this binding.
    pub fn key(&self) -> BindingKey {
        BindingKey {
            source: self.source.clone(),
            target: self.target.clone(),
            slice: self.slice,
            id: self.id.clone(),
        }
    }
}

/// Extracted canonical evidence, digest signature, and optional readable snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EvidenceResult {
    /// Canonical normalized representation hashed to produce `sig`.
    pub canonical: String,
    /// Deterministic truncated SHA-256 signature (`sha256:...`).
    pub sig: String,
    /// Bounded human-readable snapshot (`None` for [`SliceKind::Exists`]).
    pub snapshot: Option<String>,
    /// Whether `snapshot` was truncated by line or byte caps.
    pub snapshot_truncated: bool,
}

/// Compact per-node extracted evidence (signature + bounded snapshot, without full canonical text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompactEvidence {
    pub(crate) sig: String,
    pub(crate) snapshot: Option<String>,
    pub(crate) snapshot_truncated: bool,
}

impl From<EvidenceResult> for CompactEvidence {
    fn from(ev: EvidenceResult) -> Self {
        Self {
            sig: ev.sig,
            snapshot: ev.snapshot,
            snapshot_truncated: ev.snapshot_truncated,
        }
    }
}

/// Diagnostic issue emitted by `check`, `lock`, or `confirm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CheckIssue {
    /// Category of the issue.
    pub kind: IssueKind,
    /// Repo-relative POSIX path of the source file containing or owning the binding.
    pub source: String,
    /// 1-based line number of the directive, or `None` for orphan/oversized lockfile issues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Target path or `path#selector` expression.
    pub target: String,
    /// Evidence slice kind when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<SliceKind>,
    /// Surrounding claim text extracted near the directive.
    pub claim_text: String,
    /// Human-readable diagnostic explanation.
    pub detail: String,
    /// Unified diff between locked and current snapshots for `STALE` issues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Optional disambiguation slug (`id=<slug>`), empty when unspecified.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

/// Live directive matching a reverse-reference (`refs`) query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RefMatch {
    /// Repo-relative POSIX path of the file containing the directive.
    pub source: String,
    /// 1-based line number of the directive.
    pub line: usize,
    /// Target path or `path#selector` referenced by the directive.
    pub target: String,
    /// Evidence slice kind requested by the directive.
    pub slice: SliceKind,
    /// Current verification status of the directive against `claimlock.lock`.
    pub status: BindingStatus,
    /// Surrounding claim text extracted near the directive.
    pub claim_text: String,
    /// Optional disambiguation slug (`id=<slug>`), empty when unspecified.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

/// Default per-file byte limit (8 MiB) enforced when scanning and extracting files.
pub const DEFAULT_MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Upper bound (64 MiB) permitted for `scan.max_file_bytes` in `.claimlock.toml`.
pub const MAX_ALLOWED_FILE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanConfig {
    #[serde(default = "default_include")]
    pub(crate) include: Vec<String>,
    #[serde(default = "default_scan_exclude")]
    pub(crate) exclude: Vec<String>,
    #[serde(default = "default_true")]
    pub(crate) respect_gitignore: bool,
    #[serde(default = "default_max_file_bytes")]
    pub(crate) max_file_bytes: usize,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            include: default_include(),
            exclude: default_scan_exclude(),
            respect_gitignore: true,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckConfig {
    #[serde(default = "default_true")]
    pub(crate) fail_on_orphan: bool,
    #[serde(default = "default_true")]
    pub(crate) fail_on_unlocked: bool,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            fail_on_orphan: true,
            fail_on_unlocked: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum RepoMountEntry {
    Path(String),
    Detailed(RepoMountConfig),
}

impl RepoMountEntry {
    pub(crate) fn path(&self) -> &str {
        match self {
            Self::Path(p) => p.as_str(),
            Self::Detailed(cfg) => cfg.path.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepoMountConfig {
    pub(crate) path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(default)]
    pub(crate) scan: ScanConfig,
    #[serde(default)]
    pub(crate) check: CheckConfig,
    #[serde(default)]
    pub(crate) repos: BTreeMap<String, RepoMountEntry>,
}

fn default_include() -> Vec<String> {
    vec!["**/*".to_owned()]
}

fn default_scan_exclude() -> Vec<String> {
    vec![
        "**/*.min.js".to_owned(),
        "**/*.min.css".to_owned(),
        "**/*.bundle.js".to_owned(),
    ]
}

const fn default_true() -> bool {
    true
}

const fn default_max_file_bytes() -> usize {
    DEFAULT_MAX_FILE_BYTES
}

#[cfg(test)]
#[path = "../tests/unit/models.rs"]
mod tests;
