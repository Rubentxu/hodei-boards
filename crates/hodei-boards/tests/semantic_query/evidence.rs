//! Evidence tests: support withdrawal at the owning authority
//! and corrupt stores answering unknown sections without
//! server paths.

use super::*;

#[test]
fn withdrawing_supports_at_origin_changes_applicability_without_rewriting_history() {
    let root = unique_project("withdraw");
    write_task(
        &root,
        "TASK-1",
        &[],
        &["Alpha criterion", "Beta criterion"],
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
    let support1_id = support1["id"].as_str().expect("support1").to_string();
    let hash = support1["criterionHash"]
        .as_str()
        .expect("hash")
        .to_string();
    let support2 = run_json(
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
    let support2_id = support2["id"].as_str().expect("support2").to_string();
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "2",
            "--accept-by",
            "carol",
            "--target-status",
            "Done",
            "--support",
            &support1_id,
            "--json",
        ],
    );

    let semantic_group = |dto: &Value| -> Value {
        criterion_by_hash(
            dto["evidence"]["criteria"].as_array().expect("criteria"),
            &hash,
        )
        .clone()
    };
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("verified"));
    assert_eq!(
        group["acceptances"].as_array().expect("acceptances").len(),
        1
    );

    // The owning authority of artifact-a withdraws it (file removed
    // at its origin). The other support still fulfills; the answer
    // names the withdrawn support and keeps the fulfilled one.
    fs::remove_file(root.join("artifact-a.txt")).expect("withdraw a");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("verified"), "{group}");
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let states: BTreeMap<String, Value> = group["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .map(|s| {
            (
                s["recordId"].as_str().expect("id").to_string(),
                s["derivedState"].clone(),
            )
        })
        .collect();
    assert_eq!(states.get(&support1_id), Some(&json!("not-available")));
    assert_eq!(states.get(&support2_id), Some(&json!("verified")));
    let withdrawn_cause = group["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .find(|item| item["code"] == "support-artifact-unavailable")
        .expect("withdrawn cause")
        .clone();
    assert_eq!(withdrawn_cause["reference"]["id"], json!(support1_id));
    assert!(
        withdrawn_cause["nextCheck"]
            .as_str()
            .expect("next")
            .contains("artifact-a.txt"),
        "{withdrawn_cause}"
    );

    // Withdrawing the last support changes applicability to
    // not-available, without deleting any stored record.
    fs::remove_file(root.join("artifact-b.txt")).expect("withdraw b");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("not-available"), "{group}");
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(group["supports"].as_array().expect("supports").len(), 2);
    assert_eq!(
        group["acceptances"].as_array().expect("acceptances").len(),
        1
    );
    let raw = run_json(&root, &["task", "evidence", "list", "TASK-1", "--json"]);
    let raw_group = criterion_by_hash(raw["criteria"].as_array().expect("criteria"), &hash);
    assert_eq!(raw_group["supports"].as_array().expect("supports").len(), 2);

    // Editing the criterion text moves that history to stale; it is
    // never reassigned to the new incarnation.
    write_task(
        &root,
        "TASK-1",
        &[],
        &["Alpha criterion", "Beta criterium"],
        "To Do",
    );
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let historical = criterion_by_hash(
        dto["evidence"]["historical"]
            .as_array()
            .expect("historical"),
        &hash,
    )
    .clone();
    assert_eq!(historical["status"], json!("stale"));
    assert_eq!(
        historical["supports"].as_array().expect("supports").len(),
        2
    );
    assert_eq!(
        historical["acceptances"].as_array().expect("acceptances")[0]["confirmation"],
        json!("historical")
    );
    let current_hashes: Vec<Value> = dto["evidence"]["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .map(|group| group["criterionHash"].clone())
        .collect();
    assert!(!current_hashes.contains(&json!(hash)));
}

#[test]
fn corrupt_stores_answer_unknown_sections_without_server_paths() {
    let root = unique_project("corrupt");
    write_task(&root, "TASK-1", &[], &["Only criterion"], "To Do");
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "manual",
            "--result",
            "pass",
            "--json",
        ],
    );
    run_json(
        &root,
        &["task", "claim", "TASK-1", "--actor", "alice", "--json"],
    );
    let evidence_file = root.join("backlog/.evidence/TASK-1.json");
    let evidence_good = fs::read_to_string(&evidence_file).expect("evidence file");
    let locks_dir = root.join("backlog/.locks");
    let claim_files: Vec<PathBuf> = fs::read_dir(&locks_dir)
        .expect("locks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert!(!claim_files.is_empty(), "claim record must exist");
    let claim_good: Vec<String> = claim_files
        .iter()
        .map(|path| fs::read_to_string(path).expect("claim file"))
        .collect();

    // Simulated provider failure (labelled fixture): the evidence
    // store is unreadable, so the section is unknown — the DTO must
    // not present that as "no evidence".
    fs::write(&evidence_file, "{ corrupt").expect("corrupt evidence");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["evidence"]["section"]["status"], json!("unknown"));
    assert_eq!(
        dto["evidence"]["section"]["source"],
        json!("local-evidence-store")
    );
    assert_eq!(dto["partial"], json!(true));
    assert!(dto["evidence"]["criteria"]
        .as_array()
        .expect("criteria")
        .is_empty());
    assert_eq!(dto["evidence"]["pagination"]["totalCriteria"], json!(null));
    assert_eq!(
        dto["evidence"]["causes"][0]["code"],
        json!("evidence-store-unavailable")
    );
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Restore evidence; corrupt the claim record instead: the
    // reservation is unknown, never free.
    fs::write(&evidence_file, evidence_good).expect("restore evidence");
    for path in &claim_files {
        fs::write(path, "{ corrupt").expect("corrupt claim");
    }
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["eligibility"]["verdict"], json!("unknown"));
    assert_eq!(dto["eligibility"]["claimState"], json!("unknown"));
    assert_eq!(dto["eligibility"]["section"]["status"], json!("unknown"));
    assert!(dto["eligibility"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "reservation-unknown"));
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    for (path, good) in claim_files.iter().zip(claim_good.iter()) {
        fs::write(path, good).expect("restore claim");
    }
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["evidence"]["section"]["status"], json!("complete"));
    assert_eq!(dto["eligibility"]["verdict"], json!("not-eligible"));
}
