//! Thin HTTP handlers of the task-reading family (HDB-135).
//!
//! Request parsing and response representation live here; corpus
//! loading, visibility filtering, validation and selection live in
//! the `task_read` use cases. The host policy guard stays in the
//! parent module's router layer, ahead of every handler, exactly
//! as before the extraction, and the shared task JSON rendering
//! helpers stay with the other families until the response stage.

use axum::extract::{Extension, Path as AxPath, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use hodei_authz::VerifiedContext;
use serde_json::Value;

use super::task_read::{
    read_archived_tasks, read_drafts, read_task_detail, read_task_list, TaskCollectionRead,
    TaskDetailRead, TaskListRead, TaskListRequest,
};
use super::{
    attach_task_claim, attach_task_readiness_verdict, collect_delimited_query, json_response,
    query_all, query_first, query_pairs, task_detail_json, task_json_with, task_json_with_override,
    TaskJsonOptions,
};

/// Decodes the `GET /api/tasks` query string preserving repeated
/// parameters, exactly as the pre-extraction handler did.
fn parse_task_list_request(raw_query: Option<&str>) -> TaskListRequest {
    let pairs = query_pairs(raw_query);
    let mut label_params = query_all(&pairs, "label");
    label_params.extend(query_all(&pairs, "labels"));
    if let Some(csv) = query_first(&pairs, "labels") {
        if !csv.is_empty() {
            label_params.extend(csv.split(',').map(str::to_string));
        }
    }
    let labels: Vec<String> = label_params
        .into_iter()
        .map(|label| label.trim().to_string())
        .filter(|label| !label.is_empty())
        .collect();
    TaskListRequest {
        status: query_first(&pairs, "status").filter(|value| !value.is_empty()),
        assignee: query_first(&pairs, "assignee").filter(|value| !value.is_empty()),
        parent: query_first(&pairs, "parent").filter(|value| !value.is_empty()),
        priority: query_first(&pairs, "priority").filter(|value| !value.is_empty()),
        cross_branch: query_first(&pairs, "crossBranch").as_deref() != Some("false"),
        exclude_params: collect_delimited_query(
            &pairs,
            &[
                "excludeStatus",
                "exclude-status",
                "excludeStatuses",
                "exclude-statuses",
            ],
        ),
        labels,
    }
}

/// Maximum concurrent synchronous list reads admitted by the
/// local API (HDB-350). One readiness index and claim batch per
/// read keeps a single read cheap, but on a 500-task corpus it
/// still performs synchronous file IO for tens of milliseconds:
/// admitting only a few at once keeps the async workers free for
/// small reads and connection handling while a large list is
/// being served, instead of letting every concurrent list occupy
/// a worker for its whole scan.
pub(super) const LIST_READ_CONCURRENCY: usize = 4;

/// Bounded executor for synchronous work behind an async route
/// (HDB-350).
///
/// At most `permits` closures run at once on the blocking pool;
/// excess callers wait on the semaphore in async context, where
/// dropping their future (client cancellation) abandons the wait
/// without consuming budget. The permit moves into the blocking
/// closure, so a caller cancelled while its work is already
/// running cannot release the slot early: the work finishes
/// detached and the permit returns only when it ends. Synchronous
/// IO cannot be interrupted mid-flight, so a cancelled loaded
/// read still completes in the background (bounded by the read
/// itself); only its result is discarded.
pub(super) struct BoundedBlockingPool {
    semaphore: std::sync::Arc<tokio::sync::Semaphore>,
}

impl BoundedBlockingPool {
    pub(super) fn new(permits: usize) -> Self {
        Self {
            semaphore: std::sync::Arc::new(tokio::sync::Semaphore::new(permits)),
        }
    }

    /// Runs `work` on the blocking pool once a permit is free.
    pub(super) async fn run<T, F>(&self, work: F) -> Result<T, tokio::task::JoinError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let permit = std::sync::Arc::clone(&self.semaphore)
            .acquire_owned()
            .await
            .expect("read pool semaphore is never closed");
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
    }
}

/// Lists the tasks of the project.
///
/// The corpus read is synchronous file IO, so it runs through
/// the bounded pool (HDB-350) instead of occupying an async
/// worker: the snapshot it returns is still only a read model —
/// mutations re-read the current record and revision before
/// writing, never this snapshot.
pub(super) async fn list_tasks(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request = parse_task_list_request(raw_query.as_deref());
    let blocking_state = state.clone();
    let read = state
        .list_read_pool
        .run(move || read_task_list(&blocking_state, &context, &request))
        .await;
    match read {
        Ok(Ok(read)) => render_task_list(&state, read),
        Ok(Err(error)) => error.into_response(),
        Err(_) => super::error_response(StatusCode::INTERNAL_SERVER_ERROR, "task list read failed"),
    }
}

/// Renders one filtered list read: shared task JSON with the
/// service-read last-modified override, the readiness verdict
/// the read precomputed from its single corpus index (HDB-349),
/// then hosted reference scrubbing.
fn render_task_list(state: &super::LocalApiState, read: TaskListRead) -> Response {
    let body: Vec<Value> = read
        .selected
        .iter()
        .zip(&read.readiness)
        .map(|(task, readiness)| {
            let options = TaskJsonOptions {
                last_modified: false,
                source: read.source,
            };
            let mut value = task_json_with_override(
                task,
                options,
                read.metadata.get(&task.id).map(String::as_str),
            );
            attach_task_readiness_verdict(&mut value, readiness);
            if let Some(summary) = read.claims.get(&task.id) {
                attach_task_claim(&mut value, summary);
            }
            state.hosted_scrub_task_value(
                &mut value,
                &read.corpus,
                &read.visible_documents,
                &read.prefix,
            );
            value
        })
        .collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Reads one task or draft.
pub(super) async fn get_task(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    match read_task_detail(&state, &context, &id) {
        Ok(read) => render_task_detail(&state, read),
        Err(error) => error.into_response(),
    }
}

/// Renders one detail read with its dependency graph and the
/// branch-specific scrub corpus.
fn render_task_detail(state: &super::LocalApiState, read: TaskDetailRead) -> Response {
    let mut value = task_detail_json(
        &read.task,
        &read.corpus,
        &read.config,
        read.source,
        read.include_last_modified.as_deref(),
    );
    state.hosted_scrub_task_value(
        &mut value,
        &read.scrub_corpus,
        &read.visible_documents,
        &read.prefix,
    );
    json_response(StatusCode::OK, value)
}

/// Lists the archived tasks of the project.
pub(super) async fn list_archived_tasks(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let read = read_archived_tasks(&state, &context);
    render_task_collection(&state, &read, TaskJsonOptions::updated())
}

/// Lists the drafts of the project.
pub(super) async fn list_drafts(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let read = read_drafts(&state, &context);
    render_task_collection(&state, &read, TaskJsonOptions::draft())
}

/// Renders one plain collection read with the given task JSON
/// options and hosted reference scrubbing.
fn render_task_collection(
    state: &super::LocalApiState,
    read: &TaskCollectionRead,
    options: TaskJsonOptions,
) -> Response {
    let body: Vec<Value> = read
        .tasks
        .iter()
        .map(|task| {
            let mut value = task_json_with(task, options);
            state.hosted_scrub_task_value(
                &mut value,
                &read.corpus,
                &read.visible_documents,
                &read.prefix,
            );
            value
        })
        .collect();
    json_response(StatusCode::OK, Value::Array(body))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use super::BoundedBlockingPool;

    fn flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// The queue is limited: never more than the permit count of
    /// blocking closures run at once, however many callers arrive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pool_bounds_concurrent_blocking_work() {
        let pool = Arc::new(BoundedBlockingPool::new(2));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..6 {
            let pool = Arc::clone(&pool);
            let in_flight = Arc::clone(&in_flight);
            let peak = Arc::clone(&peak);
            set.spawn(async move {
                pool.run(move || {
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(60));
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                })
                .await
                .expect("blocking work runs");
            });
        }
        while set.join_next().await.is_some() {}
        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "peak concurrency {} exceeded the permit count 2",
            peak.load(Ordering::SeqCst)
        );
    }

    /// Cancelling a caller still queued for a permit abandons the
    /// wait: its work never runs and the budget is intact for the
    /// next caller once the holder finishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_a_queued_caller_releases_no_budget() {
        let pool = Arc::new(BoundedBlockingPool::new(1));
        let holder_started = flag();
        let holder_done = flag();
        let waiter_ran = flag();

        let holder = {
            let pool = Arc::clone(&pool);
            let holder_started = Arc::clone(&holder_started);
            let holder_done = Arc::clone(&holder_done);
            tokio::spawn(async move {
                pool.run(move || {
                    holder_started.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(150));
                    holder_done.store(true, Ordering::SeqCst);
                })
                .await
                .expect("holder runs");
            })
        };
        while !holder_started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }

        let waiter = {
            let pool = Arc::clone(&pool);
            let waiter_ran = Arc::clone(&waiter_ran);
            tokio::spawn(async move {
                let _ = pool
                    .run(move || {
                        waiter_ran.store(true, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        // Let the waiter queue on the semaphore, then cancel it.
        tokio::time::sleep(Duration::from_millis(30)).await;
        waiter.abort();
        let _ = waiter.await;
        holder.await.expect("holder completes");

        assert!(holder_done.load(Ordering::SeqCst));
        assert!(
            !waiter_ran.load(Ordering::SeqCst),
            "a caller cancelled while queued must never run its work"
        );
        // Budget intact: the next caller is admitted immediately.
        let value = tokio::time::timeout(Duration::from_secs(2), pool.run(|| 7))
            .await
            .expect("next caller admitted after cancellation")
            .expect("blocking work runs");
        assert_eq!(value, 7);
    }

    /// Cancelling a caller whose work already runs cannot free
    /// the permit early: the detached work finishes first and
    /// only then is the next caller admitted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn permit_returns_only_when_detached_work_ends() {
        let pool = Arc::new(BoundedBlockingPool::new(1));
        let work_done = flag();
        let running = {
            let pool = Arc::clone(&pool);
            let work_done = Arc::clone(&work_done);
            tokio::spawn(async move {
                let _ = pool
                    .run(move || {
                        std::thread::sleep(Duration::from_millis(120));
                        work_done.store(true, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        running.abort();
        let _ = running.await;
        assert!(
            !work_done.load(Ordering::SeqCst),
            "synchronous work cannot be interrupted mid-flight"
        );

        let value = tokio::time::timeout(Duration::from_secs(2), pool.run(|| 9))
            .await
            .expect("permit returns once detached work ends")
            .expect("blocking work runs");
        assert_eq!(value, 9);
        assert!(work_done.load(Ordering::SeqCst));
    }
}
