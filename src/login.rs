//! Signing in through the browser.
//!
//! GitHub's own command line tool does the talking, inside a throwaway home of its own. Two things
//! need care, because `gh auth login` normally changes the whole computer: it writes to
//! `~/.config/gh`, and it replaces the active login in the keyring even when it is told not to
//! store anything there. The first is redirected and the second is cut off from the session bus.

use std::{
    fs::{self, DirBuilder},
    io::{BufRead, BufReader, Read},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{git, paths, util::Cancel};

pub const DEVICE_URL: &str = "https://github.com/login/device";
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// Removes the throwaway home, whatever happens.
struct Home(PathBuf);

impl Home {
    fn create() -> Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .unwrap_or_else(paths::data_dir);
        fs::create_dir_all(&base)?;
        let path = base.join(format!("gitup-login-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        DirBuilder::new().mode(0o700).create(&path).context("Cannot prepare the login")?;
        Ok(Self(path))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn gh(home: &Path) -> Command {
    let mut command = Command::new("gh");
    for name in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "GH_HOST"] {
        command.env_remove(name);
    }
    command
        .env("GH_CONFIG_DIR", home)
        .env("XDG_CONFIG_HOME", home)
        .env("XDG_STATE_HOME", home)
        .env("XDG_DATA_HOME", home)
        .env("XDG_CACHE_HOME", home)
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        // No bus, no keyring: the login of the regular `gh` stays as it is.
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("GH_BROWSER", "true")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_TELEMETRY", "0")
        .env("DO_NOT_TRACK", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .process_group(0);
    command
}

/// Shows a code through `on_code`, waits until it was entered on GitHub and returns the token.
pub fn browser(on_code: &(dyn Fn(String) + Sync), cancel: &Cancel) -> Result<String> {
    let home = Home::create()?;
    let help = gh(&home.0)
        .args(["auth", "login", "--help"])
        .output()
        .context("Signing in with the browser needs the GitHub CLI (gh). A token works without it")?;
    let mut command = gh(&home.0);
    command.args(["auth", "login", "--hostname", "github.com", "--web", "--git-protocol", "https"]);
    command.args(["--skip-ssh-key", "--insecure-storage"]);
    // Newer versions hand out logins that end after some hours unless they are told otherwise.
    if String::from_utf8_lossy(&help.stdout).contains("--no-expiring") {
        command.arg("--no-expiring");
    }
    let mut child = command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let stderr = child.stderr.take().context("gh has no stderr")?;
    let deadline = Instant::now() + PATIENCE;
    let (status, output) = thread::scope(|scope| {
        let reader = scope.spawn(|| read(stderr, on_code));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if cancel.is_cancelled() || Instant::now() > deadline => {
                    git::stop(&mut child);
                    break Err(anyhow::anyhow!("The login was not completed"));
                }
                Ok(None) => thread::sleep(Duration::from_millis(100)),
                Err(error) => break Err(error.into()),
            }
        };
        (status, reader.join().unwrap_or_default())
    });
    if !status?.success() {
        let reason = output.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("no reason given");
        bail!("GitHub login failed: {}", reason.trim());
    }
    let token = gh(&home.0).args(["auth", "token", "--hostname", "github.com"]).output()?;
    let token = String::from_utf8(token.stdout)?.trim().to_owned();
    if token.is_empty() {
        bail!("GitHub login failed: no token arrived");
    }
    Ok(token)
}

fn read(stderr: impl Read, on_code: &dyn Fn(String)) -> String {
    let mut output = String::new();
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        if let Some(code) = device_code(&line) {
            on_code(code);
        }
        output.push_str(&line);
        output.push('\n');
    }
    output
}

fn device_code(line: &str) -> Option<String> {
    let half =
        |part: &str| part.len() == 4 && part.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    line.split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .find(|word| word.split_once('-').is_some_and(|(left, right)| half(left) && half(right)))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_found() {
        assert_eq!(device_code("! First copy your one-time code: AB12-9XYZ").as_deref(), Some("AB12-9XYZ"));
        assert_eq!(
            device_code("! One-time code (AB12-9XYZ) copied to clipboard").as_deref(),
            Some("AB12-9XYZ")
        );
        assert_eq!(device_code("Open this URL to continue"), None);
    }
}
