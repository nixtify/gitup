//! Compares GitHub with the latest version.

use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use anyhow::{Result, bail};
use serde_json::Value;

use super::{
    Event, Job, LFS_INCOMPLETE, Level, history,
    store::{Entry, Previous, State},
};
use crate::{
    config::{Branches, Content, Settings},
    git::{Git, Refs, Remote},
    github::{Asset, Client, Repo},
    util::{count, sha256_bytes},
};

const CHECKS_AT_ONCE: usize = 8;

/// What has to happen to one repository.
#[derive(Debug)]
pub struct Planned {
    pub name: String,
    pub account: String,
    pub state: State,
    pub content: Content,
    pub private: bool,
    pub archived: bool,
    pub fork: bool,
    pub description: Option<String>,
    /// What is new, in words.
    pub changes: Vec<&'static str>,
    /// Why the repository could not be looked at, or what will be missing from its copy.
    pub error: Option<String>,
    pub size_hint: u64,
    /// Every branch on GitHub, including those that are not saved.
    pub branches: Vec<String>,
    /// Full names of the branches to save, unless that is all of them.
    pub(super) chosen: Option<Vec<String>>,
    pub(super) url: String,
    pub(super) recipe: String,
    pub(super) head: Option<String>,
    pub(super) refs: Refs,
    pub(super) wiki: Option<Remote>,
    /// `None` when GitHub did not say. That is no reason to leave out the code.
    pub(super) issues_stamp: Option<String>,
    pub(super) releases_stamp: Option<String>,
    pub(super) releases: Value,
    pub(super) assets: Vec<Asset>,
}

impl Planned {
    pub fn needs_backup(&self) -> bool {
        matches!(self.state, State::New | State::Updated)
    }

    /// Notes that something besides the code could not be read, and goes on without it.
    fn unless_missing<T>(&mut self, job: &Job, what: &str, result: Result<T>) -> Result<Option<T>> {
        result.map(Some).or_else(|error| {
            job.cancel.check()?;
            add_problem(&mut self.error, what, &error);
            Ok(None)
        })
    }
}

pub(super) const ISSUES: &str = "issues and pull requests";
pub(super) const RELEASES: &str = "releases";

/// Adds to what is known to be missing from a copy that is otherwise fine.
pub(super) fn add_problem(problems: &mut Option<String>, what: &str, error: &anyhow::Error) {
    let text = format!("Could not save the {what}: {error:#}");
    *problems = Some(problems.take().map_or_else(|| text.clone(), |before| format!("{before}. {text}")));
}

#[derive(Default)]
pub struct Plan {
    pub repos: Vec<Planned>,
    /// Repositories the user left out, so that the interface can offer them again.
    pub excluded: Vec<Repo>,
}

impl Plan {
    pub fn count(&self, state: State) -> usize {
        self.repos.iter().filter(|repo| repo.state == state).count()
    }

    pub fn changed(&self) -> usize {
        self.repos.iter().filter(|repo| repo.needs_backup()).count()
    }

    pub fn failed(&self) -> usize {
        self.repos.iter().filter(|repo| repo.error.is_some()).count()
    }
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} refs", self.refs.len())
    }
}

pub fn wiki_url(url: &str) -> String {
    format!("{}.wiki.git", url.strip_suffix(".git").unwrap_or(url))
}

/// Keeps wiki branches apart from code branches in the manifest.
pub fn wiki_refs(refs: Refs) -> impl Iterator<Item = (String, String)> {
    refs.into_iter().map(|(name, id)| (format!("wiki:{name}"), id))
}

const BRANCH: &str = "refs/heads/";

fn recipe(settings: &Settings, content: Content, branches: &Branches) -> String {
    let include = &settings.include;
    let mut parts = vec![match content {
        Content::Full => "full".to_owned(),
        Content::Source => "source".to_owned(),
    }];
    let mut add = |wanted: bool, name: &str| {
        if wanted {
            parts.push(name.to_owned());
        }
    };
    add(include.lfs, "lfs");
    add(include.issues, "issues");
    add(include.releases, "releases");
    add(include.release_files, "release-files");
    add(content == Content::Full && include.wikis, "wiki");
    add(content == Content::Full && include.pull_request_commits, "pull-requests");
    add(content == Content::Source && settings.skip_build_output, "no-build-output");
    if content == Content::Full {
        match branches {
            Branches::All => {}
            Branches::Default => add(true, "default-branch"),
            Branches::Only(names) => {
                let mut names = names.clone();
                names.sort();
                add(true, &format!("branches:{}", names.join(",")));
            }
        }
    }
    let limited = content == Content::Source || include.release_files;
    add(limited && settings.max_file_mb > 0, &format!("max-{}mb", settings.max_file_mb));
    parts.join(" ")
}

pub fn make(job: &Job, previous: &Previous) -> Result<Plan> {
    if job.sessions.is_empty() {
        bail!("Sign in to GitHub first");
    }
    let mut plan = Plan::default();
    let mut repos: BTreeMap<String, (String, Repo)> = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut failures = Vec::new();
    for session in job.sessions {
        job.progress(&format!("Reading the repositories of {}", session.login), 0, 0);
        let (listed, partial) = match Client::new(&session.token, job.cancel).repos() {
            Ok(listed) => listed,
            Err(error) => {
                job.cancel.check()?;
                let message = format!("{}: {error:#}", session.login);
                job.log(Level::Error, None, message.clone());
                failures.push(Failure { login: session.login.clone(), message, partial: false });
                continue;
            }
        };
        if partial {
            let message =
                format!("{}: An organization hides its repositories until you sign in there", session.login);
            job.log(Level::Warning, None, message.clone());
            failures.push(Failure { login: session.login.clone(), message, partial: true });
        }
        for repo in listed {
            let key = repo.full_name.to_lowercase();
            seen.insert(key.clone());
            if !repo.wanted(&session.login, &job.settings.include) {
                continue;
            }
            if job.settings.excluded(&repo.full_name) {
                if !plan.excluded.iter().any(|other| other.full_name == repo.full_name) {
                    plan.excluded.push(repo);
                }
                continue;
            }
            // When several accounts see a repository, its owner has the most complete view.
            let owned = repo.owner.login.eq_ignore_ascii_case(&session.login);
            if owned || !repos.contains_key(&key) {
                repos.insert(key, (session.login.clone(), repo));
            }
        }
    }
    if failures.iter().filter(|failure| !failure.partial).count() == job.sessions.len() {
        bail!("{}", failures.remove(0).message);
    }

    let total = repos.len();
    let repos: Vec<_> = repos.into_values().collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(total));
    job.progress("Looking for changes", 0, total);
    thread::scope(|scope| {
        for _ in 0..CHECKS_AT_ONCE.min(total) {
            scope.spawn(|| {
                while let Some((account, repo)) = repos.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if job.cancel.is_cancelled() {
                        break;
                    }
                    let planned = examine(job, previous, account, repo);
                    results.lock().unwrap_or_else(PoisonError::into_inner).push(planned);
                    let done = done.fetch_add(1, Ordering::Relaxed) + 1;
                    (job.events)(Event::Progress { text: "Looking for changes".into(), done, total });
                }
            });
        }
    });
    job.cancel.check()?;
    plan.repos = results.into_inner().unwrap_or_else(PoisonError::into_inner);

    for entry in previous.version.iter().flat_map(|version| &version.manifest.repositories) {
        let key = entry.name.to_lowercase();
        if repos.iter().any(|(_, repo)| repo.full_name.to_lowercase() == key)
            || job.settings.excluded(&entry.name)
        {
            continue;
        }
        let seen = seen.contains(&key);
        // Another account may see the repository without being the one that saves it.
        let failure =
            failures.iter().find(|failure| failure.login == entry.account && !(failure.partial && seen));
        if let Some(failure) = failure {
            plan.repos.push(carried(entry, State::Stale, Some(failure.message.clone())));
        } else if seen {
            // Left out by the settings.
        } else if job.settings.keep_deleted {
            plan.repos.push(carried(entry, State::Kept, None));
        }
    }
    plan.repos.sort_by_key(|repo| repo.name.to_lowercase());
    plan.excluded.sort_by_key(|repo| repo.full_name.to_lowercase());
    for repo in plan.repos.iter().filter(|repo| repo.state == State::Stale || repo.error.is_some()) {
        let level = if repo.state == State::Stale { Level::Error } else { Level::Warning };
        job.log(level, Some(&repo.name), repo.error.clone().unwrap_or_default());
    }
    let mut summary = vec![count(plan.repos.len(), "repository", "repositories")];
    for (state, word) in [
        (State::New, "new"),
        (State::Updated, "changed"),
        (State::Unchanged, "unchanged"),
        (State::Kept, "kept"),
    ] {
        match plan.count(state) {
            0 => {}
            number => summary.push(format!("{number} {word}")),
        }
    }
    job.log(Level::Info, None, summary.join(", "));
    Ok(plan)
}

/// An account whose repositories could not be listed, or not all of them.
struct Failure {
    login: String,
    message: String,
    partial: bool,
}

/// A repository that is not looked at on GitHub, only taken from the version before.
fn carried(entry: &Entry, state: State, error: Option<String>) -> Planned {
    Planned {
        name: entry.name.clone(),
        account: entry.account.clone(),
        state,
        content: entry.content,
        private: false,
        archived: false,
        fork: false,
        description: None,
        changes: Vec::new(),
        error,
        size_hint: entry.size,
        branches: entry.branches.clone(),
        chosen: None,
        url: String::new(),
        recipe: entry.recipe.clone(),
        head: entry.head.clone(),
        refs: entry.refs.clone(),
        wiki: None,
        issues_stamp: Some(entry.issues_stamp.clone()),
        releases_stamp: Some(entry.releases_stamp.clone()),
        releases: Value::Null,
        assets: Vec::new(),
    }
}

fn examine(job: &Job, previous: &Previous, account: &str, repo: &Repo) -> Planned {
    let content = job.settings.content_for(&repo.full_name);
    let mut planned = Planned {
        name: repo.full_name.clone(),
        account: account.into(),
        state: State::New,
        content,
        private: repo.private,
        archived: repo.archived,
        fork: repo.fork,
        description: repo.description.clone(),
        changes: Vec::new(),
        error: None,
        size_hint: repo.size * 1000,
        branches: Vec::new(),
        chosen: None,
        url: repo.clone_url.clone(),
        recipe: recipe(job.settings, content, job.settings.branches_for(&repo.full_name)),
        head: None,
        refs: Refs::new(),
        wiki: None,
        issues_stamp: Some(String::new()),
        releases_stamp: Some(String::new()),
        releases: Value::Null,
        assets: Vec::new(),
    };
    let old = previous.get(&repo.full_name).map(|(_, entry)| entry);
    if let Err(error) = look(job, account, repo, &mut planned) {
        planned.state = State::Stale;
        planned.error = Some(format!("{error:#}"));
        return planned;
    }
    let Some(old) = old else { return planned };
    let mut compare = |same: bool, words: &'static str| {
        if !same {
            planned.changes.push(words);
        }
    };
    compare(planned.refs == old.refs && planned.head == old.head, "code");
    compare(planned.issues_stamp.as_ref().is_none_or(|stamp| *stamp == old.issues_stamp), "issues");
    compare(planned.releases_stamp.as_ref().is_none_or(|stamp| *stamp == old.releases_stamp), "releases");
    if planned.recipe != old.recipe {
        let words = if old.recipe.ends_with(LFS_INCOMPLETE) { "Git LFS files" } else { "settings" };
        // Different settings explain every other difference.
        planned.changes = vec![words];
    }
    planned.state = if planned.changes.is_empty() { State::Unchanged } else { State::Updated };
    planned
}

fn look(job: &Job, account: &str, repo: &Repo, planned: &mut Planned) -> Result<()> {
    let include = &job.settings.include;
    let git = Git { token: job.token(account), cancel: job.cancel };
    let mut remote = git.remote(&repo.clone_url)?;
    // A new repository names a default branch before that branch exists.
    planned.head = remote.head.take().filter(|head| remote.refs.contains_key(head));
    planned.branches =
        remote.refs.keys().filter_map(|name| name.strip_prefix(BRANCH)).map(str::to_owned).collect();
    match planned.content {
        Content::Full => {
            remote.refs.retain(|name, _| history::wanted(name, include.pull_request_commits));
            choose_branches(job.settings.branches_for(&repo.full_name), &mut remote.refs, planned)?;
            planned.refs = remote.refs;
            if include.wikis && repo.has_wiki {
                match git.remote(&wiki_url(&repo.clone_url)) {
                    Ok(mut wiki) => {
                        wiki.refs.retain(|name, _| history::wanted(name, false));
                        planned.refs.extend(wiki_refs(wiki.refs.clone()));
                        planned.wiki = (!wiki.refs.is_empty()).then_some(wiki);
                    }
                    // Most repositories have the wiki switched on without a single page.
                    Err(error) if is_absent(&error) => {}
                    Err(error) => return Err(error.context("Cannot read the wiki")),
                }
            }
        }
        Content::Source => {
            remote.refs.retain(|name, _| Some(name) == planned.head.as_ref());
            planned.refs = remote.refs;
        }
    }
    let Some(token) = job.token(account) else { bail!("This account is not signed in") };
    let client = Client::new(token, job.cancel);
    if include.issues {
        let stamp = client.issues_stamp(&repo.full_name);
        planned.issues_stamp = planned.unless_missing(job, ISSUES, stamp)?;
    }
    if include.releases || include.release_files {
        let found = client.releases(&repo.full_name);
        planned.releases_stamp = planned.unless_missing(job, RELEASES, found)?.map(|(releases, assets)| {
            (planned.releases, planned.assets) = (releases, assets);
            sha256_bytes(planned.releases.to_string().as_bytes())
        });
    }
    Ok(())
}

/// Leaves only the branches the user asked for.
fn choose_branches(choice: &Branches, refs: &mut Refs, planned: &mut Planned) -> Result<()> {
    if *choice == Branches::All || planned.branches.is_empty() {
        return Ok(());
    }
    let head = planned.head.as_deref().and_then(|head| head.strip_prefix(BRANCH));
    refs.retain(|name, _| name.strip_prefix(BRANCH).is_none_or(|branch| choice.includes(branch, head)));
    let chosen: Vec<String> = refs.keys().filter(|name| name.starts_with(BRANCH)).cloned().collect();
    let Some(first) = chosen.first() else { bail!("None of the chosen branches exists any more") };
    // A copy without its default branch still needs one to start from.
    if !planned.head.as_ref().is_some_and(|head| chosen.contains(head)) {
        planned.head = Some(first.clone());
    }
    planned.chosen = Some(chosen);
    Ok(())
}

fn is_absent(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_lowercase();
    text.contains("not found") || text.contains("does not exist") || text.contains("does not appear to be")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recipe_only_mentions_what_matters() {
        let mut settings = Settings { max_file_mb: 50, ..Settings::default() };
        let all = Branches::All;
        assert_eq!(recipe(&settings, Content::Full, &all), "full lfs issues releases wiki pull-requests");
        let source = "source lfs issues releases no-build-output max-50mb";
        assert_eq!(recipe(&settings, Content::Source, &all), source);
        assert_eq!(recipe(&settings, Content::Source, &Branches::Default), source);
        let only = Branches::Only(vec!["b".into(), "a".into()]);
        assert!(recipe(&settings, Content::Full, &only).ends_with("branches:a,b"));
        settings.include.release_files = true;
        assert!(recipe(&settings, Content::Full, &all).ends_with("max-50mb"));
    }

    #[test]
    fn the_wiki_sits_next_to_the_repository() {
        assert_eq!(wiki_url("https://github.com/a/b.git"), "https://github.com/a/b.wiki.git");
    }
}
