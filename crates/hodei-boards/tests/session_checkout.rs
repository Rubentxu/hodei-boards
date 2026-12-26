//! Session pinning to a real clone and worktree (HDB-69 / DIST-CTX3):
//! two worktree sessions of one clone keep distinct tasks, a pinned
//! session revalidates its checkout before writing (never redirecting
//! a previous write to another destination), and two clones on the
//! same branch name do not collide in the effective destination
//! reported as JSON.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("hodei-boards-session-{tag}-{nanos}-{unique}"));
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
    fs::write(root.join("backlog/tasks/.gitkeep"), "").expect("gitkeep tasks");
    fs::write(root.join("backlog/drafts/.gitkeep"), "").expect("gitkeep drafts");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{project_name}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n"
        ),
    )
    .expect("config");
}

/// Creates a committed Git clone whose `main` worktree is `root`.
fn make_repo(root: &Path) {
    make_project(root, "Session Project");
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

fn add_worktree(repo: &Path, branch: &str, path: &Path) {
    let _ = fs::remove_dir_all(path);
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().expect("utf8 path"),
        ],
    );
}

fn task_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("backlog/tasks");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();
    files
}

fn task_corpus(root: &Path) -> String {
    let mut corpus = String::new();
    for file in task_files(root) {
        corpus.push_str(&fs::read_to_string(&file).expect("task file"));
        corpus.push('\n');
    }
    corpus
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

/// Criterion 1 (CLI): two sessions in worktrees of one clone keep
/// distinct tasks, with IDs coordinated through the shared clone but
/// files landing only in their own worktree.
#[test]
fn worktree_sessions_keep_distinct_tasks_in_one_clone() {
    let repo = scratch("clone");
    make_repo(&repo);
    let wt_a = scratch("wta");
    let wt_b = scratch("wtb");
    add_worktree(&repo, "feature-a", &wt_a);
    add_worktree(&repo, "feature-b", &wt_b);

    let created_a = run(
        &wt_a,
        &["task", "create", "Alpha worktree task", "--plain"],
        &[],
    );
    assert!(
        created_a.status.success(),
        "create in wt-a failed: {}",
        stderr(&created_a)
    );
    let created_b = run(
        &wt_b,
        &["task", "create", "Beta worktree task", "--plain"],
        &[],
    );
    assert!(
        created_b.status.success(),
        "create in wt-b failed: {}",
        stderr(&created_b)
    );

    let files_a = task_files(&wt_a);
    let files_b = task_files(&wt_b);
    assert_eq!(files_a.len(), 1, "wt-a holds exactly its task: {files_a:?}");
    assert_eq!(files_b.len(), 1, "wt-b holds exactly its task: {files_b:?}");
    assert_ne!(
        files_a[0].file_name(),
        files_b[0].file_name(),
        "shared clone coordinates distinct task IDs"
    );
    assert!(task_corpus(&wt_a).contains("Alpha worktree task"));
    assert!(!task_corpus(&wt_a).contains("Beta worktree task"));
    assert!(task_corpus(&wt_b).contains("Beta worktree task"));
    assert!(!task_corpus(&wt_b).contains("Alpha worktree task"));

    let list_a = run(&wt_a, &["task", "list", "--plain"], &[]);
    assert!(list_a.status.success());
    assert!(stdout(&list_a).contains("Alpha worktree task"));
    assert!(!stdout(&list_a).contains("Beta worktree task"));
    let list_b = run(&wt_b, &["task", "list", "--plain"], &[]);
    assert!(list_b.status.success());
    assert!(stdout(&list_b).contains("Beta worktree task"));
    assert!(!stdout(&list_b).contains("Alpha worktree task"));

    cleanup(&repo);
    cleanup(&wt_a);
    cleanup(&wt_b);
}

/// Criterion 3 (JSON): two clones on the same branch name report
/// distinct effective checkout destinations, and the explanation
/// never exposes another account's personal descriptor.
#[test]
fn two_clones_same_branch_have_distinct_destinations_in_json() {
    let board = "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n";
    let mut clones = Vec::new();
    for tag in ["clonealpha", "clonebeta"] {
        let root = scratch(tag);
        make_project(&root, "Mono Project");
        fs::write(root.join(".board"), board).expect(".board");
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.invalid"]);
        git(&root, &["config", "user.name", "Tester"]);
        git(
            &root,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/org/mono.git",
            ],
        );
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
        clones.push(root);
    }
    // Another account's descriptor planted in the same XDG home must
    // never surface in this user's explanation.
    let xdg = scratch("xdg");
    let other_dir = xdg.join("hodei/boards/instances/hodei.example/tenants/other-tenant");
    fs::create_dir_all(&other_dir).expect("other tenant dir");
    fs::write(
        other_dir.join("boards.board"),
        "version = 1\n[board]\ntenant = \"other-tenant\"\n",
    )
    .expect("other descriptor");

    let mut destinations = Vec::new();
    for root in &clones {
        let output = run(
            root,
            &["context", "explain", "--json"],
            &[("XDG_CONFIG_HOME", xdg.to_str().expect("utf8 xdg"))],
        );
        assert!(
            output.status.success(),
            "explain failed: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        assert!(
            !text.contains("other-tenant"),
            "another account must not be exposed: {text}"
        );
        let explained: Value = serde_json::from_str(&text).expect("explain JSON");
        assert_eq!(explained["ambiguous"], false, "{explained}");
        let candidate = &explained["candidates"][0];
        assert_eq!(candidate["selected"], true, "{explained}");
        let checkout = &candidate["checkout"];
        assert_eq!(checkout["branch"], "main", "same branch name: {explained}");
        assert_eq!(checkout["detached"], false, "{explained}");
        assert!(
            checkout["commonDir"]
                .as_str()
                .is_some_and(|dir| dir.ends_with(".git")),
            "clone identity (common dir) in JSON: {explained}"
        );
        assert!(
            checkout["gitDir"]
                .as_str()
                .is_some_and(|dir| dir.ends_with(".git")),
            "worktree git dir in JSON: {explained}"
        );
        let backlog_path = candidate["backlogPath"]
            .as_str()
            .expect("effective backlog destination");
        let tag = root.file_name().expect("clone dir name").to_str().unwrap();
        assert!(
            backlog_path.contains(tag),
            "destination belongs to this clone: {backlog_path}"
        );
        destinations.push((
            checkout["commonDir"]
                .as_str()
                .expect("commonDir")
                .to_string(),
            checkout["gitDir"].as_str().expect("gitDir").to_string(),
            backlog_path.to_string(),
        ));
    }
    assert_ne!(
        destinations[0].0, destinations[1].0,
        "same branch, distinct clones: common dirs must differ"
    );
    assert_ne!(
        destinations[0].1, destinations[1].1,
        "same branch, distinct clones: git dirs must differ"
    );
    assert_ne!(
        destinations[0].2, destinations[1].2,
        "same branch, distinct clones: backlog destinations must differ"
    );

    for root in &clones {
        cleanup(root);
    }
    cleanup(&xdg);
}

/// Criterion 2 (library): a session opened on one checkout refuses to
/// write after a branch change, a detached HEAD, or a moved worktree,
/// and refuses without creating anything at the old or new path.
#[test]
fn pinned_session_revalidates_checkout_before_writing() {
    use hodei_boards_backlog::locks::acquire_create_lock;
    use hodei_boards_backlog::mutate::{create_task, CreateTaskInput};
    use hodei_boards_backlog::project::ProjectContext;

    let repo = scratch("pinclone");
    make_repo(&repo);
    git(&repo, &["branch", "other"]);
    let wt = scratch("pinwt");
    add_worktree(&repo, "feature-pin", &wt);

    let create = |context: &ProjectContext, title: &str| {
        create_task(
            context,
            CreateTaskInput {
                title: title.to_string(),
                ..Default::default()
            },
        )
    };

    let context = ProjectContext::open(&wt).expect("open pinned session");
    assert!(
        create(&context, "Pinned task").is_ok(),
        "the pinned checkout writes normally"
    );
    assert_eq!(task_files(&wt).len(), 1);

    // Branch change under the pinned session: refuse, write nothing.
    git(&wt, &["checkout", "-q", "other"]);
    let blocked =
        create(&context, "Wrong branch task").expect_err("branch change must refuse the write");
    let message = blocked.to_string();
    assert!(
        message.contains("Checkout changed") && message.contains("feature-pin"),
        "refusal names the pinned branch: {message}"
    );
    assert_eq!(task_files(&wt).len(), 1, "no file lands on the new branch");
    assert!(
        acquire_create_lock(&context).is_err(),
        "the create lock itself revalidates"
    );

    // Returning to the pinned branch makes the same session writable.
    git(&wt, &["checkout", "-q", "feature-pin"]);
    assert!(
        create(&context, "Back on pinned branch").is_ok(),
        "returning to the pinned branch revalidates cleanly"
    );
    assert_eq!(task_files(&wt).len(), 2);

    // Detached HEAD under the pinned session: refuse.
    git(&wt, &["checkout", "-q", "--detach", "HEAD"]);
    let detached =
        create(&context, "Detached task").expect_err("detached HEAD must refuse the write");
    assert!(
        detached.to_string().contains("detached"),
        "refusal names the detached HEAD: {detached}"
    );
    assert_eq!(task_files(&wt).len(), 2);
    git(&wt, &["checkout", "-q", "feature-pin"]);

    // Moved worktree: the pinned root path no longer resolves to the
    // pinned checkout, so the write is refused and nothing is
    // recreated at the old path or written at the new one.
    let moved = wt.with_extension("moved");
    let _ = fs::remove_dir_all(&moved);
    fs::rename(&wt, &moved).expect("move worktree");
    let moved_error =
        create(&context, "Moved task").expect_err("moved worktree must refuse the write");
    assert!(
        moved_error.to_string().contains("Checkout changed"),
        "refusal names the moved worktree: {moved_error}"
    );
    assert!(!wt.exists(), "no write may recreate the old worktree path");
    assert_eq!(
        task_files(&moved).len(),
        2,
        "no write may land in the moved worktree"
    );

    cleanup(&repo);
    cleanup(&moved);
}

/// Minimal persistent MCP client, pinned at launch with `--cwd`.
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
    roots: Vec<String>,
}

impl McpSession {
    fn start(cwd: &Path, args: &[&str]) -> Self {
        let mut command = binary();
        command
            .args(["mcp", "start"])
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn MCP server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
            next_id: 1,
            roots: Vec::new(),
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("open session");
        stdin.write_all(line.as_bytes()).expect("write to MCP");
        stdin.flush().expect("flush to MCP");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }));
        loop {
            let line = self.lines.recv().expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    let roots: Vec<Value> = self
                        .roots
                        .iter()
                        .map(|root| json!({"uri": format!("file://{root}")}))
                        .collect();
                    self.send(&json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"roots": roots}
                    }));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn initialize(&mut self) {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "session-test", "version": "1"}
            }),
        );
        assert!(response.get("result").is_some(), "initialize: {response}");
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn create_task(&mut self, title: &str) -> Value {
        self.request(
            "tools/call",
            json!({"name": "task_create", "arguments": {"title": title}}),
        )
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

fn mcp_text(response: &Value) -> String {
    serde_json::to_string(response).expect("serialize response")
}

/// Criteria 1+2 (persistent MCP): a pinned session keeps its own
/// worktree when the client roots (global context) change, and
/// refuses a write after the branch under it changes, writing
/// nowhere instead of redirecting to the previous destination.
#[test]
fn pinned_mcp_session_stays_in_its_worktree_and_revalidates() {
    let repo = scratch("mcpclone");
    make_repo(&repo);
    git(&repo, &["branch", "other"]);
    let wt_a = scratch("mcpwta");
    let wt_b = scratch("mcpwtb");
    add_worktree(&repo, "feature-mcp-a", &wt_a);
    add_worktree(&repo, "feature-mcp-b", &wt_b);

    let pinned = wt_a.to_str().expect("utf8 wt-a").to_string();
    let mut session = McpSession::start(&wt_a, &["--cwd", &pinned]);
    session.initialize();

    let first = session.create_task("MCP pinned task");
    assert!(
        mcp_text(&first).contains("MCP pinned task") || first.get("error").is_none(),
        "first pinned write succeeds: {first}"
    );
    assert_eq!(task_files(&wt_a).len(), 1, "task lands in wt-a");
    assert!(task_files(&wt_b).is_empty(), "nothing lands in wt-b");

    // Global context change: client roots now name wt-b and the
    // client announces it. The pinned session must not follow.
    session.roots = vec![wt_b.to_str().expect("utf8 wt-b").to_string()];
    session.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/roots/list_changed"
    }));
    let second = session.create_task("MCP still pinned task");
    assert!(
        second.get("error").is_none(),
        "pinned write after roots change succeeds: {second}"
    );
    assert_eq!(task_files(&wt_a).len(), 2, "second task stays in wt-a");
    assert!(
        task_files(&wt_b).is_empty(),
        "roots change never redirects a pinned write to wt-b"
    );

    // Branch change under the pinned session: refuse, write nowhere.
    git(&wt_a, &["checkout", "-q", "other"]);
    let refused = session.create_task("MCP wrong branch task");
    let text = mcp_text(&refused);
    assert!(
        text.contains("Checkout changed"),
        "refusal explains the checkout change: {refused}"
    );
    assert_eq!(task_files(&wt_a).len(), 2, "no file lands after the switch");
    assert!(
        task_files(&wt_b).is_empty(),
        "the refused write is not redirected to wt-b"
    );
    assert!(
        task_files(&repo).is_empty(),
        "the refused write is not redirected to the main worktree"
    );
    session.finish();

    cleanup(&repo);
    cleanup(&wt_a);
    cleanup(&wt_b);
}

/// HDB-67 residue: MCP startup from an ambiguous directory (inner and
/// outer projects both contain it) must refuse like the CLI instead
/// of silently pinning the legacy nearest candidate.
#[test]
fn mcp_start_refuses_ambiguous_directory() {
    let root = scratch("mcpambig");
    make_project(&root, "Outer Project");
    git(&root, &["init", "-q", "-b", "main"]);
    let inner = root.join("pkg/inner");
    make_project(&inner, "Inner Project");
    let deep = inner.join("deep");
    fs::create_dir_all(&deep).expect("deep dir");

    let output = run(&deep, &["mcp", "start"], &[]);
    assert!(
        !output.status.success(),
        "ambiguous MCP startup must fail, stdout: {}",
        stdout(&output)
    );
    let message = stderr(&output);
    assert!(
        message.contains("Ambiguous project"),
        "startup names the ambiguity: {message}"
    );
    assert!(task_files(&inner).is_empty() && task_files(&root).is_empty());

    cleanup(&root);
}

/// Relative file tree under `backlog/`, for untouched-tree assertions.
fn backlog_tree(root: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if let Ok(relative) = path.strip_prefix(base) {
                out.push(relative.display().to_string());
            }
        }
    }
    let mut tree = Vec::new();
    walk(root, &root.join("backlog"), &mut tree);
    tree.sort();
    tree
}

fn draft_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("backlog/drafts");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();
    files
}

/// Creates a draft on `main`, commits it, and points `other` at the
/// same commit so the draft file exists on both branches. Returns
/// the canonical draft ID.
fn seed_draft_on_both_branches(repo: &Path) -> String {
    use hodei_boards_backlog::mutate::CreateTaskInput;
    use hodei_boards_backlog::project::ProjectContext;

    let context = ProjectContext::open(repo).expect("open seed session");
    let created = hodei_boards_backlog::lifecycle::create_draft(
        &context,
        CreateTaskInput {
            title: "Probe draft".to_string(),
            status: Some("Draft".to_string()),
            ..Default::default()
        },
    )
    .expect("create draft");
    let draft_id = created.task.id.clone();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "--no-verify", "-m", "chore: draft"]);
    git(repo, &["branch", "other"]);
    draft_id
}

/// Criterion 2 follow-up (library, reviewer probe): draft writes in
/// a pinned session refuse after a branch change — before any file
/// or lock is touched in the other branch's tree — and recover on
/// returning to the pinned branch.
#[test]
fn draft_writes_refuse_after_branch_change_without_touching_files() {
    use hodei_boards_backlog::lifecycle::{archive_draft, edit_draft, promote_draft};
    use hodei_boards_backlog::mutate::EditTaskInput;
    use hodei_boards_backlog::project::ProjectContext;

    let repo = scratch("draftpin");
    make_repo(&repo);
    let draft_id = seed_draft_on_both_branches(&repo);
    let context = ProjectContext::open(&repo).expect("open pinned session on main");
    assert_eq!(draft_files(&repo).len(), 1, "draft seeded");
    let draft_path = draft_files(&repo)[0].clone();
    let original = fs::read_to_string(&draft_path).expect("draft content");

    git(&repo, &["checkout", "-q", "other"]);
    assert_eq!(
        draft_files(&repo).len(),
        1,
        "the draft file exists on the other branch too"
    );
    let tree_before = backlog_tree(&repo);

    let edited = edit_draft(
        &context,
        &draft_id,
        EditTaskInput {
            add_labels: vec!["probe".to_string()],
            ..Default::default()
        },
    )
    .expect_err("draft edit must refuse after the branch change");
    assert!(
        edited.to_string().contains("Checkout changed"),
        "refusal names the checkout change: {edited}"
    );
    assert_eq!(
        fs::read_to_string(&draft_path).expect("draft content after refusal"),
        original,
        "draft content untouched by the refused edit"
    );
    assert_eq!(
        backlog_tree(&repo),
        tree_before,
        "refused edit touches no file"
    );

    let archived = archive_draft(&context, &draft_id)
        .expect_err("draft archive must refuse after the branch change");
    assert!(
        archived.to_string().contains("Checkout changed"),
        "refusal names the checkout change: {archived}"
    );
    assert_eq!(
        backlog_tree(&repo),
        tree_before,
        "refused archive touches no file"
    );
    assert!(
        !repo.join("backlog/archive/drafts").exists()
            || fs::read_dir(repo.join("backlog/archive/drafts"))
                .expect("archive drafts dir")
                .flatten()
                .count()
                == 0,
        "nothing lands in archive/drafts"
    );

    let promoted = promote_draft(&context, &draft_id)
        .expect_err("draft promote must refuse after the branch change");
    assert!(
        promoted.to_string().contains("Checkout changed"),
        "refusal names the checkout change: {promoted}"
    );
    assert_eq!(
        backlog_tree(&repo),
        tree_before,
        "refused promote creates no transient task"
    );
    assert!(task_files(&repo).is_empty(), "no task copy was created");

    // Recovery: back on the pinned branch the same session writes.
    git(&repo, &["checkout", "-q", "main"]);
    edit_draft(
        &context,
        &draft_id,
        EditTaskInput {
            add_labels: vec!["probe".to_string()],
            ..Default::default()
        },
    )
    .expect("draft edit works again on the pinned branch");
    assert!(
        fs::read_to_string(&draft_path)
            .expect("draft content after recovery")
            .contains("probe"),
        "recovered edit lands in the pinned tree"
    );
    archive_draft(&context, &draft_id).expect("draft archive works on the pinned branch");
    assert!(draft_files(&repo).is_empty(), "draft moved out of drafts/");
    assert_eq!(
        fs::read_dir(repo.join("backlog/archive/drafts"))
            .expect("archive drafts dir")
            .flatten()
            .count(),
        1,
        "archived draft lands in archive/drafts"
    );

    cleanup(&repo);
}

/// Criterion 2 follow-up (persistent MCP, reviewer probe): a pinned
/// session on `main` refuses `task_edit` and `task_archive` on a
/// draft after `git checkout other`, writing nowhere, and recovers
/// on returning to `main`.
#[test]
fn pinned_mcp_session_refuses_draft_writes_after_branch_change() {
    let repo = scratch("mcpdraft");
    make_repo(&repo);
    let draft_id = seed_draft_on_both_branches(&repo);
    let pinned = repo.to_str().expect("utf8 repo").to_string();
    let mut session = McpSession::start(&repo, &["--cwd", &pinned]);
    session.initialize();

    git(&repo, &["checkout", "-q", "other"]);
    let draft_path = draft_files(&repo)[0].clone();
    let original = fs::read_to_string(&draft_path).expect("draft content");
    let tree_before = backlog_tree(&repo);

    let refused_edit = session.request(
        "tools/call",
        json!({"name": "task_edit", "arguments": {"id": draft_id, "labels": ["probe"]}}),
    );
    let text = mcp_text(&refused_edit);
    assert!(
        text.contains("Checkout changed"),
        "MCP draft edit refusal explains the checkout change: {refused_edit}"
    );
    assert_eq!(
        fs::read_to_string(&draft_path).expect("draft content after refusal"),
        original,
        "draft content untouched by the refused MCP edit"
    );
    assert_eq!(
        backlog_tree(&repo),
        tree_before,
        "refused MCP edit touches no file"
    );

    let refused_archive = session.request(
        "tools/call",
        json!({"name": "task_archive", "arguments": {"id": draft_id}}),
    );
    let text = mcp_text(&refused_archive);
    assert!(
        text.contains("Checkout changed"),
        "MCP draft archive refusal explains the checkout change: {refused_archive}"
    );
    assert_eq!(
        backlog_tree(&repo),
        tree_before,
        "refused MCP archive touches no file"
    );
    assert_eq!(
        draft_files(&repo).len(),
        1,
        "draft not moved by refused archive"
    );

    git(&repo, &["checkout", "-q", "main"]);
    let edited = session.request(
        "tools/call",
        json!({"name": "task_edit", "arguments": {"id": draft_id, "labels": ["probe"]}}),
    );
    assert!(
        edited.get("error").is_none(),
        "MCP draft edit recovers on the pinned branch: {edited}"
    );
    assert!(
        fs::read_to_string(&draft_path)
            .expect("draft content after recovery")
            .contains("probe"),
        "recovered MCP edit lands in the pinned tree"
    );
    let archived = session.request(
        "tools/call",
        json!({"name": "task_archive", "arguments": {"id": draft_id}}),
    );
    assert!(
        archived.get("error").is_none(),
        "MCP draft archive recovers on the pinned branch: {archived}"
    );
    assert!(
        draft_files(&repo).is_empty(),
        "draft archived after recovery"
    );
    session.finish();

    cleanup(&repo);
}
