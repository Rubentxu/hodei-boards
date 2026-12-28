//! Intent-to-input mapping (HDB-179): maps a validated
//! `TaskEditIntent` onto the `EditTaskInput` patch consumed by the
//! backlog mutation, with no domain rule decided here.

use hodei_boards_backlog::mutate::EditTaskInput;

use super::validate::{TaskEditIndexes, TaskEditIntent};

impl TaskEditIntent {
    /// Maps the validated intent onto the existing `EditTaskInput`
    /// patch. Fields the CLI never sets stay at their empty defaults,
    /// exactly as the inline construction did. No domain rule is
    /// decided here: status, priority, type, project, due date,
    /// criteria text and the expected revision are passed through for
    /// the backlog mutation to validate under its lock.
    pub(crate) fn build_input(&self, indexes: &TaskEditIndexes) -> EditTaskInput {
        EditTaskInput {
            title: self.title.clone(),
            description: self.description.clone(),
            status: self.status.clone(),
            assignee: self.assignee.clone(),
            labels: self.labels.clone(),
            add_labels: self.add_labels.clone(),
            remove_labels: self.remove_labels.clone(),
            priority: self.priority.clone(),
            task_type: self.task_type.clone(),
            project: self.project.clone(),
            due_date: self.due_date.clone(),
            milestone: self.milestone.clone(),
            ordinal: self.ordinal,
            dependencies: self.dependencies.clone(),
            add_dependencies: Vec::new(),
            remove_dependencies: Vec::new(),
            references: self.references.clone(),
            add_references: self.add_references.clone(),
            remove_references: self.remove_references.clone(),
            documentation: self.documentation.clone(),
            add_documentation: self.add_documentation.clone(),
            remove_documentation: self.remove_documentation.clone(),
            modified_files: self.modified_files.clone(),
            acceptance_criteria_set: self.acceptance_criteria_set.clone(),
            acceptance_criteria_items_set: None,
            add_acceptance_criteria: self.ac_add.clone(),
            remove_acceptance_criteria: indexes.remove_ac.clone(),
            check_acceptance_criteria: indexes.check_ac.clone(),
            uncheck_acceptance_criteria: indexes.uncheck_ac.clone(),
            add_definition_of_done: self.dod_add.clone(),
            remove_definition_of_done: indexes
                .remove_dod
                .iter()
                .map(|value| *value as i64)
                .collect(),
            check_definition_of_done: indexes
                .check_dod
                .iter()
                .map(|value| *value as i64)
                .collect(),
            uncheck_definition_of_done: indexes
                .uncheck_dod
                .iter()
                .map(|value| *value as i64)
                .collect(),
            implementation_plan: self.plan.clone(),
            append_implementation_plan: self.append_plan.clone(),
            clear_implementation_plan: false,
            implementation_notes: self.notes.clone(),
            append_implementation_notes: self.append_notes.clone(),
            clear_implementation_notes: false,
            comments_append: self.comment_values.clone(),
            comment_author: self.comment_author.clone(),
            ask_question: None,
            answer_question: None,
            question_link: None,
            final_summary: self.final_summary.clone(),
            append_final_summary: self.append_final_summary.clone(),
            clear_final_summary: self.clear_final_summary,
            extension: None,
            expected_revision: self.expected_revision.clone(),
            frozen_updated_date: None,
        }
    }
}
