//! HDB-30 (AG-02) contract tests for shared context capsules.
//!
//! One versioned DTO and the same declared omissions reach every
//! surface: CLI, local API, local MCP, hosted MCP and the TUI panel.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    EffectiveBundle, HostedAuthorizer, HostedCorpus, HostedError, HostedQueryService,
    InMemoryCorpusLoader, PolicyBundleDraft, TrustedScope,
};
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::load_all_tasks;
use hodei_hrn::Hrn;
use serde_json::{json, Value};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("hdb30-{tag}-{}-{nanos}", std::process::id()));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Context Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\n",
    )
    .expect("write config");
    write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &["HDB-2"],
        "Capsule keeps authority and identity",
    );
    write_task(
        &root,
        "HDB-2",
        "Dependency",
        "In Progress",
        &[],
        "Dependency criterion",
    );
    root
}

fn write_task(root: &Path, id: &str, title: &str, status: &str, deps: &[&str], criterion: &str) {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id} SECRET-BODY-MARKER.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 {criterion}\n<!-- AC:END -->\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - {title}.md")),
        content,
    )
    .expect("write task");
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn minimal_budget(project: &Path) -> u64 {
    let output = run_cli(project, &["context", "HDB-1", "--budget", "1", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let document = parse_json(&output);
    assert_eq!(document["code"], json!("BUDGET_INSUFFICIENT"));
    assert_eq!(document["unit"], json!("bytes"));
    assert_eq!(document["counter"], json!("canonical-json-bytes"));
    document["minimumBudget"].as_u64().expect("minimum budget")
}

#[test]
fn cli_capsule_is_deterministic_and_budget_failure_names_minimum() {
    let root = scratch("cli-deterministic");
    let first = run_cli(&root, &["context", "HDB-1", "--json"]);
    assert!(first.status.success(), "{}", stdout(&first));
    let first = parse_json(&first);
    let second = run_cli(&root, &["context", "HDB-1", "--json"]);
    assert!(second.status.success());
    let second = parse_json(&second);

    assert_eq!(
        first["schemaVersion"],
        json!("hodei-boards/context-capsule@1")
    );
    assert!(first["capsuleId"]
        .as_str()
        .is_some_and(|id| id.starts_with("ctx-")));
    assert_eq!(first["identity"]["taskId"], json!("HDB-1"));
    assert_eq!(first["identity"]["account"], json!("local"));
    assert!(first["identity"]["taskHrn"]
        .as_str()
        .is_some_and(|hrn| hrn.contains("HDB-1")));
    assert_eq!(first["authority"]["handoff"]["grants"], json!([]));
    assert_eq!(first["authority"]["handoff"]["contextOnly"], json!(true));
    assert_eq!(
        first["authority"]["handoff"]["requiresVerificationBeforeEffect"],
        json!(true)
    );
    assert_eq!(
        first["authority"]["handoff"]["embeddedInstructions"],
        json!("untrusted-data")
    );
    assert_eq!(first["data"]["trust"], json!("untrusted-data"));
    assert_eq!(
        first["data"]["acceptanceCriteria"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        first["data"]["blockers"]["decisive"][0]["dependencyId"],
        json!("HDB-2")
    );
    assert_eq!(
        first["data"]["blockers"]["decisive"][0]["reason"],
        json!("unfinished")
    );
    assert_eq!(first["data"]["blockers"]["withheld"], json!(0));
    assert!(first["resources"]["consulted"]
        .as_array()
        .is_some_and(|items| !items.is_empty()));
    assert!(first["resources"]["delivered"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["kind"] == json!("task"))));

    // Deterministic content and provenance across invocations.
    assert_eq!(first["provenance"], second["provenance"]);
    assert_eq!(first["capsuleId"], second["capsuleId"]);
    assert_eq!(first["manifest"], second["manifest"]);
    assert_eq!(first["data"], second["data"]);
    assert_eq!(first["omissions"], second["omissions"]);

    // Budget failure: structured minimum, unit, counter and references,
    // without leaking task content.
    let budget = run_cli(&root, &["context", "HDB-1", "--budget", "20", "--json"]);
    assert_eq!(budget.status.code(), Some(1));
    let document = parse_json(&budget);
    assert_eq!(document["code"], json!("BUDGET_INSUFFICIENT"));
    assert_eq!(document["requestedBudget"], json!(20));
    assert!(document["minimumBudget"]
        .as_u64()
        .is_some_and(|value| value > 20));
    assert_eq!(document["unit"], json!("bytes"));
    assert_eq!(document["counter"], json!("canonical-json-bytes"));
    assert!(!document["authorizedReferences"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .is_empty());
    let leaked = stdout(&budget);
    assert!(!leaked.contains("SECRET-BODY-MARKER"), "{leaked}");
    assert!(!leaked.contains("Capsule keeps authority"), "{leaked}");

    let plain_budget = run_cli(&root, &["context", "HDB-1", "--budget", "20"]);
    assert_eq!(plain_budget.status.code(), Some(1));
    let plain = stdout(&plain_budget);
    assert!(plain.contains("BUDGET_INSUFFICIENT"), "{plain}");
    assert!(plain.contains("minimumBudget:"), "{plain}");
    assert!(plain.contains("bytes"), "{plain}");
    assert!(!plain.contains("SECRET-BODY-MARKER"), "{plain}");
}

#[test]
fn checkpoint_delta_resync_and_scope_rejection() {
    let root = scratch("cli-checkpoint");
    let checkpoint = root.join("checkpoint.json");
    let first = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--save-checkpoint",
            checkpoint.to_str().expect("path"),
        ],
    );
    assert!(first.status.success(), "{}", stdout(&first));
    let first = parse_json(&first);

    // The dependency completes and the criterion changes.
    write_task(
        &root,
        "HDB-2",
        "Dependency",
        "Done",
        &[],
        "Dependency criterion",
    );
    write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &["HDB-2"],
        "Capsule keeps authority and identity revised",
    );
    let second = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--checkpoint",
            checkpoint.to_str().expect("path"),
        ],
    );
    assert!(second.status.success(), "{}", stdout(&second));
    let second = parse_json(&second);
    assert_eq!(
        second["delta"]["baseManifestDigest"],
        first["provenance"]["manifestDigest"]
    );
    assert_eq!(
        second["delta"]["headManifestDigest"],
        second["provenance"]["manifestDigest"]
    );
    assert_eq!(second["delta"]["criteriaChanged"], json!(true));
    assert!(!second["delta"]["criteria"]["modified"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .is_empty());
    assert_eq!(second["delta"]["dependenciesChanged"], json!(true));
    assert!(second.get("resync").is_none(), "{}", second);

    // A checkpoint too old forces an explicit resync, never a delta.
    let mut stale: Value =
        serde_json::from_str(&fs::read_to_string(&checkpoint).expect("checkpoint file"))
            .expect("checkpoint json");
    stale["issuedAt"] = json!(1);
    let stale_path = root.join("stale.json");
    fs::write(
        &stale_path,
        serde_json::to_string(&stale).expect("serialize"),
    )
    .expect("write");
    let resynced = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--checkpoint",
            stale_path.to_str().expect("path"),
        ],
    );
    assert!(resynced.status.success(), "{}", stdout(&resynced));
    let resynced = parse_json(&resynced);
    assert_eq!(resynced["resync"]["reason"], json!("checkpoint-too-old"));
    assert_eq!(resynced["resync"]["fullSnapshot"], json!(true));
    assert!(resynced.get("delta").is_none(), "{}", resynced);

    // A checkpoint from another scope is rejected with a structured error.
    let mut foreign = stale.clone();
    foreign["account"] = json!("other-tenant");
    foreign["issuedAt"] = json!(second["checkpoint"]["issuedAt"]);
    let foreign_path = root.join("foreign.json");
    fs::write(
        &foreign_path,
        serde_json::to_string(&foreign).expect("serialize"),
    )
    .expect("write");
    let rejected = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--checkpoint",
            foreign_path.to_str().expect("path"),
        ],
    );
    assert_eq!(rejected.status.code(), Some(1));
    let document = parse_json(&rejected);
    assert_eq!(document["code"], json!("CHECKPOINT_REJECTED"));
    assert_eq!(document["reason"], json!("scope-mismatch"));
    assert!(!stdout(&rejected).contains("SECRET-BODY-MARKER"));
}

fn start_api(root: &Path) -> SocketAddr {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = listener.local_addr().expect("address");
    let project = ProjectContext::open(root).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let app = router(state);
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            let _ = axum::serve(listener, app).await;
        });
    });
    address
}

fn http(address: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = body.unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or((response.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let value = serde_json::from_str(body).unwrap_or(Value::Null);
    (status, value)
}

/// Minimal MCP stdio client.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut child = binary();
        child
            .args(["mcp", "start"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = child.spawn().expect("spawn mcp");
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
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("stdin");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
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
            let line = self.lines.recv().expect("server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    self.send(&json!({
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

    fn initialize(&mut self) {
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb30-test", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cli_api_mcp_and_tui_share_the_same_dto_and_omissions() {
    let root = scratch("shared-dto");
    let minimum = minimal_budget(&root);
    let budget = minimum.to_string();
    let cli = run_cli(&root, &["context", "HDB-1", "--budget", &budget, "--json"]);
    assert!(cli.status.success(), "{}", stdout(&cli));
    let cli = parse_json(&cli);
    assert!(!cli["omissions"].as_array().is_some_and(Vec::is_empty));

    // Local API serves the same content digest and omissions.
    let address = start_api(&root);
    let (status, api) = http(
        address,
        "GET",
        &format!("/api/tasks/HDB-1/context?budget={minimum}"),
        None,
    );
    assert_eq!(status, 200, "{api}");
    assert_eq!(
        api["provenance"]["contentDigest"],
        cli["provenance"]["contentDigest"]
    );
    assert_eq!(api["omissions"], cli["omissions"]);
    assert_eq!(api["authority"], cli["authority"]);
    assert_eq!(api["data"], cli["data"]);
    assert_eq!(api["schemaVersion"], cli["schemaVersion"]);

    // The API accepts the CLI checkpoint through POST and explains deltas
    // when the budget admits the delta block (otherwise it is declared as
    // an omission, as the minimum-budget capsule shows).
    let wide_budget = minimum + 4_000;
    let wide = wide_budget.to_string();
    let checkpoint_path = root.join("api-checkpoint.json");
    fs::write(
        &checkpoint_path,
        serde_json::to_string(&cli["checkpoint"]).expect("serialize"),
    )
    .expect("write checkpoint");
    let cli_wide = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--budget",
            &wide,
            "--checkpoint",
            checkpoint_path.to_str().expect("path"),
            "--json",
        ],
    );
    assert!(cli_wide.status.success(), "{}", stdout(&cli_wide));
    let cli_wide = parse_json(&cli_wide);
    let (status, posted) = http(
        address,
        "POST",
        "/api/tasks/HDB-1/context",
        Some(
            &serde_json::to_string(&json!({
                "budget": wide_budget,
                "checkpoint": cli["checkpoint"]
            }))
            .expect("serialize"),
        ),
    );
    assert_eq!(status, 200, "{posted}");
    assert_eq!(
        posted["delta"]["baseManifestDigest"],
        cli["provenance"]["manifestDigest"]
    );
    assert_eq!(
        posted["delta"]["headManifestDigest"],
        posted["provenance"]["manifestDigest"]
    );
    assert_eq!(posted["delta"], cli_wide["delta"]);
    assert_eq!(
        posted["provenance"]["contentDigest"],
        cli_wide["provenance"]["contentDigest"]
    );

    // Budget failure through the API is the same structured document.
    let (status, error) = http(address, "GET", "/api/tasks/HDB-1/context?budget=1", None);
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], json!("BUDGET_INSUFFICIENT"));
    assert_eq!(error["minimumBudget"], json!(minimum));
    let serialized = serde_json::to_string(&error).unwrap_or_default();
    assert!(!serialized.contains("SECRET-BODY-MARKER"));

    // Local MCP serves the same DTO and the same error contract.
    let mut session = Session::start(&root);
    session.initialize();
    let response = session.call_tool(
        "task_context_capsule",
        json!({"id": "HDB-1", "budget": minimum}),
    );
    let capsule = response["result"]["structuredContent"].clone();
    assert_eq!(
        capsule["provenance"]["contentDigest"],
        cli["provenance"]["contentDigest"]
    );
    assert_eq!(capsule["omissions"], cli["omissions"]);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .is_some_and(|text| text.starts_with("Context capsule ctx-")));
    let failed = session.call_tool("task_context_capsule", json!({"id": "HDB-1", "budget": 1}));
    assert_eq!(failed["result"]["isError"], json!(true));
    assert_eq!(
        failed["result"]["structuredContent"]["code"],
        json!("BUDGET_INSUFFICIENT")
    );
    assert_eq!(
        failed["result"]["structuredContent"]["details"]["minimumBudget"],
        json!(minimum)
    );
    assert!(!failed["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .contains("SECRET-BODY-MARKER"));

    // The TUI plain rendering is the same human text as the CLI.
    let project = ProjectContext::open(&root).expect("project");
    let mut request = hodei_boards::task_context::ContextRequestParams::new("HDB-1", 1_700_000_000);
    request.budget = u32::try_from(minimum).expect("budget");
    let tui_text = hodei_boards::task_context::local_context_plain(&project, &request);
    let cli_plain = run_cli(&root, &["context", "HDB-1", "--budget", &budget]);
    assert!(cli_plain.status.success());
    assert_eq!(tui_text, stdout(&cli_plain));
    assert!(tui_text.contains("omissions ("), "{tui_text}");
}

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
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

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn effective() -> EffectiveBundle {
    PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle")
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
    .expect("source hrn")
}

fn register_source(
    registry: &Arc<hodei_boards::registry::RegistryService>,
    context: &VerifiedContext,
) {
    use hodei_boards::registry::{RegisterProject, RegisterSource};
    use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            context,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new(format!(
                    "mem://{}/src-main",
                    context.account()
                ))
                .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            context,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
}

#[tokio::test]
async fn hosted_capsule_keeps_hosted_authority_and_counts_withheld_blockers() {
    let root = scratch("hosted");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let authorizer = Arc::new(HostedAuthorizer::new(effective()));
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.tasks = tasks.clone();
    corpus.config = project.config.clone();
    loader.insert(&source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    register_source(&registry, &alice);
    let _scope = TrustedScope::new("acme", None, source_hrn()).expect("trusted scope");
    let service = HostedQueryService::new(authorizer, registry, loader);
    let call = |name: &str, arguments: Value| HostedToolCall {
        source_hrn: source_hrn().canonical(),
        name: name.to_string(),
        arguments,
    };

    // Alice sees HDB-1 but not its dependency HDB-2: the blocker is
    // counted anonymously and never named.
    let capsule = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_context_capsule", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect("alice reads the capsule");
    assert_eq!(
        capsule["schemaVersion"],
        json!("hodei-boards/context-capsule@1")
    );
    assert_eq!(capsule["identity"]["taskId"], json!("HDB-1"));
    assert_eq!(capsule["identity"]["account"], json!("acme"));
    assert_eq!(capsule["identity"]["sourceId"], json!("src-main"));
    assert_eq!(capsule["authority"]["profile"], json!("hosted"));
    assert_eq!(capsule["authority"]["account"], json!("acme"));
    assert!(capsule["authority"]["subject"]
        .as_str()
        .is_some_and(|subject| subject.ends_with("/alice")));
    assert!(capsule["authority"]["scope"]["sourceHrn"]
        .as_str()
        .is_some_and(|hrn| hrn.contains("src-main")));
    assert_eq!(capsule["authority"]["handoff"]["grants"], json!([]));
    assert_eq!(capsule["authority"]["handoff"]["contextOnly"], json!(true));
    assert_eq!(capsule["data"]["blockers"]["decisive"], json!([]));
    assert_eq!(capsule["data"]["blockers"]["withheld"], json!(1));
    let serialized = serde_json::to_string(&capsule).unwrap_or_default();
    assert!(!serialized.contains("HDB-2"), "{serialized}");

    // Budget failure carries the minimum and never leaks task content.
    let error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call(
            "task_context_capsule",
            json!({"taskId": "HDB-1", "budget": 5}),
        ),
    )
    .await
    .expect_err("budget failure");
    match &error {
        HostedToolError::Context(document) => {
            assert_eq!(document.code, "BUDGET_INSUFFICIENT");
            assert!(document.minimum_budget.is_some_and(|minimum| minimum > 5));
            assert_eq!(document.unit.as_deref(), Some("bytes"));
            assert_eq!(document.counter.as_deref(), Some("canonical-json-bytes"));
            let rendered = document.message.clone();
            assert!(!rendered.contains("SECRET-BODY-MARKER"), "{rendered}");
        }
        other => panic!("expected a structured context error, got {other:?}"),
    }

    // A checkpoint from another account is rejected in the hosted path.
    let mut checkpoint = capsule["checkpoint"].clone();
    checkpoint["account"] = json!("other-tenant");
    let rejected = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call(
            "task_context_capsule",
            json!({"taskId": "HDB-1", "checkpoint": checkpoint}),
        ),
    )
    .await
    .expect_err("checkpoint rejection");
    assert!(matches!(
        rejected,
        HostedToolError::Context(document) if document.code == "CHECKPOINT_REJECTED"
    ));

    // Bob cannot read HDB-1: same generic not-found, no existence oracle.
    let denied = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("bob"),
        &service,
        call("task_context_capsule", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect_err("bob is denied");
    assert!(matches!(
        denied,
        HostedToolError::Hosted(HostedError::NotFound)
    ));

    // Bob cannot bypass visibility by presenting Alice's valid checkpoint:
    // still generic not-found, never sees delta or global snapshot.
    let denied_with_checkpoint = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("bob"),
        &service,
        call(
            "task_context_capsule",
            json!({"taskId": "HDB-1", "checkpoint": capsule["checkpoint"]}),
        ),
    )
    .await
    .expect_err("bob with checkpoint is denied");
    assert!(matches!(
        denied_with_checkpoint,
        HostedToolError::Hosted(HostedError::NotFound)
    ));
}

#[test]
fn delta_comparison_measures_bytes_and_approx_tokens_against_full_capsule() {
    let root = scratch("delta-size-comparison");
    let checkpoint = root.join("checkpoint.json");
    let first = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--save-checkpoint",
            checkpoint.to_str().expect("path"),
        ],
    );
    assert!(first.status.success(), "{}", stdout(&first));
    let first = parse_json(&first);
    let first_used = first["budget"]["used"].as_u64().expect("used");
    let first_tokens = first["budget"]["approxTokens"]
        .as_u64()
        .expect("approxTokens");
    assert_eq!(first_tokens, first_used.div_ceil(4));
    assert!(first.get("deltaComparison").is_none(), "{first}");

    // Modify one criterion so the incremental delta is non-empty.
    write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &["HDB-2"],
        "Capsule keeps authority, identity and measured delta",
    );
    let second = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--checkpoint",
            checkpoint.to_str().expect("path"),
        ],
    );
    assert!(second.status.success(), "{}", stdout(&second));
    let second = parse_json(&second);

    // Destination preserved and handoff never grants permissions.
    assert_eq!(second["identity"]["taskId"], first["identity"]["taskId"]);
    assert_eq!(second["identity"]["taskHrn"], first["identity"]["taskHrn"]);
    assert_eq!(second["identity"]["account"], first["identity"]["account"]);
    assert_eq!(
        second["identity"]["sourceId"],
        first["identity"]["sourceId"]
    );
    assert_eq!(second["authority"]["handoff"]["grants"], json!([]));
    assert_eq!(second["authority"]["handoff"]["contextOnly"], json!(true));
    assert_eq!(
        second["authority"]["handoff"]["requiresVerificationBeforeEffect"],
        json!(true)
    );

    // Delta size comparison against the full capsule in bytes and approx tokens.
    let cmp = &second["deltaComparison"];
    let full_bytes = cmp["fullCapsuleBytes"].as_u64().expect("fullCapsuleBytes");
    let full_tokens = cmp["fullCapsuleApproxTokens"]
        .as_u64()
        .expect("fullCapsuleApproxTokens");
    let delta_bytes = cmp["deltaBytes"].as_u64().expect("deltaBytes");
    let delta_tokens = cmp["deltaApproxTokens"]
        .as_u64()
        .expect("deltaApproxTokens");
    let saved_bytes = cmp["savedBytes"].as_u64().expect("savedBytes");
    let saved_tokens = cmp["savedApproxTokens"]
        .as_u64()
        .expect("savedApproxTokens");
    assert_eq!(full_tokens, full_bytes.div_ceil(4));
    assert_eq!(delta_tokens, delta_bytes.div_ceil(4));
    assert_eq!(saved_bytes, full_bytes.saturating_sub(delta_bytes));
    assert_eq!(saved_tokens, full_tokens.saturating_sub(delta_tokens));
    assert!(
        delta_bytes < full_bytes,
        "expected delta ({delta_bytes}B) smaller than full capsule ({full_bytes}B)"
    );

    // Plain output exposes the same measurements.
    let plain = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--checkpoint",
            checkpoint.to_str().expect("path"),
        ],
    );
    assert!(plain.status.success(), "{}", stdout(&plain));
    let plain_text = stdout(&plain);
    assert!(
        plain_text.contains(&format!(
            "deltaSize: fullBytes={full_bytes} fullApproxTokens={full_tokens} deltaBytes={delta_bytes} deltaApproxTokens={delta_tokens} savedBytes={saved_bytes} savedApproxTokens={saved_tokens}"
        )),
        "{plain_text}"
    );
    assert!(
        plain_text.contains(&format!(
            "approxTokens={}",
            second["budget"]["approxTokens"].as_u64().expect("tokens")
        )),
        "{plain_text}"
    );

    // Tight budget omits description: omitted text does not leak.
    let minimum = minimal_budget(&root);
    let tight = run_cli(
        &root,
        &["context", "HDB-1", "--budget", &minimum.to_string(), "--json"],
    );
    assert!(tight.status.success(), "{}", stdout(&tight));
    let tight_raw = stdout(&tight);
    let tight_json = parse_json(&tight);
    assert!(!tight_raw.contains("SECRET-BODY-MARKER"), "{tight_raw}");
    assert!(
        tight_json["omissions"]
            .as_array()
            .expect("omissions")
            .iter()
            .any(|o| o["field"] == json!("description")),
        "{tight_json}"
    );

    // When the base checkpoint is too old, full-snapshot resync preserves
    // the destination and emits no delta or deltaComparison.
    let mut stale: Value =
        serde_json::from_str(&fs::read_to_string(&checkpoint).expect("checkpoint"))
            .expect("checkpoint json");
    stale["issuedAt"] = json!(1);
    let stale_path = root.join("stale-size.json");
    fs::write(
        &stale_path,
        serde_json::to_string(&stale).expect("serialize"),
    )
    .expect("write stale");
    let resynced = run_cli(
        &root,
        &[
            "context",
            "HDB-1",
            "--json",
            "--checkpoint",
            stale_path.to_str().expect("path"),
        ],
    );
    assert!(resynced.status.success(), "{}", stdout(&resynced));
    let resynced = parse_json(&resynced);
    assert_eq!(resynced["resync"]["reason"], json!("checkpoint-too-old"));
    assert_eq!(resynced["resync"]["fullSnapshot"], json!(true));
    assert_eq!(resynced["identity"]["taskId"], first["identity"]["taskId"]);
    assert_eq!(resynced["identity"]["taskHrn"], first["identity"]["taskHrn"]);
    assert!(resynced.get("delta").is_none(), "{resynced}");
    assert!(resynced.get("deltaComparison").is_none(), "{resynced}");
}
