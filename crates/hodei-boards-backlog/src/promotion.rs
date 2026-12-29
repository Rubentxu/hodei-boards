//! Promotion of answered task questions into project decisions.
//!
//! Promotion records the allocated decision ID on the task question before the
//! decision file is published and finishes the return link afterwards, so a
//! retry recovers the same decision without creating duplicates.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::decisions::{
    decision_ids_equal, decision_matches_answer, format_source_question, normalize_decision_id,
    Decision, DecisionError, DecisionStore, SourceQuestion,
};
use crate::locks::utc_now_timestamp;
use crate::mutate::{
    edit_task, resolve_task_strict, task_prefix, EditTaskInput, MutationError, QuestionLinkInput,
    TaskResolution,
};
use crate::project::ProjectContext;
use crate::questions::TaskQuestion;
use crate::task::{load_all_tasks, Task};

/// Optional replacement values for a promoted decision.
#[derive(Debug, Clone, Default)]
pub struct PromoteAnswerEdits {
    /// Decision title; defaults to the first line of the question.
    pub title: Option<String>,
    /// Decision body; defaults to the recorded answer.
    pub decision: Option<String>,
}

/// Observable phases where a controlled fault can interrupt promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotePhase {
    /// The decision file has been published and the final task link is pending.
    DecisionPublished,
}

static PROMOTION_COUNTER: AtomicU64 = AtomicU64::new(0);

fn generate_promotion_id() -> String {
    let mut bytes = [0u8; 16];
    let filled = File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = PROMOTION_COUNTER.fetch_add(1, Ordering::SeqCst);
        let seed = format!("{}-{}-{}", std::process::id(), nanos, counter);
        for (index, slot) in bytes.iter_mut().enumerate() {
            let byte = seed
                .as_bytes()
                .get(index % seed.len().max(1))
                .copied()
                .unwrap_or(0);
            *slot = byte.wrapping_mul(31).wrapping_add(index as u8);
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn load_task(project: &ProjectContext, task_id: &str) -> Result<Task, DecisionError> {
    let prefix = task_prefix(&project.config);
    let tasks =
        load_all_tasks(project).map_err(|error| DecisionError::Validation(error.to_string()))?;
    match resolve_task_strict(&tasks, task_id, &prefix) {
        TaskResolution::Found(task) => Ok(task.clone()),
        TaskResolution::Ambiguous(candidates) => Err(MutationError::Ambiguous {
            id: task_id.to_string(),
            candidates: candidates
                .iter()
                .filter_map(|task| task.file_path.as_ref())
                .map(|path| path.display().to_string())
                .collect(),
        }
        .into()),
        TaskResolution::Invalid | TaskResolution::NotFound => Err(DecisionError::Validation(
            format!("Task not found: {task_id}"),
        )),
    }
}

fn apply_question_link(
    project: &ProjectContext,
    task_id: &str,
    index: u32,
    decision_id: Option<Option<String>>,
    pending_decision_id: Option<Option<String>>,
    promotion_id: Option<String>,
) -> Result<(), DecisionError> {
    let input = EditTaskInput {
        question_link: Some(QuestionLinkInput {
            index,
            decision_id,
            pending_decision_id,
            promotion_id,
        }),
        ..EditTaskInput::default()
    };
    edit_task(project, task_id, input)
        .map(|_| ())
        .map_err(DecisionError::from)
}

/// Promotes one answered question to a project decision, idempotently.
pub fn promote_answer(
    project: &ProjectContext,
    task_id: &str,
    index: u32,
    edits: PromoteAnswerEdits,
) -> Result<Decision, DecisionError> {
    promote_answer_with(project, task_id, index, edits, &|_| Ok(()))
}

pub(crate) fn promote_answer_with<F>(
    project: &ProjectContext,
    task_id: &str,
    index: u32,
    edits: PromoteAnswerEdits,
    fault: &F,
) -> Result<Decision, DecisionError>
where
    F: Fn(PromotePhase) -> Result<(), String>,
{
    if index < 1 {
        return Err(DecisionError::Validation(
            "Question number must be a positive integer.".to_string(),
        ));
    }
    let store = DecisionStore::from_project(project);
    let create_guard = store.lock_create()?;
    let task = load_task(project, task_id)?;
    let question = task
        .questions
        .iter()
        .find(|entry| entry.index == index)
        .cloned()
        .ok_or_else(|| {
            DecisionError::Validation(format!(
                "Task {} has no answered question Q{index}.",
                task.id
            ))
        })?;
    let answer = question.answer.clone().ok_or_else(|| {
        DecisionError::Validation(format!(
            "Task {} has no answered question Q{index}.",
            task.id
        ))
    })?;
    let source = SourceQuestion {
        task_id: task.id.clone(),
        index,
    };
    let source_text = format_source_question(&source);
    if let Some(decision_id) = question.decision_id.as_deref() {
        let linked = store.get_decision(decision_id)?;
        return match linked {
            Some(decision) if decision_matches_answer(&decision, &task.id, &question) => {
                Ok(decision)
            }
            _ => Err(DecisionError::Validation(format!(
                "The project decision linked from {source_text} ({decision_id}) is no longer available for this answer."
            ))),
        };
    }
    let pending = match question.pending_decision_id.as_deref() {
        Some(pending_id) => store.get_decision(pending_id)?,
        None => None,
    };
    let decision = match pending {
        Some(existing) if decision_matches_answer(&existing, &task.id, &question) => existing,
        _ => {
            let title = edits.title.clone().unwrap_or_else(|| {
                question
                    .body
                    .split(['\n', '\r'])
                    .next()
                    .unwrap_or(question.body.as_str())
                    .to_string()
            });
            if title.trim().is_empty() {
                return Err(DecisionError::Validation(
                    "Decision title cannot be empty.".to_string(),
                ));
            }
            let text = edits
                .decision
                .clone()
                .unwrap_or_else(|| answer.body.clone());
            if text.trim().is_empty() {
                return Err(DecisionError::Validation(
                    "Decision text cannot be empty.".to_string(),
                ));
            }
            let status = store.write_status(None)?;
            let id = normalize_decision_id(&store.allocate_next_id()?);
            let promotion_id = question
                .promotion_id
                .clone()
                .unwrap_or_else(generate_promotion_id);
            let new_decision = Decision {
                id: id.clone(),
                title,
                date: utc_now_timestamp(),
                status,
                updated_date: None,
                superseded_by: None,
                resolution_reason: None,
                context: String::new(),
                decision: text,
                consequences: String::new(),
                alternatives: None,
                source_question: Some(source),
                source_project: None,
                source_decision_id: None,
                promotion_id: Some(promotion_id.clone()),
                raw_content: String::new(),
                archived: false,
                path: String::new(),
            };
            let pending_already = question.pending_decision_id.as_deref() == Some(id.as_str())
                && question.promotion_id.is_some();
            if !pending_already {
                apply_question_link(
                    project,
                    &task.id,
                    index,
                    None,
                    Some(Some(id.clone())),
                    Some(promotion_id),
                )?;
            }
            let saved = store.save_new_with_guard(new_decision, &create_guard)?;
            if let Err(message) = fault(PromotePhase::DecisionPublished) {
                return Err(DecisionError::Validation(message));
            }
            saved
        }
    };
    let promotion_id = decision.promotion_id.clone();
    apply_question_link(
        project,
        &task.id,
        index,
        Some(Some(decision.id.clone())),
        Some(None),
        promotion_id,
    )?;
    store
        .get_decision(&decision.id)?
        .ok_or_else(|| DecisionError::Validation(format!("Decision {} not found.", decision.id)))
}

/// Hides a source question link when the numbered question no longer names this decision.
#[must_use]
pub fn decision_for_view(decision: &Decision, tasks: &[Task]) -> Decision {
    let Some(source) = &decision.source_question else {
        return decision.clone();
    };
    let linked = tasks
        .iter()
        .find(|task| task.id.trim().eq_ignore_ascii_case(source.task_id.trim()))
        .and_then(|task| {
            task.questions
                .iter()
                .find(|question| question.index == source.index)
        })
        .is_some_and(|question: &TaskQuestion| {
            question
                .decision_id
                .as_deref()
                .is_some_and(|id| decision_ids_equal(id, &decision.id))
                && question.promotion_id == decision.promotion_id
        });
    if linked {
        decision.clone()
    } else {
        let mut hidden = decision.clone();
        hidden.source_question = None;
        hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;

    static TEST_COUNTER: AtomicU32 = AtomicU32::new(0);

    fn project_fixture(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "hdb10-promote-{tag}-{}-{nanos}-{}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        for directory in [
            "backlog/decisions",
            "backlog/archive/decisions",
            "backlog/tasks",
            "backlog/archive/tasks",
            "backlog/drafts",
            "backlog/docs",
            "backlog/milestones",
        ] {
            fs::create_dir_all(root.join(directory)).expect("create fixture directory");
        }
        fs::write(
            root.join("backlog/config.yml"),
            "project_name: \"Promote\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n",
        )
        .expect("write config");
        fs::write(
            root.join("backlog/tasks/task-1 - Export-dates.md"),
            "---\nid: TASK-1\ntitle: Export dates\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z by @agent\n\n> Which timezone?\n\nAnswered 2026-01-01T00:00:00Z by @alex\n\n> Use UTC.\n<!-- SECTION:QUESTIONS:END -->\n",
        )
        .expect("write task");
        root
    }

    #[test]
    fn interrupted_link_recovers_without_duplicates() {
        let root = project_fixture("recover");
        let project = ProjectContext::open(&root).expect("open project");
        let failing = |phase: PromotePhase| -> Result<(), String> {
            if phase == PromotePhase::DecisionPublished {
                Err("Failed to save the return link".to_string())
            } else {
                Ok(())
            }
        };
        let error = promote_answer_with(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("The new rule".to_string()),
                decision: None,
            },
            &failing,
        )
        .expect_err("fault must fail promotion");
        assert!(error.to_string().contains("Failed to save"));
        let task = load_task(&project, "TASK-1").expect("reload task");
        assert_eq!(
            task.questions[0].pending_decision_id.as_deref(),
            Some("decision-1")
        );
        let retried = promote_answer_with(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits::default(),
            &|_| Ok(()),
        )
        .expect("retry recovers");
        assert_eq!(retried.id, "decision-1");
        assert_eq!(retried.title, "The new rule");
        assert_eq!(retried.decision, "Use UTC.");
        let repaired = load_task(&project, "TASK-1").expect("reload linked task");
        assert_eq!(
            repaired.questions[0].decision_id.as_deref(),
            Some("decision-1")
        );
        assert!(repaired.questions[0].pending_decision_id.is_none());
        let decisions = DecisionStore::from_project(&project)
            .list_decisions()
            .expect("list decisions");
        assert_eq!(decisions.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn repeated_promotion_returns_the_edited_decision() {
        let root = project_fixture("idempotent");
        let project = ProjectContext::open(&root).expect("open project");
        let first = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
            .expect("first promotion");
        assert_eq!(first.id, "decision-1");
        let store = DecisionStore::from_project(&project);
        store
            .update_decision(crate::decisions::DecisionUpdateInput {
                id: first.id.clone(),
                title: Some("New title".to_string()),
                ..Default::default()
            })
            .expect("edit decision");
        let repeated = promote_answer(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("Do not overwrite".to_string()),
                decision: None,
            },
        )
        .expect("repeat promotion");
        assert_eq!(repeated.id, first.id);
        assert_eq!(repeated.title, "New title");
        assert_eq!(store.list_decisions().expect("list").len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reissued_decision_id_does_not_relink_old_answer() {
        let root = project_fixture("reuse");
        let project = ProjectContext::open(&root).expect("open project");
        let first = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
            .expect("promotion");
        let store = DecisionStore::from_project(&project);
        store
            .archive_decision(&first.id)
            .expect("archive")
            .expect("change");
        store
            .delete_decision(&first.id)
            .expect("delete")
            .expect("change");
        let other = store
            .create_decision(crate::decisions::DecisionCreateInput {
                title: "Unrelated".to_string(),
                ..Default::default()
            })
            .expect("create unrelated");
        assert_eq!(other.id, first.id);
        let error = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
            .expect_err("old link must be refused");
        assert!(error
            .to_string()
            .contains("no longer available for this answer"));
        let task = load_task(&project, "TASK-1").expect("task");
        assert!(task.question_decision_links.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    fn empty_task_fixture(tag: &str) -> PathBuf {
        let root = project_fixture(tag);
        fs::write(
            root.join("backlog/tasks/task-1 - Export-dates.md"),
            "---\nid: TASK-1\ntitle: Export dates\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\nExport dates in ISO format.\n",
        )
        .expect("write task without questions");
        root
    }

    #[test]
    fn ac1_open_queue_clears_on_last_answer_and_promotion_is_idempotent() {
        use crate::mutate::{AnswerQuestionInput, QuestionInput};
        use crate::questions::needs_feedback;

        let root = empty_task_fixture("ac1-queue");
        let project = ProjectContext::open(&root).expect("open project");

        let initial = load_task(&project, "TASK-1").expect("load initial");
        assert!(!needs_feedback(&initial));
        assert!(TaskQuestion::unanswered(&initial.questions).is_empty());

        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                ask_question: Some(QuestionInput {
                    body: "Which timezone?".to_string(),
                    author: Some("@agent".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("ask Q1");
        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                ask_question: Some(QuestionInput {
                    body: "Keep milliseconds?".to_string(),
                    author: Some("@agent".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("ask Q2");

        let two_open = load_task(&project, "TASK-1").expect("reload after asks");
        assert!(needs_feedback(&two_open));
        let open_indices: Vec<u32> = TaskQuestion::unanswered(&two_open.questions)
            .into_iter()
            .map(|q| q.index)
            .collect();
        assert_eq!(open_indices, vec![2, 1]);

        // Answering Q1 leaves Q2 open, so the task stays in the feedback queue.
        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 1,
                    body: "Use UTC.".to_string(),
                    author: Some("@alex".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("answer Q1");
        let one_open = load_task(&project, "TASK-1").expect("reload after Q1 answer");
        assert!(needs_feedback(&one_open));
        assert_eq!(
            TaskQuestion::unanswered(&one_open.questions)
                .into_iter()
                .map(|q| q.index)
                .collect::<Vec<_>>(),
            vec![2]
        );

        // Answering Q2 (the last open question) clears needsFeedback and empties the queue.
        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 2,
                    body: "Yes, preserve milliseconds.".to_string(),
                    author: Some("@alex".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("answer Q2");
        let all_answered = load_task(&project, "TASK-1").expect("reload after Q2 answer");
        assert!(!needs_feedback(&all_answered));
        assert!(TaskQuestion::unanswered(&all_answered.questions).is_empty());

        // First promotion (GUI) creates decision-1; repeated promotion (agent) returns the same decision.
        let first = promote_answer(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("Use UTC for exports".to_string()),
                decision: Some("Store and export dates in UTC.".to_string()),
            },
        )
        .expect("first promotion");
        let repeated = promote_answer(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("Agent retry must not duplicate".to_string()),
                decision: Some("Should be ignored.".to_string()),
            },
        )
        .expect("repeated promotion");
        assert_eq!(repeated.id, first.id);
        assert_eq!(repeated.title, "Use UTC for exports");
        assert_eq!(repeated.decision, "Store and export dates in UTC.");
        assert_eq!(repeated.promotion_id, first.promotion_id);

        // Reopen both documents fresh and verify bidirectional links.
        let store = DecisionStore::from_project(&project);
        let decisions = store.list_decisions().expect("list decisions");
        assert_eq!(decisions.len(), 1);
        let reopened_decision = store
            .get_decision(&first.id)
            .expect("get decision")
            .expect("decision exists");
        let reopened_task = load_task(&project, "TASK-1").expect("reopen task");
        let q1 = reopened_task
            .questions
            .iter()
            .find(|q| q.index == 1)
            .expect("Q1 exists");
        assert_eq!(q1.decision_id.as_deref(), Some(first.id.as_str()));
        assert!(q1.pending_decision_id.is_none());
        assert_eq!(q1.promotion_id, reopened_decision.promotion_id);
        assert_eq!(
            crate::decisions::validated_question_decision_links(
                &reopened_task.id,
                &reopened_task.questions,
                &decisions,
            )
            .get(&1)
            .map(String::as_str),
            Some(first.id.as_str())
        );
        let source = reopened_decision
            .source_question
            .as_ref()
            .expect("decision keeps source_question");
        assert_eq!(source.task_id, "TASK-1");
        assert_eq!(source.index, 1);
        assert!(decision_for_view(&reopened_decision, &[reopened_task])
            .source_question
            .is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ac2_empty_or_stale_answer_and_promotion_create_no_records() {
        use crate::locks::sha256_hex;
        use crate::mutate::{AnswerQuestionInput, QuestionInput};
        use crate::questions::needs_feedback;

        let root = empty_task_fixture("ac2-guards");
        let project = ProjectContext::open(&root).expect("open project");
        let store = DecisionStore::from_project(&project);

        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                ask_question: Some(QuestionInput {
                    body: "Which timezone?".to_string(),
                    author: Some("@agent".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("ask Q1");

        let task_path = root.join("backlog/tasks/task-1 - Export-dates.md");
        let rev_before_edit = sha256_hex(&fs::read(&task_path).expect("read task bytes"));

        // Empty / whitespace-only answer is rejected and creates no records.
        let empty_err = edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 1,
                    body: "   \n\t ".to_string(),
                    author: Some("@alex".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect_err("empty answer must fail");
        assert!(empty_err.to_string().contains("cannot be empty"));
        assert!(needs_feedback(&load_task(&project, "TASK-1").expect("reload")));
        assert!(store.list_decisions().expect("list").is_empty());

        // Promoting an unanswered question creates no decision.
        let unanswered_err = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
            .expect_err("unanswered promotion must fail");
        assert!(unanswered_err
            .to_string()
            .contains("has no answered question Q1"));
        assert!(store.list_decisions().expect("list").is_empty());

        // Simulate a concurrent edit so rev_before_edit becomes stale.
        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                ask_question: Some(QuestionInput {
                    body: "Include offset?".to_string(),
                    author: Some("@agent".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("concurrent ask Q2");
        let stale_err = edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 1,
                    body: "Use UTC.".to_string(),
                    author: Some("@alex".to_string()),
                }),
                expected_revision: Some(rev_before_edit),
                ..EditTaskInput::default()
            },
        )
        .expect_err("stale revision must fail");
        assert!(matches!(stale_err, MutationError::TaskChanged { .. }));
        let after_stale = load_task(&project, "TASK-1").expect("reload after stale");
        assert!(after_stale.questions[0].answer.is_none());
        assert!(store.list_decisions().expect("list").is_empty());

        // Answer Q1 properly, then verify duplicate answer is refused.
        edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 1,
                    body: "Use UTC.".to_string(),
                    author: Some("@alex".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect("answer Q1");
        let dup_err = edit_task(
            &project,
            "TASK-1",
            EditTaskInput {
                answer_question: Some(AnswerQuestionInput {
                    index: 1,
                    body: "Use local time.".to_string(),
                    author: Some("@other".to_string()),
                }),
                ..EditTaskInput::default()
            },
        )
        .expect_err("duplicate answer must fail");
        assert!(dup_err.to_string().contains("already has an answer"));
        let after_dup = load_task(&project, "TASK-1").expect("reload after dup");
        assert_eq!(
            after_dup.questions[0].answer.as_ref().expect("answer").body,
            "Use UTC."
        );

        // Empty title or empty decision text on promote creates no decision and no pending link.
        let empty_title_err = promote_answer(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("   ".to_string()),
                decision: Some("Valid body.".to_string()),
            },
        )
        .expect_err("empty title must fail");
        assert!(empty_title_err.to_string().contains("title cannot be empty"));
        let empty_body_err = promote_answer(
            &project,
            "TASK-1",
            1,
            PromoteAnswerEdits {
                title: Some("Valid title".to_string()),
                decision: Some("  \n ".to_string()),
            },
        )
        .expect_err("empty decision text must fail");
        assert!(empty_body_err.to_string().contains("text cannot be empty"));
        assert!(store.list_decisions().expect("list").is_empty());
        let before_valid = load_task(&project, "TASK-1").expect("reload before valid");
        assert!(before_valid.questions[0].decision_id.is_none());
        assert!(before_valid.questions[0].pending_decision_id.is_none());

        let _ = fs::remove_dir_all(&root);
    }
}
