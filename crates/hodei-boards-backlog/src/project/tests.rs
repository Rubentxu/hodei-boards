use super::*;

#[test]
fn normalizes_and_rejects_backlog_directories() {
    assert_eq!(
        normalize_project_backlog_directory(" .backlog/ "),
        Some(".backlog".to_string())
    );
    assert_eq!(
        normalize_project_backlog_directory("work/board/"),
        Some("work/board".to_string())
    );
    assert_eq!(normalize_project_backlog_directory("../escape"), None);
    assert_eq!(normalize_project_backlog_directory("/abs/path"), None);
    assert_eq!(normalize_project_backlog_directory("."), None);
}

#[test]
fn resolution_prefers_backlog_over_hidden() {
    let base = std::env::temp_dir().join(format!("hb-discovery-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join("backlog/tasks")).unwrap();
    fs::create_dir_all(base.join(".backlog/tasks")).unwrap();
    fs::write(base.join("backlog/config.yml"), "project_name: \"A\"\n").unwrap();
    fs::write(base.join(".backlog/config.yml"), "project_name: \"B\"\n").unwrap();
    let resolution = resolve_backlog_directory(&base);
    assert_eq!(resolution.backlog_dir_name.as_deref(), Some("backlog"));
    assert_eq!(resolution.config_source, Some(ConfigLocation::Folder));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn canonical_repository_url_folds_spellings_of_the_same_remote() {
    let expected = "github.com/org/repo";
    for spelling in [
        "https://github.com/org/repo.git",
        "https://github.com/org/repo/",
        "git@github.com:org/repo.git",
        "ssh://git@github.com/org/repo",
        "ssh://git@github.com:22/org/repo.git",
        "HTTPS://GitHub.COM/org/repo",
    ] {
        assert_eq!(canonical_repository_url(spelling), expected, "{spelling}");
    }
    assert_ne!(
        canonical_repository_url("https://github.com/fork/repo.git"),
        expected
    );
    assert_eq!(
        canonical_repository_url("/srv/repos/org/repo.git"),
        "/srv/repos/org/repo",
    );
}

#[test]
fn board_association_parses_scope_and_rejects_bad_tokens() {
    let path = Path::new(".board");
    let parsed = parse_board_association(
        "# comment\ninstance: hodei.example\ntenant: acme\nproject: boards\nsource: repo-main\nrepository: https://github.com/org/repo.git\nunknown_key: kept-out\n",
        path,
    )
    .expect("parse .board");
    assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
    assert_eq!(parsed.tenant.as_deref(), Some("acme"));
    assert_eq!(parsed.project.as_deref(), Some("boards"));
    assert_eq!(parsed.source.as_deref(), Some("repo-main"));
    assert_eq!(
        parsed.repository.as_deref(),
        Some("https://github.com/org/repo.git")
    );
    let rejected = parse_board_association("tenant: has space\n", path)
        .expect_err("whitespace token must fail");
    assert!(matches!(
        rejected,
        ProjectError::InvalidBoardAssociation { .. }
    ));
}

#[test]
fn board_association_parses_design_toml_form() {
    let path = Path::new(".board");
    let parsed = parse_board_association(
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
        path,
    )
    .expect("parse design form");
    assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
    assert_eq!(parsed.tenant.as_deref(), Some("acme"));
    assert_eq!(parsed.project.as_deref(), Some("boards"));
    assert_eq!(parsed.repository.as_deref(), Some("org/mono"));
}

#[test]
fn board_association_parses_sections_with_colon_separators() {
    // The reviewer's probe variant: sections with `:` separators
    // and a `[repository] name`. The declared identity must land
    // in `repository`, never be silently ignored.
    let path = Path::new(".board");
    let parsed = parse_board_association(
        "[board]\ninstance: hodei.example\ntenant: acme\nproject: boards\n[repository]\nname: org/mono\n",
        path,
    )
    .expect("parse colon sections");
    assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
    assert_eq!(parsed.tenant.as_deref(), Some("acme"));
    assert_eq!(parsed.repository.as_deref(), Some("org/mono"));
    let rejected = parse_board_association("version = 2\n", path)
        .expect_err("unsupported version must fail closed");
    assert!(matches!(
        rejected,
        ProjectError::InvalidBoardAssociation { .. }
    ));
}

#[test]
fn board_association_rejects_credential_keys() {
    let path = Path::new(".board");
    for content in [
        "token = \"s3cr3t\"\n",
        "[board]\ninstance = \"hodei.example\"\npassword = \"s3cr3t\"\n",
        "api_key: s3cr3t\n",
        "client-secret = \"s3cr3t\"\n",
        "bearer_token = \"s3cr3t\"\n",
        "secret_key = \"s3cr3t\"\n",
        "passwd = \"s3cr3t\"\n",
        "[other]\ntoken = \"s3cr3t\"\n",
        "other.secret = \"s3cr3t\"\n",
    ] {
        let rejected =
            parse_board_association(content, path).expect_err("credential keys must fail closed");
        match &rejected {
            ProjectError::InvalidBoardAssociation { message, .. } => {
                assert!(
                    message.contains("system secret store"),
                    "reason must name the credential origin: {message}"
                );
            }
            other => panic!("expected InvalidBoardAssociation, got {other:?}"),
        }
    }
}

#[test]
fn declared_repository_matches_name_against_remotes() {
    let remote = |url: &str| GitRemote {
        name: "origin".to_string(),
        url: url.to_string(),
    };
    // Path identity `org/mono` matches the same repository on any
    // host spelling, and a local path remote ending in org/mono.
    assert!(declared_repository_matches(
        "org/mono",
        &[remote("https://example.invalid/org/mono.git")]
    ));
    assert!(declared_repository_matches(
        "org/mono",
        &[remote("git@example.invalid:org/mono.git")]
    ));
    assert!(declared_repository_matches(
        "org/mono",
        &[remote("/srv/repos/org/mono.git")]
    ));
    // A fork under another owner never matches the path identity.
    assert!(!declared_repository_matches(
        "org/mono",
        &[remote("https://example.invalid/fork/mono.git")]
    ));
    assert!(!declared_repository_matches(
        "org/mono",
        &[remote("https://example.invalid/org/mono-fork.git")]
    ));
    // Full-URL declarations still fold spellings of the same remote.
    assert!(declared_repository_matches(
        "https://example.invalid/org/mono.git",
        &[remote("git@example.invalid:org/mono.git")]
    ));
    // Single-segment names match only by exact equality.
    assert!(!declared_repository_matches(
        "mono",
        &[remote("https://example.invalid/org/mono.git")]
    ));
    // Declared identity with no remotes is a mismatch, not neutral.
    assert!(!declared_repository_matches("org/mono", &[]));
}

#[test]
fn candidates_collect_nested_projects_and_exact_root_selects() {
    let base = std::env::temp_dir().join(format!("hb-candidates-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let outer = base.clone();
    let inner = base.join("pkg/inner");
    let deep = inner.join("deep");
    for root in [&outer, &inner] {
        fs::create_dir_all(root.join("backlog/tasks")).unwrap();
        fs::write(root.join("backlog/config.yml"), "project_name: \"P\"\n").unwrap();
    }
    fs::create_dir_all(&deep).unwrap();
    let candidates = find_project_candidates(&deep);
    assert_eq!(candidates, vec![inner.clone(), outer.clone()]);
    assert_eq!(
        resolve_project_root_for_open(&inner),
        Ok(inner.clone()),
        "the exact root is an explicit selection"
    );
    assert_eq!(resolve_project_root_for_open(&outer), Ok(outer.clone()),);
    let refused = resolve_project_root_for_open(&deep)
        .expect_err("two candidates from a subdir must not be guessed");
    assert!(matches!(refused, ProjectError::AmbiguousCandidates { .. }));
    let explanation = explain_project_resolution(&deep).expect("explain");
    assert!(explanation.ambiguous);
    assert_eq!(explanation.candidates.len(), 2);
    let _ = fs::remove_dir_all(&base);
}
