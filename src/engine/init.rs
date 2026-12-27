use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::config::{CONFIG_FILE_NAME, normalize_cli_path, resolve_safe_cli_repo_path};
use crate::errors::ClaimLockError;
use crate::lockfile::{LOCKFILE_NAME, Lockfile, save_lockfile};
use crate::templates::{AGENT_SKILL_MD, DEFAULT_CONFIG_TOML, ONBOARD_SKILL_MD};

use super::{
    ClaimLockEngine, DEFAULT_AGENT_SKILL_DIR, DEFAULT_ONBOARD_SKILL_DIR, InitAction, InitEntry,
    InitOptions, InitReport, SkillInstallPath,
};

impl ClaimLockEngine {
    /// Initializes `.claimlock.toml`, `claimlock.lock`, and any requested embedded AI skills
    /// without overwriting existing files.
    pub fn init(&self, opts: &InitOptions) -> Result<InitReport, ClaimLockError> {
        let mut entries = Vec::new();

        let cfg_path = self.repo_root.join(CONFIG_FILE_NAME);
        let cfg_action = if write_file_create_new_no_symlink(&cfg_path, DEFAULT_CONFIG_TOML)? {
            InitAction::Created
        } else {
            InitAction::Kept
        };
        entries.push(InitEntry {
            path: CONFIG_FILE_NAME.to_owned(),
            action: cfg_action,
        });

        let lock_path = self.repo_root.join(LOCKFILE_NAME);
        let lock_action = match fs::symlink_metadata(&lock_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ClaimLockError::Lockfile(format!(
                    "refusing to initialize {} through symlink",
                    lock_path.display()
                )));
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(ClaimLockError::Lockfile(format!(
                    "refusing to initialize {}: path is not a regular file",
                    lock_path.display()
                )));
            }
            Ok(_) => InitAction::Kept,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                save_lockfile(&self.repo_root, &Lockfile::default())?;
                InitAction::Created
            }
            Err(err) => return Err(ClaimLockError::Io(err)),
        };
        entries.push(InitEntry {
            path: LOCKFILE_NAME.to_owned(),
            action: lock_action,
        });

        if let Some(ref skill_path) = opts.agent_skill {
            entries.push(write_skill_file(
                &self.repo_root,
                &self.cwd,
                skill_path,
                DEFAULT_AGENT_SKILL_DIR,
                AGENT_SKILL_MD,
            )?);
        }

        if let Some(ref skill_path) = opts.onboard_skill {
            entries.push(write_skill_file(
                &self.repo_root,
                &self.cwd,
                skill_path,
                DEFAULT_ONBOARD_SKILL_DIR,
                ONBOARD_SKILL_MD,
            )?);
        }

        Ok(InitReport { entries })
    }
}

fn write_skill_file(
    repo_root: &Path,
    cwd: &Path,
    skill_path: &SkillInstallPath,
    default_dir: &str,
    content: &str,
) -> Result<InitEntry, ClaimLockError> {
    let repo_rel_dir = match skill_path {
        SkillInstallPath::Default => default_dir.to_owned(),
        SkillInstallPath::Custom(raw) => {
            if raw.trim().is_empty() {
                return Err(ClaimLockError::invalid_target(
                    raw,
                    "skill directory cannot be empty",
                ));
            }
            let norm = normalize_cli_path(repo_root, cwd, raw)?;
            if norm.is_empty() {
                return Err(ClaimLockError::invalid_target(
                    raw,
                    "skill directory cannot resolve to repository root",
                ));
            }
            norm
        }
    };
    let (norm_dir, abs_dir) = resolve_safe_cli_repo_path(repo_root, &repo_rel_dir)?;
    let skill_rel = format!("{norm_dir}/SKILL.md");
    let (_, skill_file) = resolve_safe_cli_repo_path(repo_root, &skill_rel)?;
    fs::create_dir_all(&abs_dir)?;
    let action = if write_file_create_new_no_symlink(&skill_file, content)? {
        InitAction::Created
    } else {
        InitAction::Kept
    };
    Ok(InitEntry {
        path: skill_rel,
        action,
    })
}

/// Atomically creates `path` only if it does not exist, rejecting symlinks (including dangling
/// symlinks) because POSIX `O_CREAT | O_EXCL` never follows a symlink target.
fn write_file_create_new_no_symlink(path: &Path, content: &str) -> Result<bool, ClaimLockError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ClaimLockError::Config(format!(
                "refusing to write {} through symlink",
                path.display()
            )));
        }
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(ClaimLockError::Config(format!(
                "refusing to write {}: path is not a regular file",
                path.display()
            )));
        }
        Ok(_) => return Ok(false),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(ClaimLockError::Io(err)),
    }

    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            if let Ok(meta) = fs::symlink_metadata(path) {
                if meta.file_type().is_symlink() {
                    return Err(ClaimLockError::Config(format!(
                        "refusing to write {} through symlink",
                        path.display()
                    )));
                }
                if !meta.file_type().is_file() {
                    return Err(ClaimLockError::Config(format!(
                        "refusing to write {}: path is not a regular file",
                        path.display()
                    )));
                }
            }
            return Ok(false);
        }
        Err(err) => return Err(ClaimLockError::Io(err)),
    };
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    Ok(true)
}

#[cfg(test)]
#[path = "../../tests/unit/engine/init.rs"]
mod tests;
