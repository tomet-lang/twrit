#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod cli;
mod commands;

use std::process::ExitCode;

use clap::Parser;
use cli::{Cli, Command};

fn main() -> ExitCode {
    // SAFETY: first thing in `main`, before any other descriptor is opened or
    // any other thread is started.
    if let Err(err) = unsafe { jobserver_pool::init_from_env(None) } {
        eprintln!(
            "warning: no jobserver could be set up, so crates are handled one at a time: {err}"
        );
    }
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("twrit: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Check { path, fix } => commands::check::check(&path, fix),
        Command::List { path } => commands::list::list(&path),
        Command::Api {
            path,
            out,
            check,
            private,
        } => commands::api::api(&path, out, check, private),
    }
}
