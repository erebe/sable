//! Exercise the real CLI and disk format. Host writes are confined to temporary fixtures.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::symlink,
    path::PathBuf,
    process::{Command, Output, Stdio},
    time::{Duration, SystemTime},
};
use tempfile::{TempDir, tempdir};

struct Fixture {
    dir: TempDir,
    store: PathBuf,
    host: PathBuf,
    bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let f = Self::with_user_manager();
        fake_systemd(&f);
        f
    }

    fn with_user_manager() -> Self {
        let dir = tempdir().unwrap();
        let store = dir.path().join("store");
        let host = dir.path().join("host");
        fs::create_dir(&host).unwrap();
        let bin = dir.path().join("bin");
        Self {
            dir,
            store,
            host,
            bin,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sbl"));
        cmd.env("SANDBOX_ROOT", &self.store)
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"));
        if self.bin.is_dir() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::iter::once(self.bin.clone()).chain(std::env::split_paths(&path));
            cmd.env("PATH", std::env::join_paths(dirs).unwrap())
                .env("SBL_TEST_EXE", env!("CARGO_BIN_EXE_sbl"));
        }
        cmd
    }

    fn service_states(&self, states: &str) {
        fs::write(self.bin.join("systemctl.states"), format!("{states}\n")).unwrap();
    }

    fn service_calls(&self) -> String {
        fs::read_to_string(self.bin.join("systemctl.calls"))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn recorded_args(&self, tool: &str) -> Option<Vec<String>> {
        let args = fs::read_to_string(self.bin.join(format!("{tool}.args"))).ok()?;
        Some(args.split_terminator('\0').map(str::to_owned).collect())
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.command().args(args).output().unwrap();
        success(output)
    }

    fn err(&self, args: &[&str]) -> String {
        let output = self.command().args(args).output().unwrap();
        assert!(!output.status.success(), "unexpected success: {args:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    // Use the layout produced by the shell script, with a temporary host subtree.
    fn populate(&self) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&self.store)
            .unwrap();
        let sandbox = self.store.join("demo");
        let upper = sandbox
            .join("upper")
            .join(self.host.strip_prefix("/").unwrap());
        fs::create_dir_all(&upper).unwrap();
        fs::create_dir(sandbox.join("work")).unwrap();
        fs::write(sandbox.join(".created"), b"").unwrap();
        upper
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn sandbox_root_flag_overrides_the_environment() {
    let f = Fixture::new();
    f.populate();
    assert_eq!(f.ok(&["list"]), "demo\n");
    let other = f.dir.path().join("other");
    let output = f
        .command()
        .arg("--sandbox-root")
        .arg(&other)
        .arg("list")
        .output()
        .unwrap();
    assert_eq!(success(output), "");
    let output = f
        .command()
        .args(["list", "--sandbox-root"])
        .arg(&other)
        .output()
        .unwrap();
    assert_eq!(success(output), "");
    assert!(!other.exists());
}

#[test]
fn profile_option_is_visible_only_in_launch_help() {
    let f = Fixture::new();
    for args in [
        &["--help"][..],
        &["list", "--help"],
        &["layout", "view", "--help"],
        &["diff", "--help"],
        &["merge", "--help"],
        &["remove", "--help"],
        &["stop", "--help"],
        &["logs", "--help"],
    ] {
        let help = f.ok(args);
        let has_profile = help
            .split_whitespace()
            .any(|word| matches!(word.trim_end_matches(','), "-p" | "--profile"));
        assert!(!has_profile, "{help}");
    }
    let help = f.ok(&["launch", "--help"]);
    assert!(help.contains("-p, --profile <NAME_OR_FILE>"), "{help}");
    assert!(help.contains("-d, --detach"), "{help}");
    assert!(!f.ok(&["--help"]).contains("--detach"));
    assert!(f.ok(&["--help"]).contains("sbl launch -d demo my-server"));
}

#[test]
fn list_and_remove_aliases_are_visible_and_work() {
    let help = Fixture::new().ok(&["--help"]);
    for (command, aliases) in [("list", "[alias: ls]"), ("remove", "[aliases: rm, delete]")] {
        assert!(
            help.lines().any(|line| {
                line.split_whitespace().next() == Some(command) && line.contains(aliases)
            }),
            "{help}"
        );
    }
    for remove in ["remove", "rm", "delete"] {
        let f = Fixture::new();
        f.populate();
        assert_eq!(f.ok(&["ls"]), "demo\n");
        f.ok(&[remove, "demo"]);
        assert_eq!(f.ok(&["list"]), "");
    }
}

#[test]
fn stop_and_force_removal_refuse_a_busy_non_service_lock() {
    let f = Fixture::new();
    f.populate();
    let lock = fs::File::create(f.store.join("demo/.lock")).unwrap();
    lock.lock().unwrap();
    for args in [&["stop", "demo"][..], &["rm", "-f", "demo"]] {
        assert!(f.err(args).contains("busy"));
        assert_eq!(f.ok(&["list", "--plain"]), "demo\n");
    }
    assert_eq!(f.service_calls(), "missing missing");
    drop(lock);
    f.ok(&["rm", "--force", "demo"]);
    assert!(!f.store.join("demo").exists());
}

#[test]
fn force_removal_waits_for_stopping_and_hooks_even_with_a_free_lock() {
    // The second lookup rechecks the invocation before any stop request.
    for (states, expected) in [
        (
            "active active stopping hooks hooks gone missing",
            "active active stop stopping hooks hooks gone missing",
        ),
        (
            "stopping stopping hooks gone missing",
            "stopping stopping hooks gone missing",
        ),
        ("hooks hooks gone missing", "hooks hooks gone missing"),
    ] {
        let f = Fixture::new();
        f.populate();
        f.service_states(states);
        f.ok(&["rm", "-f", "demo"]);
        assert_eq!(f.service_calls(), expected);
        assert!(!f.store.join("demo").exists());
    }
}

#[test]
fn force_removal_accepts_deletion_by_a_hook_but_not_an_initially_missing_sandbox() {
    let f = Fixture::new();
    f.populate();
    f.service_states("active active hooks delete");
    f.ok(&["rm", "-f", "demo"]);
    assert_eq!(f.service_calls(), "active active stop hooks delete");
    assert!(!f.store.join("demo").exists());
    f.err(&["rm", "-f", "demo"]);
}

#[test]
fn force_removal_preserves_the_sandbox_on_replacement_or_control_failure() {
    for (states, expected) in [
        ("active replacement", "active replacement"),
        (
            "active active gone replacement",
            "active active stop gone replacement",
        ),
        (
            "active active replacement",
            "active active stop replacement",
        ),
        ("active active error", "active active stop error"),
        ("foreign", "foreign"),
    ] {
        let f = Fixture::new();
        f.populate();
        f.service_states(states);
        f.err(&["rm", "-f", "demo"]);
        assert_eq!(f.service_calls(), expected);
        assert!(f.store.join("demo/upper").is_dir());
    }
}

#[test]
fn piped_and_plain_lists_print_one_name_per_line() {
    let f = Fixture::new();
    assert_eq!(f.ok(&["list", "--plain"]), "");
    f.populate();
    for args in [&["list"][..], &["list", "--plain"], &["ls", "--plain"]] {
        assert_eq!(f.ok(args), "demo\n", "{args:?}");
    }
}

#[test]
fn management_commands_require_subcommand_syntax() {
    let f = Fixture::new();
    f.populate();
    for flag in ["--list", "--ls", "--diff", "--merge", "--remove", "--rm"] {
        let err = f.err(&[flag, "demo"]);
        assert!(
            err.contains(&format!("unexpected argument '{flag}'")),
            "{err}"
        );
    }
    f.err(&["other", "rm", "demo"]);
    assert_eq!(f.ok(&["list"]), "demo\n");
    assert_eq!(f.ok(&["diff", "demo"]), "");
    assert_eq!(f.ok(&["merge", "demo", "-f", "/"]), "nothing to merge\n");
    f.ok(&["rm", "demo"]);
    assert_eq!(f.ok(&["list"]), "");
}

#[test]
fn launch_requires_a_name_before_opening_a_profile_or_store() {
    let f = Fixture::new();
    for args in [
        &["launch"][..],
        &["-p", "missing.yaml"],
        &["launch", "--profile", "missing.yaml"],
    ] {
        assert!(f.err(args).contains("<NAME>"));
    }
    assert!(!f.store.exists());
}

#[test]
fn rejects_ambiguous_commands_and_unsafe_names() {
    let f = Fixture::new();
    for name in [".", "..", "/", "a/b", "../other", ""] {
        for command in ["diff", "merge", "rm"] {
            f.err(&[command, name]);
        }
        f.err(&[name, "true"]);
    }
    f.err(&["merge", "demo", "rm", "demo"]);
    f.err(&["list", "true"]);
    for flag in ["-n", "--name", "--no-net", "--no-dbus"] {
        f.err(&[flag, "demo"]);
        f.err(&["launch", flag, "demo"]);
    }
    f.err(&["list", "--filter", "/"]);
    f.err(&["diff", "demo", "-y"]);
    f.err(&["-f", "true"]);
    f.err(&["--filter", "/", "list"]);
    f.err(&["--filter", "/", "true"]);
    for command in ["diff", "merge"] {
        for path in ["relative", "/some/../path"] {
            let err = f.err(&[command, "demo", "--filter", path]);
            assert!(err.contains("expected an absolute path"));
        }
    }
    assert!(!f.store.exists());
}

#[test]
fn refuses_symlinks_and_locked_sandboxes() {
    let f = Fixture::new();
    f.populate();
    symlink(f.store.join("demo"), f.store.join("alias")).unwrap();
    f.err(&["rm", "alias"]);
    let lock = fs::File::create(f.store.join("demo/.lock")).unwrap();
    lock.lock().unwrap();
    for args in [&["rm", "demo"][..], &["demo", "true"]] {
        assert!(f.err(args).contains("busy"));
    }
    assert_eq!(f.ok(&["list"]), "demo\n");
    assert_eq!(f.ok(&["diff", "demo"]), "");
    drop(lock);
    f.ok(&["rm", "demo"]);
    assert_eq!(f.ok(&["list"]), "");
}

#[test]
fn merge_bypasses_a_busy_lock_with_a_warning() -> std::io::Result<()> {
    let f = Fixture::new();
    let upper = f.populate();
    fs::write(upper.join("file"), "new")?;
    let lock = fs::File::create(f.store.join("demo/.lock"))?;
    lock.lock()?;
    let output = f.command().args(["merge", "demo", "-f", "/"]).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(success(output).contains("merged 1 change(s)"));
    assert!(stderr.contains("continuing without its lock"), "{stderr}");
    assert_eq!(fs::read_to_string(f.host.join("file"))?, "new");
    // Other commands still refuse a busy sandbox.
    assert!(f.err(&["rm", "demo"]).contains("busy"));
    drop(lock);
    // A free lock is still taken, so no warning is printed.
    let output = f
        .command()
        .args(["merge", "demo", "-F", "-f", "/"])
        .output()?;
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    Ok(())
}

#[test]
fn diff_filter_selects_a_directory_or_file_and_defaults_to_root() {
    let f = Fixture::new();
    let upper = f.populate();
    fs::create_dir(f.host.join("project")).unwrap();
    fs::create_dir(upper.join("project")).unwrap();
    for file in ["project/a", "project/b", "project-old"] {
        fs::write(upper.join(file), "new").unwrap();
    }
    let diff = |path: &str| f.ok(&["diff", "demo", "-f", path]);
    let base = f.host.to_str().unwrap();
    let subtree = format!("A {base}/project/a\nA {base}/project/b\n");
    assert_eq!(diff(&format!("{base}/project")), subtree);
    assert_eq!(
        diff(&format!("{base}/project/a")),
        format!("A {base}/project/a\n")
    );
    assert_eq!(diff(&format!("{base}/missing")), "");
    assert_eq!(diff("/"), format!("{subtree}A {base}/project-old\n"));
    assert_eq!(f.ok(&["diff", "demo"]), diff("/"));
    assert_eq!(f.ok(&["diff", "demo", "--plain"]), diff("/"));
}

#[test]
fn merge_filter_selects_a_subtree_and_preserves_other_conflicts() {
    let f = Fixture::new();
    let upper = f.populate();
    let stamp = f.store.join("demo/.created");
    let baseline = SystemTime::UNIX_EPOCH + Duration::from_secs(60);
    fs::File::open(&stamp)
        .unwrap()
        .set_modified(baseline)
        .unwrap();
    fs::create_dir_all(upper.join("project/sub")).unwrap();
    fs::write(upper.join("project/sub/file"), "selected").unwrap();
    fs::write(upper.join("project-old"), "excluded").unwrap();
    fs::write(f.host.join("project-old"), "host").unwrap();

    let prefix = f.host.join("project");
    let output = f.ok(&["merge", "demo", "-f", prefix.to_str().unwrap()]);
    assert!(output.contains("merged 3 change(s)"));
    assert_eq!(
        fs::read_to_string(prefix.join("sub/file")).unwrap(),
        "selected"
    );
    assert_eq!(
        fs::read_to_string(f.host.join("project-old")).unwrap(),
        "host"
    );
    assert_eq!(fs::metadata(stamp).unwrap().modified().unwrap(), baseline);
    assert!(f.err(&["merge", "demo", "-f", "/"]).contains("project-old"));
}

#[test]
fn merge_filter_skips_unrelated_overlay_errors_and_handles_no_matches() {
    let f = Fixture::new();
    let upper = f.populate();
    fs::create_dir(upper.join("unrelated")).unwrap();
    xattr::set(upper.join("unrelated"), "user.overlay.redirect", b"other").unwrap();
    fs::write(upper.join("file"), "selected").unwrap();
    let merge = |name| {
        let path = f.host.join(name);
        f.ok(&["merge", "demo", "--filter", path.to_str().unwrap()])
    };
    assert_eq!(merge("missing"), "nothing to merge\n");
    assert!(!f.host.join("file").exists());
    assert!(merge("file").contains("merged 1 change(s)"));
    assert_eq!(fs::read_to_string(f.host.join("file")).unwrap(), "selected");
    assert!(!f.host.join("unrelated").exists());
}

#[test]
fn filtered_deletion_does_not_replace_an_opaque_parent() {
    let f = Fixture::new();
    let upper = f.populate();
    xattr::set(&upper, "user.overlay.opaque", b"y").unwrap();
    fs::write(f.host.join("keep"), "host").unwrap();
    let target = f.host.join("delete");
    fs::write(&target, "old").unwrap();
    fs::write(upper.join("delete"), "").unwrap();
    xattr::set(upper.join("delete"), "user.overlay.whiteout", b"y").unwrap();

    f.ok(&["merge", "demo", "-f", target.to_str().unwrap(), "-F"]);
    assert!(!target.exists());
    assert_eq!(fs::read_to_string(f.host.join("keep")).unwrap(), "host");
}

#[test]
#[ignore = "requires util-linux script and a pseudo-terminal"]
fn diff_and_merge_offer_an_editable_host_in_the_merge_dialog() -> std::io::Result<()> {
    use std::io::Read;
    let f = Fixture::new();
    populate_saved(&f, None);
    let upper = f
        .store
        .join("demo/upper")
        .join(f.host.strip_prefix("/").unwrap());
    fs::write(upper.join("selected.txt"), "selected")?;
    fs::write(upper.join("other.txt"), "not selected")?;
    let invalid = f.dir.path().join("not-a-directory");
    fs::write(&invalid, "leave intact")?;
    let discarded = f.dir.path().join("discarded");
    for command in ["diff", "merge"] {
        let destination = f.dir.path().join(command);
        let mut browser = Command::new("script")
            .args([
                "-qec",
                "stty rows 28 cols 100; exec timeout 10s \"$SBL_TEST_EXE\" \"$BROWSER_CMD\" demo",
                "/dev/null",
            ])
            .env("SANDBOX_ROOT", &f.store)
            .env("SBL_TEST_EXE", env!("CARGO_BIN_EXE_sbl"))
            .env("BROWSER_CMD", command)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        // Wait for the alternate screen so the terminal is already in raw mode.
        browser.stdout.as_mut().unwrap().read_exact(&mut [0])?;
        // Correct an invalid target, then edit a valid preview before confirming.
        let mut input = browser.stdin.take().unwrap();
        write!(input, "/selected.txt\rM")?;
        for path in [&invalid, &discarded] {
            write!(input, "\x1b[200~{}\x1b[201~\r", path.display())?;
        }
        write!(input, "e\x1b[200~{}\x1b[201~\ryq", destination.display())?;
        drop(input);
        success(browser.wait_with_output()?);
        assert_eq!(fs::read_to_string(&invalid)?, "leave intact");
        assert!(!discarded.exists());
        assert_eq!(
            fs::read_to_string(destination.join("selected.txt"))?,
            "selected"
        );
        assert!(!destination.join("other.txt").exists());
        assert!(!f.host.join("selected.txt").exists());
    }
    Ok(())
}

#[test]
fn checks_conflicts_and_requires_a_filter() {
    let f = Fixture::new();
    let upper = f.populate();
    let file = f.host.join("file name");
    fs::write(&file, "host").unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    fs::write(upper.join("file name"), "edit").unwrap();
    fs::write(upper.join("another"), "new").unwrap();
    assert!(
        f.err(&["merge", "demo", "-f", "/"])
            .contains("nothing merged")
    );
    f.err(&["merge", "demo", "-f"]);
    for args in [&["merge", "demo"][..], &["merge", "demo", "--force"]] {
        assert!(f.err(args).contains("--filter <PATH>"));
    }
    for removed in ["-y", "--yes", "--unsafe-ignore-lock"] {
        f.err(&["merge", "demo", "-f", "/", removed]);
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "host");
    assert!(!f.host.join("another").exists());
    f.ok(&["merge", "demo", "-F", "-f", "/"]);
    assert_eq!(fs::read_to_string(file).unwrap(), "edit");
    assert_eq!(fs::read_to_string(f.host.join("another")).unwrap(), "new");
}

#[test]
fn added_directories_without_content_are_omitted() {
    let f = Fixture::new();
    let upper = f.populate();
    for dir in ["empty", "nested/a/b", "full", "gone", "opaque"] {
        fs::create_dir_all(upper.join(dir)).unwrap();
    }
    fs::write(upper.join("full/file"), "new").unwrap();
    // A whiteout in a new directory has nothing to delete on the host.
    fs::write(upper.join("gone/deleted"), "").unwrap();
    xattr::set(upper.join("gone/deleted"), "user.overlay.whiteout", b"y").unwrap();
    // An empty opaque directory still replaces the host's content.
    fs::create_dir(f.host.join("opaque")).unwrap();
    fs::write(f.host.join("opaque/old"), "host").unwrap();
    xattr::set(upper.join("opaque"), "user.overlay.opaque", b"y").unwrap();
    let host = f.host.display();
    assert_eq!(
        f.ok(&["diff", "demo", "--plain"]),
        format!("A {host}/full/\nA {host}/full/file\nR {host}/opaque/\n")
    );
    f.ok(&["merge", "demo", "-f", "/"]);
    assert_eq!(fs::read_to_string(f.host.join("full/file")).unwrap(), "new");
    for dir in ["empty", "nested", "gone"] {
        assert!(!f.host.join(dir).exists(), "{dir}");
    }
    assert!(!f.host.join("opaque/old").exists());
}

#[test]
fn distinguishes_opaque_directories_from_whiteout_hints() {
    let f = Fixture::new();
    let upper = f.populate();
    for name in ["opaque", "normal"] {
        fs::create_dir(f.host.join(name)).unwrap();
        fs::create_dir(upper.join(name)).unwrap();
    }
    xattr::set(upper.join("opaque"), "user.overlay.opaque", b"y").unwrap();
    xattr::set(upper.join("normal"), "user.overlay.opaque", b"x").unwrap();
    let deleted = upper.join("normal/deleted");
    fs::write(&deleted, "").unwrap();
    xattr::set(&deleted, "user.overlay.whiteout", b"y").unwrap();
    let diff = f.ok(&["diff", "demo"]);
    assert_eq!(
        diff,
        format!(
            "D {}/normal/deleted\nR {}/opaque/\n",
            f.host.display(),
            f.host.display()
        )
    );
    xattr::set(upper.join("normal"), "user.overlay.redirect", b"other").unwrap();
    assert!(
        f.err(&["merge", "demo", "-F", "-f", "/"])
            .contains("redirect")
    );
    assert!(f.host.join("opaque").exists());
}

#[test]
fn replaces_links_without_changing_their_targets() {
    let f = Fixture::new();
    let external = f.dir.path().join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("untouched"), "intact").unwrap();
    symlink(&external, f.host.join("link")).unwrap();
    let upper = f.populate();
    fs::write(upper.join("link"), "replacement").unwrap();
    symlink("link", upper.join("other")).unwrap();
    f.ok(&["merge", "demo", "-f", "/"]);
    assert_eq!(
        fs::read_to_string(f.host.join("other")).unwrap(),
        "replacement"
    );
    assert_eq!(
        fs::read_to_string(external.join("untouched")).unwrap(),
        "intact"
    );
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn named_run_preserves_arguments_and_exit_status() {
    let f = Fixture::with_user_manager();
    let output = f
        .command()
        .args([
            "demo",
            "sh",
            "-c",
            r#"printf '%s' "$SANDBOX $1 $2"; exit 42"#,
            "sh",
            "--list",
            "a b",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(
        output.stdout,
        format!("{}/demo --list a b", f.store.display()).as_bytes()
    );
    assert_eq!(f.ok(&["list"]), "demo\n");
    f.ok(&["rm", "demo"]);
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn named_sandbox_holds_lock_until_the_command_exits() {
    let f = Fixture::with_user_manager();
    let mut child = f
        .command()
        .args(["launch", "demo", "sh", "-c", "echo ready; read line"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "ready\n");
    assert!(f.err(&["rm", "demo"]).contains("busy"));
    assert!(f.err(&["demo", "-p", "missing.yaml"]).contains("busy"));
    writeln!(child.stdin.take().unwrap(), "done").unwrap();
    assert!(child.wait().unwrap().success());
    f.ok(&["rm", "demo"]);
}

#[test]
fn remove_runs_the_saved_post_delete_hook_after_deleting_the_sandbox() {
    let f = Fixture::new();
    f.populate();
    let marker = f.dir.path().join("removed");
    let empty = "{entries: [], excluded_roots: []}";
    fs::write(
        f.store.join("demo/config.yaml"),
        format!(
            "mounts: {empty}\nprofile: {empty}\nno_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n\
             hooks:\n  post_delete: [[sh, -c, 'test ! -e \"$SANDBOX\" && echo \"$SABLE_HOOK $SANDBOX_NAME\" > \"$0\"', '{}']]\n",
            marker.display()
        ),
    )
    .unwrap();
    f.ok(&["rm", "demo"]);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "post_delete demo\n");
    assert!(!f.store.join("demo").exists());
}

#[test]
fn invalid_saved_hook_blocks_reopen_but_not_removal() {
    let f = Fixture::new();
    populate_saved(&f, None);
    let marker = f.dir.path().join("ran");
    let path = f.store.join("demo/config.yaml");
    let mut config = fs::read_to_string(&path).unwrap();
    config.push_str(&format!(
        "hooks:\n  post_delete: [[touch, '{}'], []]\n",
        marker.display()
    ));
    fs::write(&path, &config).unwrap();

    let error = f.err(&["demo", "true"]);
    assert!(
        error.contains("saved command must name a program"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), config);

    let output = f.command().args(["rm", "demo"]).output().unwrap();
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{warning}");
    assert!(
        warning.contains("Not running the post_delete hook"),
        "{warning}"
    );
    assert!(!marker.exists());
    assert!(!f.store.join("demo").exists());
}

#[test]
fn remove_reports_a_failing_hook_command_and_runs_the_next_ones() {
    let f = Fixture::new();
    f.populate();
    let marker = f.dir.path().join("next");
    let empty = "{entries: [], excluded_roots: []}";
    fs::write(
        f.store.join("demo/config.yaml"),
        format!(
            "mounts: {empty}\nprofile: {empty}\nno_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n\
             hooks: {{post_delete: [[sh, -c, 'exit 3'], [touch, '{}']]}}\n",
            marker.display()
        ),
    )
    .unwrap();
    let output = f.command().args(["rm", "demo"]).output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("post_delete hook command sh failed"));
    assert!(marker.exists());
    assert!(!f.store.join("demo").exists());
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn launch_and_stop_hooks_run_on_the_host_around_the_program() {
    let f = Fixture::with_user_manager();
    let log = f.dir.path().join("hooks.log");
    let profile = f.dir.path().join("hooks.yaml");
    // Hooks run outside the sandbox, where the log is a host path. The stop hook
    // takes the lock, so it proves the sandbox was released first.
    fs::write(
        &profile,
        format!(
            r#"
match_name: '.*'
hooks:
  post_launch:
    - [sh, -c, 'test -d /proc/$SANDBOX_PID && echo "$SABLE_HOOK $SANDBOX_NAME" >> "$0"', '{log}']
  post_stop:
    - [sh, -c, 'echo "$SABLE_HOOK $SANDBOX_EXIT_STATUS" >> "$0"', '{log}']
    - ['{sbl}', rm, demo]
"#,
            log = log.display(),
            sbl = env!("CARGO_BIN_EXE_sbl"),
        ),
    )
    .unwrap();
    let output = f
        .command()
        .args([
            "demo",
            "-p",
            profile.to_str().unwrap(),
            "sh",
            "-c",
            "sleep 0.5; exit 4",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "post_launch demo\npost_stop 4\n"
    );
    assert!(!f.store.join("demo").exists());
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn stop_signal_reaches_the_program_and_sbl_waits_for_its_cleanup() {
    use rustix::process::{Pid, Signal, kill_process};
    let f = Fixture::with_user_manager();
    let mut child = f
        .command()
        .args([
            "launch",
            "demo",
            "sh",
            "-c",
            "trap 'echo cleaned up; exit 3' TERM; echo ready; while :; do sleep 0.1; done",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    // Signal sbl alone, as 'sbl stop' does through systemd.
    let pid = Pid::from_raw(child.id() as i32).unwrap();
    kill_process(pid, Signal::TERM).unwrap();
    line.clear();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "cleaned up\n");
    assert_eq!(child.wait().unwrap().code(), Some(3));
    f.ok(&["rm", "demo"]);
}

#[test]
#[ignore = "requires the checkout to be on an overlay-compatible filesystem outside /tmp"]
fn named_sandbox_round_trip() {
    let f = Fixture::with_user_manager();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let host = dir.path();
    fs::write(host.join("delete"), "old").unwrap();
    fs::write(host.join("modify"), "old").unwrap();
    fs::create_dir(host.join("replace")).unwrap();
    fs::write(host.join("replace/old"), "old").unwrap();
    let run = |cmd: &str| {
        success(
            f.command()
                .current_dir(host)
                .args(["demo", "sh", "-ec", cmd, "sh"])
                .arg(f.store.join("demo"))
                .output()
                .unwrap(),
        )
    };
    run(r#"
        test "$(findmnt -rn -o FSTYPE -T .)" = overlay
        test "$SANDBOX" = "$1"
        test ! -e "$SANDBOX"
        printf new > modify
        printf added > 'new file'
        unlink delete
        unlink replace/old
        rmdir replace
        mkdir replace
        printf new > replace/new
    "#);
    assert_eq!(run("cat modify"), "new");
    assert_eq!(fs::read_to_string(host.join("modify")).unwrap(), "old");
    assert!(host.join("delete").exists());
    let diff = f.ok(&["diff", "demo"]);
    let path = host.display();
    assert_eq!(
        diff,
        format!(
            "D {path}/delete\nM {path}/modify\nA {path}/new file\nR {path}/replace/\nA {path}/replace/new\n"
        )
    );
    f.ok(&["merge", "demo", "-f", "/"]);
    assert_eq!(fs::read_to_string(host.join("modify")).unwrap(), "new");
    assert!(!host.join("delete").exists());
    assert!(host.join("replace/new").exists());
    assert!(!host.join("replace/old").exists());
    f.ok(&["rm", "demo"]);
}

#[test]
#[ignore = "requires an overlay-compatible filesystem outside /tmp"]
fn auto_mount_policy_persists_and_leaves_extra_mounts_alone() {
    let f = Fixture::with_user_manager();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let profile = f.dir.path().join("auto.yaml");
    let file = dir.path().join("note");
    for mode in ["overlay", "ro-bind", "bind"] {
        fs::write(&file, "host").unwrap();
        fs::write(
            &profile,
            format!(
                "match_name: '.*'
layout:
  auto:
    type: {mode}
  extra:
    - type: ro-bind
      src: {}
      dst: /explicit
",
                dir.path().display()
            ),
        )
        .unwrap();
        let run = |first: bool, script: &str| {
            let mut cmd = f.command();
            cmd.current_dir(dir.path()).arg(mode);
            if first {
                cmd.arg("-p").arg(&profile);
            }
            success(cmd.args(["sh", "-ec", script]).output().unwrap())
        };
        let write = if mode == "ro-bind" {
            "if printf changed > note; then exit 1; fi"
        } else {
            "printf changed > note"
        };
        run(true, write);
        fs::remove_file(&profile).unwrap();
        assert_eq!(
            run(false, "if touch /explicit/other; then exit 1; fi; cat note"),
            if mode == "ro-bind" { "host" } else { "changed" }
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            if mode == "bind" { "changed" } else { "host" }
        );
        assert_eq!(f.ok(&["diff", mode]).is_empty(), mode != "overlay");
    }
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn auto_root_maps_host_paths_to_sandbox_root_and_survives_reopen() {
    let f = Fixture::with_user_manager();
    let project = f.host.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(f.host.join("marker"), "from root").unwrap();
    fs::write(f.host.join("hidden"), "private").unwrap();
    symlink("project/note", f.host.join("link")).unwrap();
    let file = f.dir.path().join("root.yaml");
    // Supply just the tools and libraries required by the test shell.
    let tools = ["/bin", "/lib", "/lib64", "/usr"]
        .into_iter()
        .filter(|path| std::path::Path::new(path).exists())
        .collect::<Vec<_>>()
        .join(", ");
    for mode in ["overlay", "ro-bind", "bind"] {
        fs::write(project.join("note"), "original").unwrap();
        fs::write(
            &file,
            format!(
                "match_name: '.*'
layout:
  auto:
    root: '{}'
    type: {mode}
  hide:
    src: '{}/hidden'
  extra:
    - type: ro-bind
      src: [{tools}]
",
                f.host.display(),
                f.host.display()
            ),
        )
        .unwrap();
        let run = |first: bool, script: &str| {
            let mut cmd = f.command();
            cmd.arg(mode);
            if first {
                cmd.arg("-p").arg(&file).current_dir(&project);
            }
            success(cmd.args(["/bin/sh", "-ec", script]).output().unwrap())
        };
        let check = r#"
            test "$PWD" = /project
            test "$(cat /marker)" = "from root"
            test "$(cat /link)" = original
            test ! -e /hidden
            test ! -e /etc/passwd
        "#;
        let write = if mode == "ro-bind" {
            "if printf changed > note; then exit 1; fi"
        } else {
            "printf changed > note"
        };
        run(true, &format!("{check}\n{write}"));
        fs::remove_file(&file).unwrap();
        assert_eq!(
            run(false, "test \"$PWD\" = /; cat /project/note"),
            if mode == "ro-bind" {
                "original"
            } else {
                "changed"
            }
        );
        assert_eq!(
            fs::read_to_string(project.join("note")).unwrap(),
            if mode == "bind" {
                "changed"
            } else {
                "original"
            }
        );
        if mode == "overlay" {
            assert_eq!(
                f.ok(&["diff", mode]),
                format!("M {}/note\n", project.display())
            );
            f.ok(&["merge", mode, "-f", "/"]);
            assert_eq!(fs::read_to_string(project.join("note")).unwrap(), "changed");
        }
    }
}

#[test]
fn containers_without_network_are_rejected_before_creating_a_sandbox() {
    let f = Fixture::new();
    let profile = f.dir.path().join("offline.yaml");
    fs::write(
        &profile,
        "match_name: '.*'\ncontainers: true\nno_net: true\n",
    )
    .unwrap();
    let err = f.err(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    assert!(err.contains("containers and no_net"), "{err}");
    assert!(!f.store.join("demo").exists());
}

#[test]
#[ignore = "requires Bubblewrap, OverlayFS, Podman, newuidmap and subordinate IDs"]
fn the_podman_service_maps_subordinate_ids_and_stops_with_the_sandbox() {
    let f = Fixture::with_user_manager();
    let profile = f.dir.path().join("containers.yaml");
    fs::write(&profile, "match_name: '.*'\ncontainers: true\n").unwrap();
    let check = r#"
        test "$CONTAINER_HOST" = unix:///run/sable/containers/podman.sock
        test "$DOCKER_HOST" = "$CONTAINER_HOST"
        ! touch /run/sable/containers/x 2>/dev/null
        podman --remote info --format '{{range .Host.IDMappings.UIDMap}}{{.ContainerID}} {{end}}'
    "#;
    let mappings = f.ok(&["demo", "-p", profile.to_str().unwrap(), "sh", "-ec", check]);
    // Root, then the subordinate range: more than the single ID of an unmapped namespace.
    assert!(mappings.split_whitespace().count() > 1, "{mappings}");

    // The service and its containers end with the launch.
    let containers = f.store.join("demo/containers");
    let left = Command::new("pgrep")
        .arg("-f")
        .arg(&containers)
        .output()
        .unwrap();
    assert!(
        left.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&left.stdout)
    );

    // A reopen starts a new service on the same storage.
    f.ok(&["demo", "podman", "--remote", "info"]);
    f.ok(&["rm", "demo"]);
    assert!(!containers.exists());
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn subid_files_appear_empty_and_read_only_without_changing_the_overlay() {
    let f = Fixture::with_user_manager();
    let etc = f.host.join("etc");
    fs::create_dir(&etc).unwrap();
    for file in ["subuid", "subgid"] {
        fs::write(etc.join(file), "ada:100000:65536\n").unwrap();
    }
    let tools = ["/bin", "/lib", "/lib64", "/usr"]
        .into_iter()
        .filter(|path| std::path::Path::new(path).exists())
        .collect::<Vec<_>>()
        .join(", ");
    let profile = f.dir.path().join("subids.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
layout:
  auto:
    root: '{}'
    type: overlay
  extra:
    - type: ro-bind
      src: [{tools}]
",
            f.host.display()
        ),
    )
    .unwrap();
    let check = r#"
        for file in /etc/subuid /etc/subgid; do
            test -f "$file"
            test ! -s "$file"
            if printf x 2>/dev/null >"$file"; then exit 1; fi
        done
    "#;
    f.ok(&[
        "demo",
        "-p",
        profile.to_str().unwrap(),
        "/bin/sh",
        "-ec",
        check,
    ]);
    f.ok(&["demo", "/bin/sh", "-ec", check]);
    let diff = f.ok(&["diff", "demo"]);
    assert!(!diff.contains("/etc/sub"), "{diff}");
    assert_eq!(
        fs::read_to_string(etc.join("subuid")).unwrap(),
        "ada:100000:65536\n"
    );
}

#[test]
#[ignore = "requires an overlay-compatible filesystem outside /tmp"]
fn automatic_bind_rejects_copying_a_file_onto_itself() {
    let f = Fixture::with_user_manager();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().join("note");
    fs::write(&file, "original").unwrap();
    let profile = f.dir.path().join("copy.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
layout:
  auto:
    type: bind
  extra:
    - type: file
      src: {}
",
            file.display()
        ),
    )
    .unwrap();
    let err = f.err(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    assert!(err.contains("would truncate its source"), "{err}");
    assert_eq!(fs::read_to_string(file).unwrap(), "original");
    assert!(!f.store.exists());
}

/// Select a profile that shares the whole runtime directory for a new sandbox `name`.
fn share_dbus(f: &Fixture, name: &str) {
    let profiles = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&profiles).unwrap();
    let yaml = format!("match_name: '^{name}$'\ndbus: {{enabled: true}}");
    fs::write(profiles.join("dbus.yaml"), yaml).unwrap();
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn session_mounts_do_not_restore_the_sandbox_store() {
    let f = Fixture::with_user_manager();
    // The shared bus binds the whole runtime directory, which holds the store here.
    share_dbus(&f, "shared");
    let err = f
        .command()
        .env("XDG_RUNTIME_DIR", f.dir.path())
        .args(["shared", "true"])
        .output()
        .unwrap();
    assert!(!err.status.success());
    let err = String::from_utf8_lossy(&err.stderr);
    assert!(err.contains("would expose the hidden path"), "{err}");
    // Without the bus, only desktop entries are shared below a private directory.
    for _ in 0..2 {
        success(
            f.command()
                .env("XDG_RUNTIME_DIR", f.dir.path())
                .args([
                    "demo",
                    "sh",
                    "-ec",
                    r#"
                    test ! -e "$XDG_RUNTIME_DIR/host"
                    test ! -e "$1"
                    test ! -e "$SANDBOX"
                "#,
                    "sh",
                ])
                .arg(&f.store)
                .output()
                .unwrap(),
        );
    }
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn hide_excludes_paths_from_discovery_and_survives_reopen() {
    let f = Fixture::with_user_manager();
    let file = f.dir.path().join("hide.yaml");
    fs::write(
        &file,
        "match_name: '.*'
layout:
  hide:
    src: [/var, /boot, /mnt, /srv, /workspaces, /sys, /etc/ssh/ssh_config.d]
  extra:
    - type: ro-bind
      src: /var
      dst: /explicit
",
    )
    .unwrap();
    let check = r#"
        for path in /boot /mnt /srv /workspaces /var /sys /etc/ssh/ssh_config.d; do
            test ! -e "$path"
        done
        test -d /explicit
    "#;
    f.ok(&["demo", "-p", file.to_str().unwrap(), "sh", "-ec", check]);
    fs::remove_file(file).unwrap();
    f.ok(&["demo", "sh", "-ec", check]);
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn only_allowed_host_variables_and_the_profile_environment_reach_the_sandbox() {
    let f = Fixture::with_user_manager();
    let file = f.dir.path().join("env.yaml");
    fs::write(
        &file,
        r#"
match_name: '.*'
inherit_env: [SBL_INHERITED]
env:
  key: "value"
  EDITOR: nvim
  SBL_TEST: override
  LANG: C
  SBL_LITERAL: '$HOME a=b=c'
  SBL_EMPTY: ""
  SANDBOX: ignored
  SANDBOX_NAME: ignored
"#,
    )
    .unwrap();
    let run = |first: bool, inherited: &str| {
        let mut cmd = f.command();
        cmd.env("SBL_TEST", inherited)
            .env("SBL_INHERITED", inherited)
            .env("SBL_HIDDEN", inherited)
            .env("LANG", "en_US.UTF-8")
            .env("LC_TIME", "C.UTF-8")
            .env_remove("SBL_EMPTY")
            .arg("demo");
        if first {
            cmd.arg("-p").arg(&file);
        }
        success(
            cmd.args([
                "sh",
                "-ec",
                r#"
            test "$SANDBOX" = "$1"
            test "$SANDBOX_NAME" = demo
            test "$key" = value
            test "$EDITOR" = nvim
            test "$SBL_TEST" = override
            test "$SBL_LITERAL" = '$HOME a=b=c'
            test "${SBL_EMPTY-unset}" = ''
            test "$LANG" = C
            test "$LC_TIME" = C.UTF-8
            test "${SBL_HIDDEN-unset}" = unset
            printf %s "$SBL_INHERITED"
        "#,
                "sh",
            ])
            .arg(f.store.join("demo"))
            .output()
            .unwrap(),
        )
    };
    assert_eq!(run(true, "host-first"), "host-first");
    fs::remove_file(file.as_path()).unwrap();
    assert_eq!(run(false, "host-second"), "host-second");
    let saved = fs::read_to_string(f.store.join("demo/config.yaml")).unwrap();
    assert!(saved.lines().any(|line| line == "mounts:"));
    // The saved exec includes the script that reads SBL_INHERITED.
    #[derive(serde::Deserialize)]
    struct Saved {
        env: std::collections::BTreeMap<String, String>,
    }
    let saved: Saved = serde_saphyr::from_str(&saved).unwrap();
    assert!(!saved.env.contains_key("SBL_INHERITED"));
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn network_is_shared_and_dbus_hidden_by_default_and_both_survive_reopen() {
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::with_user_manager();
    let runtime = tempfile::tempdir_in("/tmp").unwrap();
    let _bus = UnixListener::bind(runtime.path().join("bus")).unwrap();
    let host_net = fs::read_link("/proc/self/ns/net").unwrap();
    let profiles = fixture.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&profiles).unwrap();
    let profile = profiles.join("dev.yaml");
    for (name, yaml, private_net, hidden_bus) in [
        (
            "explicit",
            Some("no_net: false\ndbus: {enabled: false}"),
            false,
            true,
        ),
        ("network", Some("no_net: true"), true, true),
        ("dbus", Some("dbus: {enabled: true}"), false, false),
        (
            "both",
            Some("no_net: true\ndbus: {enabled: true}"),
            true,
            false,
        ),
        ("default", Some("layout: {}"), false, true),
        ("no-profile", None, false, true),
    ] {
        for first_launch in [true, false] {
            let mut cmd = fixture.command();
            if first_launch {
                cmd.arg(name);
                if let Some(yaml) = yaml {
                    fs::write(&profile, format!("match_name: '.*'\n{yaml}")).unwrap();
                    cmd.args(["-p", "dev"]);
                }
            } else {
                if yaml.is_some() {
                    fs::remove_file(&profile).unwrap();
                }
                cmd.args(["launch", name]);
            }
            let out = success(
                cmd.env("XDG_RUNTIME_DIR", runtime.path())
                    .env("SANDBOX_NO_NET", "1")
                    .env("SANDBOX_NO_DBUS", "1")
                    .args([
                        "sh",
                        "-ec",
                        r#"
                        readlink /proc/self/ns/net
                        if test -S "$XDG_RUNTIME_DIR/bus"; then echo visible; else echo hidden; fi
                    "#,
                    ])
                    .output()
                    .unwrap(),
            );
            let (network, bus) = out.trim().split_once('\n').unwrap();
            assert_eq!(
                std::path::Path::new(network) != host_net,
                private_net,
                "{name}"
            );
            assert_eq!(bus == "hidden", hidden_bus, "{name}");
        }
        fixture.ok(&["rm", name]);
    }
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn exposed_layout_describes_the_mounts_read_only_and_survives_reopen() {
    let fixture = Fixture::with_user_manager();
    let profiles = fixture.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&profiles).unwrap();
    let profile = profiles.join("dev.yaml");
    let shared = fixture.host.join("shared");
    fs::create_dir(&shared).unwrap();
    let shared = shared.to_str().unwrap();
    let script = r#"
        test "$SANDBOX_LAYOUT" = /run/sable/layout
        ! echo x 2>/dev/null >"$SANDBOX_LAYOUT"
        cat "$SANDBOX_LAYOUT"
    "#;
    for (name, expose) in [("exposed", true), ("plain", false)] {
        fs::write(
            &profile,
            format!(
                "match_name: '.*'\nexpose_layout: {expose}\n\
                 layout:\n  extra:\n    - {{type: bind, src: {shared}, dst: /mnt/shared}}\n"
            ),
        )
        .unwrap();
        let mut launches = vec![fixture.command()];
        launches[0].args([name, "-p", "dev"]);
        launches.push(fixture.command());
        launches[1].args(["launch", name]);
        for (first_launch, mut cmd) in [true, false].into_iter().zip(launches) {
            if !first_launch {
                fs::remove_file(&profile).unwrap();
            }
            let out = cmd.args(["sh", "-ec", script]).output().unwrap();
            if !expose {
                assert!(!out.status.success(), "no layout file without the option");
                continue;
            }
            let layout = success(out);
            let store = fixture.store.to_str().unwrap();
            for line in [
                "network  shared".to_owned(),
                format!("hidden   {store}"),
                "tmpfs    /run".to_owned(),
                format!("bind     /mnt/shared  {shared}"),
            ] {
                assert!(
                    layout
                        .lines()
                        .any(|l| l.split_whitespace().eq(line.split_whitespace())),
                    "{line} missing from\n{layout}"
                );
            }
        }
        fixture.ok(&["rm", name]);
    }
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn new_sandbox_without_program_starts_the_shell() {
    let f = Fixture::with_user_manager();
    let profiles = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&profiles).unwrap();
    fs::write(
        profiles.join("dev.yaml"),
        "match_name: '.*'\nlayout:\n  extra: [{type: tmpfs, dst: /dev-work}]",
    )
    .unwrap();
    for (args, shell, expected) in [
        (&["demo", "-p", "dev"][..], "/bin/bash", "/bin/bash"),
        (&["launch", "another", "-p", "dev"], "", "/bin/sh"),
    ] {
        let mut child = f
            .command()
            .args(args)
            .env("SHELL", shell)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"test -d /dev-work && echo \"$0\"\n")
            .unwrap();
        assert_eq!(success(child.wait_with_output().unwrap()).trim(), expected);
    }
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn profile_exec_and_ch_dir_apply_without_a_program_and_survive_reopen() {
    let f = Fixture::with_user_manager();
    let file = f.dir.path().join("exec.yaml");
    fs::write(
        &file,
        r#"
match_name: '.*'
ch_dir: /exec-work
exec: [sh, -c, 'printf "%s %s" "$PWD" "$0"', from-profile]
layout:
  extra: [{type: tmpfs, dst: /exec-work}]
"#,
    )
    .unwrap();
    assert_eq!(
        f.ok(&["demo", "-p", file.to_str().unwrap()]),
        "/exec-work from-profile"
    );
    fs::remove_file(&file).unwrap();
    // The saved settings apply on reopen. A command-line program replaces exec but keeps ch_dir.
    assert_eq!(f.ok(&["demo"]), "/exec-work from-profile");
    assert_eq!(
        f.ok(&["demo", "sh", "-c", "printf %s \"$PWD\""]),
        "/exec-work"
    );
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn reopening_without_a_program_runs_the_one_given_at_creation() {
    let f = Fixture::with_user_manager();
    let profiles = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&profiles).unwrap();
    fs::write(
        profiles.join("dev.yaml"),
        "match_name: '.*'\nexec: [sh, -c, 'printf profile']",
    )
    .unwrap();
    let created = ["demo", "sh", "-c", "printf %s \"$0\"", "from creation"];
    assert_eq!(f.ok(&created), "from creation");
    assert_eq!(f.ok(&["demo"]), "from creation");
    // A later program runs once without replacing the saved one.
    assert_eq!(f.ok(&["demo", "sh", "-c", "printf other"]), "other");
    assert_eq!(f.ok(&["demo"]), "from creation");
    // Without a program at creation, the profile's exec is saved instead.
    assert_eq!(f.ok(&["another"]), "profile");
    assert_eq!(f.ok(&["another"]), "profile");
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn runtime_layout_preserves_desktop_access_and_shares_bus_on_request() {
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::with_user_manager();
    let runtime = tempfile::tempdir_in("/tmp").unwrap();
    let _bus = UnixListener::bind(runtime.path().join("bus")).unwrap();
    let _wayland = UnixListener::bind(runtime.path().join("wayland-0")).unwrap();

    share_dbus(&fixture, "shared");
    let dconf = runtime.path().join("dconf");
    let jetbrains = runtime.path().join("jb.station.ij.68.sock");
    for shared in [true, false] {
        fs::write(runtime.path().join("shared"), "host").unwrap();
        fs::create_dir_all(&dconf).unwrap();
        fs::write(dconf.join("user"), "host").unwrap();
        let _ = fs::remove_file(&jetbrains);
        let mut cmd = fixture.command();
        cmd.env("XDG_RUNTIME_DIR", runtime.path());
        cmd.arg(if shared { "shared" } else { "private" });
        let output = cmd
            .args([
                "sh",
                "-ec",
                r#"
            test -S "$XDG_RUNTIME_DIR/wayland-0"
            test "$(stat -c %a "$XDG_RUNTIME_DIR")" = 700
            if test -S "$XDG_RUNTIME_DIR/bus"; then
                test "$(cat "$XDG_RUNTIME_DIR/dconf/user")" = host
                echo changed > "$XDG_RUNTIME_DIR/shared"
            else
                test ! -e "$XDG_RUNTIME_DIR/shared"
                test ! -e "$XDG_RUNTIME_DIR/dconf"
            fi
            touch "$XDG_RUNTIME_DIR/jb.station.ij.68.sock"
            mkdir -p "$XDG_RUNTIME_DIR/dconf"
            echo sandbox > "$XDG_RUNTIME_DIR/dconf/user"
            if test -S "$XDG_RUNTIME_DIR/bus"; then echo visible; else echo hidden; fi
        "#,
            ])
            .output()
            .unwrap();
        assert_eq!(
            success(output).trim(),
            if shared { "visible" } else { "hidden" }
        );
        // With the bus, writes reach the host. Without it, they stay in the run.
        let (written, user) = if shared {
            ("changed\n", "sandbox\n")
        } else {
            ("host", "host")
        };
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        assert_eq!(read(runtime.path().join("shared")), written);
        assert_eq!(read(dconf.join("user")), user);
        assert_eq!(jetbrains.exists(), shared);
    }
    fixture.ok(&["rm", "shared"]);
    fixture.ok(&["rm", "private"]);
}

#[test]
fn a_program_override_does_not_bypass_invalid_saved_exec() {
    let f = Fixture::new();
    populate_saved(&f, Some(""));
    let error = f.err(&["demo", "true"]);
    assert!(error.contains("config.yaml"), "{error}");
    assert!(
        error.contains("saved command must name a program"),
        "{error}"
    );
}

#[test]
fn damaged_or_missing_config_does_not_silently_expose_default_mounts() {
    let f = Fixture::new();
    f.populate();
    let path = f.store.join("demo/config.yaml");
    assert!(f.err(&["demo", "true"]).contains("config.yaml"));
    let profile = f.dir.path().join("default.yaml");
    fs::write(&profile, "match_name: '.*'\nlayout: {}").unwrap();
    let err = f.err(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    assert!(err.contains("config.yaml"), "{err}");
    assert!(!path.exists());
    fs::write(&path, "broken").unwrap();
    let err = f.err(&["demo", "-p", "ignored.yaml", "true"]);
    assert!(err.contains("reading sandbox config"), "{err}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
    fs::remove_file(&path).unwrap();
    symlink(f.store.join("demo/.created"), &path).unwrap();
    assert!(f.err(&["demo", "true"]).contains("config.yaml"));
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn reopening_rechecks_saved_bind_sources() {
    let f = Fixture::with_user_manager();
    fs::write(f.host.join("note"), "from host").unwrap();
    let profile = f.dir.path().join("bind.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'\nlayout:\n  extra: [{{type: ro-bind, src: {}, dst: /from-host}}]",
            f.host.display()
        ),
    )
    .unwrap();
    f.ok(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    fs::remove_file(profile).unwrap();
    assert_eq!(f.ok(&["demo", "cat", "/from-host/note"]), "from host");
    fs::remove_file(f.host.join("note")).unwrap();
    fs::remove_dir(&f.host).unwrap();
    assert!(f.err(&["demo", "true"]).contains("opening profile source"));
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn reopening_rechecks_file_copy_destinations() {
    let f = Fixture::with_user_manager();
    let profile = f.dir.path().join("copy.yaml");
    let source = f.dir.path().join("source");
    fs::write(&source, "original").unwrap();
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
layout:
  extra:
    - {{type: bind, src: {}, dst: /shared}}
    - {{type: file, src: {}, dst: /shared/copy}}",
            f.host.display(),
            source.display()
        ),
    )
    .unwrap();
    f.ok(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    fs::remove_file(f.host.join("copy")).unwrap();
    fs::hard_link(&source, f.host.join("copy")).unwrap();
    assert!(
        f.err(&["demo", "true"])
            .contains("would truncate its source")
    );
    assert_eq!(fs::read_to_string(source).unwrap(), "original");
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn first_matching_profile_wins_only_on_creation() {
    let f = Fixture::with_user_manager();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(dir.join("00-directory.yaml")).unwrap();
    fs::write(dir.join("00-not-a-profile.txt"), "invalid").unwrap();
    fs::write(
        dir.join("01-manual.yaml"),
        "match_name: '^manual$'\nlayout:\n  extra: [{type: overlay, user: /does-not-exist}]",
    )
    .unwrap();
    let profile = |name: &str, pattern: &str| {
        let marker = f.host.join(name);
        fs::write(&marker, name).unwrap();
        fs::write(
            dir.join(format!("{name}.yaml")),
            format!(
                "match_name: '{pattern}'
layout:
  extra: [{{type: ro-bind, src: {}, dst: /tmp/selected}}]",
                marker.display()
            ),
        )
        .unwrap();
    };
    // Create these in reverse order to exercise filename priority.
    profile("90-general", "^dev-");
    profile("20-specific", "^dev-[0-9]+$");
    profile("10-other", "^other$");
    assert_eq!(f.ok(&["dev-42", "cat", "/tmp/selected"]), "20-specific");
    assert_eq!(
        f.ok(&["launch", "dev-tools", "cat", "/tmp/selected"]),
        "90-general"
    );
    f.ok(&["unmatched", "test", "!", "-e", "/tmp/selected"]);

    profile("00-new", "^dev-");
    // Saved layouts and explicit names must bypass the entire scan.
    assert_eq!(f.ok(&["dev-42", "cat", "/tmp/selected"]), "20-specific");
    assert_eq!(
        f.ok(&["dev-9", "-p", "10-other", "cat", "/tmp/selected"]),
        "10-other"
    );
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn imported_partials_apply_before_the_profile_and_survive_their_removal() {
    let f = Fixture::with_user_manager();
    let dir = f.dir.path().join("config/sable/profile.d");
    let partials = dir.join("partials");
    fs::create_dir_all(&partials).unwrap();
    let marker = |name: &str| {
        let path = f.host.join(name);
        fs::write(&path, name).unwrap();
        path.display().to_string()
    };
    fs::write(
        dir.join("dev.yaml"),
        format!(
            "match_name: '^dev$'
import: [tool]
env: {{SBL_OWN: own}}
layout:
  extra: [{{type: ro-bind, src: {}, dst: /tmp/composed/top}}]",
            marker("own")
        ),
    )
    .unwrap();
    fs::write(
        partials.join("tool.yaml"),
        format!(
            "import: [base]
inherit_env: [SBL_INHERITED]
env: {{SBL_SHARED: tool}}
layout:
  extra:
    - {{type: ro-bind, src: {tool}, dst: /tmp/composed/top}}
    - {{type: ro-bind, src: {tool}, dst: /tmp/composed/tool}}",
            tool = marker("tool")
        ),
    )
    .unwrap();
    fs::write(
        partials.join("base.yaml"),
        "env: {SBL_SHARED: base, SBL_BASE: base}
layout:
  extra: [{type: tmpfs, dst: /tmp/composed}]",
    )
    .unwrap();
    // A partial is never a candidate, even with a matching name.
    fs::write(partials.join("any.yaml"), "match_name: '.*'").unwrap();
    assert!(
        f.ok(&["other", "test", "!", "-e", "/tmp/composed"])
            .is_empty()
    );

    let check = r#"
        test "$(cat /tmp/composed/top)" = own
        test "$(cat /tmp/composed/tool)" = tool
        test "$SBL_OWN $SBL_SHARED $SBL_BASE" = 'own tool base'
        printf %s "$SBL_INHERITED"
    "#;
    let run = || {
        success(
            f.command()
                .env("SBL_INHERITED", "inherited")
                .args(["dev", "sh", "-ec", check])
                .output()
                .unwrap(),
        )
    };
    assert_eq!(run(), "inherited");
    // The composed profile is saved, so the partials are no longer needed.
    fs::remove_dir_all(&partials).unwrap();
    assert_eq!(run(), "inherited");
}

#[test]
fn invalid_partials_stop_the_launch_before_creating_a_sandbox() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(dir.join("partials")).unwrap();
    fs::write(dir.join("dev.yaml"), "match_name: '^dev$'\nimport: [a]").unwrap();
    for (partial, expected) in [
        ("import: [b]", "partials/b.yaml"),
        ("import: [a]", "import cycle: a -> a"),
        ("containers: true", "unknown field `containers`"),
        ("import: [../dev]", "invalid partial name"),
    ] {
        fs::write(dir.join("partials/a.yaml"), partial).unwrap();
        let error = f.err(&["dev", "true"]);
        assert!(
            error.contains("dev.yaml") && error.contains(expected),
            "{partial}: {error}"
        );
        assert!(!f.store.exists());
    }
}

#[test]
fn profile_check_prints_the_merged_profile_without_creating_a_sandbox() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(dir.join("partials")).unwrap();
    fs::create_dir(f.host.join("progs")).unwrap();
    fs::write(f.host.join("notes"), "notes").unwrap();
    fs::write(dir.join("00-malformed.yaml"), "match_name: [").unwrap();
    fs::write(
        dir.join("10-dev.yaml"),
        "match_name: '^dev-'
import: [tool]
env: {SHARED: own}
layout:
  extra:
    - {type: overlay, user: ~/progs, dst: /work}",
    )
    .unwrap();
    fs::write(
        dir.join("partials/tool.yaml"),
        "import: [base]
env: {SHARED: tool, TOOL: tool}
layout:
  extra: [{type: ro-bind, src: ~/notes, dst: /notes}]",
    )
    .unwrap();
    fs::write(
        dir.join("partials/base.yaml"),
        "inherit_env: [BASE_VAR]
layout:
  extra: [{type: tmpfs, dst: /scratch}]",
    )
    .unwrap();

    let check = |name: &str| {
        f.command()
            .env("HOME", &f.host)
            .args(["profile", "check", name])
            .output()
            .unwrap()
    };
    let output = check("dev-1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: skipped") && stderr.contains("00-malformed.yaml"),
        "{stderr}"
    );
    let host = f.host.display();
    let expected = format!(
        "profile: {}
imports:
- base
- tool
no_net: false
dbus:
  enabled: false
expose_layout: false
containers: false
env:
  SHARED: own
  TOOL: tool
inherit_env:
- BASE_VAR
layout:
  auto:
    type: overlay
    root: /
  extra:
  - type: tmpfs
    dst: /scratch
    from: base
  - type: ro-bind
    src: {host}/notes
    dst: /notes
    from: tool
  - type: overlay
    user:
    - {host}/progs
    dst: /work
    pick: at launch
    from: 10-dev.yaml
hooks: {{}}
",
        dir.join("10-dev.yaml").display()
    );
    assert_eq!(success(output), expected);

    let output = check("other");
    assert!(success(output).starts_with("profile: null\n"));
    assert!(!f.store.exists());

    fs::remove_file(f.host.join("notes")).unwrap();
    let error = String::from_utf8_lossy(&check("dev-2").stderr).into_owned();
    assert!(
        error.contains("layout.extra[1] from tool") && error.contains("notes"),
        "{error}"
    );
    assert!(!f.store.exists());
}

#[test]
fn profile_check_all_reports_every_profile_and_partial() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(dir.join("partials")).unwrap();
    let files = [
        ("10-good.yaml", "match_name: '^good$'\nimport: [good]"),
        ("20-bad.yaml", "match_name: '^bad$'\nunexpected: true"),
        (
            "partials/good.yaml",
            "layout: {extra: [{type: tmpfs, dst: /a}]}",
        ),
        ("partials/isolated.yaml", "no_net: true"),
        // No profile imports this one, but it is checked all the same.
        (
            "partials/orphan.yaml",
            "layout: {extra: [{type: ro-bind, src: /does-not-exist/sable}]}",
        ),
    ];
    for (file, yaml) in files {
        fs::write(dir.join(file), yaml).unwrap();
    }

    let output = f
        .command()
        .args(["profile", "check", "--all"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = stdout
        .lines()
        .filter_map(|line| {
            let (status, rest) = line.split_once(' ')?;
            let file = rest.trim_start().split(':').next()?;
            Some((status, file.strip_prefix(dir.to_str()?)?.to_owned()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            ("ok", "/10-good.yaml".to_owned()),
            ("error", "/20-bad.yaml".to_owned()),
            ("ok", "/partials/good.yaml".to_owned()),
            ("error", "/partials/isolated.yaml".to_owned()),
            ("error", "/partials/orphan.yaml".to_owned()),
        ],
        "{stdout}"
    );
    assert!(stdout.contains("unknown field `no_net`"), "{stdout}");
    assert!(stdout.contains("/does-not-exist/sable"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("3 of 5 files failed"), "{stderr}");
    assert!(!f.store.exists());

    // A name or a profile cannot be combined with --all.
    f.err(&["profile", "check", "--all", "good"]);
    f.err(&["profile", "check"]);
}

#[test]
fn profile_llm_prints_the_guide_and_the_files_of_this_machine() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    let missing = f.ok(&["profile", "llm"]);
    assert!(missing.starts_with("# Writing Sable launch profiles"));
    assert!(missing.contains("does not exist yet"), "{missing}");

    fs::create_dir_all(dir.join("partials")).unwrap();
    fs::write(dir.join("10-dev.yaml"), "match_name: '^dev-'").unwrap();
    fs::write(dir.join("20-broken.yaml"), "layout: {}").unwrap();
    fs::write(dir.join("partials/fish.yaml"), "env: {A: b}").unwrap();
    let guide = f.ok(&["profile", "llm"]);
    let machine = guide
        .split_once("## This machine")
        .map(|(_, machine)| machine)
        .unwrap_or_default();
    assert!(
        machine.contains(&format!("`{}`", dir.display())),
        "{machine}"
    );
    assert!(
        machine.contains("- `10-dev.yaml`: match_name `^dev-`"),
        "{machine}"
    );
    assert!(
        machine.contains("- `20-broken.yaml`: skipped by the scan:"),
        "{machine}"
    );
    assert!(machine.contains("- `fish`"), "{machine}");
    assert!(!f.store.exists());

    // An agent reading the help learns where the guide is.
    for args in [&["--help"][..], &["profile", "--help"]] {
        let help = f.ok(args);
        assert!(help.contains("LLM agents: "), "{args:?}: {help}");
        assert!(help.contains("run 'sbl profile llm'"), "{args:?}: {help}");
    }
}

#[test]
fn only_the_first_matching_profile_is_fully_deserialized() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&dir).unwrap();
    symlink("missing", dir.join("00-dangling.yaml")).unwrap();
    fs::write(dir.join("01-missing.yaml"), "layout: {}").unwrap();
    fs::write(dir.join("02-invalid.yaml"), "match_name: '['").unwrap();
    fs::write(dir.join("03-malformed.yaml"), "match_name: [").unwrap();
    for name in ["alpha", "beta"] {
        fs::write(
            dir.join(format!("{name}.yaml")),
            format!("match_name: '^{name}$'\nlayout: {{unexpected: true}}"),
        )
        .unwrap();
    }
    let error = f.err(&["beta", "true"]);
    assert!(
        error.contains("beta.yaml") && error.contains("unexpected"),
        "{error}"
    );
    let error = f.err(&["beta", "-p", "alpha", "true"]);
    assert!(
        error.contains("alpha.yaml") && error.contains("unexpected"),
        "{error}"
    );
    assert!(!f.store.exists());
}

#[test]
fn explicit_profiles_require_a_valid_match_name_before_creating_a_sandbox() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&dir).unwrap();
    for yaml in ["layout: {}", "match_name: '['", "match_name: null"] {
        fs::write(dir.join("broken.yaml"), yaml).unwrap();
        let error = f.err(&["demo", "-p", "broken", "true"]);
        assert!(
            error.contains("broken.yaml") && error.contains("match_name"),
            "{yaml}: {error}"
        );
    }
    let missing = f.err(&["demo", "-p", "missing-profile", "true"]);
    assert!(
        missing.contains("sable/profile.d/missing-profile.yaml"),
        "{missing}"
    );
    assert!(!f.store.exists());
}

#[test]
fn profile_lookup_uses_home_when_config_home_is_missing_or_relative() {
    let f = Fixture::new();
    let dir = f.host.join(".config/sable/profile.d");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("work.yaml"),
        "match_name: '^work-'\nlayout:\n  extra: [{type: tmpfs, dst: relative}]",
    )
    .unwrap();
    for config in [None, Some("relative"), Some("")] {
        let mut cmd = f.command();
        cmd.env("HOME", &f.host).env_remove("XDG_CONFIG_HOME");
        if let Some(value) = config {
            cmd.env("XDG_CONFIG_HOME", value);
        }
        let out = cmd.args(["work-test", "true"]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("work.yaml") && err.contains("absolute path"),
            "{err}"
        );
        assert!(!f.store.exists());
    }
}

#[test]
fn rejects_invalid_profiles_before_creating_a_sandbox() {
    let f = Fixture::new();
    let path = f.dir.path().join("broken.yaml");
    for yaml in [
        "layout: [",
        "layout: [{type: tmpfs, dst: /tmp}]",
        "layout: {unexpected: []}",
        "layout: {auto: overlay}",
        "layout: {auto: bind}",
        "layout: {auto: ro-bind}",
        "layout: {auto: {}}",
        "layout: {auto: {root: /}}",
        "layout: {auto: {type: overlay, root: relative}}",
        "layout: {auto: {type: overlay, root: /home/../usr}}",
        "layout: {auto: {type: overlay, root: /etc/passwd}}",
        "layout: {auto: {type: overlay, root: /does-not-exist/sable/root}}",
        "layout: {auto: {type: tmpfs, root: /}}",
        "layout: {auto: {type: bind, typo: /home}}",
        "layout: {extra: [{type: hide, src: /srv}]}",
        "layout: {extra: {type: bind, src: /etc}}",
        "no_net: invalid",
        "dbus: true",
        "dbus: {enabled: []}",
        "no_dbus: true",
        "env: KEY=value",
        "env: [KEY=value]",
        "env: {'': value}",
        "env: {'bad=key': value}",
        "env: {'space in key': value}",
        r#"env: {"bad\0key": value}"#,
        r#"env: {KEY: "bad\0value"}"#,
        "inherit_env: GOPATH",
        "inherit_env: [BAD-NAME]",
        "inherit_env: [NOTIFY_SOCKET]",
        "layout:\n  extra: [{type: unknown, dst: /tmp}]",
        "layout: {hide: {}}",
        "layout: {hide: {src: []}}",
        "layout: {hide: {src: [/srv, relative]}}",
        "layout: {hide: {src: /mnt/../srv}}",
        "layout: {hide: {src: /srv, dst: /other}}",
        "layout: {extra: [{type: tmpfs, dst: ~other/tmp}]}",
        "layout: {extra: [{type: tmpfs, dst: ~/../tmp}]}",
        "layout: {extra: [{type: bind, src: [~/docs, relative]}]}",
        "layout: {extra: [{type: file, src: /etc/hosts, dst: $HOME/hosts}]}",
        "layout:\n  extra: [{type: overlay, dst: /tmp}]",
        "layout:\n  extra: [{type: bind, src: /etc, dest: /bad}]",
        "layout:\n  extra: [{type: overlay, src: /tmp/../etc}]",
        "layout:\n  extra: [{type: ro-bind, dst: /tmp}]",
        "layout:\n  extra: [{type: ro-bind, src: /etc, dst: relative}]",
        "layout:\n  extra: [{type: file, src: /etc}]",
        "layout:\n  extra: [{type: file, dst: /tmp/example}]",
        "layout:\n  extra: [{type: tmpfs, dst: relative}]",
        "layout:\n  extra: [{type: tmpfs}]",
        "layout:\n  extra: [{type: tmpfs, dst: []}]",
        "layout:\n  extra: [{type: tmpfs, src: [/private, relative]}]",
        "layout:\n  extra: [{type: bind, src: []}]",
        "layout:\n  extra: [{type: bind, src: [/etc, /usr], dst: /config}]",
        "layout:\n  extra: [{type: ro-bind, src: /etc, dst: [/config, /other]}]",
        "layout:\n  extra: [{type: ro-bind, src: [/usr, /etc], dst: [/first, /a/../b]}]",
        "layout:\n  extra: [{type: overlay, src: [/etc, /etc/passwd]}]",
        "layout:\n  extra: [{type: file, src: [/etc/passwd, /etc]}]",
        "layout:\n  extra: [{type: overlay, user: []}]",
        "layout:\n  extra: [{type: overlay, user: relative}]",
        "layout:\n  extra: [{type: bind, user: [/etc, /tmp/../usr]}]",
        "layout:\n  extra: [{type: ro-bind, user: /etc, dst: relative}]",
        "layout:\n  extra: [{type: bind, user: /etc, src: /etc}]",
        "layout:\n  extra: [{type: bind, user: /etc, xdg: [fish]}]",
        "layout:\n  extra: [{type: file, user: /etc}]",
        "layout:\n  extra: [{type: tmpfs, user: /etc}]",
        "layout:\n  extra: [{type: overlay, xdg: []}]",
        "layout:\n  extra: [{type: bind, xdg: [..]}]",
        "layout:\n  extra: [{type: bind, xdg: [fish/subdir]}]",
        "layout:\n  extra: [{type: ro-bind, xdg: [/etc]}]",
        "layout:\n  extra: [{type: ro-bind, xdg: [fish], src: /etc}]",
        "layout:\n  extra: [{type: overlay, xdg: [fish], dst: /etc}]",
        "layout:\n  extra: [{type: file, xdg: [fish]}]",
        "layout:\n  extra: [{type: tmpfs, xdg: [fish]}]",
    ] {
        fs::write(&path, format!("match_name: '.*'\n{yaml}")).unwrap();
        let err = f.err(&["-p", path.to_str().unwrap(), "demo", "true"]);
        assert!(err.contains("broken.yaml"), "{err}");
        assert!(!f.store.exists());
    }
    f.err(&["-p", path.to_str().unwrap(), "rm", "demo"]);
    f.err(&["list", "--profile", path.to_str().unwrap()]);
    assert_eq!(f.recorded_args("systemctl"), None);
}

#[test]
fn interactive_profile_requires_a_terminal_before_creating_the_sandbox() {
    let f = Fixture::new();
    fs::create_dir(f.host.join("project")).unwrap();
    let profile = f.dir.path().join("pick.yaml");
    for roots in [
        f.host.display().to_string(),
        format!("[{}]", f.host.display()),
    ] {
        fs::write(
            &profile,
            format!("match_name: '.*'\nlayout:\n  extra: [{{type: overlay, user: {roots}, dst: ~/work}}]"),
        )
        .unwrap();
        let output = f
            .command()
            .env("HOME", &f.host)
            .args(["demo", "-p"])
            .arg(&profile)
            .arg("true")
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(err.contains("interactive terminal"), "{err}");
        assert!(!f.store.exists());
    }
}

#[test]
fn rejects_file_copy_onto_its_source_through_a_remapped_bind() {
    let f = Fixture::new();
    let file = f.host.join("note");
    fs::write(&file, "original").unwrap();
    let profile = f.dir.path().join("self-copy.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
layout:
  extra:
    - type: bind
      src: {}
      dst: /shared
    - type: file
      src: {}
      dst: /shared/note
",
            f.host.display(),
            file.display()
        ),
    )
    .unwrap();
    let err = f.err(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    assert!(err.contains("would truncate its source"), "{err}");
    assert_eq!(fs::read_to_string(file).unwrap(), "original");
    assert!(!f.store.exists());
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn profile_applies_explicit_mounts_in_order() {
    let f = Fixture::with_user_manager();
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let home = dir.path();
    for name in ["toto", ".config", "hidden", "docs"] {
        fs::create_dir(home.join(name)).unwrap();
    }
    fs::write(home.join("toto/file"), "host").unwrap();
    fs::write(home.join("docs/note"), "read only").unwrap();
    fs::write(home.join("template"), "initial").unwrap();
    let profile = f.dir.path().join("my profile.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
inherit_env: [TEST_HOME]
layout:
  extra:
    - type: tmpfs
      dst: {home}
    - type: overlay
      src: {home}/toto
      dst: {home}/current/toto
    - type: bind
      src: {home}/.config
    - type: ro-bind
      src: {home}/docs
      dst: {home}/reference
    - type: file
      src: {home}/template
      dst: {home}/copy
",
            home = home.display()
        ),
    )
    .unwrap();

    let run = |args: &[&str], script: &str| {
        success(
            f.command()
                .current_dir(home.join("hidden"))
                .args(args)
                .arg(&profile)
                .args(["sh", "-ec", script, "sh"])
                .arg(home)
                .output()
                .unwrap(),
        )
    };
    let edit = r#"
        test ! -e "$1/hidden"
        test ! -e "$1/toto"
        test "$(cat "$1/current/toto/file")" = host
        printf edited > "$1/current/toto/file"
        test "$(cat "$1/reference/note")" = "read only"
        if printf changed > "$1/reference/note"; then exit 1; fi
        test "$(cat "$1/copy")" = initial
        printf local > "$1/copy"
        test "$(cat "$1/copy")" = local
        printf shared > "$1/.config/setting"
        printf scratch > "$1/scratch"
    "#;
    run(&["launch", "demo", "--profile"], edit);
    fs::remove_file(&profile).unwrap();
    // Override the saved edit script so the shell reads the checks from stdin.
    let mut child = f
        .command()
        .current_dir(home.join("hidden"))
        .env("TEST_HOME", home)
        .args(["demo", "/bin/sh"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"
        set -e
        cd "$TEST_HOME"
        test ! -e hidden
        test ! -e scratch
        test "$(cat .config/setting)" = shared
        test "$(cat reference/note)" = "read only"
        if touch reference/new; then exit 1; fi
        test "$(cat copy)" = initial
        cat current/toto/file
    "#,
        )
        .unwrap();
    assert_eq!(success(child.wait_with_output().unwrap()), "edited");
    assert_eq!(
        fs::read_to_string(home.join("docs/note")).unwrap(),
        "read only"
    );
    assert_eq!(
        fs::read_to_string(home.join("template")).unwrap(),
        "initial"
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/setting")).unwrap(),
        "shared"
    );
    assert_eq!(
        run(
            &["demo", "-p"],
            r#"test ! -e "$1/scratch"; test "$(cat "$1/copy")" = initial; cat "$1/current/toto/file""#
        ),
        "edited"
    );
    assert_eq!(fs::read_to_string(home.join("toto/file")).unwrap(), "host");
    assert_eq!(
        f.ok(&["diff", "demo"]),
        format!("M {}/toto/file\n", home.display())
    );
    f.ok(&["merge", "demo", "-f", "/"]);
    assert_eq!(
        fs::read_to_string(home.join("toto/file")).unwrap(),
        "edited"
    );
    f.ok(&["rm", "demo"]);
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn home_paths_are_expanded_once_when_creating_the_sandbox() {
    let f = Fixture::with_user_manager();
    let file = f.dir.path().join("home.yaml");
    fs::write(f.host.join("one"), "first").unwrap();
    fs::write(f.host.join("two"), "second").unwrap();
    fs::write(f.host.join("three"), "third").unwrap();
    fs::write(
        &file,
        r#"match_name: '.*'
layout:
  extra:
    - type: tmpfs
      dst: "~"
    - type: ro-bind
      src: [~/one, ~/two]
      dst: [~/mapped, /other]
    - type: file
      src: ~/three
"#,
    )
    .unwrap();
    let check = r#"
        test ! -e "$1/one"
        test "$(cat "$1/mapped")" = first
        test "$(cat /other)" = second
        test "$(cat "$1/three")" = third
    "#;
    for first in [true, false] {
        let mut cmd = f.command();
        cmd.arg("demo");
        if first {
            cmd.env("HOME", &f.host).arg("-p").arg(&file);
        } else {
            fs::remove_file(&file).unwrap();
            cmd.env("HOME", "/different-home");
        }
        success(
            cmd.args(["sh", "-ec", check, "sh"])
                .arg(&f.host)
                .output()
                .unwrap(),
        );
    }
}

#[test]
fn profile_check_names_per_sandbox_folders_without_creating_them() {
    let f = Fixture::new();
    let dir = f.dir.path().join("config/sable/profile.d");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("dev.yaml"),
        "match_name: '^dev-'
layout:
  extra:
    - {type: bind, src: '~/cache/${SANDBOX_NAME}', dst: '/cache/${SANDBOX_NAME}'}",
    )
    .unwrap();
    let output = f
        .command()
        .env("HOME", &f.host)
        .args(["profile", "check", "dev-1"])
        .output()
        .unwrap();
    let report = success(output);
    let host = f.host.display();
    for expected in [
        format!("    src: {host}/cache/dev-1\n    dst: /cache/dev-1\n"),
        format!("  create:\n  - {host}/cache/dev-1\n"),
    ] {
        assert!(report.contains(&expected), "{expected}\n{report}");
    }
    assert!(!f.host.join("cache").exists());
    assert!(!f.store.exists());
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn per_sandbox_folders_are_created_and_bound_on_first_launch() {
    let f = Fixture::with_user_manager();
    let file = f.dir.path().join("cache.yaml");
    fs::write(
        &file,
        r#"match_name: '.*'
layout:
  extra:
    - {type: bind, src: "~/cache/${SANDBOX_NAME}", dst: /cache}
"#,
    )
    .unwrap();
    for name in ["demo", "other"] {
        success(
            f.command()
                .env("HOME", &f.host)
                .args([name, "-p"])
                .arg(&file)
                .args(["sh", "-ec", "printf \"$0\" > /cache/note", name])
                .output()
                .unwrap(),
        );
        let note = f.host.join("cache").join(name).join("note");
        assert_eq!(fs::read_to_string(note).unwrap(), name);
    }
    // The saved config holds the concrete folder, so a reopen needs neither HOME nor the profile.
    fs::remove_file(&file).unwrap();
    let output = f
        .command()
        .env("HOME", "/different-home")
        .args(["demo", "cat", "/cache/note"])
        .output()
        .unwrap();
    assert_eq!(success(output), "demo");
    f.ok(&["rm", "demo"]);
    f.ok(&["rm", "other"]);
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn xdg_program_list_shares_only_existing_directories_in_profile_order() {
    let f = Fixture::with_user_manager();
    let home = &f.host;
    for dir in [
        ".config/fish",
        ".local/share/fish",
        ".cache/fish",
        "custom-state/nvim",
        ".config/readonly",
        ".config/shared",
        ".config/private",
    ] {
        fs::create_dir_all(home.join(dir)).unwrap();
        fs::write(home.join(dir).join("note"), "original").unwrap();
    }
    let profile = f.dir.path().join("xdg.yaml");
    fs::write(
        &profile,
        format!(
            "match_name: '.*'
layout:
  extra:
    - type: tmpfs
      dst: {}
    - type: overlay
      xdg: [fish, nvim, missing, fish]
    - type: ro-bind
      xdg:
        - readonly
    - type: bind
      xdg: [shared]
",
            home.display()
        ),
    )
    .unwrap();
    let run = |script: &str| {
        success(
            f.command()
                .env("HOME", home)
                .env_remove("XDG_CONFIG_HOME")
                .env("XDG_DATA_HOME", "")
                .env("XDG_CACHE_HOME", "relative")
                .env("XDG_STATE_HOME", home.join("custom-state"))
                .args(["demo", "-p"])
                .arg(&profile)
                .args(["sh", "-ec", script])
                .output()
                .unwrap(),
        )
    };
    run(r#"
        cd "$HOME"
        for dir in .config/fish .local/share/fish .cache/fish custom-state/nvim; do
            test "$(cat "$dir/note")" = original
            printf edit > "$dir/note"
        done
        test ! -e .config/private
        test ! -e .config/missing
        test ! -e custom-state/fish
        test "$(cat .config/readonly/note)" = original
        if touch .config/readonly/new; then exit 1; fi
        printf shared > .config/shared/note
    "#);
    assert_eq!(
        fs::read_to_string(home.join(".config/fish/note")).unwrap(),
        "original"
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/shared/note")).unwrap(),
        "shared"
    );
    fs::create_dir(home.join(".config/missing")).unwrap();
    fs::write(&profile, "match_name: '.*'\nlayout: {}").unwrap();
    assert_eq!(
        run(r#"test ! -e "$HOME/.config/missing"; cat "$HOME/.config/fish/note""#),
        "edit"
    );
    assert_eq!(f.ok(&["diff", "demo"]).lines().count(), 4);
    f.ok(&["rm", "demo"]);
}

/// Each show consumes one scripted state, so a test can drive shutdown without sleeps.
fn fake_systemd(f: &Fixture) {
    let systemctl = r#"
case "$*" in
    '--user --no-block stop sbl-demo.service')
        printf 'stop ' >> "$0.calls"
        exit "${SBL_TEST_STOP_EXIT:-0}" ;;
    '--user show --all --property='*' sbl-demo.service') ;;
    *) echo "unexpected systemctl arguments: $*" >&2; exit 1 ;;
esac
state=missing
if test -f "$0.states"; then
    read -r state rest < "$0.states"
    printf '%s\n' "$rest" > "$0.states"
fi
printf '%s ' "$state" >> "$0.calls"
active=active
status=
mode=foreground
pid=0
tag=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
invocation=11111111111111111111111111111111
case "$state" in
    error) exit 4 ;;
    missing|gone|delete)
        if test "$state" = gone; then test -d "$SANDBOX_ROOT/demo/upper"; fi
        if test "$state" = delete; then "$SBL_TEST_EXE" rm demo; fi
        echo LoadState=not-found
        exit 4 ;;
    active|foreign) ;;
    worker) pid=$PPID ;;
    caller) read -r tag < "$0.tag" ;;
    detached) mode=detached ;;
    stopping) active=deactivating ;;
    hooks) status='Sable: hooks' ;;
    replacement) invocation=22222222222222222222222222222222 ;;
    *) echo "unexpected service state: $state" >&2; exit 1 ;;
esac
store=$(stat -c '%d:%i' "$SANDBOX_ROOT")
if test "$state" = foreign; then store=0:0; fi
printf '%s\n' LoadState=loaded "ActiveState=$active" "MainPID=$pid" \
    "InvocationID=$invocation" "StatusText=$status" \
    "Description=Sable $store $mode $tag"
"#;
    fs::create_dir(&f.bin).unwrap();
    for (tool, body) in [
        ("systemctl", systemctl),
        ("systemd-run", r#"exit "${SBL_TEST_RUN_EXIT:-0}""#),
        ("journalctl", "exit 0"),
        (
            "bwrap",
            // The sandbox starts empty and never gets the service manager's variables.
            r#"cleared=
for arg do
    case $arg in
        --clearenv) cleared=1 ;;
        NOTIFY_SOCKET|INVOCATION_ID) exit 1 ;;
    esac
done
test -n "$cleared"
exit 97"#,
        ),
    ] {
        write_tool(f, tool, body);
    }
}

/// A fake host tool that records its arguments, then runs `body`.
fn write_tool(f: &Fixture, tool: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = f.bin.join(tool);
    let script = format!("#!/bin/sh\nset -eu\nprintf '%s\\0' \"$@\" >> \"$0.args\"\n{body}\n");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A sandbox that reopens without discovery, so no Bubblewrap or OverlayFS is needed.
fn populate_saved(f: &Fixture, exec: Option<&str>) {
    f.populate();
    let empty = "{entries: [], excluded_roots: []}";
    let mut config = format!(
        "mounts: {empty}\nprofile: {empty}\nno_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n"
    );
    if let Some(exec) = exec {
        config.push_str(&format!("exec: [{exec}]\n"));
    }
    fs::write(f.store.join("demo/config.yaml"), config).unwrap();
}

/// A saved sandbox whose config holds these explicit mounts.
fn populate_saved_extra(f: &Fixture, entries: &str) -> PathBuf {
    f.populate();
    let empty = "{entries: [], excluded_roots: []}";
    let path = f.store.join("demo/config.yaml");
    fs::write(
        &path,
        format!(
            "mounts: {empty}\nprofile: {{entries: [{entries}], excluded_roots: []}}\n\
             no_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n"
        ),
    )
    .unwrap();
    path
}

#[test]
fn layout_view_prints_the_saved_explicit_mounts_even_while_busy() {
    let f = Fixture::new();
    populate_saved_extra(
        &f,
        "{path: /scratch, kind: {Tmpfs: {mode: null}}},
         {path: /work/café, kind: {Overlay: {src: /projects/café}}},
         {path: /config, kind: {ReadOnlyBind: {src: /etc}}}",
    );
    let lock = fs::File::create(f.store.join("demo/.lock")).unwrap();
    lock.lock().unwrap();
    for args in [
        &["layout", "view", "demo"][..],
        &["layout", "view", "demo", "--plain"],
    ] {
        assert_eq!(
            f.ok(args),
            "1  explicit  ro-bind  /config     /etc
2  explicit  tmpfs    /scratch
3  explicit  overlay  /work/café  /projects/café
"
        );
    }
    drop(lock);
    assert!(
        f.err(&["layout", "view", "other"])
            .contains("no sandbox directory")
    );
    f.err(&["layout", "view", "../demo"]);
    fs::remove_file(f.store.join("demo/config.yaml")).unwrap();
    assert!(f.err(&["layout", "view", "demo"]).contains("config.yaml"));
}

#[test]
fn layout_view_shows_both_origins_but_only_explicit_mounts_can_be_removed() -> std::io::Result<()> {
    let f = Fixture::new();
    f.populate();
    let config = f.store.join("demo/config.yaml");
    let saved = "root: /image
mounts:
  entries:
  - {path: /etc, kind: {Directory: {overlayable: true}}}
  - {path: /bin, kind: {Symlink: {target: usr/bin}}}
  excluded_roots: []
profile:
  entries: [{path: /etc, kind: {Tmpfs: {mode: null}}}]
  excluded_roots: []
no_net: false
dbus: {enabled: false}
env: {}
";
    fs::write(&config, saved)?;
    assert_eq!(
        f.ok(&["layout", "view", "demo", "--plain"]),
        "1  auto      symlink  /bin  usr/bin
2  auto      overlay  /etc  /image/etc
3  explicit  tmpfs    /etc
"
    );
    assert_eq!(fs::read_to_string(&config)?, saved);
    f.ok(&["layout", "rm", "demo", "/etc"]);
    assert!(
        f.err(&["layout", "rm", "demo", "/etc"])
            .contains("no explicit mount")
    );
    assert_eq!(
        f.ok(&["layout", "view", "demo"]),
        "1  auto  symlink  /bin  usr/bin\n2  auto  overlay  /etc  /image/etc\n"
    );
    Ok(())
}

#[test]
fn layout_add_appends_checked_mounts_to_the_saved_config() {
    let f = Fixture::new();
    let config = populate_saved_extra(&f, "{path: /scratch, kind: {Tmpfs: {mode: null}}}");
    fs::write(f.host.join("note"), "host").unwrap();
    let host = f.host.to_str().unwrap();
    let note = format!("{host}/note");
    f.ok(&["layout", "add", "demo", "ro-bind", host, "/from-host"]);
    f.ok(&["layout", "add", "demo", "file", &note, "/scratch/note"]);
    f.ok(&["layout", "add", "demo", "overlay", host]);
    f.ok(&["layout", "add", "demo", "tmpfs", "/private"]);
    assert_eq!(
        f.ok(&["layout", "view", "demo"]),
        // The overlay's destination, the temporary host path, is the widest.
        format!(
            "1  explicit  ro-bind  {:<width$}  {host}
2  explicit  tmpfs    /private
3  explicit  tmpfs    /scratch
4  explicit  file     {:<width$}  {note}
5  explicit  overlay  {host}  {host}
",
            "/from-host",
            "/scratch/note",
            width = host.chars().count()
        )
    );

    let saved = fs::read_to_string(&config).unwrap();
    let missing = format!("{host}/missing");
    let store = f.store.to_str().unwrap();
    let around_store = f.dir.path().to_str().unwrap();
    for (args, error) in [
        (&["tmpfs", "/a", "/b"][..], "only its destination"),
        (&["bind", "relative"], "expected an absolute path"),
        (&["bind", "/a/../b"], "expected an absolute path"),
        (&["tmpfs", "/a", "b"], "expected an absolute path"),
        (&["mount", host], "invalid value 'mount'"),
        (&["bind", &missing], "opening profile source"),
        (&["overlay", &note], "overlay source must be a directory"),
        (&["file", host], "file source must be a regular file"),
        (&["ro-bind", store], "would expose the sandbox store"),
        (
            &["bind", around_store, "/mnt"],
            "would expose the sandbox store",
        ),
    ] {
        let err = f.err(&[&["layout", "add", "demo"][..], args].concat());
        assert!(err.contains(error), "{args:?}: {err}");
    }
    assert!(
        f.err(&["layout", "add", "other", "tmpfs", "/a"])
            .contains("no sandbox directory")
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), saved);
}

#[test]
fn layout_edits_need_the_config_lock_but_not_the_runtime_lock() -> std::io::Result<()> {
    let f = Fixture::new();
    populate_saved_extra(&f, "");
    let add = ["layout", "add", "demo", "tmpfs", "/scratch"];
    let remove = ["layout", "rm", "demo", "/scratch"];
    let runtime = fs::File::create(f.store.join("demo/.lock"))?;
    runtime.lock()?;
    f.ok(&add);
    let expected = "1  explicit  tmpfs  /scratch\n";
    let view = ["layout", "view", "demo"];
    assert_eq!(f.ok(&view), expected);
    f.ok(&remove);
    assert_eq!(f.ok(&view), "");
    drop(runtime);

    f.ok(&add);
    let edit = fs::File::open(f.store.join("demo"))?;
    edit.lock()?;
    for args in [&add[..], &remove, &["rm", "demo"]] {
        assert!(f.err(args).contains("busy"), "{args:?}");
    }
    assert_eq!(f.ok(&view), expected);
    drop(edit);
    f.ok(&["rm", "demo"]);
    Ok(())
}

#[test]
fn layout_remove_drops_one_mount_even_when_its_source_is_gone() {
    let f = Fixture::new();
    let config = populate_saved_extra(
        &f,
        "{path: /scratch, kind: {Tmpfs: {mode: null}}},
         {path: /config, kind: {ReadOnlyBind: {src: /etc}}},
         {path: /gone, kind: {Bind: {src: /no/such/source}}}",
    );
    let original = fs::read_to_string(&config).unwrap();
    for invalid in ["2", "gone", "/foo/../gone"] {
        assert!(
            f.err(&["layout", "remove", "demo", invalid])
                .contains("expected an absolute path")
        );
    }
    for missing in ["/etc", "/no/such/source", "/missing"] {
        let err = f.err(&["layout", "rm", "demo", missing]);
        assert!(
            err.contains(&format!("no explicit mount at {missing}")),
            "{err}"
        );
    }
    assert_eq!(fs::read_to_string(&config).unwrap(), original);

    f.ok(&["layout", "rm", "demo", "/gone"]);
    assert_eq!(
        f.ok(&["layout", "view", "demo"]),
        "1  explicit  ro-bind  /config   /etc\n2  explicit  tmpfs    /scratch\n"
    );
    // The saved mount order is unchanged.
    let saved = fs::read_to_string(&config).unwrap();
    assert!(
        saved.find("/scratch").unwrap() < saved.find("/config").unwrap(),
        "{saved}"
    );
    f.ok(&["layout", "remove", "demo", "/config"]);
    f.ok(&["layout", "delete", "demo", "/scratch"]);
    assert_eq!(f.ok(&["layout", "view", "demo"]), "");
    assert!(
        fs::read_to_string(&config)
            .unwrap()
            .contains("no_net: false")
    );
}

#[test]
fn layout_remove_only_drops_the_last_mount_at_the_exact_destination() {
    let f = Fixture::new();
    populate_saved_extra(
        &f,
        "{path: /data, kind: {Bind: {src: /original}}},
         {path: /data, kind: {Tmpfs: {mode: null}}},
         {path: /data/sub, kind: {Tmpfs: {mode: null}}}",
    );
    f.ok(&["layout", "rm", "demo", "/data"]);
    assert_eq!(
        f.ok(&["layout", "view", "demo"]),
        "1  explicit  bind   /data      /original\n2  explicit  tmpfs  /data/sub\n"
    );
}

#[test]
fn layout_add_refuses_a_mount_an_automatic_overlay_shares_layers_with() {
    let f = Fixture::new();
    f.populate();
    let host = f.host.to_str().unwrap();
    let config = f.store.join("demo/config.yaml");
    let saved = format!(
        "mounts: {{entries: [{{path: {host}, kind: {{Directory: {{overlayable: true}}}}}}], \
         excluded_roots: []}}\nprofile: {{entries: [], excluded_roots: []}}\n\
         no_net: false\ndbus: {{enabled: false}}\nenv: {{}}\n"
    );
    fs::write(&config, &saved).unwrap();
    fs::create_dir(f.host.join("app")).unwrap();
    let app = format!("{host}/app");
    let err = f.err(&["layout", "add", "demo", "overlay", &app]);
    assert!(err.contains("share overlay layers"), "{err}");
    assert_eq!(fs::read_to_string(&config).unwrap(), saved);
    f.ok(&["layout", "add", "demo", "overlay", &app, "/work/app"]);
    // Covering the source of that overlay in the sandbox now needs a split too.
    let err = f.err(&["layout", "add", "demo", "ro-bind", &app]);
    assert!(err.contains("share overlay layers"), "{err}");
    f.ok(&["layout", "add", "demo", "ro-bind", host, "/mnt"]);
    assert_eq!(f.ok(&["layout", "view", "demo"]).lines().count(), 3);
}

#[test]
#[ignore = "requires Linux with unprivileged Bubblewrap and OverlayFS"]
fn layout_changes_apply_from_the_next_launch() {
    let f = Fixture::with_user_manager();
    fs::write(f.host.join("note"), "from host").unwrap();
    let profile = f.dir.path().join("default.yaml");
    fs::write(&profile, "match_name: '.*'").unwrap();
    f.ok(&["demo", "-p", profile.to_str().unwrap(), "true"]);
    // Pause after the mount namespace is ready, then inspect it after the edit.
    let edit_while_running = |args: &[&str]| {
        let mut child = f
            .command()
            .args([
                "demo",
                "sh",
                "-c",
                "echo ready; read line; test ! -f /from-host/note || cat /from-host/note",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        f.ok(args);
        writeln!(child.stdin.take().unwrap(), "done").unwrap();
        success(child.wait_with_output().unwrap())
    };
    let host = f.host.to_str().unwrap();
    assert_eq!(
        edit_while_running(&["layout", "add", "demo", "ro-bind", host, "/from-host"]),
        ""
    );
    assert_eq!(f.ok(&["demo", "cat", "/from-host/note"]), "from host");
    f.err(&["demo", "sh", "-c", "echo changed > /from-host/note"]);
    assert_eq!(
        fs::read_to_string(f.host.join("note")).unwrap(),
        "from host"
    );
    assert_eq!(
        edit_while_running(&["layout", "rm", "demo", "/from-host"]),
        "from host"
    );
    f.err(&["demo", "cat", "/from-host/note"]);
    f.ok(&["rm", "demo"]);
}

fn assert_worker_args(f: &Fixture, mode: &str, program: &[&str]) {
    use std::os::unix::fs::MetadataExt;
    let args = f.recorded_args("systemd-run").unwrap();
    let separator = args.iter().position(|arg| arg == "--").unwrap();
    let (options, worker) = args.split_at(separator);
    for expected in [
        "--user",
        "--quiet",
        "--collect",
        "--same-dir",
        "--service-type=exec",
        "--expand-environment=no",
        "--property=KillMode=mixed",
        "--property=NotifyAccess=main",
        "--property=TimeoutStopSec=infinity",
        "--unit=sbl-demo.service",
        "--setenv=PATH",
    ] {
        assert!(
            options.iter().any(|arg| arg == expected),
            "{expected}: {options:?}"
        );
    }
    // Only the variables the sandbox inherits reach the service.
    assert!(
        !options.iter().any(|arg| arg == "--setenv=XDG_CONFIG_HOME"),
        "{options:?}"
    );
    for flag in ["--wait", "--pty", "--pipe"] {
        assert_eq!(
            options.iter().any(|arg| arg == flag),
            mode == "foreground",
            "{flag}: {options:?}"
        );
    }
    let store = f.store.metadata().unwrap();
    let prefix = format!(
        "--description=Sable {}:{} {mode} ",
        store.dev(),
        store.ino()
    );
    let tag = options
        .iter()
        .find_map(|arg| arg.strip_prefix(&prefix))
        .unwrap();
    assert_eq!(tag.len(), 32);
    assert!(tag.bytes().all(|b| b.is_ascii_hexdigit()));

    let exe = fs::canonicalize(env!("CARGO_BIN_EXE_sbl")).unwrap();
    assert_eq!(worker[..3], ["--", exe.to_str().unwrap(), "--sandbox-root"]);
    assert_eq!(
        fs::canonicalize(&worker[3]).unwrap(),
        fs::canonicalize(&f.store).unwrap()
    );
    assert_eq!(worker[4..6], ["__worker", "demo"]);
    assert_eq!(&worker[6..], program);
    assert_eq!(f.recorded_args("bwrap"), None);
}

#[test]
fn foreground_preserves_arguments_and_the_worker_exit_status() {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new();
    populate_saved(&f, None);
    let output = f
        .command()
        .env("SBL_TEST_RUN_EXIT", "42")
        .args(["demo", "printf", "$HOME", "a b", "--flag", "line\nbreak"])
        .arg(std::ffi::OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(f.service_calls(), "missing");
    assert_worker_args(
        &f,
        "foreground",
        &[
            "--",
            "printf",
            "$HOME",
            "a b",
            "--flag",
            "line\nbreak",
            "@sbl-bytes:ff",
        ],
    );
}

#[test]
fn foreground_allows_a_bare_shell() {
    let f = Fixture::new();
    populate_saved(&f, None);
    f.ok(&["launch", "demo"]);
    assert_worker_args(&f, "foreground", &[]);
}

#[test]
fn worker_refuses_to_run_outside_the_service_main_process() {
    let f = Fixture::new();
    populate_saved(&f, None);
    f.service_states("active");
    let output = f
        .command()
        .env("INVOCATION_ID", "11111111111111111111111111111111")
        .args(["__worker", "demo", "--", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(f.service_calls(), "active");
    assert_eq!(f.recorded_args("systemd-run"), None);
    assert_eq!(f.recorded_args("bwrap"), None);
}

#[test]
fn worker_reopens_only_and_notifies_before_running_hooks() -> std::io::Result<()> {
    use std::os::unix::net::UnixDatagram;
    let f = Fixture::new();
    populate_saved(&f, None);
    let socket = f.dir.path().join("notify");
    let notifications = UnixDatagram::bind(&socket)?;
    notifications.set_read_timeout(Some(Duration::from_secs(2)))?;
    f.service_states("worker worker");
    let worker = || {
        f.command()
            .env("INVOCATION_ID", "11111111111111111111111111111111")
            .env("NOTIFY_SOCKET", &socket)
            .args(["__worker", "demo", "--", "printf", "$HOME", "a b"])
            .output()
    };
    let output = worker()?;
    assert_eq!(output.status.code(), Some(97), "{output:?}");
    let mut message = [0; 64];
    let n = notifications.recv(&mut message)?;
    assert_eq!(&message[..n], b"STATUS=Sable: hooks");
    let argv = f.recorded_args("bwrap").unwrap();
    assert_eq!(argv[argv.len() - 4..], ["--", "printf", "$HOME", "a b"]);
    // Bubblewrap applies environment options in order, so clearing must come first.
    let position = |flag: &str| argv.iter().position(|arg| arg == flag);
    assert!(
        position("--clearenv").is_some_and(|cleared| Some(cleared) < position("--setenv")),
        "{argv:?}"
    );
    f.ok(&["rm", "demo"]);
    assert!(!worker()?.status.success());
    assert!(!f.store.join("demo").exists());
    assert_eq!(f.recorded_args("systemd-run"), None);
    Ok(())
}

#[test]
fn foreground_hangup_only_stops_the_callers_launch() -> std::io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process};
    for (states, expected) in [
        (
            "missing missing caller caller gone",
            "missing missing caller caller stop gone",
        ),
        ("missing active", "missing active"),
    ] {
        let f = Fixture::new();
        populate_saved(&f, None);
        f.service_states(states);
        // Signal the client after spawn, before the unit is necessarily visible.
        fs::write(
            f.bin.join("systemd-run"),
            r#"#!/bin/sh
for arg do
    case $arg in --description=*) echo "${arg##* }" > "${0%/*}/systemctl.tag";; esac
done
echo ready
read -r line
exit 3
"#,
        )?;
        let mut client = f
            .command()
            .args(["demo", "true"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut ready = String::new();
        BufReader::new(client.stdout.take().unwrap()).read_line(&mut ready)?;
        assert_eq!(ready, "ready\n");
        kill_process(Pid::from_raw(client.id() as i32).unwrap(), Signal::HUP)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while f.service_calls() != expected && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(client.stdin.take());
        assert_eq!(client.wait()?.code(), Some(3));
        assert_eq!(f.service_calls(), expected);
    }
    Ok(())
}

#[test]
fn launch_requires_a_user_manager_in_both_modes() {
    for args in [&["demo", "true"][..], &["-d", "demo", "true"]] {
        let f = Fixture::new();
        populate_saved(&f, None);
        f.service_states("error");
        assert!(!f.err(args).is_empty());
        assert_eq!(f.service_calls(), "error");
        assert_eq!(f.recorded_args("systemd-run"), None);
        assert_eq!(f.recorded_args("bwrap"), None);
    }
}

#[test]
fn detach_hands_the_saved_sandbox_to_a_user_service() {
    let f = Fixture::new();
    populate_saved(&f, None);
    let output = f
        .command()
        .env("SSH_AUTH_SOCK", "/run/hunter2/agent")
        .env("SBL_TEST_SECRET", "hunter2")
        .env("NOTIFY_SOCKET", "/not-for-the-sandbox")
        .args(["-d", "demo", "printf", "%s", "a b"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(success(output), "");
    assert!(stderr.contains("sbl-demo.service"), "{stderr}");
    assert_worker_args(&f, "detached", &["--", "printf", "%s", "a b"]);
    let args = f.recorded_args("systemd-run").unwrap();
    // Values reach systemd-run through its environment, never its command line.
    assert!(args.iter().any(|arg| arg == "--setenv=SSH_AUTH_SOCK"));
    assert!(!args.iter().any(|arg| arg.contains("hunter2")), "{args:?}");
    // Variables outside the allowlist, including the service manager's, stay behind.
    assert!(!args.iter().any(|arg| arg.contains("SBL_TEST_SECRET")));
    assert!(!args.iter().any(|arg| arg.contains("NOTIFY_SOCKET")));
    // The parent released the lock for the service.
    f.ok(&["rm", "demo"]);
}

#[test]
fn detach_uses_the_saved_program_and_refuses_a_bare_shell() {
    let f = Fixture::new();
    populate_saved(&f, None);
    f.err(&["launch", "-d", "demo"]);
    assert_eq!(f.recorded_args("systemd-run"), None);

    let f = Fixture::new();
    populate_saved(&f, Some("my-server, --port, '8080'"));
    f.ok(&["launch", "-d", "demo"]);
    assert_worker_args(&f, "detached", &[]);
}

#[test]
fn detach_reports_busy_sandboxes_and_service_failures() {
    let f = Fixture::new();
    populate_saved(&f, None);
    let output = f
        .command()
        .env("SBL_TEST_RUN_EXIT", "1")
        .args(["-d", "demo", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_worker_args(&f, "detached", &["--", "true"]);
    assert_eq!(f.service_calls(), "missing");

    let lock = fs::File::open(f.store.join("demo/.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(f.err(&["-d", "demo", "true"]).contains("busy"));
}

#[test]
fn stop_and_logs_drive_the_sandbox_unit() {
    let f = Fixture::new();
    f.populate();
    f.service_states("detached detached gone");
    f.ok(&["stop", "demo"]);
    assert_eq!(f.service_calls(), "detached detached stop gone");
    assert!(f.store.join("demo/upper").is_dir());
    f.ok(&["logs", "demo", "-f", "-n", "20"]);
    assert_eq!(
        f.recorded_args("journalctl").unwrap(),
        [
            "--user",
            "--unit=sbl-demo.service",
            "--follow",
            "--lines=20"
        ]
    );
    for name in ["..", "a/b"] {
        f.err(&["stop", name]);
        f.err(&["logs", name]);
    }

    f.service_states("active active");
    let output = f
        .command()
        .env("SBL_TEST_STOP_EXIT", "5")
        .args(["stop", "demo"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(
        f.service_calls(),
        "detached detached stop gone active active stop"
    );
}

#[test]
fn completion_installs_where_each_shell_loads_it() {
    let f = Fixture::new();
    let data = f.dir.path().join("data");
    for (shell, path, marker) in [
        (
            "bash",
            data.join("bash-completion/completions/sbl"),
            "complete -F _sbl sbl",
        ),
        (
            "fish",
            f.dir.path().join("config/fish/completions/sbl.fish"),
            "complete -c sbl",
        ),
    ] {
        let output = f
            .command()
            .env("XDG_DATA_HOME", &data)
            .args(["completion", shell])
            .output()
            .unwrap();
        assert!(success(output).contains(&path.display().to_string()));
        let installed = fs::read_to_string(&path).unwrap();
        assert!(installed.contains(marker), "{installed}");
        assert_eq!(f.ok(&["completion", shell, "--print"]), installed);
    }
}

#[test]
fn the_user_option_needs_root_and_creates_nothing_without_it() {
    let f = Fixture::new();
    let error = f.err(&["-u", "root", "demo", "true"]);
    assert!(error.contains("--user needs root"), "{error}");
    assert!(!f.store.exists());
}

/// Run sbl as root of a user namespace, with root's home, where `getent` only knows
/// `ada`. Her uid has no runtime directory on the host.
fn as_root(f: &Fixture) -> Command {
    let entry = format!("ada:x:4294000:4294000::{}:/bin/ada-sh", f.host.display());
    write_tool(
        f,
        "getent",
        &format!("test \"$*\" = 'passwd -- ada' || exit 2\necho '{entry}'"),
    );
    let mut command = Command::new("unshare");
    command.args(["--map-root-user", env!("CARGO_BIN_EXE_sbl")]);
    for (key, value) in f.command().get_envs() {
        command.env(key, value.unwrap());
    }
    command
        .env("HOME", f.dir.path().join("root"))
        .env("XDG_RUNTIME_DIR", f.dir.path())
        .env_remove("XDG_CONFIG_HOME");
    command
}

#[test]
#[ignore = "requires unprivileged user namespaces"]
fn root_uses_the_profiles_and_home_of_the_selected_user() {
    let f = Fixture::new();
    for (home, extra) in [(&f.host, "ada"), (&f.dir.path().join("root"), "root")] {
        let profiles = home.join(".config/sable/profile.d");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir(home.join(extra)).unwrap();
        fs::write(
            profiles.join("demo.yaml"),
            format!("match_name: '^demo$'\nlayout: {{extra: [{{type: ro-bind, src: ~/{extra}}}]}}"),
        )
        .unwrap();
    }
    let check = |user: &[&str]| {
        let output = as_root(&f)
            .args(user)
            .args(["profile", "check", "demo"])
            .output()
            .unwrap();
        success(output)
    };
    let ada = f.host.join("ada").display().to_string();
    assert!(check(&["-u", "ada"]).contains(&ada));
    let root = check(&[]);
    assert!(root.contains("root/root") && !root.contains(&ada), "{root}");

    let output = as_root(&f)
        .args(["-u", "nobody-here", "demo", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("no account for --user"), "{error}");
    assert!(!f.store.exists());
}

#[test]
#[ignore = "requires unprivileged user namespaces"]
fn a_launch_as_root_passes_the_selected_users_environment_to_the_service() {
    let f = Fixture::new();
    populate_saved(&f, None);
    // Root's launches use the system manager, which the shared fake does not expect.
    write_tool(&f, "systemctl", "echo LoadState=not-found\nexit 4");
    write_tool(
        &f,
        "systemd-run",
        r#"echo "$HOME $USER $LOGNAME $SHELL ${XDG_RUNTIME_DIR-unset}""#,
    );
    let output = as_root(&f)
        .args(["-u", "ada", "-d", "demo", "true"])
        .output()
        .unwrap();
    assert_eq!(
        success(output),
        format!("{} ada ada /bin/ada-sh unset\n", f.host.display())
    );
    let args = f.recorded_args("systemd-run").unwrap();
    for name in ["HOME", "USER", "LOGNAME", "SHELL"] {
        assert!(args.contains(&format!("--setenv={name}")), "{args:?}");
    }
    assert!(!args.contains(&"--setenv=XDG_RUNTIME_DIR".into()));
    assert!(args.contains(&"--system".into()), "{args:?}");
    assert!(args.contains(&"--runtime-owner=4294000:4294000".into()));
}

/// Start the real worker in a namespace with a disposable /run. The test never
/// needs access to a host login session or a running system manager.
fn runtime_launch(f: &Fixture, uid: u32, gid: u32) -> Command {
    populate_saved(f, None);
    fs::rename(f.bin.join("systemctl"), f.bin.join("systemctl-user")).unwrap();
    write_tool(f, "systemctl", "shift\nexec \"$0-user\" --user \"$@\"");
    write_tool(
        f,
        "getent",
        &format!("echo 'ada:x:{uid}:{gid}::/home/ada:/bin/sh'"),
    );
    write_tool(
        f,
        "systemd-run",
        r#"
        while test "$1" != --; do shift; done
        shift
        echo 'worker worker' > "${0%/*}/systemctl-user.states"
        export INVOCATION_ID=11111111111111111111111111111111
        exec "$@"
    "#,
    );
    let mut cmd = Command::new("unshare");
    cmd.args([
        "--map-root-user",
        "--mount",
        "sh",
        "-ec",
        r#"
        mount -t tmpfs tmpfs /run
        umask 077
        mkdir -p "$1"
        touch "$1/wayland-1" "$1/host-only"
        shift
        exec "$@"
    "#,
        "sh",
    ])
    .arg(format!("/run/user/{uid}"));
    for (key, value) in f.command().get_envs() {
        cmd.env(key, value.unwrap());
    }
    cmd
}

#[test]
#[ignore = "requires user and mount namespaces and Bubblewrap"]
fn the_selected_users_runtime_is_private_and_traversable_on_every_launch() {
    let f = Fixture::new();
    // The namespace maps just one uid. Exercise real mounts and modes with uid 0.
    let mut cmd = runtime_launch(&f, 0, 0);
    fs::remove_file(f.bin.join("bwrap")).unwrap();
    let mut config = String::from("mounts:\n  entries:\n");
    for dir in ["/usr", "/bin", "/lib", "/lib64"] {
        if std::path::Path::new(dir).is_dir() {
            config.push_str(&format!(
                "    - path: {dir}\n      kind: {{ReadOnlyBind: {{src: {dir}}}}}\n"
            ));
        }
    }
    config.push_str("  excluded_roots: []\nprofile: {entries: [], excluded_roots: [/sys]}\nno_net: false\ndbus: {enabled: false}\nenv: {}\nch_dir: /\n");
    fs::write(f.store.join("demo/config.yaml"), config).unwrap();
    let output = cmd
        .args([
            "sh",
            "-ec",
            r#"
        for launch in first second; do
            rm -f "$1/systemctl-user.states"
            "$SBL_TEST_EXE" -u ada demo /bin/sh -ec '
                stat -c "%u:%g %a" /run/user "$XDG_RUNTIME_DIR"
                test -e "$XDG_RUNTIME_DIR/wayland-1"
                test ! -e "$XDG_RUNTIME_DIR/host-only"
                test ! -e "$XDG_RUNTIME_DIR/private"
                touch "$XDG_RUNTIME_DIR/private"
            '
            test ! -e /run/user/0/private
            test -e /run/user/0/host-only
            test -z "$(find /run -name "sbl-runtime-*")"
        done
    "#,
            "sh",
        ])
        .arg(&f.bin)
        .output()
        .unwrap();
    assert_eq!(success(output), "0:0 711\n0:0 700\n".repeat(2));
}

#[test]
#[ignore = "requires user and mount namespaces and fakeroot"]
fn the_worker_assigns_the_private_runtime_to_the_selected_uid_and_primary_gid() {
    let f = Fixture::new();
    let mut cmd = runtime_launch(&f, 1234, 5678);
    write_tool(
        &f,
        "bwrap",
        r#"
        while test "$1" != --bind || test "$3" != /run/user/1234; do shift; done
        stat -c '%u:%g %a' "${2%/*}" "$2" /run/user/1234
        exit 97
    "#,
    );
    let output = cmd
        .env("FAKEROOTDONTTRYCHOWN", "1")
        .args([
            "fakeroot",
            "sh",
            "-ec",
            r#"
        "$SBL_TEST_EXE" launch -u ada demo true || test $? = 97
        test -z "$(find /run -name 'sbl-runtime-*')"
    "#,
        ])
        .output()
        .unwrap();
    assert_eq!(success(output), "0:0 700\n1234:5678 700\n0:0 700\n");
}
