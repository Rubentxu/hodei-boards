//! Promotion of a workspace decision record into its project store:
//! pending-receipt scanning, frontmatter rewriting and atomic
//! publication. Refusals happen before anything is written.

use std::fs;
use std::path::Path;

use super::discovery::workspace_record_location;
use super::manifest::{node_io_message, parse_quoted, require_workspace_project};

/// Failure of a decision promotion: the move was refused by a rule, or
/// it failed partway and may be recoverable by retrying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionError {
    /// A promotion rule refused the move before anything was written.
    Refused(String),
    /// The move failed after publication began; retrying recovers it.
    Failed(String),
}

impl std::fmt::Display for PromotionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PromotionError::Refused(message) | PromotionError::Failed(message) => {
                formatter.write_str(message)
            }
        }
    }
}

fn header_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

fn is_header_delimiter(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']) == "---"
}

fn find_closing_header(lines: &[String]) -> Option<usize> {
    lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| is_header_delimiter(line))
        .map(|(index, _)| index)
}

fn header_key_of(line: &str) -> Option<&str> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let (key, _) = trimmed.split_once(':')?;
    if key.is_empty() || key.starts_with(|ch: char| ch.is_whitespace()) {
        return None;
    }
    Some(key.trim())
}

fn plain_scalar_value(raw: &str) -> String {
    let value = raw.trim();
    if value.starts_with('"') || value.starts_with('\'') {
        if let Ok((parsed, _)) = parse_quoted(value, 0) {
            return parsed;
        }
    }
    value.to_string()
}

fn yaml_value_line(value: &str) -> String {
    let plain = !value.is_empty()
        && value == value.trim()
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.starts_with(|ch: char| {
            matches!(
                ch,
                '"' | '\''
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | ','
                    | '#'
                    | '|'
                    | '>'
                    | '!'
                    | '&'
                    | '*'
                    | '-'
                    | '?'
            )
        });
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Reads one frontmatter entry, joining indented continuation lines.
fn frontmatter_value(text: &str, key: &str) -> Option<String> {
    let lines = header_lines(text);
    if lines.first().is_none_or(|line| !is_header_delimiter(line)) {
        return None;
    }
    let closing = find_closing_header(&lines)?;
    let mut index = 1;
    while index < closing {
        if header_key_of(&lines[index]) == Some(key) {
            let (_, value) = lines[index]
                .trim_end_matches(['\r', '\n'])
                .split_once(':')?;
            let mut collected = vec![value.trim_start().to_string()];
            let mut next = index + 1;
            while next < closing && lines[next].starts_with(|ch: char| ch == ' ' || ch == '\t') {
                collected.push(lines[next].trim_end_matches(['\r', '\n']).to_string());
                next += 1;
            }
            return Some(collected.join("\n"));
        }
        index += 1;
    }
    None
}

/// Rewrites frontmatter entries in place, preserving every other line:
/// an existing entry is replaced where it stands, a new one is inserted
/// before the closing delimiter, and `None` removes the entry.
fn update_frontmatter(text: &str, updates: &[(&str, Option<Vec<String>>)]) -> String {
    let mut lines = header_lines(text);
    let newline = if lines.first().is_some_and(|line| line.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    for (key, replacement) in updates {
        let Some(mut closing) = find_closing_header(&lines) else {
            break;
        };
        let entry = (1..closing).find(|index| header_key_of(&lines[*index]) == Some(key));
        let rendered: Vec<String> = replacement
            .as_ref()
            .map(|rows| rows.iter().map(|row| format!("{row}{newline}")).collect())
            .unwrap_or_default();
        match entry {
            Some(start) => {
                let mut end = start + 1;
                while end < closing && lines[end].starts_with(|ch: char| ch == ' ' || ch == '\t') {
                    end += 1;
                }
                lines.splice(start..end, rendered);
            }
            None => {
                if replacement.is_some() {
                    lines.splice(closing..closing, rendered);
                    closing += 1;
                    let _ = closing;
                }
            }
        }
    }
    lines.concat()
}

/// Extracts the pending-promotion receipt (source hash and file) that a
/// half-finished move leaves in the workspace decision.
fn pending_receipt(text: &str) -> Option<(String, String)> {
    let raw = frontmatter_value(text, "promotion_pending")?;
    // Receipts appear either as a block mapping or inline flow mapping.
    let flattened = raw.replace('{', " ").replace('}', " ");
    let field = |name: &str| -> Option<String> {
        for segment in flattened.split(',') {
            let segment = segment.trim();
            if let Some(value) = segment.strip_prefix(name) {
                let value = value.trim().strip_prefix(':')?.trim();
                let value = plain_scalar_value(value);
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
        None
    };
    Some((field("sourceHash")?, field("sourceFile")?))
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let tmp_name = format!(
        ".{}.tmp{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        counter
    );
    let tmp = path.with_file_name(tmp_name);
    fs::write(&tmp, content).map_err(|error| error.to_string())?;
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })
}

struct PendingReceipt {
    decision: crate::decisions::Decision,
    source_hash: String,
    source_file: String,
}

fn scan_pending_receipts(
    ws_store: &crate::decisions::DecisionStore,
    project_id: &str,
    decision_id: &str,
) -> Vec<PendingReceipt> {
    let mut receipts = Vec::new();
    for decision in ws_store.list_decisions().unwrap_or_default() {
        let matches = decision.source_project.as_deref() == Some(project_id)
            && decision
                .source_decision_id
                .as_deref()
                .is_some_and(|source| crate::decisions::decision_ids_equal(source, decision_id));
        if !matches {
            continue;
        }
        let Ok(text) = fs::read_to_string(ws_store.file_path(&decision)) else {
            continue;
        };
        if let Some((source_hash, source_file)) = pending_receipt(&text) {
            receipts.push(PendingReceipt {
                decision,
                source_hash,
                source_file,
            });
        }
    }
    receipts
}

/// Moves one active project decision into the workspace records store.
///
/// The workspace copy keeps `source_project` and `source_decision`
/// provenance and is published with a pending receipt before the project
/// copy is removed, so a process that stops mid-move leaves a receipt a
/// retry can finish without duplicating the decision.
pub fn promote_workspace_decision(
    workspace_file: &Path,
    project_id: &str,
    decision_id: &str,
    expected_project_path: Option<&Path>,
) -> Result<crate::decisions::Decision, PromotionError> {
    let location = workspace_record_location(workspace_file).map_err(PromotionError::Failed)?;
    let entry = require_workspace_project(&location.projects, project_id)
        .map_err(PromotionError::Failed)?;
    if let Some(expected) = expected_project_path {
        if expected != entry.path {
            return Err(PromotionError::Refused(format!(
                "Project {project_id} now points to a different checkout. Reopen the workspace before moving its decision."
            )));
        }
    }
    let project_ctx = crate::project::ProjectContext::open(&entry.path)
        .map_err(|error| PromotionError::Failed(error.to_string()))?;
    let project_store = crate::decisions::DecisionStore::from_project(&project_ctx);
    let ws_backlog_path = location.root.join(&location.records_directory);
    let ws_store = crate::decisions::DecisionStore::from_roots(
        &location.root,
        &location.records_directory,
        &ws_backlog_path,
    );
    let failed = |message: String| PromotionError::Failed(message);
    let _project_create = project_store
        .lock_create()
        .map_err(|error| failed(error.to_string()))?;
    let _project_record = crate::locks::acquire_content_record_lock(
        &project_ctx.backlog_path,
        "decision",
        decision_id,
    )
    .map_err(|error| failed(error.to_string()))?;
    let _workspace_create = ws_store
        .lock_create()
        .map_err(|error| failed(error.to_string()))?;

    let source = project_store
        .get_decision(decision_id)
        .map_err(|error| failed(error.to_string()))?;
    if source.as_ref().is_some_and(|decision| decision.archived) {
        return Err(PromotionError::Refused(format!(
            "No active decision {decision_id} in {project_id}."
        )));
    }
    if let Some(record) = &source {
        if let Some(replacement) = record
            .superseded_by
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            return Err(PromotionError::Refused(format!(
                "Project decision {} names {replacement} as its replacement. In project {project_id}, clear its link with backlog decision edit <id> --superseded-by \"\". If both decisions move to this workspace, link them again using their workspace IDs.",
                record.id
            )));
        }
        if let Some(origin) = &record.source_question {
            let prefix = project_ctx.config.task_prefix.as_deref().unwrap_or("task");
            let tasks = crate::task::load_tasks(&project_ctx).unwrap_or_default();
            let pending = tasks
                .iter()
                .find(|task| crate::task::task_ids_equal(&task.id, &origin.task_id, prefix))
                .and_then(|task| {
                    task.questions
                        .iter()
                        .find(|question| question.index == origin.index)
                })
                .and_then(|question| question.pending_decision_id.clone());
            if let Some(pending_id) = pending {
                if crate::decisions::decision_ids_equal(&pending_id, &record.id) {
                    return Err(PromotionError::Refused(format!(
                        "Finish promoting {} Q{} to its project decision before moving {} to the workspace.",
                        origin.task_id, origin.index, record.id
                    )));
                }
            }
        }
    }
    let mut candidates = project_store
        .list_decisions()
        .map_err(|error| failed(error.to_string()))?;
    candidates.extend(project_store.list_archived_decisions().unwrap_or_default());
    if let Some(referring) = candidates.iter().find(|decision| {
        decision
            .superseded_by
            .as_deref()
            .is_some_and(|value| crate::decisions::decision_ids_equal(value, decision_id))
    }) {
        let remedy = if referring.archived {
            "Restore the archived decision, then clear or change"
        } else {
            "Clear or change"
        };
        return Err(PromotionError::Refused(format!(
            "Project decision {} names {decision_id} as its replacement. {remedy} its superseded_by before moving {decision_id}.",
            referring.id
        )));
    }

    let receipts = scan_pending_receipts(&ws_store, project_id, decision_id);
    if receipts.len() > 1 {
        return Err(PromotionError::Refused(format!(
            "Multiple workspace files claim an unfinished promotion of {project_id}/{decision_id}. Review the files before continuing."
        )));
    }
    let pending = receipts.into_iter().next();
    if source.is_none() && pending.is_none() {
        return Err(PromotionError::Refused(format!(
            "No active decision {decision_id} in {project_id}."
        )));
    }
    let ws_id = match &pending {
        Some(receipt) => receipt.decision.id.clone(),
        None => ws_store
            .allocate_next_id()
            .map_err(|error| failed(error.to_string()))?,
    };
    let _workspace_record =
        crate::locks::acquire_content_record_lock(&ws_backlog_path, "decision", &ws_id)
            .map_err(|error| failed(error.to_string()))?;
    let commit_removal = crate::git_write::auto_commit_enabled(&project_ctx);
    let from_path = source
        .as_ref()
        .map(|record| project_store.file_path(record));
    let bytes = match &from_path {
        Some(path) => {
            Some(fs::read(path).map_err(|error| failed(node_io_message("open", path, &error)))?)
        }
        None => None,
    };
    let source_hash = bytes.as_ref().map(|data| crate::locks::sha256_hex(data));
    let (target_path, published) = if let Some(receipt) = &pending {
        if let (Some(hash), Some(_)) = (&source_hash, &source) {
            if receipt.source_hash != *hash {
                return Err(PromotionError::Failed(format!(
                    "The project decision changed after promotion began. Compare it with workspace {ws_id} before finishing the move."
                )));
            }
        }
        let target = ws_store.file_path(&receipt.decision);
        let text = fs::read_to_string(&target)
            .map_err(|error| failed(node_io_message("open", &target, &error)))?;
        (target, text)
    } else {
        let record = source.clone().expect("source checked with pending above");
        let from = from_path.clone().expect("source file checked above");
        let original = String::from_utf8(bytes.clone().unwrap_or_default()).map_err(|_| {
            failed(format!(
                "Decision {} has no readable front matter.",
                record.id
            ))
        })?;
        if find_closing_header(&header_lines(&original)).is_none() {
            return Err(PromotionError::Failed(format!(
                "Decision {} has no readable front matter.",
                record.id
            )));
        }
        let source_file = from
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let hash = source_hash.clone().unwrap_or_default();
        let published = update_frontmatter(
            &original,
            &[
                ("id", Some(vec![format!("id: {}", yaml_value_line(&ws_id))])),
                (
                    "source_project",
                    Some(vec![format!(
                        "source_project: {}",
                        yaml_value_line(project_id)
                    )]),
                ),
                (
                    "source_decision",
                    Some(vec![format!(
                        "source_decision: {}",
                        yaml_value_line(&record.id)
                    )]),
                ),
                (
                    "promotion_pending",
                    Some(vec![
                        "promotion_pending:".to_string(),
                        format!("  sourceHash: {}", yaml_value_line(&hash)),
                        format!("  sourceFile: {}", yaml_value_line(&source_file)),
                    ]),
                ),
            ],
        );
        let name = format!(
            "{} - {}.md",
            ws_id,
            crate::mutate::sanitize_filename(&record.title)
        );
        let target = ws_store.decisions_dir().join(name);
        write_atomic(&target, &published).map_err(PromotionError::Failed)?;
        (target, published)
    };
    if let (Some(from), Some(expected_bytes)) = (&from_path, &bytes) {
        let unchanged = fs::read(from).is_ok_and(|current| current == *expected_bytes);
        if !unchanged {
            if pending.is_none() {
                let _ = fs::remove_file(&target_path);
            }
            return Err(PromotionError::Failed(
                "The project decision changed during promotion. Try again.".to_string(),
            ));
        }
        if let Err(error) = fs::remove_file(from) {
            if pending.is_none() {
                let _ = fs::remove_file(&target_path);
            }
            return Err(PromotionError::Failed(error.to_string()));
        }
    }
    let mut moved =
        crate::decisions::parse_decision(&published).map_err(|error| failed(error.to_string()))?;
    moved.path = target_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if commit_removal {
        let source_file = pending
            .as_ref()
            .map(|receipt| receipt.source_file.clone())
            .or_else(|| {
                from_path.as_ref().and_then(|from| {
                    from.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_default();
        let old_path = project_store.decisions_dir().join(&source_file);
        let step = (|| -> Result<(), String> {
            crate::git_write::stage_add_file(&project_ctx, &old_path)
                .map_err(|error| error.to_string())?;
            crate::git_write::commit_files(
                &project_ctx,
                &format!("backlog: Move {decision_id} to workspace as {}", moved.id),
                &[old_path],
            )
            .map_err(|error| error.to_string())
        })();
        if step.is_err() {
            return Err(PromotionError::Failed(format!(
                "Moved {decision_id} to workspace {}, but its deletion could not be committed in {project_id}. Retry the promotion to finish.",
                moved.id
            )));
        }
    }
    let published_now = fs::read_to_string(&target_path)
        .map_err(|error| failed(node_io_message("open", &target_path, &error)))?;
    let finished = update_frontmatter(&published_now, &[("promotion_pending", None)]);
    write_atomic(&target_path, &finished).map_err(PromotionError::Failed)?;
    let mut result =
        crate::decisions::parse_decision(&finished).map_err(|error| failed(error.to_string()))?;
    result.path = moved.path;
    Ok(result)
}
