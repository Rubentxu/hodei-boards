//! Real-process journeys: a live CLI claim crossing into the hosted
//! profile and the self-spawned helper process racing over one
//! shared journal file.

use super::*;

/// AC1 (cross-profile): a live compatible-file claim taken by a real
/// CLI process blocks a hosted claim by the same principal over the
/// same backlog; after the CLI harness releases, the hosted claim
/// succeeds under the hosted provider (no Git+SQL double reservation).
#[tokio::test]
async fn live_cli_file_claim_blocks_hosted_instance() {
    let root = unique_project("xprofile");
    write_task(&root, "TASK-1", "To Do");
    let claimed = run_cli(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert!(
        claimed.status.success(),
        "{}",
        String::from_utf8_lossy(&claimed.stderr)
    );
    let cli_record: Value = serde_json::from_slice(&claimed.stdout).expect("cli claim json");
    let cli_generation = cli_record["generation"].as_u64().expect("cli generation");

    let gate_policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
"#;
    let gate_authorizer = Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("gate-rev1", None, gate_policy)
            .publish()
            .expect("gate bundle"),
    ));
    let project = ProjectContext::open(&root).expect("open project");
    let service = Arc::new(
        HostedClaimService::new(
            Arc::new(SqliteOperationStore::in_memory().expect("store")),
            gate_authorizer,
        )
        .with_file_store(FileClaimStore::for_project(&project)),
    );
    let alice = context_for("alice").await;
    let now = hodei_boards_backlog::claims::now_unix();
    let error = service
        .claim(&alice, &scope(), "TASK-1", 3_600, now, None, None)
        .await
        .expect_err("hosted claim must not double-reserve the live file claim");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::ProviderMismatch { .. })
        ),
        "{error:?}"
    );

    let released = run_cli(
        &root,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            &cli_generation.to_string(),
            "--json",
        ],
    );
    assert!(
        released.status.success(),
        "{}",
        String::from_utf8_lossy(&released.stderr)
    );
    let hosted = service
        .claim(&alice, &scope(), "TASK-1", 3_600, now, None, None)
        .await
        .expect("hosted claim succeeds after the file release");
    assert_eq!(hosted.provider, PROVIDER_HOSTED_SQL);
    assert_eq!(
        hosted.holder_subject.as_deref(),
        Some("hrn:hodei:iam:global:acme:User/alice")
    );
}

/// Helper-process entry for the multi-process hosted race below.
/// With no helper environment it is a no-op; the parent test spawns
/// this very test binary with `HDB45_HELPER_DB` set, waits for the
/// shared go-file, claims once, records the outcome in a result
/// file and exits the process.
#[tokio::test]
async fn hosted_claim_helper_process() {
    let Ok(db_path) = std::env::var("HDB45_HELPER_DB") else {
        return;
    };
    let actor = std::env::var("HDB45_HELPER_ACTOR").expect("helper actor");
    let ready_file = std::env::var("HDB45_HELPER_READY").expect("helper ready path");
    let go_file = std::env::var("HDB45_HELPER_GO").expect("helper go path");
    let result_file = std::env::var("HDB45_HELPER_RESULT").expect("helper result path");
    let who = context_for(&actor).await;
    // Open (and schema-check) the shared journal before the
    // barrier, so the synchronized part is the claim itself.
    let store = SqliteOperationStore::open_local(Path::new(&db_path)).expect("helper store");
    let service = hosted_service(Arc::new(store));
    fs::write(&ready_file, actor.as_str()).expect("helper ready");
    let deadline = Instant::now() + std::time::Duration::from_secs(60);
    while !Path::new(&go_file).exists() {
        assert!(Instant::now() < deadline, "helper go-file timed out");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let outcome = service
        .claim(&who, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await;
    let line = match outcome {
        Ok(record) => format!(
            "OK:{}:{}",
            record.generation,
            record.holder_subject.as_deref().unwrap_or_default()
        ),
        Err(error) => format!("ERR:{error:?}"),
    };
    fs::write(&result_file, line).expect("helper result");
    std::process::exit(0);
}

/// AC1 (hosted, multi-process): two separate OS processes claim
/// the same empty hosted scope over one shared SQLite journal
/// file, released together by a barrier file. Exactly one wins
/// generation 1; the loser is contended fail-closed and the durable
/// lease names only the winner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hosted_processes_race_exactly_one_claim_wins() {
    let root = unique_project("multiproc");
    let exe = std::env::current_exe().expect("test binary");
    // Repeated rounds: a single barrier release can still serialize
    // by scheduling luck (one process reads after the other commits).
    // Eight fresh journals make a double win overwhelmingly likely
    // without atomic acquisition, while the CAS admits exactly one
    // winner in every interleaving.
    for round in 0..8 {
        let db_path = root.join(format!("ops-{round}.db"));
        let go_file = root.join(format!("go-{round}.txt"));
        // Pre-create the journal schema once; helpers then race
        // only the claim, not first-open initialization.
        drop(SqliteOperationStore::open_local(&db_path).expect("pre-create shared journal"));
        let mut children = Vec::new();
        let mut result_files = Vec::new();
        for actor in ["alice", "bob"] {
            let ready = root.join(format!("ready-{round}-{actor}.txt"));
            let result = root.join(format!("result-{round}-{actor}.txt"));
            let child = Command::new(&exe)
                .args([
                    "--exact",
                    "processes::hosted_claim_helper_process",
                    "--nocapture",
                ])
                .env("HDB45_HELPER_DB", &db_path)
                .env("HDB45_HELPER_ACTOR", actor)
                .env("HDB45_HELPER_READY", &ready)
                .env("HDB45_HELPER_GO", &go_file)
                .env("HDB45_HELPER_RESULT", &result)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn helper process");
            children.push(child);
            result_files.push((actor, ready, result));
        }
        // Barrier: both processes must be parked on the go-file first.
        // Generous deadline: helper startup includes opening the
        // shared journal on a busy host, which can wait on lock and
        // fsync latency.
        let deadline = Instant::now() + std::time::Duration::from_secs(600);
        for (_, ready, _) in &result_files {
            while !ready.exists() {
                assert!(Instant::now() < deadline, "helper ready timed out");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        fs::write(&go_file, "go").expect("release barrier");
        for child in children {
            let status = child.wait_with_output().expect("helper wait");
            assert!(
                status.status.success(),
                "helper failed: {}",
                String::from_utf8_lossy(&status.stderr)
            );
        }
        let mut winners = Vec::new();
        let mut losers = Vec::new();
        for (actor, _, result) in &result_files {
            let line = fs::read_to_string(result).expect("helper result file");
            if let Some(rest) = line.strip_prefix("OK:") {
                winners.push((*actor, rest.to_string()));
            } else {
                losers.push((*actor, line));
            }
        }
        assert_eq!(
            winners.len(),
            1,
            "exactly one process may win: winners={winners:?} losers={losers:?}"
        );
        assert_eq!(
            losers.len(),
            1,
            "exactly one process must lose: winners={winners:?} losers={losers:?}"
        );
        assert!(
            losers[0].1.contains("Contended"),
            "loser must be contended fail-closed, got {}",
            losers[0].1
        );
        let (winner_actor, winner_rest) = &winners[0];
        assert!(
            winner_rest.starts_with("1:"),
            "winner generation 1: {winner_rest}"
        );
        assert!(
            winner_rest.contains(winner_actor),
            "winner outcome names its actor: {winner_rest}"
        );

        let store = SqliteOperationStore::open_local(&db_path).expect("reopen journal");
        let lease = store
            .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
            .await
            .expect("read lease")
            .expect("lease exists");
        assert_eq!(lease.generation, 1);
        assert!(
            lease.writer_id.contains(winner_actor),
            "durable lease names only the winner: {lease:?}"
        );
    }
}
