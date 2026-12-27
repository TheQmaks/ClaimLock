mod format;

#[cfg(test)]
#[path = "../../tests/unit/cli/mod.rs"]
mod tests;

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::config::find_repo_root;
use crate::engine::{
    CheckOptions, ClaimLockEngine, ConfirmOptions, ConfirmScope, InitOptions, LockOptions,
    SkillInstallPath,
};
use crate::errors::ClaimLockError;

use self::format::{
    format_check_text, format_confirm_text, format_init_text, format_lock_text, format_refs_text,
    format_status_text, sanitize_terminal_multiline, sanitize_terminal_text, write_json,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "claimlock",
    version,
    about = "Deterministic offline linter and AST lockfile for non-compiler-checked claims"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Verify all directives against claimlock.lock
    #[command(visible_alias = "lint")]
    Check(CheckArgs),

    /// Add UNLOCKED directives and prune ORPHAN entries (never overwrites STALE)
    Lock(LockArgs),

    /// Explicitly confirm STALE claims and update their locked evidence
    Confirm(ConfirmArgs),

    /// Find all live directives referencing a target file, symbol, config key, or heading
    Refs(RefsArgs),

    /// Print status summary of all live directives and lockfile bindings
    Status(StatusArgs),

    /// Initialize .claimlock.toml, claimlock.lock, and optional AI agent skill
    Init(InitArgs),
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Optional files or directories to check (matches source OR target)
    paths: Vec<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,

    /// Check bindings touching files modified in git index or worktree
    #[arg(long, conflicts_with = "base")]
    changed_only: bool,

    /// Check bindings touching files changed since <git-ref>...HEAD
    #[arg(long, value_name = "GIT_REF", conflicts_with = "changed_only")]
    base: Option<String>,

    #[command(flatten)]
    policy: CheckPolicyArgs,
}

#[derive(Debug, Args)]
struct CheckPolicyArgs {
    /// Fail on ORPHAN and UNLOCKED regardless of .claimlock.toml
    #[arg(long, conflicts_with_all = ["no_fail_orphan", "no_fail_unlocked"])]
    strict: bool,

    /// Do not fail exit code on ORPHAN bindings
    #[arg(long)]
    no_fail_orphan: bool,

    /// Do not fail exit code on UNLOCKED bindings
    #[arg(long)]
    no_fail_unlocked: bool,
}

#[derive(Debug, Args)]
struct LockArgs {
    /// Optional source files or directories to limit lock scope
    sources: Vec<String>,

    /// Compute lock changes without writing claimlock.lock
    #[arg(long)]
    dry_run: bool,

    /// Keep ORPHAN bindings instead of pruning them
    #[arg(long)]
    no_prune: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
}

#[derive(Debug, Args)]
struct ConfirmArgs {
    /// Source file or directory containing STALE claims to confirm
    #[arg(conflicts_with = "all")]
    source: Option<String>,

    /// Restrict confirmation to a specific target (path or path#selector)
    #[arg(long)]
    target: Option<String>,

    /// Confirm all STALE bindings across the repository
    #[arg(long, conflicts_with = "source")]
    all: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
}

#[derive(Debug, Args)]
struct RefsArgs {
    /// Target path or path#selector to look up
    target: String,

    /// Match only exact target string (disable hierarchical containment)
    #[arg(long)]
    exact: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
}

// Clap uses Option<Option<String>> to distinguish absent flag, bare flag, and explicit DIR.
#[derive(Debug, Args)]
#[allow(clippy::option_option)]
struct InitArgs {
    /// Install embedded SKILL.md for AI coding agents (defaults to .agents/skills/claimlock)
    #[arg(long, value_name = "DIR", num_args = 0..=1)]
    agent_skill: Option<Option<String>>,

    /// Install embedded onboarding SKILL.md for auditing and binding an existing repo (defaults to .agents/skills/claimlock-onboard)
    #[arg(long, value_name = "DIR", num_args = 0..=1)]
    onboard_skill: Option<Option<String>>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
}

#[derive(Debug, Serialize)]
struct CliErrorEnvelope<'a> {
    error: CliErrorBody<'a>,
}

#[derive(Debug, Serialize)]
struct CliErrorBody<'a> {
    code: &'a str,
    message: String,
}

fn command_format(cmd: &Commands) -> OutputFormat {
    match cmd {
        Commands::Check(a) => a.format,
        Commands::Lock(a) => a.format,
        Commands::Confirm(a) => a.format,
        Commands::Refs(a) => a.format,
        Commands::Status(a) => a.format,
        Commands::Init(a) => a.format,
    }
}

fn requests_json_output(args: &[OsString]) -> bool {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let Some(text) = arg.to_str() else {
            continue;
        };
        if text == "--" {
            break;
        }
        if text == "--format=json" {
            return true;
        }
        if text == "--format" && iter.next().and_then(|v| v.to_str()) == Some("json") {
            return true;
        }
    }
    false
}

fn emit_json_error<W1: Write, W2: Write>(
    stdout: &mut W1,
    stderr: &mut W2,
    code: &str,
    message: &str,
) {
    let envelope = CliErrorEnvelope {
        error: CliErrorBody {
            code,
            message: message.to_owned(),
        },
    };
    if write_json(stdout, &envelope).is_err() {
        drop(writeln!(
            stderr,
            "error: {}",
            sanitize_terminal_text(message)
        ));
    }
}

/// Executes the `claimlock` CLI with colorized output disabled and returns a process exit code.
///
/// Exit codes follow the CLI contract: `0` on success, `1` on verification/blocking issues,
/// and `2` on usage, configuration, lockfile, git, or I/O errors.
pub fn run_cli<I, T, W1, W2>(args: I, cwd: &Path, stdout: &mut W1, stderr: &mut W2) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
    W1: Write,
    W2: Write,
{
    run_cli_with_color(args, cwd, false, stdout, stderr)
}

/// Executes the `claimlock` CLI with explicit ANSI color control and returns a process exit code.
///
/// Exit codes follow the CLI contract: `0` on success, `1` on verification/blocking issues,
/// and `2` on usage, configuration, lockfile, git, or I/O errors.
pub fn run_cli_with_color<I, T, W1, W2>(
    args: I,
    cwd: &Path,
    use_color: bool,
    stdout: &mut W1,
    stderr: &mut W2,
) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
    W1: Write,
    W2: Write,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            let kind = err.kind();
            if matches!(
                kind,
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                drop(write!(stdout, "{err}"));
                return 0;
            }
            if requests_json_output(&raw_args) {
                emit_json_error(stdout, stderr, "USAGE_ERROR", err.to_string().trim());
            } else {
                drop(write!(
                    stderr,
                    "{}",
                    sanitize_terminal_multiline(&err.to_string())
                ));
            }
            return 2;
        }
    };

    let format = command_format(&cli.command);
    let repo_root = find_repo_root(cwd);
    let engine = ClaimLockEngine::with_cwd(repo_root, cwd.to_path_buf());
    let result = match cli.command {
        Commands::Check(args) => handle_check(&engine, args, use_color, stdout),
        Commands::Lock(args) => handle_lock(&engine, args, use_color, stdout, stderr),
        Commands::Confirm(args) => handle_confirm(&engine, args, use_color, stdout, stderr),
        Commands::Refs(args) => handle_refs(&engine, &args, use_color, stdout),
        Commands::Status(args) => handle_status(&engine, &args, use_color, stdout),
        Commands::Init(args) => handle_init(&engine, args, stdout),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            if format == OutputFormat::Json {
                emit_json_error(stdout, stderr, err.code(), &err.to_string());
            } else {
                drop(writeln!(
                    stderr,
                    "error: {}",
                    sanitize_terminal_text(&err.to_string())
                ));
            }
            2
        }
    }
}

fn handle_check<W: Write>(
    engine: &ClaimLockEngine,
    args: CheckArgs,
    use_color: bool,
    stdout: &mut W,
) -> Result<i32, ClaimLockError> {
    let opts = CheckOptions {
        paths: args.paths,
        changed_only: args.changed_only,
        base_ref: args.base,
        strict: args.policy.strict,
        fail_on_orphan: args.policy.no_fail_orphan.then_some(false),
        fail_on_unlocked: args.policy.no_fail_unlocked.then_some(false),
    };
    let report = engine.check(&opts)?;
    match args.format {
        OutputFormat::Json => write_json(stdout, &report)?,
        OutputFormat::Text => format_check_text(stdout, &report, use_color)?,
    }
    Ok(i32::from(report.failed))
}

fn handle_lock<W1: Write, W2: Write>(
    engine: &ClaimLockEngine,
    args: LockArgs,
    use_color: bool,
    stdout: &mut W1,
    stderr: &mut W2,
) -> Result<i32, ClaimLockError> {
    let report = engine.lock(&LockOptions {
        sources: args.sources,
        dry_run: args.dry_run,
        prune: !args.no_prune,
    })?;

    match args.format {
        OutputFormat::Json => write_json(stdout, &report)?,
        OutputFormat::Text => format_lock_text(stdout, stderr, &report, args.dry_run, use_color)?,
    }

    if !report.errors.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

fn handle_confirm<W1: Write, W2: Write>(
    engine: &ClaimLockEngine,
    args: ConfirmArgs,
    use_color: bool,
    stdout: &mut W1,
    stderr: &mut W2,
) -> Result<i32, ClaimLockError> {
    let scope = match (args.source, args.all) {
        (Some(source), false) => ConfirmScope::Source(source),
        (None, true) => ConfirmScope::All,
        (None, false) => {
            return Err(ClaimLockError::Usage(
                "confirm requires either <source> or --all".to_owned(),
            ));
        }
        (Some(_), true) => {
            return Err(ClaimLockError::Usage(
                "cannot combine <source> with --all".to_owned(),
            ));
        }
    };
    let report = engine.confirm(&ConfirmOptions {
        scope,
        target: args.target,
    })?;

    match args.format {
        OutputFormat::Json => write_json(stdout, &report)?,
        OutputFormat::Text => format_confirm_text(stdout, stderr, &report, use_color)?,
    }

    if !report.errors.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

fn handle_refs<W: Write>(
    engine: &ClaimLockEngine,
    args: &RefsArgs,
    use_color: bool,
    stdout: &mut W,
) -> Result<i32, ClaimLockError> {
    let matches = engine.refs(&args.target, args.exact)?;
    match args.format {
        OutputFormat::Json => write_json(stdout, &matches)?,
        OutputFormat::Text => format_refs_text(stdout, &matches, &args.target, use_color)?,
    }
    Ok(0)
}

fn handle_status<W: Write>(
    engine: &ClaimLockEngine,
    args: &StatusArgs,
    use_color: bool,
    stdout: &mut W,
) -> Result<i32, ClaimLockError> {
    let report = engine.status()?;
    match args.format {
        OutputFormat::Json => write_json(stdout, &report)?,
        OutputFormat::Text => format_status_text(stdout, &report, use_color)?,
    }
    Ok(0)
}

fn handle_init<W: Write>(
    engine: &ClaimLockEngine,
    args: InitArgs,
    stdout: &mut W,
) -> Result<i32, ClaimLockError> {
    let report = engine.init(&InitOptions {
        agent_skill: args
            .agent_skill
            .map(|opt| opt.map_or(SkillInstallPath::Default, SkillInstallPath::Custom)),
        onboard_skill: args
            .onboard_skill
            .map(|opt| opt.map_or(SkillInstallPath::Default, SkillInstallPath::Custom)),
    })?;
    match args.format {
        OutputFormat::Json => write_json(stdout, &report)?,
        OutputFormat::Text => format_init_text(stdout, &report)?,
    }
    Ok(0)
}
