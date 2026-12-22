//! GitHub accounts that belong to gitup alone.
//!
//! Tokens go into the desktop keyring under gitup's own name, or into a private file when there is
//! no keyring. Git, the GitHub CLI and everything else on the computer never see them.

use std::{collections::HashMap, fs, io, path::PathBuf};

use anyhow::{Context, Result, bail};
use secret_service::{EncryptionType, blocking::SecretService};
use serde::{Deserialize, Serialize};

use crate::{backup::Session, github::Client, paths, util, util::Cancel};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Storage {
    Keyring,
    File,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Whether backups include this account.
    pub enabled: bool,
    pub storage: Storage,
    /// A token can be too weak for private repositories, which would then be missing without a word.
    #[serde(default = "yes")]
    pub sees_private: bool,
}

fn yes() -> bool {
    true
}

fn list_path() -> PathBuf {
    paths::data_dir().join("accounts.json")
}

fn token_path(login: &str) -> Result<PathBuf> {
    if login.is_empty() || !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("{login:?} is not a GitHub account name");
    }
    Ok(paths::data_dir().join("tokens").join(login))
}

pub fn load() -> Result<Vec<Account>> {
    let path = list_path();
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("{} is damaged", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("Cannot read {}", path.display())),
    }
}

fn save(accounts: &[Account]) -> Result<()> {
    util::write_atomic(&list_path(), &serde_json::to_vec_pretty(accounts)?, 0o600)
}

/// Checks a token with GitHub and remembers it. Talks to the network and maybe the keyring.
pub fn add(token: &str) -> Result<Account> {
    let token = token.trim();
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("This does not look like a GitHub token");
    }
    let user = Client::new(token, &Cancel::default()).user()?;
    let path = token_path(&user.login)?;
    let storage = match keyring::store(&user.login, token) {
        Ok(()) => {
            let _ = fs::remove_file(&path);
            Storage::Keyring
        }
        Err(_) => {
            util::write_atomic(&path, token.as_bytes(), 0o600)?;
            Storage::File
        }
    };
    let account = Account {
        login: user.login,
        name: user.name,
        enabled: true,
        storage,
        sees_private: user.sees_private,
    };
    let mut accounts = load()?;
    match accounts.iter_mut().find(|known| known.login.eq_ignore_ascii_case(&account.login)) {
        Some(known) => *known = account.clone(),
        None => accounts.push(account.clone()),
    }
    save(&accounts)?;
    Ok(account)
}

pub fn remove(login: &str) -> Result<()> {
    let mut accounts = load()?;
    accounts.retain(|account| account.login != login);
    save(&accounts)?;
    let _ = keyring::delete(login);
    match fs::remove_file(token_path(login)?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).context("Cannot delete the token")
        }
        _ => Ok(()),
    }
}

pub fn set_enabled(login: &str, enabled: bool) -> Result<()> {
    let mut accounts = load()?;
    if let Some(account) = accounts.iter_mut().find(|account| account.login == login) {
        account.enabled = enabled;
    }
    save(&accounts)
}

/// Whether reading a login would make the desktop ask for the keyring password.
pub fn keyring_is_locked() -> bool {
    keyring::is_locked().unwrap_or(false)
}

/// What to tell the user about a login that cannot do everything.
pub fn shortcoming(account: &Account) -> Option<&'static str> {
    (!account.sees_private).then_some(
        "This login cannot see private repositories. Sign in with the browser, or use a token with the scope repo",
    )
}

/// Everything a job needs to act for the enabled accounts.
pub fn sessions() -> Result<Vec<Session>> {
    let accounts = load()?;
    if accounts.is_empty() {
        bail!("Sign in to GitHub first");
    }
    let enabled: Vec<_> = accounts.into_iter().filter(|account| account.enabled).collect();
    if enabled.is_empty() {
        bail!("Every account is switched off");
    }
    enabled
        .into_iter()
        .map(|account| {
            let token = match account.storage {
                Storage::Keyring => keyring::read(&account.login),
                Storage::File => fs::read_to_string(token_path(&account.login)?).map_err(Into::into),
            }
            .with_context(|| format!("Cannot read the login of {}. Sign in again", account.login))?;
            Ok(Session { login: account.login, token })
        })
        .collect()
}

mod keyring {
    use super::{Context, EncryptionType, HashMap, Result, SecretService};

    fn attributes(login: &str) -> HashMap<&str, &str> {
        HashMap::from([("application", "gitup"), ("account", login)])
    }

    pub fn is_locked() -> Result<bool> {
        let service = SecretService::connect(EncryptionType::Plain)?;
        Ok(service.get_default_collection()?.is_locked()?)
    }

    pub fn store(login: &str, token: &str) -> Result<()> {
        let service = SecretService::connect(EncryptionType::Dh)?;
        let collection = service.get_default_collection()?;
        collection.ensure_unlocked().or_else(|_| collection.unlock())?;
        let label = format!("gitup: GitHub account {login}");
        collection.create_item(&label, attributes(login), token.as_bytes(), true, "text/plain")?;
        Ok(())
    }

    pub fn read(login: &str) -> Result<String> {
        let service = SecretService::connect(EncryptionType::Dh)?;
        let found = service.search_items(attributes(login))?;
        let item = match (found.unlocked.first(), found.locked.first()) {
            (Some(item), _) => item,
            (None, Some(item)) => {
                item.unlock()?;
                item
            }
            (None, None) => return Err(anyhow::anyhow!("The keyring has no entry for it")),
        };
        String::from_utf8(item.get_secret()?).context("The keyring entry is damaged")
    }

    pub fn delete(login: &str) -> Result<()> {
        let service = SecretService::connect(EncryptionType::Dh)?;
        let found = service.search_items(attributes(login))?;
        for item in found.unlocked.iter().chain(&found.locked) {
            item.delete()?;
        }
        Ok(())
    }
}
