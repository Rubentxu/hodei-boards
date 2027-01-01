//! Writing decision records: create, update, archive, restore and
//! delete, plus serialization and rendering.

use std::fs;
use std::path::{Path, PathBuf};

use super::io_error;
use super::links::{
    decision_id_key, decision_ids_equal, extract_decision_id_from_filename, normalize_decision_id,
};
use super::parse::{flow_header_entries, parse_decision};
use super::questions::format_source_question;
use super::{
    Decision, DecisionChainLink, DecisionChange, DecisionCreateInput, DecisionError, DecisionStore,
    DecisionUpdateInput, DECISION_LOCK_SCOPE,
};
use crate::decisions_sections::{
    assert_decision_section_input, build_decision_body, update_decision_sections,
};
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock_at, sha256_hex, utc_now_timestamp,
};
use crate::mutate::{
    move_to_new_path, sanitize_filename, write_document_atomically, write_new_file_owned,
    yaml_scalar, AtomicWrite, MutationError,
};
use crate::task::parse_task;

impl DecisionStore {
    /// Acquires the project create lock for a multi-step decision operation.
    pub fn lock_create(&self) -> Result<crate::locks::CreateLockGuard, DecisionError> {
        self.ensure_checkout_current()?;
        Ok(acquire_create_lock_at(&self.create_lock_dir)?)
    }

    /// Allocates the next free decision ID; callers hold the project create lock.
    pub fn allocate_next_id(&self) -> Result<String, DecisionError> {
        self.generate_next_decision_id()
    }

    /// Resolves the write status for a new or updated decision.
    pub fn write_status(&self, status: Option<&str>) -> Result<String, DecisionError> {
        self.resolve_write_status(status)
    }

    /// Writes a new decision file while the caller holds the project create lock.
    pub fn save_new_with_guard(
        &self,
        decision: Decision,
        guard: &crate::locks::CreateLockGuard,
    ) -> Result<Decision, DecisionError> {
        guard.ensure_owned()?;
        self.save_new_decision(decision, guard)
    }

    fn generate_next_decision_id(&self) -> Result<String, DecisionError> {
        let mut ids: Vec<String> = Vec::new();
        for decision in self
            .list_decisions()?
            .into_iter()
            .chain(self.list_archived_decisions()?.into_iter())
        {
            ids.push(decision.id.clone());
            if let Some(id) = extract_decision_id_from_filename(&decision.path) {
                ids.push(id);
            }
        }
        let mut max: u128 = 0;
        for id in &ids {
            let lower = id.to_lowercase();
            let Some(rest) = lower.strip_prefix("decision-") else {
                continue;
            };
            if rest.is_empty() || !rest.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            if let Ok(value) = rest.parse::<u128>() {
                if value > max {
                    max = value;
                }
            }
        }
        let next = max + 1;
        let formatted = match self.zero_padded_ids {
            Some(width) if width > 0 => format!("{:0width$}", next, width = width as usize),
            _ => next.to_string(),
        };
        Ok(format!("decision-{formatted}"))
    }

    fn resolve_write_status(&self, status: Option<&str>) -> Result<String, DecisionError> {
        let statuses = if self.decision_statuses.is_empty() {
            crate::config::DEFAULT_DECISION_STATUSES
                .iter()
                .map(|value| (*value).to_string())
                .collect::<Vec<_>>()
        } else {
            self.decision_statuses.clone()
        };
        let compact = |value: &str| -> String {
            value
                .chars()
                .filter(|ch| ch.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let canonical = |wanted: &str| -> Option<String> {
            let wanted_key = compact(wanted);
            statuses
                .iter()
                .find(|candidate| compact(candidate) == wanted_key)
                .cloned()
        };
        match status {
            Some(value) => match canonical(value) {
                Some(found) => Ok(found),
                None => Err(DecisionError::Validation(format!(
                    "Invalid status: {value}. Valid statuses are: {}",
                    statuses.join(", ")
                ))),
            },
            None => Ok(canonical("proposed")
                .or_else(|| statuses.first().cloned())
                .unwrap_or_else(|| "proposed".to_string())),
        }
    }

    /// Creates one decision with a fresh ID under the project create lock.
    pub fn create_decision(&self, input: DecisionCreateInput) -> Result<Decision, DecisionError> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DecisionError::Validation(
                "Decision title cannot be empty.".to_string(),
            ));
        }
        assert_decision_section_input(input.context.as_deref(), "Context")?;
        assert_decision_section_input(input.decision.as_deref(), "Decision")?;
        assert_decision_section_input(input.consequences.as_deref(), "Consequences")?;
        assert_decision_section_input(input.alternatives.as_deref(), "Alternatives")?;
        let status = self.resolve_write_status(input.status.as_deref())?;
        self.ensure_checkout_current()?;
        let guard = acquire_create_lock_at(&self.create_lock_dir)?;
        let id = self.generate_next_decision_id()?;
        let decision = Decision {
            id: normalize_decision_id(&id),
            title,
            date: utc_now_timestamp(),
            status,
            updated_date: None,
            superseded_by: None,
            resolution_reason: None,
            context: input.context.unwrap_or_default(),
            decision: input.decision.unwrap_or_default(),
            consequences: input.consequences.unwrap_or_default(),
            alternatives: input.alternatives,
            source_question: None,
            source_project: None,
            source_decision_id: None,
            promotion_id: None,
            raw_content: String::new(),
            archived: false,
            path: String::new(),
        };
        guard.ensure_owned()?;
        self.save_new_decision(decision, &guard)
    }

    fn save_new_decision(
        &self,
        mut decision: Decision,
        guard: &crate::locks::CreateLockGuard,
    ) -> Result<Decision, DecisionError> {
        decision.id = normalize_decision_id(&decision.id);
        let serialized = serialize_decision(&decision, None)?;
        let filename = format!(
            "{} - {}.md",
            decision.id,
            sanitize_filename(&decision.title)
        );
        decision.path = filename.clone();
        let directory = self.decisions_dir();
        fs::create_dir_all(&directory).map_err(|error| io_error(&directory, error))?;
        let target = directory.join(&filename);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(DecisionError::Validation(format!(
                "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                target.display()
            )));
        }
        let verify_owner =
            || -> Result<(), MutationError> { guard.ensure_owned().map_err(MutationError::Lock) };
        write_new_file_owned(&target, &serialized, &verify_owner)?;
        Ok(decision)
    }

    /// Updates a decision under its record lock.
    pub fn update_decision(&self, input: DecisionUpdateInput) -> Result<Decision, DecisionError> {
        self.ensure_checkout_current()?;
        let _create_guard = if input.superseded_by.is_some() {
            Some(acquire_create_lock_at(&self.create_lock_dir)?)
        } else {
            None
        };
        let guard = match decision_id_key(&input.id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let existing = self
            .get_decision(&input.id)?
            .ok_or_else(|| DecisionError::NotFound {
                id: input.id.clone(),
            })?;
        if existing.archived {
            return Err(DecisionError::Archived {
                id: existing.id.clone(),
            });
        }
        if let Some(title) = input.title.as_deref() {
            if title.trim().is_empty() {
                return Err(DecisionError::Validation(
                    "Decision title cannot be empty.".to_string(),
                ));
            }
        }
        for (value, title) in [
            (input.context.as_deref(), "Context"),
            (input.decision.as_deref(), "Decision"),
            (input.consequences.as_deref(), "Consequences"),
            (input.alternatives.as_deref(), "Alternatives"),
        ] {
            assert_decision_section_input(value, title)?;
        }
        let mut updated = existing.clone();
        if let Some(title) = input.title.as_deref() {
            updated.title = title.trim().to_string();
        }
        if let Some(status) = input.status.as_deref() {
            updated.status = self.resolve_write_status(Some(status))?;
        }
        if let Some(superseded) = input.superseded_by.as_deref() {
            if superseded.is_empty() {
                updated.superseded_by = None;
            } else {
                let replacement = self.get_decision(superseded)?.ok_or_else(|| {
                    DecisionError::Validation(format!(
                        "Replacement decision {superseded} not found."
                    ))
                })?;
                if replacement.archived {
                    return Err(DecisionError::Validation(format!(
                        "Replacement decision {} is archived and cannot supersede {}.",
                        replacement.id, existing.id
                    )));
                }
                let existing_key =
                    decision_id_key(&existing.id).unwrap_or_else(|| existing.id.to_lowercase());
                let replacement_key = decision_id_key(&replacement.id)
                    .unwrap_or_else(|| replacement.id.to_lowercase());
                if replacement_key == existing_key {
                    return Err(DecisionError::Validation(
                        "A decision cannot supersede itself.".to_string(),
                    ));
                }
                self.reject_supersession_cycle(&existing, &replacement)?;
                updated.superseded_by = Some(
                    decision_id_key(&replacement.id).unwrap_or_else(|| replacement.id.clone()),
                );
            }
        }
        if let Some(reason) = input.resolution_reason.as_deref() {
            let trimmed = reason.trim();
            updated.resolution_reason = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(value) = input.context {
            updated.context = value;
        }
        if let Some(value) = input.decision {
            updated.decision = value;
        }
        if let Some(value) = input.consequences {
            updated.consequences = value;
        }
        if let Some(value) = input.alternatives {
            updated.alternatives = Some(value);
        }
        let content_changed = updated.title != existing.title
            || updated.context != existing.context
            || updated.decision != existing.decision
            || updated.consequences != existing.consequences
            || updated.alternatives != existing.alternatives;
        if content_changed
            && input.status.is_none()
            && !input.preserve_approval
            && is_approval_status(&existing.status)
        {
            updated.status = self.resolve_write_status(None)?;
        }
        let old_path = self.file_path(&existing);
        let original_bytes = fs::read(&old_path).map_err(|error| io_error(&old_path, error))?;
        // Revision fence (HDB-326, mirroring documents/lifecycle): the
        // stored bytes are re-read here, inside the record lock, and
        // their SHA-256 is compared against the caller's expectation
        // before anything is serialized or written. A mismatch fails
        // closed with Conflict and writes nothing; the caller's draft
        // stays theirs to refresh and retry. Absent expectation keeps
        // the legacy unfenced write.
        if let Some(expected) = input.expected_revision.as_deref() {
            let current_revision = sha256_hex(&original_bytes);
            if current_revision != expected {
                return Err(DecisionError::Conflict {
                    id: existing.id.clone(),
                    expected_revision: expected.to_string(),
                    current_revision,
                });
            }
        }
        let original = String::from_utf8(original_bytes).map_err(|_| {
            DecisionError::Validation(format!(
                "Cannot save {}: its file is not valid UTF-8 text.",
                existing.id
            ))
        })?;
        let initial = serialize_decision(&updated, Some(&original))?;
        if initial == original {
            return Ok(existing);
        }
        updated.date = existing.date.clone();
        updated.updated_date = Some(utc_now_timestamp());
        let serialized = serialize_decision(&updated, Some(&original))?;
        // Keep the existing on-disk name when the title is unchanged: a
        // Backlog.md 2.x decision file may omit the ID prefix, and an
        // edit to its body must not silently rename it or break links.
        let filename = if updated.title == existing.title && !existing.path.is_empty() {
            existing.path.clone()
        } else {
            format!(
                "{} - {}.md",
                normalize_decision_id(&updated.id),
                sanitize_filename(&updated.title)
            )
        };
        validate_flat_filename(&filename)?;
        updated.id = normalize_decision_id(&updated.id);
        updated.path = filename;
        let target = self.decisions_dir().join(&updated.path);
        let expected_preimage = sha256_hex(original.as_bytes());
        let verify_owner = || -> Result<(), MutationError> {
            if let Some(guard) = guard.as_ref() {
                guard.ensure_owned().map_err(MutationError::Lock)?;
            }
            Ok(())
        };
        let changed = || MutationError::TaskChanged {
            id: existing.id.clone(),
        };
        let spec = AtomicWrite {
            expected_preimage: &expected_preimage,
            verify_owner: &verify_owner,
            changed: &changed,
        };
        write_document_atomically(&old_path, &target, &serialized, &spec)?;
        self.get_decision(&updated.id)?
            .ok_or_else(|| DecisionError::NotFound {
                id: updated.id.clone(),
            })
    }

    /// Walks the forward supersession chain starting at `decision`.
    /// Stops safely on missing targets or cycles.
    pub fn supersession_chain(
        &self,
        decision: &Decision,
    ) -> Result<Vec<DecisionChainLink>, DecisionError> {
        self.supersession_chain_where(decision, |_| true)
    }

    /// Walks the forward supersession chain starting at `decision`, stopping
    /// at the first link rejected by `allow` so unauthorized records never
    /// leak their metadata into the chain.
    pub fn supersession_chain_where<F>(
        &self,
        decision: &Decision,
        mut allow: F,
    ) -> Result<Vec<DecisionChainLink>, DecisionError>
    where
        F: FnMut(&Decision) -> bool,
    {
        let mut chain = Vec::new();
        let mut visited = std::collections::HashSet::new();
        let mut current = decision.clone();
        loop {
            if !allow(&current) {
                break;
            }
            let key = decision_id_key(&current.id).unwrap_or_else(|| current.id.to_lowercase());
            if !visited.insert(key) {
                break;
            }
            chain.push(DecisionChainLink {
                id: current.id.clone(),
                title: current.title.clone(),
                status: current.status.clone(),
                resolution_reason: current.resolution_reason.clone(),
                archived: current.archived,
            });
            let Some(next_id) = current.superseded_by.as_deref() else {
                break;
            };
            let Some(next) = self.get_decision(next_id)? else {
                break;
            };
            current = next;
        }
        Ok(chain)
    }

    fn reject_supersession_cycle(
        &self,
        existing: &Decision,
        replacement: &Decision,
    ) -> Result<(), DecisionError> {
        let existing_key =
            decision_id_key(&existing.id).unwrap_or_else(|| existing.id.to_lowercase());
        let mut visited = std::collections::HashSet::new();
        let mut path = vec![existing.id.clone()];
        let mut current = replacement.clone();
        loop {
            let current_key =
                decision_id_key(&current.id).unwrap_or_else(|| current.id.to_lowercase());
            path.push(current.id.clone());
            if current_key == existing_key {
                return Err(DecisionError::Validation(format!(
                    "Cannot supersede {} with {}: this would create a cycle ({}).",
                    existing.id,
                    replacement.id,
                    path.join(" -> ")
                )));
            }
            if !visited.insert(current_key) {
                return Ok(());
            }
            let Some(next_id) = current.superseded_by.as_deref() else {
                return Ok(());
            };
            let Some(next) = self.get_decision(next_id)? else {
                return Ok(());
            };
            current = next;
        }
    }

    /// Archives a decision by moving its file unchanged to archive/decisions.
    pub fn archive_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.move_decision(id, "archive")
    }

    /// Lists task, archived task and draft IDs that link to this decision in `documentation`.
    pub fn linking_record_ids(&self, record: &Decision) -> Vec<String> {
        let project_path = self.content_record_project_path(record);
        let mut alternate = record.clone();
        alternate.archived = !record.archived;
        let alternate_project_path = self.content_record_project_path(&alternate);
        self.list_records_documenting(&[project_path, alternate_project_path])
    }

    /// Restores an archived decision to the decisions folder.
    pub fn restore_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.move_decision(id, "restore")
    }

    fn move_decision(
        &self,
        id: &str,
        direction: &'static str,
    ) -> Result<Option<DecisionChange>, DecisionError> {
        self.ensure_checkout_current()?;
        let guard = match decision_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let Some(record) = self.get_decision(id)? else {
            return Ok(None);
        };
        if direction == "archive" && record.archived {
            return Err(DecisionError::Archived { id: record.id });
        }
        if direction != "archive" && !record.archived {
            return Err(DecisionError::NotArchived {
                id: record.id,
                operation: "restore",
            });
        }
        let from_path = self.file_path(&record);
        let listed_as_documenting_by =
            self.list_records_documenting(&[self.content_record_project_path(&record)]);
        let mut moved = record.clone();
        moved.archived = direction == "archive";
        let to_path = self.file_path(&moved);
        if fs::symlink_metadata(&to_path).is_ok() {
            return Err(DecisionError::FileExists {
                id: record.id,
                operation: direction,
                path: self.content_record_project_path(&moved),
            });
        }
        if let Some(parent) = to_path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        match move_to_new_path(&from_path, &to_path) {
            Ok(()) => {}
            Err(MutationError::Validation(_)) => {
                return Err(DecisionError::FileExists {
                    id: record.id,
                    operation: direction,
                    path: self.content_record_project_path(&moved),
                });
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Some(DecisionChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    /// Permanently deletes an archived decision file, releasing its ID.
    pub fn delete_decision(&self, id: &str) -> Result<Option<DecisionChange>, DecisionError> {
        self.ensure_checkout_current()?;
        let guard = match decision_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DECISION_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let Some(record) = self.get_decision(id)? else {
            return Ok(None);
        };
        if !record.archived {
            return Err(DecisionError::NotArchived {
                id: record.id,
                operation: "delete",
            });
        }
        let archived_path = self.file_path(&record);
        let project_path = self.content_record_project_path(&record);
        let mut active = record.clone();
        active.archived = false;
        let active_project_path = self.content_record_project_path(&active);
        let listed_as_documenting_by =
            self.list_records_documenting(&[project_path.clone(), active_project_path]);
        let content = fs::read_to_string(&archived_path).map_err(|_| {
            DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} cannot be read as a decision.",
                record.id
            ))
        })?;
        let stored = parse_decision(&content).map_err(|_| {
            DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} cannot be read as a decision.",
                record.id
            ))
        })?;
        if !decision_ids_equal(&stored.id, &record.id) {
            return Err(DecisionError::Validation(format!(
                "The file of decision {} was not removed: {project_path} is the file of {}.",
                record.id, stored.id
            )));
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        fs::remove_file(&archived_path).map_err(|error| io_error(&archived_path, error))?;
        Ok(Some(DecisionChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    fn list_records_documenting(&self, project_paths: &[String]) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let directories = [
            self.backlog_path.join("tasks"),
            self.backlog_path.join("archive").join("tasks"),
            self.backlog_path.join("drafts"),
        ];
        for directory in directories {
            for path in walk_markdown_files(&directory) {
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(task) = parse_task(&content, Some(&path)) else {
                    continue;
                };
                if task.documentation.iter().any(|entry| {
                    project_paths
                        .iter()
                        .any(|project_path| documentation_entry_names_file(entry, project_path))
                }) && !ids.contains(&task.id)
                {
                    ids.push(task.id);
                }
            }
        }
        ids
    }
}

fn validate_flat_filename(name: &str) -> Result<(), DecisionError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(DecisionError::Validation(format!(
            "Decision path must be one file name in its folder: {name}"
        )));
    }
    Ok(())
}

fn walk_markdown_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                files.push(path);
            }
        }
    }
    files
}

fn documentation_entry_names_file(entry: &str, project_path: &str) -> bool {
    let normalize = |value: &str| {
        value
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_lowercase()
    };
    normalize(entry) == normalize(project_path)
}

fn is_approval_status(status: &str) -> bool {
    let compact: String = status
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    matches!(compact.as_str(), "accepted" | "approved" | "aceptada")
}

/// Strips structural marker lines from a decision body for plain display.
#[must_use]
pub fn strip_decision_section_markers(content: &str) -> String {
    crate::decisions_sections::strip_decision_section_markers(content)
}

/// Formats the human-readable decision view.
#[must_use]
pub fn format_decision_plain_text(decision: &Decision) -> String {
    format_decision_plain_text_with_chain(decision, &[])
}

/// Formats the human-readable decision view including its supersession chain.
#[must_use]
pub fn format_decision_plain_text_with_chain(
    decision: &Decision,
    chain: &[DecisionChainLink],
) -> String {
    let mut lines = vec![format!("{} - {}", decision.id, decision.title)];
    if decision.archived {
        lines.push("Archived — read-only. Restore before editing.".to_string());
    }
    lines.push(format!("Date: {}", decision.date));
    lines.push(format!("Status: {}", decision.status));
    if let Some(reason) = decision
        .resolution_reason
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("Resolution reason: {reason}"));
    }
    if let Some(source) = &decision.source_question {
        let project = decision
            .source_project
            .as_deref()
            .map(|value| format!("{value}/"))
            .unwrap_or_default();
        lines.push(format!(
            "Source question: {project}{}",
            format_source_question(source)
        ));
    }
    if let Some(replacement) = &decision.superseded_by {
        lines.push(format!("Superseded by: {replacement}"));
    }
    if chain.len() > 1 {
        let summary = chain
            .iter()
            .map(|link| format!("{} ({})", link.id, link.status))
            .collect::<Vec<_>>()
            .join(" -> ");
        lines.push(format!("Supersession chain: {summary}"));
    }
    if let Some(updated) = &decision.updated_date {
        lines.push(format!("Updated: {updated}"));
    }
    format!(
        "{}\n\n{}",
        lines.join("\n"),
        strip_decision_section_markers(&decision.raw_content)
    )
}

/// Builds one decision Markdown source from the model.
pub fn serialize_decision(
    decision: &Decision,
    original: Option<&str>,
) -> Result<String, DecisionError> {
    if let Some(original) = original {
        return serialize_decision_update(decision, original);
    }
    let body = build_decision_body(decision)?;
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(&decision.id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(&decision.title)));
    out.push_str(&format!("date: {}\n", yaml_scalar(&decision.date)));
    out.push_str(&format!("status: {}\n", yaml_scalar(&decision.status)));
    if let Some(updated) = decision
        .updated_date
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("updated_date: {}\n", yaml_scalar(updated)));
    }
    if let Some(replacement) = decision
        .superseded_by
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("superseded_by: {}\n", yaml_scalar(replacement)));
    }
    if let Some(reason) = decision
        .resolution_reason
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("resolution_reason: {}\n", yaml_scalar(reason)));
    }
    if let Some(source) = &decision.source_question {
        out.push_str(&format!(
            "source_question: {}\n",
            yaml_scalar(&format_source_question(source))
        ));
    }
    if let Some(project) = decision
        .source_project
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("source_project: {}\n", yaml_scalar(project)));
    }
    if let Some(source) = decision
        .source_decision_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("source_decision: {}\n", yaml_scalar(source)));
    }
    if let Some(promotion) = decision
        .promotion_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("answer_promotion: {}\n", yaml_scalar(promotion)));
    }
    out.push_str("---\n");
    out.push_str(&body);
    Ok(out)
}

fn serialize_decision_update(decision: &Decision, original: &str) -> Result<String, DecisionError> {
    let previous = parse_decision(original)?;
    let header_split = split_header_text(original)?;
    let newline = header_split.newline;
    let body = update_decision_sections(header_split.body, decision, newline)?;
    let metadata: [(&str, Option<String>, Option<String>); 7] = [
        (
            "id",
            if decision.id != previous.id {
                Some(decision.id.clone())
            } else {
                None
            },
            None,
        ),
        (
            "title",
            if decision.title != previous.title {
                Some(decision.title.clone())
            } else {
                None
            },
            None,
        ),
        (
            "date",
            if decision.date != previous.date {
                Some(decision.date.clone())
            } else {
                None
            },
            None,
        ),
        (
            "status",
            if decision.status != previous.status {
                Some(decision.status.clone())
            } else {
                None
            },
            None,
        ),
        (
            "updated_date",
            if decision.updated_date != previous.updated_date {
                decision.updated_date.clone()
            } else {
                None
            },
            None,
        ),
        (
            "superseded_by",
            if decision.superseded_by != previous.superseded_by {
                decision.superseded_by.clone()
            } else {
                None
            },
            None,
        ),
        (
            "resolution_reason",
            if decision.resolution_reason != previous.resolution_reason {
                decision.resolution_reason.clone()
            } else {
                None
            },
            None,
        ),
    ];
    let mut header = header_split.header.to_string();
    for (key, new_value, _) in metadata {
        let changed = match key {
            "id" => decision.id != previous.id,
            "title" => decision.title != previous.title,
            "date" => decision.date != previous.date,
            "status" => decision.status != previous.status,
            "updated_date" => decision.updated_date != previous.updated_date,
            "superseded_by" => decision.superseded_by != previous.superseded_by,
            "resolution_reason" => decision.resolution_reason != previous.resolution_reason,
            _ => false,
        };
        if !changed {
            continue;
        }
        header = apply_decision_header_change(
            &header,
            key,
            new_value.as_deref(),
            newline,
            &decision.id,
        )?;
    }
    Ok(format!("{header}{body}"))
}

struct HeaderSplit<'a> {
    header: &'a str,
    body: &'a str,
    newline: &'static str,
}

fn split_header_text(source: &str) -> Result<HeaderSplit<'_>, DecisionError> {
    let bom = if source.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let bytes = source.as_bytes();
    let pos = bom;
    let first_end = bytes[pos..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| pos + offset)
        .unwrap_or(bytes.len());
    let opening = source[pos..first_end].trim_end_matches('\r');
    if !opening.starts_with("---") {
        return Err(DecisionError::Validation(
            "Decision Markdown must start with a YAML frontmatter header.".to_string(),
        ));
    }
    let mut cursor = if first_end < bytes.len() {
        first_end + 1
    } else {
        first_end
    };
    while cursor <= bytes.len() {
        let line_end = bytes[cursor..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| cursor + offset)
            .unwrap_or(bytes.len());
        let line = source[cursor..line_end].trim_end_matches('\r');
        if line == "---" {
            let next = if line_end < bytes.len() {
                line_end + 1
            } else {
                line_end
            };
            let newline = if source[..next].contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            return Ok(HeaderSplit {
                header: &source[..next],
                body: &source[next..],
                newline,
            });
        }
        if line_end >= bytes.len() {
            break;
        }
        cursor = line_end + 1;
    }
    Err(DecisionError::Validation(
        "Decision frontmatter header is not closed.".to_string(),
    ))
}

/// The refusal reported when a metadata entry cannot be changed in place.
fn decision_header_change_refused(decision_id: &str, key: &str) -> DecisionError {
    DecisionError::Validation(format!(
        "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
    ))
}

fn apply_decision_header_change(
    header: &str,
    key: &str,
    value: Option<&str>,
    newline: &str,
    decision_id: &str,
) -> Result<String, DecisionError> {
    let mut lines: Vec<String> = Vec::new();
    let mut start = 0usize;
    let bytes = header.as_bytes();
    while start < bytes.len() {
        let end = bytes[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| start + offset + 1)
            .unwrap_or(bytes.len());
        lines.push(header[start..end].to_string());
        start = end;
    }
    if lines.len() < 2 {
        return Err(DecisionError::Validation(format!(
            "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
        )));
    }
    let closing_index = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| line.trim_end_matches(['\r', '\n']) == "---")
        .map(|(index, _)| index)
        .ok_or_else(|| {
            DecisionError::Validation(format!(
                "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
            ))
        })?;
    // A YAML flow mapping keeps every key on one line: rewrite the whole header as
    // block entries, the way the reference writer does, before changing a key.
    if let Some(entries) = flow_header_entries(&lines[1..closing_index]) {
        if key == "status" {
            return Err(decision_header_change_refused(decision_id, key));
        }
        let mut block: Vec<String> = Vec::with_capacity(entries.len() + 1);
        if let Some(value) = value {
            block.push(format!("{key}: {}{}", yaml_scalar(value), newline));
        }
        for entry in &entries {
            if entry.key == key {
                continue;
            }
            block.push(format!(
                "{}: {}{}",
                entry.source_key, entry.source_value, newline
            ));
        }
        let mut rewritten: Vec<String> = vec![lines[0].clone()];
        rewritten.extend(block);
        rewritten.extend(lines[closing_index..].iter().cloned());
        return Ok(rewritten.concat());
    }
    if key == "status" {
        if let Some(entry_index) = (1..closing_index).find(|index| {
            let line = lines[*index].trim_end_matches(['\r', '\n']);
            !line.starts_with(' ')
                && !line.starts_with('\t')
                && line.trim_start().starts_with("status")
                && line.contains(':')
        }) {
            let line = lines[entry_index].trim_end_matches(['\r', '\n']);
            let trimmed = line;
            let after = trimmed.strip_prefix("status").unwrap_or("");
            let after_trim = after.trim_start_matches(' ');
            if !after_trim.starts_with(':') {
                return Err(DecisionError::Validation(format!(
                    "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
                )));
            }
            let prefix_len = line.len() - after_trim.len() + 1;
            let bytes_line = line.as_bytes();
            let mut end = prefix_len;
            while end < bytes_line.len() && (bytes_line[end] == b' ' || bytes_line[end] == b'\t') {
                end += 1;
            }
            let prefix = &line[..end];
            let mut entry_end = entry_index + 1;
            let mut saw_blank_inside = false;
            while entry_end < closing_index {
                let candidate = lines[entry_end].trim_end_matches(['\r', '\n']);
                if candidate.starts_with(' ') || candidate.starts_with('\t') {
                    entry_end += 1;
                } else if candidate.is_empty() {
                    // A blank line between indented continuation lines belongs to a block value.
                    let next_indented = lines
                        .get(entry_end + 1)
                        .map(|next| next.starts_with(' ') || next.starts_with('\t'))
                        .unwrap_or(false);
                    if next_indented {
                        saw_blank_inside = true;
                        entry_end += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            if saw_blank_inside {
                return Err(DecisionError::Validation(format!(
                    "Cannot save {decision_id}: the update would change preserved metadata or break a YAML reference. Edit the reference or its anchor in the file, then try again."
                )));
            }
            match value {
                Some(value) => {
                    let replacement = format!("{prefix}{}{newline}", yaml_scalar(value));
                    lines.splice(entry_index..entry_end, [replacement]);
                }
                None => {
                    lines.drain(entry_index..entry_end);
                }
            }
            return Ok(lines.concat());
        }
        return Err(DecisionError::Validation(format!(
            "Cannot save {decision_id}: the \"{key}\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again."
        )));
    }
    // Remove any existing top-level entry for this key.
    let mut filtered: Vec<String> = vec![lines[0].clone()];
    let mut index = 1usize;
    while index < closing_index {
        let line = lines[index].trim_end_matches(['\r', '\n']);
        let matches_key = !line.starts_with(' ')
            && !line.starts_with('\t')
            && line
                .split_once(':')
                .map(|(candidate, _)| candidate.trim() == key)
                .unwrap_or(false);
        if matches_key {
            index += 1;
            while index < closing_index {
                let next = lines[index].trim_end_matches(['\r', '\n']);
                if next.starts_with(' ') || next.starts_with('\t') {
                    index += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        filtered.push(lines[index].clone());
        index += 1;
    }
    if let Some(value) = value {
        let entry = format!("{key}: {}{newline}", yaml_scalar(value));
        let mut insert_position = 1usize;
        while insert_position < filtered.len() {
            let trimmed = filtered[insert_position].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                insert_position += 1;
            } else {
                break;
            }
        }
        filtered.insert(insert_position, entry);
    }
    for line in &lines[closing_index..] {
        filtered.push(line.clone());
    }
    Ok(filtered.concat())
}

/// Renders the versioned JSON view of one decision.
#[must_use]
pub fn render_decision_view_json(decision: &Decision) -> String {
    render_decision_view_json_with_chain(decision, &[], &[])
}

/// Renders the versioned JSON view of one decision with its supersession chain
/// and configured decision statuses.
#[must_use]
pub fn render_decision_view_json_with_chain(
    decision: &Decision,
    chain: &[DecisionChainLink],
    available_statuses: &[String],
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"schemaVersion\": 1,\n");
    out.push_str("  \"kind\": \"decision-view\",\n");
    out.push_str("  \"decision\": {\n");
    out.push_str(&format!("    \"id\": {},\n", json_string(&decision.id)));
    out.push_str(&format!(
        "    \"title\": {},\n",
        json_string(&decision.title)
    ));
    out.push_str(&format!(
        "    \"status\": {},\n",
        json_string(&decision.status)
    ));
    out.push_str(&format!(
        "    \"date\": {},\n",
        json_nullable(&decision.date)
    ));
    out.push_str(&format!(
        "    \"supersededBy\": {},\n",
        json_nullable_option(decision.superseded_by.as_deref())
    ));
    out.push_str(&format!(
        "    \"resolutionReason\": {},\n",
        json_nullable_option(decision.resolution_reason.as_deref())
    ));
    if !chain.is_empty() {
        out.push_str("    \"supersessionChain\": [");
        for (idx, link) in chain.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "\n      {{\"id\": {}, \"title\": {}, \"status\": {}, \"resolutionReason\": {}, \"archived\": {}}}",
                json_string(&link.id),
                json_string(&link.title),
                json_string(&link.status),
                json_nullable_option(link.resolution_reason.as_deref()),
                if link.archived { "true" } else { "false" }
            ));
        }
        out.push_str("\n    ],\n");
    }
    if !available_statuses.is_empty() {
        let encoded: Vec<String> = available_statuses
            .iter()
            .map(|status| json_string(status))
            .collect();
        out.push_str(&format!(
            "    \"availableStatuses\": [{}],\n",
            encoded.join(", ")
        ));
    }
    if let Some(project) = decision
        .source_project
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            "    \"sourceProject\": {},\n",
            json_string(project)
        ));
    }
    if let Some(source) = decision
        .source_decision_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            "    \"sourceDecisionId\": {},\n",
            json_string(source)
        ));
    }
    if let Some(source) = &decision.source_question {
        out.push_str("    \"sourceQuestion\": {\n");
        out.push_str(&format!(
            "      \"taskId\": {},\n",
            json_string(&source.task_id)
        ));
        out.push_str(&format!("      \"index\": {}\n", source.index));
        out.push_str("    },\n");
    }
    out.push_str(&format!(
        "    \"updatedAt\": {},\n",
        json_nullable_option(decision.updated_date.as_deref())
    ));
    out.push_str(&format!(
        "    \"archived\": {},\n",
        if decision.archived { "true" } else { "false" }
    ));
    out.push_str(&format!(
        "    \"content\": {}\n",
        json_string(&decision.raw_content)
    ));
    out.push_str("  }\n");
    out.push_str("}\n");
    out
}

/// Renders the versioned JSON list of active decisions.
#[must_use]
pub fn render_decision_list_json(
    decisions: &[Decision],
    total_cut: Option<(usize, Option<usize>)>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"schemaVersion\": 1,\n");
    out.push_str("  \"kind\": \"decision-list\",\n");
    out.push_str("  \"decisions\": [");
    for (position, decision) in decisions.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str("\n    {\n");
        out.push_str(&format!("      \"id\": {},\n", json_string(&decision.id)));
        out.push_str(&format!(
            "      \"title\": {},\n",
            json_string(&decision.title)
        ));
        out.push_str(&format!(
            "      \"status\": {},\n",
            json_string(&decision.status)
        ));
        out.push_str(&format!(
            "      \"date\": {},\n",
            json_nullable(&decision.date)
        ));
        out.push_str(&format!(
            "      \"supersededBy\": {}",
            json_nullable_option(decision.superseded_by.as_deref())
        ));
        if let Some(project) = decision
            .source_project
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            out.push_str(&format!(
                ",\n      \"sourceProject\": {}",
                json_string(project)
            ));
        }
        if let Some(source) = decision
            .source_decision_id
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            out.push_str(&format!(
                ",\n      \"sourceDecisionId\": {}",
                json_string(source)
            ));
        }
        out.push_str("\n    }");
    }
    if !decisions.is_empty() {
        out.push_str("\n  ]");
    } else {
        out.push_str("]");
    }
    if let Some((total, next)) = total_cut {
        out.push_str(&format!(",\n  \"total\": {total}"));
        match next {
            Some(next) => out.push_str(&format!(",\n  \"nextSkip\": {next}")),
            None => out.push_str(",\n  \"nextSkip\": null"),
        }
    }
    out.push_str("\n}\n");
    out
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn json_nullable(value: &str) -> String {
    if value.is_empty() {
        "null".to_string()
    } else {
        json_string(value)
    }
}

fn json_nullable_option(value: Option<&str>) -> String {
    match value.filter(|text| !text.is_empty()) {
        Some(text) => json_string(text),
        None => "null".to_string(),
    }
}
