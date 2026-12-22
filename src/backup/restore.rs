//! Turns a saved copy back into a working folder.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use super::{
    files::{self, Purpose},
    store::Version,
};
use crate::{config::Content, git::Git, util::Cancel};

/// Creates `<parent>/<repository>` and returns it. Nothing that exists is ever overwritten.
pub fn restore(version: &Version, name: &str, parent: &Path, cancel: &Cancel) -> Result<PathBuf> {
    let entry = version.manifest.entry(name).with_context(|| format!("{name} is not in this version"))?;
    let short = entry.name.rsplit('/').next().unwrap_or(&entry.name);
    let target = parent.join(short);
    if target.symlink_metadata().is_ok() {
        bail!("{} already exists", target.display());
    }
    fs::create_dir_all(parent).with_context(|| format!("Cannot write to {}", parent.display()))?;
    let scratch = parent.join(format!(".{short}.gitup-{}", std::process::id()));
    let result = (|| {
        files::unpack(version, entry, &scratch.join("tree"), Purpose::Restore, cancel)?;
        let ready = match entry.content {
            Content::Source => scratch.join("tree/source"),
            Content::Full => check_out(&scratch, cancel)?,
        };
        fs::rename(ready, &target).with_context(|| format!("Cannot create {}", target.display()))
    })();
    if scratch.exists() {
        let _ = fs::remove_dir_all(&scratch);
    }
    result.map(|()| target)
}

/// Wraps the bare repository into a normal one with its files checked out.
fn check_out(scratch: &Path, cancel: &Cancel) -> Result<PathBuf> {
    // What the file system can do. The copy remembers this from the drive it was made on.
    const ABILITIES: [&str; 3] = ["core.filemode", "core.symlinks", "core.ignorecase"];
    let work = scratch.join("ready");
    fs::create_dir(&work)?;
    let git = Git { token: None, cancel };
    let set = |key: &str, value: &str| git.run(Some(&work), &["config", key, value]);
    git.run(Some(&work), &["init", "--quiet", "--template="])?;
    let abilities = ABILITIES.map(|key| {
        let value = git.run(Some(&work), &["config", "--get", key]).unwrap_or_default();
        String::from_utf8_lossy(&value).trim().to_owned()
    });
    fs::remove_dir_all(work.join(".git"))?;
    fs::rename(scratch.join("tree/repository.git"), work.join(".git"))?;
    set("core.bare", "false")?;
    set("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")?;
    for (key, value) in ABILITIES.iter().zip(abilities) {
        // Git only writes down what differs from an ordinary Linux file system.
        let usual = if *key == "core.ignorecase" { "false" } else { "true" };
        set(key, if value.is_empty() { usual } else { &value })?;
    }
    let refs = git.local_refs(&work)?;
    // An empty repository has nothing to check out.
    let Some(first) = refs.keys().next() else { return Ok(work) };
    if git.run(Some(&work), &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).is_err() {
        cancel.check()?;
        // Without a usable default branch, any other is better than an empty folder.
        match refs.keys().find(|name| name.starts_with("refs/heads/")) {
            Some(branch) => git.run(Some(&work), &["symbolic-ref", "HEAD", branch])?,
            None => {
                git.run(Some(&work), &["update-ref", "--no-deref", "HEAD", &format!("{first}^{{commit}}")])?
            }
        };
    }
    let filter = "filter.lfs.smudge=git-lfs smudge --skip -- %f";
    git.run(Some(&work), &["-c", filter, "reset", "--hard", "--quiet"])?;
    if work.join(".git/lfs/objects").exists() {
        // Git LFS only touches repositories that are set up for it.
        git.run(Some(&work), &["lfs", "install", "--local", "--skip-repo"])?;
        git.run(Some(&work), &["lfs", "checkout"])?;
    }
    Ok(work)
}
