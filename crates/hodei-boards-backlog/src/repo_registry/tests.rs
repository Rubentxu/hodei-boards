use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::*;
use crate::project::parse_board_association;
use crate::workspace::BoardsDirs;
use hodei_boards_core::{
    AttachOutcome, CanonicalLocation, CloneAction, PreviewClassification, RegistryError,
    RepositoryBinding,
};
use hodei_hrn::Hrn;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-repo-registry-{}-{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn source_repo(parent: &Path, name: &str, content: &str) -> PathBuf {
    let dir = parent.join(name);
    fs::create_dir_all(&dir).expect("source dir");
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.email", "test@example.invalid"]);
    git(&dir, &["config", "user.name", "Registry Test"]);
    fs::write(dir.join("README.md"), content).expect("seed readme");
    git(&dir, &["add", "README.md"]);
    git(&dir, &["commit", "-q", "-m", "test: seed"]);
    dir
}

fn binding(segment: &str, source: &Path) -> RepositoryBinding {
    RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        segment,
        CanonicalLocation::new(format!("file://{}", source.display())).expect("url"),
    )
    .expect("binding")
}

fn test_dirs(root: &Path) -> BoardsDirs {
    BoardsDirs {
        config_home: Some(root.join("config")),
        data_home: Some(root.join("data")),
        state_home: Some(root.join("state")),
        cache_home: Some(root.join("cache")),
        runtime_dir: None,
    }
}

fn project_hrn() -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB").expect("project hrn")
}

#[test]
fn discover_preview_attach_idempotent_and_shared_scope() {
    let base = scratch("discover");
    let sources = base.join("sources");
    let work = base.join("work");
    fs::create_dir_all(&sources).expect("sources");
    fs::create_dir_all(&work).expect("work");
    let src_a = source_repo(&sources, "boards-src", "boards\n");
    let src_b = source_repo(&sources, "home-src", "home\n");
    git(
        &base,
        &[
            "clone",
            "-q",
            &format!("file://{}", src_a.display()),
            &work.join("alpha").display().to_string(),
        ],
    );
    git(
        &base,
        &[
            "clone",
            "-q",
            &format!("file://{}", src_a.display()),
            &work.join("alpha-copy").display().to_string(),
        ],
    );
    git(
        &base,
        &[
            "clone",
            "-q",
            &format!("file://{}", src_b.display()),
            &work.join("beta").display().to_string(),
        ],
    );
    fs::create_dir_all(work.join("plain")).expect("plain dir");

    let boards = binding("hodei-boards", &src_a);
    let home = binding("hodei-boards-home", &src_b);
    let preview = discover_preview(
        &work,
        DEFAULT_DISCOVER_DEPTH,
        &[boards.clone(), home.clone()],
    )
    .expect("preview");
    assert_eq!(preview.entries.len(), 3, "plain dir is not a checkout");
    let by_path: std::collections::BTreeMap<String, PreviewClassification> = preview
        .entries
        .iter()
        .map(|entry| (entry.path.clone(), entry.classification.clone()))
        .collect();
    let alpha = work.join("alpha").display().to_string();
    let alpha_copy = work.join("alpha-copy").display().to_string();
    let beta = work.join("beta").display().to_string();
    assert!(matches!(
        by_path.get(&alpha),
        Some(PreviewClassification::Ambiguous { .. })
    ));
    assert!(matches!(
        by_path.get(&alpha_copy),
        Some(PreviewClassification::Ambiguous { .. })
    ));
    assert!(matches!(
        by_path.get(&beta),
        Some(PreviewClassification::AlreadyPresent { .. })
    ));
    let observed = discover_repositories(&work, DEFAULT_DISCOVER_DEPTH).expect("observed");
    assert!(observed.iter().all(|entry| entry.common_dir.is_some()));

    // Both checkouts carry the same committed scope: one project,
    // one source of work, reached from either repository.
    let board_text =
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\nsource = \"home-repo-hdb\"\n";
    for checkout in ["alpha", "beta"] {
        fs::write(work.join(checkout).join(".board"), board_text).expect("write .board");
        let parsed = parse_board_association(
            &fs::read_to_string(work.join(checkout).join(".board")).expect("read .board"),
            &work.join(checkout).join(".board"),
        )
        .expect("parse .board");
        assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
        assert_eq!(parsed.tenant.as_deref(), Some("acme"));
        assert_eq!(parsed.project.as_deref(), Some("boards"));
        assert_eq!(parsed.source.as_deref(), Some("home-repo-hdb"));
    }

    let dirs = test_dirs(&base);
    let project = project_hrn();
    assert_eq!(
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &boards,
            Some(&work.join("alpha"))
        )
        .expect("attach boards"),
        AttachOutcome::Attached
    );
    assert_eq!(
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &boards,
            Some(&work.join("alpha"))
        )
        .expect("attach boards again"),
        AttachOutcome::AlreadyAttached
    );
    assert_eq!(
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &home,
            Some(&work.join("beta"))
        )
        .expect("attach home"),
        AttachOutcome::Attached
    );
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload registry");
    assert_eq!(
        loaded.records().len(),
        2,
        "repeat attach must not duplicate"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn selective_clone_partial_resume_and_detach_preserves() {
    let base = scratch("clone");
    let sources = base.join("sources");
    let parent = base.join("parent");
    fs::create_dir_all(&sources).expect("sources");
    fs::create_dir_all(&parent).expect("parent");
    let src_a = source_repo(&sources, "boards-src", "boards\n");
    let src_b = source_repo(&sources, "home-src", "home\n");
    let boards = binding("hodei-boards", &src_a);
    let home = binding("hodei-boards-home", &src_b);

    // Cloning one requested repository downloads only that one:
    // the sibling binding is not cloned and no Home tree appears.
    let target = parent.join("boards");
    let outcome = clone_repository(&boards, &target).expect("clone boards");
    assert_eq!(outcome.action, CloneAction::CloneFresh);
    assert_eq!(
        fs::read_to_string(target.join("README.md")).expect("cloned readme"),
        "boards\n"
    );
    assert!(
        !parent.join("home").exists(),
        "sibling repo must not be cloned"
    );
    assert!(
        !parent.join("hodei-boards-home").exists(),
        "no Home structure must be generated"
    );
    assert_eq!(
        clone_repository(&boards, &target)
            .expect("clone again")
            .action,
        CloneAction::AlreadyPresent
    );

    // A failed clone leaves no target and no staging behind, so
    // the same call can simply be retried with a fixed remote.
    let broken = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "broken",
        CanonicalLocation::new("file:///nonexistent-hdb71/repo.git").expect("url"),
    )
    .expect("broken binding");
    let retry_target = parent.join("retry");
    let failure = clone_repository(&broken, &retry_target).expect_err("broken clone fails");
    assert!(matches!(failure, RepoRegistryError::CloneFailed { .. }));
    assert!(!retry_target.exists(), "failed clone must leave no target");
    let leftovers: Vec<String> = fs::read_dir(&parent)
        .expect("parent entries")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("hodei-clone"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging must be cleaned: {leftovers:?}"
    );
    assert_eq!(
        clone_repository(&boards, &retry_target)
            .expect("retry succeeds")
            .action,
        CloneAction::CloneFresh
    );

    // A foreign non-empty tree is refused and preserved verbatim.
    let foreign = parent.join("foreign");
    fs::create_dir_all(&foreign).expect("foreign dir");
    fs::write(foreign.join("keep.txt"), "mine\n").expect("seed keep");
    let refusal = clone_repository(&boards, &foreign).expect_err("foreign target refused");
    assert!(matches!(refusal, RepoRegistryError::RefusedNonEmpty { .. }));
    assert_eq!(
        fs::read_to_string(foreign.join("keep.txt")).expect("keep preserved"),
        "mine\n"
    );

    // An interrupted (--no-checkout) matching clone resumes in
    // place, while local work on top of a partial stops the resume.
    let partial = parent.join("partial");
    git(
        &base,
        &[
            "clone",
            "-q",
            "--no-checkout",
            &format!("file://{}", src_a.display()),
            &partial.display().to_string(),
        ],
    );
    assert!(!partial.join("README.md").exists());
    let resumed = clone_repository(&boards, &partial).expect("resume partial");
    assert_eq!(resumed.action, CloneAction::ResumeInPlace);
    assert_eq!(
        fs::read_to_string(partial.join("README.md")).expect("resumed readme"),
        "boards\n"
    );
    let dirty = parent.join("dirty");
    git(
        &base,
        &[
            "clone",
            "-q",
            "--no-checkout",
            &format!("file://{}", src_a.display()),
            &dirty.display().to_string(),
        ],
    );
    fs::write(dirty.join("README.md"), "mine\n").expect("seed local readme");
    let dirty_refusal = clone_repository(&boards, &dirty).expect_err("dirty partial refused");
    assert!(matches!(
        dirty_refusal,
        RepoRegistryError::RefusedNonEmpty { .. }
    ));
    assert_eq!(
        fs::read_to_string(dirty.join("README.md")).expect("local readme preserved"),
        "mine\n"
    );

    // Detaching removes only the registry record: the clone, its
    // Git data and its files stay exactly as they were.
    let dirs = test_dirs(&base);
    let project = project_hrn();
    attach_repository(
        &dirs,
        "hodei.example",
        "acme",
        &project,
        &boards,
        Some(&target),
    )
    .expect("attach for detach");
    attach_repository(&dirs, "hodei.example", "acme", &project, &home, None)
        .expect("attach sibling");
    let removed = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
        .expect("detach boards");
    assert_eq!(
        removed.local_path.as_deref(),
        Some(target.to_str().expect("utf8 path"))
    );
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload registry");
    assert_eq!(loaded.records().len(), 1, "only the sibling record remains");
    assert_eq!(
        fs::read_to_string(target.join("README.md")).expect("clone preserved"),
        "boards\n"
    );
    assert!(target.join(".git").exists(), "Git data must be preserved");
    let again = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
        .expect_err("second detach reports absence");
    assert_eq!(
        again,
        RepoRegistryError::Core(RegistryError::RepositoryNotFound)
    );
    let _ = fs::remove_dir_all(&base);
}

fn url_binding(segment: &str, url: &str) -> RepositoryBinding {
    RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        segment,
        CanonicalLocation::new(url).expect("url"),
    )
    .expect("binding")
}

#[test]
fn attach_rejects_password_userinfo_without_touching_the_file() {
    let base = scratch("userinfo-attach");
    let dirs = test_dirs(&base);
    let project = project_hrn();
    let file_path = dirs
        .repositories_path("hodei.example", "acme")
        .expect("registry path");
    let secret = url_binding("secret-repo", "https://user:s3cret@host.invalid/x.git");

    // Same rejection as the clone path, at attach time: no record
    // is written and the secret never appears in the error.
    let error = attach_repository(&dirs, "hodei.example", "acme", &project, &secret, None)
        .expect_err("password userinfo must be rejected at attach");
    assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
    assert!(
        !error.to_string().contains("s3cret"),
        "error must not echo the secret: {error}"
    );
    assert!(!file_path.exists(), "rejected attach must write nothing");

    // With an existing registry, a rejected attach leaves the
    // file byte for byte intact.
    let clean = url_binding("clean-repo", "https://host.invalid/clean.git");
    assert_eq!(
        attach_repository(&dirs, "hodei.example", "acme", &project, &clean, None)
            .expect("clean attach"),
        AttachOutcome::Attached
    );
    let before = fs::read_to_string(&file_path).expect("registry content");
    let error = attach_repository(&dirs, "hodei.example", "acme", &project, &secret, None)
        .expect_err("password userinfo must stay rejected");
    assert!(!error.to_string().contains("s3cret"), "{error}");
    assert_eq!(
        fs::read_to_string(&file_path).expect("registry content after rejection"),
        before,
        "rejected attach must leave the file intact"
    );

    // Existing policy for user-only userinfo (no password): it is
    // an identity, not a secret, and stays accepted — on attach
    // exactly as on clone.
    let user_only = url_binding("user-repo", "https://user@host.invalid/y.git");
    assert_eq!(
        attach_repository(&dirs, "hodei.example", "acme", &project, &user_only, None)
            .expect("user-only userinfo attach"),
        AttachOutcome::Attached
    );
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload");
    assert_eq!(loaded.records().len(), 2);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn load_rejects_persisted_password_userinfo_without_echoing_it() {
    let base = scratch("userinfo-load");
    let dirs = test_dirs(&base);
    let file_path = dirs
        .repositories_path("hodei.example", "acme")
        .expect("registry path");
    fs::create_dir_all(file_path.parent().expect("tenant dir")).expect("tenant dir");
    fs::write(
        &file_path,
        "version = 1\nrepository = \"hrn:hodei:boards:global:acme:Project/HDB|hrn:hodei:boards:global:acme:Repository/x|https://user:s3cret@host.invalid/x.git|\"\n",
    )
    .expect("poisoned registry");

    let error = load_repositories(&dirs, "hodei.example", "acme")
        .expect_err("persisted password userinfo must be rejected at load");
    assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
    assert!(
        !error.to_string().contains("s3cret"),
        "error must not echo the secret: {error}"
    );
    assert!(
        error.to_string().contains(&file_path.display().to_string()),
        "error must name its origin: {error}"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn partial_clone_without_registry_and_detach_preserving_data() {
    let base = scratch("partial-detach");
    let sources = base.join("sources");
    let parent = base.join("parent");
    fs::create_dir_all(&sources).expect("sources");
    fs::create_dir_all(&parent).expect("parent");
    let src_a = source_repo(&sources, "boards-src", "boards\n");
    let boards = binding("hodei-boards", &src_a);
    let dirs = test_dirs(&base);
    let project = project_hrn();

    // A matching clone left halfway (--no-checkout) is not
    // registered halfway either: the registry stays empty.
    let partial = parent.join("partial");
    git(
        &base,
        &[
            "clone",
            "-q",
            "--no-checkout",
            &format!("file://{}", src_a.display()),
            &partial.display().to_string(),
        ],
    );
    assert!(!partial.join("README.md").exists());
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("registry after partial");
    assert!(
        loaded.records().is_empty(),
        "a half clone must leave no half registry"
    );

    // A failed fresh clone also registers nothing and leaves no
    // target or staging behind.
    let broken = RepositoryBinding::new(
        "hodei",
        "global",
        "acme",
        "broken",
        CanonicalLocation::new("file:///nonexistent-hdb190/repo.git").expect("url"),
    )
    .expect("broken binding");
    let retry_target = parent.join("retry");
    let failure = clone_repository(&broken, &retry_target).expect_err("broken clone fails");
    assert!(matches!(failure, RepoRegistryError::CloneFailed { .. }));
    assert!(!retry_target.exists(), "failed clone must leave no target");
    let leftovers: Vec<String> = fs::read_dir(&parent)
        .expect("parent entries")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("hodei-clone"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging must be cleaned: {leftovers:?}"
    );
    let loaded =
        load_repositories(&dirs, "hodei.example", "acme").expect("registry after failed clone");
    assert!(
        loaded.records().is_empty(),
        "a failed clone must leave no registry record"
    );

    // The half clone is still discoverable by stable identity,
    // attaches cleanly, and only then completes in place; the
    // clone step itself creates no second record.
    let preview = discover_preview(
        &parent,
        DEFAULT_DISCOVER_DEPTH,
        std::slice::from_ref(&boards),
    )
    .expect("preview partial");
    assert_eq!(preview.entries.len(), 1);
    assert_eq!(
        preview.entries[0].classification,
        PreviewClassification::AlreadyPresent {
            binding_hrn: boards.hrn().clone(),
        }
    );
    assert_eq!(
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &boards,
            Some(&partial),
        )
        .expect("attach partial"),
        AttachOutcome::Attached
    );
    let resumed = clone_repository(&boards, &partial).expect("resume partial");
    assert_eq!(resumed.action, CloneAction::ResumeInPlace);
    assert_eq!(
        fs::read_to_string(partial.join("README.md")).expect("resumed readme"),
        "boards\n"
    );
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("registry after resume");
    assert_eq!(loaded.records().len(), 1, "completion must not duplicate");

    // Detaching rewrites only the registry file: the working
    // tree and its Git data survive byte for byte, a second
    // detach reports absence, and the repo attaches cleanly
    // again afterwards.
    let readme_before =
        fs::read_to_string(partial.join("README.md")).expect("readme before detach");
    let head_before =
        fs::read_to_string(partial.join(".git").join("HEAD")).expect("head before detach");
    let removed = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
        .expect("detach boards");
    assert_eq!(
        removed.local_path.as_deref(),
        Some(partial.to_str().expect("utf8 path"))
    );
    let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("registry after detach");
    assert!(loaded.records().is_empty(), "detach removes the record");
    assert_eq!(
        fs::read_to_string(partial.join("README.md")).expect("readme after detach"),
        readme_before,
        "detach must preserve the working tree"
    );
    assert_eq!(
        fs::read_to_string(partial.join(".git").join("HEAD")).expect("head after detach"),
        head_before,
        "detach must preserve Git data"
    );
    let again = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
        .expect_err("second detach reports absence");
    assert_eq!(
        again,
        RepoRegistryError::Core(RegistryError::RepositoryNotFound)
    );
    assert_eq!(
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &boards,
            Some(&partial),
        )
        .expect("reattach after detach"),
        AttachOutcome::Attached
    );

    // A persisted password userinfo is still rejected at load,
    // without echoing the secret.
    let file_path = dirs
        .repositories_path("hodei.example", "acme")
        .expect("registry path");
    fs::write(
        &file_path,
        "version = 1\nrepository = \"hrn:hodei:boards:global:acme:Project/HDB|hrn:hodei:boards:global:acme:Repository/x|https://user:s3cret@host.invalid/x.git|\"\n",
    )
    .expect("poisoned registry");
    let error = load_repositories(&dirs, "hodei.example", "acme")
        .expect_err("persisted password userinfo must be rejected at load");
    assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
    assert!(
        !error.to_string().contains("s3cret"),
        "error must not echo the secret: {error}"
    );
    let _ = fs::remove_dir_all(&base);
}
