use thiserror::Error;

use crate::models::IssueKind;

pub(crate) const MAX_AMBIGUOUS_LINE_SAMPLES: usize = 10;

pub(crate) fn format_ambiguous_lines(sample_lines: &[usize], total_matches: usize) -> String {
    let out = sample_lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let remaining = total_matches.saturating_sub(sample_lines.len());
    if remaining > 0 {
        format!("{out}, ... (and {remaining} more)")
    } else {
        out
    }
}

/// Errors returned by `claimlock` configuration, lockfile, target resolution, git, and CLI operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ClaimLockError {
    /// Failed to read, parse, or validate `.claimlock.toml` or repository root configuration.
    #[error("configuration error: {0}")]
    Config(String),

    /// Failed to read, parse, validate, or atomically persist `claimlock.lock`.
    #[error("lockfile error: {0}")]
    Lockfile(String),

    /// Failed to resolve a target path, selector, or slice into extractable evidence.
    #[error("{kind} for target '{target}': {detail}")]
    TargetResolution {
        /// Classified issue kind for the resolution failure.
        kind: IssueKind,
        /// Target path or `path#selector` expression that failed resolution.
        target: String,
        /// Human-readable explanation of why resolution failed.
        detail: String,
    },

    /// Failed to invoke `git` or parse git status/diff output.
    #[error("git error: {0}")]
    Git(String),

    /// Invalid combination of CLI arguments or options.
    #[error("invalid usage: {0}")]
    Usage(String),

    /// Failed to serialize structured output (such as JSON).
    #[error("serialization error: {0}")]
    Serialization(String),

    /// Underlying filesystem or stream I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub(crate) const MAX_ERROR_TARGET_BYTES: usize = 512;

pub(crate) fn truncate_error_target(raw: &str) -> String {
    if raw.len() <= MAX_ERROR_TARGET_BYTES {
        return raw.to_owned();
    }
    let mut cut = MAX_ERROR_TARGET_BYTES;
    while cut > 0 && !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &raw[..cut])
}

impl ClaimLockError {
    /// Returns the stable machine-readable error code used in JSON error envelopes.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "CONFIG_ERROR",
            Self::Lockfile(_) => "LOCKFILE_ERROR",
            Self::TargetResolution { .. } => "TARGET_ERROR",
            Self::Git(_) => "GIT_ERROR",
            Self::Usage(_) => "USAGE_ERROR",
            Self::Serialization(_) => "SERIALIZATION_ERROR",
            Self::Io(_) => "IO_ERROR",
        }
    }

    pub(crate) fn target_resolution(
        kind: IssueKind,
        target: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let target_str = target.into();
        let bounded = if target_str.len() > MAX_ERROR_TARGET_BYTES {
            truncate_error_target(&target_str)
        } else {
            target_str
        };
        Self::TargetResolution {
            kind,
            target: bounded,
            detail: detail.into(),
        }
    }

    pub(crate) fn broken_target(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::target_resolution(IssueKind::Broken, target, detail)
    }

    pub(crate) fn invalid_target(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::target_resolution(IssueKind::InvalidTarget, target, detail)
    }

    pub(crate) fn unsupported_slice(target: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::target_resolution(IssueKind::UnsupportedSlice, target, detail)
    }

    pub(crate) fn into_target_issue(self) -> (IssueKind, String) {
        match self {
            Self::TargetResolution { kind, detail, .. } => (kind, detail),
            other => (IssueKind::Broken, other.to_string()),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/errors.rs"]
mod tests;
