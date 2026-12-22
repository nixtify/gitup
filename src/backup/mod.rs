//! Finds out what changed on GitHub and writes it as a new version.

mod files;
mod history;
mod plan;
mod restore;
mod source;
pub mod store;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError, mpsc},
    thread,
};

use anyhow::{Context, Result, bail};

pub use plan::{Plan, Planned};
pub use restore::restore;

use crate::{
    config::{Content, Layout, Settings},
    git::Git,
    github::{Asset, Client},
    util::{self, Cancel, count, human_size},
};
use files::{Archive, Damage, Purpose};
use store::{Entry, MANIFEST, Manifest, Previous, SINGLE_ARCHIVE, Skipped, State, Version, WORK};

const WORKERS: usize = 4;
/// Marks a copy whose LFS files are missing, so that the next backup tries again.
const LFS_INCOMPLETE: &str = " lfs-incomplete";

/// An account that is signed in, with the token to use for it.
#[derive(Clone)]
pub struct Session {
    pub login: String,
    pub token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub enum Event {
    Log {
        level: Level,
        repo: Option<String>,
        text: String,
    },
    /// Overall progress of the current phase.
    Progress {
        text: String,
        done: usize,
        total: usize,
    },
    /// What a repository is doing right now; `None` once it is done.
    Task {
        repo: String,
        text: Option<String>,
    },
}

pub struct Job<'a> {
    pub settings: &'a Settings,
    pub sessions: &'a [Session],
    pub cancel: &'a Cancel,
    pub events: &'a (dyn Fn(Event) + Sync),
}

pub struct Outcome {
    /// `None` when nothing had changed.
    pub version: Option<Version>,
    pub plan: Plan,
    /// How many repositories could not be saved completely.
    pub incomplete: usize,
}

impl Job<'_> {
    pub fn log(&self, level: Level, repo: Option<&str>, text: impl Into<String>) {
        (self.events)(Event::Log { level, repo: repo.map(str::to_owned), text: text.into() });
    }

    fn progress(&self, text: &str, done: usize, total: usize) {
        (self.events)(Event::Progress { text: text.into(), done, total });
    }

    fn token(&self, account: &str) -> Option<&str> {
        self.sessions.iter().find(|session| session.login == account).map(|session| session.token.as_str())
    }

    /// Looks for changes without writing anything.
    pub fn check(&self) -> Result<Plan> {
        let previous = match self.settings.destination() {
            Some(destination) => Previous::new(store::versions(&destination)?.good.pop()),
            None => Previous::default(),
        };
        plan::make(self, &previous)
    }

    pub fn backup(&self) -> Result<Outcome> {
        let destination = self.settings.destination().context("Choose where backups are saved first")?;
        check_destination(&destination)?;
        let _lock = store::lock(&destination)?;
        let staging = destination.join(WORK).join("staging");
        // Left over from a run that was killed. Only the lock holder gets here.
        if staging.exists() {
            fs::remove_dir_all(&staging).with_context(|| format!("Cannot clear {}", staging.display()))?;
        }
        if let Err(error) = store::empty_trash(&destination) {
            self.log(Level::Warning, None, format!("{error:#}"));
        }
        let mut found = store::versions(&destination)?;
        for problem in &found.damaged {
            self.log(Level::Warning, None, format!("Ignoring a damaged version. {problem}"));
        }
        let previous = Previous::new(found.good.pop());
        let plan = plan::make(self, &previous)?;
        let same_layout =
            previous.version.as_ref().is_none_or(|version| version.manifest.layout == self.settings.layout);
        if plan.changed() == 0 && same_layout {
            match (plan.failed(), &previous.version) {
                (0, None) => self.log(Level::Warning, None, "There is no repository to back up"),
                (0, Some(_)) => {
                    self.log(
                        Level::Success,
                        None,
                        "Nothing has changed. The latest version is still up to date",
                    );
                }
                _ => self.log(Level::Info, None, "Nothing else has changed, so no version was written"),
            }
            return Ok(Outcome { version: None, incomplete: plan.failed(), plan });
        }
        let result = self.write(&destination, &staging, &previous, &found.good, &plan);
        if staging.exists()
            && let Err(error) = fs::remove_dir_all(&staging)
        {
            self.log(Level::Warning, None, format!("Cannot clear temporary files: {error}"));
        }
        let Some(version) = result? else {
            self.log(Level::Info, None, "Everything else is up to date, so no version was written");
            return Ok(Outcome { version: None, incomplete: plan.failed().max(1), plan });
        };
        let saved = &version.manifest;
        let incomplete = saved.repositories.iter().filter(|entry| entry.error.is_some()).count()
            + plan.repos.len().saturating_sub(saved.repositories.len());
        let lost = plan
            .repos
            .iter()
            .any(|repo| previous.get(&repo.name).is_some() && saved.entry(&repo.name).is_none());
        if lost {
            let text = "An older version may have the only copy of a repository, so none was removed";
            self.log(Level::Warning, None, text);
            return Ok(Outcome { version: Some(version), plan, incomplete });
        }
        let removed = store::prune(&destination, self.settings.keep_versions).unwrap_or_else(|error| {
            self.log(Level::Warning, None, format!("Cannot remove old versions: {error:#}"));
            Vec::new()
        });
        if !removed.is_empty() {
            self.log(Level::Info, None, format!("Removed {}", removed.join(", ")));
        }
        Ok(Outcome { version: Some(version), plan, incomplete })
    }

    /// Returns `None` if the new version turned out to be the same as the one before.
    fn write(
        &self,
        destination: &Path,
        staging: &Path,
        previous: &Previous,
        older: &[Version],
        plan: &Plan,
    ) -> Result<Option<Version>> {
        self.check_space(destination, plan);
        let layout = self.settings.layout;
        let number = store::next_number(destination)?;
        let mut manifest = Manifest::new(number, layout);
        let writer = Writer {
            job: self,
            previous,
            older,
            layout,
            number,
            version: staging.join("version"),
            work: staging.join("work"),
        };
        fs::create_dir_all(&writer.version)?;
        fs::create_dir_all(&writer.work)?;
        let mut archive = match layout {
            Layout::Single => Some(Archive::create(writer.version.join(SINGLE_ARCHIVE))?),
            _ => None,
        };

        let total = plan.repos.len();
        let text = format!("Writing version {number}");
        self.progress(&text, 0, total);
        let queue: Mutex<VecDeque<&Planned>> = Mutex::new(plan.repos.iter().collect());
        let (sender, receiver) = mpsc::sync_channel::<Result<Option<Entry>>>(0);
        thread::scope(|scope| -> Result<()> {
            // Dropped when this closure returns, which makes the remaining workers stop.
            let receiver = receiver;
            for _ in 0..WORKERS {
                let (sender, queue, writer) = (sender.clone(), &queue, &writer);
                scope.spawn(move || {
                    loop {
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
                        let Some(planned) = next else { break };
                        let result = writer.repository(planned);
                        (self.events)(Event::Task { repo: planned.name.clone(), text: None });
                        if sender.send(result).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            for (done, result) in receiver.iter().enumerate() {
                if let Some(entry) = result? {
                    if let Some(archive) = &mut archive {
                        writer.add_to_archive(archive, &entry)?;
                    }
                    manifest.repositories.push(entry);
                }
                self.progress(&text, done + 1, total);
            }
            Ok(())
        })?;
        self.cancel.check()?;
        if manifest.repositories.is_empty() {
            bail!("No repository could be saved, so no version was written");
        }

        // Something that fails every time must not push good versions out.
        if previous.version.as_ref().is_some_and(|version| manifest.adds_nothing_to(&version.manifest)) {
            return Ok(None);
        }

        self.progress("Finishing", 0, 0);
        if let Some(archive) = archive {
            archive.finish(self.cancel)?;
            manifest.archive = Some(files::stored_file(&writer.version, SINGLE_ARCHIVE, self.cancel)?);
        }
        manifest.repositories.sort_by_key(|entry| entry.name.to_lowercase());
        util::write_atomic(&writer.version.join(MANIFEST), &serde_json::to_vec_pretty(&manifest)?, 0o644)?;
        // Everything has to be on the drive before the folder gets its final name.
        rustix::fs::syncfs(fs::File::open(&writer.version)?).context("Cannot write to the destination")?;
        self.cancel.check()?;
        let path = destination.join(store::folder_name(number, manifest.created_at));
        fs::rename(&writer.version, &path).with_context(|| format!("Cannot create {}", path.display()))?;
        // Old versions are removed next, so the new name has to be on the drive as well.
        rustix::fs::syncfs(fs::File::open(&path)?).context("Cannot write to the destination")?;
        self.log(
            Level::Success,
            None,
            format!(
                "Version {number} saved with {}, {}",
                count(manifest.repositories.len(), "repository", "repositories"),
                human_size(manifest.size()),
            ),
        );
        Ok(Some(Version { path, manifest }))
    }

    fn check_space(&self, destination: &Path, plan: &Plan) {
        let needed: u64 =
            plan.repos.iter().filter(|repo| repo.state == State::New).map(|repo| repo.size_hint).sum();
        if let Some((free, _)) = util::disk_space(destination)
            && needed > free
        {
            self.log(
                Level::Warning,
                None,
                format!("This may need {}, but only {} are free", human_size(needed), human_size(free)),
            );
        }
    }
}

/// A folder on a drive that is not plugged in must not be created on the system disk instead.
pub fn check_destination(destination: &Path) -> Result<()> {
    if !destination.is_absolute() {
        bail!("The destination needs a full path");
    }
    if !destination.exists() {
        for root in ["/run/media", "/media", "/mnt"] {
            let Ok(rest) = destination.strip_prefix(root) else { continue };
            // /run/media/<user>/<drive>, /media/<user>/<drive> or /media/<drive>, /mnt/<drive>
            let mounted = rest.ancestors().filter(|part| !part.as_os_str().is_empty()).any(|part| {
                let path = Path::new(root).join(part);
                let device = |path: &Path| rustix::fs::stat(path).map(|stat| stat.st_dev).ok();
                path.exists() && device(&path) != device(Path::new(root))
            });
            if !mounted {
                bail!("The drive for {} is not connected", destination.display());
            }
        }
    }
    // The folder a drive is mounted on exists without the drive, too.
    let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
    if let Some(folder) = not_mounted(destination, &read("/etc/fstab"), &read("/proc/self/mounts")) {
        bail!("The drive for {} is not connected", folder.display());
    }
    fs::create_dir_all(destination).with_context(|| format!("Cannot create {}", destination.display()))
}

/// The folder above `destination` where a drive belongs according to `fstab`, but is not.
fn not_mounted(destination: &Path, fstab: &str, mounts: &str) -> Option<PathBuf> {
    util::mounts(fstab)
        .map(|(_, folder, _)| folder)
        .filter(|folder| folder != Path::new("/") && destination.starts_with(folder))
        .find(|folder| !util::mounts(mounts).any(|(_, mounted, _)| mounted == *folder))
}

struct Writer<'a> {
    job: &'a Job<'a>,
    previous: &'a Previous,
    /// The versions before that, oldest first.
    older: &'a [Version],
    layout: Layout,
    number: u32,
    /// Becomes the version folder.
    version: PathBuf,
    /// Trees that are still being put together.
    work: PathBuf,
}

impl Writer<'_> {
    /// Saves one repository. Problems with it never affect the others.
    fn repository(&self, planned: &Planned) -> Result<Option<Entry>> {
        let cancel = self.job.cancel;
        cancel.check()?;
        let name = &planned.name;
        let result = match planned.state {
            State::New | State::Updated => self.update(planned),
            State::Unchanged => self.carry(planned, None).or_else(|error| self.replace(planned, error)),
            State::Kept | State::Stale => self.carry(planned, None),
        };
        cancel.check()?;
        let error = match result {
            Ok(entry) => return Ok(Some(entry)),
            Err(error) => error,
        };
        // A full or missing drive affects everything, so there is no point in going on.
        if is_fatal(&error) {
            return Err(error);
        }
        self.clear(name)?;
        let message = format!("{error:#}");
        self.job.log(Level::Error, Some(name), message.clone());
        if self.previous.get(name).is_none() {
            return Ok(None);
        }
        let attempts: [&dyn Fn() -> Result<(Entry, String)>; 3] = [
            &|| Ok((self.carry(planned, Some(message.clone()))?, "the version before".into())),
            &|| self.dig_out(planned, &message),
            &|| Ok((self.salvage(planned, &message)?, "the version before, with gaps".into())),
        ];
        for attempt in attempts {
            match attempt() {
                Ok((entry, origin)) => {
                    self.job.log(Level::Warning, Some(name), format!("Kept the copy from {origin}"));
                    return Ok(Some(entry));
                }
                Err(error) => {
                    self.job.cancel.check()?;
                    if is_fatal(&error) {
                        return Err(error);
                    }
                    self.clear(name)?;
                }
            }
        }
        self.job.log(Level::Error, Some(name), "There is no usable copy of it in any version");
        Ok(None)
    }

    /// Downloads a repository again because its saved copy turned out to be damaged.
    fn replace(&self, planned: &Planned, error: anyhow::Error) -> Result<Entry> {
        self.job.cancel.check()?;
        if is_fatal(&error) {
            return Err(error);
        }
        let name = &planned.name;
        let text = format!("The earlier copy is damaged and will be downloaded again: {error:#}");
        self.job.log(Level::Warning, Some(name), text);
        self.clear(name)?;
        let mut entry = self.build(planned, &self.tree(name), None)?;
        entry.state = State::Updated;
        Ok(entry)
    }

    /// Takes the copy from the newest of the older versions where it is still in order.
    fn dig_out(&self, planned: &Planned, message: &str) -> Result<(Entry, String)> {
        let name = &planned.name;
        for version in self.older.iter().rev() {
            let Some(old) = version.manifest.entry(name) else { continue };
            match files::unpack(version, old, &self.tree(name), Purpose::Backup, self.job.cancel) {
                Ok(()) => {
                    let mut entry = old.clone();
                    entry.state = State::Stale;
                    entry.error = Some(message.to_owned());
                    self.pack(&mut entry)?;
                    return Ok((entry, format!("version {}", version.manifest.version)));
                }
                Err(error) if is_fatal(&error) => return Err(error),
                Err(_) => {
                    self.job.cancel.check()?;
                    self.clear(name)?;
                }
            }
        }
        bail!("No older version has a good copy")
    }

    /// Takes over whatever is left of a damaged copy.
    fn salvage(&self, planned: &Planned, message: &str) -> Result<Entry> {
        let (version, old) = self.previous.get(&planned.name).context("There is no earlier copy")?;
        if self.layout == Layout::Single || version.manifest.layout != self.layout {
            bail!("A damaged copy cannot be converted");
        }
        files::share(version, old, &self.version, Damage::Accept, self.job.cancel)?;
        let mut entry = old.clone();
        entry.state = State::Stale;
        entry.error = Some(message.to_owned());
        Ok(entry)
    }

    fn task(&self, name: &str, text: &str) {
        (self.job.events)(Event::Task { repo: name.into(), text: Some(text.into()) });
    }

    /// The tree of a repository while it is being built. Folder layouts build it in place.
    fn tree(&self, name: &str) -> PathBuf {
        if self.layout == Layout::Folder { self.version.join(name) } else { self.work.join(name) }
    }

    fn clear(&self, name: &str) -> Result<()> {
        for path in [self.tree(name), self.scratch(name)] {
            if path.exists() {
                fs::remove_dir_all(path)?;
            }
        }
        let zip = self.version.join(files::zip_path(name));
        if zip.exists() {
            fs::remove_file(zip)?;
        }
        Ok(())
    }

    fn scratch(&self, name: &str) -> PathBuf {
        self.work.join(".scratch").join(name)
    }

    /// Reuses the copy from the previous version. `failure` says why there is no fresh one.
    fn carry(&self, planned: &Planned, failure: Option<String>) -> Result<Entry> {
        let name = &planned.name;
        let (version, old) = self.previous.get(name).context("There is no earlier copy")?;
        let cancel = self.job.cancel;
        let mut entry = old.clone();
        entry.state = match planned.state {
            State::Unchanged if failure.is_none() => State::Unchanged,
            State::Kept => State::Kept,
            _ => State::Stale,
        };
        entry.error = failure.or_else(|| planned.error.clone());
        if version.manifest.layout == self.layout {
            if self.layout == Layout::Single {
                files::check_shared(&version.path.join(SINGLE_ARCHIVE), &old.name, cancel)?;
            }
            files::share(version, old, &self.version, Damage::Refuse, cancel)?;
            return Ok(entry);
        }
        self.task(name, "Converting");
        files::unpack(version, old, &self.tree(name), Purpose::Backup, cancel)?;
        self.pack(&mut entry)?;
        Ok(entry)
    }

    /// Makes a fresh copy, using the previous one to save downloads.
    fn update(&self, planned: &Planned) -> Result<Entry> {
        let name = &planned.name;
        let tree = self.tree(name);
        let old = self.previous.get(name);
        let mut reused = false;
        if let Some((version, entry)) = old
            && entry.content == planned.content
        {
            self.task(name, "Preparing");
            match files::unpack(version, entry, &tree, Purpose::Backup, self.job.cancel) {
                Ok(()) => reused = true,
                Err(error) if is_fatal(&error) => return Err(error),
                Err(error) => {
                    self.job.cancel.check()?;
                    self.job.log(
                        Level::Warning,
                        Some(name),
                        format!("The earlier copy is damaged and will be downloaded again: {error:#}"),
                    );
                    self.clear(name)?;
                }
            }
        }
        match self.build(planned, &tree, reused.then_some(old).flatten().map(|(_, entry)| entry)) {
            Err(error) if reused && !self.job.cancel.is_cancelled() && !is_fatal(&error) => {
                self.job.log(Level::Warning, Some(name), format!("Starting over: {error:#}"));
                self.clear(name)?;
                self.build(planned, &tree, None)
            }
            result => result,
        }
    }

    /// `old` describes what is already in `tree`.
    fn build(&self, planned: &Planned, tree: &Path, old: Option<&Entry>) -> Result<Entry> {
        let job = self.job;
        let name = &planned.name;
        let git = Git { token: job.token(&planned.account), cancel: job.cancel };
        let include = &job.settings.include;
        let progress = |text: &str| self.task(name, text);
        fs::create_dir_all(tree)?;
        let mut entry = Entry {
            name: name.clone(),
            account: planned.account.clone(),
            state: planned.state,
            content: planned.content,
            recipe: planned.recipe.clone(),
            head: planned.head.clone(),
            refs: planned.refs.clone(),
            branches: planned.branches.clone(),
            issues_stamp: String::new(),
            releases_stamp: String::new(),
            since: self.number,
            size: 0,
            files: Vec::new(),
            directories: Vec::new(),
            skipped: Vec::new(),
            largest: Vec::new(),
            error: planned.error.clone(),
        };

        let same_recipe = old.is_some_and(|old| old.recipe == planned.recipe);
        let same_code =
            same_recipe && old.is_some_and(|old| old.refs == planned.refs && old.head == planned.head);
        let mut lfs_error = None;
        if let Some(old) = old.filter(|_| same_code) {
            entry.largest = old.largest.clone();
            entry.skipped = old.skipped.clone();
            entry.skipped.retain(|skipped| !skipped.path.starts_with("releases/"));
        } else if planned.content == Content::Full {
            self.task(name, "Downloading");
            let options = history::Options {
                url: &planned.url,
                head: planned.head.as_deref(),
                branches: planned.chosen.as_deref(),
                pull_requests: include.pull_request_commits,
                lfs: include.lfs,
            };
            let mirror = history::sync(&git, &tree.join("repository.git"), &options, &progress)?;
            entry.refs = mirror.refs;
            entry.largest = mirror.largest;
            lfs_error = mirror.lfs_error;
            let wiki = tree.join("wiki.git");
            if planned.wiki.is_some() {
                self.task(name, "Downloading the wiki");
                let url = plan::wiki_url(&planned.url);
                let options = history::Options {
                    url: &url,
                    head: planned.wiki.as_ref().and_then(|remote| remote.head.as_deref()),
                    branches: None,
                    pull_requests: false,
                    lfs: false,
                };
                let mirror = history::sync(&git, &wiki, &options, &progress)?;
                entry.refs.extend(plan::wiki_refs(mirror.refs));
            } else if wiki.exists() {
                fs::remove_dir_all(wiki)?;
            }
        } else {
            self.task(name, "Downloading");
            let target = tree.join("source");
            if target.exists() {
                fs::remove_dir_all(&target)?;
            }
            let options = source::Options {
                url: &planned.url,
                head: planned.head.as_deref(),
                lfs: include.lfs,
                skip_build_output: job.settings.skip_build_output,
                max_bytes: job.settings.max_file_bytes(),
            };
            let source = source::export(&git, &self.scratch(name), &target, &options, &progress)?;
            entry.skipped = source.skipped;
            lfs_error = source.lfs_error;
        }
        if let Some(error) = lfs_error {
            job.log(Level::Warning, Some(name), format!("Some Git LFS files are missing: {error}"));
            entry.recipe.push_str(LFS_INCOMPLETE);
            plan::add_problem(&mut entry.error, "Git LFS files", &anyhow::anyhow!(error));
        }

        self.write_issues(planned, tree, old, &mut entry)?;
        self.write_releases(planned, tree, old, &mut entry)?;
        self.task(name, "Saving");
        self.pack(&mut entry)?;
        let what = if planned.state == State::New { "Saved" } else { "Updated" };
        job.log(Level::Success, Some(name), format!("{what}, {}", human_size(entry.size)));
        Ok(entry)
    }

    fn client(&self, planned: &Planned) -> Result<Client> {
        let token = self.job.token(&planned.account).context("This account is not signed in")?;
        Ok(Client::new(token, self.job.cancel))
    }

    /// Goes on without something that is not the code, unless the whole backup is in trouble.
    fn missing(&self, entry: &mut Entry, what: &str, error: anyhow::Error) -> Result<()> {
        self.job.cancel.check()?;
        if is_fatal(&error) {
            return Err(error);
        }
        self.job.log(Level::Warning, Some(&entry.name), format!("Could not save the {what}: {error:#}"));
        plan::add_problem(&mut entry.error, what, &error);
        Ok(())
    }

    fn write_issues(
        &self,
        planned: &Planned,
        tree: &Path,
        old: Option<&Entry>,
        entry: &mut Entry,
    ) -> Result<()> {
        let path = tree.join("issues.json");
        if !self.job.settings.include.issues {
            return remove_file(&path);
        }
        // What is already there stays until there is something newer.
        let current = old.filter(|_| path.exists()).map(|old| old.issues_stamp.clone());
        entry.issues_stamp = current.clone().unwrap_or_default();
        let Some(stamp) = planned.issues_stamp.clone().filter(|stamp| current.as_ref() != Some(stamp)) else {
            return Ok(());
        };
        self.task(&planned.name, "Downloading issues and pull requests");
        match self.client(planned)?.issues(&planned.name) {
            Ok(issues) => {
                write_json(&path, &issues)?;
                entry.issues_stamp = stamp;
                Ok(())
            }
            Err(error) => self.missing(entry, plan::ISSUES, error),
        }
    }

    fn write_releases(
        &self,
        planned: &Planned,
        tree: &Path,
        old: Option<&Entry>,
        entry: &mut Entry,
    ) -> Result<()> {
        let include = &self.job.settings.include;
        let path = tree.join("releases.json");
        let folder = tree.join("releases");
        if !include.releases {
            remove_file(&path)?;
        }
        if !include.release_files && folder.exists() {
            fs::remove_dir_all(&folder)?;
        }
        let Some(stamp) = planned.releases_stamp.clone() else {
            if let Some(old) = old {
                // Other settings may ask for more than what is there, so that has to be looked at again.
                if old.recipe.trim_end_matches(LFS_INCOMPLETE) == planned.recipe {
                    entry.releases_stamp = old.releases_stamp.clone();
                }
                let files = old.skipped.iter().filter(|skipped| skipped.path.starts_with("releases/"));
                entry.skipped.extend(files.cloned());
            }
            return Ok(());
        };
        if include.releases {
            write_json(&path, &planned.releases)?;
        }
        if include.release_files
            && let Err(error) = self.release_files(planned, &folder, &self.client(planned)?, entry)
        {
            return self.missing(entry, "release files", error);
        }
        entry.releases_stamp = stamp;
        Ok(())
    }

    fn release_files(
        &self,
        planned: &Planned,
        folder: &Path,
        client: &Client,
        entry: &mut Entry,
    ) -> Result<()> {
        let cancel = self.job.cancel;
        let mut wanted = Vec::new();
        let mut problem = None;
        for (asset, relative) in asset_paths(&planned.assets) {
            if self.job.settings.max_file_bytes().is_some_and(|limit| asset.size > limit) {
                entry.skipped.push(Skipped {
                    path: format!("releases/{relative}"),
                    size: asset.size,
                    reason: "Larger than the limit".into(),
                });
                continue;
            }
            let path = folder.join(&relative);
            wanted.push(PathBuf::from(&relative));
            // The digest is new at GitHub, so older files can only be compared by size.
            let current = path.metadata().is_ok_and(|meta| meta.len() == asset.size)
                && match &asset.sha256 {
                    Some(expected) => util::sha256_file(&path, cancel)? == *expected,
                    None => true,
                };
            if current {
                continue;
            }
            self.task(&planned.name, &format!("Downloading {} ({})", asset.name, human_size(asset.size)));
            remove_file(&path)?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Err(error) = download(client, asset, &path, cancel) {
                remove_file(&path)?;
                cancel.check()?;
                if is_fatal(&error) {
                    return Err(error);
                }
                // The others may still arrive.
                problem.get_or_insert(error);
            }
        }
        // Files that were removed from their release, or whose release is gone.
        for tag in fs::read_dir(folder).into_iter().flatten() {
            let tag = tag?;
            for file in fs::read_dir(tag.path())? {
                let file = file?;
                if !wanted.contains(&Path::new(&tag.file_name()).join(file.file_name())) {
                    fs::remove_file(file.path())?;
                }
            }
            let _ = fs::remove_dir(tag.path());
        }
        problem.map_or(Ok(()), Err)
    }

    /// Turns the finished tree into its final form and records what was written.
    fn pack(&self, entry: &mut Entry) -> Result<()> {
        let cancel = self.job.cancel;
        entry.files.clear();
        entry.directories.clear();
        let tree = self.tree(&entry.name);
        match self.layout {
            Layout::Folder => {
                (entry.files, entry.directories) = files::seal(&self.version, &entry.name, cancel)?;
                entry.size = entry.files.iter().map(|file| file.size).sum();
            }
            Layout::Zip => {
                let file = files::write_zip(&tree, &self.version, &entry.name, cancel)?;
                entry.size = file.size;
                entry.files = vec![file];
                fs::remove_dir_all(tree)?;
            }
            // Added to the shared archive by the thread that owns it.
            Layout::Single => entry.size = util::directory_size(&tree),
        }
        Ok(())
    }

    fn add_to_archive(&self, archive: &mut Archive, entry: &Entry) -> Result<()> {
        let tree = self.tree(&entry.name);
        if tree.exists() {
            archive.add_tree(&tree, &entry.name, self.job.cancel)?;
            return Ok(fs::remove_dir_all(tree)?);
        }
        let version = self.previous.version.as_ref().context("There is no earlier version")?;
        archive.add_from(&version.path.join(SINGLE_ARCHIVE), &entry.name, self.job.cancel)
    }
}

/// Gives every file a path of its own, also on drives that ignore case.
fn asset_paths(assets: &[Asset]) -> Vec<(&Asset, String)> {
    let mut assets: Vec<&Asset> = assets.iter().collect();
    // Older releases keep their names when a newer one would clash with them.
    assets.sort_by_key(|asset| (asset.release, asset.id));
    let mut folders = HashMap::new();
    let mut taken = HashSet::new();
    let paths = assets.into_iter().map(|asset| {
        let mut tag = files::component(&asset.tag);
        if *folders.entry(tag.to_lowercase()).or_insert(asset.release) != asset.release {
            tag = format!("{tag} ({})", asset.release);
        }
        let file = files::component(&asset.name);
        let mut path = format!("{tag}/{file}");
        if !taken.insert(path.to_lowercase()) {
            path = format!("{tag}/{} {file}", asset.id);
        }
        (asset, path)
    });
    paths.collect()
}

fn download(client: &Client, asset: &Asset, path: &Path, cancel: &Cancel) -> Result<()> {
    let mut target = fs::File::create_new(path)?;
    let size = util::copy(&mut client.download(asset)?, &mut target, cancel)
        .with_context(|| format!("Cannot download {}", asset.name))?;
    let damaged = match &asset.sha256 {
        Some(expected) => util::sha256_file(path, cancel)? != *expected,
        None => size != asset.size,
    };
    if damaged {
        bail!("{} arrived damaged", asset.name);
    }
    Ok(())
}

fn is_fatal(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{NotConnected, ReadOnlyFilesystem, StorageFull};
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|error| matches!(error.kind(), StorageFull | ReadOnlyFilesystem | NotConnected))
        || error.to_string().contains("No space left on device")
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("Cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn write_json(path: &Path, value: &serde_json::Value) -> Result<()> {
    util::write_atomic(path, &serde_json::to_vec_pretty(value)?, 0o644)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_drive_is_noticed() {
        let fstab = "# drives\n/dev/sda1 / ext4\nUUID=1 /mnt/usb\\040drive ext4 noauto 0 0\n";
        let missing = |path: &str, mounts: &str| not_mounted(Path::new(path), fstab, mounts).is_some();
        assert!(missing("/mnt/usb drive/gitup", "/dev/sda1 / ext4 rw 0 0"));
        assert!(!missing("/mnt/usb drive/gitup", "/dev/sdb1 /mnt/usb\\040drive ext4 rw 0 0"));
        assert!(!missing("/mnt/other", "/dev/sda1 / ext4 rw 0 0"));
    }

    #[test]
    fn release_files_never_share_a_path() {
        let asset = |release: u64, id: u64, tag: &str, name: &str| Asset {
            id,
            release,
            tag: tag.into(),
            name: name.into(),
            size: 1,
            sha256: None,
            url: String::new(),
        };
        let assets = [asset(2, 3, "rel_v1", "a"), asset(1, 1, "rel/v1", "a"), asset(1, 2, "rel/v1", "A")];
        let paths: Vec<String> = asset_paths(&assets).into_iter().map(|(_, path)| path).collect();
        assert_eq!(paths, ["rel_v1/a", "rel_v1/2 A", "rel_v1 (2)/a"]);
    }
}
