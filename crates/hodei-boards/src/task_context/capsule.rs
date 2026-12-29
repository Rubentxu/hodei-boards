//! Authorized capsule assembly (HDB-187 split): from an
//! already-authorized input to the pure builder in
//! hodei-boards-core, plus the local and hosted entry points.
//! This submodule decides identity resolution, decisive and
//! withheld blockers and the context source; presentation lives
//! in `render`.

use std::fs;

use hodei_boards_backlog::evidence::FileEvidenceStore;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    build_capsule, context_hrn, criterion_identity, sha256_hex, ContextBlocker, ContextBuildError,
    ContextBuildOptions, ContextCapsule, ContextCitation, ContextCriterion, ContextDependency,
    ContextResource, ContextSource,
};

use super::authorize::{
    authority_block, dependency_incarnation, evidence_presentation, stored_identity,
};
use super::load::{
    citations_from_task, default_source_id, file_revision, git_head_and_dirty, project_identifier,
    read_task_bytes,
};
use super::{
    AuthorizedContextInput, ContextAuthorityProfile, ContextRequestParams, TaskContextError,
    LOCAL_ACCOUNT,
};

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
/// Builds a capsule in the local profile, optionally skipping the
/// evidence store read when the caller is rendering a closed card
/// (HDB-236).
///
/// # Errors
///
/// Returns NotFound for an unknown or ambiguous task, the builder
/// failure for budget/checkpoint rejections and Io when context files
/// cannot be read.
pub fn build_local_with_evidence(
    project: &ProjectContext,
    request: &ContextRequestParams,
    load_evidence: bool,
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
    let evidence_records = if load_evidence {
        FileEvidenceStore::for_project(project)
            .load(&task.id)
            .map_err(|error| TaskContextError::Io(error.to_string()))?
    } else {
        Vec::new()
    };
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

/// Builds a capsule in the local profile (loading evidence records).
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
    build_local_with_evidence(project, request, true)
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
