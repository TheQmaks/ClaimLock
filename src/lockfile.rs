use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tempfile::Builder;

use crate::config::read_bounded_regular_string;
use crate::errors::ClaimLockError;
use crate::extractors::structured::{TomlPrescanLimits, parse_bounded_toml};
use crate::extractors::{MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_LINES};
use crate::models::{Binding, BindingKey, SliceKind};

/// Filename of the `claimlock` lockfile stored at the repository root.
pub const LOCKFILE_NAME: &str = "claimlock.lock";
/// Current supported lockfile schema version.
pub const LOCKFILE_VERSION: u32 = 1;
const MAX_LOCKFILE_BYTES: usize = 16 * 1024 * 1024;

/// In-memory representation of a parsed `claimlock.lock` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    version: u32,
    bindings: BTreeMap<BindingKey, Binding>,
}

impl Default for Lockfile {
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            bindings: BTreeMap::new(),
        }
    }
}

impl Lockfile {
    /// Returns the lockfile schema version.
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Returns all bindings indexed by their deterministic [`BindingKey`].
    pub const fn bindings(&self) -> &BTreeMap<BindingKey, Binding> {
        &self.bindings
    }

    /// Returns all bindings in deterministic lexicographical [`BindingKey`] order.
    pub fn sorted_bindings(&self) -> Vec<&Binding> {
        self.bindings.values().collect()
    }

    pub(crate) fn insert_binding(&mut self, key: BindingKey, binding: Binding) -> Option<Binding> {
        self.bindings.insert(key, binding)
    }

    pub(crate) fn remove_binding(&mut self, key: &BindingKey) -> Option<Binding> {
        self.bindings.remove(key)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLockfile {
    version: u32,
    #[serde(default)]
    bindings: Vec<Binding>,
}

#[derive(Serialize)]
struct SerializedLockfile<'a> {
    version: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    bindings: Vec<SerializedBinding<'a>>,
}

#[derive(Serialize)]
struct SerializedBinding<'a> {
    source: &'a str,
    target: &'a str,
    slice: SliceKind,
    sig: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    snapshot_truncated: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    id: &'a str,
}

impl<'a> From<&'a Binding> for SerializedBinding<'a> {
    fn from(binding: &'a Binding) -> Self {
        let is_exists = binding.slice == SliceKind::Exists;
        Self {
            source: &binding.source,
            target: &binding.target,
            slice: binding.slice,
            sig: &binding.sig,
            snapshot: if is_exists {
                None
            } else {
                binding.snapshot.as_deref()
            },
            snapshot_truncated: !is_exists && binding.snapshot_truncated,
            id: &binding.id,
        }
    }
}

/// Loads `claimlock.lock` from `repo_root`, returning an empty default [`Lockfile`] if missing.
pub fn load_lockfile(repo_root: &Path) -> Result<Lockfile, ClaimLockError> {
    let path = repo_root.join(LOCKFILE_NAME);
    let Some(raw_str) = read_bounded_regular_string(&path, MAX_LOCKFILE_BYTES).map_err(|msg| {
        ClaimLockError::Lockfile(format!("failed to read {}: {msg}", path.display()))
    })?
    else {
        return Ok(Lockfile::default());
    };
    let raw: RawLockfile = parse_bounded_toml(&raw_str, TomlPrescanLimits::LOCKFILE)
        .map_err(|err| ClaimLockError::Lockfile(format!("invalid {}: {err}", path.display())))?;
    if raw.version != LOCKFILE_VERSION {
        return Err(ClaimLockError::Lockfile(format!(
            "unsupported lockfile version {} (expected {LOCKFILE_VERSION})",
            raw.version
        )));
    }
    let mut bindings = BTreeMap::new();
    for binding in raw.bindings {
        if binding.source.is_empty() || binding.target.is_empty() || binding.sig.is_empty() {
            return Err(ClaimLockError::Lockfile(
                "lockfile binding has empty source, target, or sig".to_owned(),
            ));
        }
        if let Some(snapshot) = binding.snapshot.as_deref()
            && (snapshot.len() > MAX_SNAPSHOT_BYTES
                || memchr::memchr_iter(b'\n', snapshot.as_bytes())
                    .nth(MAX_SNAPSHOT_LINES)
                    .is_some())
        {
            return Err(ClaimLockError::Lockfile(format!(
                "lockfile binding snapshot exceeds limit of {MAX_SNAPSHOT_LINES} lines / {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }
        let key = binding.key();
        if bindings.insert(key.clone(), binding).is_some() {
            return Err(ClaimLockError::Lockfile(format!(
                "duplicate binding in {LOCKFILE_NAME}: {} -> {} ({})",
                key.source, key.target, key.slice
            )));
        }
    }
    Ok(Lockfile {
        version: raw.version,
        bindings,
    })
}

/// Atomically writes `lockfile` to `claimlock.lock` inside `repo_root` with deterministic ordering.
pub fn save_lockfile(repo_root: &Path, lockfile: &Lockfile) -> Result<(), ClaimLockError> {
    let serialized_bindings: Vec<SerializedBinding<'_>> = lockfile
        .sorted_bindings()
        .into_iter()
        .map(SerializedBinding::from)
        .collect();
    let raw = SerializedLockfile {
        version: lockfile.version,
        bindings: serialized_bindings,
    };
    let rendered = toml::to_string_pretty(&raw)
        .map_err(|err| ClaimLockError::Lockfile(format!("failed to serialize lockfile: {err}")))?
        .replace("\r\n", "\n");

    let target_path = repo_root.join(LOCKFILE_NAME);
    let existing_perms = match fs::symlink_metadata(&target_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ClaimLockError::Lockfile(format!(
                    "refusing to write {} through symlink",
                    target_path.display()
                )));
            }
            if !meta.file_type().is_file() {
                return Err(ClaimLockError::Lockfile(format!(
                    "refusing to overwrite non-regular file {}",
                    target_path.display()
                )));
            }
            Some(meta.permissions())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(ClaimLockError::Lockfile(format!(
                "failed to inspect {}: {err}",
                target_path.display()
            )));
        }
    };

    let mut temp = Builder::new()
        .prefix(".claimlock.")
        .suffix(".tmp")
        .make_in(repo_root, |path| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
        })
        .map_err(|err| {
            ClaimLockError::Lockfile(format!(
                "failed to create temp lockfile in {}: {err}",
                repo_root.display()
            ))
        })?;
    if let Some(perms) = existing_perms {
        temp.as_file().set_permissions(perms).map_err(|err| {
            ClaimLockError::Lockfile(format!("failed to preserve lockfile permissions: {err}"))
        })?;
    }
    temp.write_all(rendered.as_bytes())
        .map_err(|err| ClaimLockError::Lockfile(format!("failed to write temp lockfile: {err}")))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| ClaimLockError::Lockfile(format!("failed to sync temp lockfile: {err}")))?;
    temp.persist(&target_path).map_err(|err| {
        ClaimLockError::Lockfile(format!(
            "failed to persist {}: {}",
            target_path.display(),
            err.error
        ))
    })?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(repo_root)
        && let Err(_err) = dir.sync_all()
    {
        // Best-effort directory fsync; some filesystems reject syncing directories.
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/lockfile.rs"]
mod tests;
