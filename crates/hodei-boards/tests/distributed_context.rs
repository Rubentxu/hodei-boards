//! Integration tests for distributed context identity (HDB-68 /
//! DIST-CTX2): two users with different checkout paths, accounts and
//! XDG homes resolve the same committed project; an invalid personal
//! descriptor explains its origin without displacing the committed
//! link; clearing the cache preserves drafts and pending records.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const COMMITTED_BOARD: &str = "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n";

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("hodei-boards-dist-context-{tag}-{nanos}-{unique}"));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    for var in [
        "BACKLOG_CWD",
        "HODEI_BOARDS_ASSOCIATION_FILE",
        "HODEI_BOARDS_WORKSPACE_FILE",
        "HODEI_BOARDS_CACHE_DIR",
        "HODEI_BOARDS_NO_CACHE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        command.env_remove(var);
    }
    command
}

fn run(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = binary();
    command.args(args).current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_project(root: &Path, project_name: &str) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{project_name}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: true\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n"
        ),
    )
    .expect("config");
}

fn make_checkout(root: &Path) {
    make_project(root, "Mono Project");
    git(root, &["init", "-q"]);
    git(
        root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    fs::write(root.join(".board"), COMMITTED_BOARD).expect(".board");
}

fn explain_json(cwd: &Path, env: &[(&str, &str)]) -> Value {
    let output = run(cwd, &["context", "explain", "--json"], env);
    assert!(
        output.status.success(),
        "explain failed: stderr={} stdout={}",
        stderr(&output),
        stdout(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("explain JSON")
}

/// Criterion 1: two users, two checkout paths, two XDG homes and two
/// accounts resolve the same committed project. User B additionally
/// reaches the canonical instance through a local alias (`prod`) and
/// overrides only their account tenant/source in their descriptor.
#[test]
fn two_users_resolve_the_same_project_without_personal_paths_or_secrets() {
    let checkout_a = scratch("user-a");
    let checkout_b = scratch("user-b-checkout");
    make_checkout(&checkout_a);
    make_checkout(&checkout_b);
    // User A: bare XDG config home, committed link only.
    let xdg_a = scratch("user-a-xdg");
    // User B: alias registry + descriptor under the alias segment.
    let xdg_b = scratch("user-b-xdg");
    let app_b = xdg_b.join("hodei/boards");
    fs::create_dir_all(app_b.join("instances/prod/tenants/acme")).expect("b descriptor dir");
    fs::write(app_b.join("instances.toml"), "prod = \"hodei.example\"\n").expect("aliases");
    fs::write(
        app_b.join("instances/prod/tenants/acme/boards.board"),
        "version = 1\n[board]\ninstance = \"prod\"\ntenant = \"beta-user\"\nproject = \"boards\"\nsource = \"mono-beta\"\n",
    )
    .expect("b descriptor");
    // Preferences follow the effective (alias, account) pair shown by
    // resolution, under the same per-user instances tree.
    fs::create_dir_all(app_b.join("instances/prod/tenants/beta-user")).expect("b prefs dir");
    fs::write(
        app_b.join("instances/prod/tenants/beta-user/preferences.toml"),
        "version = 1\neditor = \"hx\"\n",
    )
    .expect("b preferences");

    let explained_a = explain_json(
        &checkout_a,
        &[("XDG_CONFIG_HOME", xdg_a.to_str().expect("utf8"))],
    );
    assert_eq!(explained_a["origin"], "board-file", "{explained_a}");
    assert_eq!(explained_a["instance"], "hodei.example", "{explained_a}");
    assert_eq!(explained_a["tenant"], "acme", "{explained_a}");
    assert_eq!(explained_a["project"], "boards", "{explained_a}");

    let explained_b = explain_json(
        &checkout_b,
        &[("XDG_CONFIG_HOME", xdg_b.to_str().expect("utf8"))],
    );
    assert_eq!(
        explained_b["origin"], "personal-association",
        "{explained_b}"
    );
    // The alias names the same canonical instance the committed
    // `.board` declares; only the account scope is personal.
    assert_eq!(explained_b["instance"], "prod", "{explained_b}");
    assert_eq!(explained_b["tenant"], "beta-user", "{explained_b}");
    assert_eq!(explained_b["project"], "boards", "{explained_b}");
    assert_eq!(explained_b["source"], "mono-beta", "{explained_b}");
    let candidate_b = &explained_b["candidates"][0];
    assert!(
        candidate_b["personalDescriptorPath"]
            .as_str()
            .expect("descriptor path")
            .ends_with("instances/prod/tenants/acme/boards.board"),
        "{explained_b}"
    );
    assert!(
        candidate_b["personalPreferencesPath"]
            .as_str()
            .expect("preferences path")
            .ends_with("instances/prod/tenants/beta-user/preferences.toml"),
        "{explained_b}"
    );

    // The shared, versioned identity is byte-identical in both
    // checkouts and carries no personal path or secret material.
    let board_a = fs::read_to_string(checkout_a.join(".board")).expect("board a");
    let board_b = fs::read_to_string(checkout_b.join(".board")).expect("board b");
    assert_eq!(board_a, board_b);
    assert_eq!(board_a, COMMITTED_BOARD);
    for forbidden in ["token", "password", "secret", "/home/", "beta-user"] {
        assert!(
            !board_a.contains(forbidden),
            "committed .board must not contain {forbidden:?}"
        );
    }

    let _ = fs::remove_dir_all(&checkout_a);
    let _ = fs::remove_dir_all(&checkout_b);
    let _ = fs::remove_dir_all(&xdg_a);
    let _ = fs::remove_dir_all(&xdg_b);
}

/// Criterion 3: an invalid personal descriptor (unknown version, then
/// malformed) explains its origin and leaves the committed link in
/// full force; an invalid committed `.board` falls back to a local
/// project with the reason attached; the env-named association keeps
/// its HDB-67 hard-failure contract.
#[test]
fn invalid_descriptors_explain_origin_without_altering_the_link() {
    let root = scratch("invalid-descriptor");
    make_checkout(&root);
    let xdg = scratch("invalid-xdg");
    let descriptor_dir = xdg.join("hodei/boards/instances/hodei.example/tenants/acme");
    fs::create_dir_all(&descriptor_dir).expect("descriptor dir");
    let descriptor = descriptor_dir.join("boards.board");
    let env = [("XDG_CONFIG_HOME", xdg.to_str().expect("utf8"))];

    for (seed, needle) in [
        (
            "version = 99\n[board]\ntenant = \"beta-user\"\n",
            "unsupported association version",
        ),
        ("this line has no separator\n", "expected a `key = value`"),
    ] {
        fs::write(&descriptor, seed).expect("descriptor");
        let explained = explain_json(&root, &env);
        assert_eq!(explained["origin"], "board-file", "{explained}");
        assert_eq!(explained["instance"], "hodei.example", "{explained}");
        assert_eq!(explained["tenant"], "acme", "{explained}");
        let candidate = &explained["candidates"][0];
        assert_eq!(candidate["associationRejected"], true, "{explained}");
        let reason = candidate["rejectionReason"].as_str().expect("reason");
        assert!(
            reason.contains("personal descriptor"),
            "origin must be explained: {reason}"
        );
        assert!(
            reason.contains(descriptor.to_str().expect("utf8")),
            "origin path must be named: {reason}"
        );
        assert!(reason.contains(needle), "reason must explain: {reason}");
    }

    // Without the personal descriptor, an invalid committed `.board`
    // degrades to a local Git project with the origin attached.
    let _ = fs::remove_file(&descriptor);
    fs::write(
        root.join(".board"),
        "version = 2\n[board]\ninstance = \"hodei.example\"\n",
    )
    .expect("bad board");
    let explained = explain_json(&root, &env);
    assert_eq!(explained["origin"], "git-local", "{explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], true, "{explained}");
    let reason = candidate["rejectionReason"].as_str().expect("reason");
    assert!(
        reason.contains(".board") && reason.contains("unsupported association version"),
        "{reason}"
    );

    // Credential-shaped keys are rejected at parse time as well.
    fs::write(root.join(".board"), "token = \"s3cr3t\"\n").expect("secret board");
    let explained = explain_json(&root, &env);
    assert_eq!(explained["origin"], "git-local", "{explained}");
    let reason = explained["candidates"][0]["rejectionReason"]
        .as_str()
        .expect("reason");
    assert!(reason.contains("system secret store"), "{reason}");

    // The env-named personal association keeps failing hard (HDB-67).
    let env_named = root.join("named.board");
    fs::write(&env_named, "version = 99\n").expect("env descriptor");
    let failed = run(
        &root,
        &["context", "explain", "--json"],
        &[(
            "HODEI_BOARDS_ASSOCIATION_FILE",
            env_named.to_str().expect("utf8"),
        )],
    );
    assert!(!failed.status.success());
    assert!(
        stderr(&failed).contains("Invalid board association"),
        "stderr: {}",
        stderr(&failed)
    );

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&xdg);
}

/// Criterion 2: the task cache lives under `$XDG_CACHE_HOME/hodei-boards`;
/// clearing the cache removes only that tree, while a CLI-created
/// draft and a pending proposal record survive and stay listable.
#[test]
fn clearing_the_cache_preserves_drafts_and_pending_records() {
    let root = scratch("cache-clear");
    make_project(&root, "Cache Project");
    let xdg_cache = scratch("xdg-cache");
    let xdg_config = scratch("xdg-config");
    let env = [
        ("XDG_CACHE_HOME", xdg_cache.to_str().expect("utf8")),
        ("XDG_CONFIG_HOME", xdg_config.to_str().expect("utf8")),
    ];

    let created = run(&root, &["draft", "create", "Keep Me"], &env);
    assert!(created.status.success(), "stderr: {}", stderr(&created));

    // A pending proposal record in the project store.
    let pending = root.join("backlog/.proposals/op-1/record.toml");
    fs::create_dir_all(pending.parent().expect("parent")).expect("pending dir");
    fs::write(&pending, "state = \"prepared\"\n").expect("pending record");
    // A personal config sentinel that is not cache.
    let config_sentinel = xdg_config.join("hodei/boards/keep.toml");
    fs::create_dir_all(config_sentinel.parent().expect("parent")).expect("config dir");
    fs::write(&config_sentinel, "keep = true\n").expect("config sentinel");
    // Cache payload as the task reader would leave it.
    let cache_dir = xdg_cache.join("hodei-boards");
    fs::create_dir_all(cache_dir.join("sub")).expect("cache dir");
    fs::write(cache_dir.join("tasks-1.bin"), "cache-bytes").expect("cache file");
    fs::write(cache_dir.join("sub/blob.bin"), "blob").expect("cache blob");

    let dirs = hodei_boards_backlog::workspace::BoardsDirs {
        config_home: Some(xdg_config.clone()),
        data_home: Some(xdg_cache.join("data-home")),
        state_home: Some(xdg_cache.join("state-home")),
        cache_home: Some(xdg_cache.clone()),
        runtime_dir: None,
    };
    let report = hodei_boards_backlog::workspace::clear_cache(&dirs).expect("clear cache");
    assert_eq!(report.removed_files, 2, "{report:?}");
    assert!(!cache_dir.exists(), "cache tree removed");

    // Draft and pending records survive, and the draft still lists.
    assert!(pending.is_file(), "pending record must survive");
    assert!(config_sentinel.is_file(), "config must survive");
    let listed = run(&root, &["draft", "list", "--plain"], &env);
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));
    assert!(
        stdout(&listed).contains("Keep Me"),
        "draft must survive cache clearing: {}",
        stdout(&listed)
    );

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&xdg_cache);
    let _ = fs::remove_dir_all(&xdg_config);
}

fn write_descriptor(xdg: &Path, segments: &[&str], content: &str) -> PathBuf {
    assert_eq!(segments.len(), 3, "instance, tenant, project");
    let dir = xdg
        .join("hodei/boards/instances")
        .join(segments[0])
        .join("tenants")
        .join(segments[1]);
    fs::create_dir_all(&dir).expect("descriptor dir");
    let path = dir.join(format!("{}.board", segments[2]));
    fs::write(&path, content).expect("descriptor");
    path
}

/// B1 probes: the committed repository binding governs personal
/// descriptors. P1: a fork does not inherit personal scope either.
/// P2: a descriptor declaring a different matching repository does
/// not replace the committed declaration. P3: omitted descriptor
/// fields inherit the committed scope.
#[test]
fn committed_repository_binding_governs_personal_descriptors() {
    // P1: fork remote, committed declares org/mono, descriptor has
    // no [repository] at all.
    let fork = scratch("b1-fork");
    make_project(&fork, "Mono Project");
    git(&fork, &["init", "-q"]);
    git(
        &fork,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fork/mono.git",
        ],
    );
    fs::write(fork.join(".board"), COMMITTED_BOARD).expect(".board");
    let xdg1 = scratch("b1-fork-xdg");
    write_descriptor(
        &xdg1,
        &["hodei.example", "acme", "boards"],
        "version = 1\n[board]\ntenant = \"beta-user\"\n",
    );
    let explained = explain_json(&fork, &[("XDG_CONFIG_HOME", xdg1.to_str().expect("utf8"))]);
    assert_eq!(explained["origin"], "git-local", "P1: {explained}");
    assert_eq!(explained["tenant"], "local", "P1: {explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], true, "P1: {explained}");
    assert_eq!(
        candidate["repository"]["declaredRepository"], "org/mono",
        "P1: {explained}"
    );
    assert_eq!(
        candidate["repository"]["repositoryMatches"], false,
        "P1: {explained}"
    );

    // P2: descriptor declares other/mono (which has a matching
    // remote); the committed org/mono declaration must govern.
    let root2 = scratch("b1-other-repo");
    make_checkout(&root2);
    git(
        &root2,
        &[
            "remote",
            "add",
            "other",
            "https://example.invalid/other/mono.git",
        ],
    );
    let xdg2 = scratch("b1-other-xdg");
    write_descriptor(
        &xdg2,
        &["hodei.example", "acme", "boards"],
        "version = 1\n[board]\ntenant = \"beta-user\"\n[repository]\nname = \"other/mono\"\n",
    );
    let explained = explain_json(&root2, &[("XDG_CONFIG_HOME", xdg2.to_str().expect("utf8"))]);
    assert_eq!(explained["origin"], "board-file", "P2: {explained}");
    assert_eq!(explained["tenant"], "acme", "P2: {explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], true, "P2: {explained}");
    assert!(
        candidate["rejectionReason"]
            .as_str()
            .expect("reason")
            .contains("committed binding governs"),
        "P2: {explained}"
    );
    assert_eq!(
        candidate["repository"]["declaredRepository"], "org/mono",
        "P2: {explained}"
    );
    assert_eq!(
        candidate["repository"]["repositoryMatches"], true,
        "P2: {explained}"
    );

    // P3: descriptor declares only tenant; instance and project are
    // inherited from the committed .board, not defaults.
    let root3 = scratch("b1-partial");
    make_checkout(&root3);
    let xdg3 = scratch("b1-partial-xdg");
    write_descriptor(
        &xdg3,
        &["hodei.example", "acme", "boards"],
        "version = 1\n[board]\ntenant = \"beta-user\"\n",
    );
    let explained = explain_json(&root3, &[("XDG_CONFIG_HOME", xdg3.to_str().expect("utf8"))]);
    assert_eq!(
        explained["origin"], "personal-association",
        "P3: {explained}"
    );
    assert_eq!(explained["instance"], "hodei.example", "P3: {explained}");
    assert_eq!(explained["tenant"], "beta-user", "P3: {explained}");
    assert_eq!(explained["project"], "boards", "P3: {explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], false, "P3: {explained}");
    assert_eq!(
        candidate["repository"]["declaredRepository"], "org/mono",
        "P3: {explained}"
    );

    let _ = fs::remove_dir_all(&fork);
    let _ = fs::remove_dir_all(&xdg1);
    let _ = fs::remove_dir_all(&root2);
    let _ = fs::remove_dir_all(&xdg2);
    let _ = fs::remove_dir_all(&root3);
    let _ = fs::remove_dir_all(&xdg3);
}

/// B1/B2 edge probes: an invalid committed `.board` (unknown
/// version) must not reveal a descriptor planted at the default
/// local/local scope, and credential-shaped keys reject the whole
/// association in every section spelling.
#[test]
fn invalid_committed_board_reveals_no_phantom_scope_and_credentials_reject() {
    let root = scratch("b1-phantom");
    make_checkout(&root);
    fs::write(
        root.join(".board"),
        "version = 99\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n",
    )
    .expect("bad board");
    let xdg = scratch("b1-phantom-xdg");
    // Planted at the would-be default lookup (local/local/<slug>):
    // it must never apply without a valid committed association.
    write_descriptor(
        &xdg,
        &["local", "local", "Mono-Project"],
        "version = 1\n[board]\ntenant = \"phantom\"\n",
    );
    let explained = explain_json(&root, &[("XDG_CONFIG_HOME", xdg.to_str().expect("utf8"))]);
    assert_eq!(explained["origin"], "git-local", "{explained}");
    assert_eq!(explained["tenant"], "local", "{explained}");
    assert_eq!(explained["instance"], "local", "{explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], true, "{explained}");
    assert!(
        candidate["rejectionReason"]
            .as_str()
            .expect("reason")
            .contains("unsupported association version"),
        "{explained}"
    );

    // B2 variants through the binary: compound spellings and a
    // credential key hiding in an unknown section all reject.
    for content in [
        "bearer_token = \"x\"\n",
        "secret_key = \"x\"\n",
        "passwd = \"x\"\n",
        "[other]\ntoken = \"x\"\n",
    ] {
        fs::write(root.join(".board"), content).expect("credential board");
        let explained = explain_json(&root, &[]);
        assert_eq!(explained["origin"], "git-local", "{content:?}: {explained}");
        let reason = explained["candidates"][0]["rejectionReason"]
            .as_str()
            .expect("reason");
        assert!(
            reason.contains("system secret store"),
            "{content:?}: {reason}"
        );
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&xdg);
}
