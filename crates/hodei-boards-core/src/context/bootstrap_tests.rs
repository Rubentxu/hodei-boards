use super::*;

fn scope() -> BootstrapScope {
    BootstrapScope {
        instance: "local".to_string(),
        tenant: "local".to_string(),
        project: "demo".to_string(),
        source: "demo".to_string(),
        origin: "local-markdown".to_string(),
        project_hrn: None,
        source_hrn: "hrn:hodei:boards:global:local:BacklogSource/demo".to_string(),
    }
}

fn authority() -> ContextAuthority {
    ContextAuthority {
        trust: TrustClass::TrustedAuthority,
        profile: "local".to_string(),
        subject: "local-profile".to_string(),
        account: "local".to_string(),
        scope: ContextScope {
            project_hrn: None,
            source_hrn: "hrn:hodei:boards:global:local:BacklogSource/demo".to_string(),
        },
        policy_revision: "local-profile@1".to_string(),
        policy_schema: "local-profile".to_string(),
        policy_count: None,
        handoff: ContextHandoff {
            grants: Vec::new(),
            context_only: true,
            requires_verification_before_effect: true,
            embedded_instructions: TrustClass::UntrustedData,
        },
        embedded_instructions_policy: EMBEDDED_INSTRUCTION_POLICY.to_string(),
    }
}

fn configuration() -> BootstrapConfiguration {
    BootstrapConfiguration {
        config_revision: "sha256:abc".to_string(),
        project_name: "Demo".to_string(),
        backlog_path: "/tmp/demo/backlog".to_string(),
        checkout: BootstrapCheckout {
            worktree_root: None,
            git_dir: None,
            common_dir: None,
            head_ref: None,
            branch: None,
            detached: false,
        },
        git_revision: None,
        git_dirty: None,
        declared_repository: None,
        repository_matches: None,
    }
}

fn candidates() -> Vec<SkillCandidate> {
    vec![
        SkillCandidate {
            id: "task.view".to_string(),
            title: "View Task".to_string(),
            permission: BootstrapPermission::Read,
            effects: "read-only".to_string(),
            handle: Some("task view".to_string()),
        },
        SkillCandidate {
            id: "task.create".to_string(),
            title: "Create Task".to_string(),
            permission: BootstrapPermission::Write,
            effects: "write".to_string(),
            handle: Some("task_create".to_string()),
        },
        SkillCandidate {
            id: "dod.get".to_string(),
            title: "Get Defaults".to_string(),
            permission: BootstrapPermission::Read,
            effects: "read-only".to_string(),
            handle: None,
        },
    ]
}

fn task_reference() -> BootstrapTaskReference {
    BootstrapTaskReference {
        id: "TASK-1".to_string(),
        hrn: "hrn:hodei:boards:global:local:WorkItem/TASK-1".to_string(),
        status: "ready".to_string(),
        revision: Some("sha256:def".to_string()),
        incarnation: None,
        capsule_id: Some("ctx-0123456789abcdef".to_string()),
        capsule_schema_version: Some(CONTEXT_SCHEMA_VERSION.to_string()),
        content_digest: Some("fedcba".to_string()),
        manifest_digest: Some("123456".to_string()),
        minimum_budget: Some(900),
        criteria_count: Some(2),
        decisive_blockers: Some(0),
        withheld_blockers: Some(0),
        capsule_omissions: Vec::new(),
    }
}

fn input() -> BootstrapInput {
    BootstrapInput {
        scope: scope(),
        authority: authority(),
        configuration: configuration(),
        effective_permissions: vec![BootstrapPermission::Read],
        catalog_version: 1,
        requested_version: 1,
        candidates: candidates(),
        requested_skill_ids: vec![
            "task.create".to_string(),
            "task.nope".to_string(),
            "dod.get".to_string(),
            "task.view".to_string(),
        ],
        task: Some(task_reference()),
        budget: DEFAULT_BUDGET_BYTES,
    }
}

fn verdict<'a>(bootstrap: &'a AgentBootstrap, id: &str) -> &'a SkillReference {
    bootstrap
        .skills
        .iter()
        .find(|reference| reference.id == id)
        .unwrap_or_else(|| panic!("missing skill reference {id}"))
}

#[test]
fn local_ceiling_never_widens_and_verdicts_stay_distinct() {
    let bootstrap = build_bootstrap(&input()).expect("bootstrap");
    assert_eq!(bootstrap.effective_permissions, ["read"]);
    let denied = verdict(&bootstrap, "task.create");
    assert_eq!(denied.status, SkillStatus::Denied);
    assert_eq!(denied.reason, "permission-denied");
    // A known write skill is denied, never announced available
    // and never silently dropped.
    assert_eq!(denied.handle.as_deref(), Some("task_create"));
    let unknown = verdict(&bootstrap, "task.nope");
    assert_eq!(unknown.status, SkillStatus::Absent);
    assert_eq!(unknown.reason, "unknown-skill");
    assert_eq!(unknown.permission, None);
    let off_surface = verdict(&bootstrap, "dod.get");
    assert_eq!(off_surface.status, SkillStatus::Absent);
    assert_eq!(off_surface.reason, "not-on-surface");
    let available = verdict(&bootstrap, "task.view");
    assert_eq!(available.status, SkillStatus::Available);
    assert_eq!(available.reason, "ok");
    assert_eq!(available.catalog_version, 1);
    assert!(bootstrap.task.is_some());
    assert!(bootstrap.omissions.is_empty());
    assert!(bootstrap.budget.used <= bootstrap.budget.limit);
}

#[test]
fn unsupported_catalog_version_flags_references_without_granting() {
    let mut request = input();
    request.requested_version = 99;
    request.requested_skill_ids = vec!["task.view".to_string(), "task.nope".to_string()];
    let bootstrap = build_bootstrap(&request).expect("bootstrap");
    assert_eq!(bootstrap.catalog.version_status, "unsupported");
    assert_eq!(bootstrap.catalog.catalog_version, 1);
    assert_eq!(bootstrap.catalog.requested_version, 99);
    let incompatible = verdict(&bootstrap, "task.view");
    assert_eq!(incompatible.status, SkillStatus::IncompatibleVersion);
    assert_eq!(incompatible.reason, "unsupported-version");
    // Unknown stays absent even at an unsupported version, and
    // nothing else is announced available.
    let unknown = verdict(&bootstrap, "task.nope");
    assert_eq!(unknown.status, SkillStatus::Absent);
    assert_eq!(unknown.reason, "unknown-skill");
    assert_eq!(bootstrap.skills.len(), 2);
}

#[test]
fn budget_declares_every_omission_and_refuses_below_mandatory() {
    let generous = build_bootstrap(&input()).expect("generous");
    let minimum = generous.budget.mandatory_minimum;
    let mut tight = input();
    tight.budget = minimum.saturating_add(10);
    let bootstrap = build_bootstrap(&tight).expect("tight bootstrap");
    assert!(bootstrap.budget.used <= tight.budget);
    let fields: Vec<&str> = bootstrap
        .omissions
        .iter()
        .map(|omission| omission.field.as_str())
        .collect();
    assert!(fields.contains(&"task"), "omissions: {fields:?}");
    assert!(
        fields.iter().any(|field| field.starts_with("skills.")),
        "omissions: {fields:?}"
    );
    assert!(bootstrap
        .omissions
        .iter()
        .all(|omission| omission.reason == "budget"));
    let refused = build_bootstrap(&BootstrapInput {
        budget: minimum - 1,
        ..input()
    });
    match refused {
        Err(BootstrapBuildError::BudgetInsufficient {
            minimum_budget,
            unit,
            requested_budget,
            ..
        }) => {
            assert_eq!(minimum_budget, minimum);
            assert_eq!(unit, BUDGET_UNIT);
            assert_eq!(requested_budget, minimum - 1);
        }
        other => panic!("expected BUDGET_INSUFFICIENT, got {other:?}"),
    }
}

#[test]
fn bootstrap_is_deterministic_and_rejects_blank_scope() {
    let first = build_bootstrap(&input()).expect("first");
    let second = build_bootstrap(&input()).expect("second");
    assert_eq!(first.bootstrap_id, second.bootstrap_id);
    assert_eq!(
        first.provenance.content_digest,
        second.provenance.content_digest
    );
    assert!(first.bootstrap_id.starts_with("bootstrap-"));
    let mut blank = input();
    blank.scope.tenant = "  ".to_string();
    assert_eq!(
        build_bootstrap(&blank),
        Err(BootstrapBuildError::InvalidScope)
    );
}
