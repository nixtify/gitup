//! The commands, for terminals and scripts.

use std::{
    io::{IsTerminal, Read},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::{
    accounts,
    backup::{self, Event, Job, Level, store},
    config::Settings,
    login,
    util::{Cancel, count, human_size},
};

/// Back up your GitHub repositories, version by version.
#[derive(Parser)]
#[command(version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Sign in to GitHub in the browser
    Login {
        /// Read a personal access token from standard input instead
        #[arg(long)]
        token: bool,
    },
    /// Show what has changed since the latest version
    Check,
    /// Save everything that has changed as a new version
    Backup {
        /// Use this folder instead of the one from the settings
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// List the saved versions
    List,
    /// Compare a saved version with its checksums
    Verify {
        /// Version number; the latest one by default
        version: Option<u32>,
    },
    /// Turn a saved repository back into a working folder
    Restore {
        /// The repository, as owner/name
        repository: String,
        /// Folder in which to create it
        to: PathBuf,
        /// Version number; the latest one by default
        #[arg(long)]
        version: Option<u32>,
    },
}

pub fn run(command: Command) -> Result<()> {
    let mut settings = Settings::load()?;
    let cancel = match command {
        // Waits for input, where only an ordinary Ctrl+C gets through.
        Command::Login { token: true } => Cancel::default(),
        _ => Cancel::default().on_signals(),
    };
    match command {
        Command::Login { token } => sign_in(token, &cancel),
        Command::Check => {
            let sessions = accounts::sessions()?;
            let plan =
                Job { settings: &settings, sessions: &sessions, cancel: &cancel, events: &print }.check()?;
            for repo in plan.repos.iter().filter(|repo| !matches!(repo.state, store::State::Unchanged)) {
                println!(
                    "{:<10} {}  {}",
                    format!("{:?}", repo.state).to_lowercase(),
                    repo.name,
                    repo.changes.join(", ")
                );
            }
            Ok(())
        }
        Command::Backup { to } => {
            if let Some(to) = to {
                settings.destination = std::path::absolute(to)?.to_string_lossy().into_owned();
            }
            let sessions = accounts::sessions()?;
            let job = Job { settings: &settings, sessions: &sessions, cancel: &cancel, events: &print };
            let outcome = job.backup()?;
            if outcome.incomplete > 0 {
                bail!(
                    "{} could not be saved completely",
                    count(outcome.incomplete, "repository", "repositories")
                );
            }
            Ok(())
        }
        Command::List => {
            let destination = settings.destination().context("No destination has been chosen yet")?;
            let versions = store::versions(&destination)?;
            for version in &versions.good {
                let manifest = &version.manifest;
                println!(
                    "{:<6} {}  {:>4} repositories  {:>8}  {}",
                    version.label(),
                    &version.path.file_name().unwrap_or_default().to_string_lossy()[6..],
                    manifest.repositories.len(),
                    human_size(manifest.size()),
                    version.path.display(),
                );
            }
            versions.damaged.iter().for_each(|problem| eprintln!("damaged: {problem}"));
            Ok(())
        }
        Command::Verify { version } => {
            let version = find(&settings, version)?;
            let problems = store::verify(&version, &cancel, &|_, _| {})?;
            problems.iter().for_each(|problem| eprintln!("{problem}"));
            if !problems.is_empty() {
                bail!("{} is damaged", version.label());
            }
            println!("{} is intact", version.label());
            Ok(())
        }
        Command::Restore { repository, to, version } => {
            let version = find(&settings, version)?;
            let path = backup::restore(&version, &repository, &std::path::absolute(to)?, &cancel)?;
            println!("{}", path.display());
            Ok(())
        }
    }
}

fn sign_in(from_stdin: bool, cancel: &Cancel) -> Result<()> {
    let token = if from_stdin {
        if std::io::stdin().is_terminal() {
            eprintln!("Paste the token, then press Enter and Ctrl+D");
        }
        let mut token = String::new();
        std::io::stdin().read_to_string(&mut token)?;
        token
    } else {
        let show = |code: String| eprintln!("Enter {code} at {}", login::DEVICE_URL);
        login::browser(&show, cancel)?
    };
    let account = accounts::add(&token)?;
    println!("Signed in as {}", account.login);
    if let Some(problem) = accounts::shortcoming(&account) {
        eprintln!("{problem}");
    }
    Ok(())
}

fn find(settings: &Settings, number: Option<u32>) -> Result<store::Version> {
    let destination = settings.destination().context("No destination has been chosen yet")?;
    let mut versions = store::versions(&destination)?.good;
    match number {
        None => versions.pop().context("There is no version yet"),
        Some(number) => versions
            .into_iter()
            .find(|version| version.manifest.version == number)
            .with_context(|| format!("There is no version {number}")),
    }
}

fn print(event: Event) {
    if let Event::Log { level, repo, text } = event {
        let mark = match level {
            Level::Info => "·",
            Level::Success => "✓",
            Level::Warning => "!",
            Level::Error => "✗",
        };
        match repo {
            Some(repo) => eprintln!("{mark} {repo}: {text}"),
            None => eprintln!("{mark} {text}"),
        }
    }
}
