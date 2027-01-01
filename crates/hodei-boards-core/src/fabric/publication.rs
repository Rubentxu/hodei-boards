//! Fabric publication assessment (HDB-163): converts one declared
//! `report_published` fact into a custody-assessed reference and
//! its AG-03 evidence record; a declared publication accredits no
//! criterion here either.

use serde::{Deserialize, Serialize};

use super::contract::{invalid, FabricError, FabricFactIdentity, FabricIdentity};
use super::observation::{
    FabricCustodySnapshot, FabricProjectionFact, FabricReportBundle, FabricReportOutcome,
};
use crate::evidence::{
    sha256_hex, EvidenceRecord, ExecutionResult, KnowledgeClass, RecordKind, RecordOrigin,
};

/// Custody availability verdict for one declared publication
/// (AC4). `ReportPublished` alone never reaches `CustodySealed`:
/// that verdict additionally requires a real custody capability
/// (`ReadCustody` snapshot) sealing every declared member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FabricAvailability {
    /// Published with bundle; every member sealed in custody.
    CustodySealed,
    /// Published with bundle; custody does not seal (all) members.
    CustodyMissing,
    /// Published with bundle; no custody capability was consulted.
    DeclaredUnverified,
    /// Step declared published but named no bundle.
    DeclaredWithoutBundle,
    /// Step skipped publication; its reason is preserved.
    NotPublished,
    /// Step failed to publish; its reason is preserved.
    PublicationFailed,
    /// No outcome was stated.
    UnspecifiedOutcome,
}

impl FabricAvailability {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CustodySealed => "custody-sealed",
            Self::CustodyMissing => "custody-missing",
            Self::DeclaredUnverified => "declared-unverified",
            Self::DeclaredWithoutBundle => "declared-without-bundle",
            Self::NotPublished => "not-published",
            Self::PublicationFailed => "publication-failed",
            Self::UnspecifiedOutcome => "unspecified-outcome",
        }
    }
}

/// One bundle member as a declared reference: typed sha256 and
/// capture identities preserved, custody match stated separately
/// (`None` = not checked against any custody capability).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricMemberRef {
    /// Bundle-relative path as declared.
    pub rel_path: String,
    /// Typed member digest identity.
    pub sha256: FabricIdentity,
    /// Declared size in bytes.
    pub size_bytes: i64,
    /// Typed capture identity, when the capture stated one.
    pub capture_id: Option<FabricIdentity>,
    /// Whether custody seals this digest; `None` when unchecked.
    pub custody_matched: Option<bool>,
}

/// A `ReportPublished` fact converted to a declared reference
/// (AC4): state, revision context, members and custody
/// limitations preserved; `accredits_criterion` is structurally
/// false — a declared publication is never criterion compliance,
/// and availability is a custody statement, not a judgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricPublicationRef {
    /// Fact position identity this reference was declared by.
    pub fact_identity: FabricFactIdentity,
    /// Producer identity text, when the fact names one.
    pub producer_run_id: Option<String>,
    /// Report name as declared.
    pub name: String,
    /// Declared outcome.
    pub outcome: FabricReportOutcome,
    /// Stage that ran the step, when stated.
    pub stage_id: Option<String>,
    /// Producer's reason text, when stated.
    pub reason: Option<String>,
    /// Typed publication identity; `None` when no bundle was named.
    pub publication_id: Option<FabricIdentity>,
    /// Bundle format as declared.
    pub bundle_format: Option<String>,
    /// Entry points as declared.
    pub entry_points: Vec<String>,
    /// Member references as declared.
    pub members: Vec<FabricMemberRef>,
    /// Custody availability verdict.
    pub availability: FabricAvailability,
    /// Custody/revision limitations stated as edges, never hidden.
    pub limitations: Vec<String>,
    /// Always false: a declared publication accredits nothing.
    pub accredits_criterion: bool,
}

fn declared_members(
    bundle: &FabricReportBundle,
    custody: Option<&FabricCustodySnapshot>,
) -> Result<Vec<FabricMemberRef>, FabricError> {
    bundle
        .members
        .iter()
        .map(|member| {
            Ok(FabricMemberRef {
                rel_path: member.rel_path.clone(),
                sha256: FabricIdentity::sha256(&member.sha256)?,
                size_bytes: member.size_bytes,
                capture_id: member
                    .capture_id
                    .as_deref()
                    .map(FabricIdentity::capture_id)
                    .transpose()?,
                custody_matched: custody.map(|snapshot| snapshot.seals_digest(&member.sha256)),
            })
        })
        .collect()
}

/// Converts one `report_published` fact into a declared reference,
/// assessed against an optional custody snapshot. Without a
/// custody capability the verdict stays `DeclaredUnverified` with
/// the limitation stated; bytes are never consulted to list this.
pub fn assess_publication(
    fact: &FabricProjectionFact,
    custody: Option<&FabricCustodySnapshot>,
) -> Result<FabricPublicationRef, FabricError> {
    fact.validate()?;
    let report = fact
        .report_published
        .as_ref()
        .ok_or_else(|| invalid("report_published"))?;
    let mut limitations = vec!["report-published-declares-not-proves".to_string()];
    let (publication_id, bundle_format, entry_points, members, availability) = match report.outcome
    {
        FabricReportOutcome::Skipped => {
            limitations.push("outcome-skipped".to_string());
            (
                None,
                None,
                Vec::new(),
                Vec::new(),
                FabricAvailability::NotPublished,
            )
        }
        FabricReportOutcome::Failed => {
            limitations.push("outcome-failed".to_string());
            (
                report.bundle.as_ref().and_then(|bundle| {
                    FabricIdentity::publication_id(bundle.publication_id.clone()).ok()
                }),
                report.bundle.as_ref().map(|bundle| bundle.format.clone()),
                report
                    .bundle
                    .as_ref()
                    .map_or_else(Vec::new, |bundle| bundle.entry_points.clone()),
                report
                    .bundle
                    .as_ref()
                    .map(|bundle| declared_members(bundle, custody))
                    .transpose()?
                    .unwrap_or_default(),
                FabricAvailability::PublicationFailed,
            )
        }
        FabricReportOutcome::Unspecified => {
            limitations.push("outcome-unspecified".to_string());
            (
                None,
                None,
                Vec::new(),
                Vec::new(),
                FabricAvailability::UnspecifiedOutcome,
            )
        }
        FabricReportOutcome::Published => match &report.bundle {
            None => {
                limitations.push("published-without-bundle".to_string());
                (
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                    FabricAvailability::DeclaredWithoutBundle,
                )
            }
            Some(bundle) => {
                let publication = FabricIdentity::publication_id(&bundle.publication_id)?;
                let declared = declared_members(bundle, custody)?;
                let availability = match custody {
                    None => {
                        limitations.push("no-custody-capability-consulted".to_string());
                        FabricAvailability::DeclaredUnverified
                    }
                    Some(snapshot) => {
                        if snapshot.expired {
                            limitations.push("custody-expired".to_string());
                        }
                        if snapshot.takes_more {
                            limitations.push("custody-takes-more".to_string());
                        }
                        let missing: Vec<&str> = declared
                            .iter()
                            .filter(|member| !snapshot.seals_digest(&member.sha256.value))
                            .map(|member| member.rel_path.as_str())
                            .collect();
                        if snapshot.expired {
                            FabricAvailability::CustodyMissing
                        } else if missing.is_empty() {
                            FabricAvailability::CustodySealed
                        } else {
                            limitations
                                .push(format!("custody-missing-members:{}", missing.join(",")));
                            FabricAvailability::CustodyMissing
                        }
                    }
                };
                (
                    Some(publication),
                    Some(bundle.format.clone()),
                    bundle.entry_points.clone(),
                    declared,
                    availability,
                )
            }
        },
    };
    Ok(FabricPublicationRef {
        fact_identity: fact.envelope.identity(),
        producer_run_id: fact.envelope.origin.producer_run_id().map(str::to_string),
        name: report.name.clone(),
        outcome: report.outcome,
        stage_id: report.stage_id.clone(),
        reason: report.reason.clone(),
        publication_id,
        bundle_format,
        entry_points,
        members,
        availability,
        limitations,
        accredits_criterion: false,
    })
}

impl FabricPublicationRef {
    /// The AG-03 evidence record this declared reference supports:
    /// a support record of `declared` knowledge, not-run here,
    /// imported from the Fabric run. It can never derive to
    /// `verified` from the declaration alone, custody verdict
    /// included (AC4).
    #[must_use]
    pub fn to_evidence_record(
        &self,
        fabric_run_id: &str,
        task_id: &str,
        source_id: Option<String>,
        task_revision: Option<String>,
        criterion_hash: &str,
        criterion_text: &str,
        recorded_at: i64,
    ) -> EvidenceRecord {
        let publication_text = self.publication_id.as_ref().map_or_else(
            || format!("seq-{}", self.fact_identity.sequence),
            |identity| identity.value.clone(),
        );
        let seed = format!(
            "{}|{}|{}",
            self.fact_identity.stable_key(),
            self.name,
            publication_text
        );
        EvidenceRecord {
            version: crate::evidence::EVIDENCE_SCHEMA_VERSION,
            id: format!("fabric-pub-{}", &sha256_hex(seed.as_bytes())[..24]),
            kind: RecordKind::Support,
            task_id: task_id.to_string(),
            source_id,
            task_revision,
            criterion_hash: criterion_hash.to_string(),
            criterion_text: criterion_text.to_string(),
            criterion_index: None,
            code_revision: None,
            producer: format!("fabric-run:{fabric_run_id}"),
            method: "fabric-control/ObserveRun:ReportPublished".to_string(),
            knowledge_class: KnowledgeClass::Declared,
            result: Some(ExecutionResult::NotRun),
            verdict: None,
            command: None,
            exit_code: None,
            duration_ms: None,
            output_digest: None,
            receipt_id: None,
            termination: None,
            artifacts: vec![format!(
                "fabric-run:{fabric_run_id}/publication:{publication_text}"
            )],
            references: vec![self.fact_identity.stable_key()],
            scope: None,
            policy: None,
            target_status: None,
            acceptor: None,
            canonical_receipt: None,
            origin: RecordOrigin::Imported {
                from_source: Some(format!("fabric-run:{fabric_run_id}")),
            },
            recorded_at,
            note: Some(format!(
                "availability={} outcome={}",
                self.availability.as_str(),
                self.outcome.as_str()
            )),
        }
    }
}
