//! Import preview: inventories a source tree (single project or
//! workspace), assigns elements, builds links, detects collisions
//! (including destination conflicts and duplicate ids across
//! homonym roots) and pins fingerprints so staleness is rejected
//! before anything is written. The report carries no parsed bodies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::backlogmd_v2::{read_backlogmd_v2_workspace, BacklogMd2xWorkspace};
use super::discovery::{open_project_readonly, workspace_file_at};
use super::manifest::read_workspace_file;

/// Schema version of the import preview report (HDB-96).
pub const IMPORT_PREVIEW_SCHEMA_VERSION: u32 = 1;

/// Directories pruned as one explained exclusion instead of walked:
/// version-control internals and generated build output are never
/// import source, and descending into them would pin files that no
/// import could carry.
const IMPORT_EXCLUDED_DIRS: [&str; 5] = [".git", "target", "node_modules", ".venv", "__pycache__"];

/// Extensions classified as scripts: inventoried by path and hash,
/// never executed by a preview.
const IMPORT_SCRIPT_EXTENSIONS: [&str; 7] = ["sh", "bash", "zsh", "ps1", "py", "pl", "rb"];

/// Kind of one element found by an import preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportElementKind {
    /// A backlog task record (active, archived or draft).
    Task,
    /// A backlog decision record.
    Decision,
    /// A backlog document record (managed ID or ordinary Markdown file).
    Document,
    /// A backlog milestone record.
    Milestone,
    /// An agent instruction file (`AGENTS.md` and peers).
    Instruction,
    /// A skill file under a `skills` folder or named `SKILL.md`.
    Skill,
    /// A script file: inventoried, never executed.
    Script,
    /// Any other project file.
    File,
}

impl ImportElementKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Decision => "decision",
            Self::Document => "document",
            Self::Milestone => "milestone",
            Self::Instruction => "instruction",
            Self::Skill => "skill",
            Self::Script => "script",
            Self::File => "file",
        }
    }

    fn is_record(self) -> bool {
        matches!(
            self,
            Self::Task | Self::Decision | Self::Document | Self::Milestone
        )
    }
}

/// Where an inventoried element belongs in a future import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportAssignment {
    /// Importable source from the previewed root.
    Source,
    /// A private artifact: identified by path and fingerprint only,
    /// its content never enters the report.
    PrivateReference,
    /// Present on disk but explained as not importable source.
    Excluded,
}

impl ImportAssignment {
    /// Stable machine-readable name of this assignment.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::PrivateReference => "private-reference",
            Self::Excluded => "excluded",
        }
    }
}

/// Git revision pinned by a preview: the HEAD commit, branch and
/// dirty state observed at the previewed root. All three are `None`
/// when the root is not inside a Git work tree, so a plain folder
/// preview still pins its content by fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceRevision {
    /// Full HEAD commit SHA, when Git can name one.
    pub commit: Option<String>,
    /// Short branch name when HEAD is attached, else `None`.
    pub branch: Option<String>,
    /// Whether the work tree had uncommitted or untracked changes.
    pub dirty: Option<bool>,
}

/// One inventoried element of the previewed source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportElement {
    /// Source label: `source` for a single project, the manifest key
    /// for a workspace member, or `workspace` for records and root files.
    pub origin: String,
    /// Element kind.
    pub kind: ImportElementKind,
    /// Record ID for tasks, decisions, documents and milestones;
    /// the display path for every other kind.
    pub id: String,
    /// Path relative to the previewed root (prefixed with the project
    /// key inside a workspace), forward slashes. Never absolute.
    pub path: String,
    /// SHA-256 fingerprint of the exact file bytes; `None` for
    /// pruned directories and unfollowed symlinks.
    pub fingerprint: Option<String>,
    /// Source, private-reference or explained-exclusion assignment.
    pub assignment: ImportAssignment,
    /// Deterministic explanation of the assignment.
    pub reason: String,
}

/// Kind of a structured reference between records or to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportLinkKind {
    /// Task dependency on another task ID.
    Dependency,
    /// Parent task reference.
    ParentTask,
    /// Subtask reference.
    Subtask,
    /// Documentation entry naming a document ID or path.
    Documentation,
    /// Milestone ID or title named by a task.
    Milestone,
    /// Decision named by a question, supersession or promotion link.
    Decision,
    /// Task named as the source question of a promoted decision.
    DecisionSourceTask,
    /// External reference (URL or HRN): never fetched, never broken.
    ExternalReference,
    /// Relative file path named by a task reference.
    FileReference,
    /// File path recorded as modified by a task.
    ModifiedFile,
}

impl ImportLinkKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dependency => "dependency",
            Self::ParentTask => "parent_task",
            Self::Subtask => "subtask",
            Self::Documentation => "documentation",
            Self::Milestone => "milestone",
            Self::Decision => "decision",
            Self::DecisionSourceTask => "decision_source_task",
            Self::ExternalReference => "external_reference",
            Self::FileReference => "file_reference",
            Self::ModifiedFile => "modified_file",
        }
    }
}

/// One structured reference found in the source, resolved against
/// the inventory (and, for file paths, the destination tree).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportLink {
    /// Record ID of the element carrying the reference.
    pub from_id: String,
    /// Display path of the element carrying the reference.
    pub from_path: String,
    /// Reference kind.
    pub kind: ImportLinkKind,
    /// Target as written, normalized; URL userinfo is redacted and
    /// an out-of-tree absolute path keeps only its file name.
    pub target: String,
    /// Whether the target lives outside the inventoried trees.
    pub external: bool,
    /// Whether the target resolved inside the inventoried trees
    /// (always true for external references, which are not fetched).
    pub resolved: bool,
}

/// Whether two elements claim the same identity in conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportCollisionKind {
    /// Two source records claim the same kind and ID.
    DuplicateId,
    /// Two source records of any kind share one fingerprint under
    /// different IDs.
    DuplicateFingerprint,
    /// A source record ID already exists in the destination with
    /// different content.
    DestinationConflict,
}

impl ImportCollisionKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DuplicateId => "duplicate_id",
            Self::DuplicateFingerprint => "duplicate_fingerprint",
            Self::DestinationConflict => "destination_conflict",
        }
    }
}

/// One element participating in a collision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCollisionEntry {
    /// Origin of the element inside its tree: `source` or the
    /// workspace member key for source elements; destination
    /// elements are labelled `destination` (with member key).
    pub origin: String,
    /// Display path inside its tree.
    pub path: String,
    /// Record ID claimed by the element.
    pub id: String,
    /// SHA-256 fingerprint of the element bytes, when read.
    pub fingerprint: Option<String>,
}

/// A set of elements claiming one identity in conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCollision {
    /// Why these elements collide.
    pub kind: ImportCollisionKind,
    /// Colliding identity: kind and normalized ID, or the shared
    /// fingerprint for duplicate-fingerprint collisions.
    pub key: String,
    /// Participating elements, sorted by origin and path.
    pub entries: Vec<ImportCollisionEntry>,
}

/// Failure of an import preview or of its freshness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportPreviewError {
    /// The caller input is invalid (missing root, not a project
    /// or workspace root, unreadable manifest, ...).
    InvalidInput(String),
    /// A filesystem operation failed while reading the trees.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The trees changed after the preview was pinned: the pinned
    /// base no longer describes them and a new preview is required.
    Stale {
        /// Element paths present now but absent from the preview.
        added: Vec<String>,
        /// Element paths pinned by the preview but absent now.
        removed: Vec<String>,
        /// Element paths whose content or identity changed.
        changed: Vec<String>,
        /// Whether a pinned Git revision moved.
        revision_changed: bool,
    },
}

impl std::fmt::Display for ImportPreviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message) => {
                write!(formatter, "invalid import preview input: {message}")
            }
            Self::Io { path, message } => write!(formatter, "cannot read {path}: {message}"),
            Self::Stale {
                added,
                removed,
                changed,
                revision_changed,
            } => {
                write!(
                    formatter,
                    "the source changed after the import preview; run a new preview before importing"
                )?;
                if *revision_changed {
                    write!(formatter, " (pinned revision moved)")?;
                }
                if !added.is_empty() {
                    write!(formatter, "; added: {}", added.join(", "))?;
                }
                if !removed.is_empty() {
                    write!(formatter, "; removed: {}", removed.join(", "))?;
                }
                if !changed.is_empty() {
                    write!(formatter, "; changed: {}", changed.join(", "))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ImportPreviewError {}

fn import_io(path: &Path, error: &std::io::Error) -> ImportPreviewError {
    ImportPreviewError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Read-only import preview pinned to one exact source revision.
///
/// Building a preview reads the source tree (and the destination
/// tree when one is given) and writes nothing anywhere: no file in
/// either tree is created, modified or deleted, no script found in
/// the trees is executed, and no file content is copied into the
/// report. Elements carry only their kind, record ID, relative
/// path, SHA-256 fingerprint and an explained assignment. The
/// overall `fingerprint` pins the revision plus every element, so
/// repeating the preview over the same base yields the same report
/// byte for byte, and any later change is detected by
/// [`ensure_import_preview_current`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    /// Report schema version.
    pub schema_version: u32,
    /// Git revision pinned at the source root.
    pub source_revision: SourceRevision,
    /// Git revision pinned at the destination root, when given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_revision: Option<SourceRevision>,
    /// Fingerprint of the destination inventory, when given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_fingerprint: Option<String>,
    /// Inventoried source elements, sorted by path.
    pub elements: Vec<ImportElement>,
    /// Identity collisions inside the source and against the destination.
    pub collisions: Vec<ImportCollision>,
    /// Structured references whose target is absent from the trees.
    pub broken_links: Vec<ImportLink>,
    /// Every structured reference found, sorted deterministically.
    pub links: Vec<ImportLink>,
    /// SHA-256 over the pinned revisions and every inventoried
    /// element: the base a later import must still match.
    pub fingerprint: String,
}

impl ImportPreview {
    /// Whether any collision was found.
    #[must_use]
    pub fn has_collisions(&self) -> bool {
        !self.collisions.is_empty()
    }

    /// Whether any internal reference points at an absent element.
    #[must_use]
    pub fn has_broken_links(&self) -> bool {
        !self.broken_links.is_empty()
    }

    /// JSON value form of this report.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Deterministic pretty JSON form, ending with a newline.
    /// Repeating a preview over the same base renders these exact
    /// bytes again: element, collision and link order is stable
    /// and no timestamp is part of the compared content.
    #[must_use]
    pub fn render_json(&self) -> String {
        match serde_json::to_string_pretty(self) {
            Ok(text) => format!("{text}\n"),
            Err(_) => self.render_plain(),
        }
    }

    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Import preview (schema {}):\nSource revision: {}\n",
            self.schema_version,
            revision_line(&self.source_revision)
        );
        if let Some(revision) = &self.destination_revision {
            text.push_str(&format!(
                "Destination revision: {}\n",
                revision_line(revision)
            ));
        }
        text.push_str(&format!("Fingerprint: {}\n", self.fingerprint));
        let (mut source, mut private, mut excluded) = (0u64, 0u64, 0u64);
        for element in &self.elements {
            match element.assignment {
                ImportAssignment::Source => source += 1,
                ImportAssignment::PrivateReference => private += 1,
                ImportAssignment::Excluded => excluded += 1,
            }
        }
        text.push_str(&format!(
            "Elements: {} (source {}, private-reference {}, excluded {})\n",
            self.elements.len(),
            source,
            private,
            excluded
        ));
        for element in &self.elements {
            text.push_str(&format!(
                "  {} [{}] id={} fingerprint={} assignment={} reason={}\n",
                element.path,
                element.kind.as_str(),
                element.id,
                element.fingerprint.as_deref().unwrap_or("-"),
                element.assignment.as_str(),
                element.reason
            ));
        }
        text.push_str(&format!("Collisions: {}\n", self.collisions.len()));
        for collision in &self.collisions {
            let entries: Vec<String> = collision
                .entries
                .iter()
                .map(|entry| {
                    format!(
                        "{}:{} id={} fingerprint={}",
                        entry.origin,
                        entry.path,
                        entry.id,
                        entry.fingerprint.as_deref().unwrap_or("-")
                    )
                })
                .collect();
            text.push_str(&format!(
                "  {} {}: {}\n",
                collision.kind.as_str(),
                collision.key,
                entries.join(", ")
            ));
        }
        text.push_str(&format!("Broken links: {}\n", self.broken_links.len()));
        for link in &self.broken_links {
            text.push_str(&format!(
                "  {} [{}] -> {}\n",
                link.from_path,
                link.kind.as_str(),
                link.target
            ));
        }
        let external = self.links.iter().filter(|link| link.external).count();
        text.push_str(&format!(
            "Links: {} (external {})\n",
            self.links.len(),
            external
        ));
        for link in &self.links {
            text.push_str(&format!(
                "  {} [{}] -> {} ({})\n",
                link.from_path,
                link.kind.as_str(),
                link.target,
                if link.external {
                    "external"
                } else if link.resolved {
                    "resolved"
                } else {
                    "broken"
                }
            ));
        }
        text
    }
}

fn revision_line(revision: &SourceRevision) -> String {
    format!(
        "commit {} branch {} dirty {}",
        revision.commit.as_deref().unwrap_or("-"),
        revision.branch.as_deref().unwrap_or("-"),
        match revision.dirty {
            Some(true) => "yes",
            Some(false) => "no",
            None => "-",
        }
    )
}

/// Previews importing `source_root` without altering either tree.
///
/// `source_root` is a backlog project root (resolved read-only like
/// [`open_project_readonly`], so working outside any Git tree plus
/// an exported `Backlog.md` folder composes here) or a workspace
/// root holding a `backlog-workspace.yml` manifest, in which case
/// the workspace records store and every member project are
/// inventoried under their project keys. `destination_root`, when
/// given, is inventoried read-only as well: record IDs already
/// present there with different content surface as collisions and
/// relative file references may resolve against it. A destination
/// that is not a backlog project yet (a plain product tree, or an
/// absent path) inventories as generic files or as an empty tree,
/// so previewing before any destination backlog exists stays
/// possible and creating the destination later reads as drift.
/// Nothing is
/// written, no inventoried script is executed, and private
/// artifacts contribute only their path and fingerprint.
///
/// # Errors
///
/// Returns [`ImportPreviewError::InvalidInput`] when a root is
/// missing or is neither a backlog project nor a workspace root,
/// and [`ImportPreviewError::Io`] when a tree cannot be read.
pub fn preview_import(
    source_root: &Path,
    destination_root: Option<&Path>,
) -> Result<ImportPreview, ImportPreviewError> {
    let source = inventory_root(source_root)?;
    let destination = match destination_root {
        Some(root) => Some(inventory_destination(root)?),
        None => None,
    };
    let links = build_import_links(&source.elements, destination.as_ref());
    let broken_links: Vec<ImportLink> = links
        .iter()
        .filter(|link| !link.external && !link.resolved)
        .cloned()
        .collect();
    let collisions = build_import_collisions(&source.elements, destination.as_ref());
    let destination_fingerprint = destination
        .as_ref()
        .map(|inventory| inventory.fingerprint.clone());
    let fingerprint = preview_fingerprint(&source, destination.as_ref());
    Ok(ImportPreview {
        schema_version: IMPORT_PREVIEW_SCHEMA_VERSION,
        source_revision: source.revision.clone(),
        destination_revision: destination
            .as_ref()
            .map(|inventory| inventory.revision.clone()),
        destination_fingerprint,
        elements: source
            .elements
            .iter()
            .map(|raw| raw.element.clone())
            .collect(),
        collisions,
        broken_links,
        links,
        fingerprint,
    })
}

/// Rejects `preview` when either pinned tree changed since it was built.
///
/// The trees are inventoried again read-only and the fresh
/// fingerprint and revisions are compared with the pinned ones.
///
/// # Errors
///
/// Returns [`ImportPreviewError::Stale`] naming the added, removed
/// and changed element paths when the base moved, so the caller
/// must run a new preview instead of importing from a stale pin.
/// Input and read failures match [`preview_import`].
pub fn ensure_import_preview_current(
    preview: &ImportPreview,
    source_root: &Path,
    destination_root: Option<&Path>,
) -> Result<(), ImportPreviewError> {
    let fresh = preview_import(source_root, destination_root)?;
    if fresh.fingerprint == preview.fingerprint
        && fresh.source_revision == preview.source_revision
        && fresh.destination_revision == preview.destination_revision
    {
        return Ok(());
    }
    let (added, removed, changed) = diff_element_maps(
        &element_map(&preview.elements),
        &element_map(&fresh.elements),
    );
    let (mut added, mut removed, mut changed) = (added, removed, changed);
    // Destination drift is reported on the same fields with a
    // `destination:` path prefix so the terms stay unambiguous.
    if preview.destination_revision.is_some() || fresh.destination_revision.is_some() {
        let (d_added, d_removed, d_changed) =
            diff_element_maps(&destination_map(preview), &destination_map(&fresh));
        added.extend(d_added);
        removed.extend(d_removed);
        changed.extend(d_changed);
        added.sort();
        removed.sort();
        changed.sort();
    }
    Err(ImportPreviewError::Stale {
        added,
        removed,
        changed,
        revision_changed: fresh.source_revision != preview.source_revision
            || fresh.destination_revision != preview.destination_revision,
    })
}

fn element_map(elements: &[ImportElement]) -> BTreeMap<String, String> {
    elements
        .iter()
        .map(|element| {
            (
                element.path.clone(),
                format!(
                    "{}|{}|{}|{}",
                    element.origin,
                    element.kind.as_str(),
                    element.id,
                    element.fingerprint.as_deref().unwrap_or("-")
                ),
            )
        })
        .collect()
}

fn destination_map(preview: &ImportPreview) -> BTreeMap<String, String> {
    // The destination inventory itself is not part of the report;
    // only its fingerprint is pinned. A destination-only drift is
    // therefore named by the fingerprint as one changed pseudo-path.
    match &preview.destination_fingerprint {
        Some(fingerprint) => {
            BTreeMap::from([("destination:<fingerprint>".to_string(), fingerprint.clone())])
        }
        None => BTreeMap::new(),
    }
}

fn diff_element_maps(
    pinned: &BTreeMap<String, String>,
    fresh: &BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let added: Vec<String> = fresh
        .keys()
        .filter(|path| !pinned.contains_key(*path))
        .cloned()
        .collect();
    let removed: Vec<String> = pinned
        .keys()
        .filter(|path| !fresh.contains_key(*path))
        .cloned()
        .collect();
    let changed: Vec<String> = pinned
        .iter()
        .filter(|(path, value)| fresh.get(*path).is_some_and(|now| now != *value))
        .map(|(path, _)| path.clone())
        .collect();
    (added, removed, changed)
}

/// One inventoried element plus the parsed record kept only while
/// links are built. Parsed bodies never enter the report.
struct RawElement {
    element: ImportElement,
    base_rel: String,
    task: Option<crate::task::Task>,
    decision: Option<crate::decisions::Decision>,
    milestone_title: Option<String>,
    document_rel: Option<String>,
}

/// Inventory of one tree: public elements plus link-building aids.
struct Inventory {
    revision: SourceRevision,
    elements: Vec<RawElement>,
    fingerprint: String,
}

fn git_output_at(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Pins the Git revision at `root` without writing: `--no-optional-locks`
/// keeps even the index stat cache untouched.
fn source_revision_at(root: &Path) -> SourceRevision {
    let commit = git_output_at(root, &["rev-parse", "HEAD"])
        .filter(|value| value.len() >= 7 && value.chars().all(|ch| ch.is_ascii_hexdigit()));
    let branch = git_output_at(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .filter(|value| !value.is_empty() && value != "HEAD");
    let dirty = git_output_at(root, &["status", "--porcelain=v1"]).map(|value| !value.is_empty());
    SourceRevision {
        commit,
        branch,
        dirty,
    }
}

fn forward_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn relative_forward(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(forward_path)
        .unwrap_or_else(|_| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn path_segments(rel: &str) -> Vec<String> {
    if rel.is_empty() {
        Vec::new()
    } else {
        rel.split('/').map(str::to_string).collect()
    }
}

/// Reads one top-level scalar from a leading frontmatter block.
/// Only simple `key: value` lines count; nested or folded values
/// stay unread here and the full record parsers own those shapes.
fn import_frontmatter_scalar(content: &str, key: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next()?.trim_end_matches('\r') != "---" {
        return None;
    }
    for raw in lines {
        let line = raw.trim_end_matches('\r');
        if line == "---" {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        if line[..colon].trim() != key {
            continue;
        }
        let value = line[colon + 1..].trim();
        let value = value
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
            })
            .unwrap_or(value)
            .trim();
        if value.is_empty() || value == ">-" || value == ">" || value == "|" {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

/// Falls back to the ID a Backlog.md file name starts with
/// (`hdb-96 - Title.md` -> `hdb-96`) when no frontmatter ID parsed.
fn filename_record_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let head = stem.split(" - ").next().unwrap_or(&stem).trim();
    if !head.is_empty()
        && head
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
    {
        head.to_string()
    } else {
        stem
    }
}

const PRIVATE_SEGMENTS: [&str; 10] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".claude",
    ".zcode",
    "secrets",
    "secret",
    "private",
    "credentials",
    ".env",
];

/// Fail-closed private-artifact test by path meaning: name segments
/// and extensions that denote credentials, keys or local secrets
/// classify as private references even when the exact spelling was
/// never enumerated, while lookalikes such as `.env.example`,
/// `keyboard.md` or a public `.pub` key stay source.
fn is_private_path(base_rel: &str) -> bool {
    let segments = path_segments(base_rel);
    let Some(file_name) = segments.last() else {
        return false;
    };
    let lower_segments: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    let file = file_name.to_lowercase();
    if lower_segments
        .iter()
        .any(|segment| PRIVATE_SEGMENTS.contains(&segment.as_str()))
    {
        return true;
    }
    if lower_segments
        .iter()
        .any(|segment| segment.contains("secret") || segment.contains("credential"))
    {
        return true;
    }
    if file == ".envrc" || (file.starts_with(".env") && file != ".env.example") {
        return true;
    }
    if file.ends_with(".pub") {
        return false;
    }
    let extension = file.rsplit('.').next().unwrap_or("");
    if matches!(
        extension,
        "pem" | "key" | "p12" | "pfx" | "kdbx" | "keystore" | "jks"
    ) {
        return true;
    }
    if matches!(
        file.as_str(),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
    ) {
        return true;
    }
    const SUBSTRINGS: [&str; 18] = [
        "secret",
        "credential",
        "password",
        "passwd",
        "private-key",
        "private_key",
        "access-key",
        "access_key",
        "api-key",
        "api_key",
        "apikey",
        "auth-token",
        "access-token",
        "api-token",
        "session-token",
        "service-account",
        "id_rsa",
        "id_ed25519",
    ];
    if SUBSTRINGS.iter().any(|needle| file.contains(needle)) {
        return true;
    }
    let stem_segments: Vec<&str> = file
        .split(|ch: char| ch == '-' || ch == '_' || ch == '.')
        .filter(|part| !part.is_empty())
        .collect();
    stem_segments.iter().any(|part| {
        matches!(
            *part,
            "token"
                | "secret"
                | "secrets"
                | "credential"
                | "credentials"
                | "password"
                | "passwd"
                | "private"
                | "apikey"
                | "key"
        )
    })
}

fn source_reason(kind: ImportElementKind) -> &'static str {
    match kind {
        ImportElementKind::Task => "backlog task record",
        ImportElementKind::Decision => "backlog decision record",
        ImportElementKind::Document => "backlog document record",
        ImportElementKind::Milestone => "backlog milestone record",
        ImportElementKind::Instruction => "agent instruction file",
        ImportElementKind::Skill => "skill file",
        ImportElementKind::Script => "script file (inventoried, never executed)",
        ImportElementKind::File => "project file",
    }
}

const INSTRUCTION_FILE_NAMES: [&str; 6] = [
    "agents.md",
    "agent.md",
    "claude.md",
    "gemini.md",
    "instructions.md",
    "copilot-instructions.md",
];

/// Classifies one file by its path relative to its project base.
/// `backlog_rel` names the backlog folder inside that base (empty
/// when the base is the backlog folder itself, as for workspace
/// records). Returns the kind plus, for documents, the
/// docs-relative path used as a file document's identity.
fn classify_import_kind(
    base_rel: &str,
    backlog_rel: &str,
    executable: bool,
) -> (ImportElementKind, Option<String>) {
    let segments = path_segments(base_rel);
    let lower: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    let backlog_segments: Vec<String> = path_segments(backlog_rel)
        .iter()
        .map(|s| s.to_lowercase())
        .collect();
    let extension = lower
        .last()
        .and_then(|name| name.rsplit('.').next().filter(|_| name.contains('.')))
        .unwrap_or("");
    let is_markdown = extension == "md";
    if lower.len() >= backlog_segments.len()
        && lower[..backlog_segments.len()] == backlog_segments[..]
    {
        let rest = &lower[backlog_segments.len()..];
        let rest_original = &segments[backlog_segments.len()..];
        let in_dir = |names: &[&str]| -> bool {
            rest.len() > names.len() && names.iter().enumerate().all(|(i, name)| rest[i] == *name)
        };
        if is_markdown {
            if in_dir(&["tasks"])
                || in_dir(&["archive", "tasks"])
                || in_dir(&["drafts"])
                || in_dir(&["archive", "drafts"])
            {
                return (ImportElementKind::Task, None);
            }
            if in_dir(&["decisions"]) || in_dir(&["archive", "decisions"]) {
                return (ImportElementKind::Decision, None);
            }
            if in_dir(&["docs"]) {
                return (
                    ImportElementKind::Document,
                    Some(rest_original[1..].join("/")),
                );
            }
            if in_dir(&["archive", "docs"]) {
                return (
                    ImportElementKind::Document,
                    Some(rest_original[2..].join("/")),
                );
            }
            if in_dir(&["milestones"]) || in_dir(&["archive", "milestones"]) {
                return (ImportElementKind::Milestone, None);
            }
        }
        return (ImportElementKind::File, None);
    }
    if lower.iter().any(|segment| segment == "skills")
        || lower.last().is_some_and(|name| name == "skill.md")
    {
        return (ImportElementKind::Skill, None);
    }
    if lower
        .last()
        .is_some_and(|name| INSTRUCTION_FILE_NAMES.contains(&name.as_str()))
    {
        return (ImportElementKind::Instruction, None);
    }
    if IMPORT_SCRIPT_EXTENSIONS.contains(&extension) || (executable && extension.is_empty()) {
        return (ImportElementKind::Script, None);
    }
    (ImportElementKind::File, None)
}

fn display_join(prefix: &str, rel: &str) -> String {
    if prefix.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        prefix.trim_end_matches('/').to_string()
    } else {
        format!("{}/{rel}", prefix.trim_end_matches('/'))
    }
}

/// Walks one tree read-only, appending raw elements. Symlinks are
/// never followed, excluded directories are pruned as one element,
/// and `prune_abs` keeps subtrees owned by another inventory level
/// (workspace records or member projects) out of this walk.
#[allow(clippy::too_many_arguments)]
fn collect_import_tree(
    base: &Path,
    display_prefix: &str,
    backlog_rel: &str,
    origin: &str,
    prune_abs: &[PathBuf],
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    let mut stack: Vec<PathBuf> = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(&dir)
            .map_err(|error| import_io(&dir, &error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| import_io(&dir, &error))?;
        entries.sort_by_key(|entry| entry.file_name());
        // Visit subdirectories in reverse so files are still
        // processed in name order within each directory; final
        // element order is sorted by path before any report use.
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for entry in &entries {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| import_io(&path, &error))?;
            let base_rel = relative_forward(base, &path);
            let display = display_join(display_prefix, &base_rel);
            if file_type.is_symlink() {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "symlink: target not followed".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if IMPORT_EXCLUDED_DIRS.contains(&name.as_str()) {
                    out.push(RawElement {
                        element: ImportElement {
                            origin: origin.to_string(),
                            kind: ImportElementKind::File,
                            id: display.clone(),
                            path: display,
                            fingerprint: None,
                            assignment: ImportAssignment::Excluded,
                            reason: format!(
                                "excluded directory: {name} is version-control or generated output, not import source"
                            ),
                        },
                        base_rel,
                        task: None,
                        decision: None,
                        milestone_title: None,
                        document_rel: None,
                    });
                    continue;
                }
                let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if prune_abs.contains(&canonical) {
                    continue;
                }
                subdirs.push(path);
                continue;
            }
            if !file_type.is_file() {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "special file: not regular import source".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            if base_rel == ".git" {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "git worktree pointer: not import source".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            let bytes = fs::read(&path).map_err(|error| import_io(&path, &error))?;
            let fingerprint = crate::locks::sha256_hex(&bytes);
            let executable = {
                #[cfg(unix)]
                {
                    entry
                        .metadata()
                        .map(|meta| meta.mode() & 0o111 != 0)
                        .unwrap_or(false)
                }
                #[cfg(not(unix))]
                {
                    false
                }
            };
            let (kind, document_rel) = classify_import_kind(&base_rel, backlog_rel, executable);
            let private = is_private_path(&base_rel);
            let (assignment, reason) = if private {
                (
                    ImportAssignment::PrivateReference,
                    "private artifact: identified by path and fingerprint only, content not included"
                        .to_string(),
                )
            } else {
                (ImportAssignment::Source, source_reason(kind).to_string())
            };
            let mut task = None;
            let mut decision = None;
            let mut milestone_title = None;
            let content = if assignment == ImportAssignment::Source && kind.is_record() {
                Some(String::from_utf8_lossy(&bytes).into_owned())
            } else {
                None
            };
            let id = match kind {
                ImportElementKind::Task => {
                    let parsed = content
                        .as_deref()
                        .and_then(|text| crate::task::parse_task(text, Some(&path)).ok());
                    let parsed_id = parsed.as_ref().map(|task| task.id.clone());
                    task = parsed;
                    parsed_id
                        .filter(|value| {
                            !value.trim().is_empty() && value.chars().any(|ch| ch.is_ascii_digit())
                        })
                        .or_else(|| {
                            content
                                .as_deref()
                                .and_then(|text| import_frontmatter_scalar(text, "id"))
                        })
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                ImportElementKind::Decision => {
                    let parsed = content
                        .as_deref()
                        .and_then(|text| crate::decisions::parse_decision(text).ok());
                    let parsed_id = parsed.as_ref().map(|decision| decision.id.clone());
                    decision = parsed;
                    parsed_id
                        .filter(|value| {
                            !value.trim().is_empty() && value.chars().any(|ch| ch.is_ascii_digit())
                        })
                        .or_else(|| {
                            content
                                .as_deref()
                                .and_then(|text| import_frontmatter_scalar(text, "id"))
                        })
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                ImportElementKind::Document => content
                    .as_deref()
                    .and_then(|text| import_frontmatter_scalar(text, "id"))
                    .filter(|value| !value.trim().is_empty())
                    .or_else(|| document_rel.clone())
                    .unwrap_or_else(|| display.clone()),
                ImportElementKind::Milestone => {
                    milestone_title = content
                        .as_deref()
                        .and_then(|text| import_frontmatter_scalar(text, "title"));
                    content
                        .as_deref()
                        .and_then(|text| import_frontmatter_scalar(text, "id"))
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                _ => display.clone(),
            };
            out.push(RawElement {
                element: ImportElement {
                    origin: origin.to_string(),
                    kind,
                    id,
                    path: display,
                    fingerprint: Some(fingerprint),
                    assignment,
                    reason,
                },
                base_rel,
                task,
                decision,
                milestone_title,
                document_rel,
            });
        }
        for subdir in subdirs.iter().rev() {
            stack.push(subdir.clone());
        }
    }
    Ok(())
}

fn sort_raw_elements(elements: &mut [RawElement]) {
    elements.sort_by(|left, right| {
        left.element
            .path
            .cmp(&right.element.path)
            .then_with(|| left.element.kind.as_str().cmp(right.element.kind.as_str()))
            .then_with(|| left.element.id.cmp(&right.element.id))
    });
}

fn inventory_fingerprint(revision: &SourceRevision, elements: &[RawElement]) -> String {
    let mut material = format!(
        "commit={}\nbranch={}\ndirty={:?}\n",
        revision.commit.as_deref().unwrap_or("-"),
        revision.branch.as_deref().unwrap_or("-"),
        revision.dirty
    );
    for raw in elements {
        let element = &raw.element;
        material.push_str(&format!(
            "{}|{}|{}|{}|{}|{}\n",
            element.origin,
            element.kind.as_str(),
            element.id,
            element.path,
            element.fingerprint.as_deref().unwrap_or("-"),
            element.assignment.as_str()
        ));
    }
    crate::locks::sha256_hex(material.as_bytes())
}

fn finish_inventory(revision: SourceRevision, mut elements: Vec<RawElement>) -> Inventory {
    sort_raw_elements(&mut elements);
    let fingerprint = inventory_fingerprint(&revision, &elements);
    Inventory {
        revision,
        elements,
        fingerprint,
    }
}

/// Inventories one project tree. A backlog folder outside the
/// project root (only reachable through unusual resolution) is
/// walked separately under its configured name.
fn inventory_project_elements(
    base: &Path,
    display_prefix: &str,
    origin: &str,
    context: &crate::project::ProjectContext,
    prune_abs: &[PathBuf],
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    match context.backlog_path.strip_prefix(base) {
        Ok(relative) => collect_import_tree(
            base,
            display_prefix,
            &forward_path(relative),
            origin,
            prune_abs,
            out,
        ),
        Err(_) => {
            let backlog_canonical = fs::canonicalize(&context.backlog_path)
                .unwrap_or_else(|_| context.backlog_path.clone());
            collect_import_tree(
                base,
                display_prefix,
                "__outside_backlog__",
                origin,
                &[backlog_canonical.clone()],
                out,
            )?;
            let prefix = format!(
                "{}{}/",
                display_prefix,
                context.backlog_dir_name.trim_end_matches('/')
            );
            collect_import_tree(&context.backlog_path, &prefix, "", origin, &[], out)
        }
    }
}

fn inventory_workspace_elements(
    root: &Path,
    workspace_file: &Path,
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    let parsed = read_workspace_file(workspace_file).map_err(ImportPreviewError::InvalidInput)?;
    let records_path = root.join(&parsed.records_directory);
    let mut prune_abs: Vec<PathBuf> = Vec::new();
    if let Ok(canonical) = fs::canonicalize(&records_path) {
        prune_abs.push(canonical);
    }
    for project in &parsed.projects {
        if let Ok(canonical) = fs::canonicalize(&project.path) {
            prune_abs.push(canonical);
        }
    }
    // Root-level files (manifest included) outside the records
    // store and member checkouts, owned by no member inventory.
    collect_import_tree(
        root,
        "",
        &parsed.records_directory,
        "workspace",
        &prune_abs,
        out,
    )?;
    if records_path.is_dir() {
        let prefix = format!("{}/", parsed.records_directory.trim_end_matches('/'));
        collect_import_tree(&records_path, &prefix, "", "workspace", &[], out)?;
    }
    for project in &parsed.projects {
        let origin = project.id.clone();
        if let Some(error) = &project.error {
            out.push(RawElement {
                element: ImportElement {
                    origin: origin.clone(),
                    kind: ImportElementKind::File,
                    id: project.id.clone(),
                    path: project.id.clone(),
                    fingerprint: None,
                    assignment: ImportAssignment::Excluded,
                    reason: format!("workspace project cannot be read: {error}"),
                },
                base_rel: project.id.clone(),
                task: None,
                decision: None,
                milestone_title: None,
                document_rel: None,
            });
            continue;
        }
        match open_project_readonly(&project.path) {
            Ok(context) => {
                let prefix = format!("{}/", project.id);
                inventory_project_elements(&project.path, &prefix, &origin, &context, &[], out)?;
            }
            Err(message) => {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.clone(),
                        kind: ImportElementKind::File,
                        id: project.id.clone(),
                        path: project.id.clone(),
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: format!("workspace project cannot be read: {message}"),
                    },
                    base_rel: project.id.clone(),
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
            }
        }
    }
    Ok(())
}

/// Inventories a Backlog.md 2.x multiproject root: its own records plus
/// every configured mount, each under its own origin and tree-path
/// prefix, pruning member directories from the root walk so no record is
/// inventoried twice. Members are opened read-only and never written.
fn inventory_backlogmd_v2_elements(
    base: &Path,
    origin_root: &str,
    context: &crate::project::ProjectContext,
    workspace: &BacklogMd2xWorkspace,
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    // Canonical member directories, indexed like workspace.projects.
    let member_dirs: Vec<Option<PathBuf>> = workspace
        .projects
        .iter()
        .map(|project| {
            if project.error.is_none() {
                fs::canonicalize(&project.path)
                    .ok()
                    .or_else(|| Some(project.path.clone()))
            } else {
                None
            }
        })
        .collect();
    let prune_abs: Vec<PathBuf> = member_dirs.iter().flatten().cloned().collect();
    inventory_project_elements(base, "", origin_root, context, &prune_abs, out)?;
    for (index, project) in workspace.projects.iter().enumerate() {
        if let Some(error) = &project.error {
            out.push(RawElement {
                element: ImportElement {
                    origin: project.id.clone(),
                    kind: ImportElementKind::File,
                    id: project.id.clone(),
                    path: project.tree_path.clone(),
                    fingerprint: None,
                    assignment: ImportAssignment::Excluded,
                    reason: format!("workspace project cannot be read: {error}"),
                },
                base_rel: project.tree_path.clone(),
                task: None,
                decision: None,
                milestone_title: None,
                document_rel: None,
            });
            continue;
        }
        match open_project_readonly(&project.path) {
            Ok(member) => {
                let prefix = format!("{}/", project.tree_path);
                // Nested mounts live inside their parent member's tree: prune
                // descendant mounts from this walk so every file is inventoried
                // once, under the deepest mount's own origin and tree path.
                let descendant_prunes: Vec<PathBuf> = member_dirs
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .filter_map(|(_, other)| other.clone())
                    .filter(|other| {
                        member_dirs[index].as_ref().is_some_and(|member_dir| {
                            other != member_dir && other.starts_with(member_dir)
                        })
                    })
                    .collect();
                inventory_project_elements(
                    &project.path,
                    &prefix,
                    &project.id,
                    &member,
                    &descendant_prunes,
                    out,
                )?;
            }
            Err(message) => {
                out.push(RawElement {
                    element: ImportElement {
                        origin: project.id.clone(),
                        kind: ImportElementKind::File,
                        id: project.id.clone(),
                        path: project.tree_path.clone(),
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: format!("workspace project cannot be read: {message}"),
                    },
                    base_rel: project.tree_path.clone(),
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
            }
        }
    }
    Ok(())
}

fn inventory_root(root: &Path) -> Result<Inventory, ImportPreviewError> {
    if !root.is_dir() {
        return Err(ImportPreviewError::InvalidInput(format!(
            "root does not exist or is not a directory: {}",
            root.display()
        )));
    }
    let canonical = fs::canonicalize(root).map_err(|error| import_io(root, &error))?;
    let workspace_file = workspace_file_at(&canonical).map_err(ImportPreviewError::InvalidInput)?;
    let project = open_project_readonly(&canonical);
    let mut elements: Vec<RawElement> = Vec::new();
    if let Ok(context) = &project {
        match read_backlogmd_v2_workspace(&canonical).map_err(ImportPreviewError::InvalidInput)? {
            Some(workspace) => inventory_backlogmd_v2_elements(
                &canonical,
                "source",
                context,
                &workspace,
                &mut elements,
            )?,
            None => {
                inventory_project_elements(&canonical, "", "source", context, &[], &mut elements)?
            }
        }
    } else if let Some(file) = &workspace_file {
        inventory_workspace_elements(&canonical, file, &mut elements)?;
    } else {
        let detail = project
            .err()
            .unwrap_or_else(|| "no readable backlog configuration".to_string());
        return Err(ImportPreviewError::InvalidInput(format!(
            "{} is neither a backlog project nor a workspace root: {detail}",
            canonical.display()
        )));
    }
    Ok(finish_inventory(source_revision_at(&canonical), elements))
}

/// Inventories a destination tree leniently: a backlog project or
/// workspace when it already is one, otherwise the plain tree as
/// generic files (the shape of a product checkout that has no
/// backlog project yet). An absent destination inventories as an
/// empty, specially fingerprinted tree so creating it later is
/// detected as drift instead of silently matching.
fn inventory_destination(root: &Path) -> Result<Inventory, ImportPreviewError> {
    if !root.exists() {
        return Ok(Inventory {
            revision: SourceRevision {
                commit: None,
                branch: None,
                dirty: None,
            },
            elements: Vec::new(),
            fingerprint: crate::locks::sha256_hex(b"import-preview-absent-destination"),
        });
    }
    if !root.is_dir() {
        return Err(ImportPreviewError::InvalidInput(format!(
            "destination does not exist or is not a directory: {}",
            root.display()
        )));
    }
    let canonical = fs::canonicalize(root).map_err(|error| import_io(root, &error))?;
    let workspace_file = workspace_file_at(&canonical).map_err(ImportPreviewError::InvalidInput)?;
    let project = open_project_readonly(&canonical);
    let mut elements: Vec<RawElement> = Vec::new();
    if let Ok(context) = &project {
        match read_backlogmd_v2_workspace(&canonical).map_err(ImportPreviewError::InvalidInput)? {
            Some(workspace) => inventory_backlogmd_v2_elements(
                &canonical,
                "source",
                context,
                &workspace,
                &mut elements,
            )?,
            None => {
                inventory_project_elements(&canonical, "", "source", context, &[], &mut elements)?
            }
        }
    } else if let Some(file) = &workspace_file {
        inventory_workspace_elements(&canonical, file, &mut elements)?;
    } else {
        collect_import_tree(
            &canonical,
            "",
            "__outside_backlog__",
            "source",
            &[],
            &mut elements,
        )?;
    }
    Ok(finish_inventory(source_revision_at(&canonical), elements))
}

fn preview_fingerprint(source: &Inventory, destination: Option<&Inventory>) -> String {
    let destination_part = destination
        .map(|inventory| inventory.fingerprint.clone())
        .unwrap_or_else(|| "-".to_string());
    crate::locks::sha256_hex(
        format!(
            "schema={}\nsource={}\ndestination={}\n",
            IMPORT_PREVIEW_SCHEMA_VERSION, source.fingerprint, destination_part
        )
        .as_bytes(),
    )
}

fn normalized_id_key(kind: ImportElementKind, id: &str) -> String {
    let trimmed = id.trim();
    if kind == ImportElementKind::Task {
        crate::task::canonical_task_id(trimmed, "task").to_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

fn task_reference_resolves(target: &str, task_ids: &[String]) -> bool {
    task_ids.iter().any(|candidate| {
        let prefix =
            crate::task::extract_any_prefix(candidate).unwrap_or_else(|| "task".to_string());
        crate::task::task_ids_equal(target, candidate, &prefix)
    })
}

fn milestone_key_of(value: &str) -> String {
    let trimmed = value.trim().to_lowercase();
    let digits = trimmed
        .strip_prefix("m-")
        .filter(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
        .or_else(|| {
            trimmed
                .chars()
                .all(|ch| ch.is_ascii_digit())
                .then_some(trimmed.as_str())
        });
    match digits {
        Some(digits) => {
            let canonical = digits.trim_start_matches('0');
            format!("m-{}", if canonical.is_empty() { "0" } else { canonical })
        }
        None => trimmed,
    }
}

/// Redacts URL userinfo so a credential-bearing reference can enter
/// the report without publishing its secret.
fn redact_url_userinfo(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let authority_start = scheme_end + 3;
    let authority_end = raw[authority_start..]
        .find('/')
        .map(|index| authority_start + index)
        .unwrap_or(raw.len());
    let authority = &raw[authority_start..authority_end];
    match authority.rfind('@') {
        Some(at) => format!(
            "{}redacted{}",
            &raw[..authority_start],
            &raw[authority_start + at..]
        ),
        None => raw.to_string(),
    }
}

fn is_external_reference(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    raw.contains("://")
        || lower.starts_with("git@")
        || lower.starts_with("hrn:")
        || lower.starts_with("mailto:")
        || lower.starts_with("ssh:")
}

/// Resolves one path-like reference against inventoried relative
/// paths. Returns the displayed target, external flag and verdict.
fn resolve_file_reference(raw: &str, file_paths: &BTreeSet<String>) -> (String, bool, bool) {
    let trimmed = raw.trim();
    if is_external_reference(trimmed) {
        return (redact_url_userinfo(trimmed), true, true);
    }
    if Path::new(trimmed).is_absolute() {
        let base_name = Path::new(trimmed)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "redacted".to_string());
        return (base_name, true, true);
    }
    let normalized = trimmed
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();
    // References written against a workspace parent (`../sibling/x`)
    // resolve lexically against a tree root too: try the path with
    // its leading `../` segments stripped, and with the first
    // remaining segment (the sibling tree name) dropped.
    let mut candidates: Vec<String> = vec![normalized.clone()];
    let stripped = normalized.trim_start_matches("../").to_string();
    if stripped != normalized {
        candidates.push(stripped.clone());
        if let Some(slash) = stripped.find('/') {
            candidates.push(stripped[slash + 1..].to_string());
        }
    }
    let resolved = candidates
        .iter()
        .any(|candidate| file_paths.contains(&candidate.to_lowercase()));
    (normalized, false, resolved)
}

fn build_import_links(source: &[RawElement], destination: Option<&Inventory>) -> Vec<ImportLink> {
    let task_ids: Vec<String> = source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Task)
        .map(|raw| raw.element.id.clone())
        .collect();
    let decision_ids: BTreeSet<String> = source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Decision)
        .map(|raw| raw.element.id.trim().to_lowercase())
        .collect();
    let mut document_keys: BTreeSet<String> = BTreeSet::new();
    for raw in source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Document)
    {
        document_keys.insert(raw.element.id.trim().to_lowercase());
        document_keys.insert(raw.element.path.trim().to_lowercase());
        document_keys.insert(raw.base_rel.trim().to_lowercase());
        if let Some(document_rel) = &raw.document_rel {
            document_keys.insert(document_rel.trim().to_lowercase());
        }
    }
    let mut milestone_keys: BTreeSet<String> = BTreeSet::new();
    for raw in source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Milestone)
    {
        milestone_keys.insert(milestone_key_of(&raw.element.id));
        if let Some(title) = &raw.milestone_title {
            milestone_keys.insert(milestone_key_of(title));
        }
    }
    let mut file_paths: BTreeSet<String> = BTreeSet::new();
    for raw in source {
        file_paths.insert(raw.base_rel.to_lowercase());
        file_paths.insert(raw.element.path.to_lowercase());
    }
    if let Some(destination) = destination {
        for raw in &destination.elements {
            file_paths.insert(raw.base_rel.to_lowercase());
            file_paths.insert(raw.element.path.to_lowercase());
        }
    }
    let mut links: BTreeMap<(String, String, String), ImportLink> = BTreeMap::new();
    let mut push = |from: &RawElement,
                    kind: ImportLinkKind,
                    target: String,
                    external: bool,
                    resolved: bool| {
        let key = (
            from.element.path.clone(),
            kind.as_str().to_string(),
            target.clone(),
        );
        links.entry(key).or_insert_with(|| ImportLink {
            from_id: from.element.id.clone(),
            from_path: from.element.path.clone(),
            kind,
            target,
            external,
            resolved,
        });
    };
    for raw in source {
        if let Some(task) = &raw.task {
            for dependency in &task.dependencies {
                let resolved = task_reference_resolves(dependency, &task_ids);
                push(
                    raw,
                    ImportLinkKind::Dependency,
                    dependency.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(parent) = &task.parent_task_id {
                let resolved = task_reference_resolves(parent, &task_ids);
                push(
                    raw,
                    ImportLinkKind::ParentTask,
                    parent.clone(),
                    false,
                    resolved,
                );
            }
            for subtask in &task.subtasks {
                let resolved = task_reference_resolves(subtask, &task_ids);
                push(
                    raw,
                    ImportLinkKind::Subtask,
                    subtask.clone(),
                    false,
                    resolved,
                );
            }
            for documentation in &task.documentation {
                let normalized = documentation.replace('\\', "/");
                let resolved = document_keys.contains(&normalized.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Documentation,
                    documentation.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(milestone) = &task.milestone {
                let resolved = milestone_keys.contains(&milestone_key_of(milestone));
                push(
                    raw,
                    ImportLinkKind::Milestone,
                    milestone.clone(),
                    false,
                    resolved,
                );
            }
            for question in &task.questions {
                for decision_id in [&question.decision_id, &question.pending_decision_id]
                    .into_iter()
                    .flatten()
                {
                    let resolved = decision_ids.contains(&decision_id.trim().to_lowercase());
                    push(
                        raw,
                        ImportLinkKind::Decision,
                        decision_id.clone(),
                        false,
                        resolved,
                    );
                }
            }
            for decision_id in task.question_decision_links.values() {
                let resolved = decision_ids.contains(&decision_id.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Decision,
                    decision_id.clone(),
                    false,
                    resolved,
                );
            }
            for reference in &task.references {
                let (target, external, resolved) = resolve_file_reference(reference, &file_paths);
                let kind = if external {
                    ImportLinkKind::ExternalReference
                } else {
                    ImportLinkKind::FileReference
                };
                push(raw, kind, target, external, resolved);
            }
            for modified in &task.modified_files {
                let (target, external, resolved) = resolve_file_reference(modified, &file_paths);
                let kind = if external {
                    ImportLinkKind::ExternalReference
                } else {
                    ImportLinkKind::ModifiedFile
                };
                push(raw, kind, target, external, resolved);
            }
        }
        if let Some(decision) = &raw.decision {
            if let Some(superseded) = &decision.superseded_by {
                let resolved = decision_ids.contains(&superseded.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Decision,
                    superseded.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(source_question) = &decision.source_question {
                let resolved = task_reference_resolves(&source_question.task_id, &task_ids);
                push(
                    raw,
                    ImportLinkKind::DecisionSourceTask,
                    source_question.task_id.clone(),
                    false,
                    resolved,
                );
            }
        }
    }
    let mut resolved_links: Vec<ImportLink> = links.into_values().collect();
    resolved_links.sort_by(|left, right| {
        left.from_path
            .cmp(&right.from_path)
            .then_with(|| left.kind.as_str().cmp(right.kind.as_str()))
            .then_with(|| left.target.cmp(&right.target))
            .then_with(|| left.from_id.cmp(&right.from_id))
    });
    resolved_links
}

fn collision_entry(origin: &str, raw: &RawElement) -> ImportCollisionEntry {
    ImportCollisionEntry {
        origin: if origin == "destination" && raw.element.origin == "source" {
            "destination".to_string()
        } else if origin == "destination" {
            format!("destination:{}", raw.element.origin)
        } else {
            raw.element.origin.clone()
        },
        path: raw.element.path.clone(),
        id: raw.element.id.clone(),
        fingerprint: raw.element.fingerprint.clone(),
    }
}

fn build_import_collisions(
    source: &[RawElement],
    destination: Option<&Inventory>,
) -> Vec<ImportCollision> {
    let mut collisions: Vec<ImportCollision> = Vec::new();
    let mut by_id: BTreeMap<(String, String), Vec<&RawElement>> = BTreeMap::new();
    let mut by_fingerprint: BTreeMap<String, Vec<&RawElement>> = BTreeMap::new();
    for raw in source.iter().filter(|raw| {
        raw.element.kind.is_record() && raw.element.assignment == ImportAssignment::Source
    }) {
        let id_key = normalized_id_key(raw.element.kind, &raw.element.id);
        by_id
            .entry((raw.element.kind.as_str().to_string(), id_key))
            .or_default()
            .push(raw);
        if let Some(fingerprint) = &raw.element.fingerprint {
            by_fingerprint
                .entry(fingerprint.clone())
                .or_default()
                .push(raw);
        }
    }
    for ((kind, id_key), group) in &by_id {
        if group.len() > 1 {
            let mut entries: Vec<ImportCollisionEntry> = group
                .iter()
                .map(|raw| collision_entry("source", raw))
                .collect();
            entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
            collisions.push(ImportCollision {
                kind: ImportCollisionKind::DuplicateId,
                key: format!("{kind}:{id_key}"),
                entries,
            });
        }
    }
    for (fingerprint, group) in &by_fingerprint {
        let distinct_ids: BTreeSet<String> = group
            .iter()
            .map(|raw| normalized_id_key(raw.element.kind, &raw.element.id))
            .collect();
        if group.len() > 1 && distinct_ids.len() > 1 {
            let mut entries: Vec<ImportCollisionEntry> = group
                .iter()
                .map(|raw| collision_entry("source", raw))
                .collect();
            entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
            collisions.push(ImportCollision {
                kind: ImportCollisionKind::DuplicateFingerprint,
                key: fingerprint.clone(),
                entries,
            });
        }
    }
    if let Some(destination) = destination {
        let mut destination_by_id: BTreeMap<(String, String), Vec<&RawElement>> = BTreeMap::new();
        for raw in destination.elements.iter().filter(|raw| {
            raw.element.kind.is_record() && raw.element.assignment == ImportAssignment::Source
        }) {
            let id_key = normalized_id_key(raw.element.kind, &raw.element.id);
            destination_by_id
                .entry((raw.element.kind.as_str().to_string(), id_key))
                .or_default()
                .push(raw);
        }
        for ((kind, id_key), source_group) in &by_id {
            let Some(destination_group) = destination_by_id.get(&(kind.clone(), id_key.clone()))
            else {
                continue;
            };
            let conflicts = source_group.iter().any(|source_raw| {
                destination_group.iter().any(|destination_raw| {
                    source_raw.element.fingerprint != destination_raw.element.fingerprint
                })
            });
            if conflicts {
                let mut entries: Vec<ImportCollisionEntry> = source_group
                    .iter()
                    .map(|raw| collision_entry("source", raw))
                    .chain(
                        destination_group
                            .iter()
                            .map(|raw| collision_entry("destination", raw)),
                    )
                    .collect();
                entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
                collisions.push(ImportCollision {
                    kind: ImportCollisionKind::DestinationConflict,
                    key: format!("{kind}:{id_key}"),
                    entries,
                });
            }
        }
    }
    collisions.sort_by(|left, right| {
        left.kind
            .as_str()
            .cmp(right.kind.as_str())
            .then_with(|| left.key.cmp(&right.key))
    });
    collisions
}
