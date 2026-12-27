use std::io::{self, IsTerminal};

fn main() {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let use_color = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let code = claimlock::cli::run_cli_with_color(
        std::env::args_os(),
        &cwd,
        use_color,
        &mut stdout,
        &mut stderr,
    );
    std::process::exit(code);
}
