use super::*;

use hodei_hrn::Hrn;

#[test]
fn source_id_and_location_validation() {
    assert!(SourceId::new("home-repo-hdb").is_ok());
    assert!(SourceId::new("-bad").is_err());
    assert!(SourceId::new("with space").is_err());
    assert!(CanonicalLocation::new("git+https://host/home.git#backlog").is_ok());
    assert!(CanonicalLocation::new("has space").is_err());
    assert!(CanonicalLocation::new("").is_err());
}

#[test]
fn project_allows_multiple_repositories_and_rejects_duplicates() {
    let source = SourceId::new("home-repo-hdb").expect("source id");
    let location = CanonicalLocation::new("git+https://host/home.git#backlog").expect("location");
    let repo_a = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "hodei-boards",
        CanonicalLocation::new("https://host/acme/boards.git").expect("url"),
    )
    .expect("repo");
    let repo_b = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "hodei-home",
        CanonicalLocation::new("https://host/acme/home.git").expect("url"),
    )
    .expect("repo");
    let project = Project::new(
        "hodei",
        "global",
        "acme",
        "HDB",
        "Hodei Boards",
        source,
        vec![repo_a.clone(), repo_b],
    )
    .expect("project");
    assert_eq!(project.repositories().len(), 2);
    assert_eq!(project.account(), "acme");

    assert_eq!(
        Project::new(
            "hodei",
            "global",
            "acme",
            "HDB",
            "Hodei Boards",
            SourceId::new("home-repo-hdb").expect("source id"),
            vec![repo_a.clone(), repo_a],
        ),
        Err(RegistryError::DuplicateRepository)
    );

    let _ = location;
}

#[test]
fn view_is_read_only_and_bound_to_same_account() {
    let project =
        Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB").expect("project hrn");
    let view = BoardView::new(
        "hodei",
        "global",
        "acme",
        "main-board",
        "Main Board",
        project,
        SourceId::new("home-repo-hdb").expect("source id"),
    )
    .expect("view");
    assert!(view.capabilities().can_read());
    assert!(!view.capabilities().can_write());
    assert!(!view.is_editable());

    let foreign_project =
        Hrn::new("hodei", "boards", "global", "other", "Project", "HDB").expect("project hrn");
    assert_eq!(
        BoardView::new(
            "hodei",
            "global",
            "acme",
            "main-board",
            "Main Board",
            foreign_project,
            SourceId::new("home-repo-hdb").expect("source id"),
        ),
        Err(RegistryError::AccountMismatch)
    );
}

fn binding(path: &str, url: &str) -> RepositoryBinding {
    RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        path,
        CanonicalLocation::new(url).expect("url"),
    )
    .expect("binding")
}

fn project_with(bindings: Vec<RepositoryBinding>) -> Project {
    Project::new(
        "hodei",
        "global",
        "acme",
        "HDB",
        "Hodei Boards",
        SourceId::new("home-repo-hdb").expect("source id"),
        bindings,
    )
    .expect("project")
}

#[test]
fn canonical_identity_folds_spellings_of_the_same_remote() {
    let expected = "github.com/org/repo";
    for spelling in [
        "https://github.com/org/repo.git",
        "https://github.com/org/repo/",
        "git@github.com:org/repo.git",
        "ssh://git@github.com/org/repo",
        "ssh://git@github.com:22/org/repo.git",
        "HTTPS://GitHub.COM/org/repo",
    ] {
        assert_eq!(
            canonical_repository_identity(spelling),
            expected,
            "{spelling}"
        );
    }
    assert_ne!(
        canonical_repository_identity("https://github.com/fork/repo.git"),
        expected
    );
    assert_eq!(
        canonical_repository_identity("/srv/repos/org/repo.git"),
        "/srv/repos/org/repo",
    );
    // Path identities match on a segment boundary, never for forks.
    assert!(repository_identity_matches(
        "org/repo",
        &["https://example.invalid/org/repo.git".to_string()]
    ));
    assert!(!repository_identity_matches(
        "org/repo",
        &["https://example.invalid/fork/repo.git".to_string()]
    ));
    assert!(!repository_identity_matches("org/repo", &[]));
    assert_eq!(
        clone_url("git+https://host/org/repo.git#backlog"),
        "https://host/org/repo.git"
    );
    assert_eq!(
        clone_url("https://host/org/repo.git"),
        "https://host/org/repo.git"
    );
}

#[test]
fn preview_identifies_present_repos_and_names_ambiguities() {
    let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
    let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
    let registered = vec![boards, home];
    let observed = vec![
        ObservedCheckout::new(
            "/work/boards-copy",
            vec!["git@github.com:acme/boards.git".to_string()],
            None,
        ),
        ObservedCheckout::new(
            "/work/home",
            vec!["https://github.com/acme/home.git".to_string()],
            None,
        ),
        ObservedCheckout::new(
            "/work/boards-again",
            vec!["https://github.com/acme/boards.git".to_string()],
            None,
        ),
        ObservedCheckout::new(
            "/work/other",
            vec!["https://github.com/acme/other.git".to_string()],
            None,
        ),
        ObservedCheckout::new("/work/plain", vec![], None),
    ];
    let preview = preview_discoveries(&registered, &observed);
    // Two locals compete for the boards binding: ambiguous, both named.
    assert!(matches!(
        preview.entries[0].classification,
        PreviewClassification::Ambiguous { .. }
    ));
    if let PreviewClassification::Ambiguous {
        binding_hrns,
        locals,
    } = &preview.entries[0].classification
    {
        assert_eq!(binding_hrns.len(), 1);
        assert_eq!(
            locals,
            &[
                "/work/boards-copy".to_string(),
                "/work/boards-again".to_string()
            ]
        );
    }
    assert!(matches!(
        preview.entries[1].classification,
        PreviewClassification::AlreadyPresent { .. }
    ));
    assert_eq!(
        preview.entries[3].classification,
        PreviewClassification::Unmatched
    );
    assert_eq!(
        preview.entries[4].classification,
        PreviewClassification::Unidentifiable
    );
    assert!(preview.has_ambiguity());
    assert_eq!(preview.already_present().count(), 1);
    assert_eq!(preview.ambiguous().count(), 2);

    // One checkout matching two bindings is ambiguous as well.
    let both = preview_discoveries(
        &registered,
        &[ObservedCheckout::new(
            "/work/both",
            vec![
                "https://github.com/acme/boards.git".to_string(),
                "https://github.com/acme/home.git".to_string(),
            ],
            None,
        )],
    );
    if let PreviewClassification::Ambiguous { binding_hrns, .. } = &both.entries[0].classification {
        assert_eq!(binding_hrns.len(), 2);
    } else {
        panic!("expected ambiguous preview");
    }
}

#[test]
fn attach_is_idempotent_and_conflicts_are_typed() {
    let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
    let project = project_with(vec![]);
    let (attached, outcome) = project.with_repository(boards.clone()).expect("attach");
    assert_eq!(outcome, AttachOutcome::Attached);
    assert_eq!(attached.repositories().len(), 1);

    // Repeating the attach, even with another spelling of the same
    // remote, keeps exactly one binding.
    let (again, outcome) = attached
        .with_repository(binding("hodei-boards", "https://github.com/acme/boards"))
        .expect("attach again");
    assert_eq!(outcome, AttachOutcome::AlreadyAttached);
    assert_eq!(again, attached);

    // Same identity, different repository: conflict, no rewrite.
    assert_eq!(
        attached.with_repository(binding("hodei-boards", "https://github.com/acme/other.git",)),
        Err(RegistryError::RepositoryConflict)
    );
    // Same repository under a different identity: conflict.
    assert_eq!(
        attached.with_repository(binding("boards-copy", "https://github.com/acme/boards.git",)),
        Err(RegistryError::RepositoryUrlConflict)
    );
}

#[test]
fn detach_removes_only_the_named_binding() {
    let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
    let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
    let project = project_with(vec![boards.clone(), home.clone()]);
    let detached = project.without_repository(home.hrn()).expect("detach");
    assert_eq!(detached.repositories(), [boards.clone()].as_slice());
    // Detaching again reports the absence instead of succeeding silently.
    assert_eq!(
        detached.without_repository(home.hrn()),
        Err(RegistryError::RepositoryNotFound)
    );
    let foreign_binding = RepositoryBinding::new(
        "hodei",
        "global",
        "other",
        "x",
        CanonicalLocation::new("https://github.com/acme/x.git").expect("url"),
    )
    .expect("foreign");
    assert_eq!(
        project.without_repository(foreign_binding.hrn()),
        Err(RegistryError::AccountMismatch)
    );
}

#[test]
fn clone_plan_never_overwrites_foreign_trees() {
    assert_eq!(plan_clone(TargetState::Absent), CloneAction::CloneFresh);
    assert_eq!(
        plan_clone(TargetState::EmptyDirectory),
        CloneAction::CloneFresh
    );
    assert_eq!(
        plan_clone(TargetState::MatchingClone),
        CloneAction::AlreadyPresent
    );
    assert_eq!(
        plan_clone(TargetState::PartialMatchingClone),
        CloneAction::ResumeInPlace
    );
    assert_eq!(
        plan_clone(TargetState::ForeignNonEmpty),
        CloneAction::RefuseNonEmpty
    );
}

#[test]
fn two_matching_remotes_never_pick_an_implicit_destination() {
    let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
    let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
    let registered = vec![boards.clone(), home.clone()];

    // Two remotes that coincide with each other (two spellings of
    // the same repository) converge on the single binding.
    let coinciding = preview_discoveries(
        &registered,
        &[ObservedCheckout::new(
            "/work/mixed",
            vec![
                "git@github.com:acme/boards.git".to_string(),
                "https://github.com/acme/boards".to_string(),
            ],
            None,
        )],
    );
    assert_eq!(
        coinciding.entries[0].classification,
        PreviewClassification::AlreadyPresent {
            binding_hrn: boards.hrn().clone(),
        }
    );

    // Two remotes matching two different bindings: the preview
    // names both competing bindings instead of silently keeping
    // the first match, whatever the remote order is.
    for remotes in [
        vec![
            "https://github.com/acme/boards.git".to_string(),
            "https://github.com/acme/home.git".to_string(),
        ],
        vec![
            "https://github.com/acme/home.git".to_string(),
            "https://github.com/acme/boards.git".to_string(),
        ],
    ] {
        let preview = preview_discoveries(
            &registered,
            &[ObservedCheckout::new("/work/mixed", remotes, None)],
        );
        assert_eq!(preview.already_present().count(), 0);
        assert!(preview.has_ambiguity());
        assert_eq!(
            preview.entries[0].classification,
            PreviewClassification::Ambiguous {
                binding_hrns: vec![boards.hrn().clone(), home.hrn().clone()],
                locals: vec!["/work/mixed".to_string()],
            }
        );
    }

    // The clone plan derived afterwards still refuses to
    // overwrite a foreign tree at the target.
    assert_eq!(
        plan_clone(TargetState::ForeignNonEmpty),
        CloneAction::RefuseNonEmpty
    );
}

fn workspace_in(account: &str, path: &str) -> Workspace {
    Workspace::new("hodei", "global", account, path, "Workspace").expect("workspace")
}

fn project_in_workspace(account: &str, path: &str, workspace: &Workspace) -> Project {
    let project = Project::new(
        "hodei",
        "global",
        account,
        path,
        "Project",
        SourceId::new("home-repo-hdb").expect("source id"),
        vec![],
    )
    .expect("project");
    project.with_workspace(workspace).expect("assign workspace")
}

#[test]
fn workspace_identity_lives_in_its_hrn() {
    let workspace = workspace_in("acme", "main");
    assert_eq!(workspace.account(), "acme");
    assert_eq!(workspace.hrn().resource_type(), HRN_WORKSPACE_TYPE);
    assert_eq!(workspace.hrn().service(), "boards");

    // The same path under another account is another workspace.
    let foreign = workspace_in("other", "main");
    assert_ne!(workspace.hrn().canonical(), foreign.hrn().canonical());

    assert_eq!(
        Workspace::new("hodei", "global", "acme", "main", "  "),
        Err(RegistryError::InvalidIdentifier("workspace name"))
    );
}

#[test]
fn project_without_group_or_repository_reopens_with_same_identity() {
    // AC1: no group, no repository; reopening keeps the identity.
    let project = project_with(vec![]);
    let reopened: Project =
        serde_json::from_str(&serde_json::to_string(&project).expect("serialize")).expect("reopen");
    assert_eq!(reopened, project);
    assert_eq!(reopened.hrn().canonical(), project.hrn().canonical());
    assert_eq!(reopened.workspace_hrn(), None);

    // Assigned to a workspace, the identity still survives the trip.
    let workspace = workspace_in("acme", "main");
    let assigned = project_with(vec![])
        .with_workspace(&workspace)
        .expect("assign");
    let reopened: Project =
        serde_json::from_str(&serde_json::to_string(&assigned).expect("serialize"))
            .expect("reopen");
    assert_eq!(reopened, assigned);
    assert_eq!(reopened.workspace_hrn(), Some(workspace.hrn()));
}

#[test]
fn project_in_two_groups_appears_once_and_group_removal_keeps_the_project() {
    // AC2: overlapping membership never duplicates the project, and
    // dropping one group leaves the project (and with it its owning
    // source and recorded bindings) untouched.
    let workspace = workspace_in("acme", "main");
    let project = project_in_workspace("acme", "HDB", &workspace);
    let group_a = ProjectGroup::new(
        "hodei",
        "global",
        "acme",
        "pipelinek",
        "PipelineK",
        workspace.hrn().clone(),
        vec![],
    )
    .expect("group a");
    let group_b = ProjectGroup::new(
        "hodei",
        "global",
        "acme",
        "core-and-fabric",
        "Core and Fabric",
        workspace.hrn().clone(),
        vec![],
    )
    .expect("group b");

    let (group_a, outcome) = group_a.with_project(&project).expect("attach a");
    assert_eq!(outcome, AttachOutcome::Attached);
    let (group_a_again, outcome) = group_a.with_project(&project).expect("attach again");
    assert_eq!(outcome, AttachOutcome::AlreadyAttached);
    assert_eq!(group_a_again, group_a);
    let (group_b, _) = group_b.with_project(&project).expect("attach b");
    assert!(group_a.contains_project(project.hrn()));
    assert!(group_b.contains_project(project.hrn()));

    let queried = projects_in_groups(&[group_a.clone(), group_b.clone()]).expect("query both");
    assert_eq!(queried, vec![project.hrn().clone()]);

    // Deleting one group removes only its links: the stored project
    // value is unchanged and still lists its owning source.
    let remaining = vec![group_a];
    let queried = projects_in_groups(&remaining).expect("query remaining");
    assert_eq!(queried, vec![project.hrn().clone()]);
    assert_eq!(
        *project.owner_source(),
        SourceId::new("home-repo-hdb").expect("source id")
    );
    let without = group_b.without_project(project.hrn()).expect("unlink");
    assert!(without.members().is_empty());
    assert_eq!(project.repositories().len(), 0);
}

#[test]
fn cross_account_and_cross_workspace_references_are_rejected() {
    // AC3 (rejection half): no reference may cross accounts, and a
    // group only accepts projects of its own workspace.
    let workspace = workspace_in("acme", "main");
    let other_workspace = workspace_in("acme", "other");
    let foreign_workspace = workspace_in("other", "main");
    let project = project_in_workspace("acme", "HDB", &workspace);
    let foreign_project = project_in_workspace("other", "HDB", &foreign_workspace);
    let unassigned = Project::new(
        "hodei",
        "global",
        "acme",
        "HDB",
        "Project",
        SourceId::new("home-repo-hdb").expect("source id"),
        vec![],
    )
    .expect("project");

    assert_eq!(
        ProjectGroup::new(
            "hodei",
            "global",
            "acme",
            "g",
            "G",
            foreign_workspace.hrn().clone(),
            vec![],
        ),
        Err(RegistryError::AccountMismatch)
    );
    assert_eq!(
        ProjectGroup::new(
            "hodei",
            "global",
            "acme",
            "g",
            "G",
            workspace.hrn().clone(),
            vec![foreign_project.hrn().clone()],
        ),
        Err(RegistryError::AccountMismatch)
    );
    // A repository HRN is not a project: groups never nest either.
    let repository_hrn = binding("boards", "https://github.com/acme/boards.git")
        .hrn()
        .clone();
    assert_eq!(
        ProjectGroup::new(
            "hodei",
            "global",
            "acme",
            "g",
            "G",
            workspace.hrn().clone(),
            vec![repository_hrn],
        ),
        Err(RegistryError::InvalidIdentifier("group member"))
    );
    assert_eq!(
        ProjectGroup::new(
            "hodei",
            "global",
            "acme",
            "g",
            "G",
            workspace.hrn().clone(),
            vec![project.hrn().clone(), project.hrn().clone()],
        ),
        Err(RegistryError::DuplicateGroupMember)
    );

    let group = ProjectGroup::new(
        "hodei",
        "global",
        "acme",
        "g",
        "G",
        workspace.hrn().clone(),
        vec![],
    )
    .expect("group");
    assert_eq!(
        group.with_project(&foreign_project),
        Err(RegistryError::AccountMismatch)
    );
    let misplaced = unassigned
        .with_workspace(&other_workspace)
        .expect("assign other workspace");
    assert_eq!(
        group.with_project(&misplaced),
        Err(RegistryError::WorkspaceMismatch)
    );
    assert_eq!(
        group.with_project(&unassigned),
        Err(RegistryError::WorkspaceMismatch)
    );
    assert_eq!(
        unassigned.with_workspace(&foreign_workspace),
        Err(RegistryError::AccountMismatch)
    );
    assert_eq!(
        group.without_project(foreign_project.hrn()),
        Err(RegistryError::AccountMismatch)
    );
    assert_eq!(
        group.without_project(project.hrn()),
        Err(RegistryError::GroupMemberNotFound)
    );

    let foreign_group = ProjectGroup::new(
        "hodei",
        "global",
        "other",
        "g",
        "G",
        foreign_workspace.hrn().clone(),
        vec![],
    )
    .expect("foreign group");
    assert_eq!(
        projects_in_groups(&[group, foreign_group]),
        Err(RegistryError::AccountMismatch)
    );
}

#[test]
fn legacy_project_record_still_reads_without_workspace() {
    // AC3 (compatibility half): the pre-workspace record shape (no
    // `workspace_hrn` key) reads back with the same identity.
    let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
    let expected = project_with(vec![boards.clone()]);
    let legacy = format!(
        "{{\"hrn\":\"{}\",\"name\":\"Hodei Boards\",\"owner_source\":\"home-repo-hdb\",\
         \"repositories\":[{{\"hrn\":\"{}\",\"canonical_url\":\"https://github.com/acme/boards.git\"}}]}}",
        expected.hrn().canonical(),
        boards.hrn().canonical()
    );
    let read_back: Project = serde_json::from_str(&legacy).expect("legacy project reads");
    assert_eq!(read_back, expected);
    assert_eq!(read_back.workspace_hrn(), None);
    assert_eq!(read_back.repositories().len(), 1);

    // Re-serializing and reading again is stable (additive key only).
    let again: Project =
        serde_json::from_str(&serde_json::to_string(&read_back).expect("serialize"))
            .expect("reopen");
    assert_eq!(again, expected);
}

#[test]
fn workspace_and_group_records_round_trip_and_reject_tampering() {
    let workspace = workspace_in("acme", "main");
    let read_back: Workspace =
        serde_json::from_str(&serde_json::to_string(&workspace).expect("serialize"))
            .expect("reopen");
    assert_eq!(read_back, workspace);

    let project = project_in_workspace("acme", "HDB", &workspace);
    let (group, _) = ProjectGroup::new(
        "hodei",
        "global",
        "acme",
        "g",
        "G",
        workspace.hrn().clone(),
        vec![],
    )
    .expect("group")
    .with_project(&project)
    .expect("attach");
    let read_back: ProjectGroup =
        serde_json::from_str(&serde_json::to_string(&group).expect("serialize")).expect("reopen");
    assert_eq!(read_back, group);

    // A record whose HRN type was rewritten must not silently
    // change identity on the way back in.
    let tampered = serde_json::to_string(&project)
        .expect("serialize")
        .replace("Project/HDB", "Workspace/HDB");
    assert!(serde_json::from_str::<Project>(&tampered).is_err());
    let tampered_group = serde_json::to_string(&group)
        .expect("serialize")
        .replace("ProjectGroup/g", "Workspace/g");
    assert!(serde_json::from_str::<ProjectGroup>(&tampered_group).is_err());
}

#[test]
fn project_record_with_foreign_workspace_hrn_is_rejected_on_read() {
    // A record pointing at another account's workspace must not
    // read back: deserialization enforces the same account rule
    // as `Project::with_workspace`.
    let workspace = workspace_in("acme", "main");
    let foreign = workspace_in("other", "main");
    let project = project_in_workspace("acme", "HDB", &workspace);
    let serialized = serde_json::to_string(&project).expect("serialize");
    let tampered = serialized.replace(&workspace.hrn().canonical(), &foreign.hrn().canonical());
    assert_ne!(tampered, serialized);
    assert!(serde_json::from_str::<Project>(&tampered).is_err());
}

#[test]
fn workspace_record_with_project_type_hrn_is_rejected_on_read() {
    // A workspace record whose HRN type was rewritten to Project
    // must not silently change identity on the way back in.
    let workspace = workspace_in("acme", "main");
    let serialized = serde_json::to_string(&workspace).expect("serialize");
    let tampered = serialized.replace("Workspace/main", "Project/main");
    assert_ne!(tampered, serialized);
    assert!(serde_json::from_str::<Workspace>(&tampered).is_err());
}

#[test]
fn with_workspace_twice_keeps_the_last_assignment() {
    // Documented reassignment semantics: the last assignment wins.
    let first = workspace_in("acme", "main");
    let second = workspace_in("acme", "other");
    let first_assigned = project_with(vec![])
        .with_workspace(&first)
        .expect("assign first");
    assert_eq!(first_assigned.workspace_hrn(), Some(first.hrn()));
    let reassigned = first_assigned.with_workspace(&second).expect("reassign");
    assert_eq!(reassigned.workspace_hrn(), Some(second.hrn()));
}

#[test]
fn repository_subdirectory_rejects_root_escapes() {
    assert!(RepositorySubdirectory::new("apps/alpha").is_ok());
    assert!(RepositorySubdirectory::new("packages/core").is_ok());
    for bad in [
        "",
        "/etc/passwd",
        "../escape",
        "apps/../../escape",
        "apps/./alpha",
        "apps//alpha",
        "apps/alpha/",
        "C:/windows",
        "apps\\alpha",
        "apps/alpha\u{0}",
    ] {
        assert!(
            matches!(
                RepositorySubdirectory::new(bad),
                Err(RegistryError::InvalidPath)
            ),
            "{bad:?} must be refused as a root escape"
        );
    }
}

#[test]
fn portable_binding_keeps_subdirectory_and_legacy_record_reads() {
    let subdirectory = RepositorySubdirectory::new("apps/alpha").expect("subdirectory");
    let binding = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "mono-alpha",
        CanonicalLocation::new("https://host.invalid/mono.git").expect("url"),
    )
    .expect("binding")
    .with_subdirectory(Some(subdirectory.clone()));
    assert_eq!(binding.subdirectory(), Some(&subdirectory));
    let serialized = serde_json::to_string(&binding).expect("serialize");
    assert!(
        serialized.contains("\"subdirectory\":\"apps/alpha\""),
        "{serialized}"
    );
    let reopened: RepositoryBinding = serde_json::from_str(&serialized).expect("reopen");
    assert_eq!(reopened, binding);

    // Legacy record shape without subdirectory reads at the repository root.
    let legacy = serde_json::to_string(
        &RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "plain",
            CanonicalLocation::new("https://host.invalid/plain.git").expect("url"),
        )
        .expect("binding"),
    )
    .expect("serialize");
    assert!(!legacy.contains("subdirectory"), "{legacy}");
    let reopened: RepositoryBinding = serde_json::from_str(&legacy).expect("reopen legacy");
    assert_eq!(reopened.subdirectory(), None);
}

#[test]
fn monorepo_two_projects_and_two_repository_project_resolve_per_machine() {
    let mono = CanonicalLocation::new("https://host.invalid/mono.git").expect("url");
    let alpha = RepositoryBinding::new("hodei", "global", "acme", "mono-alpha", mono.clone())
        .expect("alpha binding")
        .with_subdirectory(Some(
            RepositorySubdirectory::new("apps/alpha").expect("alpha subdir"),
        ));
    let beta = RepositoryBinding::new("hodei", "global", "acme", "mono-beta", mono.clone())
        .expect("beta binding")
        .with_subdirectory(Some(
            RepositorySubdirectory::new("apps/beta").expect("beta subdir"),
        ));
    let alpha_project = Project::new(
        "hodei",
        "global",
        "acme",
        "alpha",
        "Alpha",
        SourceId::new("src-alpha").expect("source"),
        vec![alpha.clone()],
    )
    .expect("alpha project");
    let beta_project = Project::new(
        "hodei",
        "global",
        "acme",
        "beta",
        "Beta",
        SourceId::new("src-beta").expect("source"),
        vec![beta.clone()],
    )
    .expect("beta project");
    let backend = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "backend",
        CanonicalLocation::new("https://host.invalid/backend.git").expect("url"),
    )
    .expect("backend binding");
    let frontend = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "frontend",
        CanonicalLocation::new("https://host.invalid/frontend.git").expect("url"),
    )
    .expect("frontend binding")
    .with_subdirectory(Some(
        RepositorySubdirectory::new("web").expect("frontend subdir"),
    ));
    let fullstack = Project::new(
        "hodei",
        "global",
        "acme",
        "fullstack",
        "Fullstack",
        SourceId::new("src-fullstack").expect("source"),
        vec![backend.clone(), frontend.clone()],
    )
    .expect("fullstack project");
    let code_free = Project::new(
        "hodei",
        "global",
        "acme",
        "notes",
        "Notes",
        SourceId::new("src-notes").expect("source"),
        vec![],
    )
    .expect("code-free project");

    // Machine A: one monorepo clone, two independent project clones.
    let machine_a = vec![
        CheckoutBinding::new(alpha.hrn().clone(), "/machines/a/work/mono").expect("checkout"),
        CheckoutBinding::new(beta.hrn().clone(), "/machines/a/work/mono").expect("checkout"),
        CheckoutBinding::new(backend.hrn().clone(), "/machines/a/repos/backend").expect("checkout"),
        CheckoutBinding::new(frontend.hrn().clone(), "/machines/a/repos/frontend")
            .expect("checkout"),
    ];
    // Machine B: the same portable bindings at completely different roots.
    let machine_b = vec![
        CheckoutBinding::new(alpha.hrn().clone(), "/srv/b/monorepo").expect("checkout"),
        CheckoutBinding::new(beta.hrn().clone(), "/srv/b/monorepo").expect("checkout"),
        CheckoutBinding::new(backend.hrn().clone(), "/home/b/src/be").expect("checkout"),
        CheckoutBinding::new(frontend.hrn().clone(), "/home/b/src/fe").expect("checkout"),
    ];

    let alpha_a = resolve_project_code_roots(&alpha_project, &machine_a).expect("resolve a");
    let alpha_b = resolve_project_code_roots(&alpha_project, &machine_b).expect("resolve b");
    assert_eq!(
        alpha_a.roots()[0].path(),
        std::path::Path::new("/machines/a/work/mono/apps/alpha")
    );
    assert_eq!(
        alpha_b.roots()[0].path(),
        std::path::Path::new("/srv/b/monorepo/apps/alpha")
    );
    assert_ne!(alpha_a.roots()[0].path(), alpha_b.roots()[0].path());
    let beta_a = resolve_project_code_roots(&beta_project, &machine_a).expect("resolve a");
    let beta_b = resolve_project_code_roots(&beta_project, &machine_b).expect("resolve b");
    assert_eq!(
        beta_a.roots()[0].path(),
        std::path::Path::new("/machines/a/work/mono/apps/beta")
    );
    assert_eq!(
        beta_b.roots()[0].path(),
        std::path::Path::new("/srv/b/monorepo/apps/beta")
    );

    let full_a = resolve_project_code_roots(&fullstack, &machine_a).expect("resolve full a");
    let full_b = resolve_project_code_roots(&fullstack, &machine_b).expect("resolve full b");
    assert_eq!(
        full_a.roots()[0].path(),
        std::path::Path::new("/machines/a/repos/backend")
    );
    assert_eq!(
        full_a.roots()[1].path(),
        std::path::Path::new("/machines/a/repos/frontend/web")
    );
    assert_eq!(
        full_b.roots()[0].path(),
        std::path::Path::new("/home/b/src/be")
    );
    assert_eq!(
        full_b.roots()[1].path(),
        std::path::Path::new("/home/b/src/fe/web")
    );
    assert!(full_a.is_complete() && full_b.is_complete());

    // A project without code resolves complete with no roots.
    let free = resolve_project_code_roots(&code_free, &machine_a).expect("resolve free");
    assert!(free.roots().is_empty());
    assert!(free.unbound().is_empty());
    assert!(free.is_complete());

    // A binding with no local checkout is reported unbound, never guessed.
    let partial =
        resolve_project_code_roots(&fullstack, &machine_a[2..3]).expect("resolve partial");
    assert_eq!(partial.roots().len(), 1);
    assert_eq!(partial.unbound(), &[frontend.hrn().clone()]);
    assert!(!partial.is_complete());
}

#[test]
fn checkout_binding_rejects_bad_roots_and_resolves_only_its_binding() {
    let binding = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "repo",
        CanonicalLocation::new("https://host.invalid/repo.git").expect("url"),
    )
    .expect("binding");
    for bad in ["relative/path", "/with/../escape", ""] {
        assert!(
            matches!(
                CheckoutBinding::new(binding.hrn().clone(), bad),
                Err(RegistryError::InvalidPath)
            ),
            "{bad:?} must be rejected"
        );
    }
    let checkout = CheckoutBinding::new(binding.hrn().clone(), "/work/repo").expect("checkout");
    assert_eq!(
        checkout.resolve_binding(&binding).expect("resolve"),
        std::path::Path::new("/work/repo")
    );
    let other = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "other",
        CanonicalLocation::new("https://host.invalid/other.git").expect("url"),
    )
    .expect("other");
    assert!(matches!(
        checkout.resolve_binding(&other),
        Err(RegistryError::BindingMismatch)
    ));
}

#[test]
fn export_redacts_url_credentials_and_never_serializes_local_paths() {
    let binding = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "secret",
        CanonicalLocation::new("https://user:s3cret@host.invalid/repo.git").expect("url"),
    )
    .expect("binding");
    assert_eq!(
        binding.canonical_url().redacted(),
        "https://<redacted>@host.invalid/repo.git"
    );
    let project = Project::new(
        "hodei",
        "global",
        "acme",
        "P",
        "Project",
        SourceId::new("src").expect("source"),
        vec![binding.clone()],
    )
    .expect("project");
    let serialized = serde_json::to_string(&project).expect("serialize");
    assert!(
        !serialized.contains("s3cret"),
        "secret leaked: {serialized}"
    );
    assert!(
        !serialized.contains("user:"),
        "userinfo leaked: {serialized}"
    );
    assert!(
        serialized.contains("<redacted>@host.invalid"),
        "{serialized}"
    );

    let checkout =
        CheckoutBinding::new(binding.hrn().clone(), "/machines/a/private").expect("checkout");
    let checkout_debug = format!("{checkout:?}");
    assert!(
        !checkout_debug.contains("/machines/a/private"),
        "local path leaked in Debug: {checkout_debug}"
    );
    assert!(
        !checkout_debug.contains("machines/a"),
        "local path leaked in Debug: {checkout_debug}"
    );
}

#[test]
fn debug_output_redacts_credentials_and_local_paths() {
    // Debug lands in logs and error reports: no derived/manual Debug
    // of the portable or local binding types may print the password,
    // the userinfo, or an absolute local checkout path.
    let private_root = "/machines/a/private-clone";
    let location =
        CanonicalLocation::new("https://user:s3cret@host.invalid/repo.git").expect("url");
    let location_debug = format!("{location:?}");
    assert!(!location_debug.contains("s3cret"), "{location_debug}");
    assert!(!location_debug.contains("user:"), "{location_debug}");
    assert!(
        location_debug.contains("<redacted>@host.invalid"),
        "{location_debug}"
    );

    let binding = RepositoryBinding::new("hodei", "global", "acme", "repo", location)
        .expect("binding")
        .with_subdirectory(Some(
            RepositorySubdirectory::new("apps/api").expect("subdir"),
        ));
    let binding_debug = format!("{binding:?}");
    assert!(!binding_debug.contains("s3cret"), "{binding_debug}");
    assert!(!binding_debug.contains("user:"), "{binding_debug}");
    assert!(
        binding_debug.contains("<redacted>@host.invalid"),
        "{binding_debug}"
    );
    assert!(binding_debug.contains("apps/api"), "{binding_debug}");

    let checkout = CheckoutBinding::new(binding.hrn().clone(), private_root).expect("checkout");
    let checkout_debug = format!("{checkout:?}");
    assert!(!checkout_debug.contains("s3cret"), "{checkout_debug}");
    assert!(!checkout_debug.contains(private_root), "{checkout_debug}");
    assert!(!checkout_debug.contains("machines/a"), "{checkout_debug}");

    let project = Project::new(
        "hodei",
        "global",
        "acme",
        "P",
        "Project",
        SourceId::new("src").expect("source"),
        vec![binding],
    )
    .expect("project");
    let resolution = resolve_project_code_roots(&project, &[checkout]).expect("resolve locally");
    let root_debug = format!("{:?}", resolution.roots()[0]);
    assert!(!root_debug.contains("s3cret"), "{root_debug}");
    assert!(!root_debug.contains(private_root), "{root_debug}");
    assert!(!root_debug.contains("machines/a"), "{root_debug}");
    let resolution_debug = format!("{resolution:?}");
    assert!(
        !resolution_debug.contains(private_root),
        "{resolution_debug}"
    );
    assert!(!resolution_debug.contains("s3cret"), "{resolution_debug}");
}

#[test]
fn scheme_less_credential_userinfo_is_rejected_at_construction() {
    // Without `://` the redactor cannot see an authority, so a
    // credential-bearing scheme-less value is refused instead of
    // being exported (and rehydrated) verbatim.
    assert!(matches!(
        CanonicalLocation::new("user:s3cret@host.invalid/repo.git"),
        Err(RegistryError::InvalidLocation)
    ));
    assert!(matches!(
        CanonicalLocation::new("<redacted>@host.invalid/repo.git"),
        Err(RegistryError::InvalidLocation)
    ));
    assert!(
        serde_json::from_str::<CanonicalLocation>("\"user:s3cret@host.invalid/repo.git\"").is_err(),
        "a scheme-less credential URL must not rehydrate"
    );
    // Scp-like syntax has its colon after the host, not in userinfo:
    // it carries no password and stays accepted, unchanged.
    let scp = CanonicalLocation::new("git@host.invalid:org/repo.git").expect("scp-like");
    assert_eq!(scp.as_str(), "git@host.invalid:org/repo.git");
    assert_eq!(scp.redacted(), "git@host.invalid:org/repo.git");
    let email_like = CanonicalLocation::new("user@host.invalid").expect("no password");
    assert_eq!(email_like.as_str(), "user@host.invalid");
}

#[test]
fn redacted_userinfo_placeholder_is_not_accepted_as_real_userinfo() {
    // A redacted export must not be rehydratable into a binding whose
    // username is the literal placeholder.
    assert!(matches!(
        CanonicalLocation::new("https://<redacted>@host.invalid/repo.git"),
        Err(RegistryError::InvalidLocation)
    ));
    let binding = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "secret",
        CanonicalLocation::new("https://user:s3cret@host.invalid/repo.git").expect("url"),
    )
    .expect("binding");
    let exported = serde_json::to_string(&binding).expect("serialize");
    assert!(exported.contains("<redacted>@"), "{exported}");
    assert!(
        serde_json::from_str::<RepositoryBinding>(&exported).is_err(),
        "a redacted export must not rehydrate into a binding: {exported}"
    );
}
