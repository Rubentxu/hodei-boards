//! Versioned agent bootstrap (HDB-87 / DIST-AG2, HDB-154).
//!
//! The bootstrap composes references over the effective scope
//! resolved by the project-resolution authority under one
//! explicit budget with declared omissions. It grants nothing,
//! carries no skill or instruction bodies and writes nothing; a
//! local rule can only narrow the effective permission set.
//! Moved verbatim from the context facade in HDB-154, where its
//! types stay re-exported unchanged.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::evidence::sha256_hex;

use super::budget::{ContextBudgetReport, ContextOmission, BUDGET_COUNTER, BUDGET_UNIT};
use super::{ContextAuthority, AUTHORIZATION_BOUNDARY};

/// Schema identifier of the versioned agent bootstrap document
/// (HDB-87 / DIST-AG2).
pub const BOOTSTRAP_SCHEMA_VERSION: &str = "hodei-boards/agent-bootstrap@1";

/// Schema identifier of the structured bootstrap error document.
pub const BOOTSTRAP_ERROR_SCHEMA_VERSION: &str = "hodei-boards/agent-bootstrap-error@1";

/// Permission a bootstrapped skill reference requires. Mirrors the
/// catalog permission names without depending on any surface crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BootstrapPermission {
    /// Reading only; no record changes.
    Read,
    /// Creating, changing or removing records.
    Write,
}

impl BootstrapPermission {
    /// Stable wire name of this permission.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// Verdict carried by one bootstrapped skill reference. `Absent`
/// (unknown reference, or no handler on the requesting surface) and
/// `Denied` (present but outside the effective permissions) are
/// distinct outcomes, and `IncompatibleVersion` names a reference
/// resolved against an unsupported catalog version. None of them
/// ever triggers an installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillStatus {
    /// The reference is authorized on the requesting surface.
    Available,
    /// The reference exists but the effective permissions deny it.
    Denied,
    /// The reference is unknown, or has no handler on this surface.
    Absent,
    /// The requested catalog version is not the published one.
    IncompatibleVersion,
}

impl SkillStatus {
    /// Stable wire name of this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Denied => "denied",
            Self::Absent => "absent",
            Self::IncompatibleVersion => "incompatible-version",
        }
    }
}

/// Effective tenant/project/source scope of a bootstrap, as resolved
/// from the working directory by the project-resolution authority
/// (HDB-67/HDB-69). The bootstrap composes references over this
/// resolution; it never creates another identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapScope {
    /// Effective instance scope.
    pub instance: String,
    /// Effective tenant account scope.
    pub tenant: String,
    /// Effective project identifier scope.
    pub project: String,
    /// Effective source identifier scope.
    pub source: String,
    /// Origin of the effective scope (board file, personal
    /// association, or local Git/Markdown checkout).
    pub origin: String,
    /// Canonical HRN of the project, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_hrn: Option<String>,
    /// Canonical HRN of the source.
    pub source_hrn: String,
}

/// Repository checkout facts a bootstrap references without copying
/// repository content. Mirrors the Git-resolved checkout identity:
/// linked worktrees of one clone share `common_dir` but differ in
/// `git_dir` and `worktree_root`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapCheckout {
    /// Git work-tree top level enclosing the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<String>,
    /// Per-worktree Git directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
    /// Clone-wide Git directory shared by linked worktrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_dir: Option<String>,
    /// Full HEAD ref when HEAD is attached to a branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// Short branch name when HEAD is attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether HEAD is detached.
    pub detached: bool,
}

/// Versioned configuration references applicable to the resolved
/// scope. Revisions and paths are referenced, never copied: no
/// private instruction text crosses into a committed artifact
/// through a bootstrap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapConfiguration {
    /// Revision of the configuration file, or the absent marker.
    pub config_revision: String,
    /// Configured project name.
    pub project_name: String,
    /// Effective backlog destination directory.
    pub backlog_path: String,
    /// Git-resolved checkout of the project.
    pub checkout: BootstrapCheckout,
    /// Git HEAD SHA, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_revision: Option<String>,
    /// Whether the working tree had uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dirty: Option<bool>,
    /// Repository identity declared by the effective association.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_repository: Option<String>,
    /// Whether the declared repository matches a configured remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_matches: Option<bool>,
}

/// Catalog version block of a bootstrap: the published version the
/// skill references were resolved against, the version the caller
/// requested, and whether the request was supported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapCatalogVersion {
    /// Published catalog version.
    pub catalog_version: u32,
    /// Requested catalog version.
    pub requested_version: u32,
    /// `supported` or `unsupported`.
    pub version_status: String,
}

/// One catalog skill as the requesting surface sees it: a plain
/// candidate the pure builder verdicts against the effective
/// permissions. `handle` is the surface handler name (CLI command
/// or MCP tool) when the capability is handled on the requesting
/// surface, and `None` when it is absent there. Skill bodies are
/// never part of a candidate: discovery is progressive and
/// announces references, it does not install or inline skills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillCandidate {
    /// Stable capability identifier.
    pub id: String,
    /// Human-readable title.
    pub title: String,
    /// Permission the skill requires.
    pub permission: BootstrapPermission,
    /// Effect class (`read-only`, `write`, `destructive`).
    pub effects: String,
    /// Handler on the requesting surface, when present there.
    pub handle: Option<String>,
}

/// One versioned skill reference carried by a bootstrap, with its
/// verdict for this actor, surface and catalog version. References
/// only: no skill instruction text is ever embedded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillReference {
    /// Stable capability identifier (empty only for unknown ids,
    /// which keep the requested id here).
    pub id: String,
    /// Human-readable title, when the reference is known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Permission the skill requires, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Effect class, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<String>,
    /// Handler on the requesting surface, when present there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Catalog version this reference was resolved against.
    pub catalog_version: u32,
    /// Verdict for this actor and surface.
    pub status: SkillStatus,
    /// Stable verdict reason (`ok`, `permission-denied`,
    /// `unknown-skill`, `not-on-surface`, `unsupported-version`).
    pub reason: String,
}

/// Versioned reference to one task capsule inside a bootstrap. The
/// reference names the exact capsule snapshot (id and digests) plus
/// the counts and omission declarations a caller needs to decide
/// whether to fetch the full capsule; task content itself stays in
/// the capsule DTO, not duplicated here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapTaskReference {
    /// Visible task identifier.
    pub id: String,
    /// Canonical HRN of the task.
    pub hrn: String,
    /// `ready` when the capsule was built, or
    /// `budget-insufficient` when its mandatory block did not fit
    /// the requested budget.
    pub status: String,
    /// Observed task file revision, when the capsule was built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Persisted incarnation when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
    /// Deterministic capsule identifier, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_id: Option<String>,
    /// Capsule schema identifier, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_schema_version: Option<String>,
    /// Capsule content digest, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<String>,
    /// Capsule manifest digest, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<String>,
    /// Smallest budget that accepts the capsule mandatory block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_budget: Option<u32>,
    /// Acceptance criteria count, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria_count: Option<u32>,
    /// Decisive blocker count, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisive_blockers: Option<u32>,
    /// Withheld blocker count, when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld_blockers: Option<u32>,
    /// Omission declarations of the referenced capsule.
    #[serde(default)]
    pub capsule_omissions: Vec<ContextOmission>,
}

/// Verifiable provenance of one bootstrap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapProvenance {
    /// SHA-256 of the canonical bootstrap body plus omissions.
    pub content_digest: String,
    /// Fingerprint of the semantic bootstrap request.
    pub request_fingerprint: String,
    /// Declared authorization boundary.
    pub authorization_boundary: String,
}

/// Versioned agent bootstrap: the effective scope, applicable
/// configuration references, effective permissions, authorized
/// skill references and an optional task capsule reference,
/// composed under one explicit budget with declared omissions.
///
/// A bootstrap is context only: it grants nothing, carries no
/// skill or instruction bodies, and writes nothing. A local rule
/// (a requested permission ceiling or requested skill ids) can
/// only narrow the effective set; verdicts report every reference
/// the authority did not grant, and nothing is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBootstrap {
    /// Schema identifier.
    pub schema_version: String,
    /// Deterministic bootstrap identifier derived from the digest.
    pub bootstrap_id: String,
    /// Effective tenant/project/source scope.
    pub scope: BootstrapScope,
    /// Trusted authority block, shared shape with the capsule.
    pub authority: ContextAuthority,
    /// Applicable configuration references.
    pub configuration: BootstrapConfiguration,
    /// Effective permission names after the profile gate and the
    /// presented ceiling; a local rule never widens this set.
    pub effective_permissions: Vec<String>,
    /// Catalog version block.
    pub catalog: BootstrapCatalogVersion,
    /// Skill references with verdicts, sorted by id.
    pub skills: Vec<SkillReference>,
    /// Versioned task capsule reference, when requested and fitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<BootstrapTaskReference>,
    /// Declared budget omissions (`task`, `skills.<id>`).
    pub omissions: Vec<ContextOmission>,
    /// Verifiable provenance.
    pub provenance: BootstrapProvenance,
    /// Budget usage report in the declared unit/counter.
    pub budget: ContextBudgetReport,
}

/// Inputs of the pure bootstrap builder: everything an adapter
/// resolved from authorized context, with no IO left to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapInput {
    /// Effective scope from project resolution.
    pub scope: BootstrapScope,
    /// Trusted authority block, assembled by the adapter.
    pub authority: ContextAuthority,
    /// Applicable configuration references.
    pub configuration: BootstrapConfiguration,
    /// Effective permissions (profile gate intersected with the
    /// presented ceiling, computed by the adapter). The builder
    /// never widens this set: a requested skill outside it is
    /// reported denied, never granted.
    pub effective_permissions: Vec<BootstrapPermission>,
    /// Published catalog version.
    pub catalog_version: u32,
    /// Catalog version requested by the caller.
    pub requested_version: u32,
    /// Catalog skills as seen on the requesting surface.
    pub candidates: Vec<SkillCandidate>,
    /// Skill identifiers a local rule asks this bootstrap about.
    /// Trimmed and deduplicated by the builder; asking never
    /// installs, grants or widens anything.
    pub requested_skill_ids: Vec<String>,
    /// Versioned task reference, when a task was requested.
    pub task: Option<BootstrapTaskReference>,
    /// Explicit budget in BUDGET_UNIT.
    pub budget: u32,
}

/// Typed failures of the bootstrap builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapBuildError {
    /// The mandatory block does not fit the requested budget.
    BudgetInsufficient {
        /// Smallest budget that accepts the mandatory block.
        minimum_budget: u32,
        /// Declared unit of the budget.
        unit: String,
        /// Declared counter of the budget.
        counter: String,
        /// Budget requested by the caller.
        requested_budget: u32,
    },
    /// The scope cannot name a tenant, project and source.
    InvalidScope,
}

impl fmt::Display for BootstrapBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetInsufficient {
                minimum_budget,
                unit,
                ..
            } => write!(f, "BUDGET_INSUFFICIENT: minimum {minimum_budget} {unit}"),
            Self::InvalidScope => f.write_str("INVALID_SCOPE"),
        }
    }
}

impl std::error::Error for BootstrapBuildError {}

/// Versioned structured bootstrap error document returned by every
/// surface, mirroring the capsule error shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapErrorDocument {
    /// Schema identifier of this error document.
    pub schema_version: String,
    /// Stable error code (`BUDGET_INSUFFICIENT`, `INVALID_SCOPE`).
    pub code: String,
    /// Human readable message without hidden content.
    pub message: String,
    /// Minimum accepted budget, for BUDGET_INSUFFICIENT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_budget: Option<u32>,
    /// Declared budget unit, when a budget is involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Declared budget counter, when a budget is involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter: Option<String>,
    /// Requested budget, when a budget is involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_budget: Option<u32>,
}

impl BootstrapBuildError {
    /// Converts the error into the shared versioned error document.
    #[must_use]
    pub fn to_document(&self) -> BootstrapErrorDocument {
        match self {
            Self::BudgetInsufficient {
                minimum_budget,
                unit,
                counter,
                requested_budget,
            } => BootstrapErrorDocument {
                schema_version: BOOTSTRAP_ERROR_SCHEMA_VERSION.to_string(),
                code: "BUDGET_INSUFFICIENT".to_string(),
                message: format!(
                    "mandatory bootstrap block requires at least {minimum_budget} {unit} (counter {counter}); request at least that budget"
                ),
                minimum_budget: Some(*minimum_budget),
                unit: Some(unit.clone()),
                counter: Some(counter.clone()),
                requested_budget: Some(*requested_budget),
            },
            Self::InvalidScope => BootstrapErrorDocument {
                schema_version: BOOTSTRAP_ERROR_SCHEMA_VERSION.to_string(),
                code: "INVALID_SCOPE".to_string(),
                message: "bootstrap scope must name an instance, tenant, project and source"
                    .to_string(),
                minimum_budget: None,
                unit: None,
                counter: None,
                requested_budget: None,
            },
        }
    }
}

/// Serializable bootstrap body measured by the budget. Omission
/// declarations are metadata and are not counted, exactly like the
/// capsule body: adding an optional block never reduces the size.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapBody<'a> {
    schema_version: &'a str,
    scope: &'a BootstrapScope,
    authority: &'a ContextAuthority,
    configuration: &'a BootstrapConfiguration,
    effective_permissions: &'a [String],
    catalog: &'a BootstrapCatalogVersion,
    skills: &'a [SkillReference],
    task: Option<&'a BootstrapTaskReference>,
}

/// Full digested bootstrap body, including omission declarations.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapDigestBody<'a> {
    #[serde(flatten)]
    body: BootstrapBody<'a>,
    omissions: &'a [ContextOmission],
}

fn measure_bootstrap(body: &BootstrapBody<'_>) -> Vec<u8> {
    serde_json::to_vec(body).unwrap_or_default()
}

fn skill_reference(
    candidate: Option<&SkillCandidate>,
    fallback_id: &str,
    catalog_version: u32,
    status: SkillStatus,
    reason: &str,
) -> SkillReference {
    match candidate {
        Some(candidate) => SkillReference {
            id: candidate.id.clone(),
            title: candidate.title.clone(),
            permission: Some(candidate.permission.as_str().to_string()),
            effects: Some(candidate.effects.clone()),
            handle: candidate.handle.clone(),
            catalog_version,
            status,
            reason: reason.to_string(),
        },
        None => SkillReference {
            id: fallback_id.to_string(),
            title: String::new(),
            permission: None,
            effects: None,
            handle: None,
            catalog_version,
            status,
            reason: reason.to_string(),
        },
    }
}

/// Resolves skill verdicts with the same precedence as capability
/// description: unknown is absent, an unsupported version is
/// incompatible, no handler on the surface is absent, and only an
/// existing, handled reference outside the effective permissions
/// is denied. Announced references are the available ones; every
/// requested identifier gets an explicit verdict either way.
fn resolve_skills(input: &BootstrapInput, supported: bool) -> Vec<SkillReference> {
    let mut by_id: std::collections::BTreeMap<String, SkillReference> =
        std::collections::BTreeMap::new();
    if supported {
        for candidate in &input.candidates {
            if candidate.handle.is_some()
                && input.effective_permissions.contains(&candidate.permission)
            {
                by_id.insert(
                    candidate.id.clone(),
                    skill_reference(
                        Some(candidate),
                        &candidate.id,
                        input.catalog_version,
                        SkillStatus::Available,
                        "ok",
                    ),
                );
            }
        }
    }
    for raw in &input.requested_skill_ids {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        let candidate = input.candidates.iter().find(|entry| entry.id == id);
        let reference = match candidate {
            None => skill_reference(
                None,
                id,
                input.catalog_version,
                SkillStatus::Absent,
                "unknown-skill",
            ),
            Some(candidate) if !supported => skill_reference(
                Some(candidate),
                id,
                input.catalog_version,
                SkillStatus::IncompatibleVersion,
                "unsupported-version",
            ),
            Some(candidate) if candidate.handle.is_none() => skill_reference(
                Some(candidate),
                id,
                input.catalog_version,
                SkillStatus::Absent,
                "not-on-surface",
            ),
            Some(candidate) if !input.effective_permissions.contains(&candidate.permission) => {
                skill_reference(
                    Some(candidate),
                    id,
                    input.catalog_version,
                    SkillStatus::Denied,
                    "permission-denied",
                )
            }
            Some(candidate) => skill_reference(
                Some(candidate),
                id,
                input.catalog_version,
                SkillStatus::Available,
                "ok",
            ),
        };
        by_id.insert(reference.id.clone(), reference);
    }
    by_id.into_values().collect()
}

fn bootstrap_fingerprint(input: &BootstrapInput, supported: bool) -> String {
    use serde_json::json;
    let mut requested: Vec<String> = input
        .requested_skill_ids
        .iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    requested.sort();
    requested.dedup();
    let payload = json!({
        "tenant": input.scope.tenant,
        "project": input.scope.project,
        "source": input.scope.source,
        "sourceHrn": input.scope.source_hrn,
        "budget": input.budget,
        "unit": BUDGET_UNIT,
        "counter": BUDGET_COUNTER,
        "catalogVersion": input.catalog_version,
        "requestedVersion": input.requested_version,
        "supported": supported,
        "effectivePermissions": input.effective_permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "requestedSkills": requested,
        "task": input.task.as_ref().map(|task| task.hrn.clone()),
    });
    sha256_hex(&serde_json::to_vec(&payload).unwrap_or_default())
}

/// Builds a deterministic agent bootstrap from resolved context.
///
/// Mandatory content is scope, authority, configuration references,
/// effective permissions and the catalog version block; it is never
/// truncated, and when it does not fit the builder returns
/// BUDGET_INSUFFICIENT with the exact minimum. The task reference
/// and each skill reference are then included whole, in a fixed
/// order (task first, skills by id), while they fit the explicit
/// budget; whatever does not fit is declared in `omissions`.
///
/// # Errors
///
/// Returns InvalidScope when the scope cannot name its tenant,
/// project and source, and BudgetInsufficient when the mandatory
/// block exceeds the requested budget.
pub fn build_bootstrap(input: &BootstrapInput) -> Result<AgentBootstrap, BootstrapBuildError> {
    let blank = |value: &str| value.trim().is_empty();
    if blank(&input.scope.instance)
        || blank(&input.scope.tenant)
        || blank(&input.scope.project)
        || blank(&input.scope.source)
        || blank(&input.scope.source_hrn)
    {
        return Err(BootstrapBuildError::InvalidScope);
    }
    let supported = input.requested_version == input.catalog_version;
    let catalog = BootstrapCatalogVersion {
        catalog_version: input.catalog_version,
        requested_version: input.requested_version,
        version_status: if supported {
            "supported".to_string()
        } else {
            "unsupported".to_string()
        },
    };
    let effective: Vec<String> = input
        .effective_permissions
        .iter()
        .map(|permission| permission.as_str().to_string())
        .collect();
    let references = resolve_skills(input, supported);

    let mandatory = BootstrapBody {
        schema_version: BOOTSTRAP_SCHEMA_VERSION,
        scope: &input.scope,
        authority: &input.authority,
        configuration: &input.configuration,
        effective_permissions: &effective,
        catalog: &catalog,
        skills: &[],
        task: None,
    };
    let minimum_budget = measure_bootstrap(&mandatory).len() as u32;
    if input.budget < minimum_budget {
        return Err(BootstrapBuildError::BudgetInsufficient {
            minimum_budget,
            unit: BUDGET_UNIT.to_string(),
            counter: BUDGET_COUNTER.to_string(),
            requested_budget: input.budget,
        });
    }

    let fits = |skills: &[SkillReference], task: Option<&BootstrapTaskReference>| -> bool {
        let body = BootstrapBody {
            schema_version: BOOTSTRAP_SCHEMA_VERSION,
            scope: &input.scope,
            authority: &input.authority,
            configuration: &input.configuration,
            effective_permissions: &effective,
            catalog: &catalog,
            skills,
            task,
        };
        (measure_bootstrap(&body).len() as u32) <= input.budget
    };

    let mut omissions: Vec<ContextOmission> = Vec::new();
    let mut included_task: Option<&BootstrapTaskReference> = None;
    if let Some(task) = &input.task {
        if fits(&[], Some(task)) {
            included_task = Some(task);
        } else {
            omissions.push(ContextOmission {
                field: "task".to_string(),
                reason: "budget".to_string(),
            });
        }
    }
    let mut included_skills: Vec<SkillReference> = Vec::new();
    for reference in &references {
        let mut candidate = included_skills.clone();
        candidate.push(reference.clone());
        if fits(&candidate, included_task) {
            included_skills = candidate;
        } else {
            omissions.push(ContextOmission {
                field: format!("skills.{}", reference.id),
                reason: "budget".to_string(),
            });
        }
    }

    let body = BootstrapBody {
        schema_version: BOOTSTRAP_SCHEMA_VERSION,
        scope: &input.scope,
        authority: &input.authority,
        configuration: &input.configuration,
        effective_permissions: &effective,
        catalog: &catalog,
        skills: &included_skills,
        task: included_task,
    };
    let used = measure_bootstrap(&body).len() as u32;
    let digest_body = BootstrapDigestBody {
        body,
        omissions: &omissions,
    };
    let content_digest = sha256_hex(&serde_json::to_vec(&digest_body).unwrap_or_default());
    let bootstrap_id = format!("bootstrap-{}", &content_digest[..16]);
    Ok(AgentBootstrap {
        schema_version: BOOTSTRAP_SCHEMA_VERSION.to_string(),
        bootstrap_id,
        scope: input.scope.clone(),
        authority: input.authority.clone(),
        configuration: input.configuration.clone(),
        effective_permissions: effective,
        catalog,
        skills: included_skills,
        task: included_task.cloned(),
        omissions,
        provenance: BootstrapProvenance {
            content_digest,
            request_fingerprint: bootstrap_fingerprint(input, supported),
            authorization_boundary: AUTHORIZATION_BOUNDARY.to_string(),
        },
        budget: ContextBudgetReport {
            unit: BUDGET_UNIT.to_string(),
            counter: BUDGET_COUNTER.to_string(),
            limit: input.budget,
            used,
            approx_tokens: super::budget::approx_tokens_for_bytes(used),
            mandatory_minimum: minimum_budget,
        },
    })
}
