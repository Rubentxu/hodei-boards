//! API and service consumption of the dossier: the same
//! authorized view through the local HTTP API (with uniform
//! absence across scopes) and through the local execution
//! service directly. The shared fixture lives in the
//! parent module.

use super::*;

#[tokio::test]
async fn admitted_phase_is_acuse_not_result() {
    let root = unique_project("acuse");
    write_task(&root, "To Do", &["Criterion holds"]);
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
    let task = &tasks[0];
    let service = task_execution_open(&project);
    let current = current_binding(&project, task).expect("binding");
    let request = hodei_boards::task_execution::build_local_request(
        &project,
        task,
        1,
        "alice",
        hodei_boards_core::ExecutionRoute::ReferenceHarness,
        None,
        Some("exec-acuse".to_string()),
        5,
        1_900_000_000,
    )
    .expect("request");
    service
        .issue(&request, false, 1_900_000_000)
        .await
        .expect("issue");
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, false, 1, 1_900_000_010);
    assert_eq!(minted.len(), 2);
    // Ingest only the admission: acuse without observed result.
    service
        .ingest_receipt("exec-acuse", &minted[0], &current, false, 1_900_000_010)
        .await
        .expect("ingest admitted");
    let view = task_dossier::dossier_local_async(
        &project,
        "TASK-1",
        &["exec-acuse".to_string()],
        1_900_000_020,
    )
    .await
    .expect("dossier");
    let encoded = serde_json::to_value(&view).expect("encode");
    assert_eq!(
        encoded["observed"]["executions"][0]["phase"],
        json!("acknowledged")
    );
    assert_eq!(
        encoded["observed"]["executions"][0]["receipts"][0]["kind"],
        json!("admitted")
    );
    assert!(encoded["handoff"]["candidateReceiptIds"]
        .as_array()
        .expect("cands")
        .is_empty());
    service
        .ingest_receipt("exec-acuse", &minted[1], &current, false, 1_900_000_030)
        .await
        .expect("ingest result");
    let view = task_dossier::dossier_local_async(
        &project,
        "TASK-1",
        &["exec-acuse".to_string()],
        1_900_000_040,
    )
    .await
    .expect("dossier after result");
    let encoded = serde_json::to_value(&view).expect("encode");
    assert_eq!(
        encoded["observed"]["executions"][0]["phase"],
        json!("observed-result")
    );
    assert_eq!(
        encoded["handoff"]["candidateReceiptIds"]
            .as_array()
            .expect("cands")
            .len(),
        1
    );
}
// Helper so the service-level test opens the same local journal
// the dossier reads (one store per project, not one per call).
fn task_execution_open(project: &ProjectContext) -> ExecutionService {
    hodei_boards::task_execution::open_local(project).expect("open local execution service")
}
#[tokio::test]
async fn api_matches_cli_and_foreign_scope_is_uniform() {
    let root = unique_project("api");
    write_task(&root, "To Do", &["Criterion holds"]);
    add_verified(&root, "1");
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_view) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-1/dossier", None).await;
    assert_eq!(status, StatusCode::OK, "{api_view}");
    let cli_view = dossier(&root, &[]);
    let mut api_stripped = api_view.clone();
    let mut cli_stripped = cli_view.clone();
    strip_clock_fields(&mut api_stripped);
    strip_clock_fields(&mut cli_stripped);
    assert_eq!(api_stripped, cli_stripped, "API/CLI dossier diverge");

    let (missing_status, missing_body) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-99/dossier", None).await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);

    let (status, shell) = api_call(app.clone(), "GET", "/api/work/shell?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "{shell}");
    let (status, _) = api_call(
        app.clone(),
        "POST",
        "/api/work/scope",
        Some(json!({
            "account": "other-tenant", "projectId": "proj-b",
            "sourceId": "src-b", "actor": "alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (foreign_status, foreign_body) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-1/dossier", None).await;
    assert_eq!(foreign_status, StatusCode::NOT_FOUND);
    assert_eq!(foreign_body, missing_body, "foreign scope must not oracle");
    assert!(!foreign_body.to_string().contains("Dossier Work"));

    let (status, _) = api_call(
        app,
        "POST",
        "/api/work/scope",
        Some(json!({
            "account": shell["scope"]["account"],
            "projectId": shell["scope"]["projectId"],
            "sourceId": shell["scope"]["sourceId"], "actor": "alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
