//! Managed local project living outside any Git tree (HDB-70 / DIST-LOC1).
//!
//! A local project keeps its task documents as Markdown files plus the
//! operation journal ([`SqliteOperationStore`]) under one personal
//! directory chosen by the caller - in the composed product that is
//! `<data_home>/hodei/boards/projects/<slug>` from
//! `BoardsDirs::managed_project_path` (DIST-CTX2), never inside a
//! repository: creating and editing need no server and write no file
//! into a checkout, and reopening the same directory after a restart
//! recovers every note, criterion and identifier.
//!
//! Storage decision (measured minimum for these criteria): the full
//! Markdown document is the stored record, one file per task under
//! `tasks/`, kept verbatim so unknown frontmatter and unknown body
//! sections survive edits, export and reimport untouched. The SQLite
//! journal beside them records who prepared and confirmed each
//! mutation; losing the journal loses confirmation evidence, never
//! task content. One SQLite file per project (not per account) keeps
//! each project's authority, replica and cache clearly separate:
//!
//! - **Authority** is the declared [`SourceProfile`] fixed in the
//!   `project.toml` manifest at creation. It never changes
//!   automatically: export and import are data movement, not an
//!   authority change, and reopening a project whose manifest names a
//!   different source or profile is still the same single authority -
//!   there are never two active authorities over one register.
//! - **Replica** is the `tasks/` Markdown beside the journal: the
//!   boards-side copy that export publishes from and import refreshes.
//! - **Cache** is nothing here: no derived state is kept that a
//!   rebuild could not reproduce from `tasks/` plus the journal, so
//!   there is no cache role to confuse with authority.
//!
//! Offline conservation (HDB-74 / DIST-SYN2): preparation persists
//! the document body with its destination in the journal transaction,
//! so a kill between prepare and the replica write (or between the
//! write and a `ServiceManaged` confirm) leaves the change recoverable
//! from the local queue alone. [`LocalProject::recover_pending`]
//! replays those bodies to their files - and completes the
//! `ServiceManaged` confirmations the crash interrupted - without
//! ever guessing an indeterminate outcome.
//!
//! Confirmation follows the journal profile exactly: for
//! [`SourceProfile::ServiceManaged`] Boards itself confirms by
//! advancing its durable ref (`boards:<n>`, publication left
//! `pending` until the caller separately publishes an export); for
//! [`SourceProfile::ExternalRemote`] a mutation stays `Prepared`
//! until the caller presents the Git commit and ref value it
//! observed on the external remote ([`LocalProject::confirm_git_ref`]),
//! so Boards records the Git confirmation and never fabricates one.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::journal::{
    canonical_source_key, check_actor, check_ref_value, payload_hash, ActorProvenance,
    AuditOutboxEvent, ConfirmOperation, OpStoreError, OperationRecord, OperationState,
    OperationStore, PrepareOperation, Receipt, SourceProfile, WriterLease,
};
use crate::sqlite::SqliteOperationStore;

/// Default ref a local project confirms against.
pub const DEFAULT_REF_NAME: &str = "refs/heads/main";
/// Default task identifier prefix.
pub const DEFAULT_TASK_PREFIX: &str = "TASK";
/// Status assigned when a creation does not name one (first default).
pub const DEFAULT_STATUS: &str = "To Do";

const MANIFEST_FILE: &str = "project.toml";
const DATABASE_FILE: &str = "boards.db";
const TASKS_DIR: &str = "tasks";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Parameters for creating a managed local project.
#[derive(Debug, Clone)]
pub struct LocalProjectParams {
    /// Single-segment project slug (directory name below `projects/`).
    pub slug: String,
    /// Canonical source HRN (`BacklogSource` identity).
    pub source_key: String,
    /// Confirmation profile; fixed for the life of the project.
    pub profile: SourceProfile,
    /// Ref under coordination; `None` uses [`DEFAULT_REF_NAME`].
    pub ref_name: Option<String>,
    /// Task ID prefix; `None` uses [`DEFAULT_TASK_PREFIX`].
    pub task_prefix: Option<String>,
    /// Declared writer identity journaled with every mutation.
    pub writer_id: String,
}

/// One acceptance-criterion or checklist entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistEntry {
    /// Criterion text (single line).
    pub text: String,
    /// Whether the entry is checked.
    pub checked: bool,
}

impl ChecklistEntry {
    /// Creates an entry with explicit checked state.
    #[must_use]
    pub fn new(text: impl Into<String>, checked: bool) -> Self {
        Self {
            text: text.into(),
            checked,
        }
    }
}

impl From<&str> for ChecklistEntry {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_string(),
            checked: false,
        }
    }
}

impl From<String> for ChecklistEntry {
    fn from(text: String) -> Self {
        Self {
            text,
            checked: false,
        }
    }
}

/// Input for creating a task in a local project.
#[derive(Debug, Clone, Default)]
pub struct NewTask {
    /// Task title (required, non-empty).
    pub title: String,
    /// Requested status; `None` uses [`DEFAULT_STATUS`].
    pub status: Option<String>,
    /// Description body.
    pub description: Option<String>,
    /// Implementation notes body.
    pub notes: Option<String>,
    /// Acceptance criteria, in order.
    pub acceptance_criteria: Vec<ChecklistEntry>,
    /// Dependencies, as existing task IDs.
    pub dependencies: Vec<String>,
}

/// Input for editing a task; absent fields keep the current value.
#[derive(Debug, Clone, Default)]
pub struct TaskEdit {
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacement description body.
    pub description: Option<String>,
    /// Replacement implementation notes body.
    pub notes: Option<String>,
    /// Replacement acceptance criteria.
    pub acceptance_criteria: Option<Vec<ChecklistEntry>>,
    /// Replacement dependencies, as existing task IDs.
    pub dependencies: Option<Vec<String>>,
}

/// A task read back from a local project, with its full document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshot {
    /// Task identifier as stored.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Direct dependency IDs as stored.
    pub dependencies: Vec<String>,
    /// Description section content, when present and non-empty.
    pub description: Option<String>,
    /// Implementation notes section content, when present and non-empty.
    pub notes: Option<String>,
    /// Acceptance criteria in document order.
    pub acceptance_criteria: Vec<ChecklistEntry>,
    /// Full Markdown document, verbatim.
    pub document: String,
}

/// One row of a local project listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummary {
    /// Task identifier as stored.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Direct dependency IDs as stored.
    pub dependencies: Vec<String>,
}

/// Authority identity of one local project, as fixed in its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAuthority {
    /// Project root directory.
    pub root: PathBuf,
    /// Project slug.
    pub slug: String,
    /// Canonical source HRN.
    pub source_key: String,
    /// Declared confirmation profile.
    pub profile: SourceProfile,
    /// Ref under coordination.
    pub ref_name: String,
    /// Task ID prefix.
    pub task_prefix: String,
}

/// Outcome of exporting a local project to a Markdown tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// Directory the tree was written to (`<target>/tasks/*.md`).
    pub directory: PathBuf,
    /// Exported task IDs, in listing order.
    pub task_ids: Vec<String>,
}

/// Outcome of importing a Markdown tree, per task identifier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Identifiers created by this import.
    pub created: Vec<String>,
    /// Identifiers whose stored document was replaced.
    pub updated: Vec<String>,
    /// Identifiers already stored byte-identical (no duplicate made).
    pub unchanged: Vec<String>,
}

/// Failure of a local-project call. Every variant is returned to the
/// caller; user input never causes a panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalProjectError {
    /// Input does not satisfy the local-project contract.
    InvalidInput(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
    /// The project manifest exists but is invalid.
    Manifest {
        /// Manifest path.
        path: String,
        /// Why it was rejected.
        message: String,
    },
    /// A project already exists at the root; create refuses to adopt it.
    ProjectExists {
        /// Root that already holds a project.
        root: String,
    },
    /// No project manifest exists at the root.
    ProjectNotFound {
        /// Root that was opened.
        root: String,
    },
    /// No task exists under the given identifier.
    TaskNotFound {
        /// Identifier that was looked up.
        task_id: String,
    },
    /// No journaled operation exists under the given key.
    OperationNotFound {
        /// Idempotency key that was looked up.
        key: String,
    },
    /// A dependency names a task the project does not hold.
    DependencyNotFound {
        /// Missing dependency identifier, as presented.
        task_id: String,
    },
    /// The same task identifier appears twice in one import source.
    DuplicateTaskId {
        /// Duplicated identifier.
        task_id: String,
    },
    /// The operation only applies to the other confirmation profile.
    WrongProfile {
        /// Operation that was attempted.
        operation: &'static str,
        /// Profile the project actually declares.
        actual: SourceProfile,
    },
    /// The operation journal failed.
    Journal(OpStoreError),
}

impl fmt::Display for LocalProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::Manifest { path, message } => {
                write!(f, "invalid project manifest {path}: {message}")
            }
            Self::ProjectExists { root } => write!(f, "a local project already exists at {root}"),
            Self::ProjectNotFound { root } => write!(f, "no local project at {root}"),
            Self::TaskNotFound { task_id } => write!(f, "no task {task_id} in this local project"),
            Self::OperationNotFound { key } => {
                write!(f, "no operation {key} in this local project")
            }
            Self::DependencyNotFound { task_id } => {
                write!(
                    f,
                    "dependency {task_id} does not exist in this local project"
                )
            }
            Self::DuplicateTaskId { task_id } => {
                write!(f, "task {task_id} appears twice in the import source")
            }
            Self::WrongProfile { operation, actual } => {
                write!(
                    f,
                    "{operation} requires the other profile; this project is {actual}"
                )
            }
            Self::Journal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LocalProjectError {}

impl From<OpStoreError> for LocalProjectError {
    fn from(error: OpStoreError) -> Self {
        Self::Journal(error)
    }
}

fn invalid(message: impl Into<String>) -> LocalProjectError {
    LocalProjectError::InvalidInput(message.into())
}

fn io(path: &Path, error: std::io::Error) -> LocalProjectError {
    LocalProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Whether a slug can be one safe directory segment below `projects/`.
/// Mirrors the account-segment rule of the XDG layer, plus the journal
/// rule that no path component may be named `backlog`.
fn valid_slug(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    value != "."
        && value != ".."
        && !value.eq_ignore_ascii_case("backlog")
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// Whether a value can be a task identifier token in a file name.
fn valid_task_id(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

fn validate_prefix(value: &str) -> Result<String, LocalProjectError> {
    let trimmed = value.trim();
    let mut chars = trimmed.chars();
    let well_formed = matches!(chars.next(), Some(first) if first.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'));
    if !well_formed {
        return Err(invalid(format!("invalid task prefix {value:?}")));
    }
    Ok(trimmed.to_ascii_uppercase())
}

fn validate_single_line(value: &str, field: &str) -> Result<String, LocalProjectError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("{field} must not be empty")));
    }
    if trimmed
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch.is_control())
    {
        return Err(invalid(format!("{field} must be a single line")));
    }
    Ok(trimmed.to_string())
}

/// Civil date (proleptic Gregorian) from days since 1970-01-01
/// (Howard Hinnant's algorithm), so no date dependency is needed.
fn ymd_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn today_string() -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    let (year, month, day) = ymd_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Writes `bytes` through a same-directory temp file and rename, so a
/// reader never observes a partial document.
fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), LocalProjectError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".tmp-{}-{}-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "doc".to_string()),
        std::process::id(),
        counter
    ));
    fs::write(&temp, bytes).map_err(|e| io(&temp, e))?;
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io(path, e)
    })
}

fn escape_toml(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => return None,
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// Manifest record fixed at creation: the single authority identity
/// of the project. Reopening reads it back verbatim; nothing rewrites
/// `profile` or `source_key` afterwards.
#[derive(Debug, Clone)]
struct Manifest {
    slug: String,
    source_key: String,
    profile: SourceProfile,
    ref_name: String,
    task_prefix: String,
    writer_id: String,
}

impl Manifest {
    fn render(&self) -> String {
        format!(
            "version = 1\nslug = \"{}\"\nsource_key = \"{}\"\nprofile = \"{}\"\nref_name = \"{}\"\ntask_prefix = \"{}\"\nwriter_id = \"{}\"\n",
            escape_toml(&self.slug),
            escape_toml(&self.source_key),
            self.profile.as_str(),
            escape_toml(&self.ref_name),
            escape_toml(&self.task_prefix),
            escape_toml(&self.writer_id)
        )
    }

    fn parse(content: &str, path: &Path) -> Result<Self, LocalProjectError> {
        let bad = |message: String| LocalProjectError::Manifest {
            path: path.display().to_string(),
            message,
        };
        let mut fields: std::collections::BTreeMap<String, String> = Default::default();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(eq) = line.find('=') else {
                return Err(bad(format!("expected `key = value`, found {line:?}")));
            };
            let key = line[..eq].trim().to_string();
            let raw_value = line[eq + 1..].trim();
            let value = if key == "version" && !raw_value.starts_with('"') {
                raw_value.to_string()
            } else {
                parse_toml_string(raw_value)
                    .ok_or_else(|| bad(format!("value of {key} is not a quoted string")))?
            };
            if fields.insert(key.clone(), value).is_some() {
                return Err(bad(format!("duplicate key {key:?}")));
            }
        }
        if fields.get("version").map(String::as_str) != Some("1") {
            return Err(bad(
                "unsupported or missing manifest version: expected 1".to_string()
            ));
        }
        let mut take = |key: &str| -> Result<String, LocalProjectError> {
            fields
                .remove(key)
                .ok_or_else(|| bad(format!("missing {key}")))
        };
        let slug = take("slug")?;
        let source_key = take("source_key")?;
        let profile_raw = take("profile")?;
        let profile = SourceProfile::parse(&profile_raw)
            .ok_or_else(|| bad(format!("unknown profile {profile_raw:?}")))?;
        Ok(Self {
            slug,
            source_key,
            profile,
            ref_name: take("ref_name")?,
            task_prefix: take("task_prefix")?,
            writer_id: take("writer_id")?,
        })
    }
}

/// Minimal frontmatter view of one stored document.
#[derive(Debug, Clone, Default)]
struct DocView {
    id: String,
    title: String,
    status: String,
    dependencies: Vec<String>,
}

fn unquote_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        inner.replace("''", "'")
    } else {
        trimmed.to_string()
    }
}

/// Splits a document into lines and locates the frontmatter span
/// `(open, close)` (the `---` lines). Returns `None` without one.
fn frontmatter_span(lines: &[String]) -> Option<(usize, usize)> {
    let first = lines.first()?;
    let first = first.strip_prefix('\u{feff}').unwrap_or(first);
    if first.trim_end() != "---" {
        return None;
    }
    for (index, line) in lines.iter().enumerate().skip(1) {
        if line.trim_end() == "---" {
            return Some((0, index));
        }
    }
    None
}

fn parse_dependency_value(lines: &[String], key_index: usize, rest: &str) -> Vec<String> {
    let value = rest.trim();
    if let Some(flow) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return flow
            .split(',')
            .map(unquote_scalar)
            .filter(|item| !item.is_empty())
            .collect();
    }
    if !value.is_empty() {
        return vec![unquote_scalar(value)];
    }
    let mut out = Vec::new();
    let mut index = key_index + 1;
    while index < lines.len() {
        let line = &lines[index];
        let trimmed = line.trim();
        if trimmed.starts_with("- ") || trimmed == "-" {
            if let Some(item) = trimmed.strip_prefix('-') {
                let item = unquote_scalar(item);
                if !item.is_empty() {
                    out.push(item);
                }
            }
            index += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            index += 1;
            continue;
        }
        break;
    }
    out
}

/// Reads the minimal view (id/title/status/dependencies) of a document.
fn parse_view(document: &str, origin: &Path) -> Result<DocView, LocalProjectError> {
    let lines: Vec<String> = document.lines().map(str::to_string).collect();
    let Some((_, close)) = frontmatter_span(&lines) else {
        return Err(invalid(format!(
            "{}: missing frontmatter",
            origin.display()
        )));
    };
    let mut view = DocView::default();
    for index in 1..close {
        let line = &lines[index];
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        let rest = &line[colon + 1..];
        match key {
            "id" => view.id = unquote_scalar(rest),
            "title" => view.title = unquote_scalar(rest),
            "status" => view.status = unquote_scalar(rest),
            "dependencies" => view.dependencies = parse_dependency_value(&lines, index, rest),
            _ => {}
        }
    }
    Ok(view)
}

/// Emits a YAML scalar, quoting when a plain scalar would not round-trip.
fn yaml_scalar(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value.trim() != value
        || value.contains(": ")
        || value.contains(" #")
        || value.starts_with(|c: char| {
            matches!(
                c,
                '!' | '&'
                    | '*'
                    | '?'
                    | '|'
                    | '>'
                    | '%'
                    | '@'
                    | '`'
                    | '"'
                    | '\''
                    | '#'
                    | ','
                    | '['
                    | ']'
                    | '{'
                    | '}'
            )
        })
        || value.starts_with("- ");
    if needs_quote {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn dependency_block(dependencies: &[String]) -> Vec<String> {
    let mut lines = vec!["dependencies:".to_string()];
    for dependency in dependencies {
        lines.push(format!("  - {}", yaml_scalar(dependency)));
    }
    lines
}

/// Replaces (or inserts before the closing delimiter) one scalar
/// frontmatter line, leaving every other line byte-identical.
fn set_frontmatter_scalar(lines: &mut Vec<String>, key: &str, rendered: &str) {
    let Some((_, close)) = frontmatter_span(lines) else {
        return;
    };
    let prefix = format!("{key}:");
    for line in lines.iter_mut().take(close).skip(1) {
        if line.starts_with(&prefix) {
            *line = rendered.to_string();
            return;
        }
    }
    lines.insert(close, rendered.to_string());
}

/// Replaces the `dependencies` block (flow or list form) or inserts it.
fn set_frontmatter_dependencies(lines: &mut Vec<String>, dependencies: &[String]) {
    let Some((_, close)) = frontmatter_span(lines) else {
        return;
    };
    let block = dependency_block(dependencies);
    for index in 1..close {
        if lines[index].starts_with("dependencies:") {
            let rest = lines[index]["dependencies:".len()..].trim_start();
            let mut end = index + 1;
            if rest.is_empty() {
                while end < lines.len() {
                    let line = &lines[end];
                    let trimmed = line.trim();
                    if trimmed.starts_with("- ") || trimmed == "-" {
                        end += 1;
                        continue;
                    }
                    if line.starts_with(' ') || line.starts_with('\t') {
                        end += 1;
                        continue;
                    }
                    break;
                }
            }
            lines.splice(index..end, block);
            return;
        }
    }
    lines.splice(close..close, block);
}

/// Locates a managed section as `(content_start, content_end)` line
/// range: marker-delimited when markers exist, else the legacy
/// `## <heading>` span up to the next heading or the end.
fn section_range(
    lines: &[String],
    begin: &str,
    end: &str,
    heading: &str,
) -> Option<(usize, usize)> {
    let mut begin_at = None;
    for (index, line) in lines.iter().enumerate() {
        if line.trim() == begin {
            begin_at = Some(index);
            break;
        }
    }
    if let Some(start) = begin_at {
        for (index, line) in lines.iter().enumerate().skip(start + 1) {
            if line.trim() == end {
                return Some((start + 1, index));
            }
        }
        return Some((start + 1, lines.len()));
    }
    let heading_line = format!("## {heading}");
    let mut start = None;
    for (index, line) in lines.iter().enumerate() {
        if line.trim_end() == heading_line {
            start = Some(index + 1);
            break;
        }
    }
    let start = start?;
    let mut stop = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start) {
        if line.starts_with("## ") {
            stop = index;
            break;
        }
    }
    Some((start, stop))
}

fn extract_section(lines: &[String], begin: &str, end: &str, heading: &str) -> Option<String> {
    let (start, stop) = section_range(lines, begin, end, heading)?;
    let text = lines[start..stop].join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn parse_criteria(lines: &[String]) -> Vec<ChecklistEntry> {
    let Some((start, stop)) = section_range(
        lines,
        "<!-- AC:BEGIN -->",
        "<!-- AC:END -->",
        "Acceptance Criteria",
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in &lines[start..stop] {
        let trimmed = line.trim();
        for (marker, checked) in [("- [ ]", false), ("- [x]", true), ("- [X]", true)] {
            if let Some(rest) = trimmed.strip_prefix(marker) {
                let text = rest.trim();
                // Marked sections number items (`#1 text`, the
                // Backlog.md form); plain legacy items carry no
                // number. Both read back as the bare criterion text.
                let text = text
                    .strip_prefix('#')
                    .and_then(|after| {
                        let digits = after.chars().take_while(char::is_ascii_digit).count();
                        if digits > 0 {
                            after[digits..].strip_prefix(' ')
                        } else {
                            None
                        }
                    })
                    .unwrap_or(text)
                    .to_string();
                if !text.is_empty() {
                    out.push(ChecklistEntry { text, checked });
                }
                break;
            }
        }
    }
    out
}

fn checklist_lines(entries: &[ChecklistEntry]) -> Vec<String> {
    // Marked sections use the Backlog.md numbered form
    // (`- [ ] #1 text`); a `#n ` prefix already on the text is
    // renumbered rather than duplicated.
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let text = entry.text.trim();
            let text = text
                .strip_prefix('#')
                .and_then(|rest| {
                    let digits = rest.chars().take_while(char::is_ascii_digit).count();
                    if digits > 0 {
                        rest[digits..].strip_prefix(' ')
                    } else {
                        None
                    }
                })
                .unwrap_or(text);
            format!(
                "- [{}] #{} {}",
                if entry.checked { "x" } else { " " },
                index + 1,
                text
            )
        })
        .collect()
}

fn text_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

/// Replaces one managed section's content, or appends the section
/// (heading plus markers) when the document has neither form yet.
/// Unknown sections and frontmatter are never touched.
fn replace_section(
    lines: &mut Vec<String>,
    begin: &str,
    end: &str,
    heading: &str,
    content: &[String],
) {
    if let Some((start, stop)) = section_range(lines, begin, end, heading) {
        lines.splice(start..stop, content.iter().cloned());
        return;
    }
    if !lines.is_empty() && !lines.last().is_some_and(|l| l.is_empty()) {
        lines.push(String::new());
    }
    lines.push(format!("## {heading}"));
    lines.push(begin.to_string());
    lines.extend(content.iter().cloned());
    lines.push(end.to_string());
}

/// Natural order for task identifiers: numeric suffix compares
/// numerically, so `TASK-2` precedes `TASK-10`.
fn compare_task_ids(left: &str, right: &str) -> std::cmp::Ordering {
    fn split(value: &str) -> (&str, u64) {
        let digits_from = value
            .rfind('-')
            .map(|at| at + 1)
            .filter(|at| *at < value.len() && value[*at..].chars().all(|c| c.is_ascii_digit()));
        match digits_from {
            Some(at) => (&value[..at], value[at..].parse::<u64>().unwrap_or(0)),
            None => (value, 0),
        }
    }
    let (lp, ln) = split(left);
    let (rp, rn) = split(right);
    lp.cmp(rp)
        .then_with(|| ln.cmp(&rn))
        .then_with(|| left.cmp(right))
}

fn build_document(
    id: &str,
    title: &str,
    status: &str,
    dependencies: &[String],
    description: Option<&str>,
    criteria: &[ChecklistEntry],
    notes: Option<&str>,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(title)));
    out.push_str(&format!("status: {}\n", yaml_scalar(status)));
    out.push_str(&format!("created_date: {}\n", today_string()));
    if !dependencies.is_empty() {
        for line in dependency_block(dependencies) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push_str("---\n");
    let mut sections: Vec<String> = Vec::new();
    if let Some(text) = description.filter(|t| !t.trim().is_empty()) {
        let mut section = String::from("\n## Description\n\n<!-- SECTION:DESCRIPTION:BEGIN -->\n");
        for line in text_lines(text) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- SECTION:DESCRIPTION:END -->");
        sections.push(section);
    }
    if !criteria.is_empty() {
        let mut section = String::from("\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n");
        for line in checklist_lines(criteria) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- AC:END -->");
        sections.push(section);
    }
    if let Some(text) = notes.filter(|t| !t.trim().is_empty()) {
        let mut section =
            String::from("\n## Implementation Notes\n\n<!-- SECTION:NOTES:BEGIN -->\n");
        for line in text_lines(text) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- SECTION:NOTES:END -->");
        sections.push(section);
    }
    if sections.is_empty() {
        out.push('\n');
    } else {
        out.push_str(&sections.join("\n\n"));
        out.push('\n');
    }
    out
}

/// Applies one preserving edit to a stored document. Owned fields
/// are rewritten in place; unknown frontmatter lines and unknown
/// body sections keep their bytes (line endings normalize to `\n`).
fn apply_edit(document: &str, edit: &TaskEdit) -> String {
    let mut lines: Vec<String> = document.lines().map(str::to_string).collect();
    if let Some(title) = &edit.title {
        set_frontmatter_scalar(
            &mut lines,
            "title",
            &format!("title: {}", yaml_scalar(title)),
        );
    }
    if let Some(status) = &edit.status {
        set_frontmatter_scalar(
            &mut lines,
            "status",
            &format!("status: {}", yaml_scalar(status)),
        );
    }
    if let Some(dependencies) = &edit.dependencies {
        set_frontmatter_dependencies(&mut lines, dependencies);
    }
    set_frontmatter_scalar(
        &mut lines,
        "updated_date",
        &format!("updated_date: {}", today_string()),
    );
    if let Some(description) = &edit.description {
        replace_section(
            &mut lines,
            "<!-- SECTION:DESCRIPTION:BEGIN -->",
            "<!-- SECTION:DESCRIPTION:END -->",
            "Description",
            &text_lines(description),
        );
    }
    if let Some(criteria) = &edit.acceptance_criteria {
        replace_section(
            &mut lines,
            "<!-- AC:BEGIN -->",
            "<!-- AC:END -->",
            "Acceptance Criteria",
            &checklist_lines(criteria),
        );
    }
    if let Some(notes) = &edit.notes {
        replace_section(
            &mut lines,
            "<!-- SECTION:NOTES:BEGIN -->",
            "<!-- SECTION:NOTES:END -->",
            "Implementation Notes",
            &text_lines(notes),
        );
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// A managed local project: Markdown task documents plus the SQLite
/// operation journal under one personal root directory.
///
/// The root is supplied by the caller (composed product code derives
/// it from the XDG data home); this type owns the layout inside it
/// (`project.toml`, `boards.db`, `tasks/*.md`) and the journaled
/// mutation flow, but no XDG policy of its own.
#[derive(Debug)]
pub struct LocalProject {
    root: PathBuf,
    manifest: Manifest,
    store: SqliteOperationStore,
}

impl LocalProject {
    /// Creates a project at `root`, writing its manifest and journal.
    ///
    /// Fails with [`LocalProjectError::ProjectExists`] when a manifest
    /// already sits there: creation never adopts or rewrites an
    /// existing project's authority identity.
    pub fn create(
        root: impl AsRef<Path>,
        params: LocalProjectParams,
    ) -> Result<Self, LocalProjectError> {
        let root = root.as_ref().to_path_buf();
        if !valid_slug(&params.slug) {
            return Err(invalid(format!("invalid project slug {:?}", params.slug)));
        }
        let source_key = canonical_source_key(&params.source_key)
            .map_err(|e| invalid(format!("source_key: {e}")))?;
        let ref_name = params
            .ref_name
            .clone()
            .unwrap_or_else(|| DEFAULT_REF_NAME.to_string());
        check_ref_value(&ref_name, "refName").map_err(|e| invalid(e.to_string()))?;
        check_actor(&params.writer_id, "writerId").map_err(|e| invalid(e.to_string()))?;
        let task_prefix =
            validate_prefix(params.task_prefix.as_deref().unwrap_or(DEFAULT_TASK_PREFIX))?;
        let manifest_path = root.join(MANIFEST_FILE);
        if manifest_path.is_file() {
            return Err(LocalProjectError::ProjectExists {
                root: root.display().to_string(),
            });
        }
        let manifest = Manifest {
            slug: params.slug,
            source_key,
            profile: params.profile,
            ref_name,
            task_prefix,
            writer_id: params.writer_id,
        };
        let tasks_dir = root.join(TASKS_DIR);
        fs::create_dir_all(&tasks_dir).map_err(|e| io(&tasks_dir, e))?;
        write_file_atomic(&manifest_path, manifest.render().as_bytes())?;
        let store = SqliteOperationStore::open_local(&root.join(DATABASE_FILE))?;
        Ok(Self {
            root,
            manifest,
            store,
        })
    }

    /// Opens the project whose manifest sits at `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, LocalProjectError> {
        let root = root.as_ref().to_path_buf();
        let manifest_path = root.join(MANIFEST_FILE);
        if !manifest_path.is_file() {
            return Err(LocalProjectError::ProjectNotFound {
                root: root.display().to_string(),
            });
        }
        let content = fs::read_to_string(&manifest_path).map_err(|e| io(&manifest_path, e))?;
        let manifest = Manifest::parse(&content, &manifest_path)?;
        canonical_source_key(&manifest.source_key).map_err(|e| LocalProjectError::Manifest {
            path: manifest_path.display().to_string(),
            message: format!("source_key: {e}"),
        })?;
        let store = SqliteOperationStore::open_local(&root.join(DATABASE_FILE))?;
        Ok(Self {
            root,
            manifest,
            store,
        })
    }

    /// Project root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Authority identity fixed in the manifest at creation.
    #[must_use]
    pub fn authority(&self) -> ProjectAuthority {
        ProjectAuthority {
            root: self.root.clone(),
            slug: self.manifest.slug.clone(),
            source_key: self.manifest.source_key.clone(),
            profile: self.manifest.profile,
            ref_name: self.manifest.ref_name.clone(),
            task_prefix: self.manifest.task_prefix.clone(),
        }
    }

    fn tasks_dir(&self) -> PathBuf {
        self.root.join(TASKS_DIR)
    }

    fn task_file(&self, task_id: &str) -> PathBuf {
        self.tasks_dir()
            .join(format!("{}.md", task_id.to_lowercase()))
    }

    /// Stored task files, sorted by path. A missing `tasks/` folder
    /// reads as an empty project.
    fn task_files(&self) -> Result<Vec<PathBuf>, LocalProjectError> {
        let dir = self.tasks_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
        files.sort();
        Ok(files)
    }

    /// `(path, document, view)` for every stored task, in ID order.
    fn load_all(&self) -> Result<Vec<(PathBuf, String, DocView)>, LocalProjectError> {
        let mut loaded = Vec::new();
        for path in self.task_files()? {
            let bytes = fs::read(&path).map_err(|e| io(&path, e))?;
            let document = String::from_utf8(bytes)
                .map_err(|_| invalid(format!("{}: not valid UTF-8", path.display())))?;
            let view = parse_view(&document, &path)?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "{}: invalid task id {:?}",
                    path.display(),
                    view.id
                )));
            }
            loaded.push((path, document, view));
        }
        loaded.sort_by(|a, b| compare_task_ids(&a.2.id, &b.2.id));
        Ok(loaded)
    }

    /// Resolves presented dependency IDs to stored canonical IDs.
    fn resolve_dependencies(
        &self,
        presented: &[String],
        known_ids: &[String],
    ) -> Result<Vec<String>, LocalProjectError> {
        let mut resolved: Vec<String> = Vec::new();
        for dependency in presented {
            let wanted = dependency.trim();
            if wanted.is_empty() {
                continue;
            }
            match known_ids.iter().find(|id| id.eq_ignore_ascii_case(wanted)) {
                Some(id) if !resolved.contains(id) => resolved.push(id.clone()),
                Some(_) => {}
                None => {
                    return Err(LocalProjectError::DependencyNotFound {
                        task_id: wanted.to_string(),
                    })
                }
            }
        }
        Ok(resolved)
    }

    fn known_ids(&self) -> Result<Vec<String>, LocalProjectError> {
        Ok(self
            .load_all()?
            .into_iter()
            .map(|(_, _, view)| view.id)
            .collect())
    }

    fn next_task_id(&self, known_ids: &[String]) -> String {
        let prefix = format!("{}-", self.manifest.task_prefix);
        let mut max = 0u64;
        for id in known_ids {
            // Stored IDs may carry the prefix in any case.
            let upper = id.to_ascii_uppercase();
            if let Some(rest) = upper.strip_prefix(&prefix) {
                if let Ok(number) = rest.trim().parse::<u64>() {
                    max = max.max(number);
                }
            }
        }
        format!("{prefix}{}", max + 1)
    }

    async fn acquire_lease(&self) -> Result<WriterLease, LocalProjectError> {
        let current = self
            .store
            .current_writer(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        let lease = self
            .store
            .acquire_writer(
                &self.manifest.source_key,
                &self.manifest.ref_name,
                &self.manifest.writer_id,
                current,
                0,
            )
            .await?;
        Ok(lease)
    }

    fn audit_event(
        &self,
        key: &str,
        suffix: &str,
        action: &str,
        outcome: &str,
        commit: Option<String>,
        ref_value: Option<String>,
    ) -> AuditOutboxEvent {
        AuditOutboxEvent {
            event_id: format!("{key}:{suffix}"),
            operation_key: Some(key.to_string()),
            action: format!("local-task.{action}"),
            provenance: ActorProvenance::ExternalDeclared {
                declared_author: self.manifest.writer_id.clone(),
            },
            source_key: Some(self.manifest.source_key.clone()),
            outcome: outcome.to_string(),
            confirmed_commit: commit,
            confirmed_ref_value: ref_value,
        }
    }

    /// Journals one document mutation: lease, prepare (idempotent by
    /// payload hash bound to the confirmed head it expects), write
    /// the replica file, then confirm at the profile point.
    /// `ExternalRemote` stops at `Prepared` until
    /// [`Self::confirm_git_ref`]; `ServiceManaged` confirms Boards by
    /// advancing its durable ref. The `build` closure runs under the
    /// lease so ID allocation and edit snapshots observe other
    /// writers' documents. Binding the expected head into the
    /// idempotency key keeps an exact retry a replay, while
    /// reapplying earlier bytes after the head moved (rollback by
    /// reimport) is a fresh operation that restores the content
    /// instead of colliding with the original identity.
    async fn journal_mutation<F>(
        &self,
        action: &str,
        build: F,
    ) -> Result<OperationRecord, LocalProjectError>
    where
        F: FnOnce(&Self) -> Result<(String, String), LocalProjectError>,
    {
        let lease = self.acquire_lease().await?;
        let (task_id, document) = build(self)?;
        if !valid_task_id(&task_id) {
            return Err(invalid(format!("invalid task id {task_id:?}")));
        }
        let payload = document.as_bytes();
        let expected_old = self
            .store
            .confirmed_head(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        // The journal identity includes the expected head, so the
        // key binds it too (hashed: a ref value may be long). Same
        // payload at the same head replays; the same payload at a
        // later head is a new operation restoring earlier bytes.
        let head_tag = payload_hash(expected_old.as_deref().unwrap_or("").as_bytes());
        let key = format!(
            "local:{}:{}:{}:{}",
            self.manifest.slug,
            task_id.to_lowercase(),
            payload_hash(payload),
            head_tag
        );
        let record = self
            .store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: key.clone(),
                    source_key: self.manifest.source_key.clone(),
                    ref_name: self.manifest.ref_name.clone(),
                    payload: payload.to_vec(),
                    profile: self.manifest.profile,
                    expected_old_ref_value: expected_old.clone(),
                    writer_id: self.manifest.writer_id.clone(),
                    generation: lease.generation,
                },
                Some(self.audit_event(&key, "prepare", action, "prepared", None, None)),
            )
            .await?;
        let file = self.task_file(&task_id);
        if record.state == OperationState::Confirmed {
            // Replay of an already-confirmed mutation: restoring the
            // same bytes under the same name is idempotent.
            write_file_atomic(&file, payload)?;
            return Ok(record);
        }
        write_file_atomic(&file, payload)?;
        match self.manifest.profile {
            SourceProfile::ExternalRemote => Ok(record),
            SourceProfile::ServiceManaged => {
                let sequence: i64 = expected_old
                    .as_deref()
                    .and_then(|head| head.strip_prefix("boards:"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let confirmed_ref = format!("boards:{}", sequence + 1);
                let confirmed_commit = format!("local:{}", payload_hash(payload));
                let confirmed = self
                    .store
                    .confirm_and_enqueue_audit(
                        ConfirmOperation {
                            idempotency_key: key.clone(),
                            writer_id: self.manifest.writer_id.clone(),
                            generation: lease.generation,
                            confirmed_commit: confirmed_commit.clone(),
                            confirmed_ref_value: confirmed_ref.clone(),
                            expected_old_ref_value: expected_old,
                        },
                        Some(self.audit_event(
                            &key,
                            "confirm",
                            action,
                            "confirmed",
                            Some(confirmed_commit),
                            Some(confirmed_ref),
                        )),
                    )
                    .await?;
                Ok(confirmed)
            }
        }
    }

    fn validate_criteria(
        &self,
        criteria: &[ChecklistEntry],
    ) -> Result<Vec<ChecklistEntry>, LocalProjectError> {
        let mut out = Vec::with_capacity(criteria.len());
        for entry in criteria {
            out.push(ChecklistEntry {
                text: validate_single_line(&entry.text, "acceptance criterion")?,
                checked: entry.checked,
            });
        }
        Ok(out)
    }

    /// Creates a task with the next identifier under the project
    /// prefix and journals the mutation at the profile point.
    pub async fn create_task(&self, input: NewTask) -> Result<OperationRecord, LocalProjectError> {
        let title = validate_single_line(&input.title, "title")?;
        let status = match &input.status {
            Some(value) => validate_single_line(value, "status")?,
            None => DEFAULT_STATUS.to_string(),
        };
        let criteria = self.validate_criteria(&input.acceptance_criteria)?;
        let known_ids = self.known_ids()?;
        let dependencies = self.resolve_dependencies(&input.dependencies, &known_ids)?;
        let description = input.description;
        let notes = input.notes;
        self.journal_mutation("create", move |project| {
            let known = project.known_ids()?;
            let id = project.next_task_id(&known);
            let document = build_document(
                &id,
                &title,
                &status,
                &dependencies,
                description.as_deref(),
                &criteria,
                notes.as_deref(),
            );
            Ok((id, document))
        })
        .await
    }

    /// Edits one stored task preserving unknown frontmatter and
    /// unknown body sections, and journals the mutation.
    pub async fn edit_task(
        &self,
        task_id: &str,
        edit: TaskEdit,
    ) -> Result<OperationRecord, LocalProjectError> {
        let wanted = task_id.trim();
        let loaded = self.load_all()?;
        let canonical = loaded
            .iter()
            .find(|(_, _, view)| view.id.eq_ignore_ascii_case(wanted))
            .map(|(_, _, view)| view.id.clone())
            .ok_or_else(|| LocalProjectError::TaskNotFound {
                task_id: wanted.to_string(),
            })?;
        if let Some(title) = &edit.title {
            validate_single_line(title, "title")?;
        }
        if let Some(status) = &edit.status {
            validate_single_line(status, "status")?;
        }
        let criteria = match &edit.acceptance_criteria {
            Some(entries) => Some(self.validate_criteria(entries)?),
            None => None,
        };
        let known_ids: Vec<String> = loaded.iter().map(|(_, _, v)| v.id.clone()).collect();
        let dependencies = match &edit.dependencies {
            Some(presented) => {
                let resolved = self.resolve_dependencies(presented, &known_ids)?;
                if resolved
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&canonical))
                {
                    return Err(invalid(format!("task {canonical} cannot depend on itself")));
                }
                Some(resolved)
            }
            None => None,
        };
        let normalized = TaskEdit {
            title: edit.title.clone(),
            status: edit.status.clone(),
            description: edit.description.clone(),
            notes: edit.notes.clone(),
            acceptance_criteria: criteria,
            dependencies,
        };
        // The document snapshot is reloaded inside the build
        // closure, under the writer lease, so a concurrent edit
        // cannot be silently overwritten (lost update): the edit
        // applies to the freshest stored bytes.
        self.journal_mutation("edit", move |project| {
            let fresh = project
                .load_all()?
                .into_iter()
                .find(|(_, _, view)| view.id.eq_ignore_ascii_case(&canonical))
                .map(|(_, document, _)| document)
                .ok_or_else(|| LocalProjectError::TaskNotFound {
                    task_id: canonical.clone(),
                })?;
            Ok((canonical.clone(), apply_edit(&fresh, &normalized)))
        })
        .await
    }

    /// Reads one task by identifier (case-insensitive), with its
    /// parsed description, notes and acceptance criteria.
    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskSnapshot>, LocalProjectError> {
        let wanted = task_id.trim();
        for (_, document, view) in self.load_all()? {
            if view.id.eq_ignore_ascii_case(wanted) {
                let lines: Vec<String> = document.lines().map(str::to_string).collect();
                return Ok(Some(TaskSnapshot {
                    id: view.id,
                    title: view.title,
                    status: view.status,
                    dependencies: view.dependencies,
                    description: extract_section(
                        &lines,
                        "<!-- SECTION:DESCRIPTION:BEGIN -->",
                        "<!-- SECTION:DESCRIPTION:END -->",
                        "Description",
                    ),
                    notes: extract_section(
                        &lines,
                        "<!-- SECTION:NOTES:BEGIN -->",
                        "<!-- SECTION:NOTES:END -->",
                        "Implementation Notes",
                    ),
                    acceptance_criteria: parse_criteria(&lines),
                    document,
                }));
            }
        }
        Ok(None)
    }

    /// Lists every stored task in identifier order.
    pub fn list_tasks(&self) -> Result<Vec<TaskSummary>, LocalProjectError> {
        Ok(self
            .load_all()?
            .into_iter()
            .map(|(_, _, view)| TaskSummary {
                id: view.id,
                title: view.title,
                status: view.status,
                dependencies: view.dependencies,
            })
            .collect())
    }

    /// Exports every task document verbatim to
    /// `<target>/tasks/<id>.md`, a Backlog.md-shaped tree.
    ///
    /// Export is an output only: it writes no journal row, advances
    /// no confirmed head and cannot change the project's authority
    /// profile. The target must sit outside the project root.
    pub fn export_markdown(&self, target: &Path) -> Result<ExportReport, LocalProjectError> {
        let root_abs = absolute_lexical(&self.root);
        let target_abs = absolute_lexical(target);
        if target_abs == root_abs
            || target_abs.starts_with(&root_abs)
            || root_abs.starts_with(&target_abs)
        {
            return Err(invalid(format!(
                "export target {} must sit outside the project root {}",
                target.display(),
                self.root.display()
            )));
        }
        let out_dir = target.join(TASKS_DIR);
        fs::create_dir_all(&out_dir).map_err(|e| io(&out_dir, e))?;
        let mut ids = Vec::new();
        for (_, document, view) in self.load_all()? {
            write_file_atomic(
                &out_dir.join(format!("{}.md", view.id.to_lowercase())),
                document.as_bytes(),
            )?;
            ids.push(view.id);
        }
        Ok(ExportReport {
            directory: target.to_path_buf(),
            task_ids: ids,
        })
    }

    /// Imports a Markdown tree (`<source>/tasks/*.md`, or flat
    /// `<source>/*.md`) keyed by frontmatter task identifier.
    ///
    /// Documents are stored verbatim - dependencies and unknown
    /// sections included - after the whole set validates (identifiers
    /// unique inside the source, dependencies resolvable against the
    /// stored-plus-incoming set). Reimporting identical bytes is a
    /// no-op per task (`unchanged`, no journal row, never a
    /// duplicate); changed bytes update the same identifier, so
    /// reimporting an earlier export after edits rolls the content
    /// back to those bytes under the same identifiers.
    ///
    /// Application is per document, not atomic across the set: the
    /// whole set validates before anything is written, but a journal
    /// failure midway leaves earlier documents applied. Retrying
    /// the import converges, because applied documents then read as
    /// `unchanged`.
    pub async fn import_markdown(&self, source: &Path) -> Result<ImportReport, LocalProjectError> {
        let dir = {
            let nested = source.join(TASKS_DIR);
            if nested.is_dir() {
                nested
            } else {
                source.to_path_buf()
            }
        };
        if !dir.is_dir() {
            return Err(invalid(format!(
                "import source {} is not a directory",
                source.display()
            )));
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
        files.sort();
        let mut incoming: Vec<(String, String, Vec<String>)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for path in &files {
            let bytes = fs::read(path).map_err(|e| io(path, e))?;
            let document = String::from_utf8(bytes)
                .map_err(|_| invalid(format!("{}: not valid UTF-8", path.display())))?;
            let view = parse_view(&document, path)?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "{}: invalid or missing task id {:?}",
                    path.display(),
                    view.id
                )));
            }
            if seen.iter().any(|id| id.eq_ignore_ascii_case(&view.id)) {
                return Err(LocalProjectError::DuplicateTaskId { task_id: view.id });
            }
            seen.push(view.id.clone());
            incoming.push((view.id, document, view.dependencies));
        }
        let existing = self.load_all()?;
        let mut union: Vec<String> = existing.iter().map(|(_, _, v)| v.id.clone()).collect();
        for (id, _, _) in &incoming {
            if !union.iter().any(|known| known.eq_ignore_ascii_case(id)) {
                union.push(id.clone());
            }
        }
        for (_, _, dependencies) in &incoming {
            self.resolve_dependencies(dependencies, &union)?;
        }
        let mut report = ImportReport::default();
        for (id, document, _) in incoming {
            let current = existing
                .iter()
                .find(|(_, _, v)| v.id.eq_ignore_ascii_case(&id));
            match current {
                Some((_, stored, view)) if *stored == document => {
                    report.unchanged.push(view.id.clone());
                }
                Some((_, _, view)) => {
                    let canonical = view.id.clone();
                    let doc = document.clone();
                    let for_closure = canonical.clone();
                    self.journal_mutation("import-update", move |_| {
                        Ok((for_closure.clone(), doc.clone()))
                    })
                    .await?;
                    report.updated.push(canonical);
                }
                None => {
                    let doc = document.clone();
                    let new_id = id.clone();
                    self.journal_mutation("import-create", move |_| Ok((new_id, doc)))
                        .await?;
                    report.created.push(id);
                }
            }
        }
        Ok(report)
    }

    /// Confirms a prepared `ExternalRemote` mutation at the Git
    /// reference the caller observed (commit and new ref value).
    ///
    /// Boards records that observation; it never invents it. The
    /// expected-old value must match the one declared at preparation,
    /// so a moved remote fails closed with
    /// [`OpStoreError::StaleRef`].
    pub async fn confirm_git_ref(
        &self,
        idempotency_key: &str,
        commit: &str,
        ref_value: &str,
    ) -> Result<OperationRecord, LocalProjectError> {
        let record = self.store.get(idempotency_key).await?.ok_or_else(|| {
            LocalProjectError::OperationNotFound {
                key: idempotency_key.to_string(),
            }
        })?;
        if record.profile != SourceProfile::ExternalRemote {
            return Err(LocalProjectError::WrongProfile {
                operation: "confirm_git_ref",
                actual: record.profile,
            });
        }
        let lease = self.acquire_lease().await?;
        let confirmed = self
            .store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: idempotency_key.to_string(),
                    writer_id: self.manifest.writer_id.clone(),
                    generation: lease.generation,
                    confirmed_commit: commit.to_string(),
                    confirmed_ref_value: ref_value.to_string(),
                    expected_old_ref_value: record.expected_old_ref_value.clone(),
                },
                Some(self.audit_event(
                    idempotency_key,
                    "confirm",
                    "confirm-git",
                    "confirmed",
                    Some(commit.to_string()),
                    Some(ref_value.to_string()),
                )),
            )
            .await?;
        Ok(confirmed)
    }

    /// Marks a confirmed `ServiceManaged` operation externally
    /// published - the separate step after Boards confirmed it.
    /// Exporting never implies this step.
    pub async fn mark_published(
        &self,
        idempotency_key: &str,
    ) -> Result<OperationRecord, LocalProjectError> {
        Ok(self.store.mark_published(idempotency_key).await?)
    }

    /// Returns the recoverable receipt of one journaled operation.
    pub async fn receipt(&self, idempotency_key: &str) -> Result<Receipt, LocalProjectError> {
        Ok(self.store.receipt(idempotency_key).await?)
    }

    /// Looks up one journaled operation by idempotency key.
    pub async fn operation(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationRecord>, LocalProjectError> {
        Ok(self.store.get(idempotency_key).await?)
    }

    /// Durable operation store backing this project (same database
    /// file), so composition code can read unresolved operations and
    /// sync staging without opening a second authority.
    #[must_use]
    pub fn operation_store(&self) -> &SqliteOperationStore {
        &self.store
    }

    /// Returns the last confirmed ref value at the profile point.
    pub async fn confirmed_head(&self) -> Result<Option<String>, LocalProjectError> {
        Ok(self
            .store
            .confirmed_head(&self.manifest.source_key, &self.manifest.ref_name)
            .await?)
    }

    /// Replays every unresolved queued operation of this project to
    /// its replica file, returning the task ids whose file was
    /// (re)written or whose interrupted confirmation was completed.
    ///
    /// This closes the kill windows of [`Self::journal_mutation`]:
    /// a crash after the journal transaction committed but before
    /// the file write left the body only in the queue, and a crash
    /// after the write but before a `ServiceManaged` confirm left
    /// the file ahead of the journal. Recovery rewrites the file
    /// verbatim from the conserved body and, for `ServiceManaged`
    /// at the profile point, revalidates head and lease and repeats
    /// the exact confirm the mutation would have persisted. An
    /// `ExternalRemote` operation stays `Prepared` (its Git point
    /// is the caller's observation, never invented here), and an
    /// `Indeterminate` operation keeps its state: its file is
    /// restored, but resolving it still requires an observed
    /// outcome via reconciliation. Queued operations naming a
    /// different authority than this project's manifest fail closed
    /// instead of being replayed into the wrong project.
    pub async fn recover_pending(&self) -> Result<Vec<String>, LocalProjectError> {
        let queue = self
            .store
            .pending_queue(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        let mut recovered = Vec::new();
        for queued in queue {
            let record = &queued.record;
            if record.source_key != self.manifest.source_key
                || record.ref_name != self.manifest.ref_name
                || record.profile != self.manifest.profile
            {
                return Err(LocalProjectError::Journal(
                    OpStoreError::AuthorityMismatch {
                        key: record.idempotency_key.clone(),
                        expected: format!(
                            "{} {} {}",
                            self.manifest.source_key,
                            self.manifest.ref_name,
                            self.manifest.profile.as_str()
                        ),
                        actual: format!(
                            "{} {} {}",
                            record.source_key,
                            record.ref_name,
                            record.profile.as_str()
                        ),
                    },
                ));
            }
            let document = String::from_utf8(queued.payload.clone()).map_err(|_| {
                invalid(format!(
                    "queued payload for {} is not valid UTF-8",
                    record.idempotency_key
                ))
            })?;
            let view = parse_view(&document, &self.tasks_dir())?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "queued payload for {} names invalid task id {:?}",
                    record.idempotency_key, view.id
                )));
            }
            let file = self.task_file(&view.id);
            let mut changed = false;
            let current = fs::read(&file).ok();
            if current.as_deref() != Some(queued.payload.as_slice()) {
                write_file_atomic(&file, &queued.payload)?;
                changed = true;
            }
            if record.state == OperationState::Prepared
                && self.manifest.profile == SourceProfile::ServiceManaged
            {
                let lease = self.acquire_lease().await?;
                let sequence: i64 = record
                    .expected_old_ref_value
                    .as_deref()
                    .and_then(|head| head.strip_prefix("boards:"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let confirmed_ref = format!("boards:{}", sequence + 1);
                let confirmed_commit = format!("local:{}", record.payload_hash);
                self.store
                    .confirm_and_enqueue_audit(
                        ConfirmOperation {
                            idempotency_key: record.idempotency_key.clone(),
                            writer_id: self.manifest.writer_id.clone(),
                            generation: lease.generation,
                            confirmed_commit: confirmed_commit.clone(),
                            confirmed_ref_value: confirmed_ref.clone(),
                            expected_old_ref_value: record.expected_old_ref_value.clone(),
                        },
                        Some(self.audit_event(
                            &record.idempotency_key,
                            "confirm",
                            "recover",
                            "confirmed",
                            Some(confirmed_commit),
                            Some(confirmed_ref),
                        )),
                    )
                    .await?;
                changed = true;
            }
            if changed {
                recovered.push(view.id);
            }
        }
        Ok(recovered)
    }
}

/// Lexically absolutizes a path (resolving `.`/`..` without touching
/// the filesystem) for containment comparisons.
fn absolute_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_match_known_unix_days() {
        assert_eq!(ymd_from_days(0), (1970, 1, 1));
        assert_eq!(ymd_from_days(11_016), (2000, 2, 29));
        assert_eq!(ymd_from_days(19_782), (2024, 2, 29));
        assert_eq!(ymd_from_days(19_723), (2024, 1, 1));
    }

    #[test]
    fn slugs_reject_traversal_and_the_canonical_tree_name() {
        assert!(valid_slug("demo-1"));
        assert!(!valid_slug("backlog"));
        assert!(!valid_slug("Backlog"));
        assert!(!valid_slug("../x"));
        assert!(!valid_slug("a/b"));
        assert!(!valid_slug(""));
        assert!(!valid_slug(".hidden"));
    }

    #[test]
    fn scalar_quoting_round_trips_through_the_view_parser() {
        let document = build_document(
            "TASK-1",
            "Fix: the thing",
            "To Do",
            &["TASK-0".to_string()],
            Some("Body text"),
            &[ChecklistEntry::new("works", true)],
            None,
        );
        let view = parse_view(&document, Path::new("t.md")).expect("view");
        assert_eq!(view.id, "TASK-1");
        assert_eq!(view.title, "Fix: the thing");
        assert_eq!(view.dependencies, vec!["TASK-0".to_string()]);
        let lines: Vec<String> = document.lines().map(str::to_string).collect();
        assert_eq!(
            extract_section(
                &lines,
                "<!-- SECTION:DESCRIPTION:BEGIN -->",
                "<!-- SECTION:DESCRIPTION:END -->",
                "Description"
            ),
            Some("Body text".to_string())
        );
        assert_eq!(
            parse_criteria(&lines),
            vec![ChecklistEntry::new("works", true)]
        );
    }

    #[test]
    fn task_id_order_is_numeric() {
        assert_eq!(
            compare_task_ids("TASK-2", "TASK-10"),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_task_ids("TASK-10", "TASK-2"),
            std::cmp::Ordering::Greater
        );
    }
}
