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
//! (`LabelEditIntent`): omission, empty replacement, clear and
//! add/remove adjustments stay apart at this boundary.
//!
//! The implementation is split by reason to change into private
//! submodules (HDB-179): `args` (edit mode, raw argument set and
//! argv parsing), `label_intent` (typed label intent), `validate`
//! (cross-flag validation and checklist index parsing) and `input`
//! (mapping the validated intent onto `EditTaskInput`). This module
//! keeps the crate-facing facade and re-exports those items at
//! their original paths; the caller in `cli.rs` keeps target
//! resolution, commit and presentation.

mod args;
mod input;
mod label_intent;
mod validate;

#[allow(unused_imports)]
pub(crate) use args::{parse_task_edit_args, ParsedTaskEdit, TaskEditMode};
#[allow(unused_imports)]
pub(crate) use validate::{
    parse_task_edit_indexes, validate_task_edit, TaskEditIndexes, TaskEditIntent,
};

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
