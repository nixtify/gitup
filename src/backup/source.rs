//! Source-only copies: the current files of the default branch, without any history.

use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, symlink},
    },
    path::Path,
};

use anyhow::{Context, Result};

use super::store::{Skipped, is_safe_path};
use crate::{git::Git, util};

const BUILD_EXTENSIONS: [&str; 21] = [
    "apk", "aab", "apks", "ipa", "dex", "class", "o", "obj", "a", "so", "dylib", "dll", "exe", "pdb", "pyc",
    "msi", "dmg", "deb", "rpm", "appimage", "war",
];
const BUILD_DIRECTORIES: [&str; 3] = ["node_modules", "__pycache__", ".gradle"];

pub struct Options<'a> {
    pub url: &'a str,
    pub head: Option<&'a str>,
    pub lfs: bool,
    pub skip_build_output: bool,
    pub max_bytes: Option<u64>,
}

pub struct Source {
    pub skipped: Vec<Skipped>,
    pub lfs_error: Option<String>,
}

struct Item {
    id: String,
    mode: String,
    size: u64,
    path: Vec<u8>,
}

/// An LFS file is committed as a short text that names the real content.
struct Pointer {
    path: String,
    id: String,
    size: u64,
}

pub fn is_build_output(path: &str) -> bool {
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or_default().to_lowercase();
    parts.any(|part| BUILD_DIRECTORIES.contains(&part))
        || file
            .rsplit_once('.')
            .is_some_and(|(stem, extension)| !stem.is_empty() && BUILD_EXTENSIONS.contains(&extension))
}

/// Downloads into `scratch` and writes the files to `target`.
pub fn export(
    git: &Git,
    scratch: &Path,
    target: &Path,
    options: &Options,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Source> {
    fs::create_dir_all(target)?;
    let mut source = Source { skipped: Vec::new(), lfs_error: None };
    let Some(head) = options.head else { return Ok(source) };
    fs::create_dir_all(scratch)?;
    git.run(Some(scratch), &["init", "--quiet", "--bare", "--template="])?;
    git.run(Some(scratch), &["config", "remote.origin.url", options.url])?;
    let refspec = format!("+{head}:{head}");
    let fetch =
        ["fetch", "--progress", "--depth=1", "--no-tags", "--no-write-fetch-head", "origin", &refspec];
    git.run_with(git.command(Some(scratch), &fetch), progress)?;

    let listing = git.run(Some(scratch), &["ls-tree", "-r", "-z", "--long", "--full-tree", head])?;
    let mut items = Vec::new();
    for record in listing.split(|byte| *byte == 0).filter(|record| !record.is_empty()) {
        let item = parse(record).context("Unexpected answer from git ls-tree")?;
        let path = String::from_utf8_lossy(&item.path).into_owned();
        let too_large = options.max_bytes.is_some_and(|limit| item.size > limit);
        let reason = if item.mode == "160000" {
            "Submodule, which is a repository of its own"
        } else if options.skip_build_output && is_build_output(&path) {
            "Build output"
        } else if too_large {
            "Larger than the limit"
        } else {
            items.push(item);
            continue;
        };
        source.skipped.push(Skipped { path, size: item.size, reason: reason.into() });
    }

    progress("Writing files");
    let input: String = items.iter().map(|item| format!("{}\n", item.id)).collect();
    let (mut pointers, more) = git.pipe(scratch, &["cat-file", "--batch"], input.into_bytes(), |output| {
        write_items(git, &items, BufReader::new(output), target)
    })?;
    source.skipped.extend(more);
    if options.lfs && !pointers.is_empty() {
        pointers.retain(|pointer| {
            let fits = options.max_bytes.is_none_or(|limit| pointer.size <= limit);
            if !fits {
                let reason = "Larger than the limit".into();
                source.skipped.push(Skipped { path: pointer.path.clone(), size: pointer.size, reason });
            }
            fits
        });
        let command = git.command(Some(scratch), &["lfs", "fetch", "origin", head]);
        if let Err(error) = git.run_with(command, progress) {
            git.cancel.check()?;
            source.lfs_error = Some(format!("{error:#}"));
        }
        let mut missing = 0;
        for pointer in pointers {
            let object =
                scratch.join("lfs/objects").join(&pointer.id[..2]).join(&pointer.id[2..4]).join(&pointer.id);
            if object.exists() {
                let path = target.join(&pointer.path);
                fs::remove_file(&path)?;
                super::files::link_or_copy(&object, &path, git.cancel)?;
            } else {
                missing += 1;
            }
        }
        if missing > 0 && source.lfs_error.is_none() {
            source.lfs_error = Some(format!("{} did not arrive", util::count(missing, "file", "files")));
        }
    }
    fs::remove_dir_all(scratch)?;
    Ok(source)
}

/// `<mode> <type> <id> <size>\t<path>`
fn parse(record: &[u8]) -> Option<Item> {
    let tab = record.iter().position(|byte| *byte == b'\t')?;
    let mut fields = std::str::from_utf8(&record[..tab]).ok()?.split_whitespace();
    let (mode, _, id, size) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
    Some(Item {
        id: id.into(),
        mode: mode.into(),
        size: size.parse().unwrap_or(0),
        path: record[tab + 1..].to_vec(),
    })
}

fn write_items(
    git: &Git,
    items: &[Item],
    mut output: impl BufRead,
    target: &Path,
) -> Result<(Vec<Pointer>, Vec<Skipped>)> {
    let mut pointers = Vec::new();
    let mut skipped = Vec::new();
    let mut links = Vec::new();
    let mut skip = |path: &str, size: u64, reason: String| {
        skipped.push(Skipped { path: path.to_owned(), size, reason });
    };
    for item in items {
        let mut header = String::new();
        output.read_line(&mut header)?;
        let size: u64 = header
            .trim_end()
            .rsplit(' ')
            .next()
            .and_then(|size| size.parse().ok())
            .with_context(|| format!("Object {} is missing", item.id))?;
        let mut content = (&mut output).take(size);
        let path = std::str::from_utf8(&item.path).ok().filter(|path| is_safe_path(path));
        let written = match path {
            None => Err("The file name cannot be used".to_owned()),
            Some(path) if item.mode == "120000" => {
                let mut link = Vec::new();
                content.read_to_end(&mut link)?;
                links.push((path, link));
                Ok(())
            }
            Some(path) => write_file(git, path, item.mode == "100755", size, &mut content, target)?
                .map(|pointer| pointers.extend(pointer)),
        };
        if let Err(reason) = written {
            skip(&String::from_utf8_lossy(&item.path), size, reason);
        }
        std::io::copy(&mut content, &mut std::io::sink())?;
        let mut newline = [0];
        output.read_exact(&mut newline)?;
    }
    // Links come last. Otherwise a link and a folder whose names differ only in case could lead
    // files out of the backup on drives that ignore case.
    for (path, link) in links {
        let full = target.join(path);
        let made = full
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| symlink(OsStr::from_bytes(&link), &full));
        if let Err(error) = made {
            skip(path, link.len() as u64, format!("The link cannot be stored here: {error}"));
        }
    }
    Ok((pointers, skipped))
}

/// The outer error stops the backup of this repository, the inner one only skips the file.
fn write_file(
    git: &Git,
    path: &str,
    executable: bool,
    size: u64,
    content: &mut impl Read,
    target: &Path,
) -> Result<Result<Option<Pointer>, String>> {
    let full = target.join(path);
    let mode = if executable { 0o755 } else { 0o644 };
    let opened = full
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| OpenOptions::new().write(true).create_new(true).mode(mode).open(&full));
    let mut file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::StorageFull => {
            return Err(anyhow::Error::new(error).context("The destination is full"));
        }
        Err(error) => return Ok(Err(format!("This name cannot be stored here: {error}"))),
    };
    if size < 1024 {
        let mut text = Vec::new();
        content.read_to_end(&mut text)?;
        file.write_all(&text).context("Cannot write to the destination")?;
        return Ok(Ok(pointer(path, &text)));
    }
    util::copy(content, &mut file, git.cancel).context("Cannot write to the destination")?;
    Ok(Ok(None))
}

fn pointer(path: &str, text: &[u8]) -> Option<Pointer> {
    let text = std::str::from_utf8(text).ok()?;
    let rest = text.strip_prefix("version https://git-lfs.github.com/spec/v1\n")?;
    let value = |key: &str| rest.lines().find_map(|line| line.strip_prefix(key));
    let id = value("oid sha256:")?;
    let valid = id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    valid.then(|| Pointer {
        path: path.to_owned(),
        id: id.to_owned(),
        size: value("size ").and_then(|size| size.parse().ok()).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_output_is_recognised() {
        for path in ["app/release/app.apk", "web/node_modules/x/index.js", "lib/libx.SO", "A.class"] {
            assert!(is_build_output(path), "{path}");
        }
        for path in ["src/main.rs", "gradle/wrapper/gradle-wrapper.jar", ".so", "build/README.md", "a"] {
            assert!(!is_build_output(path), "{path}");
        }
    }

    #[test]
    fn lfs_pointers_are_recognised() {
        let id = "a".repeat(64);
        let text = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 12\n");
        let found = pointer("a.bin", text.as_bytes()).unwrap();
        assert_eq!((found.id, found.size), (id, 12));
        assert!(
            pointer("a.bin", b"version https://git-lfs.github.com/spec/v1\noid sha256:../../x\n").is_none()
        );
    }
}
