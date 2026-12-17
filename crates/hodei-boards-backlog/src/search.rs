//! Task, document and decision search with the ranking of the pinned snapshot.
//!
//! This module owns the searchable text of a task, the shared field weights,
//! the filter predicates and the index that ranks tasks, documents and
//! decisions. Every surface that searches or filters tasks goes through it, so
//! the same query and the same filters mean the same thing everywhere.
//!
//! The ranking comes from the Fuse-compatible core of the crate; this module
//! only decides what is indexed and which records survive the filters.

use crate::decisions::Decision;
use crate::documents::{document_selector, Document, DocumentKind};
use crate::fuse::{self, FieldValue, FuseOptions, Key};
use crate::questions::needs_feedback;
use crate::task::Task;

/// Returns the weighted fields of the shared search index, with the upstream weights.
#[must_use]
pub fn task_search_keys() -> [Key; 6] {
    [
        Key {
            id: String::from("title"),
            weight: 0.35,
        },
        Key {
            id: String::from("bodyText"),
            weight: 0.3,
        },
        Key {
            id: String::from("id"),
            weight: 0.2,
        },
        Key {
            id: String::from("idVariants"),
            weight: 0.1,
        },
        Key {
            id: String::from("dependencyIds"),
            weight: 0.05,
        },
        Key {
            id: String::from("modifiedFiles"),
            weight: 0.15,
        },
    ]
}

/// The Fuse options of the shared search index.
pub const TASK_SEARCH_FUSE_OPTIONS: FuseOptions = FuseOptions {
    threshold: 0.35,
    distance: 100,
    location: 0,
    ignore_location: true,
    min_match_char_length: 1,
    include_matches: true,
    find_all_matches: false,
    is_case_sensitive: false,
    ignore_diacritics: false,
    field_norm_weight: 1.0,
};

/// The searchable fields of one task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskSearchFields {
    /// Task title.
    pub title: String,
    /// Searchable body text.
    pub body_text: String,
    /// Task identifier.
    pub id: String,
    /// Alternative spellings of the task identifier.
    pub id_variants: Vec<String>,
    /// Alternative spellings of every dependency identifier.
    pub dependency_ids: Vec<String>,
    /// Files modified by the task.
    pub modified_files: Vec<String>,
}

impl TaskSearchFields {
    /// Returns the indexed values in the order of the shared keys.
    #[must_use]
    pub fn to_field_values(&self) -> Vec<FieldValue> {
        vec![
            FieldValue::Text(self.title.clone()),
            FieldValue::Text(self.body_text.clone()),
            FieldValue::Text(self.id.clone()),
            FieldValue::List(self.id_variants.clone()),
            FieldValue::List(self.dependency_ids.clone()),
            FieldValue::List(self.modified_files.clone()),
        ]
    }
}

/// Builds the searchable body text of one task.
///
/// Labels, assignees and modified files are part of the searchable text, so a
/// query finds a task labelled backend from every surface.
#[must_use]
pub fn build_task_search_body_text(task: &Task) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !task.description.is_empty() {
        parts.push(task.description.clone());
    }
    if !task.acceptance_criteria_items.is_empty() {
        let mut criteria = task.acceptance_criteria_items.clone();
        criteria.sort_by_key(|item| item.index);
        let lines: Vec<String> = criteria
            .iter()
            .map(|item| {
                let mark = if item.checked { "x" } else { " " };
                format!("- [{mark}] {}", item.text)
            })
            .collect();
        parts.push(lines.join("\n"));
    }
    if let Some(plan) = &task.implementation_plan {
        parts.push(plan.clone());
    }
    if let Some(notes) = &task.implementation_notes {
        parts.push(notes.clone());
    }
    if !task.comments.is_empty() {
        let bodies: Vec<String> = task
            .comments
            .iter()
            .map(|comment| comment.body.clone())
            .collect();
        parts.push(bodies.join("\n\n"));
    }
    for question in &task.questions {
        parts.push(question.body.clone());
        if let Some(answer) = &question.answer {
            parts.push(answer.body.clone());
        }
    }
    if !task.labels.is_empty() {
        parts.push(task.labels.join("\n"));
    }
    if !task.assignee.is_empty() {
        parts.push(task.assignee.join("\n"));
    }
    if !task.modified_files.is_empty() {
        parts.push(task.modified_files.join("\n"));
    }
    parts.join("\n\n")
}

/// Builds every indexed field of one task.
#[must_use]
pub fn build_task_search_fields(task: &Task) -> TaskSearchFields {
    TaskSearchFields {
        title: task.title.clone(),
        body_text: build_task_search_body_text(task),
        id: task.id.clone(),
        id_variants: create_task_id_search_variants(&task.id),
        dependency_ids: task
            .dependencies
            .iter()
            .flat_map(|dependency| create_task_id_search_variants(dependency))
            .collect(),
        modified_files: task.modified_files.clone(),
    }
}

/// Builds the alternative spellings of one task identifier.
///
/// The spellings cover the original identifier, its lowercase form, the
/// canonical dotted form and every numeric segment, so a query for 1 finds
/// task-1.
#[must_use]
pub fn create_task_id_search_variants(id: &str) -> Vec<String> {
    let lower_id = id.to_lowercase();
    let segments = parse_task_id_segments(id);
    let prefix = task_id_prefix(id);

    let Some(segments) = segments else {
        return if id == lower_id {
            vec![id.to_string()]
        } else {
            vec![id.to_string(), lower_id]
        };
    };

    let canonical_suffix = segments
        .iter()
        .map(u64::to_string)
        .collect::<Vec<String>>()
        .join(".");
    let mut variants: Vec<String> = Vec::new();
    let mut push = |value: String| {
        if !variants.contains(&value) {
            variants.push(value);
        }
    };
    push(id.to_string());
    push(lower_id);
    push(format!("{prefix}{canonical_suffix}"));
    push(format!("{}{canonical_suffix}", prefix.to_lowercase()));
    push(canonical_suffix);
    for segment in &segments {
        push(segment.to_string());
    }
    variants
}

/// Returns the leading letter prefix of an identifier.
fn task_id_prefix(id: &str) -> String {
    let bytes = id.as_bytes();
    let mut end = 0;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end > 0 && end < bytes.len() && bytes[end] == b'-' {
        id[..=end].to_string()
    } else {
        String::from("task-")
    }
}

/// Parses the numeric segments of an identifier.
fn parse_task_id_segments(id: &str) -> Option<Vec<u64>> {
    let body = id.trim_start_matches(|character: char| character.is_ascii_alphabetic());
    let body = body.strip_prefix('-').unwrap_or(body);
    if body.is_empty() {
        return None;
    }
    let mut segments = Vec::new();
    for part in body.split('.') {
        if part.is_empty() || !part.chars().all(|character| character.is_ascii_digit()) {
            return None;
        }
        segments.push(part.parse::<u64>().ok()?);
    }
    Some(segments)
}

/// How a label filter combines several labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LabelMatchMode {
    /// A task matches when it carries at least one of the labels.
    #[default]
    Any,
    /// A task matches when it carries every requested label.
    All,
}

/// The filters shared by every surface that lists or searches tasks.
#[derive(Clone, Debug, Default)]
pub struct TaskFilterOptions {
    /// Fuzzy query applied to the indexed fields.
    pub query: Option<String>,
    /// Statuses a task must have.
    pub status: Vec<String>,
    /// Statuses a task must not have.
    pub exclude_status: Vec<String>,
    /// Task types a task must have.
    pub task_type: Vec<String>,
    /// Projects a task must belong to.
    pub project: Vec<String>,
    /// Priorities a task must have.
    pub priority: Vec<String>,
    /// Assignees a task must have.
    pub assignee: Vec<String>,
    /// Keeps only tasks without assignee.
    pub unassigned: bool,
    /// Labels a task must carry.
    pub labels: Vec<String>,
    /// How several labels are combined.
    pub label_match: LabelMatchMode,
    /// File path fragments a task must have modified.
    pub modified_files: Vec<String>,
    /// Parent task a task must belong to.
    pub parent_task_id: Option<String>,
    /// Keeps only tasks with unanswered questions.
    pub needs_feedback: bool,
}

/// Normalizes a status set the way every upstream filter does.
fn normalized_set(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Normalizes labels by trimming and lowercasing them.
fn normalized_labels(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Reports whether a task satisfies the shared filters.
#[must_use]
pub fn matches_task_filters(task: &Task, options: &TaskFilterOptions) -> bool {
    if options.needs_feedback && !needs_feedback(task) {
        return false;
    }

    let wanted_statuses = normalized_set(&options.status);
    if !wanted_statuses.is_empty() && !wanted_statuses.contains(&task.status.trim().to_lowercase())
    {
        return false;
    }

    let excluded_statuses = normalized_set(&options.exclude_status);
    if !excluded_statuses.is_empty()
        && excluded_statuses.contains(&task.status.trim().to_lowercase())
    {
        return false;
    }

    if !options.task_type.is_empty() {
        let wanted = normalized_set(&options.task_type);
        let actual = task
            .task_type
            .as_ref()
            .map(|value| value.trim().to_lowercase());
        if actual.is_none_or(|value| !wanted.contains(&value)) {
            return false;
        }
    }

    if !options.project.is_empty() {
        let wanted = normalized_set(&options.project);
        let actual = task
            .project
            .as_ref()
            .map(|value| value.trim().to_lowercase());
        if actual.is_none_or(|value| !wanted.contains(&value)) {
            return false;
        }
    }

    if !options.priority.is_empty() {
        let wanted = normalized_set(&options.priority);
        let actual = task
            .priority
            .as_ref()
            .map(|value| value.trim().to_lowercase());
        if actual.is_none_or(|value| !wanted.contains(&value)) {
            return false;
        }
    }

    if !options.assignee.is_empty() {
        let wanted = normalized_set(&options.assignee);
        let matched = task
            .assignee
            .iter()
            .any(|value| wanted.contains(&value.trim().to_lowercase()));
        if !matched {
            return false;
        }
    }

    if options.unassigned && task.assignee.iter().any(|value| !value.trim().is_empty()) {
        return false;
    }

    let required_labels = normalized_labels(&options.labels);
    if !required_labels.is_empty() {
        let task_labels = normalized_labels(&task.labels);
        if task_labels.is_empty() {
            return false;
        }
        let matched = match options.label_match {
            LabelMatchMode::All => required_labels
                .iter()
                .all(|label| task_labels.contains(label)),
            LabelMatchMode::Any => required_labels
                .iter()
                .any(|label| task_labels.contains(label)),
        };
        if !matched {
            return false;
        }
    }

    if !options.modified_files.is_empty() {
        let filters = normalized_set(&options.modified_files);
        let files: Vec<String> = task
            .modified_files
            .iter()
            .map(|file| file.trim().to_lowercase())
            .filter(|file| !file.is_empty())
            .collect();
        let matched = filters
            .iter()
            .any(|filter| files.iter().any(|file| file.contains(filter)));
        if !matched {
            return false;
        }
    }

    if let Some(parent) = &options.parent_task_id {
        let matches = task
            .parent_task_id
            .as_ref()
            .is_some_and(|value| crate::task::task_ids_equal(parent, value, "task-"));
        if !matches {
            return false;
        }
    }

    true
}

/// One match of one result.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchMatch {
    /// Identifier of the matched field.
    pub key: String,
    /// Matched ranges as UTF-16 code unit offsets.
    pub indices: Vec<(usize, usize)>,
    /// Matched text.
    pub value: String,
}

/// The kind of one indexed record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchResultKind {
    /// A task.
    Task,
    /// A document.
    Document,
    /// A decision.
    Decision,
}

/// One indexed record of the search corpus.
#[derive(Clone, Copy, Debug)]
pub enum SearchEntity<'a> {
    /// A task of the corpus.
    Task(&'a Task),
    /// A document of the corpus.
    Document(&'a Document),
    /// A decision of the corpus.
    Decision(&'a Decision),
}

impl SearchEntity<'_> {
    /// Returns the kind of the record.
    #[must_use]
    pub fn kind(&self) -> SearchResultKind {
        match self {
            Self::Task(_) => SearchResultKind::Task,
            Self::Document(_) => SearchResultKind::Document,
            Self::Decision(_) => SearchResultKind::Decision,
        }
    }
}

/// One ranked result.
#[derive(Clone, Debug)]
pub struct SearchResult<'a> {
    /// The record that matched.
    pub entity: SearchEntity<'a>,
    /// Relevance score, lower is better; absent when the query was empty.
    pub score: Option<f64>,
    /// Matched fields, absent when the record matched without ranges.
    pub matches: Option<Vec<SearchMatch>>,
}

/// The kinds of records a search may return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchTypes {
    /// Tasks are part of the results.
    pub task: bool,
    /// Documents are part of the results.
    pub document: bool,
    /// Decisions are part of the results.
    pub decision: bool,
}

impl Default for SearchTypes {
    fn default() -> Self {
        Self {
            task: true,
            document: true,
            decision: true,
        }
    }
}

impl SearchTypes {
    /// Reports whether the selection excludes every kind.
    ///
    /// An empty selection means the caller named no supported type, so the
    /// search falls back to the complete set, like the snapshot index does.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.task && !self.document && !self.decision
    }

    /// Reports whether the kind is part of the selection.
    #[must_use]
    pub fn allows(&self, kind: SearchResultKind) -> bool {
        match kind {
            SearchResultKind::Task => self.task,
            SearchResultKind::Document => self.document,
            SearchResultKind::Decision => self.decision,
        }
    }
}

/// The corpus a search runs over.
pub struct SearchCorpus<'a> {
    /// Tasks of the working copy.
    pub tasks: &'a [Task],
    /// Documents of the working copy.
    pub documents: &'a [Document],
    /// Decisions of the working copy.
    pub decisions: &'a [Decision],
}

impl<'a> SearchCorpus<'a> {
    /// Builds the indexed fields of every record, in corpus order.
    #[must_use]
    pub fn entities(&self) -> Vec<(SearchEntity<'a>, TaskSearchFields)> {
        let mut entities: Vec<(SearchEntity<'a>, TaskSearchFields)> = Vec::new();
        for task in self.tasks {
            entities.push((SearchEntity::Task(task), build_task_search_fields(task)));
        }
        for document in self.documents {
            entities.push((
                SearchEntity::Document(document),
                document_search_fields(document),
            ));
        }
        for decision in self.decisions {
            entities.push((
                SearchEntity::Decision(decision),
                decision_search_fields(decision),
            ));
        }
        entities
    }
}

/// Builds the indexed fields of one document.
#[must_use]
pub fn document_search_fields(document: &Document) -> TaskSearchFields {
    TaskSearchFields {
        title: document.title.clone(),
        body_text: document.raw_content.clone(),
        id: document_key(document),
        id_variants: Vec::new(),
        dependency_ids: Vec::new(),
        modified_files: Vec::new(),
    }
}

/// Builds the indexed fields of one decision.
#[must_use]
pub fn decision_search_fields(decision: &Decision) -> TaskSearchFields {
    TaskSearchFields {
        title: decision.title.clone(),
        body_text: decision.raw_content.clone(),
        id: decision.id.clone(),
        id_variants: Vec::new(),
        dependency_ids: Vec::new(),
        modified_files: Vec::new(),
    }
}

/// Returns the identifier or path that identifies one document.
#[must_use]
pub fn document_key(document: &Document) -> String {
    if document.kind == DocumentKind::File {
        document.path.clone()
    } else {
        document.id.clone()
    }
}

/// Runs a search over the corpus.
///
/// An empty query returns every record in corpus order without a score, like
/// the shared index of the snapshot. A non-empty query ranks the records with
/// the Fuse-compatible core and keeps only the ones that pass the filters.
#[must_use]
pub fn search<'a>(
    corpus: &SearchCorpus<'a>,
    query: &str,
    types: SearchTypes,
    filters: &TaskFilterOptions,
    limit: Option<usize>,
) -> Vec<SearchResult<'a>> {
    let entities = corpus.entities();
    let mut results: Vec<SearchResult<'a>> = Vec::new();
    let types = if types.is_empty() {
        SearchTypes::default()
    } else {
        types
    };

    let trimmed = query.trim();
    if trimmed.is_empty() {
        for (entity, _) in entities {
            if !types.allows(entity.kind()) {
                continue;
            }
            if let SearchEntity::Task(task) = entity {
                if !matches_task_filters(task, filters) {
                    continue;
                }
            }
            results.push(SearchResult {
                entity,
                score: None,
                matches: None,
            });
            if limit.is_some_and(|max| results.len() >= max) {
                break;
            }
        }
        return results;
    }

    let docs: Vec<Vec<FieldValue>> = entities
        .iter()
        .map(|(_, fields)| fields.to_field_values())
        .collect();
    let hits = fuse::search(
        &docs,
        trimmed,
        &task_search_keys(),
        &TASK_SEARCH_FUSE_OPTIONS,
    );

    for hit in hits {
        let Some((entity, _)) = entities.get(hit.index) else {
            continue;
        };
        let entity = *entity;
        if !types.allows(entity.kind()) {
            continue;
        }
        if let SearchEntity::Task(task) = entity {
            if !matches_task_filters(task, filters) {
                continue;
            }
        }
        let matches = if hit.matches.is_empty() {
            None
        } else {
            Some(
                hit.matches
                    .iter()
                    .map(|found| SearchMatch {
                        key: found.key.clone(),
                        indices: found.indices.clone(),
                        value: found.value.clone(),
                    })
                    .collect(),
            )
        };
        results.push(SearchResult {
            entity,
            score: Some(hit.score),
            matches,
        });
        if limit.is_some_and(|max| results.len() >= max) {
            break;
        }
    }
    results
}

/// Searches tasks only, keeping the corpus order of the records that match.
#[must_use]
pub fn search_tasks<'a>(
    tasks: &'a [Task],
    query: &str,
    filters: &TaskFilterOptions,
) -> Vec<&'a Task> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return tasks
            .iter()
            .filter(|task| matches_task_filters(task, filters))
            .collect();
    }
    let corpus = SearchCorpus {
        tasks,
        documents: &[],
        decisions: &[],
    };
    let types = SearchTypes {
        task: true,
        document: false,
        decision: false,
    };
    search(&corpus, trimmed, types, filters, None)
        .into_iter()
        .filter_map(|result| match result.entity {
            SearchEntity::Task(task) => Some(task),
            _ => None,
        })
        .collect()
}

/// Returns the selector that identifies one document in a printed row.
#[must_use]
pub fn document_row_selector(document: &Document) -> String {
    document_selector(document)
}
