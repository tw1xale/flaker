# ❄️ Flaker v0.4.0

Flaker now focuses on the NixOS desktop it runs on.

### New
- **Home screen:** cards for what this computer needs — failed services, a pending reboot, configuration changes not yet applied, how old nixpkgs is, free space and generations — each with one action on `⏎`.
- **Software:** installed programs from `environment.systemPackages` and Home Manager, grouped into applications, command-line tools, fonts, themes and system parts (`[` `]` jump between groups). Applications show their launcher name and description.
- **A calmer look:** tabs across the top instead of a sidebar, no boxes around the list and details, key hints without inverted chips.
- **For AI agents:** `flaker mcp` is a Model Context Protocol server with tools for status, doctor, generations, inputs, software, changes, search, the cache check and a build with its package changes. It never activates or uses sudo; results include the command the person runs to apply. `skills/flaker/SKILL.md` describes the workflow.
- **History:** generations show the commit subject or the package changes that built them.
- Friendlier actions: `s` apply, `t` try until reboot, `b` apply on next boot.
- **Arguments for nix:** `--show-trace`, `--impure`, `--offline` and `-L` are passed to builds, and so is everything after `--` (`flaker switch -- --option cores 4`). `general.nix_args` sets defaults.
- **Option search:** `flaker option <query>` (or `search -o`, `tab` in the TUI search) finds NixOS options on search.nixos.org and the options of the Home Manager revision the flake has locked, with type, default, example and declaration.
- **Faster package search** on search.nixos.org for the channel the flake follows, with programs, homepage and license; `--local` and network failures fall back to `nix search` on the locked nixpkgs.
- **Binary cache check:** after an update (`general.cache_check = "update"`, or `"always"`) a dry run shows what is downloaded and which packages compile locally, and asks before compiling.
- **Closure size and rebuild causes:** reviews show the closure size before → after, and each rebuilt package lists the dependencies that changed.

### Fixed
- Builds of a root-owned configuration such as `/etc/nixos` run as you: `build`, `diff` and the review before applying no longer ask for the sudo password. Sudo is used only for activation, updates, commits, and when `flake.lock` lacks a declared input.

### Removed
- Remote flake references (`github:me/config`): Flaker works on a checkout on this machine and says so when given a remote reference.
- The raw commit log section; lazygit (`g`) covers it. A generation's commit can still be rebuilt or compared.

---

# ❄️ Flaker v0.3.1

### New
- **`flaker doctor`** (`!` in the interface) checks the setup without changing it: Nix tools, Git state, the GitHub access token, including `nix.conf` includes the running user cannot read, Home Manager links left by older generations, failed units, a pending reboot, free space and the generation count.
- **Failure hints:** output of builds, updates and activations is kept and explained when they fail: GitHub rate limits, Home Manager links into the read-only store, failed units with the `journalctl` command, full disks, outdated hashes, untracked files, unfree or insecure packages.

### Fixed
- A switch whose units failed (exit 4) is reported as active with a warning, recorded in the history and still offered for commit, instead of as a failed activation.
- The active Home Manager generation is read from `gcroots/current-home`, so package diffs are right when Home Manager runs as a NixOS module.

---

# ❄️ Flaker v0.3.0

Flaker becomes a single place to run a NixOS flake, with Git as an option instead of a requirement.

### New
- **Command line:** `switch`, `boot`, `test`, `build`, `update`, `diff`, `gens`, `rollback`, `clean`, `search`, `hosts`, `git`, `edit`, with `--flake`, `--host` and `--home`.
- **One build, then review:** a single `nix build`, a package diff before activation, and activation of the same closure via `nixos-rebuild --store-path`. `nom` is used when installed.
- **boot and test** activation modes, plus **Home Manager** (`homeConfigurations`) switching.
- **Lock diffs:** changed inputs with revisions, dates and compare links; suggested commit messages built from them.
- **Generation ↔ commit history** in `~/.local/state/flaker/history.jsonl`; roll back to a generation or rebuild the commit behind it. Any commit can be built without checking it out.
- **Cleanup:** keep N / keep-since, stale `result`/`.direnv` GC roots, boot entry refresh, optional store optimisation.
- **Package search** in the locked nixpkgs.

### Changed
- **Git is optional:** nothing is committed without asking unless `git.commit = "always"`. Fetches before updates, offers `git pull --ff-only` when the branch is behind, and offers `git add -N` for new files Nix would otherwise ignore.
- **New interface:** sections, items and details in three columns, with an action bar. It uses only terminal colors and respects `NO_COLOR`.

### Removed
- Color palettes, the `[theme]` and `[palettes]` sections, commit templates, quick digit menus. Old configuration files still load.

---

# ❄️ Flaker v0.2.0

**Flaker v0.2.0** brings major enhancements, including custom configuration files, rich color palettes, instant digit navigation, flexible keybindings, custom commit message templates, and extensive error-handling improvements!

---

### ✨ What's New in v0.2.0

#### 🎨 Color Palettes & Theming
- **8 Built-in Palettes**: Catppuccin (*Mocha, Macchiato, Frappé, Latte*), Nord, Tokyo Night, Dracula, and Gruvbox.
- **Custom HEX Overrides**: Set custom HEX colors in `config.toml` (`border`, `accent`, `selected`, `header_title`, etc.).
- **Dynamic CLI Banners**: Command execution banners now dynamically adapt to your active theme palette.
- **Full Terminal Transparency**: Works seamlessly with transparent and blurred terminal backgrounds.

#### ⌨️ Ergonomic Navigation & Configurable Keybindings
- **Single-Digit Selection**: Jump directly to menu actions using number keys (`1`, `2`, `3`...).
- **Dedicated Back / Exit Key**: The last menu item is assigned to a fixed shortcut (defaults to `q. Exit` / `q. Back`), preserving muscle memory across all submenus.
- **Full Key Customization**: Configure navigation, selection, modal actions, and cancel keys in `~/.config/flaker/config.toml`.
- **Adaptive Footer Hints**: Hints are rendered dynamically across the terminal width to prevent text truncation.

#### 📝 Commit Templates & Path Overrides
- **Custom Commit Templates**: Customize default commit messages for rebuilds, lockfile updates, and rollbacks.
- **Custom Paths & Targets**: Explicitly configure `flake_dir` and `flake_target` in `[general]` or via environment variables (`FLAKER_DIR`, `FLAKER_TARGET`).

#### 🛡️ Stability & Polish
- Robust error checking on Git staging and commit operations.
- Accurate error attribution separating network push issues from Nix build failures.
- Uninhibited text filtering for Git commit history search.
- Clean rounded UI boxes with separated status hints.

---

### 📦 Installation

#### Declarative Installation via Flakes:
```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flaker.url = "github:tw1xale/flaker";
  };
  # ...
}

# configuration.nix
{ pkgs, inputs, ... }: {
  environment.systemPackages = [
    inputs.flaker.packages.${pkgs.stdenv.hostPlatform.system}.default
  ];
}
```

#### Quick Run:
```bash
nix run github:tw1xale/flaker
```
