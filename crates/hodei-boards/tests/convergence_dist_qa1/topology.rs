//! Repository and worktree preparation: real Git
//! repositories, twenty linked worktrees built by concurrent
//! project threads, two independent inspect process sessions
//! and the worktree fingerprint. The omitted-hooks posture
//! is applied verbatim from the pass parameters driven by
//! the `faults` module, so base and fault repository sets
//! differ only in that posture.

use super::*;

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

fn run_binary(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run hodei-boards binary")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_of(output: &Output) -> Value {
    let text = stdout_of(output);
    serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {text}\nstderr: {}",
            stderr_of(output)
        )
    })
}

fn git(cwd: &Path, args: &[&str], omit_hooks: bool) {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "commit.gpgsign=false"]);
    if omit_hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    let output = command.args(args).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Creates one committed primary project repository: backlog
/// config (with the pass's hook posture) plus the five homonymous
/// tasks, each carrying a per-project marker line in its body.
pub(super) fn make_project_repo(root: &Path, spec: &ProjectSpec, omit_hooks: bool) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"HDB98 Project p{}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\nbypass_git_hooks: {omit_hooks}\n",
            spec.index
        ),
    )
    .expect("backlog config");
    for task_id in TASKS {
        let number = task_number(task_id);
        fs::write(
            root.join(format!("backlog/tasks/task-{number} - Title {task_id}.md")),
            format!(
                "---\nid: {task_id}\ntitle: Title {task_id}\nstatus: To Do\nassignee:\n  - {}\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nproject-marker: hdb98-p{}\n",
                spec.primary_name, spec.index
            ),
        )
        .expect("task file");
    }
    git(root, &["init", "-q", "-b", "main"], omit_hooks);
    git(
        root,
        &["config", "user.email", "t@example.invalid"],
        omit_hooks,
    );
    git(root, &["config", "user.name", "HDB98 Tester"], omit_hooks);
    git(root, &["add", "-A"], omit_hooks);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: seed"],
        omit_hooks,
    );
}

/// One prepared linked worktree of the scenario.
pub(super) struct PreparedWorktree {
    pub(super) project: usize,
    pub(super) task_id: String,
    pub(super) path: PathBuf,
    pub(super) branch: String,
}

fn session_for(project: usize, task_id: &str) -> String {
    format!("hdb98-p{project}-{}", task_id.to_lowercase())
}

/// Prepares the twenty worktrees with the real binary. One thread
/// per project runs that project's five `worktree start` processes
/// sequentially (real OS processes, concurrent across projects);
/// Git itself serializes ref updates inside each repository.
pub(super) fn prepare_worktrees(base: &Path, repos: &[PathBuf]) -> Vec<PreparedWorktree> {
    let mut collected: Vec<PreparedWorktree> = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (spec, repo) in PROJECTS.iter().zip(repos.iter()) {
            let trees = base.join(format!("trees-p{}", spec.index));
            let repo = repo.clone();
            handles.push(scope.spawn(move || {
                let mut mine = Vec::new();
                for task_id in TASKS {
                    let output = run_binary(
                        &repo,
                        &[
                            "worktree",
                            "start",
                            task_id,
                            "--session",
                            &session_for(spec.index, task_id),
                            "--actor",
                            spec.primary_name,
                            "--repo",
                            repo.to_str().expect("utf8 repo"),
                            "--worktrees-dir",
                            trees.to_str().expect("utf8 trees"),
                            "--json",
                        ],
                    );
                    assert!(
                        output.status.success(),
                        "worktree start p{} {task_id} failed: {}\n{}",
                        spec.index,
                        stdout_of(&output),
                        stderr_of(&output)
                    );
                    let report = json_of(&output);
                    assert_eq!(report["complete"], true, "start report: {report}");
                    let entry = &report["entries"][0];
                    assert_eq!(entry["status"], "ready", "entry: {entry}");
                    assert_eq!(entry["identityOk"], true, "entry: {entry}");
                    mine.push(PreparedWorktree {
                        project: spec.index,
                        task_id: task_id.to_string(),
                        path: PathBuf::from(entry["worktree"].as_str().expect("worktree path")),
                        branch: entry["branch"].as_str().expect("branch").to_string(),
                    });
                }
                mine
            }));
        }
        for handle in handles {
            collected.extend(handle.join().expect("worktree thread"));
        }
    });
    collected.sort_by(|a, b| (a.project, &a.task_id).cmp(&(b.project, &b.task_id)));
    assert_eq!(collected.len(), 20, "exactly twenty worktrees");
    collected
}

/// Two independent real process sessions: binary `worktree
/// inspect` processes launched concurrently from prepared folders
/// of two different projects. Reported as process sessions only;
/// they are not agent sessions (see the AC2 note in the header).
pub(super) fn run_inspect_process_sessions(worktrees: &[PreparedWorktree]) -> Vec<String> {
    let picks: Vec<&PreparedWorktree> = worktrees
        .iter()
        .filter(|wt| wt.task_id == "TASK-1" && (wt.project == 0 || wt.project == 2))
        .collect();
    assert_eq!(picks.len(), 2, "one inspect session per picked project");
    let mut lines = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for wt in picks {
            let wt_path = wt.path.clone();
            let session = session_for(wt.project, &wt.task_id);
            let task_id = wt.task_id.clone();
            let expected_holder = PROJECTS[wt.project].primary_name.to_string();
            handles.push(scope.spawn(move || {
                let output = run_binary(
                    &wt_path,
                    &[
                        "worktree",
                        "inspect",
                        &task_id,
                        "--session",
                        &session,
                        "--json",
                    ],
                );
                assert!(
                    output.status.success(),
                    "inspect from {} failed: {}\n{}",
                    wt_path.display(),
                    stdout_of(&output),
                    stderr_of(&output)
                );
                let seen = json_of(&output);
                assert_eq!(
                    seen["claim"]["holder"].as_str(),
                    Some(expected_holder.as_str()),
                    "inspect holder: {seen}"
                );
                assert_eq!(seen["claim"]["generation"], 1, "inspect: {seen}");
                format!(
                    "process_session project={} task={} holder={} generation=1 ok=true",
                    wt.project, task_id, expected_holder
                )
            }));
        }
        for handle in handles {
            lines.push(handle.join().expect("inspect thread"));
        }
    });
    lines.sort();
    lines
}

/// Content fingerprint of the prepared worktrees: per-project task
/// file hashes and branch names. Commit hashes are deliberately
/// excluded (their timestamps differ between repository sets).
pub(super) fn worktree_fingerprint(worktrees: &[PreparedWorktree]) -> Vec<String> {
    let mut lines = Vec::new();
    for wt in worktrees {
        let number = task_number(&wt.task_id);
        let file = wt.path.join(format!(
            "backlog/tasks/task-{number} - Title {}.md",
            wt.task_id
        ));
        let bytes =
            fs::read(&file).unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        lines.push(format!(
            "wt|p{}|{}|branch={}|taskfile={}",
            wt.project,
            wt.task_id,
            wt.branch,
            sha256_hex(&bytes)
        ));
    }
    lines.sort();
    lines
}
