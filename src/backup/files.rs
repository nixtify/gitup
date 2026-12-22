//! Moves repository trees between staging, version folders and ZIP files.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::store::{Entry, SINGLE_ARCHIVE, StoredFile, Version, is_safe_path};
use crate::{
    config::Layout,
    util::{self, Cancel},
};

/// Where a repository lives below the version folder, or below the root of a shared archive.
pub fn zip_path(name: &str) -> String {
    format!("{name}.zip")
}

/// The top folder inside a repository's own ZIP file.
fn zip_root(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Shares a file with another version, or copies it where the file system has no links.
pub fn link_or_copy(from: &Path, to: &Path, cancel: &Cancel) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    copy(from, to, cancel)
}

fn copy(from: &Path, to: &Path, cancel: &Cancel) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    let meta = fs::symlink_metadata(from).with_context(|| format!("Cannot read {}", from.display()))?;
    if meta.is_symlink() {
        return link(&fs::read_link(from)?, to);
    }
    let mut source = File::open(from).with_context(|| format!("Cannot read {}", from.display()))?;
    let mut target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(meta.permissions().mode() & 0o777 | 0o200)
        .open(to)
        .with_context(|| format!("Cannot write {}", to.display()))?;
    util::copy(&mut source, &mut target, cancel).with_context(|| format!("Cannot write {}", to.display()))?;
    Ok(())
}

/// Creates a link, or a text file with its target where the drive has no links. Git does the same.
fn link(target: &Path, to: &Path) -> Result<()> {
    if symlink(target, to).is_ok() {
        return Ok(());
    }
    let mut file = File::create_new(to).with_context(|| format!("Cannot write {}", to.display()))?;
    file.write_all(target.as_os_str().as_encoded_bytes())?;
    Ok(())
}

/// Files that nobody ever rewrites in place, so versions can share them. `path` starts inside the
/// repository's folder.
fn is_immutable(path: &str) -> bool {
    ["repository.git/objects/pack/", "repository.git/lfs/objects/", "wiki.git/objects/pack/", "releases/"]
        .iter()
        .any(|folder| path.starts_with(folder))
}

/// Compares a stored file with what the manifest says about it.
pub fn is_intact(path: &Path, file: &StoredFile, cancel: &Cancel) -> Result<bool> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("{} is missing", path.display()))?;
    if meta.is_symlink() {
        return Ok(util::sha256_bytes(fs::read_link(path)?.as_os_str().as_encoded_bytes()) == file.sha256);
    }
    Ok(meta.len() == file.size && util::sha256_file(path, cancel)? == file.sha256)
}

struct Walk {
    /// Relative path and metadata, sorted.
    files: Vec<(String, fs::Metadata)>,
    empty: Vec<String>,
}

fn walk(root: &Path) -> Result<Walk> {
    fn visit(root: &Path, relative: &str, found: &mut Walk) -> Result<()> {
        let mut entries = fs::read_dir(root.join(relative))?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        if entries.is_empty() && !relative.is_empty() {
            found.empty.push(relative.to_owned());
        }
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_str().with_context(|| format!("{name:?} is not valid UTF-8"))?;
            let path = if relative.is_empty() { name.to_owned() } else { format!("{relative}/{name}") };
            let meta = entry.metadata()?;
            if meta.is_dir() {
                visit(root, &path, found)?;
            } else {
                found.files.push((path, meta));
            }
        }
        Ok(())
    }
    let mut found = Walk { files: Vec::new(), empty: Vec::new() };
    visit(root, "", &mut found)?;
    Ok(found)
}

/// Checksums of a finished tree. Files become read-only, because versions may share them.
pub fn seal(version: &Path, name: &str, cancel: &Cancel) -> Result<(Vec<StoredFile>, Vec<String>)> {
    let root = version.join(name);
    let found = walk(&root)?;
    let mut files = Vec::with_capacity(found.files.len());
    for (path, meta) in found.files {
        let full = root.join(&path);
        let sha256 = if meta.is_symlink() {
            util::sha256_bytes(fs::read_link(&full)?.as_os_str().as_encoded_bytes())
        } else {
            // Best effort: some file systems have no permissions.
            let _ = fs::set_permissions(&full, Permissions::from_mode(meta.permissions().mode() & 0o555));
            util::sha256_file(&full, cancel)?
        };
        files.push(StoredFile { path: format!("{name}/{path}"), size: meta.len(), sha256 });
    }
    let directories = found.empty.into_iter().map(|path| format!("{name}/{path}")).collect();
    Ok((files, directories))
}

pub fn stored_file(version: &Path, path: &str, cancel: &Cancel) -> Result<StoredFile> {
    let full = version.join(path);
    let _ = fs::set_permissions(&full, Permissions::from_mode(0o444));
    Ok(StoredFile {
        path: path.to_owned(),
        size: fs::metadata(&full)?.len(),
        sha256: util::sha256_file(&full, cancel)?,
    })
}

/// What to do with a copy that is no longer complete.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Damage {
    Refuse,
    /// Better a copy with gaps than none. The manifest still names what is missing.
    Accept,
}

/// Takes the files of an unchanged repository from another version without rewriting them.
pub fn share(from: &Version, entry: &Entry, to: &Path, damage: Damage, cancel: &Cancel) -> Result<()> {
    for directory in &entry.directories {
        fs::create_dir_all(to.join(directory))?;
    }
    for file in &entry.files {
        cancel.check()?;
        let source = from.path.join(&file.path);
        let meta = fs::symlink_metadata(&source).with_context(|| format!("{} is missing", source.display()));
        match meta {
            Err(_) if damage == Damage::Accept => continue,
            Ok(meta) if meta.len() != file.size && damage == Damage::Refuse => {
                bail!("{} has the wrong size", source.display())
            }
            meta => meta?,
        };
        link_or_copy(&source, &to.join(&file.path), cancel)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The tree becomes part of a version again.
    Backup,
    /// The tree becomes the user's, who may change every file in it.
    Restore,
}

/// Rebuilds the tree of a repository from any layout. Damaged files are an error.
pub fn unpack(from: &Version, entry: &Entry, to: &Path, purpose: Purpose, cancel: &Cancel) -> Result<()> {
    match from.manifest.layout {
        Layout::Folder => {
            let prefix = format!("{}/", entry.name);
            for directory in &entry.directories {
                if let Some(relative) = directory.strip_prefix(&prefix) {
                    fs::create_dir_all(to.join(relative))?;
                }
            }
            for file in &entry.files {
                cancel.check()?;
                let relative = file.path.strip_prefix(&prefix).context("Unexpected path in the manifest")?;
                let (source, target) = (from.path.join(&file.path), to.join(relative));
                if !is_intact(&source, file, cancel)? {
                    bail!("{} is damaged", source.display());
                }
                if purpose == Purpose::Backup && is_immutable(relative) {
                    link_or_copy(&source, &target, cancel)?;
                } else {
                    copy(&source, &target, cancel)?;
                }
            }
            Ok(())
        }
        Layout::Zip => extract(
            &from.path.join(zip_path(&entry.name)),
            &format!("{}/", zip_root(&entry.name)),
            to,
            cancel,
        ),
        Layout::Single => extract(&from.path.join(SINGLE_ARCHIVE), &format!("{}/", entry.name), to, cancel),
    }
}

fn extract(archive: &Path, prefix: &str, to: &Path, cancel: &Cancel) -> Result<()> {
    let describe = || format!("Cannot read {}", archive.display());
    let mut zip = ZipArchive::new(BufReader::new(File::open(archive).with_context(describe)?))
        .with_context(describe)?;
    let mut links = Vec::new();
    for index in 0..zip.len() {
        cancel.check()?;
        let mut item = zip.by_index(index).with_context(describe)?;
        let name = item.name().with_context(describe)?.into_owned();
        let Some(relative) = name.strip_prefix(prefix) else { continue };
        let trimmed = relative.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        if !is_safe_path(trimmed) {
            bail!("{} contains an unsafe path", archive.display());
        }
        let target = to.join(trimmed);
        if item.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if item.is_symlink() {
            let mut text = String::new();
            item.read_to_string(&mut text)?;
            links.push((text, target));
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = item.unix_mode().unwrap_or(0o644) & 0o777 | 0o200;
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&target)?;
        util::copy(&mut item, &mut file, cancel).with_context(describe)?;
    }
    // Links come last, so no file can be written through one.
    for (text, target) in links {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        link(Path::new(&text), &target)?;
    }
    Ok(())
}

/// Reads a repository inside a shared archive once, which compares every checksum.
pub fn check_shared(archive: &Path, name: &str, cancel: &Cancel) -> Result<()> {
    let describe = || format!("{} is damaged", archive.display());
    let mut zip = ZipArchive::new(BufReader::new(File::open(archive)?)).with_context(describe)?;
    let prefix = format!("{name}/");
    let mut found = false;
    for index in 0..zip.len() {
        cancel.check()?;
        let mut item = zip.by_index(index).with_context(describe)?;
        if item.name().with_context(describe)?.starts_with(&prefix) {
            util::copy(&mut item, &mut io::sink(), cancel).with_context(describe)?;
            found = true;
        }
    }
    if !found {
        bail!("{name} is missing in {}", archive.display());
    }
    Ok(())
}

pub struct Archive {
    path: PathBuf,
    writer: ZipWriter<BufWriter<File>>,
}

impl Archive {
    pub fn create(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::create_new(&path).with_context(|| format!("Cannot write {}", path.display()))?;
        Ok(Self { path, writer: ZipWriter::new(BufWriter::new(file)) })
    }

    /// Adds a tree below `prefix`.
    pub fn add_tree(&mut self, root: &Path, prefix: &str, cancel: &Cancel) -> Result<()> {
        let found = walk(root)?;
        for directory in found.empty {
            self.writer.add_directory(format!("{prefix}/{directory}"), SimpleFileOptions::default())?;
        }
        for (path, meta) in found.files {
            let full = root.join(&path);
            let name = format!("{prefix}/{path}");
            if meta.is_symlink() {
                let target = fs::read_link(&full)?;
                let target = target.to_str().context("A link target is not valid UTF-8")?;
                self.writer.add_symlink(name, target, SimpleFileOptions::default())?;
                continue;
            }
            // Packs, LFS objects and release files are compressed already.
            let method =
                if is_immutable(&path) { CompressionMethod::Stored } else { CompressionMethod::Deflated };
            let options = SimpleFileOptions::default()
                .compression_method(method)
                .unix_permissions(meta.permissions().mode() & 0o777)
                .large_file(meta.len() >= u64::from(u32::MAX));
            self.writer.start_file(name, options)?;
            util::copy(&mut File::open(&full)?, &mut self.writer, cancel)
                .with_context(|| format!("Cannot write {}", self.path.display()))?;
        }
        Ok(())
    }

    /// Copies a repository from another shared archive without compressing it again.
    pub fn add_from(&mut self, archive: &Path, name: &str, cancel: &Cancel) -> Result<()> {
        let mut zip = ZipArchive::new(BufReader::new(File::open(archive)?))?;
        let prefix = format!("{name}/");
        for index in 0..zip.len() {
            cancel.check()?;
            let item = zip.by_index_raw(index)?;
            if item.name()?.starts_with(&prefix) {
                self.writer.raw_copy_file(item)?;
            }
        }
        Ok(())
    }

    /// Completes the archive and reads it back once, which checks every entry.
    pub fn finish(self, cancel: &Cancel) -> Result<()> {
        let describe = || format!("Cannot write {}", self.path.display());
        self.writer.finish().with_context(describe)?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        let mut zip = ZipArchive::new(BufReader::new(File::open(&self.path)?))?;
        for index in 0..zip.len() {
            let mut item = zip.by_index(index)?;
            util::copy(&mut item, &mut io::sink(), cancel)
                .with_context(|| format!("{} is damaged", self.path.display()))?;
        }
        Ok(())
    }
}

/// Packs a tree into the repository's own ZIP file.
pub fn write_zip(tree: &Path, version: &Path, name: &str, cancel: &Cancel) -> Result<StoredFile> {
    let path = zip_path(name);
    let mut archive = Archive::create(version.join(&path))?;
    archive.add_tree(tree, zip_root(name), cancel)?;
    archive.finish(cancel)?;
    stored_file(version, &path, cancel)
}

/// A single path component made from a name that somebody else chose.
pub fn component(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' || c.is_control() { '_' } else { c })
        .collect();
    match clean.trim() {
        "" | "." | ".." => "_".into(),
        clean => clean.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_stay_in_their_folder() {
        assert_eq!(component("release/v1"), "release_v1");
        assert_eq!(component(".."), "_");
        assert_eq!(component("app.apk"), "app.apk");
    }
}
