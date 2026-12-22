//! The small part of the GitHub REST API that a backup needs.

use std::{
    collections::HashMap,
    io::{self, Read},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::{
    Agent, Body,
    http::Response,
    tls::{RootCerts, TlsConfig},
};

use crate::{config::Include, util::Cancel};

const PAGE: usize = 100;

pub struct Client {
    agent: Agent,
    base: String,
    token: String,
    cancel: Cancel,
}

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Whether the login was given access to private repositories.
    #[serde(skip)]
    pub sees_private: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Repo {
    pub name: String,
    pub full_name: String,
    pub clone_url: String,
    pub owner: Owner,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub has_wiki: bool,
    /// Kilobytes, as GitHub counts them. This includes the history.
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Owner {
    pub login: String,
    #[serde(rename = "type", default)]
    pub kind: String,
}

impl Repo {
    pub fn wanted(&self, login: &str, include: &Include) -> bool {
        let by_owner = if self.owner.login.eq_ignore_ascii_case(login) {
            include.owned
        } else if self.owner.kind == "Organization" {
            include.organizations
        } else {
            include.collaborations
        };
        by_owner && (include.forks || !self.fork) && (include.archived || !self.archived)
    }

    /// Names become directories, so anything that is not a plain `owner/name` is refused.
    fn is_safe(&self) -> bool {
        let safe = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        // `.github` is a legitimate repository name, unlike `.` and `..`.
        let name_ok = safe(self.name.trim_start_matches('.')) && !self.name.starts_with("..");
        self.full_name
            .split_once('/')
            .is_some_and(|(owner, name)| safe(owner) && name == self.name && name_ok)
    }
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub id: u64,
    /// Several drafts can have the same tag, but not the same number.
    pub release: u64,
    pub name: String,
    pub size: u64,
    pub tag: String,
    pub sha256: Option<String>,
    pub url: String,
}

impl Client {
    pub fn new(token: &str, cancel: &Cancel) -> Self {
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent(concat!("gitup/", env!("CARGO_PKG_VERSION")))
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build()
            .into();
        let base = std::env::var("GITUP_API_URL").unwrap_or_else(|_| "https://api.github.com".into());
        Self { agent, base, token: token.to_owned(), cancel: cancel.clone() }
    }

    fn send(&self, url: &str, accept: &str) -> Result<Response<Body>> {
        let (agent, url, accept) = (self.agent.clone(), url.to_owned(), accept.to_owned());
        let token = format!("Bearer {}", self.token);
        self.request(move || {
            agent
                .get(&url)
                .header("Authorization", &token)
                .header("Accept", &accept)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .call()
        })
    }

    fn request(
        &self,
        call: impl Fn() -> std::result::Result<Response<Body>, ureq::Error> + Clone + Send + 'static,
    ) -> Result<Response<Body>> {
        let mut attempt = 0;
        loop {
            self.cancel.check()?;
            attempt += 1;
            match patiently(&self.cancel, call.clone())? {
                Ok(response) if response.status().is_server_error() && attempt < 4 => {}
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => return Err(self.refusal(response)),
                Err(_) if attempt < 4 => {}
                Err(error) => return Err(error).context("Cannot reach GitHub"),
            }
            thread::sleep(Duration::from_millis(400 << attempt));
        }
    }

    fn refusal(&self, mut response: Response<Body>) -> anyhow::Error {
        let header = |name: &str| {
            response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
        };
        let status = response.status().as_u16();
        let exhausted = header("x-ratelimit-remaining").as_deref() == Some("0");
        if status == 429 || (status == 403 && (exhausted || header("retry-after").is_some())) {
            let minutes = header("x-ratelimit-reset")
                .and_then(|value| value.parse::<i64>().ok())
                .map(|reset| ((reset - jiff::Timestamp::now().as_second()).max(0) + 59) / 60);
            return match minutes {
                Some(minutes) => {
                    anyhow::anyhow!("GitHub's hourly limit is used up. Try again in {minutes} min")
                }
                None => anyhow::anyhow!("GitHub asks to slow down. Try again in a few minutes"),
            };
        }
        if status == 401 {
            return anyhow::anyhow!("GitHub refused the login. Sign in to this account again");
        }
        let message = response
            .body_mut()
            .read_json::<Value>()
            .ok()
            .and_then(|body| body["message"].as_str().map(str::to_owned))
            .unwrap_or_default();
        anyhow::Error::new(Status { code: status, message })
    }

    fn json<T: DeserializeOwned>(&self, response: Response<Body>) -> Result<T> {
        let mut text = Vec::new();
        Patient::new(response.into_body().into_reader(), &self.cancel).read_to_end(&mut text)?;
        Ok(serde_json::from_slice(&text)?)
    }

    fn all(&self, path: &str) -> Result<Vec<Value>> {
        Ok(self.listing(path)?.0)
    }

    /// Every page of a list, and whether GitHub admits that something is missing from it.
    fn listing(&self, path: &str) -> Result<(Vec<Value>, bool)> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let mut items = Vec::new();
        let mut partial = false;
        for page in 1.. {
            let url = format!("{}{path}{separator}per_page={PAGE}&page={page}", self.base);
            let response = self.send(&url, "application/vnd.github+json")?;
            let header = |name: &str| {
                response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
            };
            partial |= header("x-github-sso").is_some_and(|text| text.starts_with("partial-results"));
            let more = header("link").map(|text| text.contains("rel=\"next\""));
            let batch: Vec<Value> = self
                .json(response)
                .with_context(|| format!("GitHub sent an unexpected answer for {path}"))?;
            let more = more.unwrap_or(batch.len() == PAGE);
            items.extend(batch);
            if !more {
                break;
            }
        }
        Ok((items, partial))
    }

    /// Asks for many things at once, where the ordinary API would need a request for each.
    fn graphql(&self, query: &str, variables: &Value) -> Result<Value> {
        let body = json!({ "query": query, "variables": variables });
        let url = format!("{}/graphql", self.base);
        let (agent, token) = (self.agent.clone(), format!("Bearer {}", self.token));
        let response =
            self.request(move || agent.post(&url).header("Authorization", &token).send_json(&body))?;
        let mut answer: Value = self.json(response).context("GitHub sent an unexpected answer")?;
        if let Some(message) = answer["errors"][0]["message"].as_str() {
            bail!("GitHub answered: {message}");
        }
        Ok(answer["data"].take())
    }

    pub fn user(&self) -> Result<User> {
        let response = self.send(&format!("{}/user", self.base), "application/vnd.github+json")?;
        // Only classic tokens and browser logins name their permissions.
        let scopes = response.headers().get("x-oauth-scopes").and_then(|value| value.to_str().ok());
        let sees_private = scopes.is_none_or(|scopes| scopes.split(',').any(|scope| scope.trim() == "repo"));
        let mut user: User = self.json(response).context("GitHub sent an unexpected answer")?;
        user.sees_private = sees_private;
        Ok(user)
    }

    /// Every repository the account can see. Filtering happens later, so that a repository the
    /// user left out can be told apart from one that was deleted.
    pub fn repos(&self) -> Result<(Vec<Repo>, bool)> {
        let (items, partial) =
            self.listing("/user/repos?sort=full_name&affiliation=owner,collaborator,organization_member")?;
        let mut repos = Vec::new();
        for item in items {
            let repo: Repo = serde_json::from_value(item).context("GitHub sent an unexpected repository")?;
            if !repo.is_safe() {
                bail!("GitHub sent an unusable repository name: {:?}", repo.full_name);
            }
            repos.push(repo);
        }
        Ok((repos, partial))
    }

    /// Changes whenever an issue or pull request is created, edited or commented on.
    pub fn issues_stamp(&self, repo: &str) -> Result<String> {
        let path = format!("/repos/{repo}/issues?state=all&sort=updated&direction=desc&per_page=1");
        let response = match self.send(&format!("{}{path}", self.base), "application/vnd.github+json") {
            Ok(response) => response,
            Err(error) if is_missing(&error) => return Ok("disabled".into()),
            Err(error) => return Err(error),
        };
        // With one item per page, the number of the last page is the number of issues.
        let total = response
            .headers()
            .get("link")
            .and_then(|value| value.to_str().ok())
            .and_then(last_page)
            .unwrap_or_default();
        let items: Vec<Value> = self.json(response).context("GitHub sent unexpected issues")?;
        let updated = items.first().and_then(|item| item["updated_at"].as_str()).unwrap_or("none");
        Ok(format!("{updated}/{total}"))
    }

    /// Issues and pull requests together with their comments, reduced to what a person wrote.
    pub fn issues(&self, repo: &str) -> Result<Value> {
        let issues = match self.all(&format!("/repos/{repo}/issues?state=all&direction=asc")) {
            Ok(items) => items,
            Err(error) if is_missing(&error) => return Ok(json!([])),
            Err(error) => return Err(error),
        };
        if issues.is_empty() {
            return Ok(json!([]));
        }
        let comments = self.all(&format!("/repos/{repo}/issues/comments?direction=asc"))?;
        let has_pulls = issues.iter().any(|issue| issue.get("pull_request").is_some());
        let (pulls, reviews) = if has_pulls {
            (
                self.all(&format!("/repos/{repo}/pulls?state=all&direction=asc"))?,
                self.all(&format!("/repos/{repo}/pulls/comments?direction=asc"))?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let verdicts = if has_pulls { self.reviews(repo)? } else { Comments::new() };
        let comments = by_number(&comments, "issue_url");
        let reviews = by_number(&reviews, "pull_request_url");
        let pulls = pulls.iter().filter_map(|pull| Some((pull["number"].as_u64()?, pull))).collect();
        Ok(Value::Array(
            issues.iter().map(|issue| slim_issue(issue, &comments, &pulls, &reviews, &verdicts)).collect(),
        ))
    }

    /// Approvals, requested changes and the words that came with them.
    fn reviews(&self, repo: &str) -> Result<Comments> {
        const QUERY: &str = "query($owner: String!, $name: String!, $after: String) {
            repository(owner: $owner, name: $name) {
                pullRequests(first: 50, after: $after) {
                    pageInfo { hasNextPage endCursor }
                    nodes { number reviews(first: 30) {
                        totalCount
                        nodes { user: author { login } state body submitted_at: submittedAt }
                    } }
                }
            }
        }";
        let (owner, name) = repo.split_once('/').context("Unexpected repository name")?;
        let mut found = Comments::new();
        let mut after = Value::Null;
        loop {
            let data = self.graphql(QUERY, &json!({ "owner": owner, "name": name, "after": after }))?;
            let page = &data["repository"]["pullRequests"];
            for pull in page["nodes"].as_array().context("GitHub sent unexpected pull requests")? {
                let number = pull["number"].as_u64().context("GitHub sent unexpected pull requests")?;
                let nodes = pull["reviews"]["nodes"].as_array().cloned().unwrap_or_default();
                let complete = pull["reviews"]["totalCount"].as_u64() <= Some(nodes.len() as u64);
                let reviews = if complete {
                    nodes
                } else {
                    self.all(&format!("/repos/{repo}/pulls/{number}/reviews"))?
                };
                let reviews: Vec<_> = reviews.iter().filter_map(slim_review).collect();
                if !reviews.is_empty() {
                    found.insert(number, reviews);
                }
            }
            if page["pageInfo"]["hasNextPage"] != true {
                return Ok(found);
            }
            after = page["pageInfo"]["endCursor"].clone();
        }
    }

    pub fn releases(&self, repo: &str) -> Result<(Value, Vec<Asset>)> {
        let releases = match self.all(&format!("/repos/{repo}/releases")) {
            Ok(items) => items,
            Err(error) if is_missing(&error) => Vec::new(),
            Err(error) => return Err(error),
        };
        let assets = releases
            .iter()
            .flat_map(|release| {
                let tag = release["tag_name"].as_str().unwrap_or_default().to_owned();
                let release_id = release["id"].as_u64().unwrap_or_default();
                // Uploads that were broken off stay in the list, but have no content.
                let is_there =
                    |asset: &&Value| asset["state"].as_str().is_none_or(|state| state == "uploaded");
                release["assets"].as_array().into_iter().flatten().filter(is_there).filter_map(move |asset| {
                    let id = asset["id"].as_u64()?;
                    Some(Asset {
                        id,
                        release: release_id,
                        name: asset["name"].as_str()?.to_owned(),
                        size: asset["size"].as_u64()?,
                        tag: tag.clone(),
                        sha256: asset["digest"]
                            .as_str()
                            .and_then(|digest| digest.strip_prefix("sha256:"))
                            .map(str::to_owned),
                        url: format!("{}/repos/{repo}/releases/assets/{id}", self.base),
                    })
                })
            })
            .collect();
        Ok((Value::Array(releases.iter().map(slim_release).collect()), assets))
    }

    pub fn download(&self, asset: &Asset) -> Result<impl Read + use<>> {
        let response = self.send(&asset.url, "application/octet-stream")?;
        Ok(Patient::new(response.into_body().into_reader(), &self.cancel))
    }
}

/// How long a connection may be silent.
const SILENCE: Duration = Duration::from_secs(60);

/// Runs something that may block on a thread of its own, so that it can be given up at any time.
fn patiently<T: Send + 'static>(cancel: &Cancel, work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(work()));
    loop {
        cancel.check()?;
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return Ok(result),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("The connection to GitHub failed"),
        }
    }
}

/// Reads an answer without ever getting stuck, for example after the network has changed.
pub struct Patient {
    parts: mpsc::Receiver<io::Result<Vec<u8>>>,
    part: io::Cursor<Vec<u8>>,
    cancel: Cancel,
}

impl Patient {
    fn new(mut from: impl Read + Send + 'static, cancel: &Cancel) -> Self {
        let (sender, parts) = mpsc::sync_channel(4);
        thread::spawn(move || {
            loop {
                let mut part = vec![0; 1 << 16];
                let result = from.read(&mut part).map(|size| {
                    part.truncate(size);
                    part
                });
                let last = !matches!(&result, Ok(part) if !part.is_empty());
                if sender.send(result).is_err() || last {
                    break;
                }
            }
        });
        Self { parts, part: io::Cursor::default(), cancel: cancel.clone() }
    }
}

impl Read for Patient {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = Instant::now();
        loop {
            let size = self.part.read(buffer)?;
            if size > 0 || buffer.is_empty() {
                return Ok(size);
            }
            match self.parts.recv_timeout(Duration::from_millis(100)) {
                Ok(part) => {
                    self.part = io::Cursor::new(part?);
                    if self.part.get_ref().is_empty() {
                        return Ok(0);
                    }
                }
                // The end was already read.
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Err(RecvTimeoutError::Timeout) if self.cancel.is_cancelled() => {
                    return Err(io::Error::other("Cancelled"));
                }
                Err(RecvTimeoutError::Timeout) if start.elapsed() > SILENCE => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "GitHub has stopped answering"));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

/// Kept inside errors so that callers can tell "not there" from "not working".
#[derive(Debug)]
struct Status {
    code: u16,
    message: String,
}

impl std::fmt::Display for Status {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "GitHub answered {}: {}", self.code, self.message)
    }
}

impl std::error::Error for Status {}

/// GitHub answers 404 or 410 when a repository has issues turned off.
fn is_missing(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Status>().is_some_and(|status| matches!(status.code, 404 | 410))
}

fn last_page(link: &str) -> Option<u64> {
    let url = link.split(',').find(|part| part.contains("rel=\"last\""))?;
    let after = url.rsplit_once("&page=").or_else(|| url.rsplit_once("?page="))?.1;
    after.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn slim_comment(comment: &Value) -> Value {
    let mut slim = json!({
        "author": comment["user"]["login"],
        "created_at": comment["created_at"],
        "body": comment["body"],
    });
    if let Some(path) = comment.get("path") {
        slim["file"] = path.clone();
        slim["line"] =
            comment.get("line").filter(|line| !line.is_null()).unwrap_or(&comment["original_line"]).clone();
    }
    slim
}

/// GitHub wraps plain comments on code into an empty review, which says nothing by itself.
fn slim_review(review: &Value) -> Option<Value> {
    let body = review["body"].as_str().unwrap_or_default();
    (review["state"] != "COMMENTED" || !body.is_empty()).then(|| {
        json!({
            "author": review["user"]["login"],
            "state": review["state"],
            "submitted_at": review["submitted_at"],
            "body": body,
        })
    })
}

type Comments = HashMap<u64, Vec<Value>>;

/// Groups comments by the issue number at the end of their `field` URL.
fn by_number(comments: &[Value], field: &str) -> Comments {
    let mut groups = Comments::new();
    for comment in comments {
        let number = comment[field].as_str().and_then(|url| url.rsplit('/').next()?.parse().ok());
        if let Some(number) = number {
            groups.entry(number).or_default().push(slim_comment(comment));
        }
    }
    groups
}

fn slim_issue(
    issue: &Value,
    comments: &Comments,
    pulls: &HashMap<u64, &Value>,
    reviews: &Comments,
    verdicts: &Comments,
) -> Value {
    let number = issue["number"].as_u64().unwrap_or_default();
    let labels = issue["labels"].as_array().into_iter().flatten().map(|label| label["name"].clone());
    let mut slim = json!({
        "number": number,
        "title": issue["title"],
        "state": issue["state"],
        "author": issue["user"]["login"],
        "labels": labels.collect::<Vec<_>>(),
        "created_at": issue["created_at"],
        "updated_at": issue["updated_at"],
        "closed_at": issue["closed_at"],
        "body": issue["body"],
        "comments": comments.get(&number).cloned().unwrap_or_default(),
    });
    if let Some(pull) = pulls.get(&number) {
        slim["pull_request"] = json!({
            "from": pull["head"]["label"],
            "into": pull["base"]["ref"],
            "commit": pull["head"]["sha"],
            "draft": pull["draft"],
            "merged_at": pull["merged_at"],
            "reviews": verdicts.get(&number).cloned().unwrap_or_default(),
            "review_comments": reviews.get(&number).cloned().unwrap_or_default(),
        });
    }
    slim
}

/// Leaves out download counters, which would make every release look changed.
fn slim_release(release: &Value) -> Value {
    let files = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|asset| json!({ "name": asset["name"], "size": asset["size"], "digest": asset["digest"] }));
    json!({
        "tag": release["tag_name"],
        "name": release["name"],
        "body": release["body"],
        "draft": release["draft"],
        "prerelease": release["prerelease"],
        "created_at": release["created_at"],
        "published_at": release["published_at"],
        "author": release["author"]["login"],
        "files": files.collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(full_name: &str) -> Repo {
        let name = full_name.split_once('/').map_or("", |(_, name)| name);
        serde_json::from_value(
            json!({ "name": name, "full_name": full_name, "clone_url": "", "owner": { "login": "me" } }),
        )
        .unwrap()
    }

    #[test]
    fn unsafe_names_are_refused() {
        for good in ["me/app", "me/.github", "me/a.b_c-1"] {
            assert!(repo(good).is_safe(), "{good}");
        }
        for bad in ["me/..", "me/.", "../app", "me/a/b", "/app", "me/", "me/a b"] {
            assert!(!repo(bad).is_safe(), "{bad}");
        }
    }

    #[test]
    fn the_last_page_is_found() {
        let link = "<https://x/issues?per_page=1&page=2>; rel=\"next\", <https://x/issues?per_page=1&page=37>; rel=\"last\"";
        assert_eq!(last_page(link), Some(37));
    }

    #[test]
    fn comments_are_attached_to_their_issue() {
        let issue = json!({ "number": 7, "title": "T", "labels": [{ "name": "bug" }] });
        let comments = [
            json!({ "issue_url": "https://x/issues/7", "body": "yes" }),
            json!({ "issue_url": "https://x/issues/17", "body": "no" }),
        ];
        let slim = slim_issue(
            &issue,
            &by_number(&comments, "issue_url"),
            &HashMap::new(),
            &Comments::new(),
            &Comments::new(),
        );
        assert_eq!(slim["comments"].as_array().unwrap().len(), 1);
        assert_eq!(slim["labels"][0], "bug");
    }
}
