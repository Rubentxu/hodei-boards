//! Cross-surface tests: the same semantic DTO answered by CLI,
//! MCP stdio and the local API, without writing.

use super::*;

#[tokio::test]
async fn same_semantic_dto_across_cli_mcp_and_api_without_writing() {
    let root = unique_project("surfaces");
    write_task(&root, "TASK-2", &[], &["Dependency criterion"], "To Do");
    write_task(
        &root,
        "TASK-1",
        &["TASK-2", "TASK-9-secret"],
        &["First criterion holds", "Second criterion renders fast"],
        "To Do",
    );
    fs::write(root.join("artifact-a.txt"), "a").expect("artifact a");
    fs::write(root.join("artifact-b.txt"), "b").expect("artifact b");
    let support1 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-a.txt",
            "--json",
        ],
    );
    let support1_id = support1["id"].as_str().expect("support1 id").to_string();
    let _support2 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-b.txt",
            "--json",
        ],
    );
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "claim",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "alice",
            "--method",
            "review",
            "--support",
            &support1_id,
            "--json",
        ],
    );
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "evaluate",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "bob",
            "--method",
            "scope",
            "--verdict",
            "relevant",
            "--support",
            &support1_id,
            "--json",
        ],
    );
    let claimed = run_json(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    let generation = claimed["generation"].clone();
    let lease = claimed["leaseExpiresAtUnix"].clone();

    let before = tree_hashes(&root);
    let cli_dto = semantic_cli(&root, "TASK-1", &["--actor", "bob"]);

    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(
        names.contains(&"task_semantic_explain"),
        "tools/list must announce task_semantic_explain: {names:?}"
    );
    let mcp = session.call_tool(
        "task_semantic_explain",
        json!({"id": "TASK-1", "actor": "bob"}),
    );
    let mcp_dto = mcp["result"]["structuredContent"].clone();
    drop(session);

    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_dto) = api_call(
        app,
        "GET",
        "/api/tasks/TASK-1/semantic-explanation?actor=bob",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{api_dto}");
    assert_eq!(mcp_dto, cli_dto, "MCP diverges from CLI\n{cli_dto}");
    assert_eq!(api_dto, cli_dto, "API diverges from CLI\n{cli_dto}");

    // AC1/AC5: querying wrote nothing on disk.
    assert_eq!(
        tree_hashes(&root),
        before,
        "semantic query mutated the tree"
    );

    let dto = &cli_dto;
    assert_eq!(dto["schemaVersion"], json!(1));
    assert_eq!(dto["globalAtomicSnapshot"], json!(false));
    assert_eq!(dto["mutatesWork"], json!(false));
    assert_eq!(dto["suggestionDoesNotReserve"], json!(true));
    assert!(dto["taskRevision"].as_str().is_some_and(|r| !r.is_empty()));

    let rendered = serde_json::to_string(dto).expect("render");
    assert!(
        !rendered.contains("TASK-9-secret"),
        "hidden leaked: {rendered}"
    );
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Eligibility: blocked + hidden counted + held by other.
    let eligibility = &dto["eligibility"];
    assert_eq!(eligibility["verdict"], json!("not-eligible"));
    assert_eq!(eligibility["isReady"], json!(false));
    assert_eq!(eligibility["claimState"], json!("held-by-other"));
    assert_eq!(eligibility["hiddenOrMissingDependencies"], json!(1));
    assert_eq!(
        eligibility["visibleBlockingDependencies"],
        json!(["TASK-2"])
    );
    let causes = eligibility["causes"].as_array().expect("causes");
    for item in causes {
        assert!(
            item["nextCheck"]
                .as_str()
                .is_some_and(|next| !next.is_empty()),
            "cause without concrete next check: {item}"
        );
        assert!(!item["reference"]["id"]
            .as_str()
            .unwrap_or_default()
            .is_empty());
    }
    let blocked = causes
        .iter()
        .find(|item| item["code"] == "blocked-by-dependencies")
        .expect("blocked cause");
    assert!(
        blocked["nextCheck"]
            .as_str()
            .expect("next")
            .contains("TASK-2"),
        "{blocked}"
    );
    let hidden = causes
        .iter()
        .find(|item| item["code"] == "hidden-or-missing-dependencies")
        .expect("hidden cause");
    assert_eq!(
        hidden["reference"]["kind"],
        json!("hidden-dependency-count")
    );
    assert_eq!(hidden["reference"]["id"], json!("1"));
    let held = causes
        .iter()
        .find(|item| item["code"] == "held-by-other")
        .expect("held cause");
    let held_next = held["nextCheck"].as_str().expect("held next");
    assert!(held_next.contains(&generation.to_string()), "{held_next}");
    assert!(held_next.contains(&lease.to_string()), "{held_next}");

    // Evidence: criterion 1 missing (complete section), 2 verified.
    assert_eq!(dto["evidence"]["section"]["status"], json!("complete"));
    let criteria = dto["evidence"]["criteria"].as_array().expect("criteria");
    assert_eq!(criteria.len(), 2);
    let missing = &criteria[0];
    assert_eq!(missing["status"], json!("missing"));
    assert_eq!(missing["fulfilledByVerifiedSupport"], json!(false));
    let missing_cause = &missing["causes"][0];
    assert_eq!(missing_cause["code"], json!("evidence-missing"));
    assert_eq!(missing_cause["reference"]["id"], missing["criterionHash"]);
    assert!(missing_cause["nextCheck"]
        .as_str()
        .expect("next")
        .contains(missing["criterionHash"].as_str().expect("hash")));
    let fulfilled = &criteria[1];
    assert_eq!(fulfilled["status"], json!("verified"));
    assert_eq!(fulfilled["fulfilledByVerifiedSupport"], json!(true));

    // AC2: same pair, two relation types, never merged.
    let relations = dto["graph"]["relations"].as_array().expect("relations");
    let pair: BTreeSet<(String, String)> = relations
        .iter()
        .filter(|r| r["fromNode"] == "task:TASK-1" && r["toNode"] == "task:TASK-2")
        .map(|r| {
            (
                r["relationType"].as_str().expect("type").to_string(),
                r["knowledgeClass"].as_str().expect("knowledge").to_string(),
            )
        })
        .collect();
    assert!(
        pair.contains(&("task-dependency".to_string(), "declared".to_string())),
        "{pair:?}"
    );
    assert!(
        pair.contains(&("eligibility-blocking".to_string(), "derived".to_string())),
        "{pair:?}"
    );
    for relation in relations {
        assert!(
            !relation["source"].as_str().unwrap_or_default().is_empty(),
            "{relation}"
        );
        assert!(
            relation["revision"].as_str().is_some_and(|r| !r.is_empty()),
            "relation without revision: {relation}"
        );
        assert!(relation["supports"].is_array(), "{relation}");
    }
    let to_support: BTreeSet<&str> = relations
        .iter()
        .filter(|r| r["toNode"] == json!(format!("evidence:{support1_id}")))
        .filter_map(|r| r["relationType"].as_str())
        .collect();
    assert!(
        to_support.contains("evidence-claim-references-support"),
        "{to_support:?}"
    );
    assert!(
        to_support.contains("evidence-evaluation-references-support"),
        "{to_support:?}"
    );
    let support_relation = relations
        .iter()
        .find(|r| {
            r["relationType"] == "evidence-support-for-criterion"
                && r["fromNode"] == json!(format!("evidence:{support1_id}"))
        })
        .expect("support relation");
    assert!(
        support_relation["supports"]
            .as_array()
            .expect("supports")
            .iter()
            .any(|locator| locator == "artifact-a.txt"),
        "{support_relation}"
    );
}
