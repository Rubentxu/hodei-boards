//! Cross-flag validation (HDB-179): resolves a raw parsed
//! argument set into a validated `TaskEditIntent` exactly once per
//! edit intention, and parses raw checklist indexes after target
//! resolution.

use hodei_boards_backlog::mutate::Patch;

use crate::cli::{parse_positive_index_list, split_cli_list};

use super::args::ParsedTaskEdit;
use super::label_intent::resolve_label_edit_intent;

/// A validated edit intention: every cross-flag rule has been decided
/// exactly once, and the remaining fields map one-to-one onto the
/// `EditTaskInput` patch. Raw checklist indexes stay raw here because
/// their diagnostic needs the resolved task ID; the adapter parses
/// them once via [`parse_task_edit_indexes`] after target resolution,
/// preserving the committed not-found-before-index-error order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskEditIntent {
    /// Positional IDs to edit, deduplicated.
    pub(crate) task_ids: Vec<String>,
    /// Whether `--plain` was given.
    pub(crate) plain: bool,
    /// Replacement title.
    pub(crate) title: Option<String>,
    /// Replacement description (last alias already applied).
    pub(crate) description: Option<String>,
    /// Replacement status, unvalidated: the domain decides validity
    /// and, for drafts, that only `Draft` is acceptable.
    pub(crate) status: Option<String>,
    /// Replacement assignees; `None` leaves them untouched.
    pub(crate) assignee: Option<Vec<String>>,
    /// Replacement labels from the typed label intent.
    pub(crate) labels: Option<Vec<String>>,
    /// Labels to add from the typed label intent.
    pub(crate) add_labels: Vec<String>,
    /// Labels to remove from the typed label intent.
    pub(crate) remove_labels: Vec<String>,
    /// Replacement priority.
    pub(crate) priority: Option<String>,
    /// Replacement type.
    pub(crate) task_type: Option<String>,
    /// Replacement project.
    pub(crate) project: Option<String>,
    /// Due date update as a tri-state patch.
    pub(crate) due_date: Patch<String>,
    /// Milestone update as a tri-state patch.
    pub(crate) milestone: Patch<String>,
    /// Parsed non-negative ordinal.
    pub(crate) ordinal: Option<i64>,
    /// Replacement dependencies.
    pub(crate) dependencies: Option<Vec<String>>,
    /// Replacement references.
    pub(crate) references: Option<Vec<String>>,
    /// References to add.
    pub(crate) add_references: Vec<String>,
    /// References to remove.
    pub(crate) remove_references: Vec<String>,
    /// Replacement documentation links.
    pub(crate) documentation: Option<Vec<String>>,
    /// Documentation links to add.
    pub(crate) add_documentation: Vec<String>,
    /// Documentation links to remove.
    pub(crate) remove_documentation: Vec<String>,
    /// Replacement modified files.
    pub(crate) modified_files: Option<Vec<String>>,
    /// Replacement acceptance criteria (`Some(vec![])` clears).
    pub(crate) acceptance_criteria_set: Option<Vec<String>>,
    /// Acceptance criteria to add, in flag order.
    pub(crate) ac_add: Vec<String>,
    /// Raw `--remove-ac` indexes.
    pub(crate) remove_ac_raw: Vec<String>,
    /// Raw `--check-ac` indexes.
    pub(crate) check_ac_raw: Vec<String>,
    /// Raw `--uncheck-ac` indexes.
    pub(crate) uncheck_ac_raw: Vec<String>,
    /// Definition of Done items to add.
    pub(crate) dod_add: Vec<String>,
    /// Raw `--remove-dod` indexes.
    pub(crate) remove_dod_raw: Vec<String>,
    /// Raw `--check-dod` indexes.
    pub(crate) check_dod_raw: Vec<String>,
    /// Raw `--uncheck-dod` indexes.
    pub(crate) uncheck_dod_raw: Vec<String>,
    /// Replacement implementation plan.
    pub(crate) plan: Option<String>,
    /// Plan chunks to append.
    pub(crate) append_plan: Vec<String>,
    /// Replacement implementation notes.
    pub(crate) notes: Option<String>,
    /// Notes chunks to append.
    pub(crate) append_notes: Vec<String>,
    /// Comment bodies to append.
    pub(crate) comment_values: Vec<String>,
    /// Author recorded for appended comments.
    pub(crate) comment_author: Option<String>,
    /// Replacement final summary.
    pub(crate) final_summary: Option<String>,
    /// Final summary chunks to append.
    pub(crate) append_final_summary: Vec<String>,
    /// Whether to clear the final summary.
    pub(crate) clear_final_summary: bool,
    /// Expected revision, checked by the domain under lock.
    pub(crate) expected_revision: Option<String>,
}

/// Validates a [`ParsedTaskEdit`] into a [`TaskEditIntent`].
///
/// This is the single validation pass for one edit intention, shared
/// verbatim by `task edit` and `draft edit`. Rule order and diagnostic
/// strings are the committed ones: multi-task field requirements
/// first, then the typed label intent, acceptance-criteria
/// combinations, due-date/milestone pairs, dependency/reference/
/// documentation combinations and finally the ordinal. On failure the
/// returned message is printed by the adapter through the edit-failure
/// channel; nothing has touched the filesystem yet.
pub(crate) fn validate_task_edit(parsed: ParsedTaskEdit) -> Result<TaskEditIntent, String> {
    let ParsedTaskEdit {
        task_ids,
        plain,
        title,
        description,
        description_seen,
        desc_seen,
        status,
        priority,
        task_type,
        project_value,
        assignee_values,
        assignee_seen,
        label_values,
        label_seen,
        add_label_values,
        remove_label_values,
        clear_labels,
        due_date,
        clear_due_date,
        ordinal_raw,
        milestone,
        clear_milestone,
        deps_values,
        deps_seen,
        clear_deps,
        ref_values,
        ref_seen,
        add_ref_values,
        remove_ref_values,
        clear_refs,
        doc_values,
        doc_seen,
        add_doc_values,
        remove_doc_values,
        clear_docs,
        modified_values,
        modified_seen,
        ac_add,
        ac_set,
        clear_ac,
        remove_ac_raw,
        check_ac_raw,
        uncheck_ac_raw,
        dod_add,
        remove_dod_raw,
        check_dod_raw,
        uncheck_dod_raw,
        plan,
        append_plan,
        notes,
        append_notes,
        comment_values,
        comment_author,
        final_summary,
        append_final_summary,
        clear_final_summary,
        expected_revision,
    } = parsed;
    let has_field_flag = title.is_some()
        || description.is_some()
        || assignee_seen
        || status.is_some()
        || label_seen
        || priority.is_some()
        || task_type.is_some()
        || project_value.is_some()
        || ordinal_raw.is_some()
        || milestone.is_some()
        || clear_milestone
        || due_date.is_some()
        || clear_due_date
        || clear_labels
        || !add_label_values.is_empty()
        || !remove_label_values.is_empty()
        || !ac_add.is_empty()
        || clear_ac
        || !dod_add.is_empty()
        || !remove_ac_raw.is_empty()
        || !remove_dod_raw.is_empty()
        || !check_ac_raw.is_empty()
        || !check_dod_raw.is_empty()
        || !uncheck_ac_raw.is_empty()
        || !uncheck_dod_raw.is_empty()
        || ac_set.is_some()
        || plan.is_some()
        || notes.is_some()
        || !comment_values.is_empty()
        || comment_author.is_some()
        || final_summary.is_some()
        || !append_plan.is_empty()
        || !append_notes.is_empty()
        || !append_final_summary.is_empty()
        || clear_final_summary
        || deps_seen
        || clear_deps
        || ref_seen
        || !add_ref_values.is_empty()
        || !remove_ref_values.is_empty()
        || clear_refs
        || doc_seen
        || !add_doc_values.is_empty()
        || !remove_doc_values.is_empty()
        || clear_docs
        || modified_seen;
    if task_ids.len() > 1 {
        if !has_field_flag {
            return Err(format!(
                "Cannot edit {} tasks without any field flag. Pass the change to apply to every task, for example --status \"In Progress\", or edit one task at a time to use the interactive editor.",
                task_ids.len()
            ));
        }
        let per_task_flags: Vec<(&str, bool)> = vec![
            ("--title", title.is_some()),
            ("--description", description_seen),
            ("--desc", desc_seen),
            ("--plan", plan.is_some()),
            ("--append-plan", !append_plan.is_empty()),
            ("--notes", notes.is_some()),
            ("--append-notes", !append_notes.is_empty()),
            ("--final-summary", final_summary.is_some()),
            ("--append-final-summary", !append_final_summary.is_empty()),
            ("--clear-final-summary", clear_final_summary),
            ("--comment", !comment_values.is_empty()),
            ("--comment-author", comment_author.is_some()),
            ("--ordinal", ordinal_raw.is_some()),
            ("--modified-file", modified_seen),
            ("--remove-ac", !remove_ac_raw.is_empty()),
            ("--check-ac", !check_ac_raw.is_empty()),
            ("--uncheck-ac", !uncheck_ac_raw.is_empty()),
            ("--remove-dod", !remove_dod_raw.is_empty()),
            ("--check-dod", !check_dod_raw.is_empty()),
            ("--uncheck-dod", !uncheck_dod_raw.is_empty()),
            ("--acceptance-criteria", ac_set.is_some()),
            ("--clear-ac", clear_ac),
            ("--ac", !ac_add.is_empty()),
            ("--dod", !dod_add.is_empty()),
        ];
        if let Some((flag, _)) = per_task_flags.iter().find(|(_, present)| *present) {
            return Err(format!(
                "Cannot use {flag} with more than one task ID. {flag} applies to one task only. Run backlog task edit once per task."
            ));
        }
    }
    let label_intent = resolve_label_edit_intent(
        label_seen,
        &label_values,
        &add_label_values,
        &remove_label_values,
        clear_labels,
    )?;
    if clear_ac
        && (ac_set.is_some()
            || !ac_add.is_empty()
            || !remove_ac_raw.is_empty()
            || !check_ac_raw.is_empty()
            || !uncheck_ac_raw.is_empty())
    {
        return Err("Cannot combine --clear-ac with --acceptance-criteria, --ac, --remove-ac, --check-ac, or --uncheck-ac. Use --clear-ac by itself.".to_string());
    }
    if ac_set.is_some()
        && (!ac_add.is_empty()
            || !remove_ac_raw.is_empty()
            || !check_ac_raw.is_empty()
            || !uncheck_ac_raw.is_empty())
    {
        return Err("Cannot combine --acceptance-criteria with --ac, --remove-ac, --check-ac, or --uncheck-ac. Use replacement by itself, or use only incremental operations.".to_string());
    }
    if due_date.is_some() && clear_due_date {
        return Err("Cannot use --due-date and --clear-due-date together.".to_string());
    }
    if milestone.is_some() && clear_milestone {
        return Err("Cannot use --milestone and --clear-milestone together.".to_string());
    }
    if clear_deps && !split_cli_list(&deps_values).is_empty() {
        return Err(
            "Cannot combine --clear-deps with --depends-on or --dep. Use --clear-deps by itself."
                .to_string(),
        );
    }
    let ref_list = split_cli_list(&ref_values);
    let add_ref_list = split_cli_list(&add_ref_values);
    let remove_ref_list = split_cli_list(&remove_ref_values);
    if clear_refs && !ref_list.is_empty() {
        return Err(
            "Cannot combine --clear-refs with --ref. Use --clear-refs by itself.".to_string(),
        );
    }
    if clear_refs && !add_ref_list.is_empty() {
        return Err(
            "Cannot combine --clear-refs with --add-ref. Use --clear-refs by itself.".to_string(),
        );
    }
    if clear_refs && !remove_ref_list.is_empty() {
        return Err(
            "Cannot combine --clear-refs with --remove-ref. Use --clear-refs by itself."
                .to_string(),
        );
    }
    if ref_seen && (!add_ref_list.is_empty() || !remove_ref_list.is_empty()) {
        return Err("Cannot combine --ref with --add-ref or --remove-ref. Use --ref a,b for the final full reference set, or use add/remove flags without --ref.".to_string());
    }
    let doc_list = split_cli_list(&doc_values);
    let add_doc_list = split_cli_list(&add_doc_values);
    let remove_doc_list = split_cli_list(&remove_doc_values);
    if clear_docs && !doc_list.is_empty() {
        return Err(
            "Cannot combine --clear-docs with --doc. Use --clear-docs by itself.".to_string(),
        );
    }
    if clear_docs && !add_doc_list.is_empty() {
        return Err(
            "Cannot combine --clear-docs with --add-doc. Use --clear-docs by itself.".to_string(),
        );
    }
    if clear_docs && !remove_doc_list.is_empty() {
        return Err(
            "Cannot combine --clear-docs with --remove-doc. Use --clear-docs by itself."
                .to_string(),
        );
    }
    if doc_seen && (!add_doc_list.is_empty() || !remove_doc_list.is_empty()) {
        return Err("Cannot combine --doc with --add-doc or --remove-doc. Use --doc a,b for the final full documentation set, or use add/remove flags without --doc.".to_string());
    }
    let ordinal = match ordinal_raw.as_deref() {
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(value) if value >= 0 => Some(value),
            _ => {
                return Err(format!(
                    "Invalid ordinal: {raw}. Must be a non-negative number."
                ));
            }
        },
        None => None,
    };
    let (labels, add_labels, remove_labels) = label_intent.patch_parts();
    Ok(TaskEditIntent {
        task_ids,
        plain,
        title,
        description,
        status,
        assignee: if assignee_seen {
            Some(split_cli_list(&assignee_values))
        } else {
            None
        },
        labels,
        add_labels,
        remove_labels,
        priority,
        task_type,
        project: project_value,
        due_date: if let Some(value) = due_date {
            Patch::Set(value)
        } else if clear_due_date {
            Patch::Clear
        } else {
            Patch::Keep
        },
        milestone: if let Some(value) = milestone {
            Patch::Set(value)
        } else if clear_milestone {
            Patch::Clear
        } else {
            Patch::Keep
        },
        ordinal,
        dependencies: if deps_seen {
            Some(split_cli_list(&deps_values))
        } else if clear_deps {
            Some(Vec::new())
        } else {
            None
        },
        references: if ref_seen {
            Some(ref_list)
        } else if clear_refs {
            Some(Vec::new())
        } else {
            None
        },
        add_references: add_ref_list,
        remove_references: remove_ref_list,
        documentation: if doc_seen {
            Some(doc_list)
        } else if clear_docs {
            Some(Vec::new())
        } else {
            None
        },
        add_documentation: add_doc_list,
        remove_documentation: remove_doc_list,
        modified_files: if modified_seen && !split_cli_list(&modified_values).is_empty() {
            Some(split_cli_list(&modified_values))
        } else {
            None
        },
        acceptance_criteria_set: if clear_ac { Some(Vec::new()) } else { ac_set },
        ac_add,
        remove_ac_raw,
        check_ac_raw,
        uncheck_ac_raw,
        dod_add,
        remove_dod_raw,
        check_dod_raw,
        uncheck_dod_raw,
        plan,
        append_plan,
        notes,
        append_notes,
        comment_values,
        comment_author,
        final_summary,
        append_final_summary,
        clear_final_summary,
        expected_revision,
    })
}

/// Parsed 1-based checklist indexes carried by a [`TaskEditIntent`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TaskEditIndexes {
    /// `--remove-ac` indexes.
    pub(crate) remove_ac: Vec<usize>,
    /// `--check-ac` indexes.
    pub(crate) check_ac: Vec<usize>,
    /// `--uncheck-ac` indexes.
    pub(crate) uncheck_ac: Vec<usize>,
    /// `--remove-dod` indexes.
    pub(crate) remove_dod: Vec<usize>,
    /// `--check-dod` indexes.
    pub(crate) check_dod: Vec<usize>,
    /// `--uncheck-dod` indexes.
    pub(crate) uncheck_dod: Vec<usize>,
}

/// Parses every raw checklist index of an intent exactly once,
/// without any filesystem access. The failure message is the raw
/// diagnostic; the adapter adds the resolved task ID context, as the
/// CLI always did after target resolution.
pub(crate) fn parse_task_edit_indexes(intent: &TaskEditIntent) -> Result<TaskEditIndexes, String> {
    Ok(TaskEditIndexes {
        remove_ac: parse_positive_index_list(&intent.remove_ac_raw)?,
        check_ac: parse_positive_index_list(&intent.check_ac_raw)?,
        uncheck_ac: parse_positive_index_list(&intent.uncheck_ac_raw)?,
        remove_dod: parse_positive_index_list(&intent.remove_dod_raw)?,
        check_dod: parse_positive_index_list(&intent.check_dod_raw)?,
        uncheck_dod: parse_positive_index_list(&intent.uncheck_dod_raw)?,
    })
}
