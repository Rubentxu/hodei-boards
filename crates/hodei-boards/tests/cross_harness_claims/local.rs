//! Local-file harness journeys: CLI processes and separate file
//! stores over the same on-disk backlog.

use super::*;

/// AC1 (local): eight CLI processes claim the same task at the same
/// moment. Exactly one wins generation 1; every loser fails and the
/// durable record names exactly the winner.
#[test]
fn cli_processes_race_exactly_one_claim_wins() {
    let root = unique_project("race");
    write_task(&root, "TASK-1", "To Do");
    let actors = [
        "harness-a",
        "harness-b",
        "harness-c",
        "harness-d",
        "harness-e",
        "harness-f",
        "harness-g",
        "harness-h",
    ];
    let results: Vec<(String, bool, Value)> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for actor in actors {
            let root = root.clone();
            handles.push(scope.spawn(move || {
                let output = run_cli(
                    &root,
                    &[
                        "task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600", "--json",
                    ],
                );
                let parsed: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout))
                    .unwrap_or_else(
                        |_| json!({"stdout": String::from_utf8_lossy(&output.stdout).into_owned()}),
                    );
                (actor.to_string(), output.status.success(), parsed)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("racer thread"))
            .collect()
    });
    let winners: Vec<&(String, bool, Value)> =
        results.iter().filter(|(_, success, _)| *success).collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one process may win the claim: {results:?}"
    );
    let (winner_actor, _, winner_record) = winners[0];
    assert_eq!(winner_record["generation"], json!(1), "{winner_record}");
    assert_eq!(winner_record["holderSubject"], json!(winner_actor.as_str()));

    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);
    let durable = store
        .current("TASK-1")
        .expect("read record")
        .expect("record exists");
    assert_eq!(
        durable.holder_subject.as_deref(),
        Some(winner_actor.as_str())
    );
    assert_eq!(durable.generation, 1);
}

/// AC3 (local): while a holder sits inside the confirmation point
/// holding the claim mutex, a competing harness times out on the
/// mutex; the timeout neither frees the scope nor consumes a
/// generation, and the holder finishes its mutation afterwards.
#[test]
fn mutex_timeout_never_releases_live_holder() {
    let root = unique_project("mutex");
    let path = write_task(&root, "TASK-1", "To Do");
    let project = ProjectContext::open(&root).expect("open project");
    let store_a = FileClaimStore::for_project(&project);
    let first = store_a
        .claim(claim_request("alice", 3_600, 1_000, file_revision(&path)))
        .expect("alice claims");
    let alice_token: ClaimToken = first.token().expect("alice token");

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let marker = root.join("holder-finished.txt");
    let holder_project = project.clone();
    let holder = std::thread::spawn(move || {
        let store = FileClaimStore::for_project(&holder_project);
        store.confirm_mutation(&alice_token, 1_100, file_revision(&path).as_deref(), || {
            entered_tx.send(()).expect("signal entered");
            release_rx.recv().expect("wait for release");
            fs::write(&marker, "holder").expect("marker");
        })
    });
    entered_rx.recv().expect("holder inside confirmation");

    let store_b = FileClaimStore::for_project(&project);
    let started = Instant::now();
    let error = store_b
        .claim(claim_request("bob", 3_600, 1_100, None))
        .expect_err("bob must time out on the held mutex, not win");
    assert!(
        matches!(error, ClaimStoreError::LockTimeout { .. }),
        "{error:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_secs(4),
        "mutex acquisition must actually wait out its timeout: {:?}",
        started.elapsed()
    );
    let during = store_b
        .current("TASK-1")
        .expect("read record")
        .expect("record");
    assert_eq!(during.holder_subject.as_deref(), Some("alice"));
    assert_eq!(during.generation, 1, "a timeout consumes no generation");

    release_tx.send(()).expect("release holder");
    holder
        .join()
        .expect("holder thread")
        .expect("holder confirms");

    // The lease is still alive and alice's: bob now contends cleanly.
    let error = store_b
        .claim(claim_request("bob", 3_600, 1_200, None))
        .expect_err("live lease still blocks bob after the timeout");
    assert!(
        matches!(error, ClaimStoreError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );
}

/// AC2 (local): harness A claims, its lease expires, and a second
/// store instance over the same backlog succeeds. From then on A's
/// generation-1 token is fenced at every point A can present it:
/// mutation confirmation, renewal, and after the successor renews.
#[test]
fn expiry_succession_other_instance_fences_predecessor() {
    let root = unique_project("fencing");
    let path = write_task(&root, "TASK-1", "To Do");
    let project = ProjectContext::open(&root).expect("open project");
    let store_a = FileClaimStore::for_project(&project);
    let store_b = FileClaimStore::for_project(&project);

    let first = store_a
        .claim(claim_request("alice", 60, 1_000, file_revision(&path)))
        .expect("alice (harness A) claims");
    let alice_token: ClaimToken = first.token().expect("alice token");

    let second = store_b
        .claim(claim_request("bob", 3_600, 2_000, file_revision(&path)))
        .expect("bob (harness B) succeeds after lease expiry");
    assert_eq!(second.generation, 2);
    let bob_token: ClaimToken = second.token().expect("bob token");

    let before = fs::read_to_string(&path).expect("read before");
    let error = store_a
        .confirm_mutation(&alice_token, 2_100, file_revision(&path).as_deref(), || {
            edit_description(&project, "A-STALE-WRITE");
        })
        .expect_err("superseded generation must not confirm through harness A");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).expect("read after"), before);

    let error = store_a
        .renew(&alice_token, 3_600, 2_100)
        .expect_err("superseded generation must not renew through harness A");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );

    // Successor renews (generation unchanged); predecessor stays fenced.
    let renewed = store_b.renew(&bob_token, 3_600, 2_200).expect("bob renews");
    assert_eq!(renewed.generation, 2);
    let error = store_a
        .confirm_mutation(&alice_token, 2_300, file_revision(&path).as_deref(), || {
            edit_description(&project, "A-STALE-WRITE-2");
        })
        .expect_err("predecessor token stays fenced after successor renewal");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).expect("read after"), before);

    // The current holder confirms a real mutation through harness B.
    store_b
        .confirm_mutation(&bob_token, 2_300, file_revision(&path).as_deref(), || {
            edit_description(&project, "B-WRITE");
        })
        .expect("current holder confirms through harness B");
    assert!(fs::read_to_string(&path)
        .expect("read after bob")
        .contains("B-WRITE"));
}

/// AC3+AC4 (local): a recovering harness under the same actor adopts
/// the live claim at the same generation (no duplicate reservation);
/// while an unresolved operation is registered, neither the far
/// future nor the other harness frees the scope; after explicit
/// reconciliation the adopted token confirms the mutation.
#[test]
fn same_actor_new_instance_adopts_claim_and_live_operation() {
    let root = unique_project("adopt");
    let path = write_task(&root, "TASK-1", "To Do");
    let project = ProjectContext::open(&root).expect("open project");
    let store_a = FileClaimStore::for_project(&project);
    let store_b = FileClaimStore::for_project(&project);

    let first = store_a
        .claim(claim_request("alice", 3_600, 1_000, file_revision(&path)))
        .expect("alice claims through harness A");
    let alice_token: ClaimToken = first.token().expect("alice token");
    // One prepared-but-unconfirmed operation of the crashed harness.
    store_a
        .reconcile_unresolved("TASK-1", 1)
        .expect("register unresolved operation");

    // AC3: aeons later, the other harness still cannot take over.
    let error = store_b
        .claim(claim_request("bob", 3_600, 1_000_000, None))
        .expect_err("unresolved operation quarantines regardless of the clock");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );

    // AC4: the same actor through a fresh instance adopts generation 1.
    let adopted = store_b
        .claim(claim_request("alice", 3_600, 1_100, file_revision(&path)))
        .expect("recovering alice adopts her live claim");
    assert_eq!(adopted.generation, 1, "adoption must not mint a generation");
    let adopted_token: ClaimToken = adopted.token().expect("adopted token");
    assert_eq!(adopted_token.generation, alice_token.generation);

    // Adoption alone does not clear the live operation: confirmation
    // stays quarantined until explicit reconciliation.
    let error = store_b
        .confirm_mutation(
            &adopted_token,
            1_200,
            file_revision(&path).as_deref(),
            || {
                edit_description(&project, "TOO-EARLY");
            },
        )
        .expect_err("live operation still quarantines confirmation");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );

    store_b
        .reconcile_unresolved("TASK-1", 0)
        .expect("reconciled");
    store_b
        .confirm_mutation(
            &adopted_token,
            1_300,
            file_revision(&path).as_deref(),
            || {
                edit_description(&project, "ADOPTED-WRITE");
            },
        )
        .expect("adopted token confirms after reconciliation");
    assert!(fs::read_to_string(&path)
        .expect("read after adoption")
        .contains("ADOPTED-WRITE"));

    // Only release frees the scope for the other harness (gen 2).
    store_b.release(&adopted_token).expect("alice releases");
    let second = store_b
        .claim(claim_request("bob", 3_600, 1_400, file_revision(&path)))
        .expect("bob succeeds after release");
    assert_eq!(second.generation, 2);
}
