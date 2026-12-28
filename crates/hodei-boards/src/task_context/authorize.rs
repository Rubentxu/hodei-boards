//! Authorization of the assembled context (HDB-187 split):
//! stored task identity and dependency incarnation, the trusted
//! authority block, evidence presentation and hosted citation
//! masking. Visibility is decided by callers; this submodule
//! only labels and narrows what they already authorized.

use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, sha256_hex, ContextAuthority, ContextCitation, ContextEvidence, ContextHandoff,
    ContextScope, EvidenceRecord, TrustClass, EMBEDDED_INSTRUCTION_POLICY,
};

use super::load::read_task_bytes;
use super::{
    AuthorizedContextInput, ContextAuthorityProfile, LOCAL_POLICY_REVISION, LOCAL_POLICY_SCHEMA,
    LOCAL_SUBJECT,
};

pub(super) fn stored_identity(task: &Task) -> Option<TaskIdentity> {
    let bytes = read_task_bytes(task).ok()?;
    let content = String::from_utf8_lossy(&bytes);
    let parsed = parse_extension(&content);
    let identity = parsed.document?.identity?;
    identity.validate().ok()?;
    if task::task_ids_equal(&identity.task_id, &task.id, "task") {
        Some(identity)
    } else {
        None
    }
}

pub(super) fn dependency_incarnation(
    task: &Task,
    account: &str,
    source_id: &str,
    hosted: bool,
) -> Option<String> {
    let identity = stored_identity(task)?;
    if hosted && !identity.belongs_to(account, source_id, &task.id) {
        return None;
    }
    identity.incarnation
}

pub(super) fn evidence_presentation(
    records: &[EvidenceRecord],
) -> (Vec<ContextEvidence>, bool, String) {
    let present = !records.is_empty();
    let revision = if present {
        format!(
            "sha256:{}",
            sha256_hex(&serde_json::to_vec(records).unwrap_or_default())
        )
    } else {
        "absent".to_string()
    };
    let evidence = records
        .iter()
        .map(|record| ContextEvidence {
            id: record.id.clone(),
            kind: record.kind.as_str().to_string(),
            criterion_hash: record.criterion_hash.clone(),
            knowledge_class: record.knowledge_class.as_str().to_string(),
            result: record.result.map(|result| result.as_str().to_string()),
            verdict: record.verdict.map(|verdict| verdict.as_str().to_string()),
            producer: record.producer.clone(),
            method: record.method.clone(),
            references: record.references.clone(),
            artifacts: record.artifacts.clone(),
            revision: record.task_revision.clone(),
            provenance: "evidence-store".to_string(),
        })
        .collect();
    (evidence, present, revision)
}

pub(super) fn authority_block_for(
    account: &str,
    project_id: Option<&str>,
    profile: &ContextAuthorityProfile,
    source_hrn: &str,
) -> ContextAuthority {
    let (profile, subject, policy_revision, policy_schema, policy_count) = match profile {
        ContextAuthorityProfile::Local => (
            "local".to_string(),
            LOCAL_SUBJECT.to_string(),
            LOCAL_POLICY_REVISION.to_string(),
            LOCAL_POLICY_SCHEMA.to_string(),
            None,
        ),
        ContextAuthorityProfile::Hosted {
            subject,
            policy_revision,
            policy_schema,
            policy_count,
        } => (
            "hosted".to_string(),
            subject.clone(),
            policy_revision.clone(),
            policy_schema.clone(),
            Some(*policy_count),
        ),
    };
    let project_hrn = project_id.and_then(|project| context_hrn(account, "Project", project));
    ContextAuthority {
        trust: TrustClass::TrustedAuthority,
        profile,
        subject,
        account: account.to_string(),
        scope: ContextScope {
            project_hrn,
            source_hrn: source_hrn.to_string(),
        },
        policy_revision,
        policy_schema,
        policy_count,
        handoff: ContextHandoff {
            grants: Vec::new(),
            context_only: true,
            requires_verification_before_effect: true,
            embedded_instructions: TrustClass::UntrustedData,
        },
        embedded_instructions_policy: EMBEDDED_INSTRUCTION_POLICY.to_string(),
    }
}

pub(super) fn authority_block(
    input: &AuthorizedContextInput,
    source_hrn: &str,
) -> ContextAuthority {
    authority_block_for(
        &input.account,
        input.project_id.as_deref(),
        &input.profile,
        source_hrn,
    )
}

/// Masks a task's documentation entries using the hosted visibility
/// rule, returning only the citations visible to the requester.
#[must_use]
pub fn hosted_documentation_citations(
    task: &Task,
    visible_ids: &[String],
    visible_documents: &[hodei_boards_backlog::documents::Document],
    prefix: &str,
) -> Vec<ContextCitation> {
    let mut value = serde_json::json!({ "documentation": task.documentation.clone() });
    crate::hosted::scrub_task_references(&mut value, visible_ids, visible_documents, prefix);
    let mut citations = Vec::new();
    for reference in &task.references {
        citations.push(ContextCitation {
            kind: "reference".to_string(),
            locator: reference.clone(),
        });
    }
    if let Some(entries) = value.get("documentation").and_then(|v| v.as_array()) {
        for entry in entries {
            if let Some(locator) = entry.as_str() {
                citations.push(ContextCitation {
                    kind: "documentation".to_string(),
                    locator: locator.to_string(),
                });
            }
        }
    }
    citations
}
