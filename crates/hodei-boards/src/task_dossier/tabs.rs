//! Five-tab task-editing projection for the inspector (HDB-242 / S05).
//!
//! Integrates **Detalle**, **Ejecución**, **Relaciones**,
//! **Conversación**, and **Expediente** over the existing task model
//! while keeping the expensive **Expediente** and **adjuntos**
//! (attachments) sources deferred until that tab is explicitly opened.
//! Unknown frontmatter keys are reported explicitly so editors never
//! silently drop preserved fields.

use std::fs;

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::evidence::FileEvidenceStore;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::EXPERIENCE_SCHEMA_VERSION;
use serde::Serialize;

use super::DossierError;

/// The five tabs of the full-task inspector (HDB-242 / S05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DossierTab {
    /// Core task metadata, checklists (AC/DoD), and unknown-field markers.
    #[default]
    Detail,
    /// Implementation plan, notes, final summary, claim, and revision.
    Execution,
    /// Parent, ordered subtasks, dependencies, references, and docs.
    Relations,
    /// Ordered comments and questions/decision links.
    Conversation,
    /// Deferred dossier summary, evidence count, and attachments count.
    Dossier,
}

impl DossierTab {
    /// Canonical lowercase tab identifier used in API queries and UI state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Detail => "detail",
            Self::Execution => "execution",
            Self::Relations => "relations",
            Self::Conversation => "conversation",
            Self::Dossier => "dossier",
        }
    }

    /// Parses a tab name from query input; unknown values fall back to `Detail`.
    #[must_use]
    pub fn from_query(raw: Option<&str>) -> Self {
        let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::Detail;
        };
        match value.to_ascii_lowercase().as_str() {
            "detail" | "detalle" => Self::Detail,
            "execution" | "ejecucion" | "ejecución" => Self::Execution,
            "relations" | "relaciones" => Self::Relations,
            "conversation" | "conversacion" | "conversación" => Self::Conversation,
            "dossier" | "expediente" => Self::Dossier,
            _ => Self::Detail,
        }
    }
}

/// Lazy-loading options for the five-tab task editor projection.
///
/// By default ([`Self::deferred`]), **Expediente** and **adjuntos**
/// (attachments) are NOT queried until the user explicitly opens the
/// Expediente tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DossierTabLoadOptions {
    /// Active tab requested by the inspector.
    pub active_tab: DossierTab,
    /// Include the heavy dossier/evidence summary for the Expediente tab.
    pub include_dossier: bool,
    /// Include attachment metadata for the Expediente tab.
    pub include_attachments: bool,
}

impl Default for DossierTabLoadOptions {
    fn default() -> Self {
        Self::deferred()
    }
}

impl DossierTabLoadOptions {
    /// Light initial load: Expediente and attachments remain deferred.
    #[must_use]
    pub const fn deferred() -> Self {
        Self {
            active_tab: DossierTab::Detail,
            include_dossier: false,
            include_attachments: false,
        }
    }

    /// Full load including Expediente and attachment metadata.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            active_tab: DossierTab::Dossier,
            include_dossier: true,
            include_attachments: true,
        }
    }

    /// Parses `tab` and optional comma-separated `include` query parameters.
    ///
    /// Expediente and attachments stay deferred unless `tab=dossier` or the
    /// `include` list explicitly names `dossier`, `attachments`, or `all`.
    #[must_use]
    pub fn from_query(tab: Option<&str>, include: Option<&str>) -> Self {
        let active_tab = DossierTab::from_query(tab);
        let mut include_dossier = active_tab == DossierTab::Dossier;
        let mut include_attachments = active_tab == DossierTab::Dossier;
        if let Some(raw) = include.map(str::trim).filter(|v| !v.is_empty()) {
            for token in raw.split(',').map(|part| part.trim().to_ascii_lowercase()) {
                match token.as_str() {
                    "all" => {
                        include_dossier = true;
                        include_attachments = true;
                    }
                    "deferred" | "none" => {
                        include_dossier = false;
                        include_attachments = false;
                    }
                    "dossier" | "expediente" | "evidence" => include_dossier = true,
                    "attachments" | "adjuntos" => include_attachments = true,
                    _ => {}
                }
            }
        }
        Self {
            active_tab,
            include_dossier,
            include_attachments,
        }
    }
}

/// Ordered checklist item exposed in the Detail tab (AC or DoD).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabChecklistItem {
    /// 1-based index preserved in Markdown.
    pub index: u32,
    /// Criterion or DoD item text verbatim.
    pub text: String,
    /// Checked state.
    pub checked: bool,
}

/// Comment entry exposed in the Conversation tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabCommentItem {
    /// 1-based comment index.
    pub index: u32,
    /// Optional author.
    pub author: Option<String>,
    /// Stored creation date string.
    pub created_date: String,
    /// Comment body text.
    pub body: String,
}

/// Question entry exposed in the Conversation tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabQuestionItem {
    /// 1-based question index.
    pub index: u32,
    /// Question body text.
    pub body: String,
    /// Whether the question already has an answer.
    pub answered: bool,
    /// Linked promoted decision id, if any.
    pub decision_id: Option<String>,
}

/// **Detalle** tab projection preserving field order and unknown-field keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailTabView {
    /// Task title.
    pub title: String,
    /// Task description body.
    pub description: String,
    /// Current status as written.
    pub status: String,
    /// Optional priority.
    pub priority: Option<String>,
    /// Ordered assignees.
    pub assignee: Vec<String>,
    /// Ordered labels.
    pub labels: Vec<String>,
    /// Optional milestone.
    pub milestone: Option<String>,
    /// Ordered acceptance criteria.
    pub acceptance_criteria: Vec<TabChecklistItem>,
    /// Ordered Definition of Done items.
    pub definition_of_done: Vec<TabChecklistItem>,
    /// Sorted list of unknown frontmatter keys preserved verbatim on write.
    pub unknown_field_keys: Vec<String>,
}

/// **Ejecución** tab projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionTabView {
    /// Optional implementation plan body.
    pub implementation_plan: Option<String>,
    /// Optional implementation notes body.
    pub implementation_notes: Option<String>,
    /// Optional final summary body.
    pub final_summary: Option<String>,
    /// Current claim state (`unknown` if claim store fails).
    pub claim_state: String,
    /// Current claim holder subject, if claimed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_holder: Option<String>,
    /// Task file SHA-256 revision expected on save.
    pub expected_revision: Option<String>,
}

/// **Relaciones** tab projection preserving subtask and dependency order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationsTabView {
    /// Optional parent task identifier.
    pub parent_task_id: Option<String>,
    /// Ordered child subtask identifiers.
    pub subtasks: Vec<String>,
    /// Ordered direct dependency identifiers.
    pub dependencies: Vec<String>,
    /// Ordered references.
    pub references: Vec<String>,
    /// Ordered linked documentation paths.
    pub documentation: Vec<String>,
}

/// **Conversación** tab projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTabView {
    /// Ordered comments.
    pub comments: Vec<TabCommentItem>,
    /// Ordered questions.
    pub questions: Vec<TabQuestionItem>,
}

/// **Expediente** tab projection (deferred until explicitly opened).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierTabView {
    /// Whether the dossier/evidence store was actually read.
    pub loaded: bool,
    /// `complete`, `unknown`, or `deferred`.
    pub status: String,
    /// Whether the evidence store was queried.
    pub evidence_loaded: bool,
    /// `complete`, `unknown`, or `deferred`.
    pub evidence_status: String,
    /// Evidence record count when loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_count: Option<usize>,
    /// Whether the attachments directory was queried.
    pub attachments_loaded: bool,
    /// `complete`, `unknown`, or `deferred`.
    pub attachments_status: String,
    /// Attachment file count when loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments_count: Option<usize>,
    /// Real task revision the loaded dossier is bound to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dossier_revision: Option<String>,
    /// Classified task reference metadata (no binary reads) when attachments are loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references_metadata: Option<Vec<TaskReferenceEntry>>,
    /// Task custody attachment metadata (no binary reads) when attachments are loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<TaskAttachmentEntry>>,
}

/// Distinguishes external references, project-relative paths, and custody artifacts (HDB-257 / S25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// External URL (`http://` or `https://`) or non-path identifier.
    Reference,
    /// Relative path inside the project root.
    ProjectPath,
    /// File under project/task custody (`backlog/assets/` or `backlog/attachments/<task-id>/`).
    CustodyArtifact,
}

/// Metadata-only projection of one task reference (never reads file bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskReferenceEntry {
    /// Raw value recorded on the task frontmatter.
    pub value: String,
    /// Semantic kind distinguishing reference, project path, and custody artifact.
    pub kind: ReferenceKind,
    /// Whether the target is permitted to be opened.
    pub allowed: bool,
    /// Reason when `allowed` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    /// Existence on disk derived from metadata only (`None` for external references).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exists: Option<bool>,
    /// Byte size derived from metadata only (`None` for external references or missing/denied files).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Safe retrieval URL or HTTP reference when `allowed` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_url: Option<String>,
}

/// Metadata-only projection of one file stored under `backlog/attachments/<task-id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskAttachmentEntry {
    /// File name relative to the task attachments directory.
    pub name: String,
    /// Always `custody_artifact`.
    pub kind: ReferenceKind,
    /// Whether the attachment is confined to the task directory and may be opened.
    pub allowed: bool,
    /// Reason when `allowed` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    /// Byte size from filesystem metadata only (no binary read).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// API route to retrieve this attachment safely when `allowed` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_url: Option<String>,
}

/// Combined five-tab view returned for editing one task in the inspector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierEditView {
    /// Schema version matching the experience DTOs.
    pub schema_version: u32,
    /// Canonical task identifier.
    pub task_id: String,
    /// Real SHA-256 content revision of the task file.
    pub task_revision: Option<String>,
    /// Active tab identifier.
    pub active_tab: String,
    /// Sections intentionally not queried yet.
    pub deferred_sections: Vec<String>,
    /// Detalle tab.
    pub detail: DetailTabView,
    /// Ejecución tab.
    pub execution: ExecutionTabView,
    /// Relaciones tab.
    pub relations: RelationsTabView,
    /// Conversación tab.
    pub conversation: ConversationTabView,
    /// Expediente tab (deferred by default).
    pub dossier: DossierTabView,
}

/// Guards a dossier save against stale revisions by delegating to the
/// shared inspector revision guard.
pub fn check_dossier_revision_guard(
    expected_revision: &str,
    current_revision: &str,
) -> Result<(), String> {
    crate::work_experience::check_review_revision_guard(expected_revision, current_revision)
}

fn is_safe_segment_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
}

fn has_encoded_traversal(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("%2e%2e")
        || lower.contains("%2e/")
        || lower.contains("/%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
}

fn encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn is_windows_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// Classifies one task reference and inspects filesystem metadata only (never reads file bytes).
#[must_use]
pub fn classify_and_stat_reference(
    project: &ProjectContext,
    task_id: &str,
    raw: &str,
) -> TaskReferenceEntry {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return TaskReferenceEntry {
            value: raw.to_string(),
            kind: ReferenceKind::Reference,
            allowed: false,
            rejected_reason: Some("invalid reference characters".to_string()),
            exists: None,
            size_bytes: None,
            open_url: None,
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::Reference,
            allowed: true,
            rejected_reason: None,
            exists: None,
            size_bytes: None,
            open_url: Some(trimmed.to_string()),
        };
    }
    for scheme in ["javascript:", "data:", "vbscript:", "file:"] {
        if lower.starts_with(scheme) {
            return TaskReferenceEntry {
                value: trimmed.to_string(),
                kind: ReferenceKind::Reference,
                allowed: false,
                rejected_reason: Some(format!("disallowed scheme: {}", scheme.trim_end_matches(':'))),
                exists: None,
                size_bytes: None,
                open_url: None,
            };
        }
    }

    if trimmed.starts_with('/') || is_windows_absolute(trimmed) {
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::ProjectPath,
            allowed: false,
            rejected_reason: Some("absolute local path is not allowed".to_string()),
            exists: None,
            size_bytes: None,
            open_url: None,
        };
    }
    if trimmed.contains('\\') || has_encoded_traversal(trimmed) {
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::ProjectPath,
            allowed: false,
            rejected_reason: Some("path traversal is not allowed".to_string()),
            exists: None,
            size_bytes: None,
            open_url: None,
        };
    }
    if std::path::Path::new(trimmed)
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::ProjectPath,
            allowed: false,
            rejected_reason: Some("path traversal outside project root is not allowed".to_string()),
            exists: None,
            size_bytes: None,
            open_url: None,
        };
    }

    let normalized = trimmed.trim_start_matches("./");
    let canonical_root = fs::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone());

    if let Some(asset_rel) = normalized
        .strip_prefix("backlog/assets/")
        .or_else(|| normalized.strip_prefix("assets/"))
    {
        let assets_root = project.backlog_path.join("assets");
        let candidate = assets_root.join(asset_rel);
        let (allowed, rejected_reason, exists, size_bytes) =
            stat_confined_file(&candidate, &assets_root, &canonical_root);
        let open_url = if allowed {
            Some(format!("/assets/{}", encode_query_value(asset_rel)))
        } else {
            None
        };
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::CustodyArtifact,
            allowed,
            rejected_reason,
            exists: Some(exists),
            size_bytes,
            open_url,
        };
    }

    if let Some(rest) = normalized.strip_prefix("backlog/attachments/") {
        if let Some((owner_id, file_name)) = rest.split_once('/') {
            if is_safe_segment_id(owner_id) && is_safe_segment_id(file_name) {
                let att_root = project.backlog_path.join("attachments").join(owner_id);
                let candidate = att_root.join(file_name);
                let (allowed, rejected_reason, exists, size_bytes) =
                    stat_confined_file(&candidate, &att_root, &canonical_root);
                let open_url = if allowed {
                    Some(format!(
                        "/api/work/tasks/{}/attachments/{}",
                        encode_path_segment(owner_id),
                        encode_path_segment(file_name)
                    ))
                } else {
                    None
                };
                return TaskReferenceEntry {
                    value: trimmed.to_string(),
                    kind: ReferenceKind::CustodyArtifact,
                    allowed,
                    rejected_reason,
                    exists: Some(exists),
                    size_bytes,
                    open_url,
                };
            }
        }
        return TaskReferenceEntry {
            value: trimmed.to_string(),
            kind: ReferenceKind::CustodyArtifact,
            allowed: false,
            rejected_reason: Some("invalid attachment path".to_string()),
            exists: Some(false),
            size_bytes: None,
            open_url: None,
        };
    }

    // Plain relative project path.
    let _ = task_id;
    let candidate = project.root.join(normalized);
    let (allowed, rejected_reason, exists, size_bytes) =
        stat_confined_file(&candidate, &project.root, &canonical_root);
    let open_url = if allowed {
        Some(format!(
            "/api/project-file?path={}",
            encode_query_value(normalized)
        ))
    } else {
        None
    };
    TaskReferenceEntry {
        value: trimmed.to_string(),
        kind: ReferenceKind::ProjectPath,
        allowed,
        rejected_reason,
        exists: Some(exists),
        size_bytes,
        open_url,
    }
}

fn stat_confined_file(
    candidate: &std::path::Path,
    allowed_dir: &std::path::Path,
    canonical_project_root: &std::path::Path,
) -> (bool, Option<String>, bool, Option<u64>) {
    let symlink_meta = match fs::symlink_metadata(candidate) {
        Ok(meta) => meta,
        Err(_) => return (true, None, false, None),
    };
    let canonical_target = match fs::canonicalize(candidate) {
        Ok(path) => path,
        Err(_) => {
            if symlink_meta.file_type().is_symlink() {
                return (
                    false,
                    Some("broken or escaping symlink".to_string()),
                    false,
                    None,
                );
            }
            return (true, None, false, None);
        }
    };
    let canonical_dir =
        fs::canonicalize(allowed_dir).unwrap_or_else(|_| allowed_dir.to_path_buf());
    if !canonical_target.starts_with(&canonical_dir)
        || !canonical_target.starts_with(canonical_project_root)
    {
        return (
            false,
            Some("target escapes allowed root".to_string()),
            false,
            None,
        );
    }
    match fs::metadata(&canonical_target) {
        Ok(meta) if meta.is_file() => (true, None, true, Some(meta.len())),
        Ok(_) => (false, Some("target is not a regular file".to_string()), true, None),
        Err(_) => (true, None, false, None),
    }
}

/// Lists classified metadata for all references on one task (no binary reads).
#[must_use]
pub fn list_task_references_metadata(
    project: &ProjectContext,
    task: &Task,
) -> Vec<TaskReferenceEntry> {
    task.references
        .iter()
        .map(|raw| classify_and_stat_reference(project, &task.id, raw))
        .collect()
}

/// Lists metadata for files under `backlog/attachments/<task-id>/` (no binary reads).
pub fn list_task_attachments_metadata(
    project: &ProjectContext,
    task_id: &str,
) -> Result<Vec<TaskAttachmentEntry>, String> {
    let safe_id = task_id.trim();
    if !is_safe_segment_id(safe_id) {
        return Err("invalid task id".to_string());
    }
    let dir = project.backlog_path.join("attachments").join(safe_id);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let canonical_root = fs::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone());
    let canonical_dir = fs::canonicalize(&dir).map_err(|error| error.to_string())?;
    if !canonical_dir.starts_with(&canonical_root) {
        return Err("attachments directory escapes project root".to_string());
    }
    let mut items = Vec::new();
    let entries = fs::read_dir(&dir).map_err(|error| error.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_safe_segment_id(&name) {
            continue;
        }
        let path = entry.path();
        let (allowed, rejected_reason, exists, size_bytes) =
            stat_confined_file(&path, &canonical_dir, &canonical_root);
        if !exists && allowed {
            // Skip subdirectories that aren't regular files.
            continue;
        }
        let open_url = if allowed {
            Some(format!(
                "/api/work/tasks/{}/attachments/{}",
                encode_path_segment(safe_id),
                encode_path_segment(&name)
            ))
        } else {
            None
        };
        items.push(TaskAttachmentEntry {
            name,
            kind: ReferenceKind::CustodyArtifact,
            allowed,
            rejected_reason,
            size_bytes,
            open_url,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

fn count_attachments(project: &ProjectContext, task_id: &str) -> Result<usize, String> {
    let safe_id = task_id.trim();
    if !is_safe_segment_id(safe_id) {
        return Err("invalid task id".to_string());
    }
    let dir = project.backlog_path.join("attachments").join(safe_id);
    if !dir.exists() {
        return Ok(0);
    }
    let entries = fs::read_dir(&dir).map_err(|error| error.to_string())?;
    let mut count = 0usize;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.path().is_file() {
            count += 1;
        }
    }
    Ok(count)
}

fn collect_ordered_subtasks(task: &Task, all: &[Task]) -> Vec<String> {
    let mut out = task.subtasks.clone();
    for candidate in all {
        if candidate
            .parent_task_id
            .as_deref()
            .is_some_and(|parent| task::task_ids_equal(parent, &task.id, "task"))
            && !out
                .iter()
                .any(|existing| task::task_ids_equal(existing, &candidate.id, "task"))
        {
            out.push(candidate.id.clone());
        }
    }
    out
}

/// Builds the five-tab editing view of one task in the local profile.
///
/// With [`DossierTabLoadOptions::deferred`] (the default), neither the
/// evidence store nor the attachments directory is touched.
pub fn dossier_tabs_local(
    project: &ProjectContext,
    task_id: &str,
    actor: Option<&str>,
    options: DossierTabLoadOptions,
) -> Result<DossierEditView, DossierError> {
    let all = task::load_all_tasks(project).map_err(|error| DossierError::Io(error.to_string()))?;
    let task = task::resolve_task_for_view(project, &all, task_id)
        .map_err(|error| DossierError::Io(error.to_string()))?
        .ok_or(DossierError::NotFound)?;
    let rev = task_revision(&task);
    let mut deferred_sections = Vec::new();

    let (claim_state, claim_holder) = match crate::task_claims::explain_task(
        project,
        &task,
        &all,
        actor,
        crate::task_claims::claim_now(),
    ) {
        Ok(report) => (report.claim_state, report.claim_holder_subject),
        Err(_) => ("unknown".to_string(), None),
    };

    let (evidence_loaded, evidence_status, evidence_count) = if options.include_dossier {
        let store = FileEvidenceStore::for_project(project);
        match store.load(&task.id) {
            Ok(records) => (true, "complete".to_string(), Some(records.len())),
            Err(_) => (true, "unknown".to_string(), None),
        }
    } else {
        deferred_sections.push("dossier".to_string());
        (false, "deferred".to_string(), None)
    };

    let (
        attachments_loaded,
        attachments_status,
        attachments_count,
        references_metadata,
        attachments,
    ) = if options.include_attachments {
        let refs_meta = list_task_references_metadata(project, &task);
        match list_task_attachments_metadata(project, &task.id) {
            Ok(list) => (
                true,
                "complete".to_string(),
                Some(list.len()),
                Some(refs_meta),
                Some(list),
            ),
            Err(_) => match count_attachments(project, &task.id) {
                Ok(count) => (true, "complete".to_string(), Some(count), Some(refs_meta), None),
                Err(_) => (true, "unknown".to_string(), None, Some(refs_meta), None),
            },
        }
    } else {
        deferred_sections.push("attachments".to_string());
        (false, "deferred".to_string(), None, None, None)
    };

    let dossier_loaded = options.include_dossier;
    let dossier_status = if dossier_loaded {
        evidence_status.clone()
    } else {
        "deferred".to_string()
    };

    Ok(DossierEditView {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        task_id: task.id.clone(),
        task_revision: rev.clone(),
        active_tab: options.active_tab.as_str().to_string(),
        deferred_sections,
        detail: DetailTabView {
            title: task.title.clone(),
            description: task.description.clone(),
            status: task.status.clone(),
            priority: task.priority.clone(),
            assignee: task.assignee.clone(),
            labels: task.labels.clone(),
            milestone: task.milestone.clone(),
            acceptance_criteria: task
                .acceptance_criteria_items
                .iter()
                .map(|item| TabChecklistItem {
                    index: item.index,
                    text: item.text.clone(),
                    checked: item.checked,
                })
                .collect(),
            definition_of_done: task
                .definition_of_done_items
                .iter()
                .map(|item| TabChecklistItem {
                    index: item.index,
                    text: item.text.clone(),
                    checked: item.checked,
                })
                .collect(),
            unknown_field_keys: task.unknown_fields.keys().cloned().collect(),
        },
        execution: ExecutionTabView {
            implementation_plan: task.implementation_plan.clone(),
            implementation_notes: task.implementation_notes.clone(),
            final_summary: task.final_summary.clone(),
            claim_state,
            claim_holder,
            expected_revision: rev.clone(),
        },
        relations: RelationsTabView {
            parent_task_id: task.parent_task_id.clone(),
            subtasks: collect_ordered_subtasks(&task, &all),
            dependencies: task.dependencies.clone(),
            references: task.references.clone(),
            documentation: task.documentation.clone(),
        },
        conversation: ConversationTabView {
            comments: task
                .comments
                .iter()
                .map(|comment| TabCommentItem {
                    index: comment.index,
                    author: comment.author.clone(),
                    created_date: comment.created_date.clone(),
                    body: comment.body.clone(),
                })
                .collect(),
            questions: task
                .questions
                .iter()
                .map(|question| TabQuestionItem {
                    index: question.index,
                    body: question.body.clone(),
                    answered: question.answer.is_some(),
                    decision_id: question.decision_id.clone(),
                })
                .collect(),
        },
        dossier: DossierTabView {
            loaded: dossier_loaded,
            status: dossier_status,
            evidence_loaded,
            evidence_status,
            evidence_count,
            attachments_loaded,
            attachments_status,
            attachments_count,
            dossier_revision: if dossier_loaded { rev } else { None },
            references_metadata,
            attachments,
        },
    })
}
