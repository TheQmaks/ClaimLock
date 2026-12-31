mod c_splice;
mod comments;
mod csharp_strings;
mod directive;
mod generic_strings;
mod markdown;
mod markdown_claims;
mod mdx;
mod multiline_scan;
mod php_strings;
mod raw_strings;
mod shell_case;
mod shell_heredoc;
mod shell_scan;
mod shell_syntax;
mod syntax_table;
mod yaml_scan;

#[cfg(test)]
#[path = "../../tests/unit/scanner/mod.rs"]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use memchr::memmem;
use rayon::prelude::*;

use crate::config::{
    RepoMounts, VerifiedDirCache, is_symlink_open_error, open_regular_nofollow,
    resolve_walked_repo_path_with_meta,
};
use crate::errors::ClaimLockError;
use crate::extractors::languages::language_for_path;
use crate::extractors::{is_markdown_path, normalize_newlines};
use crate::models::{BindingKey, Directive, DirectiveErrorItem, IssueKind};

use self::comments::{scan_generic_comments, scan_treesitter_comments};
#[cfg(test)]
use self::directive::{MAX_CLAIM_TEXT_BYTES, MAX_SELECTOR_BYTES};
use self::directive::{
    make_dir_error, parse_directive_body_with_mounts, strip_claimlock_prefix, truncate_claim_text,
};
use self::markdown::{
    is_html_path, is_mdx_path, is_xml_path, scan_html_or_xml, scan_markdown_or_mdx,
};

const BINARY_SNIFF_BYTES: usize = 8192;
const STREAM_PREFILTER_THRESHOLD: u64 = 64 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const PARALLEL_SCAN_THRESHOLD: usize = 16;
const CLAIMLOCK_NEEDLE: &[u8] = b"claimlock:";
const MAX_DIRECTIVES_PER_FILE: usize = 10_000;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ScanResult {
    pub(crate) directives: Vec<Directive>,
    pub(crate) errors: Vec<DirectiveErrorItem>,
    pub(crate) skipped_oversized: HashSet<String>,
}

#[derive(Debug, Clone)]
struct RawDirective {
    line: usize,
    body: String,
    claim_text: String,
}

#[cfg(test)]
pub(crate) fn scan_repo_with_limit(
    repo_root: &Path,
    rel_paths: &[String],
    max_file_bytes: usize,
) -> Result<ScanResult, ClaimLockError> {
    if rel_paths.is_empty() {
        return Ok(ScanResult::default());
    }
    let canonical_root = crate::config::canonicalize_repo_root(repo_root)?;
    let dir_cache = VerifiedDirCache::new();
    let mounts = RepoMounts::default();
    scan_repo_with_mounts_and_cache(
        &canonical_root,
        &mounts,
        rel_paths,
        max_file_bytes,
        &dir_cache,
    )
}

pub(crate) fn scan_repo_with_mounts_and_cache(
    canonical_root: &Path,
    mounts: &RepoMounts,
    rel_paths: &[String],
    max_file_bytes: usize,
    dir_cache: &VerifiedDirCache,
) -> Result<ScanResult, ClaimLockError> {
    if rel_paths.is_empty() {
        return Ok(ScanResult::default());
    }
    let finder = memmem::Finder::new(CLAIMLOCK_NEEDLE);
    let scan_one = |rel_path: &String| {
        scan_file_with_root(
            canonical_root,
            mounts,
            rel_path,
            max_file_bytes,
            &finder,
            Some(dir_cache),
        )
    };
    let per_file: Vec<ScanResult> = if rel_paths.len() >= PARALLEL_SCAN_THRESHOLD {
        // Collect all results before `?` so parallel errors report deterministically in `rel_paths` order.
        let results: Vec<Result<ScanResult, ClaimLockError>> =
            rel_paths.par_iter().map(scan_one).collect();
        results.into_iter().collect::<Result<Vec<_>, _>>()?
    } else {
        rel_paths
            .iter()
            .map(scan_one)
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut combined = ScanResult::default();
    for file_res in per_file {
        combined.directives.extend(file_res.directives);
        combined.errors.extend(file_res.errors);
        combined
            .skipped_oversized
            .extend(file_res.skipped_oversized);
    }
    Ok(combined)
}

enum StreamPrefilter {
    Binary,
    Oversized,
    NoMatch,
    MaybeDirective,
}

fn stream_prefilter_large_file(
    file: &mut File,
    sniff: &[u8],
    max_file_bytes: usize,
    finder: &memmem::Finder<'_>,
) -> std::io::Result<StreamPrefilter> {
    let mut found_needle = finder.find(sniff).is_some();
    let mut total_read = sniff.len();
    let overlap_cap = CLAIMLOCK_NEEDLE.len().saturating_sub(1);
    let mut overlap = overlap_cap.min(sniff.len());
    let mut buf = vec![0u8; overlap_cap + STREAM_CHUNK_BYTES];
    if overlap > 0 {
        buf[..overlap].copy_from_slice(&sniff[sniff.len() - overlap..]);
    }

    loop {
        let remaining_plus_one = max_file_bytes.saturating_add(1).saturating_sub(total_read);
        if remaining_plus_one == 0 {
            return Ok(StreamPrefilter::Oversized);
        }
        let to_read = STREAM_CHUNK_BYTES.min(remaining_plus_one);
        let n = match file.read(&mut buf[overlap..overlap + to_read]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if memchr::memchr(0, &buf[overlap..overlap + n]).is_some() {
            return Ok(StreamPrefilter::Binary);
        }
        total_read = total_read.saturating_add(n);
        if total_read > max_file_bytes {
            return Ok(StreamPrefilter::Oversized);
        }
        let window_end = overlap + n;
        if !found_needle && finder.find(&buf[..window_end]).is_some() {
            found_needle = true;
        }
        let next_overlap = overlap_cap.min(window_end);
        if next_overlap > 0 {
            buf.copy_within(window_end - next_overlap..window_end, 0);
        }
        overlap = next_overlap;
    }

    if found_needle {
        Ok(StreamPrefilter::MaybeDirective)
    } else {
        Ok(StreamPrefilter::NoMatch)
    }
}

fn open_regular_scan_file(
    full_path: &Path,
    cached_meta: Option<fs::Metadata>,
) -> Result<Option<(File, fs::Metadata)>, ClaimLockError> {
    let meta = match cached_meta {
        Some(m) => m,
        None => match fs::symlink_metadata(full_path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        },
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(None);
    }
    let file = match open_regular_nofollow(full_path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound || is_symlink_open_error(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let opened_meta = file.metadata()?;
    Ok(opened_meta
        .file_type()
        .is_file()
        .then_some((file, opened_meta)))
}

fn scan_file_with_root(
    canonical_root: &Path,
    mounts: &RepoMounts,
    rel_path: &str,
    max_file_bytes: usize,
    finder: &memmem::Finder<'_>,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<ScanResult, ClaimLockError> {
    let (norm_rel, full_path, cached_meta) =
        resolve_walked_repo_path_with_meta(canonical_root, rel_path, dir_cache)?;
    let Some((mut file, opened_meta)) = open_regular_scan_file(&full_path, cached_meta)? else {
        return Ok(ScanResult::default());
    };

    // Sniff the opening chunk before allocating for the whole file so large binary assets skip in O(1).
    let mut sniff = [0u8; BINARY_SNIFF_BYTES];
    let sniff_len = read_up_to(&mut file, &mut sniff)?;
    if memchr::memchr(0, &sniff[..sniff_len]).is_some() {
        return Ok(ScanResult::default());
    }
    if opened_meta.len() > max_file_bytes as u64 {
        let mut skipped = ScanResult::default();
        skipped.skipped_oversized.insert(norm_rel);
        return Ok(skipped);
    }

    let bytes = match read_candidate_file_bytes(
        &mut file,
        opened_meta.len(),
        &sniff[..sniff_len],
        max_file_bytes,
        finder,
    )? {
        CandidateRead::Skip => return Ok(ScanResult::default()),
        CandidateRead::Oversized => {
            let mut skipped = ScanResult::default();
            skipped.skipped_oversized.insert(norm_rel);
            return Ok(skipped);
        }
        CandidateRead::Bytes(full) => full,
    };

    let Ok(raw_text) = String::from_utf8(bytes) else {
        return Ok(ScanResult::default());
    };
    let text = normalize_newlines(raw_text);

    let raw_directives = if is_markdown_path(&norm_rel) {
        scan_markdown_or_mdx(&text, is_mdx_path(&norm_rel))
    } else if is_html_path(&norm_rel) {
        scan_html_or_xml(&text, is_xml_path(&norm_rel))
    } else if let Some(lang_id) = language_for_path(&norm_rel) {
        scan_treesitter_comments(lang_id, &text)
    } else {
        scan_generic_comments(&norm_rel, &text)
    };

    Ok(finalize_scan(
        canonical_root,
        mounts,
        &norm_rel,
        raw_directives,
        dir_cache,
    ))
}

enum CandidateRead {
    Skip,
    Oversized,
    Bytes(Vec<u8>),
}

fn read_candidate_file_bytes(
    file: &mut File,
    file_len: u64,
    sniff: &[u8],
    max_file_bytes: usize,
    finder: &memmem::Finder<'_>,
) -> std::io::Result<CandidateRead> {
    let cap = usize::try_from(file_len)
        .unwrap_or(sniff.len())
        .min(max_file_bytes);
    if file_len > STREAM_PREFILTER_THRESHOLD {
        return match stream_prefilter_large_file(file, sniff, max_file_bytes, finder)? {
            StreamPrefilter::Binary | StreamPrefilter::NoMatch => Ok(CandidateRead::Skip),
            StreamPrefilter::Oversized => Ok(CandidateRead::Oversized),
            StreamPrefilter::MaybeDirective => {
                file.seek(SeekFrom::Start(0))?;
                let mut buf = Vec::with_capacity(cap);
                file.take((max_file_bytes as u64).saturating_add(1))
                    .read_to_end(&mut buf)?;
                if buf.len() > max_file_bytes {
                    return Ok(CandidateRead::Oversized);
                }
                Ok(CandidateRead::Bytes(buf))
            }
        };
    }

    let mut buf = Vec::with_capacity(cap);
    buf.extend_from_slice(sniff);
    let remaining_budget = max_file_bytes.saturating_sub(sniff.len());
    file.take((remaining_budget as u64).saturating_add(1))
        .read_to_end(&mut buf)?;

    if memchr::memchr(0, &buf[sniff.len()..]).is_some() {
        return Ok(CandidateRead::Skip);
    }
    if buf.len() > max_file_bytes {
        return Ok(CandidateRead::Oversized);
    }
    if finder.find(&buf).is_none() {
        return Ok(CandidateRead::Skip);
    }
    Ok(CandidateRead::Bytes(buf))
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

fn finalize_scan(
    canonical_root: &Path,
    mounts: &RepoMounts,
    source: &str,
    mut raw_directives: Vec<RawDirective>,
    dir_cache: Option<&VerifiedDirCache>,
) -> ScanResult {
    let mut result = ScanResult::default();
    let mut seen: HashMap<BindingKey, usize> = HashMap::new();

    if raw_directives.len() > MAX_DIRECTIVES_PER_FILE {
        let overflow_line = raw_directives[MAX_DIRECTIVES_PER_FILE].line;
        raw_directives.truncate(MAX_DIRECTIVES_PER_FILE);
        result.errors.push(*make_dir_error(
            source,
            overflow_line,
            IssueKind::Broken,
            source,
            &format!("file exceeds maximum of {MAX_DIRECTIVES_PER_FILE} directives"),
            String::new(),
        ));
    }

    for raw in raw_directives {
        match parse_directive_body_with_mounts(
            &raw.body,
            canonical_root,
            mounts,
            source,
            raw.line,
            raw.claim_text,
            dir_cache,
        ) {
            Ok(dir) => {
                let key = dir.key();
                if let Some(&first_line) = seen.get(&key) {
                    let target = dir.target();
                    let detail = if dir.id.is_empty() {
                        format!(
                            "duplicate binding in same file (first seen at line {first_line}); add id=<slug> to disambiguate"
                        )
                    } else {
                        format!(
                            "duplicate binding in same file with id={} (first seen at line {first_line}); use a distinct id=<slug>",
                            dir.id
                        )
                    };
                    result.errors.push(DirectiveErrorItem {
                        source: dir.source,
                        line: dir.line,
                        kind: IssueKind::DuplicateBinding,
                        raw_target: target,
                        target_path: Some(dir.target_path),
                        resolved_target_path: dir.resolved_target_path,
                        symlink_hops: dir.symlink_hops,
                        slice: Some(dir.slice),
                        id: dir.id,
                        detail,
                        claim_text: dir.claim_text,
                    });
                } else {
                    seen.insert(key, dir.line);
                    result.directives.push(dir);
                }
            }
            Err(err) => result.errors.push(*err),
        }
    }

    result
}
