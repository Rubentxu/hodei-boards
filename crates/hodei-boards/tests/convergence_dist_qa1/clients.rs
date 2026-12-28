//! Hosted-claim simulated clients: twenty winning claims
//! (with lost-response recovery by operation key when the
//! pass injects that fault), thirty typed-contention rival
//! probes, confirmations, restart over the durable journal
//! and renewal checks. No second live reservation per scope
//! is ever expected.

use super::*;

fn operation_key(project: usize, task_id: &str) -> String {
    format!("hdb98-p{project}-{task_id}-op")
}

fn draft_for(project: usize, task_id: &str) -> Vec<u8> {
    format!("draft-p{project}-{task_id}").into_bytes()
}

/// One winning claim journey for a scope. With `lose_responses`
/// the successful outcome is discarded client-side (the journal
/// already committed) and the result is recovered by key, which
/// must adopt the existing operation instead of minting another.
async fn winning_claim(
    service: std::sync::Arc<HostedClaimService>,
    spec_index: usize,
    token: &'static str,
    task_id: &'static str,
    lose_responses: bool,
) -> (usize, String, String, u64, f64, bool) {
    let spec = &PROJECTS[spec_index];
    let started = Instant::now();
    let context = context_for(token).await;
    let scope = scope_for(spec);
    let key = operation_key(spec_index, task_id);
    let draft = draft_for(spec_index, task_id);
    let (subject, generation, recovered) = if lose_responses {
        let lost = service
            .claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                0,
                TTL,
                PROVISIONAL_TTL,
                NOW,
                None,
                None,
            )
            .await
            .expect("winning claim commits before its response is lost");
        drop(lost); // The response is lost in transit to the client.
        match service
            .recover_claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                TTL,
                PROVISIONAL_TTL,
                NOW,
            )
            .await
            .expect("lost response recovers by operation key")
        {
            NextClaimOperationOutcome::Claimed {
                record,
                recovered_existing,
                draft: recovered_draft,
                ..
            } => {
                assert!(recovered_existing, "recovery must adopt, not re-emit");
                assert_eq!(recovered_draft, draft);
                (
                    record.holder_subject.clone().expect("holder"),
                    record.generation,
                    true,
                )
            }
            other => panic!("expected recovered claim, got {other:?}"),
        }
    } else {
        match service
            .claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                0,
                TTL,
                PROVISIONAL_TTL,
                NOW,
                None,
                None,
            )
            .await
            .expect("winning claim")
        {
            ClaimOperationOutcome::Claimed { record, operation } => {
                assert_eq!(operation.state, OperationState::Prepared);
                (
                    record.holder_subject.clone().expect("holder"),
                    record.generation,
                    false,
                )
            }
            other => panic!("expected claimed outcome, got {other:?}"),
        }
    };
    (
        spec_index,
        task_id.to_string(),
        subject,
        generation,
        started.elapsed().as_secs_f64() * 1000.0,
        recovered,
    )
}

/// Result of the hosted-claim journey of one pass.
pub(super) struct ClaimJourney {
    pub(super) claim_lines: Vec<String>,
    pub(super) receipt_lines: Vec<String>,
    pub(super) latencies_ms: Vec<f64>,
    pub(super) winners: usize,
    pub(super) contended: usize,
    pub(super) recoveries: usize,
    pub(super) winners_dur: Duration,
    pub(super) confirms_dur: Duration,
    pub(super) rivals_dur: Duration,
    pub(super) restart_dur: Duration,
}

/// Runs the fifty simulated clients against two independent
/// service instances over one durable journal, confirms the
/// winners, probes contention with thirty rival clients, then
/// restarts (drops and reopens the store file) and verifies that
/// every scope still has exactly its winner at generation 1,
/// renewable after reconnection, with no cross-scope leakage.
pub(super) async fn run_claim_journey(
    store_path: &Path,
    lose_responses: bool,
    auth: std::sync::Arc<HostedAuthorizer>,
) -> ClaimJourney {
    let store: std::sync::Arc<dyn OperationStore> =
        std::sync::Arc::new(SqliteOperationStore::open_local(store_path).expect("open journal"));
    // Two independent service instances (two sessions) sharing
    // one durable journal, like two machines on one provider.
    let service_a = std::sync::Arc::new(HostedClaimService::new(store.clone(), auth.clone()));
    let service_b = std::sync::Arc::new(HostedClaimService::new(store.clone(), auth.clone()));

    let mut latencies_ms: Vec<f64> = Vec::new();
    let mut recoveries = 0usize;

    // Phase 1: twenty winning simulated clients, concurrent.
    let phase_started = Instant::now();
    let mut handles = Vec::new();
    for spec in &PROJECTS {
        for task_id in TASKS {
            let service = if (spec.index + task_number(task_id)) % 2 == 0 {
                service_a.clone()
            } else {
                service_b.clone()
            };
            handles.push(tokio::spawn(winning_claim(
                service,
                spec.index,
                spec.primary_token,
                task_id,
                lose_responses,
            )));
        }
    }
    let mut winners: Vec<(usize, String, String)> = Vec::new();
    for handle in handles {
        let (project, task_id, subject, generation, latency, recovered) =
            handle.await.expect("winner task");
        assert_eq!(generation, 1, "first generation for p{project} {task_id}");
        latencies_ms.push(latency);
        if recovered {
            recoveries += 1;
        }
        winners.push((project, task_id, subject));
    }
    assert_eq!(winners.len(), 20, "one winner per scope");
    let winners_dur = phase_started.elapsed();

    // Confirmations: one journaled receipt per winner.
    let phase_started = Instant::now();
    let mut receipt_lines = Vec::new();
    let mut handles = Vec::new();
    for (project, task_id, _subject) in &winners {
        let service = if project % 2 == 0 {
            service_a.clone()
        } else {
            service_b.clone()
        };
        let project = *project;
        let task_id = task_id.clone();
        handles.push(tokio::spawn(async move {
            let spec = &PROJECTS[project];
            let context = context_for(spec.primary_token).await;
            let scope = scope_for(spec);
            let key = operation_key(project, &task_id);
            let operation = service
                .confirm_claim_operation(
                    &context,
                    &scope,
                    &task_id,
                    &key,
                    &format!("commit-p{project}-{task_id}"),
                    &format!("ref-p{project}-{task_id}"),
                    CONFIRM_AT,
                )
                .await
                .expect("winner confirms");
            assert_eq!(operation.state, OperationState::Confirmed);
            format!(
                "receipt|p{project}|{task_id}|key={key}|gen={}|state=Confirmed|commit={}",
                operation.generation,
                operation.confirmed_commit.as_deref().unwrap_or_default()
            )
        }));
    }
    for handle in handles {
        receipt_lines.push(handle.await.expect("confirm task"));
    }
    receipt_lines.sort();
    let confirms_dur = phase_started.elapsed();

    // Phase 2: thirty rival simulated clients (one per scope,
    // plus a second probe on the first ten scopes). Every probe
    // must lose with typed contention: zero double live claims.
    let phase_started = Instant::now();
    let mut rival_jobs: Vec<(usize, &'static str)> = Vec::new();
    for spec in &PROJECTS {
        for task_id in TASKS {
            rival_jobs.push((spec.index, task_id));
        }
    }
    let mut probes: Vec<(usize, &'static str, usize)> = Vec::new();
    for (index, (project, task_id)) in rival_jobs.iter().enumerate() {
        probes.push((*project, task_id, index));
    }
    for (project, task_id) in rival_jobs.iter().take(10).copied() {
        probes.push((project, task_id, 100 + project));
    }
    assert_eq!(probes.len(), 30, "thirty rival probes");
    let mut handles = Vec::new();
    for (project, task_id, probe_index) in probes {
        let service = if probe_index % 2 == 0 {
            service_a.clone()
        } else {
            service_b.clone()
        };
        handles.push(tokio::spawn(async move {
            let spec = &PROJECTS[project];
            let started = Instant::now();
            let context = context_for(spec.rival_token).await;
            let scope = scope_for(spec);
            let key = format!("hdb98-rival-{probe_index}-p{project}-{task_id}-op");
            let outcome = service
                .claim_operation(
                    &context,
                    &scope,
                    task_id,
                    &key,
                    &draft_for(project, task_id),
                    0,
                    TTL,
                    PROVISIONAL_TTL,
                    CONFIRM_AT,
                    None,
                    None,
                )
                .await;
            match outcome {
                Err(HostedClaimError::Claim(ClaimError::Contended { .. })) => {
                    started.elapsed().as_secs_f64() * 1000.0
                }
                other => panic!("rival probe must contend typed, got {other:?}"),
            }
        }));
    }
    let mut contended = 0usize;
    for handle in handles {
        latencies_ms.push(handle.await.expect("rival task"));
        contended += 1;
    }
    assert_eq!(contended, 30, "every rival probe contends");
    let rivals_dur = phase_started.elapsed();

    // Restart: drop both sessions and the store, reopen the same
    // durable file, reconnect with a fresh service instance.
    let phase_started = Instant::now();
    drop(service_a);
    drop(service_b);
    drop(store);
    let reopened: std::sync::Arc<dyn OperationStore> =
        std::sync::Arc::new(SqliteOperationStore::open_local(store_path).expect("reopen journal"));
    let service = HostedClaimService::new(reopened, auth);

    let mut claim_lines = Vec::new();
    let mut subjects: BTreeMap<(usize, String), String> = BTreeMap::new();
    for (project, task_id, subject) in &winners {
        subjects.insert((*project, task_id.clone()), subject.clone());
    }
    for spec in &PROJECTS {
        let context = context_for(spec.primary_token).await;
        let expected_subject = claim_principal(&context)
            .expect("primary principal")
            .subject;
        let scope = scope_for(spec);
        for task_id in TASKS {
            let record = service
                .current_record(&scope, task_id, RENEW_AT)
                .await
                .expect("record after restart")
                .unwrap_or_else(|| panic!("loss after restart: p{} {task_id}", spec.index));
            assert_eq!(
                record.holder_subject.as_deref(),
                Some(expected_subject.as_str()),
                "cross-scope leakage at p{} {task_id}",
                spec.index
            );
            assert_eq!(
                subjects
                    .get(&(spec.index, task_id.to_string()))
                    .map(String::as_str),
                Some(expected_subject.as_str())
            );
            assert_eq!(record.generation, 1);
            assert_eq!(record.provider, "hosted-sql");
            assert_eq!(record.unresolved_operations, 0, "quarantine after restart");
            let token = record.token().expect("winner token survives restart");
            let renewed = service
                .renew(&context, &scope, task_id, &token, TTL, RENEW_AT)
                .await
                .expect("renew after reconnection");
            assert_eq!(renewed.generation, 1);
            assert_eq!(renewed.lease_expires_at_unix, RENEW_AT + TTL);
            claim_lines.push(format!(
                "claim|p{}|{}|holder={}|gen={}|exp={}|provider={}",
                spec.index,
                task_id,
                renewed.holder_subject.as_deref().unwrap_or_default(),
                renewed.generation,
                renewed.lease_expires_at_unix,
                renewed.provider
            ));
        }
        // Post-restart rival still contends: no second live claim
        // appears across the restart boundary.
        let rival = context_for(spec.rival_token).await;
        let error = service
            .claim(&rival, &scope, "TASK-1", TTL, RENEW_AT, None, None)
            .await
            .expect_err("rival contends after restart");
        assert!(
            matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
            "post-restart rival: {error:?}"
        );
    }

    // Homonym cross-checks: a foreign-tenant principal is refused
    // without holder facts, and a token minted in one homonymous
    // project never confirms in the other.
    let foreign = context_for("alice").await;
    let globex_scope = scope_for(&PROJECTS[2]);
    let error = service
        .claim(&foreign, &globex_scope, "TASK-1", TTL, RENEW_AT, None, None)
        .await
        .expect_err("foreign tenant must not claim");
    assert!(matches!(error, HostedClaimError::NotFound), "{error:?}");

    let first_scope = scope_for(&PROJECTS[0]);
    let first_record = service
        .current_record(&first_scope, "TASK-1", RENEW_AT)
        .await
        .expect("first record")
        .expect("first scope held");
    let first_token = first_record.token().expect("first token");
    let sibling_scope = scope_for(&PROJECTS[1]);
    let error = service
        .assert_confirmation(&sibling_scope, "TASK-1", &first_token, RENEW_AT, None)
        .await
        .expect_err("cross-project token must not confirm");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. } | ClaimError::WrongHolder)
        ),
        "cross-project confirmation: {error:?}"
    );

    claim_lines.sort();
    ClaimJourney {
        claim_lines,
        receipt_lines,
        latencies_ms,
        winners: 20,
        contended,
        recoveries,
        winners_dur,
        confirms_dur,
        rivals_dur,
        restart_dur: phase_started.elapsed(),
    }
}
