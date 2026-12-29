//! Plain-text presentation (HDB-187 split): deterministic
//! rendering of the capsule and bootstrap DTOs for people
//! (CLI/TUI). Presentation only reads the built DTO and
//! presents the same declared omissions that reach agents; it
//! never adds, hides or completes a field.

use hodei_boards_core::{AgentBootstrap, ContextCapsule};

/// Renders the capsule as deterministic plain text for people (CLI/TUI).
///
/// The rendering presents the same versioned DTO and the same declared
/// omissions that reach agents; it never adds or hides fields.
#[must_use]
pub fn render_plain(capsule: &ContextCapsule) -> String {
    let mut out = String::new();
    out.push_str(&format!("Context capsule {}\n", capsule.capsule_id));
    out.push_str(&format!("schema: {}\n", capsule.schema_version));
    out.push_str(&format!(
        "identity: task={} source={} account={} resolution={} incarnation={}\n",
        capsule.identity.task_hrn,
        capsule.identity.source_hrn,
        capsule.identity.account,
        capsule.identity.identity_resolution,
        capsule.identity.incarnation.as_deref().unwrap_or("unknown")
    ));
    out.push_str(&format!(
        "authority: trust={} profile={} subject={} policy={} schema={} contextOnly={} requiresVerification={} embeddedInstructions={}\n",
        capsule.authority.trust.as_str(),
        capsule.authority.profile,
        capsule.authority.subject,
        capsule.authority.policy_revision,
        capsule.authority.policy_schema,
        capsule.authority.handoff.context_only,
        capsule.authority.handoff.requires_verification_before_effect,
        capsule.authority.handoff.embedded_instructions.as_str()
    ));
    out.push_str(&format!(
        "policy: {}\n",
        capsule.authority.embedded_instructions_policy
    ));
    out.push_str(&format!("data: trust={}\n", capsule.data.trust.as_str()));
    out.push_str(&format!("title: {}\n", capsule.data.title));
    out.push_str(&format!("status: {}\n", capsule.data.status));
    out.push_str(&format!(
        "criteria ({}):\n",
        capsule.data.acceptance_criteria.len()
    ));
    for criterion in &capsule.data.acceptance_criteria {
        out.push_str(&format!(
            "  {}. [{}] {} ({})\n",
            criterion.index,
            if criterion.checked { "x" } else { " " },
            criterion.text,
            criterion.hash
        ));
    }
    out.push_str(&format!(
        "blockers: decisive={} withheld={}\n",
        capsule.data.blockers.decisive.len(),
        capsule.data.blockers.withheld
    ));
    for blocker in &capsule.data.blockers.decisive {
        out.push_str(&format!(
            "  - {} reason={} status={}\n",
            blocker.dependency_id,
            blocker.reason,
            blocker.status.as_deref().unwrap_or("unknown")
        ));
    }
    if let Some(description) = &capsule.data.description {
        out.push_str(&format!("description:\n{}\n", description));
    }
    if let Some(plan) = &capsule.data.implementation_plan {
        out.push_str(&format!("implementationPlan:\n{}\n", plan));
    }
    if let Some(notes) = &capsule.data.implementation_notes {
        out.push_str(&format!("implementationNotes:\n{}\n", notes));
    }
    if let Some(dependencies) = &capsule.data.dependencies {
        out.push_str(&format!("dependencies ({}):\n", dependencies.len()));
        for dependency in dependencies {
            out.push_str(&format!(
                "  - {} status={} decisive={} revision={}\n",
                dependency.id, dependency.status, dependency.decisive, dependency.revision
            ));
        }
    }
    if let Some(evidence) = &capsule.data.evidence {
        out.push_str(&format!("evidence ({}):\n", evidence.len()));
        for record in evidence {
            out.push_str(&format!(
                "  - {} kind={} criterion={} revision={}\n",
                record.id,
                record.kind,
                record.criterion_hash,
                record.revision.as_deref().unwrap_or("unknown")
            ));
        }
    }
    if let Some(comments) = &capsule.data.comments {
        out.push_str(&format!("comments ({}):\n", comments.len()));
        for comment in comments {
            out.push_str(&format!("  - {}\n", comment));
        }
    }
    out.push_str(&format!(
        "resources: consulted={} delivered={} cited={}\n",
        capsule.resources.consulted.len(),
        capsule.resources.delivered.len(),
        capsule.resources.cited.len()
    ));
    if let Some(delta) = &capsule.delta {
        out.push_str(&format!(
            "delta: base={} head={} criteriaChanged={} dependenciesChanged={} evidenceChanged={}\n",
            delta.base_manifest_digest,
            delta.head_manifest_digest,
            delta.criteria_changed,
            delta.dependencies_changed,
            delta.evidence_changed
        ));
    }
    if let Some(comparison) = &capsule.delta_comparison {
        out.push_str(&format!(
            "deltaSize: fullBytes={} fullApproxTokens={} deltaBytes={} deltaApproxTokens={} savedBytes={} savedApproxTokens={}\n",
            comparison.full_capsule_bytes,
            comparison.full_capsule_approx_tokens,
            comparison.delta_bytes.unwrap_or(0),
            comparison.delta_approx_tokens.unwrap_or(0),
            comparison.saved_bytes,
            comparison.saved_approx_tokens
        ));
    }
    if let Some(resync) = &capsule.resync {
        out.push_str(&format!(
            "resync: reason={} fullSnapshot={}\n",
            resync.reason, resync.full_snapshot
        ));
    }
    if capsule.omissions.is_empty() {
        out.push_str("omissions: none\n");
    } else {
        out.push_str(&format!("omissions ({}):\n", capsule.omissions.len()));
        for omission in &capsule.omissions {
            out.push_str(&format!(
                "  - {} reason={}\n",
                omission.field, omission.reason
            ));
        }
    }
    out.push_str(&format!(
        "budget: used={} limit={} unit={} counter={} mandatoryMinimum={} approxTokens={}\n",
        capsule.budget.used,
        capsule.budget.limit,
        capsule.budget.unit,
        capsule.budget.counter,
        capsule.budget.mandatory_minimum,
        capsule.budget.approx_tokens
    ));
    out.push_str(&format!(
        "provenance: contentDigest={} manifestDigest={} requestFingerprint={}\n",
        capsule.provenance.content_digest,
        capsule.provenance.manifest_digest,
        capsule.provenance.request_fingerprint
    ));
    out.push_str(&format!(
        "boundary: {}\n",
        capsule.provenance.authorization_boundary
    ));
    out
}

/// Renders the bootstrap as deterministic plain text for people
/// (CLI/TUI), presenting the same DTO and the same declared
/// omissions that reach agents.
#[must_use]
pub fn render_plain_bootstrap(bootstrap: &AgentBootstrap) -> String {
    let mut out = String::new();
    out.push_str(&format!("Agent bootstrap {}\n", bootstrap.bootstrap_id));
    out.push_str(&format!("schema: {}\n", bootstrap.schema_version));
    out.push_str(&format!(
        "scope: instance={} tenant={} project={} source={} origin={} projectHrn={} sourceHrn={}\n",
        bootstrap.scope.instance,
        bootstrap.scope.tenant,
        bootstrap.scope.project,
        bootstrap.scope.source,
        bootstrap.scope.origin,
        bootstrap.scope.project_hrn.as_deref().unwrap_or("none"),
        bootstrap.scope.source_hrn
    ));
    out.push_str(&format!(
        "authority: trust={} profile={} subject={} policy={} schema={} contextOnly={} requiresVerification={} embeddedInstructions={}\n",
        bootstrap.authority.trust.as_str(),
        bootstrap.authority.profile,
        bootstrap.authority.subject,
        bootstrap.authority.policy_revision,
        bootstrap.authority.policy_schema,
        bootstrap.authority.handoff.context_only,
        bootstrap.authority.handoff.requires_verification_before_effect,
        bootstrap.authority.handoff.embedded_instructions.as_str()
    ));
    out.push_str(&format!(
        "permissions: effective={}\n",
        if bootstrap.effective_permissions.is_empty() {
            "none".to_string()
        } else {
            bootstrap.effective_permissions.join(",")
        }
    ));
    out.push_str(&format!(
        "catalog: version={} requested={} status={}\n",
        bootstrap.catalog.catalog_version,
        bootstrap.catalog.requested_version,
        bootstrap.catalog.version_status
    ));
    let branch = match &bootstrap.configuration.checkout.branch {
        Some(branch) => branch.clone(),
        None if bootstrap.configuration.checkout.detached => "detached".to_string(),
        None => "none".to_string(),
    };
    out.push_str(&format!(
        "configuration: configRevision={} project={} backlog={} branch={} git={}\n",
        bootstrap.configuration.config_revision,
        bootstrap.configuration.project_name,
        bootstrap.configuration.backlog_path,
        branch,
        bootstrap
            .configuration
            .git_revision
            .as_deref()
            .unwrap_or("unknown")
    ));
    out.push_str(&format!("skills ({}):\n", bootstrap.skills.len()));
    for skill in &bootstrap.skills {
        out.push_str(&format!(
            "  - {} status={} reason={} permission={} handle={}\n",
            skill.id,
            skill.status.as_str(),
            skill.reason,
            skill.permission.as_deref().unwrap_or("unknown"),
            skill.handle.as_deref().unwrap_or("none")
        ));
    }
    if let Some(task) = &bootstrap.task {
        out.push_str(&format!(
            "task: id={} hrn={} status={} capsule={} criteria={} decisive={} withheld={} minimumBudget={}\n",
            task.id,
            task.hrn,
            task.status,
            task.capsule_id.as_deref().unwrap_or("none"),
            task.criteria_count
                .map_or_else(|| "unknown".to_string(), |count| count.to_string()),
            task.decisive_blockers
                .map_or_else(|| "unknown".to_string(), |count| count.to_string()),
            task.withheld_blockers
                .map_or_else(|| "unknown".to_string(), |count| count.to_string()),
            task.minimum_budget
                .map_or_else(|| "unknown".to_string(), |count| count.to_string())
        ));
        if !task.capsule_omissions.is_empty() {
            out.push_str(&format!(
                "capsuleOmissions ({}):\n",
                task.capsule_omissions.len()
            ));
            for omission in &task.capsule_omissions {
                out.push_str(&format!(
                    "  - {} reason={}\n",
                    omission.field, omission.reason
                ));
            }
        }
    }
    if bootstrap.omissions.is_empty() {
        out.push_str("omissions: none\n");
    } else {
        out.push_str(&format!("omissions ({}):\n", bootstrap.omissions.len()));
        for omission in &bootstrap.omissions {
            out.push_str(&format!(
                "  - {} reason={}\n",
                omission.field, omission.reason
            ));
        }
    }
    out.push_str(&format!(
        "budget: used={} limit={} unit={} counter={} mandatoryMinimum={}\n",
        bootstrap.budget.used,
        bootstrap.budget.limit,
        bootstrap.budget.unit,
        bootstrap.budget.counter,
        bootstrap.budget.mandatory_minimum
    ));
    out.push_str(&format!(
        "provenance: contentDigest={} requestFingerprint={}\n",
        bootstrap.provenance.content_digest, bootstrap.provenance.request_fingerprint
    ));
    out.push_str(&format!(
        "boundary: {}\n",
        bootstrap.provenance.authorization_boundary
    ));
    out
}
