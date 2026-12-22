mod accounts;
mod backup;
mod cli;
mod config;
mod git;
mod github;
mod login;
mod paths;
mod theme;
mod ui;
mod util;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let result = match cli::Cli::parse().command {
        Some(command) => cli::run(command),
        None => return ui::run(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gitup: {error:#}");
            ExitCode::FAILURE
        }
    }
}
