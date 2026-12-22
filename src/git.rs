//! Runs `git` without touching, or being changed by, the user's own Git setup.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustix::process::{Pid, Signal, kill_process_group};

use crate::util::Cancel;

pub type Refs = BTreeMap<String, String>;

/// Hands the token to Git through the environment, so it never shows up in a process list, a
/// config file or a remote URL. It is only offered to github.com.
const CREDENTIAL_HELPER: &str =
    "!f() { test \"$1\" = get && printf 'username=x-access-token\\npassword=%s\\n' \"$GITUP_TOKEN\"; }; f";

pub struct Git<'a> {
    pub token: Option<&'a str>,
    pub cancel: &'a Cancel,
}

pub struct Remote {
    pub refs: Refs,
    /// Full name of the default branch, for example `refs/heads/main`.
    pub head: Option<String>,
}

impl Git<'_> {
    pub fn command<S: AsRef<OsStr>>(&self, directory: Option<&Path>, args: &[S]) -> Command {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            let harmless = matches!(&*text, "GIT_SSL_CAINFO" | "GIT_SSL_CAPATH" | "GIT_EXEC_PATH");
            if (text.starts_with("GIT_") && !harmless)
                || matches!(&*text, "GH_TOKEN" | "GITHUB_TOKEN" | "SSH_ASKPASS")
            {
                command.env_remove(&name);
            }
        }
        let mut config = vec![
            ("credential.helper", ""),
            ("core.hooksPath", "/dev/null"),
            // External drives often belong to another user id.
            ("safe.directory", "*"),
            ("gc.auto", "0"),
            ("maintenance.auto", "false"),
            // Keep downloads as packs. Packs never change, so versions can share them.
            ("fetch.unpackLimit", "1"),
            ("fetch.writeCommitGraph", "false"),
            ("advice.detachedHead", "false"),
            ("lfs.concurrenttransfers", "4"),
            // Gives up on a connection that has gone quiet for a minute.
            ("http.lowSpeedLimit", "1000"),
            ("http.lowSpeedTime", "60"),
        ];
        if let Some(token) = self.token {
            command.env("GITUP_TOKEN", token);
            config.push(("credential.https://github.com.helper", CREDENTIAL_HELPER));
        }
        command.env("GIT_CONFIG_COUNT", config.len().to_string());
        for (index, (key, value)) in config.iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key);
            command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // Logins from ~/.netrc would come before the token.
            .env("HOME", "/nonexistent")
            .env_remove("XDG_CONFIG_HOME")
            // Nothing may stop and wait for an answer.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .process_group(0);
        if let Some(directory) = directory {
            // A damaged repository does not look like one, and Git would go on to search the folders
            // above it. That could lead to a repository of the user.
            let directory = std::path::absolute(directory).unwrap_or_else(|_| directory.to_owned());
            command.env("GIT_CEILING_DIRECTORIES", directory.parent().unwrap_or(&directory));
            command.arg("-C").arg(directory);
        }
        command.args(args);
        command
    }

    /// Runs a command and returns its output. `progress` receives lines from stderr as they appear.
    pub fn run_with(&self, mut command: Command, progress: &(dyn Fn(&str) + Sync)) -> Result<Vec<u8>> {
        self.cancel.check()?;
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Cannot start git. Is it installed?")?;
        let mut stdout = child.stdout.take().context("git has no stdout")?;
        let stderr = child.stderr.take().context("git has no stderr")?;
        let (status, output, errors) = thread::scope(|scope| {
            let output = scope.spawn(move || {
                let mut bytes = Vec::new();
                stdout.read_to_end(&mut bytes).map(|_| bytes)
            });
            let errors = scope.spawn(|| read_progress(stderr, progress));
            let status = self.wait(&mut child);
            (status, output.join(), errors.join())
        });
        let errors = errors.unwrap_or_default();
        if !status?.success() {
            bail!("{}", explain(&errors));
        }
        output.ok().context("git output reader failed")?.context("Cannot read git output")
    }

    pub fn run(&self, directory: Option<&Path>, args: &[&str]) -> Result<Vec<u8>> {
        self.run_with(self.command(directory, args), &|_| {})
    }

    /// Runs a command, feeds it `input` and hands its stdout to `read`.
    pub fn pipe<T: Send>(
        &self,
        directory: &Path,
        args: &[&str],
        input: Vec<u8>,
        read: impl FnOnce(ChildStdout) -> Result<T> + Send,
    ) -> Result<T> {
        self.cancel.check()?;
        let mut child = self
            .command(Some(directory), args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Cannot start git. Is it installed?")?;
        let mut stdin = child.stdin.take().context("git has no stdin")?;
        let stdout = child.stdout.take().context("git has no stdout")?;
        thread::scope(|scope| {
            // Written from its own thread: Git may fill stdout before it has read everything.
            scope.spawn(move || {
                let _ = stdin.write_all(&input);
            });
            let reader = scope.spawn(move || read(stdout));
            let status = self.wait(&mut child)?;
            let result = reader.join().map_err(|_| anyhow::anyhow!("git output reader failed"))??;
            if !status.success() {
                bail!("git {} failed", args.first().unwrap_or(&""));
            }
            Ok(result)
        })
    }

    fn wait(&self, child: &mut Child) -> Result<std::process::ExitStatus> {
        let mut delay = Duration::from_millis(2);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if self.cancel.is_cancelled() {
                stop(child);
                bail!("Cancelled");
            }
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(100));
        }
    }

    /// Asks the server for its branches and tags without downloading anything.
    pub fn remote(&self, url: &str) -> Result<Remote> {
        let output = self.run(None, &["ls-remote", "--symref", "--", url])?;
        Ok(parse_remote(&String::from_utf8_lossy(&output)))
    }

    pub fn local_refs(&self, repository: &Path) -> Result<Refs> {
        let output = self.run(Some(repository), &["for-each-ref", "--format=%(objectname) %(refname)"])?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(id, name)| (name.to_owned(), id.to_owned()))
            .collect())
    }
}

/// Ends git and everything it started, politely first.
pub fn stop(child: &mut Child) {
    let group = Pid::from_child(child);
    let _ = kill_process_group(group, Signal::TERM);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = kill_process_group(group, Signal::KILL);
    let _ = child.wait();
}

/// Reads stderr, where Git redraws progress with carriage returns, and keeps the rest for errors.
fn read_progress(mut stderr: impl Read, progress: &(dyn Fn(&str) + Sync)) -> String {
    let mut kept = String::new();
    let mut line = Vec::new();
    let mut buffer = [0; 4096];
    let mut finish = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).trim().to_owned();
        line.clear();
        if text.is_empty() {
            return;
        }
        if text.contains('%') {
            progress(text.strip_prefix("remote: ").unwrap_or(&text));
        } else if kept.len() < 16 * 1024 {
            kept.push_str(&text);
            kept.push('\n');
        }
    };
    while let Ok(count) = stderr.read(&mut buffer) {
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if byte == b'\r' || byte == b'\n' {
                finish(&mut line);
            } else {
                line.push(byte);
            }
        }
    }
    finish(&mut line);
    kept
}

/// Turns Git's stderr into the one line that matters.
fn explain(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    let line = lines
        .iter()
        .find(|line| line.contains("No space left on device"))
        .or_else(|| lines.iter().find(|line| line.starts_with("fatal:") || line.starts_with("error:")))
        .or(lines.last())
        .copied()
        .unwrap_or("git failed without a message");
    let line = line.trim_start_matches("fatal: ").trim_start_matches("error: ");
    if line.contains("Authentication failed") || line.contains("could not read Username") {
        return "GitHub refused the login. Sign in to this account again".into();
    }
    line.to_owned()
}

fn parse_remote(text: &str) -> Remote {
    let mut remote = Remote { refs: Refs::new(), head: None };
    for line in text.lines() {
        let Some((left, name)) = line.split_once('\t') else { continue };
        if let Some(target) = left.strip_prefix("ref: ") {
            if name == "HEAD" {
                remote.head = Some(target.to_owned());
            }
        } else if name.starts_with("refs/") && !name.ends_with("^{}") {
            remote.refs.insert(name.to_owned(), left.to_owned());
        }
    }
    remote
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_listing_is_parsed() {
        let remote = parse_remote(
            "ref: refs/heads/main\tHEAD\naaa\tHEAD\naaa\trefs/heads/main\nbbb\trefs/tags/v1\nccc\trefs/tags/v1^{}\n",
        );
        assert_eq!(remote.head.as_deref(), Some("refs/heads/main"));
        assert_eq!(remote.refs.len(), 2);
        assert_eq!(remote.refs["refs/tags/v1"], "bbb");
    }

    #[test]
    fn progress_and_errors_are_separated() {
        let seen = std::sync::Mutex::new(Vec::new());
        let kept = read_progress(
            &b"remote: Counting:  10%\rremote: Counting: 100%\nwarning: x\nfatal: gone\n"[..],
            &|line| seen.lock().unwrap().push(line.to_owned()),
        );
        assert_eq!(*seen.lock().unwrap(), ["Counting:  10%", "Counting: 100%"]);
        assert_eq!(explain(&kept), "gone");
    }

    #[test]
    fn the_token_stays_out_of_the_arguments() {
        let cancel = Cancel::default();
        let git = Git { token: Some("secret-token"), cancel: &cancel };
        let command = git.command(None, &["ls-remote", "https://github.com/a/b"]);
        assert!(!command.get_args().any(|arg| arg.to_string_lossy().contains("secret-token")));
    }
}
