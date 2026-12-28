//! Fault-injection orchestration: one full pass under
//! measurement (fault-free base, or with Git hooks omitted
//! and lost claim responses recovered by key) and the
//! single ignored convergence test comparing every fault
//! pass fingerprint against the base pass.

use super::clients::run_claim_journey;
use super::metrics::*;
use super::topology::*;
use super::*;

/// Runs one complete pass: Git repositories and worktrees with
/// real processes, two independent inspect process sessions, and
/// the hosted-claim journey with restart, under measurement.
async fn run_pass(guard: &TempGuard, omit_hooks: bool, lose_responses: bool) -> PassReport {
    let base = &guard.path;
    let started = Instant::now();
    let cpu_at_start = cpu_seconds();
    let (rss_start_kb, _) = memory_kib();

    let prepare_started = Instant::now();
    let mut repos = Vec::new();
    for spec in &PROJECTS {
        let repo = base.join(format!("repo-p{}", spec.index));
        make_project_repo(&repo, spec, omit_hooks);
        repos.push(repo);
    }
    let worktrees = prepare_worktrees(base, &repos);
    let worktree_lines = worktree_fingerprint(&worktrees);
    let prepare_dur = prepare_started.elapsed();

    let process_started = Instant::now();
    let process_session_lines = run_inspect_process_sessions(&worktrees);
    let process_dur = process_started.elapsed();

    let store_path = base.join("journal/hdb98.db");
    let claims_started = Instant::now();
    let journey = run_claim_journey(&store_path, lose_responses, authorizer()).await;
    let claims_dur = claims_started.elapsed();

    let cpu_used = (cpu_seconds() - cpu_at_start).max(0.0);
    let (rss_end_kb, rss_peak_kb) = memory_kib();
    PassReport {
        claim_lines: journey.claim_lines,
        receipt_lines: journey.receipt_lines,
        worktree_lines,
        process_session_lines,
        latencies_ms: journey.latencies_ms,
        simulated_clients: journey.winners + journey.contended,
        winners: journey.winners,
        contended: journey.contended,
        recoveries: journey.recoveries,
        wall: started.elapsed(),
        prepare: prepare_dur,
        process_sessions: process_dur,
        claims: claims_dur,
        claims_winners: journey.winners_dur,
        claims_confirms: journey.confirms_dur,
        claims_rivals: journey.rivals_dur,
        claims_restart: journey.restart_dur,
        cpu_seconds: cpu_used,
        rss_start_kb,
        rss_end_kb,
        rss_peak_kb,
    }
}

// The HDB-98 real-agent probe (process exit plus a marker
// file) was removed in HDB-109: marker files never accredit
// an agent journey. The separated real-agent phase lives in
// `convergence_real_agents.rs`, where two harness sessions
// must reserve, register verified evidence and recover each
// other's work with contrasted receipts.

/// Number of fault-pass repetitions in the full tier
/// (`HDB109_FULL_REPEATS`, default 3, clamped to 1..=10;
/// unparsable values fall back to the default).
fn fault_repeats() -> usize {
    std::env::var("HDB109_FULL_REPEATS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 10)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "HDB-109 full scheduled scenario (20 worktrees/50 clients, base + repeated fault passes): opt-in tier for scheduled runs and coordination changes; run with --ignored (see file header)"]
async fn dist_qa1_convergence_base_and_fault_passes_match() {
    let repeats = fault_repeats();

    let base_guard = TempGuard::new("base");
    let base = run_pass(&base_guard, false, false).await;
    print_pass_metrics("base", &base);
    assert_pass_invariants("base", &base);
    assert_eq!(base.recoveries, 0, "base pass loses no response");

    // AC3 across repetitions: every fault pass (omitted hooks,
    // lost claim responses recovered by key) must reproduce
    // the base fingerprints exactly. Per-phase durations and
    // latencies are collected across repeats for p95-under-
    // failure comparison; repetition never weakens the
    // fingerprint equality gate.
    let mut fault_reports: Vec<PassReport> = Vec::new();
    for repeat in 1..=repeats {
        let label = format!("fault{repeat}");
        let fault_guard = TempGuard::new(&label);
        let fault = run_pass(&fault_guard, true, true).await;
        print_pass_metrics(&label, &fault);
        assert_pass_invariants(&label, &fault);
        assert_eq!(
            fault.recoveries, 20,
            "{label}: fault pass recovers every lost response by key"
        );
        assert_eq!(
            base.claim_lines, fault.claim_lines,
            "{label}: claim fingerprints diverge under faults"
        );
        assert_eq!(
            base.receipt_lines, fault.receipt_lines,
            "{label}: receipts diverge under faults"
        );
        assert_eq!(
            base.worktree_lines, fault.worktree_lines,
            "{label}: worktree fingerprints diverge under omitted hooks"
        );
        fault_reports.push(fault);
    }

    // Per-phase p95 across fault repetitions, plus pooled
    // client-latency comparison against the single base pass.
    let phase_ms = |select: &dyn Fn(&PassReport) -> Duration| -> Vec<f64> {
        fault_reports
            .iter()
            .map(|report| duration_ms(select(report)))
            .collect()
    };
    let phases: [(&str, Vec<f64>); 8] = [
        ("prepare", phase_ms(&|report| report.prepare)),
        (
            "process_sessions",
            phase_ms(&|report| report.process_sessions),
        ),
        ("claims", phase_ms(&|report| report.claims)),
        ("claims_winners", phase_ms(&|report| report.claims_winners)),
        (
            "claims_confirms",
            phase_ms(&|report| report.claims_confirms),
        ),
        ("claims_rivals", phase_ms(&|report| report.claims_rivals)),
        ("claims_restart", phase_ms(&|report| report.claims_restart)),
        ("wall", phase_ms(&|report| report.wall)),
    ];
    for (phase, samples) in &phases {
        let p95 = percentile_ms(samples, 95.0);
        println!(
            "HDB109_PHASE_P95 phase={phase} repeats={repeats} p95_ms={p95:.3} max_ms={:.3}",
            samples.iter().copied().fold(0.0_f64, f64::max)
        );
        // Anti-hang sanity only: percentiles are
        // machine-dependent evidence, never a tight gate.
        assert!(p95 < 120_000.0, "phase {phase} p95 sanity bound");
        assert!(
            samples.iter().all(|sample| sample.is_finite()),
            "phase {phase} samples must be finite"
        );
    }
    let mut pooled_fault_latencies: Vec<f64> = Vec::new();
    for report in &fault_reports {
        pooled_fault_latencies.extend(report.latencies_ms.iter().copied());
    }
    println!(
        "HDB109_COMPARE_REPEATS repeats={repeats} claims_equal=true receipts_equal=true worktrees_equal=true base_p50_ms={:.3} fault_pooled_p50_ms={:.3} base_p95_ms={:.3} fault_pooled_p95_ms={:.3} base_wall_s={:.3} fault_wall_p95_s={:.3}",
        percentile_ms(&base.latencies_ms, 50.0),
        percentile_ms(&pooled_fault_latencies, 50.0),
        percentile_ms(&base.latencies_ms, 95.0),
        percentile_ms(&pooled_fault_latencies, 95.0),
        base.wall.as_secs_f64(),
        percentile_ms(&phases[7].1, 95.0) / 1000.0
    );
    assert!(percentile_ms(&pooled_fault_latencies, 95.0) < 120_000.0);

    // AC2 simulated clients, reported separately from any
    // real-agent phase (which lives in
    // `convergence_real_agents.rs` and is NOT_RUN there
    // without a harness; this tier never claims it).
    println!(
        "HDB98_CR2_SIMULATED clients=50 winners=20 contended=30 (base and {repeats} fault passes)"
    );
    println!(
        "HDB109_RESULT tier=full ac1=PASS ac2_simulated=PASS ac3=PASS repeats={repeats} real_agents=separate-tier-NOT_RUN-without-harness"
    );
}
