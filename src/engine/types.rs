use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::models::{BindingKey, BindingStatus, CheckIssue, SliceKind};

/// Options controlling a [`super::ClaimLockEngine::check`] run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CheckOptions {
    /// Optional repo-relative or cwd-relative file/directory filters (matched against source or target).
    pub paths: Vec<String>,
    /// Limit checks to bindings touching files modified in the git index or worktree.
    pub changed_only: bool,
    /// Limit checks to bindings touching files changed since `<base_ref>...HEAD`.
    pub base_ref: Option<String>,
    /// Fail on `ORPHAN` and `UNLOCKED` bindings regardless of `.claimlock.toml`.
    pub strict: bool,
    /// Optional override for `.claimlock.toml`'s `check.fail_on_orphan` setting.
    pub fail_on_orphan: Option<bool>,
    /// Optional override for `.claimlock.toml`'s `check.fail_on_unlocked` setting.
    pub fail_on_unlocked: Option<bool>,
}

/// Options controlling a [`super::ClaimLockEngine::lock`] run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LockOptions {
    /// Optional source file or directory paths limiting which directives and orphans are processed.
    pub sources: Vec<String>,
    /// Compute lockfile changes without writing `claimlock.lock`.
    pub dry_run: bool,
    /// Prune `ORPHAN` lockfile entries within scope (defaults to `false` via [`Default`]; the CLI enables pruning unless `--no-prune` is passed).
    pub prune: bool,
}

/// Source selection scope for [`super::ClaimLockEngine::confirm`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfirmScope {
    /// Confirm stale bindings belonging to a specific source file or directory.
    Source(String),
    /// Confirm stale bindings across the entire repository.
    All,
}

/// Options controlling a [`super::ClaimLockEngine::confirm`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmOptions {
    /// Source scope selecting which stale bindings may be confirmed.
    pub scope: ConfirmScope,
    /// Optional target (`path` or `path#selector`) restricting which stale bindings are updated.
    pub target: Option<String>,
}

/// Result summary returned by [`super::ClaimLockEngine::check`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CheckReport {
    /// Sorted verification issues detected within scope.
    pub issues: Vec<CheckIssue>,
    /// Number of in-scope live directives evaluated.
    pub checked_count: usize,
    /// Number of in-scope live directives whose evidence matched `claimlock.lock`.
    pub ok_count: usize,
    /// Whether the check failed according to strictness and fail-on policy settings.
    pub failed: bool,
}

/// Result summary returned by [`super::ClaimLockEngine::lock`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LockReport {
    /// Newly locked bindings added (or that would be added under `dry_run`).
    pub added: Vec<BindingKey>,
    /// Orphaned bindings removed (or that would be removed under `dry_run`).
    pub pruned: Vec<BindingKey>,
    /// Existing stale bindings intentionally left untouched by `lock`.
    pub untouched_stale: Vec<CheckIssue>,
    /// Blocking errors that caused `lock` to abort atomically without modifying `claimlock.lock`.
    pub errors: Vec<CheckIssue>,
    /// Whether `claimlock.lock` was written to disk.
    pub wrote_lockfile: bool,
}

/// Single stale binding updated during [`super::ClaimLockEngine::confirm`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfirmEntry {
    /// Deterministic key of the confirmed binding.
    pub key: BindingKey,
    /// Surrounding claim text extracted near the directive.
    pub claim_text: String,
    /// Unified diff between the previous locked snapshot and the newly confirmed snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

/// Result summary returned by [`super::ClaimLockEngine::confirm`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfirmReport {
    /// Stale bindings updated in `claimlock.lock`.
    pub confirmed: Vec<ConfirmEntry>,
    /// Blocking errors that caused `confirm` to abort atomically without modifying `claimlock.lock`.
    pub errors: Vec<CheckIssue>,
    /// Whether `claimlock.lock` was written to disk.
    pub wrote_lockfile: bool,
}

/// Single directive or lockfile record entry returned by [`super::ClaimLockEngine::status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatusEntry {
    /// Repo-relative POSIX path of the source file.
    pub source: String,
    /// 1-based line number of the directive, or `None` for orphan/oversized lockfile entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Target path or `path#selector` expression.
    pub target: String,
    /// Evidence slice kind when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<SliceKind>,
    /// Current verification status of this entry.
    pub status: BindingStatus,
    /// Surrounding claim text extracted near the directive.
    pub claim_text: String,
    /// Optional disambiguation slug (`id=<slug>`), empty when unspecified.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

/// Full repository binding inventory returned by [`super::ClaimLockEngine::status`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatusReport {
    /// Sorted status entries covering scan errors, live directives, and orphaned lockfile bindings.
    pub entries: Vec<StatusEntry>,
    /// Count of entries grouped by [`BindingStatus`].
    pub counts: BTreeMap<BindingStatus, usize>,
}

/// Default repo-relative directory for installing the embedded `claimlock` agent skill.
pub const DEFAULT_AGENT_SKILL_DIR: &str = ".agents/skills/claimlock";
/// Default repo-relative directory for installing the embedded `claimlock` onboarding skill.
pub const DEFAULT_ONBOARD_SKILL_DIR: &str = ".agents/skills/claimlock-onboard";

/// Destination directory selection for an embedded `SKILL.md` template during initialization.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkillInstallPath {
    /// Install into the default repository skill directory.
    Default,
    /// Install into a caller-provided repo-relative or cwd-relative directory.
    Custom(String),
}

/// Options controlling [`super::ClaimLockEngine::init`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InitOptions {
    /// Optional destination for installing the embedded `claimlock` usage skill (`SKILL.md`).
    pub agent_skill: Option<SkillInstallPath>,
    /// Optional destination for installing the embedded `claimlock` onboarding skill (`SKILL.md`).
    pub onboard_skill: Option<SkillInstallPath>,
}

/// Action taken on a file during [`super::ClaimLockEngine::init`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum InitAction {
    /// File did not exist and was created.
    Created,
    /// File already existed and was left untouched.
    Kept,
}

/// Per-file outcome entry returned in [`InitReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InitEntry {
    /// Repo-relative POSIX path of the initialized file.
    pub path: String,
    /// Whether the file was created or preserved.
    pub action: InitAction,
}

/// Result summary returned by [`super::ClaimLockEngine::init`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InitReport {
    /// Ordered list of initialized configuration, lockfile, and skill files.
    pub entries: Vec<InitEntry>,
}

#[cfg(test)]
#[path = "../../tests/unit/engine/types.rs"]
mod tests;
