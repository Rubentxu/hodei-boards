//! HDB-95 (DIST-UX1) observable browser journey: the real
//! `/hodei/projects` page in headless Chromium, driven over CDP
//! with keyboard events (focus, ArrowDown across homonym lanes,
//! Enter to open the pinned detail), a selective lane refresh and
//! a reload that must restore actor, selection and server states.
//!
//! The driver script is `tests/browser_projects_driver.mjs`. When
//! no Chromium or Node is available the test declares NOT_RUN and
//! returns; where they exist (CI/dev machines with Playwright
//! Chromium) the full journey runs and must pass.

use std::fs;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str, project_name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb95-browser-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "\"project_name\": \"{project_name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n"
        ),
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) {
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 It works\n<!-- AC:END -->\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{} - {title}.md", id.to_lowercase())),
        content,
    )
    .expect("write task");
}

fn git_init(root: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.invalid"],
        vec!["config", "user.name", "HDB-95 Test"],
        vec!["add", "-A"],
        vec!["commit", "-qm", "chore: seed"],
    ] {
        let output = Command::new("git")
            .args(&args)
            .current_dir(root)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn write_push_confirmed(root: &Path) {
    let registry = root.join(".git/hodei-boards/git-pushes.json");
    fs::create_dir_all(registry.parent().expect("parent")).expect("registry dir");
    fs::write(
        &registry,
        serde_json::json!({
            "version": 1,
            "pushes": [{
                "id": "push-browser-1",
                "remoteName": "origin",
                "remoteLocatorDigest": "digest-browser",
                "refs": [{
                    "localRef": "refs/heads/main",
                    "remoteRef": "refs/heads/main",
                    "expectedCommit": "abc123",
                    "previousRemoteCommit": "000000",
                    "state": "confirmed",
                    "confirmedBy": "remote-reference",
                }],
            }],
        })
        .to_string(),
    )
    .expect("write push registry");
}

fn write_draft(root: &Path, task_id: &str) {
    use hodei_boards_backlog::project::ProjectContext;
    use hodei_boards_backlog::proposals::{FileProposalStore, StoredDraft};
    use hodei_boards_core::ProposalBinding;
    let project = ProjectContext::open(root).expect("project");
    let store = FileProposalStore::for_project(&project);
    let content = format!("candidate for {task_id}");
    let draft = StoredDraft {
        schema_version: 1,
        draft_id: FileProposalStore::draft_id("token-browser", task_id, &content),
        token: "token-browser".to_string(),
        binding: ProposalBinding {
            tenant: "local".to_string(),
            actor: "alice".to_string(),
            scope: "local".to_string(),
        },
        task_id: task_id.to_string(),
        proposed_content: content,
        expected_revision: "expected".to_string(),
        current_revision: None,
        reason: "preserved".to_string(),
        preserved_at_unix: 1_700_000_000,
    };
    store.save_draft(&draft).expect("save draft");
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("addr")
        .port()
}

fn wait_for_port(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn find_chromium() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("HDB95_CHROMIUM") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME") {
        let base = PathBuf::from(cache).join("ms-playwright");
        if let Some(found) = scan_playwright(&base) {
            return Some(found);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let base = PathBuf::from(home).join(".cache/ms-playwright");
        if let Some(found) = scan_playwright(&base) {
            return Some(found);
        }
    }
    for name in ["chromium", "chromium-browser", "google-chrome"] {
        if let Ok(output) = Command::new("which").arg(name).output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !text.is_empty() {
                    return Some(PathBuf::from(text));
                }
            }
        }
    }
    None
}

fn scan_playwright(base: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(base).ok()?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        for rel in [
            "chrome-headless-shell-linux64/chrome-headless-shell",
            "chrome-linux64/chrome",
            "chrome-linux/chrome",
        ] {
            let candidate = entry.path().join(rel);
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

#[test]
fn browser_parallel_projects_keyboard_refresh_and_reload() {
    let Some(chromium) = find_chromium() else {
        eprintln!("NOT_RUN browser_projects_work: no Chromium found (set HDB95_CHROMIUM)");
        return;
    };
    let node = std::env::var("HDB95_NODE").unwrap_or_else(|_| "node".to_string());
    let node_ok = Command::new(&node)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !node_ok {
        eprintln!("NOT_RUN browser_projects_work: node not available");
        return;
    }

    let root_a = unique_project("alpha", "Acme");
    let root_b = unique_project("beta", "Acme");
    write_task(&root_a, "TASK-1", "Alpha work");
    write_task(&root_b, "TASK-1", "Beta work");
    git_init(&root_a);
    git_init(&root_b);
    write_push_confirmed(&root_a);
    write_draft(&root_a, "TASK-1");

    let port = free_port();
    let mut server = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(["browser", "--port", &port.to_string()])
        .current_dir(&root_a)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn hodei-boards browser");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(
            wait_for_port(port, Duration::from_secs(20)),
            "local API did not start on port {port}"
        );
        let cdp_port = free_port();
        let driver =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/browser_projects_driver.mjs");
        assert!(driver.is_file(), "driver missing at {}", driver.display());
        let output = Command::new(&node)
            .arg(&driver)
            .env("HB_URL", format!("http://127.0.0.1:{port}"))
            .env("HB_CDP_PORT", cdp_port.to_string())
            .env("HB_CHROMIUM", &chromium)
            .env("HB_ROOT_A", &root_a)
            .env("HB_ROOT_B", &root_b)
            .output()
            .expect("run browser driver");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "browser driver failed (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        assert!(
            stdout.contains("BROWSER_JOURNEY_PASS"),
            "driver did not report success:\n{stdout}\n{stderr}"
        );
        eprintln!("{stdout}");
    }));
    let _ = server.kill();
    let _ = server.wait();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
