//! Query parity matrix (HDB-362, R11 delivery F).
//!
//! The same fixture corpus and the same queries run through every
//! enabled surface that exposes the page contract:
//!
//! - GUI HTTP (`/api/board/cards`, `/api/history/tasks`),
//! - CLI (`task board-cards`, `task history-tasks --json`),
//! - local MCP stdio (`board_cards`, `history_tasks` tools/call),
//!   including in workspace mode (manifest project slot),
//! - WebMCP read tools (`board_cards`, `history_tasks` execute),
//! - hosted MCP (`call_hosted_tool` board/history tools over the
//!   hosted visible corpus),
//! - Code Mode snapshot order (`build_code_mode_input`, no cursor
//!   by design: the input lists the GLOBAL visible tasks in manual
//!   board order, archived rows included and marked `archived`;
//!   filtering the marks out yields the GUI global sequence).
//!
//! Local surfaces (GUI/CLI/WebMCP over one state) must agree on
//! ID sequence AND `nextCursor` page by page. The hosted surfaces
//! run over an in-memory corpus with a different identity binding,
//! so they must agree on the ID sequence and on cursor
//! presence/absence per page, not on the cursor string. A caller
//! without access is denied with no IDs or counts on the gated
//! surfaces. The static-export snapshot has its own parity proof
//! in the web bundle tests (patch 0171); the SDK iterator proof
//! lives in `sdk/client.test.mjs`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::code_mode::build_code_mode_input;
use hodei_boards::hosted::{
    EffectiveBundle, HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader,
    PolicyBundleDraft,
};
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{LifecycleDateOrigin, LifecycleStamp, Task, TaskOrigin};
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::{json, Value};

const CONFIG: &str = "project_name: \"Parity Fixture\"\ndefault_status: \"Todo\"\nstatuses: [\"To Do\", \"Doing\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

struct Spec {
    id: &'static str,
    title: &'static str,
    status: &'static str,
    ordinal: Option<i64>,
    assignee: &'static str,
    labels: &'static str,
    completed_at: Option<&'static str>,
    archived_at: Option<&'static str>,
    archived: bool,
}

const SPECS: &[Spec] = &[
    Spec {
        id: "TASK-1",
        title: "Alpha one",
        status: "To Do",
        ordinal: Some(30),
        assignee: "ana",
        labels: "backend",
        completed_at: None,
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-3",
        title: "Gamma three",
        status: "To Do",
        ordinal: Some(10),
        assignee: "bob",
        labels: "frontend",
        completed_at: None,
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-2",
        title: "Alpha two",
        status: "Doing",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: None,
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-10",
        title: "Delta ten",
        status: "Doing",
        ordinal: None,
        assignee: "bob",
        labels: "ops",
        completed_at: None,
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-4",
        title: "Alpha fix",
        status: "Done",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: Some("2026-01-10T10:00:00Z"),
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-5",
        title: "Beta fix",
        status: "Done",
        ordinal: None,
        assignee: "bob",
        labels: "frontend",
        completed_at: Some("2026-01-20T10:00:00Z"),
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-6",
        title: "Alpha six",
        status: "Done",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: Some("2026-01-20T10:00:00Z"),
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-7",
        title: "Alpha seven",
        status: "Done",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: None,
        archived_at: None,
        archived: false,
    },
    Spec {
        id: "TASK-8",
        title: "Alpha archived",
        status: "Done",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: Some("2026-01-18T10:00:00Z"),
        archived_at: Some("2026-01-25T10:00:00Z"),
        archived: true,
    },
    Spec {
        id: "TASK-9",
        title: "Alpha legacy",
        status: "Done",
        ordinal: None,
        assignee: "ana",
        labels: "backend",
        completed_at: Some("2026-01-28T10:00:00Z"),
        archived_at: None,
        archived: true,
    },
];

const BOARD_GLOBAL: &[&str] = &[
    "TASK-3", "TASK-1", "TASK-2", "TASK-10", "TASK-4", "TASK-5", "TASK-6", "TASK-7",
];
const BOARD_TERMINAL: &[&str] = &["TASK-5", "TASK-6", "TASK-4", "TASK-7"];
const HISTORY_ALL: &[&str] = &["TASK-8", "TASK-5", "TASK-6", "TASK-4", "TASK-7", "TASK-9"];
const HISTORY_COMBINED: &[&str] = &["TASK-8", "TASK-6", "TASK-4"];

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb362-parity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    fixture_at(&root)
}

/// Writes the shared fixture corpus with its project root at `root`.
fn fixture_at(root: &Path) -> PathBuf {
    let root = root.to_path_buf();
    let backlog = root.join("backlog");
    for dir in ["tasks", "drafts", "archive/tasks", ".locks"] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
    for spec in SPECS {
        let dir = if spec.archived {
            backlog.join("archive/tasks")
        } else {
            backlog.join("tasks")
        };
        let mut front = format!(
            "---\nid: {}\ntitle: {}\nstatus: {}\nassignee: [{}]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [{}]\ndependencies: []\npriority: medium\n",
            spec.id, spec.title, spec.status, spec.assignee, spec.labels
        );
        if let Some(ordinal) = spec.ordinal {
            front.push_str(&format!("ordinal: {ordinal}\n"));
        }
        if let Some(at) = spec.completed_at {
            front.push_str(&format!(
                "completed_at: '{at}'\ncompleted_at_origin: shared-write\n"
            ));
        }
        if let Some(at) = spec.archived_at {
            front.push_str(&format!(
                "archived_at: '{at}'\narchived_at_origin: shared-write\n"
            ));
        }
        front.push_str("---\n\n## Description\n\nBody.\n");
        let file = dir.join(format!("{} - {}.md", spec.id.to_lowercase(), spec.title));
        std::fs::write(file, front).expect("task file");
    }
    root
}

/// GUI state of one workspace project: the per-project state the
/// workspace mode builds in `browser.rs`, marked with the manifest
/// entry key via `mark_workspace_project`.
async fn start_server_workspace(
    root: &Path,
    workspace_file: &Path,
    entry_id: &str,
) -> SocketAddr {
    let project = ProjectContext::open(root).expect("project");
    let mut state =
        LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    state.mark_workspace_project(entry_id.to_string(), workspace_file.to_path_buf());
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

async fn start_server(root: &Path) -> SocketAddr {
    let project = ProjectContext::open(root).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

fn raw_request(address: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = match body {
        Some(body) => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    };
    stream.write_all(payload.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let status: u16 = response
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .expect("status line");
    let text = response
        .splitn(2, "\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

type PageWalk = Vec<(Vec<String>, Option<String>, usize)>;

fn page_ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["taskRef"]["id"].as_str().expect("id").to_string())
        .collect()
}

fn next_cursor(page: &Value) -> Option<String> {
    page["nextCursor"].as_str().map(str::to_string)
}

fn http_walk(address: SocketAddr, base: &str, fixed: &str) -> PageWalk {
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut query = fixed.to_string();
        if let Some(cursor) = &after {
            if !query.is_empty() {
                query.push('&');
            }
            query.push_str(&format!("after={cursor}"));
        }
        let path = if query.is_empty() {
            base.to_string()
        } else {
            format!("{base}?{query}")
        };
        let (status, page) = raw_request(address, "GET", &path, None);
        assert_eq!(status, 200, "{path}: {page}");
        let total = page["totalVisible"].as_u64().expect("totalVisible") as usize;
        let cursor = next_cursor(&page);
        pages.push((page_ids(&page), cursor.clone(), total));
        match cursor {
            Some(cursor) => after = Some(cursor),
            None => return pages,
        }
    }
}

fn cli_walk(root: &Path, subcommand: &str, fixed: &[&str]) -> PageWalk {
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut args: Vec<String> = vec!["task".to_string(), subcommand.to_string()];
        args.extend(fixed.iter().map(|s| s.to_string()));
        if let Some(cursor) = &after {
            args.push("--after".to_string());
            args.push(cursor.clone());
        }
        args.push("--json".to_string());
        let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .current_dir(root)
            .args(&args)
            .output()
            .expect("cli run");
        assert!(
            output.status.success(),
            "cli {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let page: Value = serde_json::from_str(stdout.trim()).expect("cli json page");
        let total = page["totalVisible"].as_u64().expect("totalVisible") as usize;
        let cursor = next_cursor(&page);
        pages.push((page_ids(&page), cursor.clone(), total));
        match cursor {
            Some(cursor) => after = Some(cursor),
            None => return pages,
        }
    }
}

fn flatten(walk: &PageWalk) -> Vec<String> {
    walk.iter().flat_map(|(ids, _, _)| ids.clone()).collect()
}

fn webmcp_token(address: SocketAddr) -> String {
    let (status, session) = raw_request(address, "POST", "/api/webmcp/session", Some("{}"));
    assert_eq!(status, 200, "{session}");
    session["sessionToken"].as_str().expect("token").to_string()
}

fn webmcp_walk(address: SocketAddr, tool: &str, fixed: Value) -> PageWalk {
    let token = webmcp_token(address);
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut arguments = fixed.clone();
        if let Some(cursor) = &after {
            arguments["after"] = json!(cursor);
        }
        let body =
            json!({ "sessionToken": token, "tool": tool, "arguments": arguments }).to_string();
        let (status, page) = raw_request(address, "POST", "/api/webmcp/execute", Some(&body));
        assert_eq!(status, 200, "{tool}: {page}");
        let total = page["totalVisible"].as_u64().expect("totalVisible") as usize;
        let cursor = next_cursor(&page);
        pages.push((page_ids(&page), cursor.clone(), total));
        match cursor {
            Some(cursor) => after = Some(cursor),
            None => return pages,
        }
    }
}

/// Minimal local MCP stdio session, as in the discovery tests.
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl McpSession {
    fn start(cwd: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
        command
            .env_remove("BACKLOG_CWD")
            .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
            .args(["mcp", "start"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn the MCP server");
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
            next_id: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().expect("an open session");
        writeln!(stdin, "{payload}").expect("write request");
        stdin.flush().expect("flush request");
        loop {
            let line = self.lines.recv().expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    self.request_raw(&json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"roots": []}
                    }));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn request_raw(&mut self, payload: &Value) {
        let stdin = self.stdin.as_mut().expect("an open session");
        writeln!(stdin, "{payload}").expect("write raw message");
        stdin.flush().expect("flush raw message");
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb362-parity", "version": "1"}
            }),
        );
        self.request_raw(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let message = self.request(
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
        );
        message["result"]["structuredContent"].clone()
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mcp_local_walk(root: &Path, tool: &str, fixed: Value) -> PageWalk {
    let mut session = McpSession::start(root);
    session.initialize();
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut arguments = fixed.clone();
        if let Some(cursor) = &after {
            arguments["after"] = json!(cursor);
        }
        let page = session.call(tool, arguments);
        assert!(
            !page.is_null(),
            "local MCP {tool} returned no structured page: {page}"
        );
        let total = page["totalVisible"].as_u64().expect("totalVisible") as usize;
        let cursor = next_cursor(&page);
        pages.push((page_ids(&page), cursor.clone(), total));
        match cursor {
            Some(cursor) => after = Some(cursor),
            None => return pages,
        }
    }
}

// ---------- Hosted harness (remote MCP + Code Mode) ----------

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait::async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

fn stamp(at: &str) -> LifecycleStamp {
    LifecycleStamp {
        at: at.to_string(),
        origin: LifecycleDateOrigin::SharedWrite,
    }
}

fn hosted_task(spec: &Spec) -> Task {
    let mut task = Task {
        id: spec.id.to_string(),
        title: spec.title.to_string(),
        status: spec.status.to_string(),
        description: "Body.".to_string(),
        raw_content: "Body.".to_string(),
        assignee: vec![spec.assignee.to_string()],
        labels: vec![spec.labels.to_string()],
        ordinal: spec.ordinal,
        archived: spec.archived,
        completed_at: spec.completed_at.map(stamp),
        archived_at: spec.archived_at.map(stamp),
        ..Task::default()
    };
    if spec.archived {
        task.origin = TaskOrigin::Archive;
    }
    task
}

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("hrn")
}

fn policy() -> String {
    let mut text = String::from(
        "permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"hrn:hodei:boards:global:acme:BacklogSource/src-main\");\n",
    );
    for spec in SPECS {
        text.push_str(&format!(
            "permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/{}\");\n",
            spec.id
        ));
    }
    text.push_str(
        "permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/bob\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"hrn:hodei:boards:global:acme:BacklogSource/src-main\");\n\
         permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/bob\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/TASK-2\");\n",
    );
    text
}

async fn build_hosted() -> (
    Arc<HostedQueryService>,
    VerifiedContext,
    VerifiedContext,
    hodei_boards::hosted::TrustedScope,
    Arc<HostedAuthorizer>,
    HostedCorpus,
    Arc<InMemoryCorpusLoader>,
) {
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            &alice,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new("mem://acme/src-main")
                    .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
    let corpus = HostedCorpus {
        config: BacklogConfig {
            statuses: vec!["To Do".to_string(), "Doing".to_string(), "Done".to_string()],
            task_prefix: Some("TASK".to_string()),
            ..BacklogConfig::default()
        },
        tasks: SPECS.iter().map(hosted_task).collect(),
        documents: vec![],
        decisions: vec![],
    };
    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn(), corpus.clone());
    let effective: EffectiveBundle = PolicyBundleDraft::new("rev1", None, &policy())
        .publish()
        .expect("valid bundle");
    let authorizer = Arc::new(HostedAuthorizer::new(effective));
    let service = Arc::new(HostedQueryService::new(
        authorizer.clone(),
        registry,
        loader.clone(),
    ));
    let scope = service
        .scope_for_source(&alice, &source_hrn())
        .expect("scope");
    (service, alice, bob, scope, authorizer, corpus, loader)
}

async fn remote_walk(
    service: &HostedQueryService,
    token: &str,
    tool: &str,
    fixed: Value,
) -> Result<PageWalk, HostedToolError> {
    let mut pages = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut arguments = fixed.clone();
        if let Some(cursor) = &after {
            arguments["after"] = json!(cursor);
        }
        let call = HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: tool.to_string(),
            arguments,
        };
        let page = call_hosted_tool(
            &TestAuthenticator,
            &Credentials::bearer(token),
            service,
            call,
        )
        .await?;
        let total = page["totalVisible"].as_u64().expect("totalVisible") as usize;
        let cursor = next_cursor(&page);
        pages.push((page_ids(&page), cursor.clone(), total));
        match cursor {
            Some(cursor) => after = Some(cursor),
            None => return Ok(pages),
        }
    }
}

// ---------- Matrix tests ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_cli_board_global_and_terminal_cursor_parity() {
    let root = fixture_root();
    let address = start_server(&root).await;

    let http_global = http_walk(address, "/api/board/cards", "limit=3");
    assert_eq!(flatten(&http_global), BOARD_GLOBAL);
    assert!(http_global
        .iter()
        .all(|(_, _, total)| *total == BOARD_GLOBAL.len()));
    let cli_global = cli_walk(&root, "board-cards", &["--limit", "3"]);
    assert_eq!(
        cli_global, http_global,
        "global board: CLI must match GUI page by page, cursor included"
    );

    let http_terminal = http_walk(address, "/api/board/cards", "statusId=Done&limit=2");
    assert_eq!(flatten(&http_terminal), BOARD_TERMINAL);
    let cli_terminal = cli_walk(
        &root,
        "board-cards",
        &["--status-id", "Done", "--limit", "2"],
    );
    assert_eq!(
        cli_terminal, http_terminal,
        "terminal column: CLI must match GUI page by page"
    );

    // A cursor from one order variant never paginates the other.
    let foreign = http_global[0].1.clone().expect("cursor");
    let (status, _) = raw_request(
        address,
        "GET",
        &format!("/api/board/cards?statusId=Done&limit=2&after={foreign}"),
        None,
    );
    assert_eq!(status, 400, "cross-variant cursor must be rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_cli_history_combined_filter_parity() {
    let root = fixture_root();
    let address = start_server(&root).await;

    let http_all = http_walk(address, "/api/history/tasks", "limit=4");
    assert_eq!(flatten(&http_all), HISTORY_ALL);

    let http_combined = http_walk(
        address,
        "/api/history/tasks",
        "scope=all&q=alpha&assignee=@ana&tag=backend&from=2026-01-01&until=2026-01-31&limit=1",
    );
    assert_eq!(flatten(&http_combined), HISTORY_COMBINED);
    let cli_combined = cli_walk(
        &root,
        "history-tasks",
        &[
            "--scope",
            "all",
            "--q",
            "alpha",
            "--assignee",
            "@ana",
            "--tag",
            "backend",
            "--from",
            "2026-01-01",
            "--until",
            "2026-01-31",
            "--limit",
            "1",
        ],
    );
    assert_eq!(
        cli_combined, http_combined,
        "combined history: CLI must match GUI page by page, cursor included"
    );

    // Contradictory filters are rejected identically (400 / CLI failure).
    let (status, _) = raw_request(
        address,
        "GET",
        "/api/history/tasks?unknownDate=1&from=2026-01-01",
        None,
    );
    assert_eq!(status, 400);
    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(&root)
        .args([
            "task",
            "history-tasks",
            "--unknown-date",
            "--from",
            "2026-01-01",
            "--json",
        ])
        .output()
        .expect("cli run");
    assert!(
        !output.status.success(),
        "CLI must reject unknownDate with a range"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webmcp_board_and_history_cursor_parity() {
    let root = fixture_root();
    let address = start_server(&root).await;

    let http_global = http_walk(address, "/api/board/cards", "limit=3");
    let webmcp_global = webmcp_walk(address, "board_cards", json!({ "limit": 3 }));
    assert_eq!(
        webmcp_global, http_global,
        "WebMCP board_cards must match GUI page by page"
    );

    let http_history = http_walk(address, "/api/history/tasks", "scope=archived&limit=1");
    let webmcp_history = webmcp_walk(
        address,
        "history_tasks",
        json!({ "scope": "archived", "limit": 1 }),
    );
    assert_eq!(
        webmcp_history, http_history,
        "WebMCP history_tasks must match GUI page by page"
    );

    // Without a tool session the execute route refuses and leaks nothing.
    let body =
        json!({ "sessionToken": "bogus", "tool": "board_cards", "arguments": { "limit": 3 } })
            .to_string();
    let (status, refused) = raw_request(address, "POST", "/api/webmcp/execute", Some(&body));
    assert_eq!(status, 409);
    assert!(
        refused.get("items").is_none(),
        "refusal must not carry items: {refused}"
    );
    assert!(
        refused.get("totalVisible").is_none(),
        "refusal must not carry counts: {refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_mcp_sequence_parity_and_denials() {
    let (service, alice, bob, scope, authorizer, corpus, loader) = build_hosted().await;

    // Alice sees the whole fixture: same sequences as the GUI.
    let remote_global = remote_walk(&service, "alice", "board_cards", json!({ "limit": 3 }))
        .await
        .expect("remote global");
    assert_eq!(flatten(&remote_global), BOARD_GLOBAL);
    assert_eq!(
        remote_global
            .iter()
            .map(|(_, cursor, _)| cursor.is_some())
            .collect::<Vec<_>>(),
        vec![true, true, false],
        "remote cursor presence per page matches the local walk shape"
    );

    let remote_terminal = remote_walk(
        &service,
        "alice",
        "board_cards",
        json!({ "statusId": "Done", "limit": 2 }),
    )
    .await
    .expect("remote terminal");
    assert_eq!(flatten(&remote_terminal), BOARD_TERMINAL);

    let remote_history = remote_walk(&service, "alice", "history_tasks", json!({ "limit": 4 }))
        .await
        .expect("remote history");
    assert_eq!(flatten(&remote_history), HISTORY_ALL);

    // Bob sees only TASK-2: the gated surface neither leaks other
    // IDs nor counts them.
    let bob_walk = remote_walk(&service, "bob", "board_cards", json!({ "limit": 3 }))
        .await
        .expect("bob walk");
    assert_eq!(flatten(&bob_walk), ["TASK-2"]);
    assert_eq!(
        bob_walk[0].2, 1,
        "bob totalVisible counts only his visible universe"
    );

    // Unauthenticated callers are refused outright.
    let denied = remote_walk(&service, "mallory", "board_cards", json!({ "limit": 3 })).await;
    assert!(
        matches!(denied, Err(HostedToolError::Unauthenticated)),
        "{denied:?}"
    );

    // Code Mode snapshot: the GLOBAL visible list in manual board
    // order, archived rows included and marked `archived` on each
    // record. Filtering by that mark (never by an external list)
    // yields the GUI global board sequence of active tasks.
    let input = build_code_mode_input(&authorizer, &alice, &scope, &corpus);
    let entries = input["tasks"].as_array().expect("tasks");
    for entry in entries {
        assert!(
            entry["archived"].is_boolean(),
            "every snapshot record must carry its archived mark: {entry}"
        );
    }
    let sequence: Vec<String> = entries
        .iter()
        .filter(|task| task["archived"] == false)
        .map(|task| task["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(
        sequence, BOARD_GLOBAL,
        "filtering the archived marks out of the Code Mode input must reproduce the GUI global board sequence"
    );
    let archived_sequence: Vec<String> = entries
        .iter()
        .filter(|task| task["archived"] == true)
        .map(|task| task["id"].as_str().expect("id").to_string())
        .collect();
    let expected_archived: Vec<String> = SPECS
        .iter()
        .filter(|spec| spec.archived)
        .map(|spec| {
            entries
                .iter()
                .position(|task| task["id"].as_str() == Some(spec.id))
                .expect("archived spec present in snapshot");
            spec.id.to_string()
        })
        .collect();
    assert!(
        archived_sequence
            .iter()
            .all(|id| expected_archived.contains(id)),
        "every archived-marked record must be an archived spec: {archived_sequence:?}"
    );
    assert_eq!(
        archived_sequence.len(),
        expected_archived.len(),
        "archived marks must cover exactly the archived specs: {archived_sequence:?}"
    );

    // Taxonomy (HDB-362 correction): blank statusId is invalid
    // arguments with its message on the remote surface too, and
    // a core 400 keeps its validation message instead of
    // collapsing to the generic wording.
    let blank = remote_walk(
        &service,
        "alice",
        "board_cards",
        json!({ "statusId": "  ", "limit": 3 }),
    )
    .await;
    assert!(
        matches!(blank, Err(HostedToolError::InvalidArguments(ref message)) if message == "invalid statusId"),
        "blank statusId must be invalid arguments with message: {blank:?}"
    );
    let bad_limit =
        remote_walk(&service, "alice", "board_cards", json!({ "limit": 0 })).await;
    assert!(
        matches!(bad_limit, Err(HostedToolError::InvalidArguments(ref message)) if message.contains("limit")),
        "a core 400 must keep its message: {bad_limit:?}"
    );

    // A cursor whose anchor left the snapshot between pages is
    // the distinguishable stale-cursor failure (409), not
    // invalid arguments. The first global page anchors on
    // TASK-2; removing it from the corpus orphans the cursor.
    let anchor_cursor = remote_global[0].1.clone().expect("first page cursor");
    let mut shrunk = corpus.clone();
    shrunk.tasks.retain(|task| task.id != "TASK-2");
    loader.insert(&source_hrn(), shrunk);
    let stale = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "board_cards".to_string(),
            arguments: json!({ "limit": 3, "after": anchor_cursor }),
        },
    )
    .await;
    assert!(
        matches!(stale, Err(HostedToolError::StaleCursor(ref message)) if message.starts_with("stale cursor")),
        "orphaned anchor must be a distinguishable stale cursor: {stale:?}"
    );
    let _ = bob;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_mode_gui_cli_local_mcp_cursor_parity() {
    // Workspace fixture: the project lives under a folder holding
    // the manifest that lists it, as in the GUI workspace mode.
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-hdb362-workspace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let root = fixture_at(&base.join("proj"));
    let manifest = base.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  parity-proj: {path: proj}\n").expect("manifest");

    // The GUI workspace entry key, read from the manifest exactly
    // as `browser.rs` reads it before marking the project state.
    let parsed =
        hodei_boards_backlog::workspace::read_workspace_file(&manifest).expect("manifest");
    let canonical_root =
        std::fs::canonicalize(&root).expect("canonical project root");
    let entry = parsed
        .projects
        .iter()
        .find(|entry| {
            entry.error.is_none()
                && std::fs::canonicalize(&entry.path).expect("entry path") == canonical_root
        })
        .expect("workspace entry for the fixture project")
        .clone();
    assert_eq!(entry.id, "parity-proj");

    let address = start_server_workspace(&root, &manifest, &entry.id).await;

    let http_global = http_walk(address, "/api/board/cards", "limit=3");
    assert_eq!(flatten(&http_global), BOARD_GLOBAL);
    let cli_global = cli_walk(&root, "board-cards", &["--limit", "3"]);
    assert_eq!(
        cli_global, http_global,
        "workspace board: CLI cursor must match GUI page by page, byte for byte"
    );
    let mcp_global = mcp_local_walk(&root, "board_cards", json!({ "limit": 3 }));
    assert_eq!(
        mcp_global, http_global,
        "workspace board: local MCP cursor must match GUI page by page, byte for byte"
    );

    let http_history = http_walk(address, "/api/history/tasks", "limit=4");
    assert_eq!(flatten(&http_history), HISTORY_ALL);
    let cli_history = cli_walk(&root, "history-tasks", &["--limit", "4"]);
    assert_eq!(
        cli_history, http_history,
        "workspace history: CLI cursor must match GUI page by page, byte for byte"
    );
    let mcp_history = mcp_local_walk(&root, "history_tasks", json!({ "limit": 4 }));
    assert_eq!(
        mcp_history, http_history,
        "workspace history: local MCP cursor must match GUI page by page, byte for byte"
    );

    let _ = std::fs::remove_dir_all(&base);
}
