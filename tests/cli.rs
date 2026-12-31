//! Whole commands against stand-ins for nix, sudo and nixos-rebuild.
//!
//! `PATH` holds nothing but the stand-ins and Git, so nothing here can reach the real
//! tools or change the machine the tests run on.
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A home directory with a configuration in `flake`, removed on drop.
struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Run {
    ok: bool,
    code: Option<i32>,
    text: String,
}

impl Run {
    fn has(&self, needle: &str) -> &Self {
        assert!(
            self.text.contains(needle),
            "no {needle:?} in:\n{}",
            self.text
        );
        self
    }

    fn succeeds(&self) -> &Self {
        assert!(self.ok, "exit {:?}:\n{}", self.code, self.text);
        self
    }

    fn fails(&self) -> &Self {
        assert!(!self.ok, "expected a failure:\n{}", self.text);
        self
    }
}

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "flaker-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["bin", "config", "state/nix/profiles", "flake"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let sandbox = Self(root);
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("git"))
            .find(|path| path.is_file())
            .expect("git is needed for these tests");
        symlink(git, sandbox.0.join("bin/git")).unwrap();
        sandbox.stub("nix", r#"echo "nix $*" >> "$LOG""#);
        fs::write(
            sandbox.0.join("gitconfig"),
            "[user]\n name = T\n email = t@example.invalid\n[commit]\n gpgsign = false\n",
        )
        .unwrap();
        sandbox.git(&["init", "-q", "-b", "main"]);
        sandbox.commit("one", "one");
        sandbox
    }

    fn stub(&self, name: &str, body: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn flake(&self) -> PathBuf {
        self.0.join("flake")
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", self.0.join("bin"))
            .env("HOME", &self.0)
            .env("USER", "me")
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("GIT_CONFIG_GLOBAL", self.0.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LOG", self.0.join("log"))
            .current_dir(self.flake())
            .stdin(Stdio::null());
        command
    }

    fn flaker(&self, args: &[&str]) -> Run {
        let mut command = self.command(env!("CARGO_BIN_EXE_flaker"));
        run(command.arg("-f").arg(self.flake()).args(args))
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command(self.0.join("bin/git"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// Commit a configuration that differs in `value`; returns the hash.
    fn commit(&self, title: &str, value: &str) -> String {
        fs::write(
            self.flake().join("flake.nix"),
            format!(
                "{{ outputs = _: {{ nixosConfigurations.box = {{ }}; \
                 homeConfigurations.\"me\" = \"{value}\"; }}; }}\n"
            ),
        )
        .unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", title]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// A Home Manager generation whose activation makes it the newest one, as the real
    /// script does, recorded as built from `commit`.
    fn generation(&self, number: u64, name: &str, commit: Option<&str>) {
        let closure = self.0.join(format!("closure-{name}"));
        if !closure.exists() {
            fs::create_dir_all(&closure).unwrap();
            let activate = closure.join("activate");
            fs::write(
                &activate,
                format!("#!/bin/sh\necho activate {name} >> \"$LOG\"\n"),
            )
            .unwrap();
            fs::set_permissions(&activate, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let profiles = self.0.join("state/nix/profiles");
        symlink(
            &closure,
            profiles.join(format!("home-manager-{number}-link")),
        )
        .unwrap();
        self.select(number);
        if let Some(commit) = commit {
            let journal = self.journal();
            fs::create_dir_all(journal.parent().unwrap()).unwrap();
            let line = format!(
                "{{\"store_path\":\"{}\",\"mode\":\"switch\",\"commit\":\"{commit}\"}}\n",
                closure.display()
            );
            let before = fs::read_to_string(&journal).unwrap_or_default();
            fs::write(&journal, before + &line).unwrap();
        }
    }

    fn select(&self, number: u64) {
        let link = self.0.join("state/nix/profiles/home-manager");
        let _ = fs::remove_file(&link);
        symlink(format!("home-manager-{number}-link"), link).unwrap();
    }

    fn journal(&self) -> PathBuf {
        self.0.join("state/flaker/history.jsonl")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.0.join("log")).unwrap_or_default()
    }

    fn flake_nix(&self) -> String {
        fs::read_to_string(self.flake().join("flake.nix")).unwrap()
    }
}

fn run(command: &mut Command) -> Run {
    let output: Output = command.output().unwrap();
    Run {
        ok: output.status.success(),
        code: output.status.code(),
        text: String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr),
    }
}

/// Three commits, each applied as a generation of its own.
fn applied_three() -> (Sandbox, [String; 3]) {
    let sandbox = Sandbox::new();
    let one = sandbox.git(&["rev-parse", "HEAD"]);
    let two = sandbox.commit("two", "two");
    let three = sandbox.commit("three", "three");
    sandbox.generation(1, "one", Some(&one));
    sandbox.generation(2, "two", Some(&two));
    sandbox.generation(3, "three", Some(&three));
    (sandbox, [one, two, three])
}

#[test]
fn rollback_brings_the_configuration_back_with_the_system() {
    let (sandbox, [_, two, three]) = applied_three();
    let journal = fs::read_to_string(sandbox.journal()).unwrap();

    sandbox
        .flaker(&["--home", "rollback", "-y"])
        .succeeds()
        .has("Generation 2 is active")
        .has("three");
    assert_eq!(sandbox.log().matches("activate two").count(), 1);

    // The files are those of generation 2, as a commit on top: nothing is lost.
    assert!(sandbox.flake_nix().contains("\"two\""));
    assert_eq!(sandbox.git(&["status", "--porcelain"]), "");
    assert_eq!(sandbox.git(&["rev-parse", "HEAD~1"]), three);
    assert_eq!(sandbox.git(&["diff", "--stat", &two, "HEAD"]), "");
    let message = sandbox.git(&["log", "-1", "--format=%B"]);
    assert!(
        message.starts_with("me: go back to generation 2"),
        "{message}"
    );
    assert!(message.contains(&three[..7]), "{message}");

    // Generations keep the commits they were built from, whatever HEAD is.
    assert_eq!(fs::read_to_string(sandbox.journal()).unwrap(), journal);
}

#[test]
fn going_back_again_goes_further_back() {
    let (sandbox, _) = applied_three();
    // What the activation of generation 2 leaves behind.
    sandbox.generation(4, "two", None);
    sandbox
        .flaker(&["--home", "rollback", "-y"])
        .succeeds()
        .has("Generation 1 is active");
    sandbox.generation(5, "one", None);
    sandbox
        .flaker(&["--home", "rollback", "-y"])
        .fails()
        .has("flaker gens");
}

#[test]
fn a_declined_restore_is_possible_later_and_a_rebuild_warns() {
    let (sandbox, [one, _, three]) = applied_three();
    sandbox
        .flaker(&["--home", "rollback", "1", "-y", "--no-restore"])
        .succeeds();
    assert_eq!(sandbox.git(&["rev-parse", "HEAD"]), three);
    assert!(sandbox.flake_nix().contains("\"three\""));
    sandbox.generation(4, "one", None);

    sandbox.stub(
        "nix",
        r#"case "$*" in *print-out-paths*) echo /nix/store/00000000000000000000000000000000-new;; esac"#,
    );
    sandbox
        .flaker(&["--home", "build"])
        .succeeds()
        .has("This build also contains")
        .has("two")
        .has("three");

    sandbox
        .flaker(&["--home", "restore", "-y", "-n"])
        .succeeds();
    assert!(sandbox.flake_nix().contains("\"one\""));
    assert_eq!(
        sandbox.git(&["rev-parse", "HEAD"]),
        three,
        "-n does not commit"
    );
    assert_eq!(sandbox.git(&["diff", "--stat", &one]), "");
    sandbox
        .flaker(&["--home", "restore", "-y"])
        .succeeds()
        .has("matches");
}

#[test]
fn uncommitted_work_is_never_overwritten() {
    let (sandbox, [_, _, three]) = applied_three();
    let edited = sandbox.flake_nix().replace("three", "unsaved");
    fs::write(sandbox.flake().join("flake.nix"), &edited).unwrap();
    // The system goes back; the files are left alone, and that is said.
    sandbox
        .flaker(&["--home", "rollback", "-y"])
        .succeeds()
        .has("Generation 2 is active")
        .has("would be lost")
        .has("flake.nix");
    assert_eq!(sandbox.flake_nix(), edited);
    assert_eq!(sandbox.git(&["rev-parse", "HEAD"]), three);
    sandbox.flaker(&["--home", "restore", "-y"]).fails();
    assert_eq!(sandbox.flake_nix(), edited);
}

#[test]
fn a_generation_without_a_commit_leaves_the_configuration_alone() {
    let sandbox = Sandbox::new();
    let head = sandbox.git(&["rev-parse", "HEAD"]);
    sandbox.generation(1, "unknown", None);
    sandbox.generation(2, "one", Some(&head));
    sandbox
        .flaker(&["--home", "rollback", "-y"])
        .succeeds()
        .has("No commit describes generation 1");
    assert_eq!(sandbox.git(&["rev-parse", "HEAD"]), head);
    sandbox.select(1);
    sandbox.flaker(&["--home", "restore", "-y"]).fails();
}

#[test]
fn a_dying_build_monitor_does_not_end_the_build() {
    let sandbox = Sandbox::new();
    // More output than fits into a pipe, so writing to the closed one is certain.
    sandbox.stub(
        "nix",
        r#"case "$*" in
*print-out-paths*)
    i=0
    while [ $i -lt 5000 ]; do echo "@nix {\"action\":\"msg\",\"msg\":\"line $i\"}" >&2; i=$((i+1)); done
    echo /nix/store/00000000000000000000000000000000-new;;
esac"#,
    );
    sandbox.stub("nom", "exit 3");
    sandbox
        .flaker(&["--home", "build"])
        .succeeds()
        .has("nom stopped early");
}

#[test]
fn an_older_nixos_rebuild_still_activates_the_reviewed_build() {
    let sandbox = Sandbox::new();
    let built = "/nix/store/00000000000000000000000000000000-new";
    sandbox.stub(
        "nix",
        &format!(r#"case "$*" in *print-out-paths*) echo {built};; esac"#),
    );
    sandbox.stub(
        "nixos-rebuild",
        "echo 'usage: nixos-rebuild switch --flake'",
    );
    sandbox.stub("sudo", r#"echo "sudo $*" >> "$LOG""#);
    let activated = sandbox.flaker(&["switch", "-y", "--no-commit"]);
    if fs::metadata("/proc/self").is_ok_and(|meta| std::os::unix::fs::MetadataExt::uid(&meta) == 0)
    {
        return; // As root there is no sudo to record.
    }
    activated.succeeds();
    let log = sandbox.log();
    let calls: Vec<&str> = log.lines().collect();
    assert_eq!(calls.len(), 2, "{log}");
    assert!(
        calls[0].contains("--profile /nix/var/nix/profiles/system"),
        "{log}"
    );
    assert!(calls[0].ends_with(built), "{log}");
    assert!(
        calls[1].ends_with(&format!("{built}/bin/switch-to-configuration switch")),
        "{log}"
    );
    // `test` must not become the default.
    fs::remove_file(sandbox.0.join("log")).unwrap();
    sandbox.flaker(&["test", "-y", "--no-commit"]).succeeds();
    let log = sandbox.log();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(
        log.trim_end().ends_with("switch-to-configuration test"),
        "{log}"
    );
}

#[test]
fn a_failed_build_after_an_update_says_the_lock_changed() {
    let sandbox = Sandbox::new();
    sandbox.stub(
        "nix",
        r#"case "$*" in
*"flake update"*) echo '{"nodes":{"nixpkgs":{"locked":{"rev":"new","type":"github"}},"root":{"inputs":{"nixpkgs":"nixpkgs"}}},"root":"root","version":7}' > flake.lock;;
*print-out-paths*) echo "error: attribute missing" >&2; exit 1;;
esac"#,
    );
    fs::write(
        sandbox.flake().join("flake.lock"),
        r#"{"nodes":{"nixpkgs":{"locked":{"rev":"old","type":"github"}},"root":{"inputs":{"nixpkgs":"nixpkgs"}}},"root":"root","version":7}"#,
    )
    .unwrap();
    sandbox.git(&["add", "-A"]);
    sandbox.git(&["commit", "-q", "-m", "lock"]);
    sandbox
        .flaker(&["--home", "switch", "-u", "-y"])
        .fails()
        .has("flake.lock stays updated")
        .has("restore flake.lock");
}

#[test]
fn options_that_would_be_ignored_stop_the_command() {
    let sandbox = Sandbox::new();
    sandbox
        .flaker(&["switch", "--dry-run", "-y"])
        .fails()
        .has("flaker build");
    sandbox.flaker(&["--home", "boot", "-y"]).fails();
    assert_eq!(sandbox.log(), "", "nothing was built");
}

#[test]
fn a_configuration_in_a_subdirectory_is_restored_alone() {
    let sandbox = Sandbox::new();
    let nested = sandbox.flake().join("nixos");
    fs::create_dir_all(&nested).unwrap();
    let write = |value: &str| {
        fs::write(
            nested.join("flake.nix"),
            format!("{{ outputs = _: {{ homeConfigurations.\"me\" = \"{value}\"; }}; }}\n"),
        )
        .unwrap();
        sandbox.git(&["add", "-A"]);
        sandbox.git(&["commit", "-q", "-m", value]);
        sandbox.git(&["rev-parse", "HEAD"])
    };
    let old = write("old");
    let new = write("new");
    sandbox.generation(1, "old", Some(&old));
    sandbox.generation(2, "new", Some(&new));
    // Unrelated work elsewhere in the repository is neither in the way nor committed.
    fs::write(sandbox.flake().join("notes.txt"), "mine").unwrap();
    sandbox.git(&["add", "notes.txt"]);
    let mut command = sandbox.command(env!("CARGO_BIN_EXE_flaker"));
    run(command
        .arg("-f")
        .arg(&nested)
        .args(["--home", "rollback", "-y"]))
    .succeeds();
    assert!(
        fs::read_to_string(nested.join("flake.nix"))
            .unwrap()
            .contains("old")
    );
    assert_eq!(sandbox.git(&["status", "--porcelain"]), "A  notes.txt");
    assert_eq!(
        sandbox.git(&["show", "--format=", "--name-only", "HEAD"]),
        "nixos/flake.nix"
    );
    assert!(Path::new(&sandbox.flake().join("notes.txt")).exists());
}
