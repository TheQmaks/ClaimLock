use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::config::{
    RepoMounts, VerifiedDirCache, canonicalize_repo_root, list_repo_files_scoped, load_config,
};
use crate::errors::ClaimLockError;
use crate::extractors::{ExtractorRegistry, TargetQuery, extract_many_for_target_file};
use crate::lockfile::{Lockfile, load_lockfile};
use crate::models::{BindingKey, BindingStatus, Config, Directive, IssueKind, SliceKind};
use crate::scanner::{ScanResult, scan_repo_with_mounts_and_cache};

pub(super) use crate::models::CompactEvidence as CachedEvidence;

type CacheKey = (String, Option<String>, SliceKind);
type CachedExtract = Result<CachedEvidence, (IssueKind, String)>;

const PARALLEL_EXTRACT_FILE_THRESHOLD: usize = 4;

pub(super) struct RepoSnapshot {
    pub(super) config: Config,
    pub(super) lockfile: Lockfile,
    pub(super) scan: ScanResult,
    pub(super) evidence: EvidenceCache,
}

impl RepoSnapshot {
    pub(super) fn load(repo_root: &Path) -> Result<Self, ClaimLockError> {
        Self::load_scoped(repo_root, None)
    }

    pub(super) fn load_with_loaded_meta(
        repo_root: &Path,
        config: Config,
        lockfile: Lockfile,
        mounts: RepoMounts,
        scope_paths: Option<&[String]>,
    ) -> Result<Self, ClaimLockError> {
        let canonical_root = canonicalize_repo_root(repo_root)?;
        let files = list_repo_files_scoped(&canonical_root, &config, scope_paths)?;
        let dir_cache = VerifiedDirCache::new();
        let scan = scan_repo_with_mounts_and_cache(
            &canonical_root,
            &mounts,
            &files,
            config.scan.max_file_bytes,
            &dir_cache,
        )?;
        let evidence = EvidenceCache::new(
            config.scan.max_file_bytes,
            canonical_root,
            mounts,
            dir_cache,
        );
        Ok(Self {
            config,
            lockfile,
            scan,
            evidence,
        })
    }

    pub(super) fn load_scoped(
        repo_root: &Path,
        scope_paths: Option<&[String]>,
    ) -> Result<Self, ClaimLockError> {
        let config = load_config(repo_root)?;
        let lockfile = load_lockfile(repo_root)?;
        let canonical_root = canonicalize_repo_root(repo_root)?;
        let mounts = RepoMounts::from_config(&canonical_root, &config)?;
        Self::load_with_loaded_meta(repo_root, config, lockfile, mounts, scope_paths)
    }

    pub(super) fn live_keys(&self) -> HashSet<BindingKey> {
        self.scan.directives.iter().map(Directive::key).collect()
    }
}

pub(super) struct EvidenceCache {
    max_file_bytes: usize,
    canonical_root: PathBuf,
    mounts: RepoMounts,
    dir_cache: VerifiedDirCache,
    registry: ExtractorRegistry,
    results: HashMap<CacheKey, CachedExtract>,
}

impl EvidenceCache {
    fn new(
        max_file_bytes: usize,
        canonical_root: PathBuf,
        mounts: RepoMounts,
        dir_cache: VerifiedDirCache,
    ) -> Self {
        Self {
            max_file_bytes,
            canonical_root,
            mounts,
            dir_cache,
            registry: ExtractorRegistry::with_max_file_bytes(max_file_bytes),
            results: HashMap::new(),
        }
    }

    pub(super) fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub(super) const fn mounts(&self) -> &RepoMounts {
        &self.mounts
    }

    pub(super) const fn dir_cache(&self) -> &VerifiedDirCache {
        &self.dir_cache
    }

    pub(super) fn prewarm<'a>(&mut self, directives: impl IntoIterator<Item = &'a Directive>) {
        let mut grouped: BTreeMap<String, BTreeSet<(Option<String>, SliceKind)>> = BTreeMap::new();
        for dir in directives {
            let key = (dir.target_path.clone(), dir.selector.clone(), dir.slice);
            if self.results.contains_key(&key) {
                continue;
            }
            grouped
                .entry(dir.target_path.clone())
                .or_default()
                .insert((dir.selector.clone(), dir.slice));
        }
        if grouped.len() < PARALLEL_EXTRACT_FILE_THRESHOLD {
            return;
        }
        let work: Vec<(String, Vec<TargetQuery>)> = grouped
            .into_iter()
            .map(|(path, set)| (path, set.into_iter().collect()))
            .collect();
        let canonical_root = &self.canonical_root;
        let mounts = &self.mounts;
        let dir_cache = &self.dir_cache;
        let max_file_bytes = self.max_file_bytes;

        let extracted: Vec<Vec<(CacheKey, CachedExtract)>> = work
            .par_iter()
            .map(|(rel_path, queries)| {
                extract_many_for_target_file(
                    canonical_root,
                    mounts,
                    rel_path,
                    queries,
                    max_file_bytes,
                    dir_cache,
                )
            })
            .collect();

        for batch in extracted {
            for (key, res) in batch {
                self.results.insert(key, res);
            }
        }
    }

    pub(super) fn extract(
        &mut self,
        dir: &Directive,
    ) -> Result<&CachedEvidence, &(IssueKind, String)> {
        let key = (dir.target_path.clone(), dir.selector.clone(), dir.slice);
        let entry = self.results.entry(key).or_insert_with(|| {
            self.registry
                .extract_with_verified_root(
                    &self.canonical_root,
                    &self.mounts,
                    &self.dir_cache,
                    &dir.target_path,
                    dir.selector.as_deref(),
                    dir.slice,
                )
                .map_err(ClaimLockError::into_target_issue)
        });
        entry.as_ref()
    }

    pub(super) fn evaluate_status(
        &mut self,
        lockfile: &Lockfile,
        dir: &Directive,
    ) -> BindingStatus {
        match self.extract(dir) {
            Err(_) => BindingStatus::Broken,
            Ok(ev) => match lockfile.bindings().get(&dir.key()) {
                None => BindingStatus::Unlocked,
                Some(locked) if locked.sig != ev.sig => BindingStatus::Stale,
                Some(_) => BindingStatus::Ok,
            },
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/engine/snapshot.rs"]
mod tests;
