mod diff;
mod init;
mod issues;
mod scope;
mod snapshot;
mod types;

#[cfg(test)]
#[path = "../../tests/unit/engine/mod.rs"]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::{RepoMounts, canonicalize_repo_root, is_bare_mount_root, load_config};
use crate::errors::ClaimLockError;
use crate::lockfile::{LOCKFILE_NAME, Lockfile, load_lockfile, save_lockfile};
use crate::models::{
    Binding, BindingKey, BindingStatus, CheckIssue, Config, Directive, IssueKind, RefMatch,
};

use self::diff::compute_stale_diff;
use self::issues::{
    binding_from_evidence, binding_from_evidence_with_key, collect_missing_lockfile_issues,
    collect_orphan_keys, collect_oversized_source_errors, collect_scoped_scan_errors,
    directive_error_to_issue, directive_issue, insert_new_bindings, prune_orphan_bindings,
    sort_issues, sort_status_entries,
};
use self::scope::{
    CheckScope, PathScope, matches_optional_scope, normalize_scope_paths, normalize_target_arg,
    resolve_cli_target, target_parts_match_query,
};
use self::snapshot::{EvidenceCache, RepoSnapshot};

pub use self::types::{
    CheckOptions, CheckReport, ConfirmEntry, ConfirmOptions, ConfirmReport, ConfirmScope,
    DEFAULT_AGENT_SKILL_DIR, DEFAULT_ONBOARD_SKILL_DIR, InitAction, InitEntry, InitOptions,
    InitReport, LockOptions, LockReport, SkillInstallPath, StatusEntry, StatusReport,
};

/// Entry point for running `claimlock` verification, locking, confirmation, and query operations
/// against a repository.
#[derive(Debug, Clone)]
pub struct ClaimLockEngine {
    repo_root: PathBuf,
    cwd: PathBuf,
}

impl ClaimLockEngine {
    /// Creates an engine whose repository root and working directory are both `repo_root`.
    pub fn new(repo_root: PathBuf) -> Self {
        let cwd = repo_root.clone();
        Self { repo_root, cwd }
    }

    /// Creates an engine for `repo_root` that resolves relative CLI path arguments against `cwd`.
    pub const fn with_cwd(repo_root: PathBuf, cwd: PathBuf) -> Self {
        Self { repo_root, cwd }
    }

    /// Returns the repository root directory used by this engine.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Returns the working directory used to resolve relative path arguments.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    fn load_repo_meta(&self) -> Result<(Config, Lockfile, RepoMounts), ClaimLockError> {
        let config = load_config(&self.repo_root)?;
        let lockfile = load_lockfile(&self.repo_root)?;
        let canonical_root = canonicalize_repo_root(&self.repo_root)?;
        let mounts = RepoMounts::from_config(&canonical_root, &config)?;
        Ok((config, lockfile, mounts))
    }

    /// Verifies live directives against `claimlock.lock` within the requested scope and policy.
    pub fn check(&self, opts: &CheckOptions) -> Result<CheckReport, ClaimLockError> {
        if opts.changed_only && opts.base_ref.is_some() {
            return Err(ClaimLockError::Usage(
                "cannot combine changed_only with base_ref".to_owned(),
            ));
        }
        if opts.strict
            && (opts.fail_on_orphan == Some(false) || opts.fail_on_unlocked == Some(false))
        {
            return Err(ClaimLockError::Usage(
                "cannot combine strict with fail_on_orphan=false or fail_on_unlocked=false"
                    .to_owned(),
            ));
        }
        let (config, lockfile, mounts) = self.load_repo_meta()?;
        let scope = CheckScope::build(&self.repo_root, &self.cwd, &mounts, opts)?;
        let fail_orphan = opts.strict || opts.fail_on_orphan.unwrap_or(config.check.fail_on_orphan);
        let fail_unlocked = opts.strict
            || opts
                .fail_on_unlocked
                .unwrap_or(config.check.fail_on_unlocked);
        let scan_scope = scope.compute_scan_paths();
        let mut snap = RepoSnapshot::load_with_loaded_meta(
            &self.repo_root,
            config,
            lockfile,
            mounts,
            scan_scope.as_deref(),
        )?;

        let live_keys = snap.live_keys();
        let mut issues = Vec::new();

        for err in &snap.scan.errors {
            let in_scope = match err.target_path.as_deref() {
                Some(tp) => scope.matches_union(
                    &err.source,
                    tp,
                    err.resolved_target_path.as_deref(),
                    &err.symlink_hops,
                ),
                None => scope.matches_source(&err.source),
            };
            if in_scope {
                issues.push(directive_error_to_issue(err));
            }
        }

        let in_scope_dirs: Vec<&Directive> = snap
            .scan
            .directives
            .iter()
            .filter(|dir| {
                scope.matches_union(
                    &dir.source,
                    &dir.target_path,
                    dir.resolved_target_path.as_deref(),
                    &dir.symlink_hops,
                )
            })
            .collect();
        snap.evidence.prewarm(in_scope_dirs.iter().copied());

        let checked_count = in_scope_dirs.len();
        let ok_count = evaluate_check_directives(
            &mut snap.evidence,
            &snap.lockfile,
            &in_scope_dirs,
            &mut issues,
        );
        collect_missing_lockfile_issues(&snap, &scope, &live_keys, &mut issues);

        sort_issues(&mut issues);
        let failed = issues.iter().any(|issue| match issue.kind {
            IssueKind::Orphan => fail_orphan,
            IssueKind::Unlocked => fail_unlocked,
            _ => true,
        });

        Ok(CheckReport {
            issues,
            checked_count,
            ok_count,
            failed,
        })
    }

    /// Locks newly discovered `UNLOCKED` directives and optionally prunes `ORPHAN` bindings
    /// without overwriting `STALE` entries.
    pub fn lock(&self, opts: &LockOptions) -> Result<LockReport, ClaimLockError> {
        let source_scope = normalize_scope_paths(&self.repo_root, &self.cwd, &opts.sources)?;
        let mut snap = RepoSnapshot::load_scoped(
            &self.repo_root,
            source_scope.as_ref().map(PathScope::as_slice),
        )?;
        let live_keys = snap.live_keys();

        let mut errors = collect_scoped_scan_errors(&snap.scan.errors, source_scope.as_ref());
        let in_scope_dirs: Vec<&Directive> = snap
            .scan
            .directives
            .iter()
            .filter(|dir| matches_optional_scope(&dir.source, source_scope.as_ref()))
            .collect();
        snap.evidence.prewarm(in_scope_dirs.iter().copied());

        let (to_add, mut untouched_stale) = evaluate_lock_directives(
            &mut snap.evidence,
            &snap.lockfile,
            &in_scope_dirs,
            &mut errors,
        );
        collect_oversized_source_errors(
            &snap,
            &live_keys,
            source_scope.as_ref(),
            None,
            &mut errors,
        );

        sort_issues(&mut errors);
        sort_issues(&mut untouched_stale);
        if !errors.is_empty() {
            return Ok(LockReport {
                added: Vec::new(),
                pruned: Vec::new(),
                untouched_stale,
                errors,
                wrote_lockfile: false,
            });
        }

        let (added, pruned, wrote_lockfile) = if opts.dry_run {
            let mut added: Vec<BindingKey> = to_add.into_iter().map(|(key, _)| key).collect();
            added.sort();
            let pruned = if opts.prune {
                collect_orphan_keys(&snap.lockfile, &live_keys, source_scope.as_ref())
            } else {
                Vec::new()
            };
            (added, pruned, false)
        } else {
            let mut next_lock = snap.lockfile;
            let added = insert_new_bindings(&mut next_lock, to_add);
            let pruned = if opts.prune {
                prune_orphan_bindings(&mut next_lock, &live_keys, source_scope.as_ref())
            } else {
                Vec::new()
            };
            let lock_missing = !self.repo_root.join(LOCKFILE_NAME).exists();
            let changed = !added.is_empty() || !pruned.is_empty() || lock_missing;
            let wrote = if changed {
                save_lockfile(&self.repo_root, &next_lock)?;
                true
            } else {
                false
            };
            (added, pruned, wrote)
        };

        Ok(LockReport {
            added,
            pruned,
            untouched_stale,
            errors,
            wrote_lockfile,
        })
    }

    /// Explicitly confirms `STALE` bindings within the selected scope and updates `claimlock.lock`.
    pub fn confirm(&self, opts: &ConfirmOptions) -> Result<ConfirmReport, ClaimLockError> {
        let source_scope = match &opts.scope {
            ConfirmScope::Source(s) => {
                normalize_scope_paths(&self.repo_root, &self.cwd, std::slice::from_ref(s))?
            }
            ConfirmScope::All => None,
        };
        let (config, lockfile, mounts) = self.load_repo_meta()?;
        let normalized_target = match opts.target.as_deref() {
            Some(t) => Some(normalize_target_arg(
                &self.repo_root,
                &self.cwd,
                &mounts,
                t,
            )?),
            None => None,
        };

        let mut snap = RepoSnapshot::load_with_loaded_meta(
            &self.repo_root,
            config,
            lockfile,
            mounts,
            source_scope.as_ref().map(PathScope::as_slice),
        )?;
        let live_keys = snap.live_keys();
        let mut errors = collect_scoped_scan_errors(&snap.scan.errors, source_scope.as_ref());
        collect_oversized_source_errors(
            &snap,
            &live_keys,
            source_scope.as_ref(),
            normalized_target.as_ref(),
            &mut errors,
        );

        let candidates = collect_confirm_candidates(
            &snap.scan.directives,
            &snap.lockfile,
            source_scope.as_ref(),
            normalized_target.as_ref(),
        );
        snap.evidence
            .prewarm(candidates.iter().map(|(dir, _)| *dir));

        let confirmed = apply_confirm_candidates(
            &mut snap.evidence,
            &mut snap.lockfile,
            candidates,
            &mut errors,
        );

        sort_issues(&mut errors);
        if !errors.is_empty() {
            return Ok(ConfirmReport {
                confirmed: Vec::new(),
                errors,
                wrote_lockfile: false,
            });
        }

        let wrote_lockfile = if confirmed.is_empty() {
            false
        } else {
            save_lockfile(&self.repo_root, &snap.lockfile)?;
            true
        };

        Ok(ConfirmReport {
            confirmed,
            errors,
            wrote_lockfile,
        })
    }

    /// Finds all live directives referencing `target_query`, using hierarchical containment unless `exact` is true.
    pub fn refs(&self, target_query: &str, exact: bool) -> Result<Vec<RefMatch>, ClaimLockError> {
        let (config, lockfile, mounts) = self.load_repo_meta()?;
        let (norm_path, phys_path, query_sel) =
            resolve_cli_target(&self.repo_root, &self.cwd, &mounts, target_query)?;
        if (norm_path.is_empty() || is_bare_mount_root(&mounts, &norm_path))
            && (exact || query_sel.is_some())
        {
            return Err(ClaimLockError::invalid_target(
                target_query,
                "target path resolves to repository root",
            ));
        }

        let mut snap =
            RepoSnapshot::load_with_loaded_meta(&self.repo_root, config, lockfile, mounts, None)?;
        let matching_dirs: Vec<(&Directive, String)> = snap
            .scan
            .directives
            .iter()
            .filter(|dir| {
                directive_matches_ref_query(dir, &norm_path, phys_path.as_deref(), query_sel, exact)
            })
            .map(|dir| (dir, dir.target()))
            .collect();
        snap.evidence
            .prewarm(matching_dirs.iter().map(|(dir, _)| *dir));
        let mut matches = Vec::with_capacity(matching_dirs.len());

        for (dir, dir_target) in matching_dirs {
            let status = snap.evidence.evaluate_status(&snap.lockfile, dir);
            matches.push(RefMatch {
                source: dir.source.clone(),
                line: dir.line,
                target: dir_target,
                slice: dir.slice,
                status,
                claim_text: dir.claim_text.clone(),
                id: dir.id.clone(),
            });
        }

        matches.sort_by(|a, b| {
            (&a.source, a.line, &a.target, a.slice, &a.id)
                .cmp(&(&b.source, b.line, &b.target, b.slice, &b.id))
        });
        Ok(matches)
    }

    /// Computes a full repository inventory of all live directives, scan errors, and lockfile entries.
    pub fn status(&self) -> Result<StatusReport, ClaimLockError> {
        let mut snap = RepoSnapshot::load(&self.repo_root)?;
        let live_keys = snap.live_keys();
        snap.evidence.prewarm(snap.scan.directives.iter());
        let mut entries = Vec::new();
        let mut counts: BTreeMap<BindingStatus, usize> = BTreeMap::new();

        for err in &snap.scan.errors {
            *counts.entry(BindingStatus::Broken).or_insert(0) += 1;
            entries.push(StatusEntry {
                source: err.source.clone(),
                line: Some(err.line),
                target: err.raw_target.clone(),
                slice: err.slice,
                status: BindingStatus::Broken,
                claim_text: err.claim_text.clone(),
                id: err.id.clone(),
            });
        }

        for dir in &snap.scan.directives {
            let status = snap.evidence.evaluate_status(&snap.lockfile, dir);
            *counts.entry(status).or_insert(0) += 1;
            entries.push(StatusEntry {
                source: dir.source.clone(),
                line: Some(dir.line),
                target: dir.target(),
                slice: Some(dir.slice),
                status,
                claim_text: dir.claim_text.clone(),
                id: dir.id.clone(),
            });
        }

        for (key, binding) in snap.lockfile.bindings() {
            if !live_keys.contains(key) {
                let status = if snap.scan.skipped_oversized.contains(&binding.source) {
                    BindingStatus::Broken
                } else {
                    BindingStatus::Orphan
                };
                *counts.entry(status).or_insert(0) += 1;
                entries.push(StatusEntry {
                    source: binding.source.clone(),
                    line: None,
                    target: binding.target.clone(),
                    slice: Some(binding.slice),
                    status,
                    claim_text: String::new(),
                    id: binding.id.clone(),
                });
            }
        }

        sort_status_entries(&mut entries);
        Ok(StatusReport { entries, counts })
    }
}

fn directive_matches_ref_query(
    dir: &Directive,
    query_logical: &str,
    query_physical: Option<&str>,
    query_sel: Option<&str>,
    exact: bool,
) -> bool {
    let dir_sel = dir.selector.as_deref();
    let query_paths = [Some(query_logical), query_physical];
    let mut dir_paths: Vec<&str> = Vec::with_capacity(2 + dir.symlink_hops.len());
    dir_paths.push(dir.target_path.as_str());
    if let Some(phys) = dir.resolved_target_path.as_deref() {
        dir_paths.push(phys);
    }
    if !exact && query_sel.is_none() {
        dir_paths.extend(dir.symlink_hops.iter().map(String::as_str));
    }
    for dp in dir_paths {
        for qp in query_paths.into_iter().flatten() {
            if target_parts_match_query(dp, dir_sel, qp, query_sel, exact) {
                return true;
            }
        }
    }
    false
}

fn collect_confirm_candidates<'a>(
    directives: &'a [Directive],
    lockfile: &Lockfile,
    source_scope: Option<&PathScope>,
    normalized_target: Option<&scope::TargetFilter>,
) -> Vec<(&'a Directive, BindingKey)> {
    directives
        .iter()
        .filter_map(|dir| {
            if !matches_optional_scope(&dir.source, source_scope) {
                return None;
            }
            let target = dir.target();
            if normalized_target
                .is_some_and(|tf| !tf.matches(&target, dir.resolved_target().as_deref()))
            {
                return None;
            }
            let key = BindingKey {
                source: dir.source.clone(),
                target,
                slice: dir.slice,
                id: dir.id.clone(),
            };
            lockfile.bindings().contains_key(&key).then_some((dir, key))
        })
        .collect()
}

fn evaluate_check_directives(
    evidence: &mut EvidenceCache,
    lockfile: &Lockfile,
    in_scope_dirs: &[&Directive],
    issues: &mut Vec<CheckIssue>,
) -> usize {
    let mut ok_count = 0usize;
    for dir in in_scope_dirs {
        match evidence.extract(dir) {
            Err((kind, detail)) => issues.push(directive_issue(dir, *kind, detail.clone(), None)),
            Ok(ev) => match lockfile.bindings().get(&dir.key()) {
                None => issues.push(directive_issue(
                    dir,
                    IssueKind::Unlocked,
                    "binding is not recorded in claimlock.lock (run `claimlock lock`)".to_owned(),
                    None,
                )),
                Some(locked) if locked.sig != ev.sig => {
                    let diff = compute_stale_diff(locked, ev, &dir.target());
                    issues.push(directive_issue(
                        dir,
                        IssueKind::Stale,
                        format!(
                            "target evidence changed (locked {}, current {})",
                            locked.sig, ev.sig
                        ),
                        Some(diff),
                    ));
                }
                Some(_) => ok_count += 1,
            },
        }
    }
    ok_count
}

fn evaluate_lock_directives(
    evidence: &mut EvidenceCache,
    lockfile: &Lockfile,
    in_scope_dirs: &[&Directive],
    errors: &mut Vec<CheckIssue>,
) -> (Vec<(BindingKey, Binding)>, Vec<CheckIssue>) {
    let mut to_add = Vec::new();
    let mut untouched_stale = Vec::new();
    for dir in in_scope_dirs {
        match evidence.extract(dir) {
            Err((kind, detail)) => errors.push(directive_issue(dir, *kind, detail.clone(), None)),
            Ok(ev) => match lockfile.bindings().get(&dir.key()) {
                None => {
                    let binding = binding_from_evidence(dir, ev);
                    to_add.push((binding.key(), binding));
                }
                Some(locked) if locked.sig != ev.sig => {
                    let diff = compute_stale_diff(locked, ev, &dir.target());
                    untouched_stale.push(directive_issue(
                        dir,
                        IssueKind::Stale,
                        "stale binding left untouched by `lock` (review and run `claimlock confirm`)"
                            .to_owned(),
                        Some(diff),
                    ));
                }
                Some(_) => {}
            },
        }
    }
    (to_add, untouched_stale)
}

fn apply_confirm_candidates(
    evidence: &mut EvidenceCache,
    lockfile: &mut Lockfile,
    candidates: Vec<(&Directive, BindingKey)>,
    errors: &mut Vec<CheckIssue>,
) -> Vec<ConfirmEntry> {
    let mut confirmed = Vec::new();
    for (dir, key) in candidates {
        let Some(locked) = lockfile.bindings().get(&key) else {
            continue;
        };
        match evidence.extract(dir) {
            Err((kind, detail)) => errors.push(directive_issue(dir, *kind, detail.clone(), None)),
            Ok(ev) => {
                if locked.sig != ev.sig {
                    let diff = compute_stale_diff(locked, ev, &key.target);
                    let updated = binding_from_evidence_with_key(&key, ev);
                    lockfile.insert_binding(key.clone(), updated);
                    confirmed.push(ConfirmEntry {
                        key,
                        claim_text: dir.claim_text.clone(),
                        diff: Some(diff),
                    });
                }
            }
        }
    }
    confirmed
}
