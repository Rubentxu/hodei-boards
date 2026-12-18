//! HDB-46 (Agent Skills A04) contract tests: consume context and
//! knowledge on demand without duplicating registers.
//!
//! One bounded recorrido over the existing capsules and relations:
//! a task capsule carries current per-source references, its
//! authorized scope and declared gaps (AC1); a private document
//! outside the product store is cited by locator only and never
//! copied into the product (AC2); capsule and semantic queries
//! return only the pertinent slice within an observable budget
//! (AC3). Querying writes nothing: no second register is created.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_tag(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("hdb46-{tag}-{}-{nanos}-{counter}", std::process::id())
}

/// Creates an empty board project root under the temp directory.
fn project_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(unique_tag(tag));
    init_project(&root);
    root
}

fn init_project(root: &Path) {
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
    // Canonical config bytes (defaults included): the first project
    // open rewrites a minimal config with these keys, so a minimal
    // fixture would mutate the tree before any query ran. With the
    // canonical form, cold consumption must stay read-only.
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Context Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\nmax_column_width: 80\nauto_open_browser: true\ndefault_port: 6420\nremote_operations: true\nauto_commit: false\nbypass_git_hooks: false\ncheck_active_branches: true\nactive_branch_days: 30\n",
    )
    .expect("write config");
}

/// Writes one task file; `extra` frontmatter lines are inserted
/// verbatim before the closing fence (references/documentation).
fn write_task(
    root: &Path,
    id: &str,
    title: &str,
    status: &str,
    deps: &[&str],
    criteria: &[&str],
    extra: &str,
    description: &str,
) -> PathBuf {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let crit: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let ac = if criteria.is_empty() {
        String::new()
    } else {
        format!(
            "\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
            crit.join("\n")
        )
    };
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}{extra}---\n\n## Description\n\n{description}\n{ac}"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run_cli(project, args);
    assert!(
        output.status.success(),
        "{} {:?}",
        String::from_utf8_lossy(&output.stderr),
        args
    );
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() && entry.file_name() != ".git" {
                walk(&path, base, out);
            } else if path.is_file() {
                let bytes = fs::read(&path).expect("read file");
                out.insert(
                    path.strip_prefix(base)
                        .expect("under root")
                        .to_string_lossy()
                        .into_owned(),
                    hodei_boards_core::sha256_hex(&bytes),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn tree_contains(root: &Path, needle: &str) -> bool {
    fn walk(dir: &Path, needle: &str) -> bool {
        for entry in fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() && entry.file_name() != ".git" {
                if walk(&path, needle) {
                    return true;
                }
            } else if path.is_file() {
                let bytes = fs::read(&path).expect("read file");
                if String::from_utf8_lossy(&bytes).contains(needle) {
                    return true;
                }
            }
        }
        false
    }
    walk(root, needle)
}

fn minimal_budget(project: &Path, task: &str) -> u64 {
    let output = run_cli(project, &["context", task, "--budget", "1", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("budget error JSON");
    assert_eq!(document["code"], json!("BUDGET_INSUFFICIENT"));
    document["minimumBudget"].as_u64().expect("minimum budget")
}

fn manifest_revision(capsule: &Value, source_kind: &str, kind: &str) -> Option<String> {
    capsule["manifest"]["sources"]
        .as_array()?
        .iter()
        .find(|source| source["kind"] == json!(source_kind))?
        .get("revisions")?
        .as_array()?
        .iter()
        .find(|entry| entry["kind"] == json!(kind))
        .and_then(|entry| entry["value"].as_str())
        .map(str::to_string)
}

/// AC1: the capsule carries current references with revisions, the
/// authorized scope and declared gaps, and consuming it writes
/// nothing (no second register of the same knowledge).
#[test]
fn capsule_carries_current_refs_scope_and_gaps_without_writing() {
    let root = project_root("ac1");
    let task_path = write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &["HDB-2", "HDB-9"],
        &["Capsule keeps authority and identity"],
        "references:\n  - https://example.invalid/spec\n",
        "Capsule body for the main task.",
    );
    let dep_path = write_task(
        &root,
        "HDB-2",
        "Dependency",
        "In Progress",
        &[],
        &["Dependency criterion"],
        "",
        "Dependency body.",
    );
    write_task(
        &root,
        "HDB-3",
        "Unrelated kept task",
        "Done",
        &[],
        &["Unrelated criterion"],
        "",
        "Unrelated body.",
    );

    let before = tree_hashes(&root);
    let capsule = run_json(&root, &["context", "HDB-1", "--json"]);
    let dependency = run_json(&root, &["context", "HDB-2", "--json"]);
    assert_eq!(
        tree_hashes(&root),
        before,
        "building capsules mutated the product tree"
    );
    drop(dependency);

    // Identity, authorized scope and trust boundary.
    assert_eq!(
        capsule["schemaVersion"],
        json!("hodei-boards/context-capsule@1")
    );
    assert_eq!(capsule["identity"]["taskId"], json!("HDB-1"));
    assert_eq!(capsule["identity"]["account"], json!("local"));
    assert!(capsule["identity"]["taskHrn"]
        .as_str()
        .is_some_and(|hrn| hrn.contains("HDB-1")));
    assert!(capsule["authority"]["scope"]["sourceHrn"]
        .as_str()
        .is_some_and(|hrn| !hrn.is_empty()));
    assert!(capsule["authority"]["scope"]["projectHrn"]
        .as_str()
        .is_some_and(|hrn| !hrn.is_empty()));
    assert_eq!(
        capsule["authority"]["scope"]["sourceHrn"],
        capsule["identity"]["sourceHrn"]
    );
    assert_eq!(capsule["authority"]["handoff"]["grants"], json!([]));
    assert_eq!(capsule["authority"]["handoff"]["contextOnly"], json!(true));
    assert_eq!(
        capsule["authority"]["handoff"]["requiresVerificationBeforeEffect"],
        json!(true)
    );
    assert_eq!(capsule["data"]["trust"], json!("untrusted-data"));

    // Current references: per-source revisions name the exact bytes.
    let task_bytes = fs::read(&task_path).expect("task bytes");
    let expected_task_revision = format!("sha256:{}", hodei_boards_core::sha256_hex(&task_bytes));
    assert_eq!(
        manifest_revision(&capsule, "backlog-source", "task").as_deref(),
        Some(expected_task_revision.as_str())
    );
    let config_bytes = fs::read(root.join("backlog/config.yml")).expect("config bytes");
    let expected_config_revision =
        format!("sha256:{}", hodei_boards_core::sha256_hex(&config_bytes));
    assert_eq!(
        manifest_revision(&capsule, "backlog-source", "config").as_deref(),
        Some(expected_config_revision.as_str())
    );
    // Delivered dependency carries its own current revision.
    let dep_bytes = fs::read(&dep_path).expect("dependency bytes");
    let expected_dep_revision = format!("sha256:{}", hodei_boards_core::sha256_hex(&dep_bytes));
    let deps = capsule["data"]["dependencies"]
        .as_array()
        .expect("delivered dependencies at default budget");
    let dep = deps
        .iter()
        .find(|entry| entry["id"] == json!("HDB-2"))
        .expect("visible dependency delivered");
    assert_eq!(dep["revision"], json!(expected_dep_revision));
    // The cited locator is a reference, never delivered content.
    let cited = capsule["resources"]["cited"].as_array().expect("cited");
    assert!(cited.iter().any(|entry| entry["kind"] == json!("reference")
        && entry["locator"] == json!("https://example.invalid/spec")));

    // Declared gaps: unfinished and missing blockers are explicit.
    let decisive = capsule["data"]["blockers"]["decisive"]
        .as_array()
        .expect("decisive blockers");
    assert!(decisive
        .iter()
        .any(|b| b["dependencyId"] == json!("HDB-2") && b["reason"] == json!("unfinished")));
    assert!(decisive
        .iter()
        .any(|b| b["dependencyId"] == json!("HDB-9") && b["reason"] == json!("missing")));
    assert_eq!(capsule["data"]["blockers"]["withheld"], json!(0));
    assert_eq!(capsule["budget"]["unit"], json!("bytes"));
    assert_eq!(capsule["budget"]["counter"], json!("canonical-json-bytes"));
    assert!(capsule["budget"]["used"].as_u64().is_some_and(|used| {
        capsule["budget"]["limit"]
            .as_u64()
            .is_some_and(|limit| used <= limit)
    }));

    // At the exact mandatory minimum the capsule still succeeds and
    // declares every omitted optional block instead of truncating.
    let minimum = minimal_budget(&root, "HDB-1");
    let tight = run_json(
        &root,
        &[
            "context",
            "HDB-1",
            "--budget",
            &minimum.to_string(),
            "--json",
        ],
    );
    let omissions = tight["omissions"].as_array().expect("omissions");
    assert!(!omissions.is_empty(), "tight capsule hides its gaps");
    assert!(omissions
        .iter()
        .any(|o| o["field"] == json!("description") && o["reason"] == json!("budget")));
    assert_eq!(tight["budget"]["limit"], json!(minimum));
    assert!(tight["budget"]["used"]
        .as_u64()
        .is_some_and(|used| used <= minimum));
    assert_eq!(
        tight["data"]["acceptanceCriteria"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        tree_hashes(&root),
        before,
        "tight-budget consumption mutated the tree"
    );

    // Vigencia: after the task file changes, the next capsule names
    // the new revision and a new content digest, never the stale one.
    write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &["HDB-2", "HDB-9"],
        &["Capsule keeps authority and identity revised"],
        "references:\n  - https://example.invalid/spec\n",
        "Capsule body for the main task.",
    );
    let revised_bytes = fs::read(&task_path).expect("revised task bytes");
    let expected_revised = format!("sha256:{}", hodei_boards_core::sha256_hex(&revised_bytes));
    let fresh = run_json(&root, &["context", "HDB-1", "--json"]);
    assert_eq!(
        manifest_revision(&fresh, "backlog-source", "task").as_deref(),
        Some(expected_revised.as_str())
    );
    assert_ne!(
        fresh["provenance"]["contentDigest"],
        capsule["provenance"]["contentDigest"]
    );
}

/// AC2: a private document outside the product store is cited by
/// locator only; its content never reaches the capsule, the
/// semantic answer, the document listing, or any product file.
#[test]
fn private_document_outside_store_is_cited_never_copied() {
    let base = std::env::temp_dir().join(unique_tag("ac2"));
    let root = base.join("project");
    init_project(&root);
    let private_dir = base.join("private");
    fs::create_dir_all(&private_dir).expect("private dir");
    let marker = unique_tag("PRIVATE-CONTENT-MARKER");
    fs::write(
        private_dir.join("secret.md"),
        format!("# Private notes\n\n{marker}\n"),
    )
    .expect("write private document");
    fs::write(
        root.join("backlog/docs/public-spec.md"),
        "# Public spec\n\nPublic body.\n",
    )
    .expect("write public managed document");
    write_task(
        &root,
        "HDB-1",
        "Main task",
        "To Do",
        &[],
        &["Capsule keeps authority and identity"],
        "documentation:\n  - ../private/secret.md\n",
        "Capsule body for the main task.",
    );

    let before = tree_hashes(&root);
    let capsule = run_json(&root, &["context", "HDB-1", "--json"]);
    let rendered = serde_json::to_string(&capsule).expect("render capsule");
    assert!(
        !rendered.contains(&marker),
        "private content leaked into the capsule"
    );
    let cited = capsule["resources"]["cited"].as_array().expect("cited");
    assert!(
        cited
            .iter()
            .any(|entry| entry["kind"] == json!("documentation")
                && entry["locator"] == json!("../private/secret.md")),
        "private locator must survive as a cited reference only"
    );
    let delivered =
        serde_json::to_string(&capsule["resources"]["delivered"]).expect("render delivered");
    assert!(
        !delivered.contains("secret.md"),
        "private document was delivered as content: {delivered}"
    );

    let semantic = run_json(&root, &["task", "semantic-explain", "HDB-1", "--json"]);
    let semantic_rendered = serde_json::to_string(&semantic).expect("render semantic");
    assert!(
        !semantic_rendered.contains(&marker),
        "private content leaked into the semantic answer"
    );

    let listing = run_cli(&root, &["doc", "list"]);
    assert!(listing.status.success(), "{}", stdout(&listing));
    let listing_text = stdout(&listing);
    assert!(
        listing_text.to_lowercase().contains("public"),
        "managed public document must be listed: {listing_text}"
    );
    assert!(
        !listing_text.contains(&marker) && !listing_text.contains("secret.md"),
        "private document entered the product listing: {listing_text}"
    );

    assert_eq!(
        tree_hashes(&root),
        before,
        "consuming the private reference mutated the product tree"
    );
    assert!(
        !tree_contains(&root, &marker),
        "private content was copied into the product store"
    );
}

/// AC3: under a tight observable budget the semantic query returns
/// only the pertinent chain slice and declares partiality; with a
/// generous budget it visits the whole chain but never strays into
/// unrelated tasks. The capsule budget bounds every answer too.
#[test]
fn semantic_query_and_capsule_stay_within_pertinent_budget() {
    let root = project_root("ac3");
    write_task(
        &root,
        "HDB-1",
        "Focus task",
        "To Do",
        &["HDB-2"],
        &[
            "First criterion holds",
            "Second criterion holds",
            "Third criterion holds",
        ],
        "",
        "Focus body.",
    );
    write_task(
        &root,
        "HDB-2",
        "Chain middle",
        "To Do",
        &["HDB-3"],
        &["Middle criterion"],
        "",
        "Middle body.",
    );
    write_task(
        &root,
        "HDB-3",
        "Chain deep",
        "To Do",
        &["HDB-4"],
        &["Deep criterion"],
        "",
        "Deep body.",
    );
    write_task(
        &root,
        "HDB-4",
        "Chain end",
        "To Do",
        &[],
        &["End criterion"],
        "",
        "End body.",
    );
    write_task(
        &root,
        "HDB-99",
        "Unrelated keeper",
        "To Do",
        &[],
        &["Unrelated criterion"],
        "",
        "Unrelated body.",
    );
    let before = tree_hashes(&root);

    // Tight budget: one node, one criterion per page.
    let tight = run_json(
        &root,
        &[
            "task",
            "semantic-explain",
            "HDB-1",
            "--max-nodes",
            "1",
            "--page-size",
            "1",
            "--json",
        ],
    );
    assert_eq!(tight["budget"]["maxNodes"], json!(1));
    assert_eq!(tight["budget"]["pageSize"], json!(1));
    assert_eq!(tight["graph"]["visitedTaskNodes"], json!(1));
    assert_eq!(tight["graph"]["nodes"], json!(["HDB-1"]));
    assert_eq!(tight["graph"]["truncatedNodes"], json!(true));
    assert_eq!(tight["partial"], json!(true));
    let graph_causes = tight["graph"]["causes"].as_array().expect("graph causes");
    assert!(
        graph_causes
            .iter()
            .any(|cause| cause["code"] == json!("node-budget-exhausted")),
        "node budget exhaustion must be declared: {graph_causes:?}"
    );
    assert_eq!(
        tight["evidence"]["criteria"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(tight["evidence"]["pagination"]["pageSize"], json!(1));
    assert_eq!(tight["evidence"]["pagination"]["totalCriteria"], json!(3));
    assert_eq!(
        tight["evidence"]["pagination"]["returnedCriteria"],
        json!(1)
    );
    assert_eq!(tight["evidence"]["pagination"]["hasMore"], json!(true));
    let tight_rendered = serde_json::to_string(&tight).expect("render tight");
    for absent in ["HDB-99", "HDB-3", "HDB-4", "Unrelated keeper"] {
        assert!(
            !tight_rendered.contains(absent),
            "out-of-budget {absent} leaked into the tight answer"
        );
    }
    assert_eq!(tight["mutatesWork"], json!(false));
    assert_eq!(tight["globalAtomicSnapshot"], json!(false));

    // Generous budget: the whole pertinent chain, nothing unrelated.
    let wide = run_json(
        &root,
        &[
            "task",
            "semantic-explain",
            "HDB-1",
            "--max-nodes",
            "50",
            "--max-depth",
            "5",
            "--json",
        ],
    );
    let wide_nodes = wide["graph"]["nodes"].as_array().expect("wide nodes");
    for expected in ["HDB-1", "HDB-2", "HDB-3", "HDB-4"] {
        assert!(
            wide_nodes.iter().any(|node| node == &json!(expected)),
            "pertinent {expected} missing from wide walk: {wide_nodes:?}"
        );
    }
    let wide_rendered = serde_json::to_string(&wide).expect("render wide");
    assert!(
        !wide_rendered.contains("HDB-99") && !wide_rendered.contains("Unrelated keeper"),
        "unrelated task entered the wide answer"
    );

    // Capsule budget: the measured body never exceeds the limit.
    let minimum = minimal_budget(&root, "HDB-1");
    let capsule = run_json(
        &root,
        &[
            "context",
            "HDB-1",
            "--budget",
            &minimum.to_string(),
            "--json",
        ],
    );
    assert!(capsule["budget"]["used"]
        .as_u64()
        .is_some_and(|used| used <= minimum));
    assert!(!capsule["omissions"].as_array().is_some_and(Vec::is_empty));

    assert_eq!(
        tree_hashes(&root),
        before,
        "budgeted queries mutated the tree"
    );
}
