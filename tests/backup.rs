//! Runs the real program against a small stand-in for GitHub and real Git repositories.

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
};

use serde_json::{Value, json};

type Answers = Arc<Mutex<HashMap<String, Vec<u8>>>>;

struct World {
    root: PathBuf,
    api: String,
    answers: Answers,
    repos: Vec<Value>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn serve(listener: TcpListener, answers: Answers) {
    for stream in listener.incoming() {
        let (mut stream, answers) = (stream.unwrap(), Arc::clone(&answers));
        thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut line = String::new();
            let mut authorized = false;
            let mut length = 0;
            while reader.read_line(&mut line).unwrap() > 2 {
                authorized |= line.trim().eq_ignore_ascii_case("authorization: Bearer test-token");
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let path = request.split(' ').nth(1).unwrap().split('?').next().unwrap();
            let body = answers.lock().unwrap().get(path).cloned();
            let scopes = answers.lock().unwrap().get("scopes").cloned();
            let scopes = scopes.map_or(String::new(), |value| {
                format!("X-OAuth-Scopes: {}\r\n", String::from_utf8(value).unwrap())
            });
            let (status, body) = match body {
                _ if !authorized => ("401 Unauthorized", b"{}".to_vec()),
                Some(body) => ("200 OK", body),
                // Issues and releases of repositories a test does not care about.
                None if path.starts_with("/repos/") => ("200 OK", b"[]".to_vec()),
                None => ("404 Not Found", b"{}".to_vec()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\n{scopes}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
        });
    }
}

impl World {
    fn new() -> Self {
        Self::at(&std::env::temp_dir())
    }

    fn at(base: &Path) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = base.join(format!("gitup-test-{}-{number}", std::process::id()));
        fs::create_dir_all(root.join("home")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let answers = Answers::default();
        thread::spawn({
            let answers = Arc::clone(&answers);
            move || serve(listener, answers)
        });
        let world = Self { root, api, answers, repos: Vec::new() };
        world.answer("/user", &json!({ "login": "me", "name": "Me" }));
        world.settings("");
        let mut login =
            world.command(&["login", "--token"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        login.stdin.take().unwrap().write_all(b"test-token\n").unwrap();
        assert!(login.wait().unwrap().success());
        world
    }

    fn answer(&self, path: &str, value: &Value) {
        self.answers.lock().unwrap().insert(path.into(), value.to_string().into_bytes());
    }

    fn settings(&self, more: &str) {
        let folder = self.root.join("home/.config/gitup");
        fs::create_dir_all(&folder).unwrap();
        let text = format!("destination = {:?}\n{more}", self.destination().display().to_string());
        fs::write(folder.join("config.toml"), text).unwrap();
    }

    fn destination(&self) -> PathBuf {
        self.root.join("backups")
    }

    fn command(&self, args: &[&str]) -> Command {
        let home = self.root.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_gitup"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .env("GITUP_API_URL", &self.api)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "gitup {args:?} failed:\n{errors}");
        errors + &String::from_utf8_lossy(&output.stdout)
    }

    fn origin(&self, name: &str) -> PathBuf {
        self.root.join("origin").join(name)
    }

    fn git(&self, name: &str, args: &[&str]) -> String {
        git(&self.origin(name), args)
    }

    fn commit(&self, name: &str, file: &str, content: &[u8]) {
        let path = self.origin(name).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        self.git(name, &["add", "-A"]);
        self.git(name, &["commit", "-qm", file]);
    }

    fn add_repo(&mut self, name: &str) {
        let origin = self.origin(name);
        fs::create_dir_all(&origin).unwrap();
        self.git(name, &["init", "-q", "-b", "main"]);
        self.commit(name, "README.md", name.as_bytes());
        self.repos.push(json!({
            "name": name,
            "full_name": format!("me/{name}"),
            "clone_url": format!("file://{}", origin.display()),
            "owner": { "login": "me", "type": "User" },
            "size": 1,
        }));
        self.publish();
    }

    fn publish(&self) {
        self.answer("/user/repos", &Value::Array(self.repos.clone()));
    }

    fn versions(&self) -> Vec<PathBuf> {
        let mut found: Vec<_> = fs::read_dir(self.destination())
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        found.retain(|path: &PathBuf| !path.ends_with(".gitup"));
        found.sort();
        found
    }

    fn manifest(&self) -> Value {
        let latest = self.versions().pop().unwrap();
        serde_json::from_slice(&fs::read(latest.join("manifest.json")).unwrap()).unwrap()
    }

    fn state(&self, name: &str) -> String {
        entry(&self.manifest(), name)["state"].as_str().unwrap().to_owned()
    }

    fn restored(&self, name: &str) -> PathBuf {
        let target = self.root.join(format!("restored-{}", self.versions().len()));
        self.ok(&["restore", &format!("me/{name}"), target.to_str().unwrap()]);
        target.join(name)
    }
}

fn entry(manifest: &Value, name: &str) -> Value {
    let full = format!("me/{name}");
    manifest["repositories"].as_array().unwrap().iter().find(|entry| entry["name"] == *full).unwrap().clone()
}

fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_CONFIG_COUNT")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn files_below(path: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.is_symlink() { found.extend(files_below(&path)) } else { found.push(path) }
    }
    found
}

#[test]
fn only_changes_create_versions_and_the_rest_is_shared() {
    let mut world = World::new();
    world.add_repo("app");
    world.add_repo("lib");
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), 1);
    assert_eq!(world.state("app"), "new");

    assert!(world.ok(&["backup"]).contains("Nothing has changed"));
    assert_eq!(world.versions().len(), 1);

    world.commit("app", "src/main.rs", b"fn main() {}");
    world.git("app", &["branch", "feature"]);
    world.git("app", &["tag", "v1"]);
    assert!(world.ok(&["check"]).contains("updated    me/app  code"));
    world.ok(&["backup"]);
    assert_eq!((world.state("app"), world.state("lib")), ("updated".into(), "unchanged".into()));

    let versions = world.versions();
    for file in files_below(&versions[0].join("me/lib")) {
        let twin = versions[1].join(file.strip_prefix(&versions[0]).unwrap());
        assert_eq!(
            fs::metadata(&file).unwrap().ino(),
            fs::metadata(twin).unwrap().ino(),
            "{}",
            file.display()
        );
    }
    world.ok(&["verify", "1"]);
    world.ok(&["verify", "2"]);

    let copy = world.restored("app");
    assert_eq!(fs::read_to_string(copy.join("src/main.rs")).unwrap(), "fn main() {}");
    assert_eq!(git(&copy, &["rev-parse", "main", "feature", "v1"]).lines().count(), 3);
    assert_eq!(git(&copy, &["status", "--porcelain"]), "");
    assert_eq!(git(&copy, &["log", "--oneline"]).lines().count(), 2);
}

#[test]
fn old_versions_are_removed_without_harming_newer_ones() {
    let mut world = World::new();
    world.add_repo("app");
    world.add_repo("quiet");
    world.settings("keep_versions = 2");
    for number in 0..4 {
        world.commit("app", "count", number.to_string().as_bytes());
        world.ok(&["backup"]);
    }
    let names: Vec<_> =
        world.versions().iter().map(|v| v.file_name().unwrap().to_string_lossy()[..5].to_owned()).collect();
    assert_eq!(names, ["v0003", "v0004"]);
    world.ok(&["verify", "3"]);
    world.ok(&["verify", "4"]);
    assert_eq!(entry(&world.manifest(), "quiet")["since"], 1);
    assert!(world.restored("quiet").join("README.md").exists());
}

#[test]
fn foreign_folders_are_never_touched() {
    let mut world = World::new();
    world.add_repo("app");
    world.settings("keep_versions = 1");
    let photos = world.destination().join("photos");
    let lookalike = world.destination().join("v0000_2020-01-01");
    for folder in [&photos, &lookalike] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("keep"), "me").unwrap();
    }
    world.ok(&["backup"]);
    world.commit("app", "a", b"a");
    world.ok(&["backup"]);
    assert!(photos.join("keep").exists() && lookalike.join("keep").exists());
}

#[test]
fn broken_and_deleted_repositories_keep_their_last_copy() {
    let mut world = World::new();
    for name in ["app", "broken", "gone"] {
        world.add_repo(name);
    }
    world.ok(&["backup"]);

    fs::rename(world.origin("broken"), world.root.join("moved")).unwrap();
    world.repos.retain(|repo| repo["name"] != "gone");
    world.publish();
    world.commit("app", "new", b"new");
    let output = world.run(&["backup"]);
    assert!(!output.status.success(), "a failure has to be visible to scripts");
    assert_eq!(world.state("app"), "updated");
    assert_eq!(world.state("broken"), "stale");
    assert_eq!(world.state("gone"), "kept");
    assert!(entry(&world.manifest(), "broken")["error"].is_string());
    world.ok(&["verify"]);
    assert!(world.restored("gone").join("README.md").exists());

    // Leaving a repository out on purpose is different from losing it.
    world.settings("[repos.\"me/gone\"]\nexclude = true\n[repos.\"me/broken\"]\nexclude = true");
    world.commit("app", "newer", b"newer");
    world.ok(&["backup"]);
    assert_eq!(world.manifest()["repositories"].as_array().unwrap().len(), 1);
}

#[test]
fn every_layout_can_follow_every_other() {
    let mut world = World::new();
    world.add_repo("app");
    world.add_repo("lib");
    world.settings("keep_versions = 0");
    for layout in ["folder", "zip", "single", "single", "folder", "single", "zip", "zip", "folder"] {
        world.settings(&format!("keep_versions = 0\nlayout = \"{layout}\""));
        world.commit("app", "layout", format!("{layout}{}", world.versions().len()).as_bytes());
        world.ok(&["backup"]);
        world.ok(&["verify"]);
        let latest = world.versions().pop().unwrap();
        let expected = match layout {
            "folder" => "me/lib/repository.git/HEAD",
            "zip" => "me/lib.zip",
            _ => "repositories.zip",
        };
        assert!(latest.join(expected).is_file(), "{layout}");
        assert_eq!(world.state("lib"), if world.versions().len() == 1 { "new" } else { "unchanged" });
        for name in ["app", "lib"] {
            let copy = world.restored(name);
            assert_eq!(
                git(&copy, &["rev-parse", "HEAD"]),
                world.git(name, &["rev-parse", "HEAD"]),
                "{layout}"
            );
            fs::remove_dir_all(copy).unwrap();
        }
    }
    // Changing only the layout is a reason for a new version too.
    let before = world.versions().len();
    world.settings("keep_versions = 0\nlayout = \"zip\"");
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), before + 1);
}

#[test]
fn source_copies_leave_out_history_and_build_output() {
    let mut world = World::new();
    world.add_repo("app");
    world.commit("app", "app/release/app.apk", &[7; 5000]);
    world.commit("app", "big.bin", &[1; 1_200_000]);
    fs::write(world.origin("app").join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(world.origin("app").join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("README.md", world.origin("app").join("link")).unwrap();
    world.git("app", &["add", "-A"]);
    world.git("app", &["commit", "-qm", "more"]);
    world.settings("content = \"source\"\nmax_file_mb = 1");
    world.ok(&["backup"]);

    let source = world.versions()[0].join("me/app/source");
    assert_eq!(fs::read_to_string(source.join("README.md")).unwrap(), "app");
    assert_eq!(fs::read_link(source.join("link")).unwrap(), Path::new("README.md"));
    assert!(fs::metadata(source.join("run.sh")).unwrap().permissions().mode() & 0o100 != 0);
    assert!(!source.join("app/release/app.apk").exists() && !source.join("big.bin").exists());
    let skipped = entry(&world.manifest(), "app")["skipped"].to_string();
    assert!(skipped.contains("app.apk") && skipped.contains("big.bin"), "{skipped}");
    world.ok(&["verify"]);
    assert!(world.restored("app").join("run.sh").exists());

    // A branch nobody asked for is no reason for a new version.
    world.git("app", &["branch", "other"]);
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), 1);
}

#[test]
fn pull_request_commits_are_optional_and_large_files_are_reported() {
    let mut world = World::new();
    world.add_repo("app");
    // Random bytes, so that Git cannot compress them away.
    let mut noise = Vec::new();
    let mut seed = 1_u64;
    while noise.len() < 1_500_000 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        noise.extend(seed.to_le_bytes());
    }
    world.commit("app", "old/app.apk", &noise);
    fs::remove_file(world.origin("app").join("old/app.apk")).unwrap();
    world.git("app", &["commit", "-qam", "remove"]);
    world.git("app", &["update-ref", "refs/pull/1/head", "HEAD"]);
    world.ok(&["backup"]);
    let saved = entry(&world.manifest(), "app");
    assert!(saved["refs"].get("refs/pull/1/head").is_some());
    assert_eq!(saved["largest"][0]["path"], "old/app.apk");

    // GitHub's trial merges change all the time without anybody doing anything.
    world.git("app", &["update-ref", "refs/pull/1/merge", "HEAD"]);
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), 1);

    for wanted in [false, true] {
        world.settings(&format!("[include]\npull_request_commits = {wanted}"));
        world.ok(&["backup"]);
        let refs = entry(&world.manifest(), "app")["refs"].clone();
        assert_eq!(refs.get("refs/pull/1/head").is_some(), wanted);
        assert!(refs.get("refs/pull/1/merge").is_none());
        world.ok(&["verify"]);
    }
}

#[test]
fn only_the_chosen_branches_are_saved() {
    let mut world = World::new();
    world.add_repo("app");
    for branch in ["dev", "huge", "team/one"] {
        world.git("app", &["checkout", "-q", "-b", branch, "main"]);
        world.commit("app", branch, branch.as_bytes());
    }
    world.git("app", &["checkout", "-q", "main"]);
    world.git("app", &["tag", "v1"]);
    let branches = |world: &World| -> Vec<String> {
        let saved = entry(&world.manifest(), "app");
        assert_eq!(saved["branches"].as_array().unwrap().len(), 4, "all of them are listed");
        assert!(saved["refs"].get("refs/tags/v1").is_some());
        world.ok(&["verify"]);
        let names = saved["refs"].as_object().unwrap().keys();
        names.filter_map(|name| name.strip_prefix("refs/heads/")).map(str::to_owned).collect()
    };
    world.ok(&["backup"]);
    assert_eq!(branches(&world), ["dev", "huge", "main", "team/one"]);

    world.settings("branches = \"default\"");
    world.ok(&["backup"]);
    assert_eq!(branches(&world), ["main"]);
    // The commits of the others are really gone, and still there in the version before.
    let huge = world.git("app", &["rev-parse", "huge"]);
    let find = |version: usize| {
        let copy = world.versions()[version].join("me/app/repository.git");
        let mut command = Command::new("git");
        command.arg("-C").arg(copy).args(["cat-file", "-e", &huge]).env("GIT_CONFIG_COUNT", "1");
        command.env("GIT_CONFIG_KEY_0", "safe.directory").env("GIT_CONFIG_VALUE_0", "*");
        command.output().unwrap().status.success()
    };
    assert_eq!((find(0), find(1)), (true, false));

    world.settings("[repos.\"me/app\"]\nbranches = { only = [\"dev\", \"team/one\"] }");
    world.ok(&["backup"]);
    assert_eq!(branches(&world), ["dev", "team/one"]);
    assert!(world.restored("app").join("dev").exists(), "starts on a branch that is there");

    // Work on a branch that was left out is no reason for a new version.
    world.commit("app", "more", b"more");
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), 3);

    world.settings("[repos.\"me/app\"]\nbranches = { only = [\"gone\"] }");
    assert!(!world.run(&["backup"]).status.success(), "an empty choice must not look like a backup");
}

#[test]
fn code_is_saved_even_if_issues_and_releases_are_not() {
    let mut world = World::new();
    world.add_repo("app");
    let set = |world: &World, path: &str, body: &[u8]| {
        world.answers.lock().unwrap().insert(path.into(), body.to_vec());
    };
    // Not JSON, so these answers cannot be read. The rest of the repository is fine.
    set(&world, "/repos/me/app/issues", b"broken");
    set(&world, "/repos/me/app/releases", b"broken");
    let output = world.run(&["backup"]);
    assert!(!output.status.success(), "it has to be reported");
    let saved = entry(&world.manifest(), "app");
    assert!(saved["error"].as_str().unwrap().contains("issues and pull requests"));
    assert!(saved["error"].as_str().unwrap().contains("releases"));
    assert!(world.restored("app").join("README.md").exists());
    world.ok(&["verify"]);

    // The same trouble again is no reason for another version.
    assert!(!world.run(&["backup"]).status.success());
    assert_eq!(world.versions().len(), 1);

    let issue = json!([{ "number": 1, "title": "Bug", "updated_at": "2026-01-01" }]);
    world.answer("/repos/me/app/issues", &issue);
    world.answer("/repos/me/app/releases", &json!([{ "tag_name": "v1", "assets": [] }]));
    world.ok(&["backup"]);
    assert!(entry(&world.manifest(), "app")["error"].is_null());

    // The list can be read, but not the comments. The earlier file stays, and nothing new is written.
    let issue = json!([{ "number": 1, "title": "Bug", "updated_at": "2026-02-02" }]);
    world.answer("/repos/me/app/issues", &issue);
    set(&world, "/repos/me/app/issues/comments", b"broken");
    for _ in 0..2 {
        assert!(!world.run(&["backup"]).status.success());
        assert_eq!(world.versions().len(), 2);
    }
    world.commit("app", "more", b"more");
    assert!(!world.run(&["backup"]).status.success());
    let file = world.versions()[2].join("me/app/issues.json");
    assert!(fs::read_to_string(file).unwrap().contains("2026-01-01"));
}

#[test]
fn pull_requests_come_with_their_reviews() {
    let mut world = World::new();
    world.add_repo("app");
    world.answer(
        "/repos/me/app/issues",
        &json!([{ "number": 2, "title": "Faster", "updated_at": "2026-01-01", "pull_request": {} }]),
    );
    world.answer(
        "/repos/me/app/pulls",
        &json!([{ "number": 2, "head": { "label": "you:fast", "sha": "abc" }, "base": { "ref": "main" } }]),
    );
    world.answer(
        "/repos/me/app/pulls/comments",
        &json!([{ "pull_request_url": "x/pulls/2", "path": "a.rs", "line": 3, "body": "Why?" }]),
    );
    let review =
        |state: &str, body: &str| json!({ "user": { "login": "her" }, "state": state, "body": body });
    let nodes = [review("APPROVED", ""), review("COMMENTED", "")];
    world.answer(
        "/graphql",
        &json!({ "data": { "repository": { "pullRequests": {
            "pageInfo": { "hasNextPage": false },
            "nodes": [{ "number": 2, "reviews": { "totalCount": 2, "nodes": nodes } }],
        } } } }),
    );
    world.ok(&["backup"]);
    let file = world.versions()[0].join("me/app/issues.json");
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let pull = &saved[0]["pull_request"];
    assert_eq!((&pull["from"], &pull["into"]), (&json!("you:fast"), &json!("main")));
    assert_eq!(pull["review_comments"][0]["line"], 3);
    assert_eq!(pull["reviews"].as_array().unwrap().len(), 1);
    assert_eq!(pull["reviews"][0]["state"], "APPROVED");
}

#[test]
fn a_login_without_private_repositories_says_so() {
    let world = World::new();
    let sign_in = |scopes: &str| {
        world.answers.lock().unwrap().insert("scopes".into(), scopes.as_bytes().to_vec());
        let mut login = world
            .command(&["login", "--token"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        login.stdin.take().unwrap().write_all(b"test-token\n").unwrap();
        String::from_utf8(login.wait_with_output().unwrap().stderr).unwrap()
    };
    assert!(sign_in("public_repo, read:org").contains("private repositories"));
    assert!(!sign_in("gist, repo").contains("private repositories"));
}

#[test]
fn issues_and_release_files_are_saved() {
    let mut world = World::new();
    world.add_repo("app");
    world.answer(
        "/repos/me/app/issues",
        &json!([{ "number": 1, "title": "Bug", "updated_at": "2026-01-01" }]),
    );
    world.answer(
        "/repos/me/app/issues/comments",
        &json!([{ "issue_url": "x/issues/1", "body": "Same here" }]),
    );
    let release = |count: u32| {
        json!([{ "tag_name": "release/1", "assets": [
            { "id": 5, "name": "app.apk", "size": 4, "download_count": count, "digest": null }
        ] }])
    };
    world.answer("/repos/me/app/releases", &release(1));
    world.answers.lock().unwrap().insert("/repos/me/app/releases/assets/5".into(), b"apk!".to_vec());
    world.ok(&["backup"]);
    let saved = world.versions()[0].join("me/app");
    assert!(fs::read_to_string(saved.join("issues.json")).unwrap().contains("Same here"));
    assert!(saved.join("releases.json").exists() && !saved.join("releases").exists());

    // Somebody downloading a release is not a change.
    world.answer("/repos/me/app/releases", &release(2));
    world.ok(&["backup"]);
    assert_eq!(world.versions().len(), 1);

    world.settings("[include]\nrelease_files = true");
    world.ok(&["backup"]);
    let saved = world.versions()[1].join("me/app/releases/release_1/app.apk");
    assert_eq!(fs::read(saved).unwrap(), b"apk!");
}

#[test]
fn damage_is_found_and_repaired() {
    let mut world = World::new();
    world.add_repo("app");
    world.ok(&["backup"]);
    let pack = files_below(&world.versions()[0])
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "pack"))
        .unwrap();
    fs::set_permissions(&pack, fs::Permissions::from_mode(0o644)).unwrap();
    let mut bytes = fs::read(&pack).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    fs::write(&pack, bytes).unwrap();
    assert!(!world.run(&["verify"]).status.success());

    world.commit("app", "next", b"next");
    world.ok(&["backup"]);
    world.ok(&["verify"]);
    assert_eq!(fs::read(world.restored("app").join("next")).unwrap(), b"next");
}

#[test]
fn hostile_manifests_are_ignored() {
    let mut world = World::new();
    world.add_repo("app");
    world.ok(&["backup"]);
    let file = world.versions()[0].join("manifest.json");
    let text =
        fs::read_to_string(&file).unwrap().replace("me/app/repository.git/HEAD", "../../home/.config/x");
    fs::write(&file, text).unwrap();
    assert!(world.ok(&["backup"]).contains("points outside its folder"));
    assert_eq!(world.state("app"), "new");
    assert_eq!(world.versions().len(), 2, "damaged versions stay for the user to look at");
}

#[test]
fn empty_repositories_are_fine() {
    let mut world = World::new();
    world.add_repo("app");
    let origin = world.origin("app");
    fs::remove_dir_all(origin.join(".git")).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    world.ok(&["backup"]);
    world.ok(&["verify"]);
    assert!(world.restored("app").join(".git/HEAD").exists());
    world.settings("content = \"source\"");
    world.ok(&["backup"]);
}

#[test]
fn lfs_files_are_complete() {
    if !Command::new("git").args(["lfs", "version"]).output().unwrap().status.success() {
        return;
    }
    let mut world = World::new();
    world.add_repo("app");
    world.git("app", &["lfs", "install", "--local"]);
    world.git("app", &["lfs", "track", "*.bin"]);
    world.commit("app", "data.bin", b"large file");
    world.ok(&["backup"]);
    assert_eq!(fs::read(world.restored("app").join("data.bin")).unwrap(), b"large file");
    world.settings("content = \"source\"");
    world.ok(&["backup"]);
    assert_eq!(fs::read(world.versions()[1].join("me/app/source/data.bin")).unwrap(), b"large file");
}

#[test]
fn the_rest_of_the_computer_stays_as_it_was() {
    let mut world = World::new();
    let home = world.root.join("home");
    fs::write(home.join(".gitconfig"), "[url \"https://wrong.invalid/\"]\ninsteadOf = file://\n").unwrap();
    world.add_repo("app");
    world.ok(&["backup"]);
    let mut found: Vec<_> = files_below(&home)
        .iter()
        .map(|path| path.strip_prefix(&home).unwrap().display().to_string())
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            ".config/gitup/config.toml",
            ".gitconfig",
            ".local/share/gitup/accounts.json",
            ".local/share/gitup/tokens/me"
        ]
    );
    let token = home.join(".local/share/gitup/tokens/me");
    assert_eq!(fs::metadata(token).unwrap().permissions().mode() & 0o777, 0o600);
    for file in files_below(&world.destination()) {
        let bytes = fs::read(&file).unwrap();
        assert!(!bytes.windows(10).any(|part| part == b"test-token"), "{}", file.display());
    }
}

#[test]
fn a_missing_drive_is_not_replaced_by_a_folder() {
    let mut world = World::new();
    world.add_repo("app");
    let output = world.run(&["backup", "--to", "/mnt/gitup-test-not-mounted/backup"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("not connected"));
    assert!(!Path::new("/mnt/gitup-test-not-mounted").exists());
}

/// Changes a file that gitup made read-only.
fn damage(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    fs::remove_file(path).unwrap();
    fs::write(path, bytes).unwrap();
}

fn pack_of(version: &Path, repo: &str) -> PathBuf {
    let folder = version.join("me").join(repo).join("repository.git/objects/pack");
    let mut files = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
    files.find(|path| path.extension().is_some_and(|extension| extension == "pack")).unwrap()
}

#[test]
fn a_damaged_copy_never_leads_git_into_another_repository() {
    let mut world = World::new();
    world.add_repo("app");
    world.ok(&["backup"]);
    // The backups lie inside a repository of the user, as with dotfiles in the home folder.
    let root = world.root.clone();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q", "-b", "mine"]);
    fs::write(root.join("precious"), "one").unwrap();
    git(&["add", "precious"]);
    git(&["commit", "-qm", "mine"]);
    fs::write(root.join("precious"), "two").unwrap();
    let before = git(&["for-each-ref"]);

    let head = world.versions()[0].join("me/app/repository.git/HEAD");
    let size = fs::metadata(&head).unwrap().len() as usize;
    fs::remove_file(&head).unwrap();
    fs::write(&head, vec![0; size]).unwrap();
    world.commit("app", "more", b"more");
    assert!(!world.run(&["restore", "me/app", root.join("out").to_str().unwrap()]).status.success());
    world.ok(&["backup"]);
    world.ok(&["verify"]);
    assert_eq!(git(&["for-each-ref"]), before);
    assert_eq!(fs::read_to_string(root.join("precious")).unwrap(), "two");
}

#[test]
fn damage_does_not_travel_into_new_versions() {
    for layout in ["folder", "zip", "single"] {
        let mut world = World::new();
        world.add_repo("app");
        world.add_repo("other");
        world.settings(&format!("layout = \"{layout}\""));
        world.ok(&["backup"]);
        let first = &world.versions()[0];
        match layout {
            "folder" => ["app", "other"].iter().for_each(|repo| damage(&pack_of(first, repo))),
            "zip" => damage(&first.join("me/app.zip")),
            _ => damage(&first.join("repositories.zip")),
        }
        assert!(!world.run(&["verify"]).status.success());
        world.commit("app", "more", b"more");
        world.ok(&["backup"]);
        assert_eq!(world.versions().len(), 2, "{layout}");
        assert!(world.restored("app").join("more").exists(), "{layout}");
    }
}

#[test]
fn a_repository_that_left_github_is_found_in_older_versions() {
    let mut world = World::new();
    world.add_repo("app");
    world.add_repo("gone");
    world.ok(&["backup"]);
    world.commit("app", "one", b"one");
    world.ok(&["backup"]);
    world.repos.pop();
    world.publish();
    // Different files for both versions, so that only the newer one is damaged.
    let file = world.versions()[1].join("me/gone/issues.json");
    fs::remove_file(file).unwrap();
    world.commit("app", "two", b"two");
    world.run(&["backup"]);
    assert_eq!(world.versions().len(), 3);
    assert!(entry(&world.manifest(), "gone")["error"].is_string());
    world.ok(&["verify"]);
    assert!(world.restored("gone").join("README.md").exists());
}

#[test]
fn a_repository_that_always_fails_does_not_push_out_versions() {
    for layout in ["folder", "zip", "single"] {
        let mut world = World::new();
        world.add_repo("app");
        world.add_repo("broken");
        world.settings(&format!("layout = \"{layout}\"\nkeep_versions = 2"));
        world.ok(&["backup"]);
        world.answers.lock().unwrap().insert("/repos/me/broken/releases".into(), b"broken".to_vec());
        world.settings(&format!("layout = \"{layout}\"\nkeep_versions = 2\nmax_file_mb = 9"));
        for _ in 0..3 {
            assert!(!world.run(&["backup"]).status.success());
        }
        assert!(world.versions()[0].file_name().unwrap().to_str().unwrap().starts_with("v0001"), "{layout}");
    }
}

#[test]
fn restored_files_are_independent_of_the_backup() {
    let mut world = World::new();
    world.add_repo("app");
    world.commit("app", "docs/releases/notes.md", b"notes");
    world.settings("content = \"source\"");
    world.ok(&["backup"]);
    let file = world.restored("app").join("docs/releases/notes.md");
    assert_eq!(fs::metadata(&file).unwrap().nlink(), 1);
    fs::write(file, "changed").unwrap();
    world.ok(&["verify"]);
}

#[test]
fn a_release_file_that_fails_does_not_stop_the_others() {
    let mut world = World::new();
    world.add_repo("app");
    let asset =
        |id: u32, name: &str, state: &str| json!({ "id": id, "name": name, "size": 4, "state": state });
    let assets = [asset(1, "stub", "starter"), asset(2, "bad", "uploaded"), asset(3, "good", "uploaded")];
    world.answer("/repos/me/app/releases", &json!([{ "id": 1, "tag_name": "v1", "assets": assets }]));
    world.answers.lock().unwrap().insert("/repos/me/app/releases/assets/2".into(), b"too long".to_vec());
    world.answers.lock().unwrap().insert("/repos/me/app/releases/assets/3".into(), b"good".to_vec());
    world.settings("[include]\nrelease_files = true");
    assert!(!world.run(&["backup"]).status.success());
    let folder = world.versions()[0].join("me/app/releases/v1");
    assert_eq!(fs::read(folder.join("good")).unwrap(), b"good");
    assert!(!folder.join("bad").exists() && !folder.join("stub").exists());
    // It is tried again.
    world.answers.lock().unwrap().insert("/repos/me/app/releases/assets/2".into(), b"four".to_vec());
    world.ok(&["backup"]);
    assert!(world.versions()[1].join("me/app/releases/v1/bad").exists());
}

#[test]
fn a_silent_server_can_be_left() {
    let world = World::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n[").unwrap();
        sender.send(()).unwrap();
        thread::park();
    });
    let mut child = world.command(&["check"]).env("GITUP_API_URL", api).spawn().unwrap();
    receiver.recv().unwrap();
    thread::sleep(std::time::Duration::from_millis(300));
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    for _ in 0..50 {
        if child.try_wait().unwrap().is_some() {
            return;
        }
        thread::sleep(std::time::Duration::from_millis(100));
    }
    child.kill().unwrap();
    panic!("gitup did not stop");
}
