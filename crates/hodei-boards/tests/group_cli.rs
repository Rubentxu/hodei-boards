//! CLI journey (HDB-404): `group create/list/add/remove/delete`
//! and the scoped `group projects` query over a seeded personal
//! catalog, including partial coverage reporting.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use hodei_boards_backlog::workspace::{resolve_boards_dirs_with, BoardsDirs};

const WS_A: &str = "hrn:hodei:boards:global:acme:Workspace/ws-a";
const WS_B: &str = "hrn:hodei:boards:global:acme:Workspace/ws-b";
const PROJ_A: &str = "hrn:hodei:boards:global:acme:Project/core-a";
const PROJ_B: &str = "hrn:hodei:boards:global:acme:Project/core-b";
const PROJ_C: &str = "hrn:hodei:boards:global:acme:Project/core-c";

fn hermetic_dirs(base: &Path) -> BoardsDirs {
    let config = base.join("xdg-config");
    let data = base.join("xdg-data");
    let mut env: BTreeMap<&str, OsString> = BTreeMap::new();
    env.insert("XDG_CONFIG_HOME", config.into_os_string());
    env.insert("XDG_DATA_HOME", data.into_os_string());
    resolve_boards_dirs_with(move |name| env.get(name).cloned()).expect("resolve hermetic dirs")
}

fn run_with(base: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .env("XDG_CONFIG_HOME", base.join("xdg-config"))
        .env("XDG_DATA_HOME", base.join("xdg-data"))
        .env("XDG_STATE_HOME", base.join("xdg-state"))
        .env("XDG_CACHE_HOME", base.join("xdg-cache"))
        .env("HOME", base.join("home"))
        .env_remove("HODEI_BOARDS_SESSION")
        .output()
        .expect("run hodei-boards group");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run_json(base: &Path, args: &[&str]) -> serde_json::Value {
    let (ok, stdout, stderr) = run_with(base, args);
    assert!(ok, "command {args:?} failed: {stderr}\n{stdout}");
    serde_json::from_str(&stdout).expect("stdout is one JSON document")
}

fn project_hrns(document: &serde_json::Value) -> Vec<String> {
    document["projects"]
        .as_array()
        .expect("projects array")
        .iter()
        .map(|entry| entry["hrn"].as_str().expect("hrn").to_string())
        .collect()
}

#[test]
fn group_commands_manage_groups_and_query_projects_scoped() {
    let base = std::env::temp_dir().join(format!(
        "hdb404-group-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temp base");
    let dirs = hermetic_dirs(&base);
    let catalog_path = dirs.catalog_file().expect("catalog path");
    std::fs::create_dir_all(catalog_path.parent().expect("catalog parent"))
        .expect("create catalog dir");
    std::fs::write(
        &catalog_path,
        format!(
            "version = 1\n\
             workspace = \"{WS_A}|alpha\"\n\
             workspace = \"{WS_B}|beta\"\n\
             project = \"{PROJ_A}|{WS_A}||core-a|missing\"\n\
             project = \"{PROJ_B}|{WS_A}||core-b|missing\"\n\
             project = \"{PROJ_C}|{WS_B}||core-c|missing\"\n"
        ),
    )
    .expect("seed catalog");

    // Without a group the query still operates over every
    // catalogued project.
    let all = run_json(&base, &["group", "projects", "--json"]);
    assert_eq!(all["total"], 3);
    assert_eq!(all["partial"], false);

    let listed = run_json(&base, &["group", "list", "--json"]);
    assert_eq!(listed["groups"].as_array().expect("groups").len(), 0);

    let created = run_json(
        &base,
        &[
            "group",
            "create",
            "--workspace",
            "alpha",
            "--name",
            "Pipeline",
            "--json",
        ],
    );
    let group_hrn = created["group"]["hrn"].as_str().expect("group hrn");
    assert!(
        group_hrn.ends_with("ProjectGroup/ws-a/pipeline"),
        "{group_hrn}"
    );
    assert_eq!(
        created["group"]["members"]
            .as_array()
            .expect("members")
            .len(),
        0
    );

    let added = run_json(
        &base,
        &[
            "group",
            "add",
            "--group",
            group_hrn,
            "--project",
            "core-a",
            "--json",
        ],
    );
    assert_eq!(added["added"], true);
    let added_b = run_json(
        &base,
        &[
            "group",
            "add",
            "--group",
            group_hrn,
            "--project",
            PROJ_B,
            "--json",
        ],
    );
    assert_eq!(
        added_b["group"]["members"]
            .as_array()
            .expect("members")
            .len(),
        2
    );

    // A project of another workspace is refused, never grouped.
    let (ok, _stdout, stderr) = run_with(
        &base,
        &[
            "group",
            "add",
            "--group",
            group_hrn,
            "--project",
            "core-c",
            "--json",
        ],
    );
    assert!(!ok, "foreign member must fail");
    assert!(stderr.contains("belongs to workspace"), "{stderr}");

    let on_disk = std::fs::read_to_string(&catalog_path).expect("read catalog");
    assert!(on_disk.contains("group_member"), "{on_disk}");

    let (ok, stdout, stderr) = run_with(&base, &["group", "list"]);
    assert!(ok, "{stderr}");
    assert!(stdout.contains(group_hrn), "{stdout}");
    assert!(stdout.contains("members=2"), "{stdout}");

    let by_group = run_json(
        &base,
        &["group", "projects", "--group", group_hrn, "--json"],
    );
    assert_eq!(by_group["total"], 2);
    assert_eq!(by_group["partial"], false);
    assert_eq!(by_group["allowsBulkWrite"], true);
    assert_eq!(project_hrns(&by_group), vec![PROJ_A, PROJ_B]);

    let first_page = run_json(&base, &["group", "projects", "--json", "--limit", "2"]);
    assert_eq!(first_page["total"], 3);
    assert_eq!(first_page["projects"].as_array().expect("page").len(), 2);
    assert_eq!(first_page["nextOffset"], 2);
    let second_page = run_json(
        &base,
        &[
            "group", "projects", "--json", "--limit", "2", "--offset", "2",
        ],
    );
    let mut paged = project_hrns(&first_page);
    paged.extend(project_hrns(&second_page));
    paged.sort();
    assert_eq!(paged, vec![PROJ_A, PROJ_B, PROJ_C]);

    // An unknown group is reported as a missing source: the
    // result stays honest and bulk writes stay disabled.
    let unknown = "hrn:hodei:boards:global:acme:ProjectGroup/nope";
    let partial = run_json(&base, &["group", "projects", "--group", unknown, "--json"]);
    assert_eq!(partial["partial"], true);
    assert_eq!(partial["allowsBulkWrite"], false);
    assert_eq!(
        partial["missingSources"],
        serde_json::json!([format!("group:{unknown}")])
    );

    let (ok, stdout, stderr) = run_with(
        &base,
        &[
            "group",
            "remove",
            "--group",
            group_hrn,
            "--project",
            "core-b",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(stdout.contains("removed from group"), "{stdout}");

    let after_remove = run_json(
        &base,
        &["group", "projects", "--group", group_hrn, "--json"],
    );
    assert_eq!(project_hrns(&after_remove), vec![PROJ_A]);

    let deleted = run_json(&base, &["group", "delete", "--group", group_hrn, "--json"]);
    assert_eq!(deleted["deleted"]["hrn"], group_hrn);
    let listed = run_json(&base, &["group", "list", "--json"]);
    assert_eq!(listed["groups"].as_array().expect("groups").len(), 0);

    let _ = std::fs::remove_dir_all(&base);
}
