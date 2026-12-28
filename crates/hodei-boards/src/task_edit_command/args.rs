//! Raw `task edit` / `draft edit` argument parsing (HDB-179):
//! the edit mode, the raw parsed argument set and the argv loop
//! that fills it. Cross-flag rules are not decided here; see
//! `super::validate`.

use std::process::ExitCode;

use hodei_boards_backlog::task::canonical_task_id;

use crate::cli::{edit_usage_error, print_help, take_option_value, task_edit_help};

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
/// are *not* decided here; `validate_task_edit` owns them so each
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
