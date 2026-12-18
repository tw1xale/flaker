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

Flaker is a terminal tool for NixOS flakes, in the spirit of `nh`, with an
interactive interface and Git that stays out of the way until you want it.

```text
 ❄ flaker  nixos:home  ·  gen 908  ·  26.11.20261215.1  ·   main  ● 2 changed
                   │╭ Generations ───────────────╮╭ Generation 908 ───────────────────────────╮
  1 Overview     1 ││●  908  37m  d542474         ││ state       current, booted               │
  2 Inputs       6 ││   907  42m  c4a3945         ││ created     2026-12-17 11:52 UTC (37m ago)│
▌ 3 Generations 10 ││   906  53m                  ││ NixOS       26.11.20261215.1a16474        │
  4 Changes      2 ││◌  904   1h                  ││ commit      d542474 telegram from unstable│
  5 History    200 ││   903   1h                  ││                                           │
                   │╰─────────────────────────────╯╰───────────────────────────────────────────╯
 ⏎  diff  a  activate  o  rebuild commit  s  switch  b  boot  t  test  B  build  u  update  x  clean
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
  list shows `908 · d542474 telegram from unstable`. Roll back to a generation,
  or rebuild and switch to the commit that built it.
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
- **Search** the nixpkgs revision your flake has locked.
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
flaker update [input...]       update inputs, show the lock changes
flaker diff [rev [rev]]        package changes of the tree, a commit, or two commits
flaker gens                    generations with their commits
flaker rollback [gen]          activate the previous (or given) generation
flaker clean [-k N] [-K 7d] [--gcroots] [--optimise] [-n]
flaker search <query>          search the locked nixpkgs
flaker doctor                  check tools, Git, tokens, Home Manager links, disk
flaker hosts | git | edit [file]

global: -f/--flake <ref[#name]>  -H/--host <name>  --home
```

## Interface

Three columns: sections on the left, the items of the section in the middle,
details on the right. The action bar at the bottom shows the keys that apply.

| Section     | Shows                                         | Keys                              |
|-------------|-----------------------------------------------|-----------------------------------|
| Overview    | configurations of the flake, system summary   | `⏎` use this configuration        |
| Inputs      | inputs with their age and locked revision     | `␣` mark, `u` update, `U` + switch |
| Generations | generations, linked commits                   | `⏎` compare, `a` activate, `o` rebuild its commit |
| Changes     | working tree changes with diffs (Git only)    | `⏎`/`e` edit, `c` commit          |
| History     | commits with their diffs (Git only)           | `⏎` build & compare, `o` switch to it |

Everywhere: `s` switch, `b` boot, `t` test, `B` build, `x` clean, `/` search, `!` doctor,
`g` lazygit, `f`/`p`/`P` fetch/pull/push, `1`–`5` or `tab` sections, `?` all keys.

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

`--flake`, then `FLAKER_TARGET` / `FLAKER_DIR` / `NH_FLAKE`, then
`general.flake_target` / `general.flake_dir`, then the first of `.`,
`~/.config/nixos`, `~/dotfiles/nixos`, `~/dotfiles`, `~/nixos-config`, `~/nixos`
and `/etc/nixos` that contains `flake.nix`. The configuration matching the
hostname (or user name) is chosen; `--host` overrides it.
Root-owned flakes such as `/etc/nixos` are updated and committed through `sudo`,
with your own Git name and email.

## Configuration

`~/.config/flaker/config.toml` is created on first run:

```toml
[general]
flake_dir = ""            # or flake_target = "~/dotfiles#laptop"
git_client = "lazygit"
editor = ""               # empty: $VISUAL / $EDITOR
nom = true                # use nix-output-monitor when installed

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
