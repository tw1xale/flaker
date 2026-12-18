//! Turning the output of failed Nix commands into actionable hints.

/// Plain text from a log that may be Nix's `internal-json` format with ANSI colours.
fn plain(output: &str) -> String {
    let mut text = String::with_capacity(output.len());
    for line in output.lines() {
        let message = line
            .strip_prefix("@nix ")
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|value| {
                value
                    .get("msg")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            });
        match message {
            Some(message) => text.push_str(&message),
            None if line.starts_with("@nix ") => continue,
            None => text.push_str(line),
        }
        text.push('\n');
    }
    strip_ansi(&text)
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Skip a CSI sequence: ESC [ parameters final-byte.
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Hints for a failed command, derived from the tail of its output.
pub fn hints(output: &str) -> Vec<String> {
    let output = &plain(output);
    let lower = output.to_lowercase();
    let mut hints = Vec::new();
    let mut add = |hint: String| {
        if !hints.contains(&hint) {
            hints.push(hint);
        }
    };

    if lower.contains("api rate limit exceeded") || lower.contains("rate limit exceeded for") {
        add(
            "GitHub rate-limited anonymous requests (60 per hour per IP). Add a token: \
             `access-tokens = github.com=<token>` in a nix.conf the running user can read; \
             `flaker doctor` checks this."
                .to_string(),
        );
    } else if lower.contains("http error 401") || lower.contains("bad credentials") {
        add("The configured access token was rejected; it may be expired or mistyped.".to_string());
    } else if lower.contains("could not resolve host")
        || lower.contains("couldn't resolve host")
        || lower.contains("network is unreachable")
        || lower.contains("connection timed out")
    {
        add("The network or DNS is unavailable; check the connection and try again.".to_string());
    }

    if lower.contains("flake.lock") && lower.contains("permission denied") {
        add(
            "flake.lock needs new entries, and the configuration directory is not writable \
             by you. Lock them first with `flaker update` (it uses sudo), then build again."
                .to_string(),
        );
    }

    if lower.contains("read-only file system") && lower.contains("home") {
        add(
            "Home Manager cannot write through a link into /nix/store. A directory such as \
             ~/.config/<app> is probably a leftover link from an older generation: \
             `flaker doctor` lists them; remove them and switch again."
                .to_string(),
        );
    }
    if lower.contains("would be clobbered") || lower.contains("is in the way") {
        add(
            "A file Home Manager manages already exists. Move it away, or set \
             `home-manager.backupFileExtension = \"backup\";`."
                .to_string(),
        );
    }
    if let Some(units) = failed_units(output) {
        add(format!(
            "The configuration is active, but units failed: {}. Inspect them with \
             `journalctl -b -e -u {}`.",
            units.join(", "),
            units.first().map_or("<unit>", String::as_str)
        ));
    }
    if lower.contains("no space left on device") {
        add("The disk is full. Free space with `flaker clean`.".to_string());
    }
    if lower.contains("hash mismatch in fixed-output derivation") {
        let got = output
            .lines()
            .filter_map(|line| line.trim().strip_prefix("got:"))
            .map(str::trim)
            .next_back();
        add(match got {
            Some(hash) => format!("A source hash is outdated; replace it with {hash}."),
            None => "A source hash is outdated; replace it with the one after `got:`.".to_string(),
        });
    }
    if (lower.contains("does not exist") && lower.contains("-source/"))
        || lower.contains("is not tracked by git")
    {
        add(
            "Nix only sees files Git tracks. Add new files with `git add -N <file>`, \
             or let flaker offer it before the build."
                .to_string(),
        );
    }
    if lower.contains("experimental nix feature") {
        add("Enable flakes: `nix.settings.experimental-features = [ \"nix-command\" \"flakes\" ];`."
            .to_string());
    }
    if lower.contains("is not allowed to")
        && (lower.contains("trusted-users") || lower.contains("not a trusted user"))
    {
        add(
            "This needs a trusted Nix user: add yourself to `nix.settings.trusted-users`."
                .to_string(),
        );
    }
    if lower.contains("has an unsupported license") || lower.contains("has an unfree license") {
        add(
            "A package is unfree: set `nixpkgs.config.allowUnfree = true;` or allow it by name."
                .to_string(),
        );
    }
    if lower.contains("is marked as insecure") {
        add(
            "A package is marked insecure: allow it in `nixpkgs.config.permittedInsecurePackages`."
                .to_string(),
        );
    }
    hints
}

/// Units listed in `the following units failed: a.service, b.service`.
fn failed_units(output: &str) -> Option<Vec<String>> {
    let lower = output.to_lowercase();
    let marker = "the following units failed:";
    let start = lower.rfind(marker)?.checked_add(marker.len())?;
    let rest = output.get(start..)?;
    let line = rest.lines().next()?;
    let units: Vec<String> = line
        .split([',', ' '])
        .map(|unit| unit.trim().trim_matches(|c| c == '"' || c == '\\'))
        .filter(|unit| !unit.is_empty())
        .map(str::to_string)
        .collect();
    (!units.is_empty()).then_some(units)
}

/// Append hints to an error message.
pub fn with_hints(message: String, output: &str) -> String {
    let hints = hints(output);
    if hints.is_empty() {
        return message;
    }
    let mut text = message;
    for hint in hints {
        text.push_str("\n  hint: ");
        text.push_str(&hint);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwritable_lock_points_to_update() {
        let out = "error: opening file '/etc/nixos/flake.lock': Permission denied";
        assert!(hints(out).iter().any(|hint| hint.contains("flaker update")));
    }

    #[test]
    fn rate_limit_is_explained() {
        let out = "error: unable to download 'https://api.github.com/repos/a/b/commits/HEAD': \
                   HTTP error 403\n{\"message\":\"API rate limit exceeded for 1.2.3.4.\"}";
        let hints = hints(out);
        assert_eq!(hints.len(), 1);
        assert!(hints[0].contains("access-tokens"));
    }

    #[test]
    fn home_manager_read_only_and_failed_units() {
        let out = "Activating linkGeneration\n\
                   cp: cannot create '/home/me/.config/fish/config.fish': Read-only file system\n\
                   warning: the following units failed: home-manager-me.service\n";
        let hints = hints(out);
        assert_eq!(hints.len(), 2);
        assert!(hints[1].contains("journalctl -b -e -u home-manager-me.service"));
    }

    #[test]
    fn several_failed_units_are_listed() {
        assert_eq!(
            failed_units("the following units failed: a.service, b.mount\nnext"),
            Some(vec!["a.service".to_string(), "b.mount".to_string()])
        );
    }

    #[test]
    fn hash_mismatch_offers_the_new_hash() {
        let out = "error: hash mismatch in fixed-output derivation '/nix/store/x.drv':\n\
                   specified: sha256-AAA=\n         got:    sha256-BBB=\n";
        assert_eq!(
            hints(out),
            vec!["A source hash is outdated; replace it with sha256-BBB=.".to_string()]
        );
    }

    #[test]
    fn internal_json_and_colours_are_decoded() {
        let out = "@nix {\"action\":\"start\",\"id\":1}\n\
                   @nix {\"action\":\"msg\",\"level\":0,\"msg\":\"\\u001b[31;1merror:\\u001b[0m \
                   hash mismatch in fixed-output derivation\\n  got:    sha256-CCC=\"}\n";
        assert_eq!(
            hints(out),
            vec!["A source hash is outdated; replace it with sha256-CCC=.".to_string()]
        );
    }

    #[test]
    fn unrelated_output_has_no_hints() {
        assert!(hints("error: attribute 'foo' missing").is_empty());
        assert_eq!(with_hints("failed".to_string(), ""), "failed");
    }
}
