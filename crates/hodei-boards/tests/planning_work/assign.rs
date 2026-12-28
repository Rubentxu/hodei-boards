//! Single-task assignment preserves foreign frontmatter,
//! known extension identity and links, unknown fields and
//! body sections verbatim.
use super::*;

#[test]
fn assign_preserves_foreign_extension_and_document() {
    let project = unique_project("preserve", CONFIG_EN);
    let foreign = "approval:\n  origin:\n    app: example-capture\n  state: awaiting\n  # Keep this comment and the written values.\n  version: 1.10\n  checks: [one, 'two']\n  note: |\n    title: text inside a value\n    ---\nreviewed: 2026-02-01\ncode: 007\nvalues: [one, 'two'] # keep flow style\n";
    let extension = "hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n  planning:\n    team: 'core'\n    iteration: '2026-11'\n  reviewed_by: keeper\n  delegate: factory\n";
    let body_extra = "\n## Extra Notes\n\nKeep this section byte for byte.\n";
    let original = task_file(
        "TASK-1",
        "Original",
        "To Do",
        "assignee: [@alex]\n",
        &format!("{foreign}{extension}"),
        body_extra,
    );
    let path = write_task(&project, "task-1 - Original.md", &original);

    let report = run_json(
        &project,
        &[
            "plan",
            "assign",
            "TASK-1",
            "--iteration",
            "2027-01",
            "--work-type",
            "bug",
            "--json",
        ],
    );
    assert_eq!(report["changed"], true);
    assert_eq!(report["after"]["iteration"], "2027-01");
    assert_eq!(report["after"]["team"], "core");
    assert_eq!(report["after"]["workType"], "bug");
    let patched = fs::read_to_string(&path).expect("read patched task");
    for kept in [
        "  # Keep this comment and the written values.",
        "    title: text inside a value",
        "    ---",
        "reviewed: 2026-02-01",
        "code: 007",
        "values: [one, 'two'] # keep flow style",
        "    account: 'acme'",
        "    incarnation: 'inc-01'",
        "      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'",
        "  reviewed_by: keeper",
        "  delegate: factory",
        "status: To Do",
        "## Extra Notes",
        "Keep this section byte for byte.",
    ] {
        assert!(patched.contains(kept), "lost content: {kept}\n{patched}");
    }
    // Only the iteration line changed; the workType line is the
    // single insertion inside the planning block.
    let before_lines = lines(original.as_bytes());
    let after_lines = lines(patched.as_bytes());
    assert_eq!(after_lines.len(), before_lines.len() + 1, "{patched}");
    assert!(patched.contains("    workType: 'bug'"), "{patched}");
    assert!(patched.contains("    iteration: '2027-01'"), "{patched}");
    assert!(!patched.contains("2026-11"), "{patched}");

    // The portable export still reads the same identity and the
    // new planning without loss of the known fields.
    let export = run_json(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert_eq!(export["extension"]["planning"]["iteration"], "2027-01");
    assert_eq!(export["extension"]["planning"]["team"], "core");
    assert_eq!(export["extension"]["identity"]["incarnation"], "inc-01");

    // Repeating the same assignment is a byte-stable no-op.
    let again = run_json(
        &project,
        &[
            "plan",
            "assign",
            "TASK-1",
            "--iteration",
            "2027-01",
            "--work-type",
            "bug",
            "--json",
        ],
    );
    assert_eq!(again["changed"], false);
    assert_eq!(fs::read_to_string(&path).expect("read again"), patched);

    // Clearing one field removes only its line.
    let cleared = run_json(
        &project,
        &["plan", "assign", "TASK-1", "--clear-iteration", "--json"],
    );
    assert_eq!(cleared["changed"], true);
    assert_eq!(cleared["after"]["iteration"], Value::Null);
    assert_eq!(cleared["after"]["team"], "core");
    let final_text = fs::read_to_string(&path).expect("read final");
    assert!(!final_text.contains("iteration:"), "{final_text}");
    assert!(final_text.contains("    team: 'core'"), "{final_text}");
    assert!(final_text.contains("  reviewed_by: keeper"), "{final_text}");
}
