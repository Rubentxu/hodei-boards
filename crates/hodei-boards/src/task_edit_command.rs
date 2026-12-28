//! Argument parsing and intent validation for task and draft editing
//! (HDB-117).
//!
//! `task_edit_with_mode` used to mix argument parsing, intent
//! validation and mutation execution in one function. This module owns
//! the first two steps behind a small surface:
//!
//! * [`parse_task_edit_args`] turns raw CLI arguments into a
//!   [`ParsedTaskEdit`] without touching the filesystem or a Git
//!   repository. Help and usage failures are reported exactly as the
//!   CLI always reported them.
//! * [`validate_task_edit`] resolves a parsed argument set into a
//!   [`TaskEditIntent`] exactly once per edit intention: multi-task
//!   restrictions, flag conflicts and the ordinal are all decided
//!   here, identically for `task edit` and `draft edit`.
//! * [`TaskEditIntent::build_input`] maps the validated intent onto
//!   the existing `EditTaskInput` patch consumed by the backlog
//!   mutation, delegating every domain decision (status validity,
//!   draft-only-`Draft`, checklist bounds, expected revision) to that
//!   mutation. The CLI adapter in `cli.rs` keeps target resolution,
//!   commit and presentation and never re-validates the intent.
//!
//! The label flags keep the typed intent introduced by HDB-116
//! ([`LabelEditIntent`]): omission, empty replacement, clear and
//! add/remove adjustments stay apart at this boundary.

use std::process::ExitCode;

use hodei_boards_backlog::mutate::EditTaskInput;
use hodei_boards_backlog::task::canonical_task_id;

use crate::cli::{
    edit_usage_error, parse_positive_index_list, print_help, split_cli_list, take_option_value,
    task_edit_help,
};

/// Which edit surface parsed the arguments: a stored task or a draft.
///
/// Both modes share one parser, one validation and one intent type;
/// the mode only decides the ID prefix used while deduplicating
/// positionals and which help text the parser prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskEditMode {
    /// `task edit`: one or more tasks may be edited together.
    Task,
    /// `draft edit`: routed through the same command path.
    Draft,
}

impl TaskEditMode {
    /// Converts the legacy boolean adapter flag into the typed mode.
    pub(crate) fn from_draft_mode(draft_mode: bool) -> Self {
        if draft_mode {
            TaskEditMode::Draft
        } else {
            TaskEditMode::Task
        }
    }

    /// ID prefix used to canonicalize positional IDs for deduplication.
    fn id_prefix(self) -> &'static str {
        match self {
            TaskEditMode::Task => "task",
            TaskEditMode::Draft => "draft",
        }
    }

    /// Whether this mode edits drafts.
    fn is_draft(self) -> bool {
        matches!(self, TaskEditMode::Draft)
    }
}

/// Committed diagnostic for combining `--clear-labels` with another label flag.
const LABEL_CLEAR_CONFLICT: &str = "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set.";

/// Committed diagnostic for combining `--label` with `--add-label` or `--remove-label`.
const LABEL_REPLACE_CONFLICT: &str = "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label.";

/// Typed intent of a label edit, resolved from the `--label`, `--add-label`,
/// `--remove-label` and `--clear-labels` flags before any file is touched.
///
/// The replacement patch fields of `EditTaskInput` already express every
/// variant (`Some(vec![])` is an explicit empty set, `None` with empty
/// add/remove lists leaves labels untouched), so the intent only has to
/// keep omission, empty replacement, clear, add and remove apart at the
/// CLI boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LabelEditIntent {
    /// No label flag was given: keep the current labels.
    Unchanged,
    /// `--label` was given: replace the whole set. An empty flag value
    /// resolves to an explicit empty replacement, never to `Unchanged`.
    Replace(Vec<String>),
    /// `--clear-labels` was given: remove every label.
    Clear,
    /// Only `--add-label` and/or `--remove-label` were given.
    Adjust {
        /// Labels to add, in flag order.
        add: Vec<String>,
        /// Labels to remove, in flag order.
        remove: Vec<String>,
    },
}

impl LabelEditIntent {
    /// Maps the intent onto the `(labels, add_labels, remove_labels)` patch
    /// triple consumed by `EditTaskInput`.
    fn patch_parts(self) -> (Option<Vec<String>>, Vec<String>, Vec<String>) {
        match self {
            LabelEditIntent::Unchanged => (None, Vec::new(), Vec::new()),
            LabelEditIntent::Replace(values) => (Some(values), Vec::new(), Vec::new()),
            LabelEditIntent::Clear => (Some(Vec::new()), Vec::new(), Vec::new()),
            LabelEditIntent::Adjust { add, remove } => (None, add, remove),
        }
    }
}

/// Resolves the label flags collected during argument parsing into a typed
/// intent without touching the filesystem or a Git repository.
///
/// Presence decides conflicts, exactly as the committed diagnostics require:
/// any `--label` occurrence conflicts with `--clear-labels`, `--add-label`
/// or `--remove-label`, and `--clear-labels` conflicts with every other
/// label flag, regardless of flag order or of whether the values split to
/// empty lists. Incompatible combinations return the committed diagnostic
/// string; valid combinations return the intent.
fn resolve_label_edit_intent(
    label_seen: bool,
    label_values: &[String],
    add_label_values: &[String],
    remove_label_values: &[String],
    clear_labels: bool,
) -> Result<LabelEditIntent, &'static str> {
    if clear_labels
        && (label_seen || !add_label_values.is_empty() || !remove_label_values.is_empty())
    {
        return Err(LABEL_CLEAR_CONFLICT);
    }
    if label_seen && (!add_label_values.is_empty() || !remove_label_values.is_empty()) {
        return Err(LABEL_REPLACE_CONFLICT);
    }
    if label_seen {
        return Ok(LabelEditIntent::Replace(split_cli_list(label_values)));
    }
    if clear_labels {
        return Ok(LabelEditIntent::Clear);
    }
    if !add_label_values.is_empty() || !remove_label_values.is_empty() {
        return Ok(LabelEditIntent::Adjust {
            add: split_cli_list(add_label_values),
            remove: split_cli_list(remove_label_values),
        });
    }
    Ok(LabelEditIntent::Unchanged)
}

/// Raw argument set collected by [`parse_task_edit_args`], before any
/// cross-flag validation. Repeated flags keep every occurrence in flag
/// order; presence flags (`*_seen`) record whether the flag appeared at
/// all, which the conflict rules and the empty-value semantics need.
#[derive(Debug, Default)]
pub(crate) struct ParsedTaskEdit {
    /// Positional IDs after trimming, empty dropping and canonical
    /// deduplication, in first occurrence order.
    pub(crate) task_ids: Vec<String>,
    /// Whether `--plain` was given.
    pub(crate) plain: bool,
    /// `--title` value.
    pub(crate) title: Option<String>,
    /// `--description` / `--desc` value; the last alias wins.
    pub(crate) description: Option<String>,
    /// Whether `-d`/`--description` appeared.
    pub(crate) description_seen: bool,
    /// Whether `--desc` appeared.
    pub(crate) desc_seen: bool,
    /// `--status` value, passed to the domain unvalidated.
    pub(crate) status: Option<String>,
    /// `--priority` value.
    pub(crate) priority: Option<String>,
    /// `--type` value.
    pub(crate) task_type: Option<String>,
    /// `--project` value.
    pub(crate) project_value: Option<String>,
    /// Every `-a`/`--assignee` occurrence.
    pub(crate) assignee_values: Vec<String>,
    /// Whether an assignee flag appeared.
    pub(crate) assignee_seen: bool,
    /// Every `-l`/`--label` occurrence.
    pub(crate) label_values: Vec<String>,
    /// Whether a label flag appeared.
    pub(crate) label_seen: bool,
    /// Every `--add-label` occurrence.
    pub(crate) add_label_values: Vec<String>,
    /// Every `--remove-label` occurrence.
    pub(crate) remove_label_values: Vec<String>,
    /// Whether `--clear-labels` was given.
    pub(crate) clear_labels: bool,
    /// `--due-date` value.
    pub(crate) due_date: Option<String>,
    /// Whether `--clear-due-date` was given.
    pub(crate) clear_due_date: bool,
    /// `--ordinal` raw value, parsed during validation.
    pub(crate) ordinal_raw: Option<String>,
    /// `-m`/`--milestone` value.
    pub(crate) milestone: Option<String>,
    /// Whether `--clear-milestone` was given.
    pub(crate) clear_milestone: bool,
    /// Every `--depends-on`/`--dep` occurrence.
    pub(crate) deps_values: Vec<String>,
    /// Whether a dependency flag appeared.
    pub(crate) deps_seen: bool,
    /// Whether `--clear-deps` was given.
    pub(crate) clear_deps: bool,
    /// Every `--ref` occurrence.
    pub(crate) ref_values: Vec<String>,
    /// Whether `--ref` appeared.
    pub(crate) ref_seen: bool,
    /// Every `--add-ref` occurrence.
    pub(crate) add_ref_values: Vec<String>,
    /// Every `--remove-ref` occurrence.
    pub(crate) remove_ref_values: Vec<String>,
    /// Whether `--clear-refs` was given.
    pub(crate) clear_refs: bool,
    /// Every `--doc` occurrence.
    pub(crate) doc_values: Vec<String>,
    /// Whether `--doc` appeared.
    pub(crate) doc_seen: bool,
    /// Every `--add-doc` occurrence.
    pub(crate) add_doc_values: Vec<String>,
    /// Every `--remove-doc` occurrence.
    pub(crate) remove_doc_values: Vec<String>,
    /// Whether `--clear-docs` was given.
    pub(crate) clear_docs: bool,
    /// Every `--modified-file` occurrence.
    pub(crate) modified_values: Vec<String>,
    /// Whether `--modified-file` appeared.
    pub(crate) modified_seen: bool,
    /// Every `--ac` occurrence, in flag order.
    pub(crate) ac_add: Vec<String>,
    /// Every `--acceptance-criteria` occurrence accumulated as a set.
    pub(crate) ac_set: Option<Vec<String>>,
    /// Whether `--clear-ac` was given.
    pub(crate) clear_ac: bool,
    /// Every `--remove-ac` raw index.
    pub(crate) remove_ac_raw: Vec<String>,
    /// Every `--check-ac` raw index.
    pub(crate) check_ac_raw: Vec<String>,
    /// Every `--uncheck-ac` raw index.
    pub(crate) uncheck_ac_raw: Vec<String>,
    /// Every `--dod` occurrence.
    pub(crate) dod_add: Vec<String>,
    /// Every `--remove-dod` raw index.
    pub(crate) remove_dod_raw: Vec<String>,
    /// Every `--check-dod` raw index.
    pub(crate) check_dod_raw: Vec<String>,
    /// Every `--uncheck-dod` raw index.
    pub(crate) uncheck_dod_raw: Vec<String>,
    /// `--plan` value.
    pub(crate) plan: Option<String>,
    /// Every `--append-plan` occurrence.
    pub(crate) append_plan: Vec<String>,
    /// `--notes` value.
    pub(crate) notes: Option<String>,
    /// Every `--append-notes` occurrence.
    pub(crate) append_notes: Vec<String>,
    /// Every `--comment` occurrence.
    pub(crate) comment_values: Vec<String>,
    /// `--comment-author` value.
    pub(crate) comment_author: Option<String>,
    /// `--final-summary` value.
    pub(crate) final_summary: Option<String>,
    /// Every `--append-final-summary` occurrence.
    pub(crate) append_final_summary: Vec<String>,
    /// Whether `--clear-final-summary` was given.
    pub(crate) clear_final_summary: bool,
    /// `--expected-revision` value, checked by the domain under lock.
    pub(crate) expected_revision: Option<String>,
}

/// Parses raw `task edit` / `draft edit` arguments into a
/// [`ParsedTaskEdit`]. This is the exact loop the CLI ran inline:
/// `--flag=value` inline values, `--` positional escape, short and
/// long aliases writing the same fields, and repeated flags
/// accumulating in order.
///
/// Failures keep their committed channels: `--help` prints the mode
/// help and returns its exit code; a missing option value or an
/// unknown option goes through the usage error; a missing positional
/// ID prints the missing-argument diagnostic. Cross-flag conflicts
/// are *not* decided here; [`validate_task_edit`] owns them so each
/// intention is validated exactly once.
pub(crate) fn parse_task_edit_args(
    args: &[String],
    mode: TaskEditMode,
) -> Result<ParsedTaskEdit, ExitCode> {
    let mut parsed = ParsedTaskEdit::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return Err(edit_usage_error(&message)),
                }
            };
        }
        match name {
            "-h" | "--help" => return Err(print_help(task_edit_help(mode.is_draft()))),
            "--plain" => parsed.plain = true,
            "-t" | "--title" => parsed.title = Some(value!("--title <title>")),
            "-d" | "--description" => {
                parsed.description_seen = true;
                parsed.description = Some(value!("--description <text>"));
            }
            "--desc" => {
                parsed.desc_seen = true;
                parsed.description = Some(value!("--desc <text>"));
            }
            "-s" | "--status" => parsed.status = Some(value!("--status <status>")),
            "--priority" => parsed.priority = Some(value!("--priority <priority>")),
            "--type" => parsed.task_type = Some(value!("--type <type>")),
            "--project" => parsed.project_value = Some(value!("--project <project>")),
            "-a" | "--assignee" => {
                parsed.assignee_seen = true;
                parsed.assignee_values.push(value!("--assignee <names>"));
            }
            "-l" | "--label" => {
                parsed.label_seen = true;
                parsed.label_values.push(value!("--label <labels>"));
            }
            "--add-label" => parsed.add_label_values.push(value!("--add-label <labels>")),
            "--remove-label" => parsed
                .remove_label_values
                .push(value!("--remove-label <labels>")),
            "--clear-labels" => parsed.clear_labels = true,
            "--due-date" => parsed.due_date = Some(value!("--due-date <date>")),
            "--clear-due-date" => parsed.clear_due_date = true,
            "--ordinal" => parsed.ordinal_raw = Some(value!("--ordinal <number>")),
            "-m" | "--milestone" => parsed.milestone = Some(value!("--milestone <value>")),
            "--clear-milestone" => parsed.clear_milestone = true,
            "--depends-on" | "--dep" => {
                parsed.deps_seen = true;
                parsed.deps_values.push(value!("--depends-on <taskIds>"));
            }
            "--clear-deps" => parsed.clear_deps = true,
            "--ref" => {
                parsed.ref_seen = true;
                parsed.ref_values.push(value!("--ref <reference>"));
            }
            "--add-ref" => parsed.add_ref_values.push(value!("--add-ref <reference>")),
            "--remove-ref" => parsed
                .remove_ref_values
                .push(value!("--remove-ref <reference>")),
            "--clear-refs" => parsed.clear_refs = true,
            "--doc" => {
                parsed.doc_seen = true;
                parsed.doc_values.push(value!("--doc <documentation>"));
            }
            "--add-doc" => parsed
                .add_doc_values
                .push(value!("--add-doc <documentation>")),
            "--remove-doc" => parsed
                .remove_doc_values
                .push(value!("--remove-doc <documentation>")),
            "--clear-docs" => parsed.clear_docs = true,
            "--modified-file" => {
                parsed.modified_seen = true;
                parsed
                    .modified_values
                    .push(value!("--modified-file <path>"));
            }
            "--ac" => parsed.ac_add.push(value!("--ac <criteria>")),
            "--acceptance-criteria" => {
                let mut values = parsed.ac_set.take().unwrap_or_default();
                values.push(value!("--acceptance-criteria <criteria>"));
                parsed.ac_set = Some(values);
            }
            "--clear-ac" => parsed.clear_ac = true,
            "--remove-ac" => parsed.remove_ac_raw.push(value!("--remove-ac <index>")),
            "--check-ac" => parsed.check_ac_raw.push(value!("--check-ac <index>")),
            "--uncheck-ac" => parsed.uncheck_ac_raw.push(value!("--uncheck-ac <index>")),
            "--dod" => parsed.dod_add.push(value!("--dod <item>")),
            "--remove-dod" => parsed.remove_dod_raw.push(value!("--remove-dod <index>")),
            "--check-dod" => parsed.check_dod_raw.push(value!("--check-dod <index>")),
            "--uncheck-dod" => parsed.uncheck_dod_raw.push(value!("--uncheck-dod <index>")),
            "--plan" => parsed.plan = Some(value!("--plan <text>")),
            "--append-plan" => parsed.append_plan.push(value!("--append-plan <text>")),
            "--notes" => parsed.notes = Some(value!("--notes <text>")),
            "--append-notes" => parsed.append_notes.push(value!("--append-notes <text>")),
            "--comment" => parsed.comment_values.push(value!("--comment <text>")),
            "--comment-author" => parsed.comment_author = Some(value!("--comment-author <author>")),
            "--final-summary" => parsed.final_summary = Some(value!("--final-summary <text>")),
            "--append-final-summary" => parsed
                .append_final_summary
                .push(value!("--append-final-summary <text>")),
            "--clear-final-summary" => parsed.clear_final_summary = true,
            "--expected-revision" => {
                parsed.expected_revision = Some(value!("--expected-revision <sha256>"))
            }
            other if other.starts_with('-') => {
                return Err(edit_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    let id_prefix = mode.id_prefix();
    for value in &positionals {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical = canonical_task_id(trimmed, id_prefix);
        if parsed
            .task_ids
            .iter()
            .any(|seen| canonical_task_id(seen, id_prefix) == canonical)
        {
            continue;
        }
        parsed.task_ids.push(trimmed.to_string());
    }
    if parsed.task_ids.is_empty() {
        eprintln!("error: missing required argument 'taskId'");
        eprintln!("No changes were applied.");
        return Err(ExitCode::from(1));
    }
    Ok(parsed)
}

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
    /// Due date update; `Some(None)` clears.
    pub(crate) due_date: Option<Option<String>>,
    /// Milestone update; `Some(None)` clears.
    pub(crate) milestone: Option<Option<String>>,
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
            Some(Some(value))
        } else if clear_due_date {
            Some(None)
        } else {
            None
        },
        milestone: if let Some(value) = milestone {
            Some(Some(value))
        } else if clear_milestone {
            Some(None)
        } else {
            None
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

#[cfg(test)]
mod label_intent_tests {
    use super::{
        resolve_label_edit_intent, LabelEditIntent, LABEL_CLEAR_CONFLICT, LABEL_REPLACE_CONFLICT,
    };

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn resolve(
        label: &[&str],
        add: &[&str],
        remove: &[&str],
        clear: bool,
    ) -> Result<LabelEditIntent, &'static str> {
        resolve_label_edit_intent(
            !label.is_empty(),
            &owned(label),
            &owned(add),
            &owned(remove),
            clear,
        )
    }

    #[test]
    fn omission_is_unchanged_with_empty_patch() {
        let intent = resolve(&[], &[], &[], false).expect("omission resolves");
        assert_eq!(intent, LabelEditIntent::Unchanged);
        assert_eq!(intent.patch_parts(), (None, Vec::new(), Vec::new()));
    }

    #[test]
    fn empty_replacement_is_not_omission() {
        for value in ["", ",", " "] {
            let intent = resolve(&[value], &[], &[], false).expect("empty label resolves");
            assert_eq!(intent, LabelEditIntent::Replace(Vec::new()));
            assert_ne!(intent.clone(), LabelEditIntent::Unchanged);
            assert_eq!(
                intent.patch_parts(),
                (Some(Vec::new()), Vec::new(), Vec::new())
            );
        }
    }

    #[test]
    fn replacement_splits_and_accumulates_repeated_flags() {
        assert_eq!(
            resolve(&["gamma,delta"], &[], &[], false),
            Ok(LabelEditIntent::Replace(owned(&["gamma", "delta"])))
        );
        assert_eq!(
            resolve(&["gamma", "delta"], &[], &[], false),
            Ok(LabelEditIntent::Replace(owned(&["gamma", "delta"])))
        );
    }

    #[test]
    fn clear_is_an_explicit_empty_replacement() {
        let intent = resolve(&[], &[], &[], true).expect("clear resolves");
        assert_eq!(intent, LabelEditIntent::Clear);
        assert_ne!(intent.clone(), LabelEditIntent::Unchanged);
        assert_eq!(
            intent.patch_parts(),
            (Some(Vec::new()), Vec::new(), Vec::new())
        );
    }

    #[test]
    fn add_remove_and_combined_adjustments_keep_flag_order() {
        assert_eq!(
            resolve(&[], &["gamma"], &[], false),
            Ok(LabelEditIntent::Adjust {
                add: owned(&["gamma"]),
                remove: Vec::new(),
            })
        );
        assert_eq!(
            resolve(&[], &[], &["alpha"], false),
            Ok(LabelEditIntent::Adjust {
                add: Vec::new(),
                remove: owned(&["alpha"]),
            })
        );
        assert_eq!(
            resolve(&[], &["gamma,delta"], &["alpha"], false),
            Ok(LabelEditIntent::Adjust {
                add: owned(&["gamma", "delta"]),
                remove: owned(&["alpha"]),
            })
        );
        assert_eq!(
            resolve(&[], &[""], &[], false),
            Ok(LabelEditIntent::Adjust {
                add: Vec::new(),
                remove: Vec::new(),
            })
        );
    }

    #[test]
    fn incompatible_combinations_keep_committed_diagnostics() {
        assert_eq!(
            LABEL_CLEAR_CONFLICT,
            "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set."
        );
        assert_eq!(
            LABEL_REPLACE_CONFLICT,
            "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label."
        );
        for result in [
            resolve(&["a"], &[], &[], true),
            resolve(&[""], &[], &[], true),
            resolve(&[], &["x"], &[], true),
            resolve(&[], &[], &["x"], true),
            resolve(&[], &[""], &[], true),
            resolve(&["a"], &["b"], &[], true),
        ] {
            assert_eq!(result, Err(LABEL_CLEAR_CONFLICT));
        }
        for result in [
            resolve(&["a"], &["b"], &[], false),
            resolve(&["a"], &[], &["b"], false),
            resolve(&[""], &["b"], &[], false),
            resolve(&["a"], &[""], &[], false),
            resolve(&[""], &[], &[""], false),
        ] {
            assert_eq!(result, Err(LABEL_REPLACE_CONFLICT));
        }
    }
}

/// Common-table tests (HDB-117): the same argv shape must resolve to
/// the same validated intent for `task edit` and `draft edit`, and
/// validation must happen in this one pass, before any input is built.
#[cfg(test)]
mod common_table_tests {
    use super::{
        parse_task_edit_args, parse_task_edit_indexes, validate_task_edit, TaskEditIntent,
        TaskEditMode,
    };

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn both_modes() -> [(TaskEditMode, &'static str); 2] {
        [
            (TaskEditMode::Task, "TASK-1"),
            (TaskEditMode::Draft, "DRAFT-1"),
        ]
    }

    fn intent_for(mode: TaskEditMode, args: &[&str]) -> Result<TaskEditIntent, String> {
        let parsed = parse_task_edit_args(&owned(args), mode)
            .expect("table argv parses without usage failures");
        validate_task_edit(parsed)
    }

    fn normalized(mut intent: TaskEditIntent) -> TaskEditIntent {
        intent.task_ids = vec!["ID".to_string()];
        intent
    }

    #[test]
    fn sections_and_aliases_resolve_identically_in_both_modes() {
        let tail = [
            "-d",
            "via short",
            "--desc",
            "via alias wins",
            "--plan",
            "Plan v2",
            "--append-plan",
            "plan chunk one",
            "--append-plan",
            "plan chunk two",
            "--notes",
            "Notes v2",
            "--append-notes",
            "note chunk",
            "--final-summary",
            "Summary v2",
            "--append-final-summary",
            "summary chunk",
            "--comment",
            "first comment",
            "--comment",
            "second comment",
            "--comment-author",
            "me",
        ];
        let mut intents = Vec::new();
        for (mode, id) in both_modes() {
            let mut args = vec![id];
            args.extend(tail.iter().copied());
            let intent = intent_for(mode, &args).expect("section edit validates");
            assert_eq!(intent.description.as_deref(), Some("via alias wins"));
            assert_eq!(intent.plan.as_deref(), Some("Plan v2"));
            assert_eq!(
                intent.append_plan,
                owned(&["plan chunk one", "plan chunk two"])
            );
            assert_eq!(intent.notes.as_deref(), Some("Notes v2"));
            assert_eq!(intent.append_notes, owned(&["note chunk"]));
            assert_eq!(intent.final_summary.as_deref(), Some("Summary v2"));
            assert_eq!(intent.append_final_summary, owned(&["summary chunk"]));
            assert_eq!(
                intent.comment_values,
                owned(&["first comment", "second comment"])
            );
            assert_eq!(intent.comment_author.as_deref(), Some("me"));
            intents.push(normalized(intent));
        }
        assert_eq!(intents[0], intents[1]);
    }

    #[test]
    fn short_and_long_aliases_are_equivalent() {
        let short = intent_for(
            TaskEditMode::Task,
            &[
                "TASK-1",
                "-t",
                "New",
                "-s",
                "In Progress",
                "-a",
                "amy,bob",
                "-l",
                "x,y",
                "-m",
                "v1",
            ],
        )
        .expect("short aliases validate");
        let long = intent_for(
            TaskEditMode::Task,
            &[
                "TASK-1",
                "--title",
                "New",
                "--status",
                "In Progress",
                "--assignee",
                "amy,bob",
                "--label",
                "x,y",
                "--milestone",
                "v1",
            ],
        )
        .expect("long aliases validate");
        assert_eq!(short, long);
        assert_eq!(short.assignee, Some(owned(&["amy", "bob"])));
        assert_eq!(short.labels, Some(owned(&["x", "y"])));
    }

    #[test]
    fn dep_alias_accumulates_with_long_form_in_both_modes() {
        for (mode, id) in both_modes() {
            let intent = intent_for(mode, &[id, "--dep", "TASK-2", "--depends-on", "TASK-3"])
                .expect("dependency alias edit validates");
            assert_eq!(intent.dependencies, Some(owned(&["TASK-2", "TASK-3"])));
        }
    }

    #[test]
    fn repeated_criteria_flags_accumulate_in_flag_order() {
        for (mode, id) in both_modes() {
            let add = intent_for(mode, &[id, "--ac", "one", "--ac", "two"])
                .expect("repeated --ac validates");
            assert_eq!(add.ac_add, owned(&["one", "two"]));

            let set = intent_for(
                mode,
                &[
                    id,
                    "--acceptance-criteria",
                    "one",
                    "--acceptance-criteria",
                    "two",
                ],
            )
            .expect("repeated --acceptance-criteria validates");
            assert_eq!(set.acceptance_criteria_set, Some(owned(&["one", "two"])));

            let indexed = intent_for(
                mode,
                &[
                    id,
                    "--check-ac",
                    "1",
                    "--check-ac",
                    "2",
                    "--uncheck-ac",
                    "3",
                    "--remove-ac",
                    "2",
                    "--check-dod",
                    "1",
                    "--remove-dod",
                    "1",
                    "--uncheck-dod",
                    "2",
                    "--dod",
                    "ship it",
                    "--dod",
                    "document it",
                ],
            )
            .expect("indexed criteria edit validates");
            assert_eq!(indexed.dod_add, owned(&["ship it", "document it"]));
            let indexes = parse_task_edit_indexes(&indexed).expect("indexes parse once");
            assert_eq!(indexes.check_ac, vec![1, 2]);
            assert_eq!(indexes.uncheck_ac, vec![3]);
            assert_eq!(indexes.remove_ac, vec![2]);
            assert_eq!(indexes.check_dod, vec![1]);
            assert_eq!(indexes.remove_dod, vec![1]);
            assert_eq!(indexes.uncheck_dod, vec![2]);
            let input = indexed.build_input(&indexes);
            assert_eq!(input.check_acceptance_criteria, vec![1, 2]);
            assert_eq!(input.remove_definition_of_done, vec![1]);
        }
    }

    #[test]
    fn invalid_index_is_the_committed_diagnostic() {
        let intent = intent_for(TaskEditMode::Task, &["TASK-1", "--check-ac", "0"])
            .expect("raw index intent validates before index parsing");
        assert_eq!(
            parse_task_edit_indexes(&intent),
            Err("Invalid index: 0. Index must be a positive number (1-based).".to_string())
        );
    }

    #[test]
    fn conflicts_are_identical_in_both_modes() {
        let cases: &[(&[&str], &str)] = &[
            (
                &["--clear-ac", "--ac", "x"],
                "Cannot combine --clear-ac with --acceptance-criteria, --ac, --remove-ac, --check-ac, or --uncheck-ac. Use --clear-ac by itself.",
            ),
            (
                &["--acceptance-criteria", "a", "--check-ac", "1"],
                "Cannot combine --acceptance-criteria with --ac, --remove-ac, --check-ac, or --uncheck-ac. Use replacement by itself, or use only incremental operations.",
            ),
            (
                &["--due-date", "2026-01-01", "--clear-due-date"],
                "Cannot use --due-date and --clear-due-date together.",
            ),
            (
                &["--milestone", "v1", "--clear-milestone"],
                "Cannot use --milestone and --clear-milestone together.",
            ),
            (
                &["--clear-labels", "--label", "beta"],
                "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set.",
            ),
            (
                &["--clear-refs", "--add-ref", "https://example.invalid"],
                "Cannot combine --clear-refs with --add-ref. Use --clear-refs by itself.",
            ),
            (
                &["--doc", "a", "--add-doc", "b"],
                "Cannot combine --doc with --add-doc or --remove-doc. Use --doc a,b for the final full documentation set, or use add/remove flags without --doc.",
            ),
            (
                &["--clear-deps", "--dep", "TASK-2"],
                "Cannot combine --clear-deps with --depends-on or --dep. Use --clear-deps by itself.",
            ),
            (
                &["--ordinal", "-1"],
                "Invalid ordinal: -1. Must be a non-negative number.",
            ),
        ];
        for (tail, expected) in cases {
            for (mode, id) in both_modes() {
                let mut args = vec![id];
                args.extend(tail.iter().copied());
                assert_eq!(intent_for(mode, &args), Err(expected.to_string()));
            }
        }
    }

    #[test]
    fn multi_task_rules_are_identical_in_both_modes() {
        for (mode, ids) in [
            (TaskEditMode::Task, ["TASK-1", "TASK-2"]),
            (TaskEditMode::Draft, ["DRAFT-1", "DRAFT-2"]),
        ] {
            assert_eq!(
                intent_for(mode, &ids),
                Err("Cannot edit 2 tasks without any field flag. Pass the change to apply to every task, for example --status \"In Progress\", or edit one task at a time to use the interactive editor.".to_string())
            );
            let mut titled = ids.to_vec();
            titled.extend(["--title", "Nope"]);
            assert_eq!(
                intent_for(mode, &titled),
                Err("Cannot use --title with more than one task ID. --title applies to one task only. Run backlog task edit once per task.".to_string())
            );
            let mut shared = ids.to_vec();
            shared.extend(["--status", "In Progress"]);
            let intent = intent_for(mode, &shared).expect("shared multi-task edit validates");
            assert_eq!(intent.task_ids.len(), 2);
            assert_eq!(intent.status.as_deref(), Some("In Progress"));
        }
    }

    #[test]
    fn status_and_expected_revision_pass_through_unvalidated() {
        for (mode, id) in both_modes() {
            let intent = intent_for(
                mode,
                &[id, "--status", "Bogus", "--expected-revision", "abc123"],
            )
            .expect("domain-owned values are not CLI-validated");
            assert_eq!(intent.status.as_deref(), Some("Bogus"));
            assert_eq!(intent.expected_revision.as_deref(), Some("abc123"));
            let input = intent.build_input(&Default::default());
            assert_eq!(input.status.as_deref(), Some("Bogus"));
            assert_eq!(input.expected_revision.as_deref(), Some("abc123"));
            assert!(input.add_dependencies.is_empty());
            assert!(input.remove_dependencies.is_empty());
            assert!(!input.clear_implementation_plan);
            assert!(!input.clear_implementation_notes);
            assert!(input.acceptance_criteria_items_set.is_none());
            assert!(input.frozen_updated_date.is_none());
        }
    }

    #[test]
    fn missing_id_is_a_parse_failure_in_both_modes() {
        for (mode, _) in both_modes() {
            assert!(parse_task_edit_args(&owned(&["--title", "X"]), mode).is_err());
        }
    }

    #[test]
    fn positional_ids_deduplicate_canonically_in_both_modes() {
        let task = parse_task_edit_args(
            &owned(&["TASK-1", "task-1", "", "--status", "Done"]),
            TaskEditMode::Task,
        )
        .expect("task ids parse");
        assert_eq!(task.task_ids, owned(&["TASK-1"]));
        let draft = parse_task_edit_args(
            &owned(&["draft-1", "DRAFT-1", "--status", "Draft"]),
            TaskEditMode::Draft,
        )
        .expect("draft ids parse");
        assert_eq!(draft.task_ids, owned(&["draft-1"]));
    }
}
