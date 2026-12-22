//! User settings, stored as TOML in `~/.config/gitup/config.toml`.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{paths, util};

/// What is saved for a repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    /// Every branch, tag and commit.
    #[default]
    Full,
    /// Only the current files of the default branch.
    Source,
}

/// Which branches a complete copy contains. Tags always belong to it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Branches {
    #[default]
    All,
    /// The branch GitHub shows first, usually `main`.
    Default,
    /// Exactly these.
    Only(Vec<String>),
}

impl Branches {
    /// `head` is the name of the default branch.
    pub fn includes(&self, branch: &str, head: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Default => head == Some(branch),
            Self::Only(names) => names.iter().any(|name| name == branch),
        }
    }
}

/// How a version is laid out on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Folder,
    /// One ZIP file per repository.
    Zip,
    /// One ZIP file for everything.
    Single,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    /// Floats above everything on the overlay layer.
    #[default]
    Overlay,
    Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Follow Noctalia, or the desktop's dark/light preference without it.
    #[default]
    Auto,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Corners {
    /// Follow Noctalia.
    #[default]
    Auto,
    Square,
    Rounded,
    Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoRule {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub exclude: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branches: Option<Branches>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Include {
    pub owned: bool,
    pub collaborations: bool,
    pub organizations: bool,
    pub forks: bool,
    pub archived: bool,
    pub lfs: bool,
    pub wikis: bool,
    pub issues: bool,
    pub releases: bool,
    /// The files attached to releases, such as APKs and installers.
    pub release_files: bool,
    /// Commits that only exist in pull requests.
    pub pull_request_commits: bool,
}

impl Default for Include {
    fn default() -> Self {
        Self {
            owned: true,
            collaborations: true,
            organizations: true,
            forks: true,
            archived: true,
            lfs: true,
            wikis: true,
            issues: true,
            releases: true,
            release_files: false,
            pull_request_commits: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub window: WindowMode,
    pub appearance: Appearance,
    pub corners: Corners,
    /// Interface size in percent; 0 follows the monitor.
    pub scale: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Folder that receives the versions. Empty until the user picks one.
    pub destination: String,
    /// Number of versions to keep; 0 keeps all of them.
    pub keep_versions: u32,
    pub layout: Layout,
    pub content: Content,
    pub branches: Branches,
    /// Leave compiled files out of source-only copies.
    pub skip_build_output: bool,
    /// Leave larger files out of source-only copies and release files; 0 means no limit.
    pub max_file_mb: u64,
    /// Carry repositories forward after they disappear from GitHub.
    pub keep_deleted: bool,
    pub include: Include,
    pub ui: Ui,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub repos: BTreeMap<String, RepoRule>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            destination: String::new(),
            keep_versions: 5,
            layout: Layout::Folder,
            content: Content::Full,
            branches: Branches::All,
            skip_build_output: true,
            max_file_mb: 0,
            keep_deleted: true,
            include: Include::default(),
            ui: Ui::default(),
            repos: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        paths::config_dir().join("config.toml")
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&Self::path())
    }

    fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("Invalid settings in {}", path.display()))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("Cannot read {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path())
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        if managed(path) {
            anyhow::bail!("Settings are managed by Nix, so this change only lasts until gitup closes");
        }
        // A typo makes gitup start with the defaults. They must not wipe out what was in there.
        if path.exists() && Self::load_from(path).is_err() {
            let copy = path.with_extension("toml.bak");
            fs::copy(path, &copy).with_context(|| format!("Cannot write {}", copy.display()))?;
        }
        util::write_atomic(path, toml::to_string_pretty(self)?.as_bytes(), 0o600)
    }

    pub fn destination(&self) -> Option<PathBuf> {
        let trimmed = self.destination.trim();
        (!trimmed.is_empty()).then(|| paths::expand(trimmed))
    }

    pub fn excluded(&self, repo: &str) -> bool {
        self.repos.get(repo).is_some_and(|rule| rule.exclude)
    }

    pub fn content_for(&self, repo: &str) -> Content {
        self.repos.get(repo).and_then(|rule| rule.content).unwrap_or(self.content)
    }

    pub fn branches_for(&self, repo: &str) -> &Branches {
        self.repos.get(repo).and_then(|rule| rule.branches.as_ref()).unwrap_or(&self.branches)
    }

    /// Changes one repository rule and drops rules that say nothing.
    pub fn set_rule(&mut self, repo: &str, change: impl FnOnce(&mut RepoRule)) {
        let mut rule = self.repos.remove(repo).unwrap_or_default();
        change(&mut rule);
        if rule != RepoRule::default() {
            self.repos.insert(repo.to_owned(), rule);
        }
    }

    pub fn max_file_bytes(&self) -> Option<u64> {
        (self.max_file_mb > 0).then_some(self.max_file_mb * 1_000_000)
    }
}

/// Home Manager links generated files into the read-only Nix store.
fn managed(path: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|target| target.starts_with("/nix/store"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_survive_a_round_trip() {
        let settings = Settings::default();
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }

    #[test]
    fn partial_files_use_defaults() {
        let settings: Settings = toml::from_str("keep_versions = 9\n[include]\nlfs = false").unwrap();
        assert_eq!(settings.keep_versions, 9);
        assert!(!settings.include.lfs);
        assert!(settings.include.issues);
    }

    #[test]
    fn branch_choices_are_readable() {
        let text = "branches = \"default\"\n[repos.\"a/b\"]\nbranches = { only = [\"main\", \"dev\"] }";
        let settings: Settings = toml::from_str(text).unwrap();
        assert!(settings.branches_for("a/c").includes("main", Some("main")));
        assert!(!settings.branches_for("a/c").includes("dev", Some("main")));
        assert!(settings.branches_for("a/b").includes("dev", Some("main")));
        assert_eq!(
            toml::from_str::<Settings>(&toml::to_string_pretty(&settings).unwrap()).unwrap(),
            settings
        );
    }

    #[test]
    fn unreadable_settings_are_kept() {
        let folder = std::env::temp_dir().join(format!("gitup-config-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.toml");
        fs::write(&path, "keep_versions = many").unwrap();
        assert!(Settings::load_from(&path).is_err());
        Settings::default().save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
        assert_eq!(fs::read_to_string(folder.join("config.toml.bak")).unwrap(), "keep_versions = many");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn empty_rules_are_dropped() {
        let mut settings = Settings::default();
        settings.set_rule("a/b", |rule| rule.exclude = true);
        assert!(settings.excluded("a/b"));
        settings.set_rule("a/b", |rule| rule.exclude = false);
        assert!(settings.repos.is_empty());
    }
}
