//! Acceptance journey (HDB-386 / R13): the personal profile is
//! the default storage without Git. With a temporary HOME, no
//! `git` in PATH and a read-only Git checkout as working
//! directory, `init --personal` creates the managed project
//! under the per-user Boards dirs, `task create/edit --personal`
//! edit it through the writable gate (HDB-384), and reopening
//! from another directory by slug or catalog HRN shows the edit.
//! The checkout tree and HEAD stay byte-identical, HOME gains
//! files only below `hodei/boards`, and the managed directory
//! holds no legacy `backlog/` layout, `.board` file or config.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempBase {
    path: PathBuf,
}

impl TempBase {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hodei-boards-{label}-{nanos}-{unique}"));
        fs::create_dir_all(&path).expect("create temp base");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempBase {
    fn drop(&mut self) {
        make_writable(&self.path);
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_writable(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fn walk(dir: &Path) {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path);
                    } else {
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
                    }
                }
            }
        }
        if root.exists() {
            walk(root);
        }
    }
    #[cfg(not(unix))]
    let _ = root;
}

fn make_readonly(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fn walk(dir: &Path) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path);
                    } else {
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o444));
                    }
                }
            }
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o555));
        }
        walk(root);
    }
    #[cfg(not(unix))]
    let _ = root;
}

/// Relative path (`/`-separated, directories suffixed with `/`)
/// to file bytes for every entry below `root`, `.git` included.
fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .expect("read snapshot dir")
            .flatten()
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("snapshot path below root")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(&path, root, out);
            } else {
                out.insert(rel, fs::read(&path).expect("read snapshot file"));
            }
        }
    }
    let mut snapshot = BTreeMap::new();
    if root.is_dir() {
        walk(root, root, &mut snapshot);
    }
    snapshot
}

fn git_at(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("run git for fixture setup")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

/// Runs the binary with a hermetic personal environment: every
/// XDG role below the temporary HOME and PATH restricted to the
/// empty directory (no `git`, no shell helpers at all).
fn run_personal(
    cwd: &Path,
    home: &Path,
    empty_bin: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", home.join("xdg-runtime"))
        .env("PATH", empty_bin)
        .env("USER", "tester")
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_SESSION")
        .env_remove("HODEI_BOARDS_ASSOCIATION_FILE")
        .env_remove("HODEI_BOARDS_CACHE_DIR")
        .env_remove("EDITOR")
        .env_remove("VISUAL");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().expect("run hodei-boards personal")
}

#[test]
fn personal_default_without_git_creates_edits_and_reopens_from_elsewhere() {
    let base = TempBase::new("personal-hdb386");
    let home = base.path().join("home");
    let empty_bin = base.path().join("empty-bin");
    let checkout = base.path().join("checkout");
    let elsewhere = base.path().join("elsewhere");
    for dir in [&home, &empty_bin, &checkout, &elsewhere] {
        fs::create_dir_all(dir).expect("fixture dirs");
    }

    // The restricted PATH really has no git to invoke.
    let probe = Command::new("git")
        .env("PATH", &empty_bin)
        .arg("--version")
        .output();
    assert!(probe.is_err(), "git must be absent from the empty PATH");

    // A real Git checkout with one commit, frozen read-only: the
    // fixture git runs only here, before the snapshot.
    let init = git_at(&checkout, &["init", "-q"]);
    assert!(init.status.success(), "git init: {}", stderr(&init));
    fs::write(checkout.join("README.md"), "# Fixture checkout\n").expect("fixture readme");
    assert!(git_at(&checkout, &["add", "README.md"]).status.success());
    assert!(
        git_at(&checkout, &["commit", "-q", "-m", "chore: initial fixture"])
            .status
            .success()
    );
    let head_before = stdout(&git_at(&checkout, &["rev-parse", "HEAD"]));
    let checkout_before = snapshot_tree(&checkout);
    make_readonly(&checkout);

    // 1. Personal init from inside the read-only checkout.
    let output = run_personal(
        &checkout,
        &home,
        &empty_bin,
        &["init", "--personal", "Demo Project"],
        &[],
    );
    assert!(output.status.success(), "init: {}", stderr(&output));
    assert!(stdout(&output).contains("Slug: demo-project"));
    assert!(stdout(&output).contains("Profile: personal"));

    let managed = home.join("xdg-data/hodei/boards/projects/demo-project");
    assert!(managed.join("project.toml").is_file(), "manifest missing");
    assert!(managed.join("boards.db").is_file(), "journal missing");
    assert!(managed.join("tasks").is_dir(), "tasks dir missing");
    let managed_tree = snapshot_tree(&managed);
    for key in managed_tree.keys() {
        assert!(!key.starts_with("backlog"), "legacy layout leaked: {key}");
        assert!(!key.ends_with(".board"), "board file leaked: {key}");
        assert!(!key.ends_with("config.yml"), "legacy config leaked: {key}");
    }

    // 2. Create two tasks from another directory.
    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "task",
            "create",
            "First task",
            "--personal",
            "demo-project",
            "--description",
            "Does the first thing",
            "--ac",
            "first works",
        ],
        &[],
    );
    assert!(output.status.success(), "create 1: {}", stderr(&output));
    assert!(stdout(&output).contains("Created task TASK-1"));
    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "task",
            "create",
            "Follow-up",
            "--personal",
            "demo-project",
            "--depends-on",
            "TASK-1",
            "--notes",
            "a working note",
        ],
        &[],
    );
    assert!(output.status.success(), "create 2: {}", stderr(&output));
    assert!(stdout(&output).contains("Created task TASK-2"));

    // 3. Edit from inside the read-only checkout: the write must
    // land in managed storage, never in the checkout.
    let output = run_personal(
        &checkout,
        &home,
        &empty_bin,
        &[
            "task",
            "edit",
            "TASK-2",
            "--personal",
            "demo-project",
            "--title",
            "Follow-up edited",
            "--status",
            "In Progress",
            "--ac",
            "follow-up works",
        ],
        &[],
    );
    assert!(output.status.success(), "edit: {}", stderr(&output));
    assert!(stdout(&output).contains("Updated task TASK-2"));

    // 4. Reopen from elsewhere, by slug (plain) and by catalog
    // HRN (JSON): both show the edit.
    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["task", "list", "--personal", "demo-project", "--plain"],
        &[],
    );
    assert!(output.status.success(), "list: {}", stderr(&output));
    let list = stdout(&output);
    assert!(list.contains("TASK-1 - First task [To Do]"), "{list}");
    assert!(
        list.contains("TASK-2 - Follow-up edited [In Progress]"),
        "{list}"
    );
    assert!(list.contains("depends on TASK-1"), "{list}");

    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "task",
            "view",
            "TASK-2",
            "--personal",
            "hrn:hodei:boards:global:local:Project/demo-project",
            "--json",
        ],
        &[],
    );
    assert!(output.status.success(), "view: {}", stderr(&output));
    let view = stdout(&output);
    assert!(view.contains("\"kind\":\"personal-task-view\""), "{view}");
    assert!(view.contains("\"title\":\"Follow-up edited\""), "{view}");
    assert!(view.contains("\"status\":\"In Progress\""), "{view}");
    assert!(view.contains("follow-up works"), "{view}");
    assert!(view.contains("a working note"), "{view}");

    // 5. Reusing an occupied slug refuses instead of adopting;
    // a repeated display name takes the next free derived slug.
    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "init",
            "--personal",
            "Demo Project",
            "--slug",
            "demo-project",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("demo-project"),
        "{}",
        stderr(&output)
    );
    let again = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["init", "--personal", "Demo Project"],
        &[],
    );
    assert!(again.status.success(), "second init: {}", stderr(&again));
    assert!(stdout(&again).contains("Slug: demo-project-2"));
    let second_root = home.join("xdg-data/hodei/boards/projects/demo-project-2");
    assert!(second_root.join("project.toml").is_file());

    // 6. The writable gate (HDB-384): a session bound to the
    // demo project blocks a contrary explicit personal write,
    // while agreeing writes keep working.
    let other_init = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "init",
            "--personal",
            "Other Project",
            "--slug",
            "other-project",
        ],
        &[],
    );
    assert!(
        other_init.status.success(),
        "init other: {}",
        stderr(&other_init)
    );
    let bind = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &[
            "context",
            "bind-session",
            "--session",
            "s1",
            "--project",
            "demo-project",
        ],
        &[],
    );
    assert!(bind.status.success(), "bind: {}", stderr(&bind));
    let blocked = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["task", "create", "Blocked", "--personal", "other-project"],
        &[("HODEI_BOARDS_SESSION", "s1")],
    );
    assert_eq!(blocked.status.code(), Some(1));
    assert!(
        stderr(&blocked).contains("contradicts session"),
        "{}",
        stderr(&blocked)
    );
    let allowed = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["task", "create", "Allowed", "--personal", "demo-project"],
        &[("HODEI_BOARDS_SESSION", "s1")],
    );
    assert!(allowed.status.success(), "allowed: {}", stderr(&allowed));
    assert!(stdout(&allowed).contains("Created task TASK-3"));

    // 7. Missing blocks writes (and reads surface not-found):
    // a catalogued project whose directory was removed.
    let ghost_init = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["init", "--personal", "Ghost", "--slug", "ghost"],
        &[],
    );
    assert!(
        ghost_init.status.success(),
        "init ghost: {}",
        stderr(&ghost_init)
    );
    let ghost_root = home.join("xdg-data/hodei/boards/projects/ghost");
    fs::remove_dir_all(&ghost_root).expect("remove ghost dir");
    let blocked = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["task", "create", "Nope", "--personal", "ghost"],
        &[],
    );
    assert_eq!(blocked.status.code(), Some(1));
    assert!(stderr(&blocked).contains("missing"), "{}", stderr(&blocked));
    let missing_read = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["task", "list", "--personal", "ghost"],
        &[],
    );
    assert_eq!(missing_read.status.code(), Some(1));

    // 8. Checkout untouched: same tree bytes, same HEAD, and no
    // Boards files appeared inside it.
    make_writable(&checkout);
    let checkout_after = snapshot_tree(&checkout);
    assert_eq!(checkout_after, checkout_before);
    let head_after = stdout(&git_at(&checkout, &["rev-parse", "HEAD"]));
    assert_eq!(head_after, head_before);
    for key in checkout_after.keys() {
        assert!(!key.starts_with("backlog/"), "backlog leaked: {key}");
        assert!(!key.ends_with(".board"), "board leaked: {key}");
    }

    // 9. HOME gained files only below hodei/boards.
    let home_tree = snapshot_tree(&home);
    assert!(!home_tree.is_empty());
    for key in home_tree.keys() {
        if key.ends_with('/') {
            continue;
        }
        let parts: Vec<&str> = key.split('/').collect();
        let under_boards = parts
            .windows(2)
            .any(|pair| pair[0] == "hodei" && pair[1] == "boards");
        assert!(under_boards, "file outside Boards dirs: {key}");
    }
    assert!(home.join("xdg-config/hodei/boards/catalog.toml").is_file());
}

#[test]
fn personal_selection_is_required_for_the_managed_profile() {
    let base = TempBase::new("personal-isolation");
    let home = base.path().join("home");
    let empty_bin = base.path().join("empty-bin");
    let plain_dir = base.path().join("plain");
    for dir in [&home, &empty_bin, &plain_dir] {
        fs::create_dir_all(dir).expect("fixture dirs");
    }

    // Without --personal, task commands keep the legacy
    // behaviour: no checkout project means the historical
    // not-found refusal, and nothing is created.
    let output = run_personal(
        &plain_dir,
        &home,
        &empty_bin,
        &["task", "list", "--plain"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("No Backlog.md project found"));
    assert!(!plain_dir.join("backlog").exists());

    // An unknown personal selector is a typed refusal, never a
    // silent fallback to the checkout profile.
    let output = run_personal(
        &plain_dir,
        &home,
        &empty_bin,
        &["task", "list", "--personal", "no-such-project"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(!plain_dir.join("backlog").exists());
    assert!(!home.join("xdg-data/hodei/boards/projects").exists());

    // Legacy options stay refused in the personal profile.
    let output = run_personal(
        &plain_dir,
        &home,
        &empty_bin,
        &["init", "--personal", "Mix", "--backlog-dir", "backlog"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("--personal"),
        "{}",
        stderr(&output)
    );
    assert!(!plain_dir.join("backlog").exists());
}

#[cfg(unix)]
#[test]
fn personal_explicit_path_never_invokes_git() {
    use std::os::unix::fs::PermissionsExt;
    let base = TempBase::new("personal-fake-git");
    let home = base.path().join("home");
    let fake_bin = base.path().join("fake-bin");
    let elsewhere = base.path().join("elsewhere");
    for dir in [&home, &fake_bin, &elsewhere] {
        fs::create_dir_all(dir).expect("fixture dirs");
    }
    // A `git` that records every invocation and fails: any probe
    // from the personal path would have to use it (bare name via
    // PATH) and would leave the marker behind.
    let script = fake_bin.join("git");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOME/fake-git-invocations.log\"\nexit 1\n",
    )
    .expect("fake git script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("fake git executable");

    let output = run_personal(
        &elsewhere,
        &home,
        &fake_bin,
        &["init", "--personal", "Demo"],
        &[],
    );
    assert!(output.status.success(), "init: {}", stderr(&output));
    let output = run_personal(
        &elsewhere,
        &home,
        &fake_bin,
        &["task", "create", "First", "--personal", "demo"],
        &[],
    );
    assert!(output.status.success(), "create: {}", stderr(&output));
    let output = run_personal(
        &elsewhere,
        &home,
        &fake_bin,
        &["task", "list", "--personal", "demo"],
        &[],
    );
    assert!(output.status.success(), "list: {}", stderr(&output));
    let output = run_personal(
        &elsewhere,
        &home,
        &fake_bin,
        &["task", "view", "TASK-1", "--personal", "demo"],
        &[],
    );
    assert!(output.status.success(), "view: {}", stderr(&output));

    assert!(
        !home.join("fake-git-invocations.log").exists(),
        "the personal path invoked git"
    );
}

#[test]
fn personal_unknown_selector_never_matches_legacy_ancestor() {
    let base = TempBase::new("personal-unknown-ancestor");
    let home = base.path().join("home");
    let empty_bin = base.path().join("empty-bin");
    let legacy = base.path().join("legacyproj");
    let inside = legacy.join("sub");
    for dir in [&home, &empty_bin, &inside] {
        fs::create_dir_all(dir).expect("fixture dirs");
    }
    fs::create_dir_all(legacy.join("backlog/tasks")).expect("legacy dirs");
    fs::write(
        legacy.join("backlog/config.yml"),
        "project_name: LegacyProj\nstatuses: [To Do, Done]\ntask_prefix: T\n",
    )
    .expect("legacy config");
    let before = snapshot_tree(&legacy);

    // The selector names the legacy ancestor's folder, but it is
    // absent from the personal catalog: typed not-found, nothing
    // created, legacy tree untouched, for read and write alike.
    for args in [
        vec!["task", "list", "--personal", "legacyproj"],
        vec!["task", "create", "Nope", "--personal", "legacyproj"],
    ] {
        let output = run_personal(&inside, &home, &empty_bin, &args, &[]);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).contains("No known project matches the explicit selection"),
            "{args:?}: {}",
            stderr(&output)
        );
        assert_eq!(snapshot_tree(&legacy), before, "{args:?}");
        assert!(
            !home.join("xdg-data/hodei/boards/projects").exists(),
            "{args:?} created a personal project"
        );
    }
}

#[cfg(unix)]
#[test]
fn personal_init_rolls_back_created_directory_when_catalog_save_fails() {
    let base = TempBase::new("personal-rollback");
    let home = base.path().join("home");
    let empty_bin = base.path().join("empty-bin");
    let elsewhere = base.path().join("elsewhere");
    for dir in [&home, &empty_bin, &elsewhere] {
        fs::create_dir_all(dir).expect("fixture dirs");
    }
    let seeded = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["init", "--personal", "Prior", "--slug", "prior"],
        &[],
    );
    assert!(seeded.status.success(), "seed init: {}", stderr(&seeded));
    let catalog_file = home.join("xdg-config/hodei/boards/catalog.toml");
    let prior_catalog = fs::read(&catalog_file).expect("prior catalog bytes");
    let config_dir = catalog_file.parent().expect("catalog parent").to_path_buf();

    // Freeze the config directory after seeding: the catalog
    // still loads, the project directory is created under the
    // data home, and only the final catalog save must fail.
    make_readonly(&config_dir);
    let output = run_personal(
        &elsewhere,
        &home,
        &empty_bin,
        &["init", "--personal", "Victim", "--slug", "victim"],
        &[],
    );
    make_writable(&config_dir);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("catalog.toml"),
        "{}",
        stderr(&output)
    );
    let projects = home.join("xdg-data/hodei/boards/projects");
    assert!(
        !projects.join("victim").exists(),
        "rolled-back project directory must be gone"
    );
    assert!(projects.join("prior/project.toml").is_file());
    assert_eq!(
        fs::read(&catalog_file).expect("catalog after failure"),
        prior_catalog,
        "prior catalog must stay intact"
    );
}
