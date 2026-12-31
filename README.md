<p align="center">
  <h1 align="center">❄️ Flaker</h1>
  <p align="center">
    <strong>One place to run your NixOS flake: build, review, switch, update, clean — and commit when you want to.</strong>
  </p>
  <p align="center">
    <a href="https://github.com/tw1xale/flaker/releases"><img src="https://img.shields.io/github/v/release/tw1xale/flaker?label=Release&logo=github&style=flat-square" alt="GitHub Release"></a>
    <a href="https://nixos.org"><img src="https://img.shields.io/badge/NixOS-Flakes-5277C3?logo=nixos&logoColor=white&style=flat-square" alt="NixOS Flakes"></a>
    <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-2024_Edition-dea584?logo=rust&logoColor=white&style=flat-square" alt="Rust 2024"></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-a6e3a1?style=flat-square" alt="License: MIT"></a>
  </p>
</p>

---

Flaker manages the NixOS desktop it runs on: what needs attention, updates,
installed software, history and your configuration, in one terminal screen —
with Git that stays out of the way until you want it.

```text
  ❄ flaker   linux · NixOS 26.11 · generation 912            /etc/nixos  master ✓
   Home    Updates 6    Software 176    History 4    Changes
──━━━━━━──────────────────────────────────────────────────────────────────────────

  This computer                               │  nixpkgs is 3 days old
     • linux · NixOS 26.11                    │
       generation 912, applied 1h ago         │  u updates flake.lock · U applies
                                              │
     ! 1 changed file(s) in the configuration │  nixpkgs        3 days
       s applies them; c commits              │  home-manager   5 days
                                              │  flaker         1 day
  ▌  ✓ nixpkgs is 3 days old                  │
       u updates flake.lock · U applies       │  ⏎ update
                                              │
     ✓ 599.3 GiB free                         │
       4 generation(s)                        │

  ⏎ update  s apply  u update  t try  b on boot  / find  x clean  ! doctor  ? keys
```

## Highlights

- **Build once, review, then activate.** Flaker runs a single `nix build`, shows
  which packages are updated, added, removed or rebuilt, and activates the very
  same closure (`nixos-rebuild --store-path`) after you confirm. Builds go through
  [nix-output-monitor](https://github.com/maralorn/nix-output-monitor) when `nom` is installed.
- **switch, boot, test, build** for NixOS, and **switch** for standalone Home
  Manager configurations (`homeConfigurations`).
- **Readable updates.** After `update`, every changed input is listed with old
  and new revision, date, and a GitHub compare link. Update all inputs or only marked ones.
- **Generations that know their commit.** Flaker records which commit (and
  whether the tree was dirty) produced each activated closure, so the generation
  list shows `908 · d542474 telegram from unstable`.
- **Going back means going back.** After activating an earlier generation Flaker
  offers to bring the configuration's files back to its commit too, as a new
  commit on top — nothing is rewritten or lost, and uncommitted work is never
  touched. Otherwise the next rebuild would quietly apply again what you just
  undid; if you decline, the Home tab and every build review say so, and
  `flaker restore` does it later.
- **Build any commit without touching your checkout** (`flaker diff HEAD~3`,
  `flaker switch --rev v1.2`) — the tree is built from `git+file://…?rev=…`.
- **Git is optional.** Flaker never commits silently by default: after a
  switch/boot/test or an update it *asks*, with a suggested message such as
  `flake: update nixpkgs` plus the package changes. `git.commit` / `git.push`
  can be `ask`, `always` or `never`. New files that Nix would ignore are offered
  for `git add -N`. It fetches before updates and warns when the branch is behind.
- **Cleanup like nh.** Keep the newest *N* generations and anything younger than
  an age, optionally remove stale `result`/`.direnv` GC roots, collect garbage,
  refresh boot entries, deduplicate the store.
- **Search packages and options.** Packages and NixOS options come from
  search.nixos.org for the channel your flake follows (`--local` uses `nix search`
  on the locked nixpkgs); Home Manager options come from the Home Manager revision
  your flake has locked.
- **Know what a build costs.** After an update Flaker asks Nix what will be
  downloaded and what compiled locally, and asks before compiling packages that
  are not in the cache. Reviews show the closure size before → after, and why each
  rebuilt package was rebuilt (`umbriel  via wlroots-0.20.3, xwayland-26.1.0`).
- **For AI agents.** `flaker mcp` lets an agent read the system, search options
  and build your configuration — without sudo and without ever applying it.
- **Diagnosis.** `flaker doctor` checks the setup; failed commands come with
  hints (GitHub rate limits, Home Manager links into the store, failed units…).
- **Terminal colors only.** No themes to configure: the interface uses your
  terminal's palette and respects `NO_COLOR`.

## Commands

```text
flaker                         interactive interface
flaker switch | boot | test    build, show changes, activate
flaker build                   build and show what would change
    -u / -i <input>            update all / one input first
    -r <rev>                   build a commit instead of the working tree
    -y, -m <msg>, --commit, -n/--no-commit, --push, --no-push
    --show-trace --impure --offline -L, or -- <nix args>
flaker update [input...]       update inputs, show the lock changes
flaker diff [rev [rev]]        package changes of the tree, a commit, or two commits
flaker gens                    generations with their commits
flaker rollback [gen]          go back to what was in use before (or to the given
                               generation); offers to bring the configuration along
    --restore, --no-restore    decide that without being asked
flaker restore [rev]           bring the configuration's files back to the commit the
                               system was built from (or to rev), as a new commit
flaker clean [-k N] [-K 7d] [--gcroots] [--optimise] [-n]
flaker search <query>          search packages (--local: offline, -o: options)
flaker option <query>          search NixOS and Home Manager options
flaker doctor                  check tools, Git, tokens, Home Manager links, disk
flaker mcp                     serve tools to AI agents over stdio (never applies)
flaker hosts | git | edit [file]

global: -f/--flake <ref[#name]>  -H/--host <name>  --home
```

## Interface

Tabs across the top, the list of the current tab on the left and its details on
the right; the bottom line shows the keys that apply.

| Section  | Shows                                                        | Keys                                  |
|----------|--------------------------------------------------------------|---------------------------------------|
| Home     | what this computer needs: failed services, a pending reboot, changes to apply, update age, free space | `⏎` does what the card says |
| Updates  | flake inputs with their age and locked revision              | `␣` mark, `u` update, `U` update and apply |
| Software | installed software grouped into applications, command-line tools, fonts, themes and system parts; applications show their launcher name and description | `[` `]` jump between groups, `/` find more, `e` edit the configuration |
| History  | generations with the commit and changes that built them      | `⏎` compare, `a` go back to it and its configuration, `o` rebuild its commit |
| Changes  | uncommitted edits with diffs (Git only)                      | `⏎`/`e` edit, `c` commit              |

Everywhere: `s` apply, `t` try until reboot, `b` apply on next boot, `B` build only,
`x` clean, `/` find software (`tab`: options), `!` doctor, `g` lazygit,
`f`/`p`/`P` fetch/pull/push, `1`–`5` or `tab` switch tabs, `?` all keys.

Flaker works on the configuration checked out on this machine (`/etc/nixos`,
`~/nixos`, … or `--flake <dir>`); it builds this host's `nixosConfigurations`
entry and, when present, your `homeConfigurations`.

## For AI agents

`flaker mcp` serves Flaker as an [MCP](https://modelcontextprotocol.io) server on
stdio, so an agent can inspect and build your configuration without root:

| Tool | What it returns |
|---|---|
| `status` | machine, generation, Git state and the Home cards |
| `doctor` | health checks with fix hints |
| `generations`, `inputs`, `software`, `changes` | history, flake inputs, installed software by group, uncommitted diffs |
| `search` | packages, or NixOS and Home Manager options with `options: true` |
| `cache_check` | what a build downloads and what compiles locally |
| `build` | builds as the user and lists the package changes against the running system |

No tool activates a configuration, edits files or calls sudo. Results carry the
command to apply (`flaker -f /etc/nixos switch`), which the agent hands to you.

```sh
claude mcp add -s user flaker -- flaker -f /etc/nixos mcp     # Claude Code
codex mcp add flaker -- flaker -f /etc/nixos mcp              # Codex
```

Other clients take the same command in their MCP settings, e.g. Gemini CLI's
`~/.gemini/settings.json`:

```json
{ "mcpServers": { "flaker": { "command": "flaker", "args": ["-f", "/etc/nixos", "mcp"] } } }
```

[`skills/flaker/SKILL.md`](skills/flaker/SKILL.md) describes the workflow for
agents that load skills: find the option, edit, `cache_check`, `build`, hand over.

## Installation

Add the input to your system flake:

```nix
{
  inputs.flaker.url = "github:tw1xale/flaker";
}
```

and the package to your configuration:

```nix
{ pkgs, inputs, ... }:
{
  environment.systemPackages = [
    inputs.flaker.packages.${pkgs.stdenv.hostPlatform.system}.default
    pkgs.nix-output-monitor  # optional: nicer build output
    pkgs.lazygit             # optional: the `g` key
  ];
}
```

Or try it without installing: `nix run github:tw1xale/flaker`.

## Finding the flake

`--flake`, then the first of `FLAKER_TARGET`, `FLAKE_TARGET`, `FLAKER_DIR`,
`FLAKE_DIR` and `NH_FLAKE` that is not empty, then
`general.flake_target` / `general.flake_dir`, then the first of `.`,
`~/.config/nixos`, `~/dotfiles/nixos`, `~/dotfiles`, `~/nixos-config`, `~/nixos`
and `/etc/nixos` that contains `flake.nix`. The configuration matching the
hostname (or user name) is chosen; `--host` overrides it.
Root-owned flakes such as `/etc/nixos` are built as you (the Nix daemon writes
the store, so no password), and updated and committed through `sudo` with your
own Git name and email.

## Configuration

`~/.config/flaker/config.toml` is created on first run:

```toml
[general]
flake_dir = ""            # or flake_target = "~/dotfiles#laptop"
git_client = "lazygit"
editor = ""               # empty: $VISUAL / $EDITOR
nom = true                # use nix-output-monitor when installed
nix_args = []             # e.g. ["--show-trace"]
cache_check = "update"    # update | always | never

[git]
commit = "ask"            # ask | always | never
push = "ask"
fetch_before_update = true
track_new_files = true    # offer git add -N for new files

[clean]
keep = 3
# keep_since = "7d"
home = true
gcroots = false
optimise = false

[keybindings]
up = ["Up", "k"]
down = ["Down", "j"]
```

Configs from 0.2 still load; the old `[theme]`, palette and commit template
settings are ignored.

## Development

```bash
nix develop
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

## License

[MIT](LICENSE)
