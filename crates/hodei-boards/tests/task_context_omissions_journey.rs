//! HDB-187 characterization of `task_context` presentation over the
//! public CLI only, written before the module is split into the
//! private `load`, `authorize`, `capsule`, `render` and `bootstrap`
//! submodules behind its facade.
//!
//! The journey pins one visible rule in both presentations: a
//! declared omission is respected identically in the plain CLI
//! output and in the JSON document. At the exact mandatory-minimum
//! budget every optional section is omitted; the omitted section
//! must be absent from the JSON `data` block and its heading absent
//! from the plain rendering, the declared `omissions` list must be
//! identical in both presentations, and no presentation may dress
//! an omission as a complete verdict (no fabricated dependency or
//! evidence section, no fabricated skill or task status). A generous
//! budget in the same project proves the sections were authorized
//! and available, so their absence at the minimum budget is the
//! declared omission and nothing else. The refactor must keep every
//! assertion here green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC");
    command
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
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id} OMISSION-BODY-MARKER.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 {criterion}\n<!-- AC:END -->\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - {title}.md")),
        content,
    )
    .expect("write task");
}

/// One project serving both journeys: a task with an authorized
/// description and dependency for the capsule, bound by a `.board`
/// association so the bootstrap scope resolves in the same root.
fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hdb187-omissions-{tag}-{}-{nanos}",
        std::process::id()
    ));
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
    fs::write(
        root.join(".board"),
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n",
    )
    .expect("write board association");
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

fn run_cli(project: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(project)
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

/// The entries of the plain `omissions (N):` block, verbatim and in
/// order, so the plain list can be compared against the JSON array.
fn plain_omission_entries(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut lines = text.lines();
    for line in &mut lines {
        if line.starts_with("omissions (") {
            for entry in &mut lines {
                let Some(entry) = entry.strip_prefix("  - ") else {
                    break;
                };
                entries.push(entry.to_string());
            }
            break;
        }
    }
    entries
}

fn json_omission_entries(document: &Value) -> Vec<String> {
    document["omissions"]
        .as_array()
        .expect("omissions array")
        .iter()
        .map(|omission| {
            format!(
                "{} reason={}",
                omission["field"].as_str().expect("omission field"),
                omission["reason"].as_str().expect("omission reason")
            )
        })
        .collect()
}

fn capsule_minimum_budget(project: &Path) -> u64 {
    let output = run_cli(project, &["context", "HDB-1", "--budget", "1", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    let document = parse_json(&output);
    assert_eq!(document["code"], json!("BUDGET_INSUFFICIENT"));
    document["minimumBudget"].as_u64().expect("minimum budget")
}

#[test]
fn capsule_omissions_are_respected_identically_in_plain_and_json() {
    let root = scratch("capsule");

    // Generous budget: the authorized sections are present in both
    // presentations and nothing is omitted.
    let generous = run_cli(&root, &["context", "HDB-1", "--json"]);
    assert!(generous.status.success(), "{}", stdout(&generous));
    let generous = parse_json(&generous);
    assert_eq!(generous["omissions"], json!([]));
    let generous_description = generous["data"]["description"]
        .as_str()
        .expect("generous description");
    assert!(generous_description.contains("OMISSION-BODY-MARKER"));
    assert_eq!(
        generous["data"]["dependencies"].as_array().map(Vec::len),
        Some(1)
    );
    let generous_plain = run_cli(&root, &["context", "HDB-1"]);
    assert!(
        generous_plain.status.success(),
        "{}",
        stdout(&generous_plain)
    );
    let generous_plain = stdout(&generous_plain);
    assert!(
        generous_plain.contains("description:\n"),
        "{generous_plain}"
    );
    assert!(
        generous_plain.contains("OMISSION-BODY-MARKER"),
        "{generous_plain}"
    );
    assert!(
        generous_plain.contains("dependencies (1):"),
        "{generous_plain}"
    );
    assert!(
        generous_plain.contains("omissions: none"),
        "{generous_plain}"
    );

    // Exact minimum budget: every optional section is omitted, and
    // the omission is respected the same way in both presentations.
    let minimum = capsule_minimum_budget(&root);
    let budget = minimum.to_string();
    let tight = run_cli(&root, &["context", "HDB-1", "--budget", &budget, "--json"]);
    assert!(tight.status.success(), "{}", stdout(&tight));
    let tight_raw = stdout(&tight);
    let tight = parse_json(&tight);
    let fields: Vec<&str> = tight["omissions"]
        .as_array()
        .expect("omissions")
        .iter()
        .map(|omission| {
            assert_eq!(omission["reason"], json!("budget"));
            omission["field"].as_str().expect("omission field")
        })
        .collect();
    assert!(fields.contains(&"description"), "omissions: {fields:?}");
    assert!(fields.contains(&"dependencies"), "omissions: {fields:?}");
    assert!(!tight_raw.contains("OMISSION-BODY-MARKER"), "{tight_raw}");

    let plain = run_cli(&root, &["context", "HDB-1", "--budget", &budget]);
    assert!(plain.status.success(), "{}", stdout(&plain));
    let plain = stdout(&plain);
    assert!(!plain.contains("OMISSION-BODY-MARKER"), "{plain}");
    assert!(!plain.contains("omissions: none"), "{plain}");

    // Each omitted field: absent from the JSON data block and its
    // plain heading absent, never replaced by a complete section.
    for field in &fields {
        let (json_absent, plain_heading) = match *field {
            "description" => (tight["data"].get("description").is_none(), "description:\n"),
            "dependencies" => (
                tight["data"].get("dependencies").is_none(),
                "dependencies (",
            ),
            "implementationPlan" => (
                tight["data"].get("implementationPlan").is_none(),
                "implementationPlan:\n",
            ),
            "implementationNotes" => (
                tight["data"].get("implementationNotes").is_none(),
                "implementationNotes:\n",
            ),
            "comments" => (tight["data"].get("comments").is_none(), "comments ("),
            "evidence" => (tight["data"].get("evidence").is_none(), "evidence ("),
            "delta" => (tight.get("delta").is_none(), "delta: base="),
            other => panic!("unexpected omission field {other}"),
        };
        assert!(json_absent, "omitted {field} present in JSON data: {tight}");
        assert!(
            !plain.contains(plain_heading),
            "omitted {field} dressed as a section in plain output:\n{plain}"
        );
    }

    // No fabricated complete verdict dresses any omission, in either
    // presentation.
    for token in ["verdict=pass", "status=complete", "status=ready"] {
        assert!(
            !plain.contains(token),
            "fabricated {token} in plain:\n{plain}"
        );
        assert!(!tight_raw.contains(token), "fabricated {token} in JSON");
    }

    // The declared omissions are the same list in both presentations,
    // and both name the same capsule and budget.
    assert_eq!(
        plain_omission_entries(&plain),
        json_omission_entries(&tight),
        "plain omissions differ from JSON omissions:\n{plain}"
    );
    let capsule_id = tight["capsuleId"].as_str().expect("capsule id");
    assert!(
        plain.contains(&format!("Context capsule {capsule_id}")),
        "{plain}"
    );
    let used = tight["budget"]["used"].as_u64().expect("used budget");
    assert_eq!(tight["budget"]["limit"], json!(minimum));
    assert!(
        plain.contains(&format!("budget: used={used} limit={minimum}")),
        "{plain}"
    );
}

#[test]
fn bootstrap_omissions_are_not_dressed_as_verdicts_in_any_presentation() {
    let root = scratch("bootstrap");

    // Generous budget: the task reference and skill verdicts are
    // present in both presentations and nothing is omitted.
    let generous = run_cli(
        &root,
        &["context", "bootstrap", "--json", "--task", "HDB-1"],
    );
    assert!(generous.status.success(), "{}", stdout(&generous));
    let generous = parse_json(&generous);
    assert_eq!(generous["omissions"], json!([]));
    assert_eq!(generous["task"]["status"], json!("ready"));
    let generous_skill_ids: Vec<String> = generous["skills"]
        .as_array()
        .expect("skills")
        .iter()
        .map(|skill| skill["id"].as_str().expect("skill id").to_string())
        .collect();
    assert!(
        !generous_skill_ids.is_empty(),
        "generous skills: {generous}"
    );
    let minimum = generous["budget"]["mandatoryMinimum"]
        .as_u64()
        .expect("bootstrap mandatory minimum");
    let generous_plain = run_cli(&root, &["context", "bootstrap", "--task", "HDB-1"]);
    assert!(
        generous_plain.status.success(),
        "{}",
        stdout(&generous_plain)
    );
    let generous_plain = stdout(&generous_plain);
    assert!(
        generous_plain.contains("task: id=HDB-1"),
        "{generous_plain}"
    );
    assert!(generous_plain.contains("status=ready"), "{generous_plain}");
    assert!(
        generous_plain.contains("omissions: none"),
        "{generous_plain}"
    );

    // Exact minimum budget: the task reference and every skill are
    // omitted, declared in both presentations and dressed as no
    // verdict at all.
    let budget = minimum.to_string();
    let tight = run_cli(
        &root,
        &[
            "context",
            "bootstrap",
            "--json",
            "--task",
            "HDB-1",
            "--budget",
            &budget,
        ],
    );
    assert!(tight.status.success(), "{}", stdout(&tight));
    let tight_raw = stdout(&tight);
    let tight = parse_json(&tight);
    let fields: Vec<String> = tight["omissions"]
        .as_array()
        .expect("omissions")
        .iter()
        .map(|omission| {
            assert_eq!(omission["reason"], json!("budget"));
            omission["field"]
                .as_str()
                .expect("omission field")
                .to_string()
        })
        .collect();
    assert!(fields.iter().any(|field| field == "task"), "{fields:?}");
    let omitted_skill_ids: Vec<String> = fields
        .iter()
        .filter_map(|field| field.strip_prefix("skills."))
        .map(str::to_string)
        .collect();
    assert!(!omitted_skill_ids.is_empty(), "omissions: {fields:?}");
    for skill_id in &generous_skill_ids {
        assert!(
            omitted_skill_ids.contains(skill_id),
            "skill {skill_id} neither included nor declared omitted: {fields:?}"
        );
    }

    // JSON: no task reference and no skill entry for an omission.
    assert!(
        tight.get("task").is_none_or(Value::is_null),
        "omitted task present in JSON: {tight}"
    );
    assert_eq!(tight["skills"], json!([]));
    let tight_skill_ids: Vec<&str> = tight["skills"]
        .as_array()
        .expect("skills")
        .iter()
        .map(|skill| skill["id"].as_str().expect("skill id"))
        .collect();
    for skill_id in &omitted_skill_ids {
        assert!(
            !tight_skill_ids.contains(&skill_id.as_str()),
            "omitted skill {skill_id} present in JSON: {tight}"
        );
    }

    let plain = run_cli(
        &root,
        &[
            "context",
            "bootstrap",
            "--task",
            "HDB-1",
            "--budget",
            &budget,
        ],
    );
    assert!(plain.status.success(), "{}", stdout(&plain));
    let plain = stdout(&plain);
    assert!(plain.contains("skills (0):"), "{plain}");
    assert!(!plain.contains("task: id="), "{plain}");
    assert!(!plain.contains("omissions: none"), "{plain}");
    for skill_id in &omitted_skill_ids {
        assert!(
            !plain.contains(&format!("  - {skill_id} status=")),
            "omitted skill {skill_id} dressed with a verdict in plain:\n{plain}"
        );
    }
    // No fabricated complete verdict dresses any omission, in either
    // presentation: at the minimum budget no skill or task verdict
    // is available to print.
    for token in ["status=ready", "status=available", "verdict=pass"] {
        assert!(
            !plain.contains(token),
            "fabricated {token} in plain:\n{plain}"
        );
        assert!(!tight_raw.contains(token), "fabricated {token} in JSON");
    }

    // The declared omissions are the same list in both presentations,
    // and both name the same bootstrap.
    assert_eq!(
        plain_omission_entries(&plain),
        json_omission_entries(&tight),
        "plain omissions differ from JSON omissions:\n{plain}"
    );
    let bootstrap_id = tight["bootstrapId"].as_str().expect("bootstrap id");
    assert!(
        plain.contains(&format!("Agent bootstrap {bootstrap_id}")),
        "{plain}"
    );
}
