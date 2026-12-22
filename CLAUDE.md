# gitup

Backup tool for GitHub repositories. Rust, GTK 4, one binary for window and terminal.

## Layout

- `src/backup/`: the engine. `plan.rs` compares GitHub with the latest version, `mod.rs` writes a new one, `store.rs`
  knows the folder format, `history.rs` and `source.rs` fetch, `restore.rs` restores.
- `src/git.rs`, `src/github.rs`: Git and the GitHub API. `src/accounts.rs`, `src/login.rs`: logins.
- `src/ui/`: the window. `mod.rs` holds the state and runs jobs, `window.rs` builds both window modes, `style.rs`
  writes the CSS, and each page has its own file.
- `src/theme.rs`: colors and shape from Noctalia.
- `nix/`, `packaging/`, `data/`: packages.

## Rules

- A version that exists is never changed. Its files may be hard links shared with other versions, so replace files,
  never write into them.
- Work happens in `<destination>/.gitup/staging` and is renamed at the end. A failure must not leave a version that
  looks complete.
- One failing repository never fails the backup. It keeps its last copy and is reported.
- Trouble with issues or releases never keeps the code from being saved.
- A backup that adds nothing writes no version, because every version may push an older one out.
- gitup never reads or writes the user's Git or `gh` setup. Every Git call goes through `git::Git`.
- Tokens never appear in arguments, logs or backups.
- Nothing runs on a schedule.
- Sizes and colors come from `style.rs` and the theme. No fixed values elsewhere.
- Interface texts are short and plain English.

## Commands

```bash
nix develop
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
nix flake check
packaging/build.sh   # .deb and AppImage, on Ubuntu 24.04
```

`tests/backup.rs` runs the real program against a local stand-in for GitHub. `GITUP_API_URL` points gitup to it.

## Release

Raise the version in `Cargo.toml`, `Cargo.lock` and `data/*.metainfo.xml`, push to `main`, and run the workflow
"Packages" by hand. It creates the tag and the release.
