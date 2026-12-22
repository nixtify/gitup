<p align="center"><img src="data/io.github.nixtify.gitup.svg" width="96" alt=""></p>
<h1 align="center">gitup</h1>
<p align="center">Your GitHub repositories on your own disk, version by version.</p>
<p align="center"><img src="data/screenshot.png" alt="gitup after a backup"></p>

Press one button and gitup saves everything that has changed: public and private repositories, all branches, issues,
pull requests and releases. Each backup is a complete version, and whatever stays the same is stored only once.

## Install

**NixOS and Nix**

```bash
nix profile add github:nixtify/gitup
```

**Ubuntu 24.04 or newer:** the `.deb` from the [latest release](https://github.com/nixtify/gitup/releases/latest).

**Other distributions:** the AppImage from the same place. It needs `git`, and `gh` for signing in with the browser.

<details>
<summary>NixOS or Home Manager configuration</summary>

```nix
{
  inputs.gitup = {
    url = "github:nixtify/gitup";
    inputs.nixpkgs.follows = "nixpkgs"; # share packages with the rest of the system
  };
}
```

Import `inputs.gitup.nixosModules.default` or `inputs.gitup.homeModules.default`, then:

```nix
programs.gitup.enable = true;
```

Without a configuration, this builds against the nixpkgs in your registry, which a NixOS system built from a flake points to its own:

```bash
nix profile add github:nixtify/gitup --override-input nixpkgs nixpkgs
```

</details>

## Good to know

- **Accounts** belong to gitup alone. Your `git`, `gh` and browser logins stay untouched.
- **Closing the window** does not stop a backup. gitup tells you when it is done.
- **Nothing runs by itself.** Backups happen when you start them.
- **You choose what is saved**, for everything or for one repository: full history or current files, all branches or
  only some.
- **Large repository?** Click it to see which files take up the space.
- **Look:** gitup follows the colors and corners of [Noctalia](https://github.com/noctalia-dev/noctalia-shell). It
  floats above your windows or behaves like one.

<details>
<summary>What a backup looks like</summary>

```
v0001_2026-03-01/
v0002_2026-03-09/
  manifest.json
  owner/repository/
    repository.git/     branches, tags and pull requests
    wiki.git/
    issues.json         issues, pull requests, comments and reviews
    releases.json
```

These are plain Git repositories. `git clone v0002_2026-03-09/owner/repository/repository.git` works without gitup.

</details>

<details>
<summary>In the terminal</summary>

```bash
gitup login
gitup check
gitup backup --to /mnt/drive/gitup
gitup list
gitup verify
gitup restore owner/repository ~/restored
```

</details>

## License

[MIT](LICENSE)
