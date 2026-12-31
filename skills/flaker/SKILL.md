---
name: flaker
description: Inspect, search and build the NixOS configuration of this computer through the Flaker MCP server. Use when asked about the system's state, installed software, generations, flake inputs, NixOS or Home Manager options, or to check that a configuration change builds and what it changes.
---

# Flaker

Flaker's MCP server (`flaker -f <config dir> mcp`) gives read and build access
to the NixOS configuration on this machine. None of its tools activates a
configuration, edits files or uses sudo.

## Workflow for a change

1. `status`: where the configuration lives, the current generation, Git state
   and what needs attention.
2. Find what to set: `search` for packages, `search` with `options: true` for
   NixOS and Home Manager options (type, default and declaring file included).
3. Edit the `.nix` files yourself. New files must be added to Git
   (`git add -N <file>`), or Nix will not see them.
4. `cache_check`: confirms the configuration evaluates and lists packages that
   would compile locally instead of downloading.
5. `build`: builds as the user and returns the package changes against the
   running system, why packages were rebuilt, and the closure size.
6. Hand over: tell the person what changes and give them the `apply.switch`
   command from the result (or `apply.until_reboot` to try it). Do not run
   `nixos-rebuild`, `sudo` or `flaker switch` yourself.

## Other tools

- `doctor`: health checks with fix hints (failed units, tokens, disk, links).
- `generations`: history with the commit and package changes of each; `same_as`
  names the earlier generation a rollback went back to.
- `inputs`: flake inputs and their age. Updating them changes `flake.lock`;
  suggest `apply.update_inputs` to the person.
- `software`: installed packages by group; `kind` filters, e.g. `fonts`.
- `changes`: uncommitted edits in the configuration with diffs.

## Notes

- A failed build returns the end of the log plus hints, such as an untracked
  file, a hash mismatch, an unfree package or a GitHub rate limit.
- `build` with `commit` builds a past commit without touching the working tree.
- When `status` says the system went back but the configuration did not, the
  next switch applies the undone commits again. Ask the person which one they
  want before editing: `flaker restore` brings the files back, a switch applies
  the newer configuration.
- Configuration in a root-owned directory such as `/etc/nixos` can be read and
  built, but editing it needs the person's permission and sudo.
