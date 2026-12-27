use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::Path;

use crate::config::{
    ResolvedExtractionTarget, VerifiedDirCache, is_symlink_open_error, open_regular_nofollow,
    resolve_target_for_extraction_with_cache,
};
use crate::errors::ClaimLockError;
use crate::extractors::make_evidence;
use crate::models::{CompactEvidence, EvidenceResult};

pub(super) fn resolve_extract_target(
    canonical_root: &Path,
    rel_path: &str,
    selector: Option<&str>,
    dir_cache: Option<&VerifiedDirCache>,
) -> Result<ResolvedExtractionTarget, ClaimLockError> {
    let resolved = resolve_target_for_extraction_with_cache(canonical_root, rel_path, dir_cache)?;
    if resolved.broken_traversal || resolved.case_mismatch {
        let label = crate::models::format_target(resolved.rel_posix.as_str(), selector);
        let detail = if resolved.case_mismatch {
            "target file not found (path case mismatch)"
        } else {
            "target file not found"
        };
        return Err(ClaimLockError::broken_target(label, detail));
    }
    Ok(resolved)
}

pub(super) fn check_regular_file_exists_compact(
    file_path: &Path,
    target_label: &str,
) -> Result<CompactEvidence, ClaimLockError> {
    check_regular_file_exists(file_path, target_label).map(CompactEvidence::from)
}

pub(super) fn inspect_regular_target(
    path: &Path,
    target_label: &str,
) -> Result<Metadata, ClaimLockError> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        let detail = if err.kind() == std::io::ErrorKind::NotFound {
            "target file not found".to_owned()
        } else {
            format!("failed to inspect target file: {err}")
        };
        ClaimLockError::broken_target(target_label, detail)
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(ClaimLockError::broken_target(
            target_label,
            "target path is not a regular file",
        ));
    }
    Ok(meta)
}

pub(super) fn check_regular_file_exists(
    file_path: &Path,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    inspect_regular_target(file_path, target_label)?;
    Ok(make_evidence("exists".to_owned(), None))
}

pub(super) fn open_target_file(path: &Path) -> std::io::Result<File> {
    open_regular_nofollow(path)
}

pub(super) fn read_utf8_normalized_with_limit(
    path: &Path,
    target_label: &str,
    max_bytes: usize,
) -> Result<String, ClaimLockError> {
    let broken = |msg: &str| ClaimLockError::broken_target(target_label, msg);
    let too_big = || {
        broken(&format!(
            "target file exceeds maximum size of {max_bytes} bytes"
        ))
    };
    let io_err = |action: &str, err: std::io::Error| broken(&format!("failed to {action}: {err}"));

    let meta = inspect_regular_target(path, target_label)?;
    if meta.len() > max_bytes as u64 {
        return Err(too_big());
    }

    let file = open_target_file(path).map_err(|err| {
        if is_symlink_open_error(&err) {
            broken("target path is not a regular file")
        } else {
            io_err("read target file", err)
        }
    })?;
    let opened_meta = file
        .metadata()
        .map_err(|err| io_err("inspect opened target file", err))?;
    if !opened_meta.file_type().is_file() {
        return Err(broken("target path is not a regular file"));
    }

    let mut bytes = Vec::with_capacity(
        usize::try_from(opened_meta.len())
            .unwrap_or(0)
            .min(max_bytes),
    );
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| io_err("read target file", err))?;
    if bytes.len() > max_bytes {
        return Err(too_big());
    }
    if bytes.contains(&0) {
        return Err(broken(
            "target file appears to be binary (contains NUL byte)",
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| broken("target file is not valid UTF-8"))?;
    Ok(normalize_newlines(text))
}

pub(crate) fn normalize_newlines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

pub(crate) fn extension_lowercase(rel_path: &str) -> Option<String> {
    Path::new(rel_path)
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase)
}

#[cfg(test)]
#[path = "../../tests/unit/extractors/io.rs"]
mod tests;
