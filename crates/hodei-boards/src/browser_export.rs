//! Static browser export: writes the read-only site the snapshot
//! `browser export` command publishes (snapshot `src/server/browser-export.ts`).
//!
//! The site is the served client shell with the project snapshot embedded
//! as JSON plus the bundle assets copied next to it, so it can be opened
//! from disk or served by any static file server without our server.
//! Project attachments referenced from record Markdown are copied under
//! `assets/` and pruned across re-exports, tracked by a manifest file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::decisions::DecisionStore;
use hodei_boards_backlog::documents::DocumentStore;
use hodei_boards_backlog::milestone_filter::MilestoneFilterResolver;
use hodei_boards_backlog::milestones::{
    collect_archived_milestone_keys, list_active_milestones, list_archived_milestones,
    milestone_key,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{canonical_task_id, load_archived_tasks, load_tasks, Task};
use serde_json::{json, Map, Value};

use crate::interfaces::local_api::{
    snapshot_config_json, snapshot_decision_json, snapshot_document_json, snapshot_milestone_json,
    snapshot_task_json,
};
use crate::interfaces::web_assets::{export_files, render_export_page};
use crate::tui::duplicate_task_warning;

pub mod preferences;

pub use preferences::{
    downgrade_record_v2_to_v1, export_authorized_view, is_sensitive_key, migrate_record_v1_to_v2,
    parse_any_record, sanitize_location, scrub_sensitive_values, ChangeKind, Density,
    PreferenceHistoryEntry, PreferenceRecord, PreferenceScope, PreferenceSession, PreferenceStore,
    Theme, ViewPreferences, CURRENT_SCHEMA_VERSION, EXPORT_MANIFEST_VERSION, LEGACY_SCHEMA_VERSION,
};

const EXPORT_HELP: &str = "Usage: hodei-boards browser export [options] <directory>\n\nexport the browser as a read-only static site\n\nOptions:\n  --tasks       include tasks and task statistics\n  --docs        include documents\n  --decisions   include decisions\n  --milestones  include milestones\n  -h, --help    display help for command\n\nInput schema:\nRequired fields:\n  - directory: path - Output directory, relative to the project root or absolute\nOptional fields:\n  - --tasks: Boolean - Include tasks and task statistics\n  - --docs: Boolean - Include documents\n  - --decisions: Boolean - Include decisions\n  - --milestones: Boolean - Include milestones\nReads:\n  - The current checkout. Pass flags to include only the named collections. With no flags, all four collections are included. Drafts and archived records are excluded.\nWrites:\n  - A read-only static site in the output directory\nOutput:\n  - The exported directory. Anyone who can access the site can read its included records.\nExamples:\n  hodei-boards browser export public/backlog\n  hodei-boards browser export public/backlog --tasks --milestones\n";

const PROJECT_SELECTION_REQUIRED: &str = "Choose a project with --workspace-project <key>. Run backlog workspace list to see the project keys.";

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

fn option_error(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    eprintln!("Run with --help to see accepted fields and examples.");
    ExitCode::from(1)
}

/// Which snapshot collections the export publishes.
#[derive(Clone, Copy, Default)]
pub struct Sections {
    /// Include tasks and archived dependency statuses.
    pub tasks: bool,
    /// Include documents.
    pub docs: bool,
    /// Include decisions.
    pub decisions: bool,
    /// Include active milestones.
    pub milestones: bool,
}

impl Sections {
    /// Selects all four export collections.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            tasks: true,
            docs: true,
            decisions: true,
            milestones: true,
        }
    }
}

/// Routes `browser ... export ...` invocations to the export command.
/// Returns `None` when the arguments do not select the export
/// subcommand, leaving the serving command untouched.
pub fn route(args: &[String]) -> Option<ExitCode> {
    let mut file_before = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--file" => {
                file_before = true;
                index += 1;
            }
            other if other.starts_with("--file=") => file_before = true,
            "--port" | "--host" => index += 1,
            "export" => {
                if crate::hosted::hosted_mode_requested() {
                    return Some(fail(
                        "hosted profile: static export is a local-profile surface; use the hosted export route",
                    ));
                }
                return Some(run_export(&args[index + 1..], file_before));
            }
            other if other.starts_with('-') => return None,
            _ => return None,
        }
        index += 1;
    }
    None
}

fn run_export(args: &[String], file_before: bool) -> ExitCode {
    let mut sections = Sections::default();
    let mut any_section = false;
    let mut file_flag = file_before;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0;
    let mut after_separator = false;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            positionals.push(arg.clone());
            index += 1;
            continue;
        }
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{EXPORT_HELP}");
                return ExitCode::SUCCESS;
            }
            "--" => after_separator = true,
            "--tasks" => {
                sections.tasks = true;
                any_section = true;
            }
            "--docs" => {
                sections.docs = true;
                any_section = true;
            }
            "--decisions" => {
                sections.decisions = true;
                any_section = true;
            }
            "--milestones" => {
                sections.milestones = true;
                any_section = true;
            }
            "--file" => {
                file_flag = true;
                index += 1;
                if index >= args.len() {
                    return option_error("option '--file <path>' argument missing");
                }
            }
            other if other.starts_with("--file=") => file_flag = true,
            other if other.starts_with('-') => {
                return option_error(&format!("unknown option '{other}'"));
            }
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return option_error("missing required argument 'directory'");
    }
    if positionals.len() > 1 {
        return option_error(&format!(
            "too many arguments for 'export'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if file_flag {
        return fail("Browser export uses one project. Run it in the project you want to publish.");
    }
    if !any_section {
        sections = Sections {
            tasks: true,
            docs: true,
            decisions: true,
            milestones: true,
        };
    }
    match export(&positionals[0], sections) {
        Ok(output) => {
            println!("Exported browser to {}", output.display());
            ExitCode::SUCCESS
        }
        Err(ExportFailure::Message(message)) => fail(&message),
        Err(ExportFailure::DuplicateWarning(warning)) => {
            eprintln!("{warning}");
            ExitCode::from(1)
        }
    }
}

/// Export failures: plain messages print as `error: {message}`; the
/// duplicate warning prints verbatim, as the snapshot does.
enum ExportFailure {
    Message(String),
    DuplicateWarning(String),
}

impl From<String> for ExportFailure {
    fn from(message: String) -> ExportFailure {
        ExportFailure::Message(message)
    }
}

/// Opens the single project the export reads. A workspace root without a
/// selected project refuses like the snapshot `requireProjectRoot`.
fn open_export_project() -> Result<ProjectContext, String> {
    let cwd = hodei_boards_backlog::project::resolve_runtime_cwd(None)
        .map_err(|error| error.to_string())?;
    let workspace_file = std::env::var("HODEI_BOARDS_WORKSPACE_FILE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    match hodei_boards_backlog::workspace::find_backlog_context(&cwd, workspace_file.as_deref()) {
        Ok(Some(hodei_boards_backlog::workspace::BacklogContext::Workspace(_))) => {
            return Err(PROJECT_SELECTION_REQUIRED.to_string());
        }
        Ok(_) => {}
        Err(message) => return Err(message),
    }
    ProjectContext::open_runtime(None).map_err(|error| error.to_string())
}

/// Builds the snapshot object for the selected sections, in the snapshot
/// key order, plus the record Markdown used for attachment discovery.
fn build_snapshot(
    project: &ProjectContext,
    sections: Sections,
) -> Result<(Value, Vec<String>), String> {
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let need_milestones = sections.tasks || sections.milestones;
    let active_milestones = if need_milestones {
        list_active_milestones(project)
    } else {
        Vec::new()
    };
    let archived_milestones = if sections.tasks {
        list_archived_milestones(project)
    } else {
        Vec::new()
    };

    let mut task_values: Vec<Task> = Vec::new();
    let mut archived_dependency_statuses: Vec<Value> = Vec::new();
    if sections.tasks {
        let resolver_records: Vec<_> = active_milestones
            .iter()
            .chain(archived_milestones.iter())
            .cloned()
            .collect();
        let resolver = MilestoneFilterResolver::new(&resolver_records);
        let archived_keys =
            collect_archived_milestone_keys(&archived_milestones, &active_milestones);
        let loaded = load_tasks(project).map_err(|error| error.to_string())?;
        for mut task in loaded {
            if task.status.trim().to_lowercase() == "draft" {
                continue;
            }
            if let Some(milestone) = task.milestone.clone() {
                let resolved = resolver.resolve_id(&milestone).unwrap_or(milestone);
                if archived_keys.contains(&milestone_key(&resolved)) {
                    task.milestone = None;
                }
            }
            task_values.push(task);
        }
        let dependency_ids: HashSet<String> = task_values
            .iter()
            .flat_map(|task| task.dependencies.iter())
            .map(|id| canonical_task_id(id, &prefix))
            .collect();
        for archived in load_archived_tasks(project).map_err(|error| error.to_string())? {
            if dependency_ids.contains(&canonical_task_id(&archived.id, &prefix)) {
                archived_dependency_statuses.push(json!({
                    "id": archived.id,
                    "status": archived.status,
                }));
            }
        }
    }

    let docs = if sections.docs {
        DocumentStore::from_project(project)
            .list_documents()
            .map_err(|error| error.to_string())?
    } else {
        Vec::new()
    };
    let decisions = if sections.decisions {
        DecisionStore::from_project(project)
            .list_decisions()
            .map_err(|error| error.to_string())?
    } else {
        Vec::new()
    };

    let mut markdowns: Vec<String> = Vec::new();
    let mut snapshot = Map::new();
    snapshot.insert("version".to_string(), json!(env!("CARGO_PKG_VERSION")));
    snapshot.insert(
        "manifestVersion".to_string(),
        json!(preferences::EXPORT_MANIFEST_VERSION),
    );
    snapshot.insert(
        "config".to_string(),
        snapshot_config_json(project, sections.decisions),
    );
    if sections.tasks {
        markdowns.extend(task_values.iter().map(|task| task.raw_content.clone()));
        snapshot.insert(
            "tasks".to_string(),
            Value::Array(task_values.iter().map(snapshot_task_json).collect()),
        );
        snapshot.insert(
            "archivedDependencyStatuses".to_string(),
            Value::Array(archived_dependency_statuses),
        );
    }
    if sections.docs {
        markdowns.extend(docs.iter().map(|doc| doc.raw_content.clone()));
        snapshot.insert(
            "docs".to_string(),
            Value::Array(docs.iter().map(snapshot_document_json).collect()),
        );
    }
    if sections.decisions {
        markdowns.extend(
            decisions
                .iter()
                .map(|decision| decision.raw_content.clone()),
        );
        snapshot.insert(
            "decisions".to_string(),
            Value::Array(decisions.iter().map(snapshot_decision_json).collect()),
        );
    }
    if sections.milestones {
        markdowns.extend(
            active_milestones
                .iter()
                .map(|milestone| milestone.raw_content.clone()),
        );
        snapshot.insert(
            "milestones".to_string(),
            Value::Array(
                active_milestones
                    .iter()
                    .map(snapshot_milestone_json)
                    .collect(),
            ),
        );
    }
    let mut snapshot_value = Value::Object(snapshot);
    preferences::scrub_sensitive_values(&mut snapshot_value);
    Ok((snapshot_value, markdowns))
}

/// Exports the site into `directory` (relative to the project root) and
/// returns the resolved output path for the confirmation line.
fn export(directory: &str, sections: Sections) -> Result<PathBuf, ExportFailure> {
    let project = open_export_project()?;
    if sections.tasks {
        if let Some(warning) = duplicate_task_warning(&project) {
            return Err(ExportFailure::DuplicateWarning(warning));
        }
    }
    let (snapshot, markdowns) = build_snapshot(&project, sections)?;
    let json = serde_json::to_string(&snapshot)
        .map_err(|error| error.to_string())?
        .replace('<', "\\u003c");
    let output = project.root.join(directory);
    std::fs::create_dir_all(&output).map_err(|error| error.to_string())?;
    let _lock = ExportLock::acquire(&output)?;
    write_browser_site(&project, &output, &json, &markdowns)?;
    Ok(output)
}

/// Exclusive export lock file inside the output directory, released on
/// drop. A lock abandoned for over ten seconds is taken over, mirroring
/// the snapshot lockfile stale window.
struct ExportLock {
    path: PathBuf,
}

impl ExportLock {
    fn acquire(directory: &Path) -> Result<ExportLock, String> {
        let path = directory.join(".backlog-export.lock");
        let deadline = SystemTime::now() + Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let _ = write!(file, "{}", std::process::id());
                    return Ok(ExportLock { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| {
                            SystemTime::now()
                                .duration_since(modified)
                                .ok()
                                .map(|age| age > Duration::from_secs(10))
                        })
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if SystemTime::now() >= deadline {
                        return Err(format!(
                            "The destination is locked by another export: {}",
                            path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
}

impl Drop for ExportLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Writes bundle assets and attachments, then swaps the rendered page in
/// last so an interrupted export never leaves a half-written site.
fn write_browser_site(
    project: &ProjectContext,
    directory: &Path,
    snapshot_json: &str,
    markdowns: &[String],
) -> Result<(), String> {
    let index_path = directory.join("index.html");
    if index_path.exists() {
        let current = std::fs::read(&index_path).map_err(|error| error.to_string())?;
        if !String::from_utf8_lossy(&current).contains("id=\"backlog-snapshot\"") {
            return Err(format!(
                "The destination already contains an index.html outside a Backlog.md export: {}",
                index_path.display()
            ));
        }
    }
    let prune = copy_browser_attachments(&project.backlog_path, directory, markdowns)?;
    for (name, contents) in export_files() {
        if name == "index.html" {
            continue;
        }
        std::fs::write(directory.join(&name), contents).map_err(|error| error.to_string())?;
    }
    let unique = format!(
        "{:x}{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    let temporary = directory.join(format!(".backlog-index-{unique}.tmp"));
    let rendered = render_export_page(snapshot_json);
    let result = (|| -> Result<(), String> {
        std::fs::write(&temporary, rendered).map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, &index_path).map_err(|error| error.to_string())?;
        prune()
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

const ASSETS_DIR: &str = "assets";
const ASSET_MANIFEST: &str = ".backlog-export-assets.json";

/// True when both paths name the same file location (canonical equality
/// with a lexical fallback for paths that cannot be canonicalized).
fn same_location(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => left == right,
    }
}

/// Percent-decodes a URI path segment the way `decodeURIComponent`
/// would; malformed escapes or non-UTF-8 results are rejected.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Validates an attachment name: non-empty segments below `assets/`
/// without traversal, backslashes, colons or NULs.
fn is_asset_name(name: &str) -> bool {
    if name.contains('\\') || name.contains(':') || name.contains('\0') {
        return false;
    }
    !name.is_empty()
        && name
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Maps a Markdown link target to a validated attachment name, if any.
fn asset_name_for(href: &str) -> Option<String> {
    let path = href
        .strip_prefix("./")
        .or_else(|| href.strip_prefix('/'))
        .unwrap_or(href);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let rest = path.strip_prefix("assets/")?;
    let decoded = percent_decode(rest)?;
    is_asset_name(&decoded).then_some(decoded)
}

/// Returns the sorted, deduplicated attachment names referenced from the
/// published records' Markdown.
fn published_asset_names(markdowns: &[String]) -> Vec<String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for markdown in markdowns {
        for url in markdown_links(markdown) {
            if let Some(name) = asset_name_for(&url) {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

/// Extracts link and image targets from Markdown: inline targets and
/// reference definitions, ignoring fenced code blocks. This mirrors the
/// parts of the snapshot AST walk that attachment discovery observes.
fn markdown_links(markdown: &str) -> Vec<String> {
    let mut visible: Vec<String> = Vec::new();
    let mut fence: Option<u8> = None;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.as_bytes().first().copied();
        if matches!(marker, Some(b'`') | Some(b'~')) && trimmed.len() >= 3 {
            let ch = marker.unwrap();
            let run = trimmed.bytes().take_while(|b| *b == ch).count();
            if run >= 3 {
                match fence {
                    None => {
                        fence = Some(ch);
                        continue;
                    }
                    Some(active) if active == ch => {
                        fence = None;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if fence.is_none() {
            visible.push(line.to_string());
        }
    }
    let text = visible.join("\n");
    let mut urls: Vec<String> = Vec::new();
    let mut definitions: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let rest = line.trim_start();
        let indent_ok = line.len() - rest.len() <= 3;
        if indent_ok {
            if let Some(def) = parse_link_definition(rest) {
                definitions.entry(normalize_label(&def.0)).or_insert(def.1);
            }
        }
    }
    let bytes: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == ']' && index + 1 < bytes.len() {
            if bytes[index + 1] == '(' {
                if let Some((target, next)) = parse_inline_target(&bytes, index + 2) {
                    urls.push(target);
                    index = next;
                    continue;
                }
            } else if bytes[index + 1] == '[' {
                if let Some(end) = find_char(&bytes, index + 2, ']') {
                    let label: String = bytes[index + 2..end].iter().collect();
                    if let Some(url) = definitions.get(&normalize_label(&label)) {
                        urls.push(url.clone());
                    }
                    index = end + 1;
                    continue;
                }
            }
        }
        index += 1;
    }
    // Reference definitions themselves never count as usages, and a
    // shortcut reference `[label]` resolves through its definition.
    for line in text.lines() {
        let rest = line.trim_start();
        if line.len() - rest.len() <= 3 && parse_link_definition(rest).is_some() {
            continue;
        }
        for label in shortcut_labels(line) {
            if let Some(url) = definitions.get(&normalize_label(&label)) {
                urls.push(url.clone());
            }
        }
    }
    urls
}

fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn find_char(chars: &[char], start: usize, wanted: char) -> Option<usize> {
    (start..chars.len()).find(|&i| chars[i] == wanted)
}

/// Parses a reference definition line `[label]: target`.
fn parse_link_definition(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    if rest[close..].starts_with("]:") {
        let after = rest[close + 2..].trim_start();
        let target = after
            .strip_prefix('<')
            .and_then(|inner| inner.split('>').next())
            .unwrap_or_else(|| after.split_whitespace().next().unwrap_or(""));
        if !target.is_empty() {
            return Some((rest[..close].to_string(), target.to_string()));
        }
    }
    None
}

/// Parses an inline link target starting just after `](`; returns the
/// target and the index just past the closing parenthesis.
fn parse_inline_target(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut depth = 1usize;
    let mut index = start;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 1,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let inner: String = chars[start..index].iter().collect();
                    let trimmed = inner.trim();
                    let target = trimmed
                        .strip_prefix('<')
                        .and_then(|inner| inner.split('>').next())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            trimmed.split_whitespace().next().unwrap_or("").to_string()
                        });
                    return Some((target, index + 1));
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// Collects shortcut reference labels `[label]` not followed by `(`,
/// `[` or `:` (those are inline, full-reference or definition forms).
fn shortcut_labels(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut labels = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            if let Some(end) = find_char(&chars, index + 1, ']') {
                let next = chars.get(end + 1);
                if !matches!(next, Some('(' | '[' | ':')) && end > index + 1 {
                    labels.push(chars[index + 1..end].iter().collect());
                }
                index = end + 1;
                continue;
            }
        }
        index += 1;
    }
    labels
}

/// Resolves the output path for an attachment name, refusing to export
/// through any symbolic-link component.
fn output_asset(output: &Path, name: &str) -> Result<PathBuf, String> {
    let mut path = PathBuf::from(output);
    for part in std::iter::once(ASSETS_DIR).chain(name.split('/')) {
        path.push(part);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Cannot export through a symbolic link: {}",
                    path.display()
                ));
            }
        }
    }
    Ok(path)
}

/// Reads the previous export's asset manifest (names in file order).
fn read_asset_manifest(path: &Path) -> Result<Vec<String>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    if !meta.is_file() {
        return Err(format!(
            "Cannot use the export asset list at {}",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|_| format!("Invalid export asset list at {}", path.display()))?;
    let Value::Array(items) = parsed else {
        return Err(format!("Invalid export asset list at {}", path.display()));
    };
    let mut names = Vec::new();
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(format!("Invalid export asset list at {}", path.display()));
        };
        if !is_asset_name(name) {
            return Err(format!("Invalid export asset list at {}", path.display()));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

/// Writes the asset manifest atomically through a temporary file.
fn write_asset_manifest(path: &Path, names: &[String]) -> Result<(), String> {
    let unique = format!(
        "{:x}{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    let temporary = PathBuf::from(format!("{}.{unique}.tmp", path.display()));
    let result = (|| -> Result<(), String> {
        std::fs::write(
            &temporary,
            serde_json::to_string(names).map_err(|e| e.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, path).map_err(|error| error.to_string())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

/// Resolves an attachment source inside the project's assets folder;
/// symlinked escapes and non-files are skipped like the snapshot.
fn source_asset(root: &Path, name: &str) -> Option<PathBuf> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let source = std::fs::canonicalize(root.join(name)).ok()?;
    if !source.starts_with(&canonical_root) {
        return None;
    }
    let meta = std::fs::metadata(&source).ok()?;
    meta.is_file().then_some(source)
}

/// Copies referenced attachments into the site and returns the cleanup
/// that prunes stale files once the new page is in place.
fn copy_browser_attachments(
    backlog_dir: &Path,
    output_dir: &Path,
    markdowns: &[String],
) -> Result<Box<dyn FnOnce() -> Result<(), String>>, String> {
    let manifest = output_dir.join(ASSET_MANIFEST);
    let previous = read_asset_manifest(&manifest)?;
    let mut owned_paths: Vec<PathBuf> = Vec::new();
    for name in &previous {
        let target = output_asset(output_dir, name)?;
        if target.exists() {
            if let Ok(real) = std::fs::canonicalize(&target) {
                if !owned_paths.iter().any(|seen| seen == &real) {
                    owned_paths.push(real);
                }
            }
        }
    }
    let assets_root = backlog_dir.join(ASSETS_DIR);
    let mut next: BTreeMap<String, PathBuf> = BTreeMap::new();
    if assets_root.is_dir() {
        for name in published_asset_names(markdowns) {
            if let Some(source) = source_asset(&assets_root, &name) {
                next.insert(name, source);
            }
        }
    }
    let mut copies: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (name, source) in &next {
        let target = output_asset(output_dir, name)?;
        if target.exists() {
            let real = std::fs::canonicalize(&target).map_err(|e| e.to_string())?;
            if !owned_paths.iter().any(|owned| same_location(owned, &real)) {
                return Err(format!(
                    "Cannot overwrite an existing site asset: {}",
                    target.display()
                ));
            }
        }
        copies.push((source.clone(), target));
    }
    let mut owned_names: Vec<String> = previous.clone();
    for name in next.keys() {
        if !owned_names.contains(name) {
            owned_names.push(name.clone());
        }
    }
    if !owned_names.is_empty() {
        write_asset_manifest(&manifest, &owned_names)?;
    }
    for (source, target) in &copies {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::copy(source, target).map_err(|error| error.to_string())?;
    }
    let mut retained: Vec<PathBuf> = Vec::new();
    for (_, target) in &copies {
        if let Ok(real) = std::fs::canonicalize(target) {
            retained.push(real);
        }
    }
    let stale: Vec<PathBuf> = owned_paths
        .iter()
        .filter(|owned| !retained.iter().any(|kept| same_location(owned, kept)))
        .cloned()
        .collect();
    let next_names: Vec<String> = next.keys().cloned().collect();
    let had_previous = !previous.is_empty();
    Ok(Box::new(move || {
        for path in &stale {
            if path.exists() {
                std::fs::remove_file(path).map_err(|error| error.to_string())?;
            }
        }
        if !next_names.is_empty() {
            write_asset_manifest(&manifest, &next_names)
        } else if had_previous {
            match std::fs::remove_file(&manifest) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        } else {
            Ok(())
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_reject_traversal_and_foreign_paths() {
        assert_eq!(
            asset_name_for("assets/note.png"),
            Some("note.png".to_string())
        );
        assert_eq!(
            asset_name_for("./assets/sub/diagram.svg?v=2#frag"),
            Some("sub/diagram.svg".to_string())
        );
        assert_eq!(
            asset_name_for("/assets/a%20b.png"),
            Some("a b.png".to_string())
        );
        assert_eq!(asset_name_for("assets/../secret"), None);
        assert_eq!(asset_name_for("assets//x.png"), None);
        assert_eq!(asset_name_for("https://example.com/assets/x.png"), None);
        assert_eq!(asset_name_for("other/x.png"), None);
    }

    #[test]
    fn markdown_links_cover_inline_reference_and_fence_rules() {
        let markdown = "# T\n\n![inline](assets/one.png) and [ref][d1] and [shortcut].\n\n[d1]: assets/two.svg\n[shortcut]: <assets/three.png>\n\n```\n![fenced](assets/fenced.png)\n```\n";
        let mut names = published_asset_names(&[markdown.to_string()]);
        names.sort();
        assert_eq!(
            names,
            vec![
                "one.png".to_string(),
                "three.png".to_string(),
                "two.svg".to_string()
            ]
        );
    }

    #[test]
    fn manifest_round_trips_and_rejects_garbage() {
        let dir = std::env::temp_dir().join(format!("hdb25-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("manifest.json");
        write_asset_manifest(&path, &["note.png".to_string()]).expect("write manifest");
        assert_eq!(
            read_asset_manifest(&path).expect("read manifest"),
            vec!["note.png"]
        );
        std::fs::write(&path, "[\"../escape\"]").expect("plant invalid manifest");
        assert!(read_asset_manifest(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
