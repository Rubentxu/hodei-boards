//! Contract tests for HDB-383: portable repository bindings versus local
//! checkout bindings, monorepo and multi-repository resolution from
//! different local paths across two machines, root-escape rejection,
//! redacted portable export and non-destructive unbinding.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::repo_registry::{
    attach_repository, detach_repository, load_repositories, RepositoryRecord,
};
use hodei_boards_backlog::workspace::{
    bind_checkout, export_portable_bindings, load_checkout_bindings, render_portable_bindings_json,
    resolve_project_checkouts, resolve_project_root_in_checkout, unbind_checkout, BindingsError,
    BoardsDirs,
};
use hodei_boards_core::{
    CanonicalLocation, CheckoutBinding, Project, RegistryError, RepositoryBinding,
    RepositorySubdirectory, SourceId,
};
use hodei_hrn::Hrn;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("hdb383-bindings-{tag}-{nanos}-{unique}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Separate per-user directories for one simulated machine.
fn machine_dirs(base: &Path) -> BoardsDirs {
    BoardsDirs {
        config_home: Some(base.join("config")),
        data_home: Some(base.join("data")),
        state_home: Some(base.join("state")),
        cache_home: Some(base.join("cache")),
        runtime_dir: None,
    }
}

const INSTANCE: &str = "hodei.example";
const TENANT: &str = "acme";

fn source_id(value: &str) -> SourceId {
    SourceId::new(value).expect("source id")
}

fn url(value: &str) -> CanonicalLocation {
    CanonicalLocation::new(value).expect("url")
}

fn binding(segment: &str, repository_url: &str, subdirectory: Option<&str>) -> RepositoryBinding {
    let binding = RepositoryBinding::new("hodei", "global", TENANT, segment, url(repository_url))
        .expect("binding");
    match subdirectory {
        Some(path) => binding.with_subdirectory(Some(
            RepositorySubdirectory::new(path).expect("subdirectory"),
        )),
        None => binding,
    }
}

fn project(path: &str, name: &str, source: &str, bindings: Vec<RepositoryBinding>) -> Project {
    Project::new(
        "hodei",
        "global",
        TENANT,
        path,
        name,
        source_id(source),
        bindings,
    )
    .expect("project")
}

#[test]
fn ac1_monorepo_two_projects_and_two_repository_project_resolve_on_two_machines() {
    let base = scratch("ac1");
    let machine_a = machine_dirs(&base.join("machine-a"));
    let machine_b = machine_dirs(&base.join("machine-b"));
    let mono_url = "https://git.invalid/org/mono.git";
    let alpha_binding = binding("mono-alpha", mono_url, Some("apps/alpha"));
    let beta_binding = binding("mono-beta", mono_url, Some("apps/beta"));
    let backend_binding = binding("backend", "https://git.invalid/org/backend.git", None);
    let frontend_binding = binding(
        "frontend",
        "https://git.invalid/org/frontend.git",
        Some("web"),
    );
    let alpha_project = project("alpha", "Alpha", "src-alpha", vec![alpha_binding.clone()]);
    let beta_project = project("beta", "Beta", "src-beta", vec![beta_binding.clone()]);
    let fullstack_project = project(
        "fullstack",
        "Fullstack",
        "src-fullstack",
        vec![backend_binding.clone(), frontend_binding.clone()],
    );
    let code_free_project = project("notes", "Notes", "src-notes", vec![]);

    // Machine A checkouts and machine B checkouts live at different paths.
    let roots_a = [
        base.join("machine-a/work/mono"),
        base.join("machine-a/repos/backend"),
        base.join("machine-a/repos/frontend"),
    ];
    let roots_b = [
        base.join("machine-b/srv/monorepo"),
        base.join("machine-b/home/be"),
        base.join("machine-b/home/fe"),
    ];
    for dir in roots_a.iter().chain(roots_b.iter()) {
        fs::create_dir_all(dir).expect("checkout dir");
    }
    bind_checkout(&machine_a, INSTANCE, TENANT, &alpha_binding, &roots_a[0]).expect("bind a alpha");
    bind_checkout(&machine_a, INSTANCE, TENANT, &beta_binding, &roots_a[0]).expect("bind a beta");
    bind_checkout(&machine_a, INSTANCE, TENANT, &backend_binding, &roots_a[1]).expect("bind a be");
    bind_checkout(&machine_a, INSTANCE, TENANT, &frontend_binding, &roots_a[2]).expect("bind a fe");
    bind_checkout(&machine_b, INSTANCE, TENANT, &alpha_binding, &roots_b[0]).expect("bind b alpha");
    bind_checkout(&machine_b, INSTANCE, TENANT, &beta_binding, &roots_b[0]).expect("bind b beta");
    bind_checkout(&machine_b, INSTANCE, TENANT, &backend_binding, &roots_b[1]).expect("bind b be");
    bind_checkout(&machine_b, INSTANCE, TENANT, &frontend_binding, &roots_b[2]).expect("bind b fe");

    // Both machines persisted their local bindings separately.
    assert_eq!(
        load_checkout_bindings(&machine_a, INSTANCE, TENANT)
            .expect("load a")
            .len(),
        4
    );
    assert_eq!(
        load_checkout_bindings(&machine_b, INSTANCE, TENANT)
            .expect("load b")
            .len(),
        4
    );

    let alpha_a = resolve_project_checkouts(&machine_a, INSTANCE, TENANT, &alpha_project)
        .expect("resolve alpha a");
    let alpha_b = resolve_project_checkouts(&machine_b, INSTANCE, TENANT, &alpha_project)
        .expect("resolve alpha b");
    assert_eq!(alpha_a.roots()[0].path(), roots_a[0].join("apps/alpha"));
    assert_eq!(alpha_b.roots()[0].path(), roots_b[0].join("apps/alpha"));
    assert_ne!(
        alpha_a.roots()[0].path(),
        alpha_b.roots()[0].path(),
        "same portable project resolves to different local paths per machine"
    );
    assert!(alpha_a.is_complete() && alpha_b.is_complete());

    let beta_a = resolve_project_checkouts(&machine_a, INSTANCE, TENANT, &beta_project)
        .expect("resolve beta a");
    let beta_b = resolve_project_checkouts(&machine_b, INSTANCE, TENANT, &beta_project)
        .expect("resolve beta b");
    assert_eq!(beta_a.roots()[0].path(), roots_a[0].join("apps/beta"));
    assert_eq!(beta_b.roots()[0].path(), roots_b[0].join("apps/beta"));
    // Two monorepo projects share the clone root but keep their own subdirectory.
    assert_ne!(alpha_a.roots()[0].path(), beta_a.roots()[0].path());

    // One project with two repositories resolves both roots on each machine.
    let full_a = resolve_project_checkouts(&machine_a, INSTANCE, TENANT, &fullstack_project)
        .expect("resolve full a");
    let full_b = resolve_project_checkouts(&machine_b, INSTANCE, TENANT, &fullstack_project)
        .expect("resolve full b");
    assert_eq!(
        full_a
            .roots()
            .iter()
            .map(|root| root.path().to_path_buf())
            .collect::<Vec<_>>(),
        vec![roots_a[1].clone(), roots_a[2].join("web")]
    );
    assert_eq!(
        full_b
            .roots()
            .iter()
            .map(|root| root.path().to_path_buf())
            .collect::<Vec<_>>(),
        vec![roots_b[1].clone(), roots_b[2].join("web")]
    );
    assert_ne!(full_a.roots()[0].path(), full_b.roots()[0].path());
    assert_ne!(full_a.roots()[1].path(), full_b.roots()[1].path());

    // A project without code resolves complete with no roots on any machine.
    let free_a = resolve_project_checkouts(&machine_a, INSTANCE, TENANT, &code_free_project)
        .expect("resolve code-free a");
    let free_b = resolve_project_checkouts(&machine_b, INSTANCE, TENANT, &code_free_project)
        .expect("resolve code-free b");
    assert!(free_a.roots().is_empty() && free_a.is_complete());
    assert!(free_b.roots().is_empty() && free_b.is_complete());

    // Unbound repository binding is reported, never guessed.
    unbind_checkout(&machine_a, INSTANCE, TENANT, frontend_binding.hrn()).expect("unbind fe");
    let partial = resolve_project_checkouts(&machine_a, INSTANCE, TENANT, &fullstack_project)
        .expect("resolve partial");
    assert_eq!(partial.roots().len(), 1);
    assert_eq!(partial.unbound(), &[frontend_binding.hrn().clone()]);
    assert!(!partial.is_complete());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ac2_rejects_root_escapes_and_symlink_escapes() {
    let base = scratch("escapes");
    for bad in ["/absolute", "../up", "apps/../../out", "apps/./x"] {
        assert!(
            matches!(
                RepositorySubdirectory::new(bad),
                Err(RegistryError::InvalidPath)
            ),
            "{bad:?} must be rejected"
        );
    }
    let portable = binding("repo", "https://git.invalid/repo.git", None);
    assert!(matches!(
        CheckoutBinding::new(portable.hrn().clone(), "/tmp/../escape"),
        Err(RegistryError::InvalidPath)
    ));
    assert!(matches!(
        CheckoutBinding::new(portable.hrn().clone(), "relative/path"),
        Err(RegistryError::InvalidPath)
    ));

    let root = base.join("clone");
    let outside = base.join("outside");
    fs::create_dir_all(root.join("apps/inside")).expect("clone");
    fs::create_dir_all(root.join("apps2")).expect("apps2");
    fs::create_dir_all(&outside).expect("outside");
    // Existing external target.
    std::os::unix::fs::symlink(&outside, root.join("linked")).expect("symlink");
    // Dangling direct symlink: the target does not exist yet.
    std::os::unix::fs::symlink(outside.join("not-yet"), root.join("dangling"))
        .expect("dangling symlink");
    // Dangling symlink at the last segment of a composed subdirectory.
    std::os::unix::fs::symlink(outside.join("not-yet2"), root.join("apps2/out"))
        .expect("dangling nested symlink");
    // Dangling symlink as an intermediate segment.
    std::os::unix::fs::symlink(outside.join("missing-dir"), root.join("apps3"))
        .expect("dangling intermediate symlink");
    // Valid internal symlink must stay accepted.
    std::os::unix::fs::symlink(root.join("apps/inside"), root.join("internal"))
        .expect("internal symlink");

    for (path, subdir) in [
        (
            "linked",
            RepositorySubdirectory::new("linked").expect("subdir"),
        ),
        (
            "dangling",
            RepositorySubdirectory::new("dangling").expect("subdir"),
        ),
        (
            "apps2/out",
            RepositorySubdirectory::new("apps2/out").expect("subdir"),
        ),
        (
            "apps3/project",
            RepositorySubdirectory::new("apps3/project").expect("subdir"),
        ),
    ] {
        let error = resolve_project_root_in_checkout(&root, Some(&subdir))
            .expect_err(&format!("{path} symlink escape must be refused"));
        assert!(
            error.contains("escapes") || error.contains("cannot be verified"),
            "{path}: {error}"
        );
    }
    let inside = RepositorySubdirectory::new("apps/inside").expect("subdir");
    assert_eq!(
        resolve_project_root_in_checkout(&root, Some(&inside)).expect("inside root"),
        root.join("apps/inside")
    );
    let internal = RepositorySubdirectory::new("internal").expect("subdir");
    assert_eq!(
        resolve_project_root_in_checkout(&root, Some(&internal)).expect("internal symlink"),
        root.join("internal")
    );
    let internal_nested = RepositorySubdirectory::new("internal/nested").expect("subdir");
    assert_eq!(
        resolve_project_root_in_checkout(&root, Some(&internal_nested))
            .expect("internal symlink nested"),
        root.join("internal/nested")
    );

    // Filesystem resolution through a checkout binding applies the same
    // checks for external, dangling and valid internal symlinks.
    let machine = machine_dirs(&base.join("machine"));
    let outside_binding = RepositoryBinding::new(
        "hodei",
        "global",
        TENANT,
        "linked-binding",
        url("https://git.invalid/linked.git"),
    )
    .expect("binding")
    .with_subdirectory(Some(RepositorySubdirectory::new("linked").expect("subdir")));
    let dangling_binding = RepositoryBinding::new(
        "hodei",
        "global",
        TENANT,
        "dangling-binding",
        url("https://git.invalid/dangling.git"),
    )
    .expect("binding")
    .with_subdirectory(Some(
        RepositorySubdirectory::new("dangling").expect("subdir"),
    ));
    let nested_dangling_binding = RepositoryBinding::new(
        "hodei",
        "global",
        TENANT,
        "nested-dangling-binding",
        url("https://git.invalid/nested-dangling.git"),
    )
    .expect("binding")
    .with_subdirectory(Some(
        RepositorySubdirectory::new("apps2/out").expect("subdir"),
    ));
    bind_checkout(&machine, INSTANCE, TENANT, &outside_binding, &root).expect("bind outside");
    bind_checkout(&machine, INSTANCE, TENANT, &dangling_binding, &root).expect("bind dangling");
    bind_checkout(&machine, INSTANCE, TENANT, &nested_dangling_binding, &root)
        .expect("bind nested dangling");
    for (project_path, source, binding_value) in [
        ("linked-project", "src-linked", outside_binding),
        ("dangling-project", "src-dangling", dangling_binding),
        (
            "nested-dangling-project",
            "src-nested-dangling",
            nested_dangling_binding,
        ),
    ] {
        let project = project(project_path, "Escaping", source, vec![binding_value]);
        let error = resolve_project_checkouts(&machine, INSTANCE, TENANT, &project)
            .expect_err("symlink escape must fail resolution");
        assert!(matches!(error, BindingsError::Invalid(_)), "{error:?}");
    }
    let internal_binding = RepositoryBinding::new(
        "hodei",
        "global",
        TENANT,
        "internal-binding",
        url("https://git.invalid/internal.git"),
    )
    .expect("binding")
    .with_subdirectory(Some(
        RepositorySubdirectory::new("internal").expect("subdir"),
    ));
    bind_checkout(&machine, INSTANCE, TENANT, &internal_binding, &root).expect("bind internal");
    let internal_project = project(
        "internal-project",
        "Internal",
        "src-internal",
        vec![internal_binding],
    );
    let resolved = resolve_project_checkouts(&machine, INSTANCE, TENANT, &internal_project)
        .expect("internal symlink resolves");
    assert_eq!(resolved.roots()[0].path(), root.join("internal"));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn checkout_file_requires_version_escapes_paths_and_rejects_redacted_userinfo() {
    let base = scratch("file-format");
    let machine = machine_dirs(&base.join("machine"));
    let portable = binding("weird", "https://git.invalid/weird.git", Some("apps/x"));
    let weird = base.join(format!(
        "clone {}quoted{} {} slash | pipe",
        char::from(34),
        char::from(34),
        char::from(92)
    ));
    fs::create_dir_all(&weird).expect("weird checkout dir");
    bind_checkout(&machine, INSTANCE, TENANT, &portable, &weird).expect("bind weird path");
    let checkouts_path = machine
        .checkouts_path(INSTANCE, TENANT)
        .expect("checkouts path");
    let raw = fs::read_to_string(&checkouts_path).expect("raw checkouts file");
    let backslash = char::from(92);
    assert!(
        raw.contains(&format!("{backslash}\"")),
        "quote must be escaped: {raw}"
    );
    assert!(
        raw.contains(&format!("{backslash}{backslash}")),
        "backslash must be escaped: {raw}"
    );
    assert!(raw.starts_with("version = 1\n"), "{raw}");
    let loaded = load_checkout_bindings(&machine, INSTANCE, TENANT).expect("reload escaped");
    assert_eq!(
        loaded
            .for_binding(portable.hrn())
            .expect("binding")
            .checkout_root(),
        weird.as_path()
    );
    let project = project(
        "weird-project",
        "Weird",
        "src-weird",
        vec![portable.clone()],
    );
    let resolved = resolve_project_checkouts(&machine, INSTANCE, TENANT, &project)
        .expect("resolve escaped path");
    assert_eq!(resolved.roots()[0].path(), weird.join("apps/x"));

    // A file without the version header is refused fail-closed.
    fs::write(
        &checkouts_path,
        format!("checkout = \"{}\"\n", portable.hrn().canonical()),
    )
    .expect("write version-less file");
    let error = load_checkout_bindings(&machine, INSTANCE, TENANT)
        .expect_err("missing version must be refused");
    assert!(matches!(error, BindingsError::Invalid(_)), "{error:?}");
    // A wrong version is refused too.
    fs::write(&checkouts_path, "version = 2\n").expect("write wrong version");
    assert!(load_checkout_bindings(&machine, INSTANCE, TENANT).is_err());
    // An empty file is not a valid catalog either.
    fs::write(&checkouts_path, "").expect("write empty");
    assert!(load_checkout_bindings(&machine, INSTANCE, TENANT).is_err());

    // A persisted URL carrying the redacted placeholder is not accepted
    // as real userinfo by the repository registry.
    let registry_path = machine
        .repositories_path(INSTANCE, TENANT)
        .expect("repositories path");
    fs::create_dir_all(registry_path.parent().expect("registry dir")).expect("registry dir");
    fs::write(
        &registry_path,
        "version = 1\nrepository = \"project|binding|https://<redacted>@host.invalid/x.git|\"\n",
    )
    .expect("write redacted registry");
    assert!(
        load_repositories(&machine, INSTANCE, TENANT).is_err(),
        "redacted placeholder userinfo must be rejected at load"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ac2_export_redacts_paths_and_credentials_and_unbind_preserves_clone() {
    let base = scratch("export");
    let machine = machine_dirs(&base.join("machine"));
    let clone = base.join("machine/clones/private-repo");
    fs::create_dir_all(clone.join(".git")).expect("clone");
    fs::write(clone.join("README.md"), "clone data\n").expect("clone file");

    let secret_binding = binding(
        "secret-repo",
        "https://user:s3cret@git.invalid/org/private.git",
        Some("services/api"),
    );
    let portable = project(
        "service",
        "Service",
        "src-service",
        vec![secret_binding.clone()],
    );
    let bound =
        bind_checkout(&machine, INSTANCE, TENANT, &secret_binding, &clone).expect("bind checkout");
    assert_eq!(bound.checkout_root(), clone.as_path());

    let export = export_portable_bindings(&[portable.clone()]);
    let rendered = render_portable_bindings_json(&export).expect("render export");
    assert!(
        !rendered.contains(&clone.display().to_string()),
        "local checkout path leaked: {rendered}"
    );
    assert!(!rendered.contains("machine/clones"), "{rendered}");
    assert!(
        !rendered.contains("s3cret"),
        "credential leaked: {rendered}"
    );
    assert!(!rendered.contains("user:"), "userinfo leaked: {rendered}");
    assert!(
        rendered.contains("https://<redacted>@git.invalid/org/private.git"),
        "{rendered}"
    );
    assert!(rendered.contains("services/api"), "{rendered}");
    assert_eq!(export.schema_version, 1);

    // Unbinding rewrites only the local bindings file; the clone and its
    // files stay intact.
    let removed =
        unbind_checkout(&machine, INSTANCE, TENANT, secret_binding.hrn()).expect("unbind checkout");
    assert_eq!(removed.checkout_root(), clone.as_path());
    assert!(clone.is_dir(), "unbind must not delete the clone");
    assert!(clone.join(".git").is_dir());
    assert_eq!(
        fs::read_to_string(clone.join("README.md")).expect("clone file after unbind"),
        "clone data\n"
    );
    assert!(load_checkout_bindings(&machine, INSTANCE, TENANT)
        .expect("reload bindings")
        .is_empty());

    // The repository registry's detach also preserves the checkout tree.
    let project_hrn =
        Hrn::new("hodei", "boards", "global", TENANT, "Project", "service").expect("project hrn");
    let clean = binding(
        "clean-repo",
        "https://git.invalid/org/clean.git",
        Some("apps/x"),
    );
    attach_repository(
        &machine,
        INSTANCE,
        TENANT,
        &project_hrn,
        &clean,
        Some(&clone),
    )
    .expect("attach");
    let loaded = load_repositories(&machine, INSTANCE, TENANT).expect("load repositories");
    let bindings = loaded.bindings_for(&project_hrn).expect("bindings");
    assert_eq!(bindings.len(), 1);
    assert_eq!(
        bindings[0]
            .subdirectory()
            .map(RepositorySubdirectory::as_str),
        Some("apps/x")
    );
    let detached =
        detach_repository(&machine, INSTANCE, TENANT, &project_hrn, clean.hrn()).expect("detach");
    assert_eq!(detached.local_path.as_deref(), clone.to_str());
    assert!(clone.is_dir(), "detach must not delete the clone");
    assert!(clone.join("README.md").is_file());
    assert!(load_repositories(&machine, INSTANCE, TENANT)
        .expect("reload repositories")
        .records()
        .is_empty());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ac2_debug_of_repository_record_hides_local_path_and_credentials() {
    // RepositoryRecord has public fields and lands in logs through
    // Debug: neither the absolute local path nor URL userinfo may
    // appear, in either the `://` or the scheme-less spelling.
    let base = scratch("debug-record");
    let local = base.join("private/clone");
    let record = RepositoryRecord {
        project_hrn: "hrn:hodei:boards:global:acme:Project/service".to_string(),
        binding_hrn: "hrn:hodei:boards:global:acme:Repository/private-repo".to_string(),
        canonical_url: "https://user:s3cret@git.invalid/org/private.git".to_string(),
        local_path: Some(local.display().to_string()),
        subdirectory: Some(RepositorySubdirectory::new("services/api").expect("subdir")),
    };
    let debug = format!("{record:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
    assert!(!debug.contains("user:"), "{debug}");
    assert!(!debug.contains(&local.display().to_string()), "{debug}");
    assert!(!debug.contains("private/clone"), "{debug}");
    assert!(debug.contains("<redacted>@git.invalid"), "{debug}");
    assert!(debug.contains("services/api"), "{debug}");

    let scheme_less = RepositoryRecord {
        canonical_url: "user:s3cret@git.invalid/org/private.git".to_string(),
        ..record.clone()
    };
    let debug = format!("{scheme_less:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
    assert!(!debug.contains("user:"), "{debug}");

    let _ = fs::remove_dir_all(&base);
}
