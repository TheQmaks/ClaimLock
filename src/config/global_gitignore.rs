use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicUsize;

use ignore::gitignore::Gitignore;

use super::gitignore::{load_gitignore_from_path, resolve_relative_no_symlink};
use super::{MAX_METADATA_FILE_BYTES, read_bounded_regular_string};

#[derive(Debug, Default)]
pub(super) struct GlobalGitignoreEnv {
    pub(super) git_config_global: Option<PathBuf>,
    pub(super) xdg_config_home: Option<PathBuf>,
    pub(super) home: Option<PathBuf>,
    pub(super) git_config_system: Option<PathBuf>,
    pub(super) git_config_nosystem: bool,
}

impl GlobalGitignoreEnv {
    pub(super) fn from_process_env() -> Self {
        let git_config_global = std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from);
        let xdg_config_home = non_empty_env_path("XDG_CONFIG_HOME");
        #[cfg(windows)]
        let home = non_empty_env_path("HOME").or_else(|| non_empty_env_path("USERPROFILE"));
        #[cfg(not(windows))]
        let home = non_empty_env_path("HOME");
        let git_config_nosystem =
            parse_git_env_bool(std::env::var_os("GIT_CONFIG_NOSYSTEM").as_deref());
        let git_config_system = if git_config_nosystem {
            None
        } else {
            match std::env::var_os("GIT_CONFIG_SYSTEM") {
                Some(val) if val.is_empty() => None,
                Some(val) => Some(PathBuf::from(val)),
                None => Some(PathBuf::from("/etc/gitconfig")),
            }
        };
        Self {
            git_config_global,
            xdg_config_home,
            home,
            git_config_system,
            git_config_nosystem,
        }
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExcludesConfigDecision {
    Set(PathBuf),
    Cleared,
    Unset,
}

fn parse_git_env_bool(val: Option<&std::ffi::OsStr>) -> bool {
    let Some(trimmed) = val.and_then(|v| v.to_str()).map(str::trim) else {
        return false;
    };
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return false;
    }
    trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("yes")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.parse::<i64>().is_ok_and(|n| n != 0)
}

fn xdg_config_dir(env: &GlobalGitignoreEnv) -> Option<PathBuf> {
    env.xdg_config_home
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
        .cloned()
        .or_else(|| env.home.as_ref().map(|h| h.join(".config")))
}

pub(super) fn build_global_gitignore_with_env(
    base: &Path,
    env: &GlobalGitignoreEnv,
    total_bytes: &AtomicUsize,
) -> Option<Gitignore> {
    let excludes_path = resolve_global_excludes_path(env)?;
    let resolved_path = if excludes_path.is_relative() {
        resolve_relative_file_no_symlink(base, &excludes_path)?
    } else {
        excludes_path
    };
    load_gitignore_from_path(base, &resolved_path, total_bytes)
}

fn resolve_relative_file_no_symlink(base: &Path, rel: &Path) -> Option<PathBuf> {
    let file_name = rel.file_name()?;
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let dir = if parent.as_os_str().is_empty() {
        if base.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            base.to_path_buf()
        }
    } else {
        let start = if parent
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf())
        } else {
            base.to_path_buf()
        };
        resolve_relative_no_symlink(&start, parent)?
    };
    Some(dir.join(file_name))
}

fn is_null_device_path(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path == Path::new("/dev/null")
    }
    #[cfg(windows)]
    {
        path.to_str().is_some_and(|s| {
            s.eq_ignore_ascii_case("NUL")
                || s.eq_ignore_ascii_case(r"\\.\NUL")
                || s.eq_ignore_ascii_case("//./NUL")
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        false
    }
}

pub(super) fn resolve_global_excludes_path(env: &GlobalGitignoreEnv) -> Option<PathBuf> {
    let xdg_dir = xdg_config_dir(env);
    let mut candidates: Vec<(PathBuf, bool)> = Vec::with_capacity(3);
    if let Some(global_cfg) = env.git_config_global.as_ref() {
        if !global_cfg.as_os_str().is_empty() {
            candidates.push((global_cfg.clone(), true));
        }
    } else {
        if let Some(home) = env.home.as_deref() {
            candidates.push((home.join(".gitconfig"), false));
        }
        if let Some(xdg) = xdg_dir.as_deref() {
            candidates.push((xdg.join("git/config"), false));
        }
    }
    if !env.git_config_nosystem
        && let Some(sys_cfg) = env.git_config_system.as_deref()
        && !sys_cfg.as_os_str().is_empty()
    {
        candidates.push((sys_cfg.to_path_buf(), true));
    }

    for (path, allow_null_device) in &candidates {
        if *allow_null_device && is_null_device_path(path) {
            continue;
        }
        match read_bounded_gitconfig_excludes(path, env.home.as_deref()).ok()? {
            ExcludesConfigDecision::Set(excludes) => return Some(excludes),
            ExcludesConfigDecision::Cleared => return None,
            ExcludesConfigDecision::Unset => {}
        }
    }
    xdg_dir.map(|dir| dir.join("git/ignore"))
}

fn read_bounded_gitconfig_excludes(
    path: &Path,
    home: Option<&Path>,
) -> Result<ExcludesConfigDecision, ()> {
    let Some(content) =
        read_bounded_regular_string(path, MAX_METADATA_FILE_BYTES).map_err(|_| ())?
    else {
        return Ok(ExcludesConfigDecision::Unset);
    };
    Ok(parse_core_excludes_file(&content, home))
}

/// Joins Git-config `\` line continuations inside values while preserving section/key structure,
/// escaped `\\` pairs, quoted vs unquoted state, `\r\n`/`\n` endings, and `#`/`;` comments.
fn join_gitconfig_logical_lines(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut continuing = false;
    let mut in_quotes = false;

    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if !continuing {
            in_quotes = false;
            let Some(val_start) = value_start_offset_in_line(line) else {
                out.push(line.to_owned());
                continue;
            };
            if let Some(bs_rel) =
                scan_gitconfig_value_continuation(&line[val_start..], &mut in_quotes)
            {
                current.clear();
                current.push_str(&line[..val_start + bs_rel]);
                continuing = true;
            } else {
                out.push(line.to_owned());
            }
        } else if let Some(bs_rel) = scan_gitconfig_value_continuation(line, &mut in_quotes) {
            current.push_str(&line[..bs_rel]);
        } else {
            current.push_str(line);
            out.push(std::mem::take(&mut current));
            continuing = false;
            in_quotes = false;
        }
    }

    if continuing {
        out.push(current);
    }
    out
}

fn value_start_offset_in_line(line: &str) -> Option<usize> {
    let mut rest = line.trim_start();
    while rest.starts_with('[') {
        let (_, after) = parse_gitconfig_section(rest)?;
        rest = after.trim_start();
    }
    if rest.starts_with('#') || rest.starts_with(';') {
        return None;
    }
    let eq_idx = find_assignment_eq(rest)?;
    let rest_start = line.len() - rest.len();
    Some(rest_start + eq_idx + 1)
}

fn scan_gitconfig_value_continuation(slice: &str, in_quotes: &mut bool) -> Option<usize> {
    let mut in_comment = false;
    let mut escaped = false;
    let mut cont_backslash_idx = None;

    for (idx, ch) in slice.char_indices() {
        if in_comment {
            break;
        }
        if escaped {
            escaped = false;
            continue;
        }
        if *in_quotes {
            match ch {
                '\\' => {
                    if idx + 1 == slice.len() {
                        cont_backslash_idx = Some(idx);
                    } else {
                        escaped = true;
                    }
                }
                '"' => *in_quotes = false,
                _ => {}
            }
        } else {
            match ch {
                '\\' => {
                    if idx + 1 == slice.len() {
                        cont_backslash_idx = Some(idx);
                    } else {
                        escaped = true;
                    }
                }
                '"' => *in_quotes = true,
                '#' | ';' => in_comment = true,
                _ => {}
            }
        }
    }

    cont_backslash_idx
}

pub(super) fn parse_core_excludes_file(
    content: &str,
    home: Option<&Path>,
) -> ExcludesConfigDecision {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut in_core = false;
    let mut decision = ExcludesConfigDecision::Unset;

    for logical_line in join_gitconfig_logical_lines(content) {
        let mut rest = logical_line.trim_start();
        while !rest.is_empty() {
            if rest.starts_with('#') || rest.starts_with(';') {
                break;
            }
            if rest.starts_with('[') {
                let Some((section_is_core, after)) = parse_gitconfig_section(rest) else {
                    in_core = false;
                    break;
                };
                in_core = section_is_core;
                rest = after.trim_start();
                continue;
            }
            let Some(eq_idx) = find_assignment_eq(rest) else {
                break;
            };
            let key = rest[..eq_idx].trim();
            if in_core && key.eq_ignore_ascii_case("excludesfile") {
                decision = match parse_gitconfig_value(&rest[eq_idx + 1..]) {
                    Some(val) if !val.is_empty() => expand_tilde_path(&val, home)
                        .map_or(ExcludesConfigDecision::Cleared, ExcludesConfigDecision::Set),
                    _ => ExcludesConfigDecision::Cleared,
                };
            }
            break;
        }
    }

    decision
}

fn parse_gitconfig_section(rest: &str) -> Option<(bool, &str)> {
    let inner = rest.strip_prefix('[')?;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            match ch {
                '\\' => escaped = true,
                '"' => in_quotes = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            ']' => {
                let header = &inner[..idx];
                return Some((header.eq_ignore_ascii_case("core"), &inner[idx + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn find_assignment_eq(rest: &str) -> Option<usize> {
    for (idx, b) in rest.bytes().enumerate() {
        match b {
            b'=' => return Some(idx),
            b'#' | b';' => return None,
            _ => {}
        }
    }
    None
}

fn parse_gitconfig_value(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut effective_len = 0usize;

    for ch in raw.trim_start().chars() {
        if escaped {
            let unescaped = match ch {
                '\\' => '\\',
                '"' => '"',
                'n' => '\n',
                't' => '\t',
                'b' => '\x08',
                _ => return None,
            };
            out.push(unescaped);
            effective_len = out.len();
            escaped = false;
            continue;
        }
        if in_quotes {
            match ch {
                '\\' => escaped = true,
                '"' => {
                    in_quotes = false;
                    effective_len = out.len();
                }
                _ => {
                    out.push(ch);
                    effective_len = out.len();
                }
            }
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                    effective_len = out.len();
                }
                '\\' => escaped = true,
                '#' | ';' => break,
                c if c.is_ascii_whitespace() => out.push(c),
                _ => {
                    out.push(ch);
                    effective_len = out.len();
                }
            }
        }
    }
    if in_quotes || escaped {
        return None;
    }
    out.truncate(effective_len);
    Some(out)
}

fn expand_tilde_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw
        .strip_prefix("~/")
        .or_else(|| cfg!(windows).then(|| raw.strip_prefix("~\\")).flatten())
    {
        let trimmed = rest.trim_start_matches(['/', '\\']);
        return home.map(|h| h.join(trimmed));
    }
    if raw.starts_with('~') {
        return None;
    }
    Some(PathBuf::from(raw))
}

#[cfg(test)]
#[path = "../../tests/unit/config/global_gitignore.rs"]
mod tests;
