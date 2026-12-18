//! Context capsule use cases shared by CLI, MCP, local API and TUI
//! (HDB-30 / AG-02).
//!
//! The adapter collects authorized data once and delegates every rule
//! (identity, manifest, budget, checkpoint/delta, trust labelling and
//! resource roles) to the pure builder in hodei-boards-core. Local and
//! hosted profiles share this assembly so the same versioned DTO and
//! the same omissions reach agents and people.
//!
//! Visibility is enforced by the caller before assembly: the hosted
//! path only passes the task and dependencies visible to the verified
//! principal, and counts withheld blockers anonymously. Task text is
//! never consulted to widen authority or handoff permissions.

use std::fs;
use std::path::Path;
use std::process::Command;

use hodei_boards_backlog::evidence::FileEvidenceStore;
use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    build_capsule, context_hrn, criterion_identity, sha256_hex, ContextAuthority, ContextBlocker,
    ContextBuildError, ContextBuildOptions, ContextCapsule, ContextCheckpoint, ContextCitation,
    ContextCriterion, ContextDependency, ContextEvidence, ContextHandoff, ContextResource,
    ContextScope, ContextSource, ContextSourceRevisions, EvidenceRecord, TrustClass, BUDGET_UNIT,
    DEFAULT_BUDGET_BYTES, DEFAULT_CHECKPOINT_MAX_AGE_SECS, EMBEDDED_INSTRUCTION_POLICY,
};

/// Account boundary used by the local single-user profile.
pub const LOCAL_ACCOUNT: &str = "local";
/// Policy revision declared by the local profile.
pub const LOCAL_POLICY_REVISION: &str = "local-profile@1";
/// Policy schema declared by the local profile.
pub const LOCAL_POLICY_SCHEMA: &str = "local-profile";
/// Subject declared by the local profile.
pub const LOCAL_SUBJECT: &str = "local-profile";

/// Typed failure of a context capsule request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskContextError {
    /// The task does not exist or is withheld from this requester.
    NotFound,
    /// The pure builder refused the request.
    Build(ContextBuildError),
    /// Authorized context could not be read.
    Io(String),
}

impl std::fmt::Display for TaskContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Build(error) => error.fmt(f),
            Self::Io(message) => write!(f, "context source unavailable: {message}"),
        }
    }
}

impl std::error::Error for TaskContextError {}

impl From<ContextBuildError> for TaskContextError {
    fn from(error: ContextBuildError) -> Self {
        Self::Build(error)
    }
}

/// Parameters of one capsule request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRequestParams {
    /// Requested task identifier.
    pub task_id: String,
    /// Explicit budget in the declared unit.
    pub budget: u32,
    /// Optional incremental checkpoint.
    pub checkpoint: Option<ContextCheckpoint>,
    /// Current instant, Unix seconds.
    pub now_unix: i64,
    /// Maximum accepted checkpoint age, seconds.
    pub max_checkpoint_age_secs: i64,
}

impl ContextRequestParams {
    /// Default request for one task at an explicit instant.
    #[must_use]
    pub fn new(task_id: impl Into<String>, now_unix: i64) -> Self {
        Self {
            task_id: task_id.into(),
            budget: DEFAULT_BUDGET_BYTES,
            checkpoint: None,
            now_unix,
            max_checkpoint_age_secs: DEFAULT_CHECKPOINT_MAX_AGE_SECS,
        }
    }

    /// Builds the pure builder options for this request.
    #[must_use]
    pub fn build_options(&self) -> ContextBuildOptions {
        ContextBuildOptions {
            budget: self.budget,
            checkpoint: self.checkpoint.clone(),
            now_unix: self.now_unix,
            max_checkpoint_age_secs: self.max_checkpoint_age_secs,
        }
    }
}

/// Trusted authority source used to build the authority block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextAuthorityProfile {
    /// Local single-user profile.
    Local,
    /// Hosted profile over a verified principal and effective bundle.
    Hosted {
        /// Verified principal subject.
        subject: String,
        /// Effective policy bundle revision.
        policy_revision: String,
        /// Declared policy schema.
        policy_schema: String,
        /// Number of policies in the effective bundle.
        policy_count: usize,
    },
}

/// Authorized context assembled by an adapter before pure building.
#[derive(Debug, Clone)]
pub struct AuthorizedContextInput {
    /// Trusted account boundary (hosted) or default local account.
    pub account: String,
    /// Trusted default source identifier.
    pub source_id: String,
    /// Project identifier for the project HRN, when bound.
    pub project_id: Option<String>,
    /// Trusted authority profile.
    pub profile: ContextAuthorityProfile,
    /// Task to describe.
    pub task: Task,
    /// Exact task file bytes observed by the adapter.
    pub task_bytes: Vec<u8>,
    /// Tasks the requester is authorized to see.
    pub authorized_tasks: Vec<Task>,
    /// Evidence records of the visible task.
    pub evidence_records: Vec<EvidenceRecord>,
    /// Revision of the configuration file or absent marker.
    pub config_revision: String,
    /// Citations collected from the task data.
    pub citations: Vec<ContextCitation>,
    /// Terminal status configured for the project, when any.
    pub terminal_status: Option<String>,
    /// Whether visibility is enforced (hosted profile).
    pub hosted: bool,
    /// Git HEAD SHA, when available.
    pub git_revision: Option<String>,
    /// Git working tree dirty flag, when available.
    pub git_dirty: Option<bool>,
    /// Additional external generations/sources composed in the manifest.
    pub external_generations: Vec<ContextSourceRevisions>,
}

fn read_task_bytes(task: &Task) -> Result<Vec<u8>, TaskContextError> {
    if let Some(path) = &task.file_path {
        return fs::read(path).map_err(|error| TaskContextError::Io(error.to_string()));
    }
    Ok(task.raw_content.as_bytes().to_vec())
}

fn file_revision(task: &Task) -> String {
    match read_task_bytes(task) {
        Ok(bytes) => format!("sha256:{}", sha256_hex(&bytes)),
        Err(_) => "sha256:unknown".to_string(),
    }
}

fn stored_identity(task: &Task) -> Option<TaskIdentity> {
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

fn dependency_incarnation(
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

/// Derives the local source identifier from the project configuration.
#[must_use]
pub fn default_source_id(project: &ProjectContext) -> String {
    let raw = project.config.project_name.trim();
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty()
        || !cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        "local".to_string()
    } else {
        cleaned
    }
}

/// Derives the local project identifier for the project HRN, when bound.
#[must_use]
pub fn project_identifier(project: &ProjectContext) -> Option<String> {
    let raw = project.config.project_name.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '~' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        None
    } else {
        Some(cleaned)
    }
}

fn git_head_and_dirty(root: &Path) -> (Option<String>, Option<bool>) {
    let rev = match Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return (None, None),
    };
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    if sha.is_empty() {
        return (None, None);
    }
    let dirty = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| !output.stdout.is_empty());
    (Some(sha), dirty)
}

fn citations_from_task(task: &Task) -> Vec<ContextCitation> {
    let mut citations = Vec::new();
    for reference in &task.references {
        citations.push(ContextCitation {
            kind: "reference".to_string(),
            locator: reference.clone(),
        });
    }
    for documentation in &task.documentation {
        citations.push(ContextCitation {
            kind: "documentation".to_string(),
            locator: documentation.clone(),
        });
    }
    citations
}

fn evidence_presentation(records: &[EvidenceRecord]) -> (Vec<ContextEvidence>, bool, String) {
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

fn authority_block(input: &AuthorizedContextInput, source_hrn: &str) -> ContextAuthority {
    let (profile, subject, policy_revision, policy_schema, policy_count) = match &input.profile {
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
    let project_hrn = input
        .project_id
        .as_deref()
        .and_then(|project| context_hrn(&input.account, "Project", project));
    ContextAuthority {
        trust: TrustClass::TrustedAuthority,
        profile,
        subject,
        account: input.account.clone(),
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

/// Builds a capsule from authorized context, shared by all profiles.
///
/// # Errors
///
/// Returns the builder failure (budget or checkpoint rejection) or an
/// IO failure while reading a dependency file.
pub fn build_authorized_capsule(
    input: AuthorizedContextInput,
    options: &ContextBuildOptions,
) -> Result<ContextCapsule, TaskContextError> {
    let stored = stored_identity(&input.task);
    let (identity, resolution) = match &input.profile {
        ContextAuthorityProfile::Local => match stored {
            Some(candidate) => (candidate, "extension".to_string()),
            None => (
                TaskIdentity {
                    account: input.account.clone(),
                    source_id: input.source_id.clone(),
                    task_id: input.task.id.clone(),
                    incarnation: None,
                },
                "declared-ambiguous".to_string(),
            ),
        },
        ContextAuthorityProfile::Hosted { .. } => match stored {
            Some(candidate)
                if candidate.belongs_to(&input.account, &input.source_id, &input.task.id) =>
            {
                (candidate, "extension".to_string())
            }
            _ => (
                TaskIdentity {
                    account: input.account.clone(),
                    source_id: input.source_id.clone(),
                    task_id: input.task.id.clone(),
                    incarnation: None,
                },
                "trusted-scope-ambiguous".to_string(),
            ),
        },
    };

    let source_hrn = context_hrn(&identity.account, "BacklogSource", &identity.source_id)
        .ok_or(TaskContextError::Build(ContextBuildError::InvalidIdentity))?;

    let acceptance_criteria: Vec<ContextCriterion> = input
        .task
        .acceptance_criteria_items
        .iter()
        .map(|item| ContextCriterion {
            index: item.index,
            hash: criterion_identity(&item.text),
            text: item.text.clone(),
            checked: item.checked,
        })
        .collect();

    let prefix = "task".to_string();
    let target_terminal = input.terminal_status.as_deref().is_some_and(|terminal| {
        input
            .task
            .status
            .trim()
            .eq_ignore_ascii_case(terminal.trim())
    });
    let mut dependencies = Vec::new();
    let mut decisive_blockers = Vec::new();
    let mut withheld_blockers: u32 = 0;
    for raw_dependency in &input.task.dependencies {
        let matches: Vec<&Task> = input
            .authorized_tasks
            .iter()
            .filter(|candidate| task::task_ids_equal(raw_dependency, &candidate.id, &prefix))
            .collect();
        if matches.len() != 1 {
            if input.hosted {
                withheld_blockers = withheld_blockers.saturating_add(1);
            } else {
                decisive_blockers.push(ContextBlocker {
                    dependency_id: raw_dependency.clone(),
                    dependency_hrn: None,
                    reason: "missing".to_string(),
                    status: None,
                    revision: None,
                });
            }
            continue;
        }
        let dependency_task = matches[0];
        let dependency_hrn = context_hrn(&identity.account, "WorkItem", &dependency_task.id)
            .ok_or(TaskContextError::Build(ContextBuildError::InvalidIdentity))?;
        let revision = file_revision(dependency_task);
        let unfinished = !input.terminal_status.as_deref().is_some_and(|terminal| {
            dependency_task
                .status
                .trim()
                .eq_ignore_ascii_case(terminal.trim())
        });
        let decisive = unfinished && !target_terminal;
        let incarnation = dependency_incarnation(
            dependency_task,
            &identity.account,
            &identity.source_id,
            input.hosted,
        );
        dependencies.push(ContextDependency {
            id: dependency_task.id.clone(),
            hrn: dependency_hrn.clone(),
            title: dependency_task.title.clone(),
            status: dependency_task.status.clone(),
            revision: revision.clone(),
            incarnation,
            decisive,
        });
        if decisive {
            decisive_blockers.push(ContextBlocker {
                dependency_id: dependency_task.id.clone(),
                dependency_hrn: Some(dependency_hrn),
                reason: "unfinished".to_string(),
                status: Some(dependency_task.status.clone()),
                revision: Some(revision),
            });
        }
    }

    let (evidence, evidence_present, evidence_revision) =
        evidence_presentation(&input.evidence_records);
    let task_revision = format!("sha256:{}", sha256_hex(&input.task_bytes));
    let authority = authority_block(&input, &source_hrn);
    let source = ContextSource {
        identity,
        identity_resolution: resolution,
        project_id: input.project_id.clone(),
        title: input.task.title.clone(),
        status: input.task.status.clone(),
        description: input.task.description.clone(),
        acceptance_criteria,
        dependencies,
        decisive_blockers,
        withheld_blockers,
        evidence,
        evidence_present,
        evidence_revision,
        config_revision: input.config_revision.clone(),
        task_revision,
        citations: input.citations.clone(),
        implementation_plan: input.task.implementation_plan.clone(),
        implementation_notes: input.task.implementation_notes.clone(),
        comments: input
            .task
            .comments
            .iter()
            .map(|comment| comment.body.clone())
            .collect(),
        authority,
        git_revision: input.git_revision.clone(),
        git_dirty: input.git_dirty,
        external_generations: input.external_generations.clone(),
    };
    build_capsule(&source, options).map_err(TaskContextError::Build)
}

/// Builds the local-profile capsule of one task.
///
/// # Errors
///
/// Returns NotFound for an unknown or ambiguous task, the builder
/// failure for budget/checkpoint rejections and Io when context files
/// cannot be read.
pub fn build_local(
    project: &ProjectContext,
    request: &ContextRequestParams,
) -> Result<ContextCapsule, TaskContextError> {
    let all_tasks =
        task::load_all_tasks(project).map_err(|error| TaskContextError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all_tasks, &request.task_id)
        .map_err(|error| TaskContextError::Io(error.to_string()))?
        .ok_or(TaskContextError::NotFound)?;
    let task_bytes = read_task_bytes(&task)?;
    let config_revision = fs::read(&project.config_path)
        .map(|bytes| format!("sha256:{}", sha256_hex(&bytes)))
        .unwrap_or_else(|_| "absent".to_string());
    let evidence_records = FileEvidenceStore::for_project(project)
        .load(&task.id)
        .map_err(|error| TaskContextError::Io(error.to_string()))?;
    let (git_revision, git_dirty) = git_head_and_dirty(&project.root);
    let citations = citations_from_task(&task);
    let input = AuthorizedContextInput {
        account: LOCAL_ACCOUNT.to_string(),
        source_id: default_source_id(project),
        project_id: project_identifier(project),
        profile: ContextAuthorityProfile::Local,
        task,
        task_bytes,
        authorized_tasks: all_tasks,
        evidence_records,
        config_revision,
        citations,
        terminal_status: task::terminal_status(&project.config).map(str::to_string),
        hosted: false,
        git_revision,
        git_dirty,
        external_generations: Vec::new(),
    };
    build_authorized_capsule(input, &request.build_options())
}

/// Builds a capsule from an explicit authorized context input using the
/// profile carried by the input.
///
/// # Errors
///
/// Returns the same typed failures as build_local.
pub fn build_hosted(
    input: AuthorizedContextInput,
    request: &ContextRequestParams,
) -> Result<ContextCapsule, TaskContextError> {
    build_authorized_capsule(input, &request.build_options())
}

/// Renders the local capsule, or its structured error, as plain text
/// for terminal surfaces using the same DTO as every other surface.
#[must_use]
pub fn local_context_plain(project: &ProjectContext, request: &ContextRequestParams) -> String {
    match build_local(project, request) {
        Ok(capsule) => render_plain(&capsule),
        Err(error) => match error_document(&error) {
            Some(document) => {
                let mut out = format!("error: {}\nmessage: {}\n", document.code, document.message);
                if let Some(minimum) = document.minimum_budget {
                    out.push_str(&format!(
                        "minimumBudget: {minimum} {} ({})\n",
                        document.unit.as_deref().unwrap_or(""),
                        document.counter.as_deref().unwrap_or("")
                    ));
                }
                if let Some(hrn) = &document.task_hrn {
                    out.push_str(&format!("task: {hrn}\n"));
                }
                out
            }
            None => format!("error: {error}\n"),
        },
    }
}

/// Returns the structured error document when the failure is a builder
/// error (budget or checkpoint); NotFound stays a plain absence.
#[must_use]
pub fn error_document(error: &TaskContextError) -> Option<hodei_boards_core::ContextErrorDocument> {
    match error {
        TaskContextError::Build(build_error) => Some(build_error.to_document()),
        _ => None,
    }
}

/// Helper used by surfaces to report the declared budget unit in errors.
#[must_use]
pub const fn budget_unit() -> &'static str {
    BUDGET_UNIT
}

/// Collects citations from task references and documentation.
#[must_use]
pub fn task_citations(task: &Task) -> Vec<ContextCitation> {
    citations_from_task(task)
}

/// Computes the git HEAD and dirty flag for a repository root.
#[must_use]
pub fn repository_revision(root: &Path) -> (Option<String>, Option<bool>) {
    git_head_and_dirty(root)
}

/// Reads the exact bytes of one task file, falling back to parsed content.
#[must_use]
pub fn task_file_bytes(task: &Task) -> Vec<u8> {
    read_task_bytes(task).unwrap_or_else(|_| task.raw_content.as_bytes().to_vec())
}

/// Revision of the configuration file, or the absent marker.
#[must_use]
pub fn config_revision(project: &ProjectContext) -> String {
    fs::read(&project.config_path)
        .map(|bytes| format!("sha256:{}", sha256_hex(&bytes)))
        .unwrap_or_else(|_| "absent".to_string())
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

/// Builds the cited-resource list from citations.
#[must_use]
pub fn citations_resources(citations: &[ContextCitation]) -> Vec<ContextResource> {
    citations
        .iter()
        .map(|citation| ContextResource {
            kind: citation.kind.clone(),
            hrn: None,
            locator: Some(citation.locator.clone()),
            source_id: String::new(),
            incarnation: None,
            revision: None,
            provenance: "citation".to_string(),
        })
        .collect()
}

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
        "budget: used={} limit={} unit={} counter={} mandatoryMinimum={}\n",
        capsule.budget.used,
        capsule.budget.limit,
        capsule.budget.unit,
        capsule.budget.counter,
        capsule.budget.mandatory_minimum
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
