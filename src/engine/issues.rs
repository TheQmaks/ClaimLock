use std::collections::HashSet;

use crate::config::resolve_directive_target_with_mounts;
use crate::lockfile::Lockfile;
use crate::models::{
    Binding, BindingKey, CheckIssue, Directive, DirectiveErrorItem, IssueKind, SliceKind,
    format_target,
};

use super::StatusEntry;
use super::scope::{CheckScope, PathScope, TargetFilter, matches_optional_scope, split_target};
use super::snapshot::{CachedEvidence, RepoSnapshot};

pub(super) fn collect_missing_lockfile_issues(
    snap: &RepoSnapshot,
    scope: &CheckScope,
    live_keys: &HashSet<BindingKey>,
    issues: &mut Vec<CheckIssue>,
) {
    for (key, binding) in snap.lockfile.bindings() {
        if live_keys.contains(key) {
            continue;
        }
        let (target_path, _) = split_target(&binding.target);
        let in_scope = scope.matches_union(&binding.source, &target_path, None, &[]) || {
            match resolve_directive_target_with_mounts(
                snap.evidence.canonical_root(),
                snap.evidence.mounts(),
                &target_path,
                Some(snap.evidence.dir_cache()),
            ) {
                Ok((_, r)) => scope.matches_union(
                    &binding.source,
                    &target_path,
                    r.physical.as_deref(),
                    &r.symlink_hops,
                ),
                Err((_, _, hops)) => {
                    !hops.is_empty()
                        && scope.matches_union(&binding.source, &target_path, None, &hops)
                }
            }
        };
        if in_scope {
            if snap.scan.skipped_oversized.contains(&binding.source) {
                issues.push(oversized_source_issue(
                    binding,
                    snap.config.scan.max_file_bytes,
                ));
            } else {
                issues.push(CheckIssue {
                    kind: IssueKind::Orphan,
                    source: binding.source.clone(),
                    line: None,
                    target: binding.target.clone(),
                    slice: Some(binding.slice),
                    claim_text: String::new(),
                    detail:
                        "lockfile binding has no matching directive in repository (run `claimlock lock` to prune)"
                            .to_owned(),
                    diff: None,
                    id: binding.id.clone(),
                });
            }
        }
    }
}

pub(super) fn collect_scoped_scan_errors(
    scan_errors: &[DirectiveErrorItem],
    source_scope: Option<&PathScope>,
) -> Vec<CheckIssue> {
    scan_errors
        .iter()
        .filter(|err| matches_optional_scope(&err.source, source_scope))
        .map(directive_error_to_issue)
        .collect()
}

pub(super) fn collect_oversized_source_errors(
    snap: &RepoSnapshot,
    live_keys: &HashSet<BindingKey>,
    source_scope: Option<&PathScope>,
    target_filter: Option<&TargetFilter>,
    errors: &mut Vec<CheckIssue>,
) {
    for (key, binding) in snap.lockfile.bindings() {
        if live_keys.contains(key)
            || !matches_optional_scope(&binding.source, source_scope)
            || !snap.scan.skipped_oversized.contains(&binding.source)
        {
            continue;
        }
        if let Some(tf) = target_filter
            && !tf.matches(&binding.target, None)
        {
            let (t_path, t_sel) = split_target(&binding.target);
            let phys_target = resolve_directive_target_with_mounts(
                snap.evidence.canonical_root(),
                snap.evidence.mounts(),
                &t_path,
                Some(snap.evidence.dir_cache()),
            )
            .ok()
            .and_then(|(_, r)| r.physical)
            .map(|p| format_target(&p, t_sel));
            if !tf.matches(&binding.target, phys_target.as_deref()) {
                continue;
            }
        }
        errors.push(oversized_source_issue(
            binding,
            snap.config.scan.max_file_bytes,
        ));
    }
}

pub(super) fn insert_new_bindings(
    next_lock: &mut Lockfile,
    to_add: Vec<(BindingKey, Binding)>,
) -> Vec<BindingKey> {
    let mut added = Vec::with_capacity(to_add.len());
    for (key, binding) in to_add {
        next_lock.insert_binding(key.clone(), binding);
        added.push(key);
    }
    added.sort();
    added
}

pub(super) fn collect_orphan_keys(
    lockfile: &Lockfile,
    live_keys: &HashSet<BindingKey>,
    source_scope: Option<&PathScope>,
) -> Vec<BindingKey> {
    let mut pruned: Vec<BindingKey> = lockfile
        .bindings()
        .keys()
        .filter(|k| !live_keys.contains(*k) && matches_optional_scope(&k.source, source_scope))
        .cloned()
        .collect();
    pruned.sort();
    pruned
}

pub(super) fn prune_orphan_bindings(
    next_lock: &mut Lockfile,
    live_keys: &HashSet<BindingKey>,
    source_scope: Option<&PathScope>,
) -> Vec<BindingKey> {
    let pruned = collect_orphan_keys(next_lock, live_keys, source_scope);
    for key in &pruned {
        next_lock.remove_binding(key);
    }
    pruned
}

pub(super) fn binding_from_evidence(dir: &Directive, ev: &CachedEvidence) -> Binding {
    binding_from_evidence_with_key(&dir.key(), ev)
}

pub(super) fn binding_from_evidence_with_key(key: &BindingKey, ev: &CachedEvidence) -> Binding {
    Binding {
        source: key.source.clone(),
        target: key.target.clone(),
        slice: key.slice,
        sig: ev.sig.clone(),
        snapshot: if key.slice == SliceKind::Exists {
            None
        } else {
            ev.snapshot.clone()
        },
        snapshot_truncated: key.slice != SliceKind::Exists && ev.snapshot_truncated,
        id: key.id.clone(),
    }
}

pub(super) fn directive_issue(
    dir: &Directive,
    kind: IssueKind,
    detail: String,
    diff: Option<String>,
) -> CheckIssue {
    CheckIssue {
        kind,
        source: dir.source.clone(),
        line: Some(dir.line),
        target: dir.target(),
        slice: Some(dir.slice),
        claim_text: dir.claim_text.clone(),
        detail,
        diff,
        id: dir.id.clone(),
    }
}

pub(super) fn directive_error_to_issue(err: &DirectiveErrorItem) -> CheckIssue {
    CheckIssue {
        kind: err.kind,
        source: err.source.clone(),
        line: Some(err.line),
        target: err.raw_target.clone(),
        slice: err.slice,
        claim_text: err.claim_text.clone(),
        detail: err.detail.clone(),
        diff: None,
        id: err.id.clone(),
    }
}

fn oversized_source_issue(binding: &Binding, max_file_bytes: usize) -> CheckIssue {
    CheckIssue {
        kind: IssueKind::Broken,
        source: binding.source.clone(),
        line: None,
        target: binding.target.clone(),
        slice: Some(binding.slice),
        claim_text: String::new(),
        detail: format!(
            "source file exceeds scan.max_file_bytes ({max_file_bytes} bytes); increase limit in .claimlock.toml or exclude it"
        ),
        diff: None,
        id: binding.id.clone(),
    }
}

pub(super) fn sort_issues(issues: &mut [CheckIssue]) {
    issues.sort_by(|a, b| {
        (
            &a.source,
            a.line.unwrap_or(0),
            &a.target,
            a.slice,
            &a.id,
            a.kind,
        )
            .cmp(&(
                &b.source,
                b.line.unwrap_or(0),
                &b.target,
                b.slice,
                &b.id,
                b.kind,
            ))
    });
}

pub(super) fn sort_status_entries(entries: &mut [StatusEntry]) {
    entries.sort_by(|a, b| {
        (
            &a.source,
            a.line.unwrap_or(0),
            &a.target,
            a.slice,
            &a.id,
            a.status,
        )
            .cmp(&(
                &b.source,
                b.line.unwrap_or(0),
                &b.target,
                b.slice,
                &b.id,
                b.status,
            ))
    });
}

#[cfg(test)]
#[path = "../../tests/unit/engine/issues.rs"]
mod tests;
