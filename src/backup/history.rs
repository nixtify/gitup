//! Complete copies of a repository: a bare Git repository with every branch and tag.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

use anyhow::{Context, Result};

use super::store::LargeFile;
use crate::{
    git::{Git, Refs},
    util,
};

/// Files smaller than this never explain why a repository is large.
const LARGE: u64 = 1_000_000;
const LARGEST_SHOWN: usize = 8;
/// Every update adds a pack. Beyond this number they are combined again.
const MAX_PACKS: usize = 12;

/// The parts of a repository that belong to its author, as opposed to GitHub's bookkeeping.
pub fn wanted(name: &str, pull_requests: bool) -> bool {
    ["refs/heads/", "refs/tags/", "refs/notes/"].iter().any(|prefix| name.starts_with(prefix))
        // GitHub also keeps trial merges there, which change with every push to the target branch.
        || (pull_requests && name.starts_with("refs/pull/") && name.ends_with("/head"))
}

pub struct Mirror {
    pub refs: Refs,
    pub largest: Vec<LargeFile>,
    /// Set when the Git part is complete but the LFS files are not.
    pub lfs_error: Option<String>,
}

pub struct Options<'a> {
    pub url: &'a str,
    pub head: Option<&'a str>,
    /// Full names of the branches to save. Nothing means all of them.
    pub branches: Option<&'a [String]>,
    pub pull_requests: bool,
    pub lfs: bool,
}

impl Options<'_> {
    fn keeps(&self, name: &str) -> bool {
        let chosen = self.branches.is_none_or(|branches| {
            !name.starts_with("refs/heads/") || branches.iter().any(|branch| branch == name)
        });
        chosen && wanted(name, self.pull_requests)
    }
}

/// Creates `directory`, or brings the copy that is already there up to date.
pub fn sync(
    git: &Git,
    directory: &Path,
    options: &Options,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Mirror> {
    if !directory.exists() {
        fs::create_dir_all(directory)?;
        git.run(Some(directory), &["init", "--quiet", "--bare", "--template="])?;
        git.run(Some(directory), &["config", "remote.origin.fetch", "+refs/*:refs/*"])?;
    }
    git.run(Some(directory), &["config", "remote.origin.url", options.url])?;
    let mut fetch: Vec<String> =
        ["fetch", "--progress", "--prune", "--force", "--no-tags", "--no-write-fetch-head", "origin"]
            .map(str::to_owned)
            .into();
    let mut add = |name: &str| fetch.push(format!("+{name}:{name}"));
    match options.branches {
        Some(branches) => branches.iter().for_each(|branch| add(branch)),
        None => add("refs/heads/*"),
    }
    add("refs/tags/*");
    add("refs/notes/*");
    if options.pull_requests {
        add("refs/pull/*/head");
    }
    git.run_with(git.command(Some(directory), &fetch), progress)?;

    let mut refs = git.local_refs(directory)?;
    let unwanted: Vec<String> = refs.keys().filter(|name| !options.keeps(name)).cloned().collect();
    if !unwanted.is_empty() {
        let commands: String = unwanted.iter().map(|name| format!("delete {name}\n")).collect();
        git.pipe(directory, &["update-ref", "--stdin"], commands.into_bytes(), |_| Ok(()))?;
        refs.retain(|name, _| options.keeps(name));
    }
    // The default branch may have been renamed a moment ago.
    if let Some(head) = options.head.filter(|head| refs.contains_key(*head)) {
        git.run(Some(directory), &["symbolic-ref", "HEAD", head])?;
    }
    git.run(Some(directory), &["pack-refs", "--all"])?;
    if !unwanted.is_empty() || pack_count(directory) > MAX_PACKS {
        progress("Combining packs");
        git.run(Some(directory), &["repack", "-a", "-d", "--quiet"])?;
    }

    progress("Checking the history");
    git.run(Some(directory), &["fsck", "--connectivity-only", "--no-dangling", "--no-progress"])?;
    let mut mirror = Mirror { refs, largest: Vec::new(), lfs_error: None };
    if mirror.refs.is_empty() {
        return Ok(mirror);
    }
    let survey = survey(git, directory)?;
    mirror.largest = survey.largest;
    if options.lfs && survey.has_attributes {
        let command = git.command(Some(directory), &["lfs", "fetch", "--all", "origin"]);
        if let Err(error) = git.run_with(command, progress) {
            git.cancel.check()?;
            mirror.lfs_error = Some(format!("{error:#}"));
        }
    }
    let lfs = util::directory_size(&directory.join("lfs"));
    if lfs >= LARGE {
        mirror.largest.insert(0, LargeFile { path: "Git LFS files".into(), size: lfs });
    }
    Ok(mirror)
}

fn pack_count(directory: &Path) -> usize {
    fs::read_dir(directory.join("objects/pack")).map_or(0, |entries| {
        entries.flatten().filter(|entry| entry.path().extension().is_some_and(|e| e == "pack")).count()
    })
}

struct Survey {
    largest: Vec<LargeFile>,
    has_attributes: bool,
}

/// Finds the largest files that were ever committed. Deleting a file does not remove it from the
/// history, so this is usually where the space goes.
fn survey(git: &Git, directory: &Path) -> Result<Survey> {
    let objects = git.run(Some(directory), &["rev-list", "--objects", "--all"])?;
    let format = "--batch-check=%(objecttype) %(objectsize:disk) %(rest)";
    git.pipe(directory, &["cat-file", format], objects, |output| {
        let mut heap = BinaryHeap::new();
        let mut has_attributes = false;
        for line in BufReader::new(output).split(b'\n') {
            let line = line?;
            let line = String::from_utf8_lossy(&line);
            let mut parts = line.splitn(3, ' ');
            let (kind, size, path) = (parts.next(), parts.next(), parts.next());
            let (Some("blob"), Some(size), Some(path)) = (kind, size, path) else { continue };
            has_attributes |= path == ".gitattributes" || path.ends_with("/.gitattributes");
            let size: u64 = size.parse().context("Unexpected answer from git cat-file")?;
            if size >= LARGE {
                heap.push(Reverse((size, path.to_owned())));
                if heap.len() > LARGEST_SHOWN {
                    heap.pop();
                }
            }
        }
        let largest = heap
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse((size, path))| LargeFile { path, size })
            .collect();
        Ok(Survey { largest, has_attributes })
    })
}
