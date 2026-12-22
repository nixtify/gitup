//! The versions inside a destination folder.
//!
//! ```text
//! destination/
//!   v0001_2026-03-01/
//!     manifest.json
//!     owner/repository/…      (or owner/repository.zip, or repositories.zip)
//!   v0002_2026-03-09/
//!   .gitup/                   lock and unfinished work
//! ```

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, TryLockError},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};

use super::files;
use crate::{
    config::{Content, Layout},
    git::Refs,
    util::Cancel,
};

pub const MANIFEST: &str = "manifest.json";
/// Inside the work folder: versions that are being deleted.
const TRASH: &str = "trash";
pub const WORK: &str = ".gitup";
pub const SINGLE_ARCHIVE: &str = "repositories.zip";
const FORMAT: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    New,
    Updated,
    Unchanged,
    /// Not on GitHub any more, carried forward from the version before.
    Kept,
    /// Could not be updated this time, carried forward from the version before.
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFile {
    /// Relative to the version folder.
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Skipped {
    pub path: String,
    pub size: u64,
    pub reason: String,
}

/// A large file somewhere in the history, which explains why a small project can need much space.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LargeFile {
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub account: String,
    pub state: State,
    pub content: Content,
    /// The settings that shaped this copy. A different value means it has to be made again.
    pub recipe: String,
    pub head: Option<String>,
    pub refs: Refs,
    /// Every branch there was on GitHub, whether or not it was saved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<String>,
    pub issues_stamp: String,
    pub releases_stamp: String,
    /// The version in which this copy last changed.
    pub since: u32,
    pub size: u64,
    /// Everything except when all repositories share one archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<StoredFile>,
    /// Empty directories, which Git repositories need and file lists forget.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub largest: Vec<LargeFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub gitup: String,
    pub version: u32,
    pub created_at: Timestamp,
    pub layout: Layout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<StoredFile>,
    pub repositories: Vec<Entry>,
}

impl Manifest {
    /// Whether everything in here is already in the version before, down to the last byte.
    /// One big archive has no list of its files. There, the size has to do.
    pub fn adds_nothing_to(&self, before: &Self) -> bool {
        self.layout == before.layout
            && self.repositories.len() == before.repositories.len()
            && self.repositories.iter().all(|entry| {
                before.entry(&entry.name).is_some_and(|old| {
                    entry.files == old.files
                        && entry.size == old.size
                        && entry.directories == old.directories
                        && entry.refs == old.refs
                        && entry.head == old.head
                        && entry.recipe == old.recipe
                        && entry.issues_stamp == old.issues_stamp
                        && entry.releases_stamp == old.releases_stamp
                })
            })
    }

    pub fn new(version: u32, layout: Layout) -> Self {
        Self {
            format: FORMAT,
            gitup: env!("CARGO_PKG_VERSION").into(),
            version,
            created_at: Timestamp::now(),
            layout,
            archive: None,
            repositories: Vec::new(),
        }
    }

    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.repositories.iter().find(|entry| entry.name.eq_ignore_ascii_case(name))
    }

    pub fn count(&self, state: State) -> usize {
        self.repositories.iter().filter(|entry| entry.state == state).count()
    }

    /// Everything the version contains, whether or not other versions share it.
    pub fn size(&self) -> u64 {
        match &self.archive {
            Some(archive) => archive.size,
            None => self.repositories.iter().map(|entry| entry.size).sum(),
        }
    }

    pub fn files(&self) -> impl Iterator<Item = (Option<&Entry>, &StoredFile)> {
        let entries = self
            .repositories
            .iter()
            .flat_map(|entry| entry.files.iter().map(move |file| (Some(entry), file)));
        self.archive.iter().map(|file| (None, file)).chain(entries)
    }
}

#[derive(Clone, Debug)]
pub struct Version {
    pub path: PathBuf,
    pub manifest: Manifest,
}

impl Version {
    pub fn label(&self) -> String {
        format!("v{}", self.manifest.version)
    }
}

pub fn folder_name(version: u32, created_at: Timestamp) -> String {
    format!("v{version:04}_{}", created_at.to_zoned_datetime(TimeZone::system()).strftime("%Y-%m-%d"))
}

fn is_version_name(name: &str) -> bool {
    name.strip_prefix('v').and_then(|rest| rest.split_once('_')).is_some_and(|(number, date)| {
        number.len() >= 4 && number.bytes().all(|b| b.is_ascii_digit()) && date.len() == 10
    })
}

/// Manifests come from a disk that others may have written to, so no path may leave the version.
pub fn is_safe_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|part| !matches!(part, "" | "." | "..")) && !path.contains('\0')
}

fn read_version(path: PathBuf) -> Result<Version> {
    let file = path.join(MANIFEST);
    let bytes = fs::read(&file).with_context(|| format!("Cannot read {}", file.display()))?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).with_context(|| format!("{} is damaged", file.display()))?;
    if manifest.format > FORMAT {
        bail!("{} was written by a newer gitup", path.display());
    }
    let unsafe_path = manifest
        .files()
        .map(|(_, file)| file.path.as_str())
        .chain(manifest.repositories.iter().flat_map(|entry| entry.directories.iter().map(String::as_str)))
        .chain(manifest.repositories.iter().map(|entry| entry.name.as_str()))
        .any(|path| !is_safe_path(path));
    if unsafe_path {
        bail!("{} points outside its folder", file.display());
    }
    Ok(Version { path, manifest })
}

pub struct Versions {
    /// Oldest first.
    pub good: Vec<Version>,
    pub damaged: Vec<String>,
}

pub fn versions(destination: &Path) -> Result<Versions> {
    let mut found = Versions { good: Vec::new(), damaged: Vec::new() };
    let entries = match fs::read_dir(destination) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", destination.display())),
    };
    for entry in entries {
        let entry = entry?;
        // `file_type` does not follow links, so a link can never pass as a version.
        if entry.file_type()?.is_dir() && is_version_name(&entry.file_name().to_string_lossy()) {
            match read_version(entry.path()) {
                Ok(version) => found.good.push(version),
                Err(error) => found.damaged.push(format!("{error:#}")),
            }
        }
    }
    found.good.sort_by_key(|version| version.manifest.version);
    Ok(found)
}

/// The next free number, counting folders that cannot be read as taken.
pub fn next_number(destination: &Path) -> Result<u32> {
    let mut highest = 0;
    for entry in fs::read_dir(destination)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if is_version_name(&name) {
            highest = highest.max(name[1..].split('_').next().and_then(|n| n.parse().ok()).unwrap_or(0));
        }
    }
    Ok(highest + 1)
}

/// Removes one version. Other versions keep their files, because links count.
pub fn delete(version: &Version) -> Result<()> {
    let name = version.path.file_name().unwrap_or_default().to_string_lossy();
    if !is_version_name(&name) || fs::symlink_metadata(&version.path)?.is_symlink() {
        bail!("{} is not a gitup version", version.path.display());
    }
    // Out of the way first, so that a half-deleted folder can never pass as a version.
    let trash = version.path.parent().context("A version needs a parent folder")?.join(WORK).join(TRASH);
    fs::create_dir_all(&trash)?;
    let doomed = trash.join(&*name);
    let describe = || format!("Cannot delete {}", version.path.display());
    fs::rename(&version.path, &doomed).with_context(describe)?;
    fs::remove_dir_all(&doomed).with_context(describe)
}

/// Removes what an earlier deletion could not finish. Only the lock holder may do this.
pub fn empty_trash(destination: &Path) -> Result<()> {
    match fs::remove_dir_all(destination.join(WORK).join(TRASH)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).context("Cannot remove what is left of old versions")
        }
        _ => Ok(()),
    }
}

/// Deletes the oldest versions beyond `keep` and returns their labels.
pub fn prune(destination: &Path, keep: u32) -> Result<Vec<String>> {
    if keep == 0 {
        return Ok(Vec::new());
    }
    let versions = versions(destination)?.good;
    let extra = versions.len().saturating_sub(keep as usize);
    versions.iter().take(extra).map(|version| delete(version).map(|()| version.label())).collect()
}

/// Bytes on disk, counting files shared between versions once.
pub fn disk_usage(path: &Path) -> u64 {
    fn walk(path: &Path, seen: &mut HashSet<(u64, u64)>) -> u64 {
        let Ok(entries) = fs::read_dir(path) else { return 0 };
        entries
            .flatten()
            .map(|entry| match entry.metadata() {
                Ok(meta) if meta.is_dir() => walk(&entry.path(), seen),
                Ok(meta) if meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino())) => meta.len(),
                _ => 0,
            })
            .sum()
    }
    walk(path, &mut HashSet::new())
}

/// Held while a destination is being written to.
pub struct Lock(#[allow(dead_code, reason = "released on drop")] File);

pub fn lock(destination: &Path) -> Result<Lock> {
    let work = destination.join(WORK);
    fs::create_dir_all(&work).with_context(|| format!("Cannot write to {}", destination.display()))?;
    let file = File::create(work.join("lock"))
        .with_context(|| format!("Cannot write to {}", destination.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Lock(file)),
        Err(TryLockError::WouldBlock) => bail!("Another gitup is already using {}", destination.display()),
        Err(TryLockError::Error(error)) => Err(error).context("Cannot lock the destination"),
    }
}

/// Reads every file of a version again and compares it with the manifest.
pub fn verify(version: &Version, cancel: &Cancel, progress: &dyn Fn(usize, usize)) -> Result<Vec<String>> {
    let total = version.manifest.files().count();
    let mut problems = Vec::new();
    for (index, (_, file)) in version.manifest.files().enumerate() {
        cancel.check()?;
        progress(index, total);
        let path = version.path.join(&file.path);
        if fs::symlink_metadata(&path).is_err() {
            problems.push(format!("{} is missing", file.path));
            continue;
        }
        match files::is_intact(&path, file, cancel) {
            Ok(true) => {}
            Ok(false) => problems.push(format!("{} is damaged", file.path)),
            Err(_) => {
                cancel.check()?;
                problems.push(format!("{} cannot be read", file.path));
            }
        }
    }
    progress(total, total);
    Ok(problems)
}

/// The newest version, with quick access by repository name.
#[derive(Default)]
pub struct Previous {
    pub version: Option<Version>,
    index: BTreeMap<String, usize>,
}

impl Previous {
    pub fn new(version: Option<Version>) -> Self {
        let index = version
            .iter()
            .flat_map(|version| version.manifest.repositories.iter().enumerate())
            .map(|(position, entry)| (entry.name.to_lowercase(), position))
            .collect();
        Self { version, index }
    }

    pub fn get(&self, name: &str) -> Option<(&Version, &Entry)> {
        let version = self.version.as_ref()?;
        let position = self.index.get(&name.to_lowercase())?;
        Some((version, &version.manifest.repositories[*position]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_version_folders_count() {
        assert!(is_version_name("v0001_2026-03-01"));
        assert!(is_version_name("v12345_2026-03-01"));
        for other in ["v1", "photos", "v0001", "vabcd_2026-03-01", "v0001_x"] {
            assert!(!is_version_name(other), "{other}");
        }
    }

    #[test]
    fn paths_cannot_escape() {
        assert!(is_safe_path("me/app/repository.git/HEAD"));
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a//b", "a/./b"] {
            assert!(!is_safe_path(bad), "{bad}");
        }
    }
}
