//! Plain-text presentation (HDB-192): the dossier, its
//! operational-cost projection and the transfer/resume
//! outcomes rendered from the already-built views. This
//! module adds no fact the versioned views do not carry.

use hodei_boards_core::{DossierView, TransferBriefing, TransferResume};

/// Plain-text form of a dossier: the three planes with their
/// sources, then criteria gaps, chronology, interventions,
/// controls and handoff. The evidence plane reuses the shared
/// AG-03 plain renderer verbatim; nothing is summarized again.
#[must_use]
pub fn render_plain(view: &DossierView) -> String {
    let mut out = format!("Dossier for {} (read-only projection)\n", view.task_id);
    let native = &view.native;
    out.push_str(&format!(
        "Native (source {}/{}/{} file-revision {}):\n  [{}] {} link {}\n",
        native.source.account,
        native.source.source_id,
        native.source.project_id.as_deref().unwrap_or("-"),
        native.source.file_revision.as_deref().unwrap_or("unknown"),
        native.status,
        native.title,
        native.deep_link
    ));
    for criterion in &native.criteria {
        out.push_str(&format!(
            "  criterion #{} [{}] {}{}\n",
            criterion.index,
            criterion.hash,
            criterion.text,
            if criterion.checked { " (checked)" } else { "" }
        ));
    }
    out.push_str("Observed execution/coordination:\n");
    if view.observed.executions.is_empty() {
        out.push_str(&format!(
            "  executions: none observed (journal {})\n",
            if view.observed.executions_known {
                "readable"
            } else {
                "unknown"
            }
        ));
    }
    for execution in &view.observed.executions {
        out.push_str(&format!(
            "  request {} route={} phase={} attempts={}/{}\n",
            execution.request_id,
            execution.route,
            execution.phase,
            execution.delivery_attempts,
            execution.max_deliveries
        ));
        for receipt in &execution.receipts {
            out.push_str(&format!(
                "    receipt {} seq={} {}/{} result={} run={}\n",
                receipt.receipt_id,
                receipt.sequence,
                receipt.kind,
                receipt.verdict,
                receipt.result.as_deref().unwrap_or("-"),
                receipt.run_id.as_deref().unwrap_or("-")
            ));
        }
    }
    match &view.observed.claim {
        Some(claim) => out.push_str(&format!(
            "  claim: holder={} provider={} generation={} lease={} (expires {}) unresolved={}\n",
            claim.holder_subject.as_deref().unwrap_or("-"),
            claim.provider,
            claim.generation,
            claim.lease_state,
            claim.lease_expires_at_unix,
            claim.unresolved_operations
        )),
        None => out.push_str(&format!(
            "  claim: none observed (store {})\n",
            if view.observed.claim_known {
                "readable"
            } else {
                "unknown"
            }
        )),
    }
    for question in &view.observed.questions {
        out.push_str(&format!(
            "  question #{} {} decision={}\n",
            question.index,
            if question.answered {
                "answered"
            } else {
                "open"
            },
            question.decision_id.as_deref().unwrap_or("-")
        ));
    }
    for decision in &view.observed.decisions {
        out.push_str(&format!(
            "  decision {} [{}] {}\n",
            decision.id, decision.status, decision.title
        ));
    }
    if view.observed.external_findings.is_empty() {
        out.push_str(&format!(
            "  external findings: none referenced (document {})\n",
            if view.coverage.external_findings_status == "unknown" {
                "unknown"
            } else {
                "readable"
            }
        ));
    }
    for finding in &view.observed.external_findings {
        let anchor = format!(
            "{}{} symbol={} hash={}",
            finding.anchor_file.as_deref().unwrap_or("-"),
            finding
                .anchor_line
                .map(|line| format!(":{line}"))
                .unwrap_or_default(),
            finding.anchor_symbol.as_deref().unwrap_or("-"),
            finding.anchor_hash.as_deref().unwrap_or("-")
        );
        out.push_str(&format!(
            "  finding {} producer={} anchor={} status={} resolution={} resolves-to={}\n",
            finding.finding_id,
            finding.producer,
            anchor,
            finding.status,
            finding.resolution,
            finding.resolves_to.as_deref().unwrap_or("-")
        ));
    }
    out.push_str("Evidence/acceptance:\n");
    out.push_str(&hodei_boards_backlog::evidence::render_report_plain(
        &view.evidence,
    ));
    out.push('\n');
    for group in view
        .evidence
        .criteria
        .iter()
        .chain(view.evidence.historical.iter())
    {
        for support in &group.supports {
            let record = &support.record;
            if let Some(receipt_id) = &record.receipt_id {
                out.push_str(&format!(
                    "  run-receipt {} command={} exit={} result={} termination={} durationMs={} codeRevision={} outputDigest={}\n",
                    receipt_id,
                    record.command.as_deref().unwrap_or("-"),
                    record
                        .exit_code
                        .map_or_else(|| "-".to_string(), |code| code.to_string()),
                    record
                        .result
                        .map_or("-", hodei_boards_core::ExecutionResult::as_str),
                    record
                        .termination
                        .map_or("-", hodei_boards_core::RunTermination::as_str),
                    record
                        .duration_ms
                        .map_or_else(|| "-".to_string(), |duration| duration.to_string()),
                    record.code_revision.as_deref().unwrap_or("-"),
                    record.output_digest.as_deref().unwrap_or("-")
                ));
            }
        }
    }
    out.push_str("Criteria:\n");
    for criterion in &view.criteria {
        let candidate = match (&criterion.execution_candidate, &criterion.support_candidate) {
            (Some(execution), _) => format!(
                "execution-result {} run={}",
                execution.receipt_id.as_deref().unwrap_or("-"),
                execution.run_id.as_deref().unwrap_or("-")
            ),
            (None, Some(support)) => format!(
                "evidence-support {} ({})",
                support.record_id.as_deref().unwrap_or("-"),
                support.derived_state.as_deref().unwrap_or("-")
            ),
            (None, None) => "none".to_string(),
        };
        out.push_str(&format!(
            "  [{}] {} candidate={} fulfilled={}\n",
            criterion.criterion_hash,
            if criterion.historical {
                "historical"
            } else {
                "current"
            },
            candidate,
            criterion.fulfilled_by_verified_support
        ));
        for gap in &criterion.gaps {
            out.push_str(&format!(
                "    gap {} ({}): {}{}\n",
                gap.code,
                gap.reference_id,
                gap.explanation,
                gap.next_check
                    .as_ref()
                    .map(|next| format!(" next: {next}"))
                    .unwrap_or_default()
            ));
        }
        for decision in &criterion.review_decisions {
            out.push_str(&format!(
                "    review {} {} producer={} verdict={} confirmation={}\n",
                decision.kind,
                decision.record_id,
                decision.producer,
                decision.verdict.as_deref().unwrap_or("-"),
                decision.confirmation.as_deref().unwrap_or("-")
            ));
        }
    }
    out.push_str("Chronology:\n");
    for entry in &view.chronology {
        out.push_str(&format!(
            "  {} {} [{}] rev={} {}\n",
            entry
                .at_unix
                .map(|at| at.to_string())
                .unwrap_or_else(|| entry.at_label.clone().unwrap_or_else(|| "-".to_string())),
            entry.kind,
            entry.source,
            entry.revision.as_deref().unwrap_or("-"),
            entry.summary
        ));
    }
    out.push_str("Interventions:\n");
    if view.interventions.is_empty() {
        out.push_str("  none\n");
    }
    for intervention in &view.interventions {
        out.push_str(&format!(
            "  [{}] {} cause={} next={} flow={}\n",
            intervention.kind,
            intervention.id,
            intervention.cause,
            intervention.next_action,
            intervention.resolution_flow
        ));
    }
    out.push_str("Controls:\n");
    for entry in &view.controls {
        out.push_str(&format!(
            "  {} available={} state={} reason={}{}\n",
            entry.id,
            entry.available,
            entry.state,
            entry.reason,
            entry
                .next_action
                .as_ref()
                .map(|next| format!(" next: {next}"))
                .unwrap_or_default()
        ));
    }
    out.push_str("Handoff:\n");
    out.push_str(&format!(
        "  checkpoint={} candidates={:?} fulfilling={:?} pending={:?} unknown={:?} reconcile-first={} creates-reservation={} reexecutes={}\n",
        view.handoff
            .capsule
            .as_ref()
            .map(|capsule| capsule.capsule_id.clone())
            .unwrap_or_else(|| "-".to_string()),
        view.handoff.candidate_receipt_ids,
        view.handoff.fulfilling_record_ids,
        view.handoff.pending_request_ids,
        view.handoff.unknown_result_request_ids,
        view.handoff.reconcile_before_successor,
        view.handoff.creates_reservation,
        view.handoff.reexecutes_work
    ));
    if let Some(next) = &view.handoff.next_check {
        out.push_str(&format!("  next-check: {next}\n"));
    }
    out.push_str("Operational cost (derived at read time; no cost ledger is created):\n");
    out.push_str(&render_operational_cost_plain(&view.operational_cost));
    out.push_str(&format!(
        "Coverage: capsule={} evidence={} executions={} claims={} decisions={} external-findings={} operational-cost={} withheld={}\n",
        view.coverage.capsule_status,
        view.coverage.evidence_status,
        view.coverage.executions_status,
        view.coverage.claims_status,
        view.coverage.decisions_status,
        view.coverage.external_findings_status,
        view.coverage.operational_cost_status,
        view.coverage.withheld_executions
    ));
    out
}

fn cost_metric_plain(metric: &hodei_boards_core::CostMetric) -> String {
    match metric.seconds {
        Some(seconds) => format!("{seconds}s"),
        None => format!(
            "{} ({})",
            metric.status,
            metric.cause.as_deref().unwrap_or("no cause recorded")
        ),
    }
}

/// Plain-text form of the operational-cost projection
/// (HDB-51): per source, the labeled metrics the source
/// actually recorded; unknown and not-visible values render
/// as their declaration with cause, never as zero.
#[must_use]
pub fn render_operational_cost_plain(cost: &hodei_boards_core::OperationalCost) -> String {
    use hodei_boards_core::CostSum;
    fn sum_plain(sum: &CostSum) -> String {
        format!(
            "{} (included={} excluded={})",
            cost_metric_plain(&sum.metric),
            sum.included,
            sum.excluded
        )
    }
    let mut out = String::new();
    let executions = &cost.executions;
    out.push_str(&format!(
        "  executions [{}]: count={} wall-clock={} waiting={} accumulated-observed={} recorded-duration={}\n",
        executions.status,
        executions
            .execution_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| executions.status.clone()),
        cost_metric_plain(&executions.wall_clock_seconds),
        sum_plain(&executions.waiting_seconds),
        sum_plain(&executions.accumulated_observed_seconds),
        cost_metric_plain(&executions.recorded_duration_seconds)
    ));
    if let Some(cause) = &executions.cause {
        out.push_str(&format!("    executions cause: {cause}\n"));
    }
    for entry in &executions.entries {
        out.push_str(&format!(
            "    request {} attempts={} receipts={} waiting={} observed-execution={} wall-span={} open-age={}\n",
            entry.request_id,
            entry.delivery_attempts,
            entry.receipt_count,
            cost_metric_plain(&entry.waiting_seconds),
            cost_metric_plain(&entry.observed_execution_seconds),
            cost_metric_plain(&entry.wall_span_seconds),
            cost_metric_plain(&entry.open_age_seconds)
        ));
    }
    let evidence = &cost.evidence;
    out.push_str(&format!(
        "  evidence [{}]: supports={} evaluations={} acceptances={} claims={} wall-clock={} accumulated={}\n",
        evidence.status,
        evidence
            .support_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| evidence.status.clone()),
        evidence.evaluation_count.map_or_else(
            || evidence.status.clone(),
            |count| count.to_string()
        ),
        evidence.acceptance_count.map_or_else(
            || evidence.status.clone(),
            |count| count.to_string()
        ),
        evidence
            .claim_count
            .map(|count| count.to_string())
            .unwrap_or_else(|| evidence.status.clone()),
        cost_metric_plain(&evidence.wall_clock_seconds),
        cost_metric_plain(&evidence.accumulated_seconds)
    ));
    if let Some(cause) = &evidence.cause {
        out.push_str(&format!("    evidence cause: {cause}\n"));
    }
    out.push_str(&format!(
        "  operation-journal [{}]: wall-clock={} accumulated={} cause: {}\n",
        cost.operation_journal.status,
        cost_metric_plain(&cost.operation_journal.wall_clock_seconds),
        cost_metric_plain(&cost.operation_journal.accumulated_seconds),
        cost.operation_journal.cause
    ));
    out.push_str(&format!(
        "  work-experience [{}]: held={}",
        cost.work_experience.status,
        cost_metric_plain(&cost.work_experience.held_seconds)
    ));
    if let Some(cause) = &cost.work_experience.cause {
        out.push_str(&format!(" cause: {cause}"));
    }
    out.push_str(&format!(
        "\n  union wall-clock={} creates-cost-ledger={}\n",
        cost_metric_plain(&cost.wall_clock_seconds),
        cost.creates_cost_ledger
    ));
    out
}

/// Plain-text form of a transfer briefing (HDB-88): objective,
/// decisions, open questions, pending work, failed tests,
/// confirmed point and reservation state, in that order. The
/// same facts the versioned JSON carries; nothing is added.
#[must_use]
pub fn render_transfer_plain(briefing: &TransferBriefing) -> String {
    let mut out = format!(
        "Transfer handoff for {} (read-only; reserves and re-executes nothing)\n",
        briefing.task_id
    );
    let objective = &briefing.objective;
    out.push_str(&format!(
        "Objective: [{}] {} link {}\n",
        objective.status, objective.title, objective.deep_link
    ));
    for criterion in &objective.criteria {
        out.push_str(&format!(
            "  criterion #{} [{}] {}{}\n",
            criterion.index,
            criterion.hash,
            criterion.text,
            if criterion.checked { " (checked)" } else { "" }
        ));
    }
    out.push_str("Decisions:\n");
    if briefing.decisions.is_empty() {
        out.push_str("  none linked\n");
    }
    for decision in &briefing.decisions {
        out.push_str(&format!(
            "  decision {} [{}] {} (question {})\n",
            decision.id,
            decision.status,
            decision.title,
            decision
                .source_index
                .map(|index| index.to_string())
                .unwrap_or_else(|| "-".to_string())
        ));
    }
    out.push_str("Open questions:\n");
    if briefing.open_questions.is_empty() {
        out.push_str("  none\n");
    }
    for question in &briefing.open_questions {
        out.push_str(&format!(
            "  question #{} asked {} decision={}\n",
            question.index,
            question.created_date,
            question.decision_id.as_deref().unwrap_or("-")
        ));
    }
    out.push_str("Pending:\n");
    if briefing.pending_interventions.is_empty() && briefing.unfulfilled_criteria.is_empty() {
        out.push_str("  none\n");
    }
    for intervention in &briefing.pending_interventions {
        out.push_str(&format!(
            "  [{}] {} cause={} next={}\n",
            intervention.kind, intervention.id, intervention.cause, intervention.next_action
        ));
    }
    for criterion in &briefing.unfulfilled_criteria {
        out.push_str(&format!(
            "  unfulfilled {} {} gaps={}\n",
            criterion.criterion_hash,
            criterion.criterion_text,
            criterion
                .gaps
                .iter()
                .map(|gap| gap.code.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(next) = &briefing.next_check {
        out.push_str(&format!("  next-check: {next}\n"));
    }
    out.push_str(&format!(
        "  candidates={:?} fulfilling={:?} pending-requests={:?} unknown-result={:?} reconcile-first={}\n",
        briefing.candidate_receipt_ids,
        briefing.fulfilling_record_ids,
        briefing.pending_request_ids,
        briefing.unknown_result_request_ids,
        briefing.reconcile_before_successor
    ));
    out.push_str("Failed tests:\n");
    if briefing.failed_tests.is_empty() {
        out.push_str("  none recorded as failed\n");
    }
    for failed in &briefing.failed_tests {
        out.push_str(&format!(
            "  {} criterion={} producer={} method={} result={} state={} historical={}\n",
            failed.record_id,
            failed.criterion_hash,
            failed.producer,
            failed.method,
            failed.result,
            failed.derived_state,
            failed.historical
        ));
    }
    out.push_str(&format!(
        "Checkpoint: capsule={} manifest={} checkpoint-manifest={} issued-at={}\n",
        briefing.checkpoint.capsule_id.as_deref().unwrap_or("-"),
        briefing
            .checkpoint
            .manifest_digest
            .as_deref()
            .unwrap_or("-"),
        briefing
            .checkpoint
            .checkpoint_manifest_digest
            .as_deref()
            .unwrap_or("-"),
        briefing
            .checkpoint
            .checkpoint_issued_at
            .map(|at| at.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    let reservation = &briefing.reservation;
    out.push_str(&format!(
        "Reservation: holder={} provider={} generation={} lease={} expires={} transferred={} requires-revalidation={}\n",
        reservation.holder_subject.as_deref().unwrap_or("-"),
        reservation.provider.as_deref().unwrap_or("-"),
        reservation
            .generation
            .map(|generation| generation.to_string())
            .unwrap_or_else(|| "-".to_string()),
        reservation.lease_state.as_deref().unwrap_or("-"),
        reservation
            .lease_expires_at_unix
            .map(|expires| expires.to_string())
            .unwrap_or_else(|| "-".to_string()),
        reservation.transferred,
        reservation.requires_revalidation_before_effect
    ));
    out.push_str(&format!(
        "Coverage: capsule={} evidence={} executions={} claims={} decisions={}\n",
        briefing.coverage.capsule_status,
        briefing.coverage.evidence_status,
        briefing.coverage.executions_status,
        briefing.coverage.claims_status,
        briefing.coverage.decisions_status
    ));
    out
}

/// Plain-text form of a resume outcome (HDB-88): the briefing
/// preceded by the resume mode, the delta or resync summary
/// and the adoption assessment for the presenting actor.
#[must_use]
pub fn render_resume_plain(resume: &TransferResume) -> String {
    let mut out = format!(
        "Resume mode: {} (base checkpoint manifest {})\n",
        resume.mode,
        resume
            .base_checkpoint_manifest_digest
            .as_deref()
            .unwrap_or("-")
    );
    if let Some(resync) = &resume.resync {
        out.push_str(&format!(
            "Resync: reason={} full-snapshot={} (complete authorized capsule offered; no delta invented)\n",
            resync.reason, resync.full_snapshot
        ));
    }
    if let Some(delta) = &resume.delta {
        out.push_str(&format!(
            "Delta: criteria-changed={} dependencies-changed={} evidence-changed={} (base {} -> head {})\n",
            delta.criteria_changed,
            delta.dependencies_changed,
            delta.evidence_changed,
            delta.base_manifest_digest,
            delta.head_manifest_digest
        ));
    }
    if resume.delta_omitted_by_budget {
        out.push_str("Delta: supplied checkpoint anchored but its delta block was omitted by budget; the full capsule above applies\n");
    }
    out.push_str(&format!(
        "Adoption: actor={} verdict={} reason={} holder={} generation={} transferred={} requires-revalidation={}\n",
        resume.adoption.actor.as_deref().unwrap_or("-"),
        resume.adoption.verdict,
        resume.adoption.reason.as_deref().unwrap_or("-"),
        resume.adoption.holder_subject.as_deref().unwrap_or("-"),
        resume
            .adoption
            .generation
            .map(|generation| generation.to_string())
            .unwrap_or_else(|| "-".to_string()),
        resume.adoption.transferred,
        resume.adoption.requires_revalidation_before_effect
    ));
    out.push_str(&render_transfer_plain(&resume.briefing));
    out
}
