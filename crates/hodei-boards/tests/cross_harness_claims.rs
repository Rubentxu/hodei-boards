//! HDB-45 (A03) cross-harness claim journeys: two incompatible
//! writers (separate CLI processes, separate store instances over
//! the same on-disk backlog, and two hosted claim services over the
//! same operation journal) contend over the same scope.
//!
//! The single-writer journeys live in `claims.rs` /
//! `hosted_claims.rs` (HDB-29); this suite only adds the adoption
//! crossing the protocols of the delegated/supervised task loops
//! require:
//! - AC1: simultaneous incompatible writers never both hold a claim.
//! - AC2: a superseded generation never confirms a mutation, even
//!   when the confirmation is asked through the stale harness.
//! - AC3: a timeout (claim mutex) or an expired/unknown lease never
//!   frees a scope whose holder or unresolved operation is alive.
//! - AC4: recovery by the same principal adopts the live claim and
//!   the prepared operation as-is, without a new generation and
//!   without duplicating effects.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{HostedAuthorizer, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::{claim_principal, HostedClaimError, HostedClaimService};
use hodei_boards_backlog::claims::{file_revision, ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    ClaimError, ClaimRequest, ClaimToken, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    ConfirmOperation, ObservedOutcome, OpStoreError, OperationState, OperationStore,
    PrepareOperation, SourceProfile, SqliteOperationStore,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb45-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Cross Harness Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, status: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let path = root.join(format!("backlog/tasks/{slug} - Title {id}.md"));
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(&path, content).expect("write task");
    path
}

fn run_cli(project: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", std::env::var("TMPDIR").unwrap_or_default())
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn local_principal(subject: &str) -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    }
}

fn claim_request(
    subject: &str,
    ttl_secs: i64,
    now_unix: i64,
    revision: Option<String>,
) -> ClaimRequest {
    ClaimRequest {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_principal(subject),
        lease_ttl_secs: ttl_secs,
        now_unix,
        observed_revision: revision,
        delegation: None,
        delegator_may: false,
    }
}

fn edit_description(project: &ProjectContext, description: &str) {
    let mut input = EditTaskInput::default();
    input.description = Some(description.to_string());
    edit_task(project, "TASK-1", input).expect("edit applies");
}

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

// --- Hosted helpers (same shapes as tests/hosted_claims.rs) ---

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
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

fn authorizer() -> Arc<HostedAuthorizer> {
    Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("rev1", None, POLICY)
            .publish()
            .expect("valid bundle"),
    ))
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

fn scope() -> TrustedScope {
    TrustedScope::new("acme", None, source_hrn()).expect("trusted scope")
}

fn claim_ref(task_id: &str) -> String {
    format!("claim:{}", sha256_hex(task_id.as_bytes()))
}

fn prepare(
    task_id: &str,
    key: &str,
    writer: &str,
    generation: i64,
    payload: &[u8],
) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: source_hrn().canonical(),
        ref_name: claim_ref(task_id),
        payload: payload.to_vec(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

fn hosted_service(store: Arc<dyn OperationStore>) -> Arc<HostedClaimService> {
    Arc::new(HostedClaimService::new(store, authorizer()))
}

/// AC1+AC3 (hosted): a second service instance over the same journal
/// must not treat the first instance's live lease as expired merely
/// because its own in-process registry has never seen the expiry.
/// The same principal through the second instance reclaims the same
/// generation (adoption), and the original token stays valid.
#[tokio::test]
async fn second_hosted_instance_cannot_steal_live_lease_unknown_expiry() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    assert_eq!(first.generation, 1);
    let alice_token = first.token().expect("alice token");

    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect_err("instance B must not steal a lease whose expiry it cannot prove");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );

    // Same principal, fresh instance: adoption at the same generation.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("recovering alice adopts through instance B");
    assert_eq!(
        adopted.generation, 1,
        "adoption resumes the journal generation"
    );

    service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_200, None)
        .await
        .expect("original token still confirms after adoption");
}

/// AC1 (hosted, simultaneous): both instances claim the same empty
/// scope at the same barrier release. Exactly one obtains a claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_hosted_instances_exactly_one_claim_wins() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;
    let bob_subject = claim_principal(&bob).expect("bob principal").subject;

    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let spawn_claim = {
        let barrier = barrier.clone();
        move |service: Arc<HostedClaimService>, who: VerifiedContext| {
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                service
                    .claim(&who, &scope(), "HDB-1", 3_600, 1_000, None, None)
                    .await
            })
        }
    };
    let alice_attempt = spawn_claim(service_a.clone(), alice.clone());
    let bob_attempt = spawn_claim(service_b.clone(), bob.clone());
    barrier.wait().await;
    let alice_result = alice_attempt.await.expect("alice attempt");
    let bob_result = bob_attempt.await.expect("bob attempt");

    let outcomes = [(&alice_subject, &alice_result), (&bob_subject, &bob_result)];
    let winners: Vec<&String> = outcomes
        .iter()
        .filter(|(_, result)| result.is_ok())
        .map(|(subject, _)| *subject)
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one instance may win: alice={alice_result:?} bob={bob_result:?}"
    );
    let winner_subject = winners[0].as_str();
    let winner_record = if winner_subject == alice_subject.as_str() {
        alice_result.expect("alice won")
    } else {
        bob_result.expect("bob won")
    };
    assert_eq!(winner_record.generation, 1);
    assert_eq!(
        winner_record.holder_subject.as_deref(),
        Some(winner_subject)
    );
    let lease = store
        .current_writer(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("lease")
        .expect("lease exists");
    assert_eq!(lease.writer_id, winner_subject);
    assert_eq!(lease.generation, 1);
}

/// AC2 (hosted): after a legitimate succession performed through
/// instance B (adopt, release, bob claims generation 2), instance
/// A's generation-1 token is fenced at A's own confirmation and
/// renewal points and at the journal prepare point.
#[tokio::test]
async fn stale_token_fenced_across_hosted_instances() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    let alice_token = first.token().expect("alice token");

    // Legit succession driven entirely through instance B.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("alice adopts through instance B");
    assert_eq!(adopted.generation, 1);
    service_b
        .release(
            &alice,
            &scope(),
            "HDB-1",
            &adopted.token().expect("adopted token"),
        )
        .await
        .expect("alice releases through instance B");
    let second = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_110, None, None)
        .await
        .expect("bob succeeds through instance B");
    assert_eq!(second.generation, 2);
    let bob_token = second.token().expect("bob token");

    // Instance A's stale registry must never authorize anything.
    let error = service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_120, None)
        .await
        .expect_err("superseded token must not confirm through instance A");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );
    let error = service_a
        .renew(&alice, &scope(), "HDB-1", &alice_token, 3_600, 1_120)
        .await
        .expect_err("superseded token must not renew through instance A");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
                | HostedClaimError::Claim(ClaimError::Expired { .. })
        ),
        "{error:?}"
    );
    let fenced = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-stale-cross",
                &alice_subject,
                1,
                b"stale-payload",
            ),
            None,
        )
        .await
        .expect_err("journal fences the superseded generation");
    assert!(
        matches!(
            fenced,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "{fenced:?}"
    );

    service_b
        .assert_confirmation(&scope(), "HDB-1", &bob_token, 1_120, None)
        .await
        .expect("successor token confirms through instance B");
}

/// AC4+AC3 (hosted): harness A crashes with an indeterminate
/// operation. A fresh instance B sees the operation unresolved at
/// any clock time, adopts it by identity (re-prepare replays the one
/// stored record; a different payload is refused), reconciles the
/// observed effect exactly once, and the same principal then
/// reclaims the same journal generation.
#[tokio::test]
async fn hosted_recovery_adopts_operation_without_duplicating_effects() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let alice_subject = claim_principal(&alice).expect("alice principal").subject;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through instance A");
    let alice_token = first.token().expect("alice token");
    let prepared = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"recover-payload-op",
            ),
            None,
        )
        .await
        .expect("alice prepares the operation");
    assert_eq!(prepared.state, OperationState::Prepared);
    store
        .mark_indeterminate("op-recover", &alice_subject, 1, "crash window")
        .await
        .expect("crash leaves the operation indeterminate");

    // Instance B: the incompatible writer is quarantined at any clock.
    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_000_000, None, None)
        .await
        .expect_err("live indeterminate operation blocks instance B forever");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );
    // Even the holder's fresh instance cannot claim past it; recovery
    // adopts the operation at the journal, it does not re-claim over it.
    let error = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000_000, None, None)
        .await
        .expect_err("holder recovery also stops at the live operation");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::Quarantined { .. })
        ),
        "{error:?}"
    );

    // Adoption: exactly one unresolved record, replayed by identity.
    let unresolved = store
        .unresolved(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("list unresolved");
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].idempotency_key, "op-recover");
    assert_eq!(unresolved[0].state, OperationState::Indeterminate);
    let replayed = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"recover-payload-op",
            ),
            None,
        )
        .await
        .expect("re-prepare adopts the stored record");
    assert_eq!(replayed, unresolved[0]);
    let mismatched = store
        .prepare_and_enqueue_audit(
            prepare(
                "HDB-1",
                "op-recover",
                &alice_subject,
                1,
                b"different-payload",
            ),
            None,
        )
        .await
        .expect_err("a different payload under the same identity is refused");
    assert!(
        matches!(mismatched, OpStoreError::PayloadMismatch { .. }),
        "{mismatched:?}"
    );
    let still_one = store
        .unresolved(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("list unresolved again");
    assert_eq!(still_one.len(), 1, "adoption duplicated no operation");

    // Reconcile the observed effect once; replaying the confirm is a no-op.
    let reconciled = store
        .reconcile(
            "op-recover",
            ObservedOutcome::Present {
                confirmed_commit: "commit-rec".to_string(),
                confirmed_ref_value: "ref-rec".to_string(),
            },
        )
        .await
        .expect("effect present");
    assert_eq!(reconciled.state, OperationState::Confirmed);
    let replayed_confirm = store
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: "op-recover".to_string(),
                writer_id: alice_subject.clone(),
                generation: 1,
                confirmed_commit: "commit-rec".to_string(),
                confirmed_ref_value: "ref-rec".to_string(),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect("identical confirm replays without a second effect");
    assert_eq!(replayed_confirm, reconciled);
    let head = store
        .confirmed_head(&source_hrn().canonical(), &claim_ref("HDB-1"))
        .await
        .expect("confirmed head")
        .expect("head recorded once");
    assert_eq!(head, "ref-rec");
    let different_confirm = store
        .confirm_and_enqueue_audit(
            ConfirmOperation {
                idempotency_key: "op-recover".to_string(),
                writer_id: alice_subject.clone(),
                generation: 1,
                confirmed_commit: "commit-other".to_string(),
                confirmed_ref_value: "ref-other".to_string(),
                expected_old_ref_value: None,
            },
            None,
        )
        .await
        .expect_err("a different confirm after reconciliation is refused");
    assert!(
        matches!(different_confirm, OpStoreError::InvalidTransition { .. }),
        "{different_confirm:?}"
    );

    // Same principal reclaims the same journal generation through B;
    // instance A's original token remains the adopted one.
    let adopted = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 2_000, None, None)
        .await
        .expect("alice reclaims after reconciliation");
    assert_eq!(adopted.generation, 1, "recovery resumes generation 1");
    service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 2_010, None)
        .await
        .expect("pre-crash token is the adopted token");
}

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

/// AC1 (hosted, sequential steal through a stale registry key):
/// bob claims generation 1 through B and releases it there, adopts
/// generation 1 through A (A keeps a bob generation-1 registry key),
/// alice succeeds generation 2 through B with a live lease, and
/// bob's re-claim through A must be Contended. A stale registry key
/// must never bypass the unknown-expiry guard for alice's lease.
#[tokio::test]
async fn stale_registry_key_cannot_steal_successor_lease() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("bob claims via B");
    assert_eq!(first.generation, 1);
    service_b
        .release(&bob, &scope(), "HDB-1", &first.token().expect("bob token"))
        .await
        .expect("bob releases via B");

    // Bob adopts generation 1 through A: registry_A gains the stale key.
    let adopted = service_a
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_100, None, None)
        .await
        .expect("bob adopts via A");
    assert_eq!(adopted.generation, 1);

    // Alice succeeds generation 2 through B, live lease.
    let second = service_b
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_110, None, None)
        .await
        .expect("alice succeeds via B");
    assert_eq!(second.generation, 2);
    let alice_token = second.token().expect("alice token");
    assert!(second.lease_expires_at_unix > 1_120, "alice lease is live");

    let reclaim = service_a
        .claim(&bob, &scope(), "HDB-1", 3_600, 1_120, None, None)
        .await;
    assert!(
        matches!(
            reclaim,
            Err(HostedClaimError::Claim(ClaimError::Contended { .. }))
        ),
        "bob must be contended by alice's live gen2 lease, got {reclaim:?}"
    );

    service_b
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 1_130, None)
        .await
        .expect("alice token still confirms");
}

/// AC1/AC3 (hosted, crash): with the lease expiry durable in the
/// journal, a fresh instance (empty registry, as after a holder
/// crash) both honours a renewal the holder made elsewhere and
/// succeeds once that durable expiry has passed. Before durable
/// expiry this wedged forever: unknown expiry denied every
/// different holder at any clock.
#[tokio::test]
async fn durable_expiry_and_renewal_survive_holder_crash() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service_a = hosted_service(store.clone());
    let service_b = hosted_service(store.clone());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;

    let first = service_a
        .claim(&alice, &scope(), "HDB-1", 3_600, 1_000, None, None)
        .await
        .expect("alice claims through A");
    let alice_token = first.token().expect("alice token");
    // Renewal through A extends the lease to 2000 + 3600 = 5600.
    service_a
        .renew(&alice, &scope(), "HDB-1", &alice_token, 3_600, 2_000)
        .await
        .expect("alice renews through A");

    // Past the original expiry (4600) but inside the renewal: the
    // fresh instance B must still contend.
    let error = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 5_000, None, None)
        .await
        .expect_err("renewed durable expiry still blocks a fresh instance");
    assert!(
        matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
        "{error:?}"
    );

    // After the durable expiry passes, succession works from B.
    let second = service_b
        .claim(&bob, &scope(), "HDB-1", 3_600, 5_700, None, None)
        .await
        .expect("bob succeeds after the durable expiry passes");
    assert_eq!(second.generation, 2);

    let error = service_a
        .assert_confirmation(&scope(), "HDB-1", &alice_token, 5_800, None)
        .await
        .expect_err("crashed holder token is fenced after succession");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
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
                .args(["--exact", "hosted_claim_helper_process", "--nocapture"])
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
