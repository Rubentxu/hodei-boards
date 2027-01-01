//! Personal-profile composition (HDB-386 / R13): init, read and
//! edit over a managed local project, with no Git repository, no
//! network and no write inside the caller's checkout.
//!
//! The personal profile is the default storage for a single user:
//! the project lives under `BoardsDirs` (`projects/<slug>` in the
//! XDG data home, a [`hodei_boards_store::LocalProject`] holding
//! `project.toml`, `boards.db` and `tasks/*.md`), its identity is
//! registered in the personal catalog (HDB-382) under the implicit
//! personal workspace, and reopening from any directory resolves
//! the selector (catalog HRN, local alias or directory slug)
//! through the catalog-only personal variant of the
//! active-project resolution (HDB-384). Writes pass the
//! `require_writable_personal_project` gate, so a catalogued
//! project whose directory is `Missing` or a session conflict
//! blocks the write before anything is written; reads are never
//! blocked by the gate.
//!
//! Isolation from the legacy Backlog.md profile is by explicit
//! selection only: this module is reached solely through
//! `init --personal` and `task <op> --personal <selector>`. The
//! personal path never opens a `ProjectContext`, never creates a
//! `backlog/` layout, a `.board` file or a configuration inside
//! the managed directory or the caller's checkout. Its journal
//! confirmation is `ServiceManaged`, advanced by Boards itself,
//! and never invokes Git or the network. Explicit personal
//! resolution resolves the selector through the personal catalog
//! only, plus the session-conflict and `Missing` write-gate
//! rules: it does not walk the caller's ancestors, does not run
//! the linked-worktree rung and does not execute the
//! `git rev-parse` probe, so an unknown selector is a typed
//! not-found that never matches a legacy ancestor root by folder
//! name and creates nothing. Beyond the catalog, the only reads
//! are the session binding file and, for a present managed
//! directory, that directory's own local files when deriving
//! the display name; neither invokes Git. Without the explicit
//! selection the legacy profile keeps its exact previous
//! behaviour, including its Git integration when selected.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;

use hodei_boards_backlog::workspace::{
    app_dirs, derive_project_slug, next_free_project_slug, require_writable_personal_project,
    resolve_personal_project, BoardsDirs, LocalCatalog, ReassignmentPolicy, ACTIVE_SESSION_ENV,
};
use hodei_boards_core::{Project, SourceId};
use hodei_boards_store::local_project::{
    ChecklistEntry, LocalProject, LocalProjectParams, NewTask, TaskEdit, TaskSnapshot,
};
use hodei_boards_store::SourceProfile;
use hodei_hrn::Hrn;

use crate::cli::{fail, print_help};

/// Partition of the personal identities created by this profile.
pub const PERSONAL_PARTITION: &str = "hodei";
/// Region of the personal identities created by this profile.
pub const PERSONAL_REGION: &str = "global";
/// Account of the personal identities created by this profile.
///
/// The data itself is already isolated per user by the XDG homes
/// under `HOME`; the account segment only names the HRN scope.
pub const PERSONAL_ACCOUNT: &str = "local";

/// Help text of `init --personal`.
pub const INIT_PERSONAL_HELP: &str = "Usage: hodei-boards init --personal <projectName> [options]\n\nInitialize a personal managed project in the per-user Boards storage\n(<data>/hodei/boards/projects/<slug>) instead of a Backlog.md layout\nin the current directory. No Git repository, network or write inside\nthe current checkout is needed or performed; the project is\nregistered in the personal catalog under the personal workspace.\n\nOptions:\n  --slug <slug>          Directory slug below projects/ (default: derived from the name)\n  --task-prefix <prefix> Task ID prefix (default TASK)\n  --writer <id>          Writer identity journaled with mutations (default: $USER or local)\n  --no-git               Accepted for symmetry; the personal profile never uses Git\n  --defaults             Accepted; personal init is always non-interactive\n  -h, --help             Display this help\n\nEffects:\n  Creates projects/<slug> with project.toml, boards.db and tasks/,\n  and records the project in catalog.toml. Nothing is written to the\n  current directory. The legacy Backlog.md layout is created only\n  by plain `init` without --personal.\nExit 1 on an existing slug, an invalid slug or unavailable per-user\ndirectories, leaving no partial project behind.\n";

fn dirs() -> Result<BoardsDirs, String> {
    app_dirs().map_err(|error| error.to_string())
}

fn load_catalog(dirs: &BoardsDirs) -> Result<LocalCatalog, String> {
    LocalCatalog::load(dirs).map_err(|error| error.to_string())
}

fn personal_source_key(slug: &str) -> Result<String, String> {
    Hrn::new(
        PERSONAL_PARTITION,
        "boards",
        PERSONAL_REGION,
        PERSONAL_ACCOUNT,
        "BacklogSource",
        slug,
    )
    .map(|hrn| hrn.canonical())
    .map_err(|error| format!("invalid personal source identity for slug {slug:?}: {error}"))
}

fn personal_project_hrn(slug: &str) -> Result<String, String> {
    Hrn::new(
        PERSONAL_PARTITION,
        "boards",
        PERSONAL_REGION,
        PERSONAL_ACCOUNT,
        "Project",
        slug,
    )
    .map(|hrn| hrn.canonical())
    .map_err(|error| format!("invalid personal project identity for slug {slug:?}: {error}"))
}

fn default_writer(explicit: Option<&str>) -> String {
    if let Some(value) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return value.to_string();
    }
    std::env::var("USER")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

/// Outcome of creating one personal managed project.
#[derive(Debug, Clone)]
pub struct PersonalInitOutcome {
    /// Assigned directory slug below `projects/`.
    pub slug: String,
    /// Managed project root (`project.toml`, `boards.db`, `tasks/`).
    pub root: PathBuf,
    /// Canonical `BacklogSource` HRN fixed in the manifest.
    pub source_key: String,
    /// Canonical catalog `Project` HRN.
    pub project_hrn: String,
}

/// Creates a personal managed project for `name` and registers it
/// in the personal catalog (HDB-386).
///
/// The slug comes from the caller or from the catalog derivation
/// made free against catalogued slugs, adopted locals and real
/// directories under `projects/`. The store creates the project
/// first (`ServiceManaged`: Boards confirms in its own journal,
/// never through Git), then the catalog records the registry
/// project; the source-matched directory keeps the chosen slug.
/// Any failure after creation removes the new directory, so a
/// refused init never leaves a half-registered project behind,
/// and an existing directory is never adopted.
pub fn init_personal_project(
    name: &str,
    explicit_slug: Option<&str>,
    task_prefix: Option<String>,
    writer: Option<&str>,
) -> Result<PersonalInitOutcome, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return Err(format!("invalid project name {name:?}"));
    }
    let dirs = dirs()?;
    let mut catalog = load_catalog(&dirs)?;

    let mut taken: BTreeSet<String> = BTreeSet::new();
    for entry in catalog.projects() {
        taken.insert(entry.slug);
    }
    for local in catalog.locals() {
        taken.insert(local.slug);
    }
    if let Some(projects_dir) = dirs.projects_dir() {
        if projects_dir.is_dir() {
            let entries = std::fs::read_dir(&projects_dir).map_err(|error| error.to_string())?;
            for entry in entries {
                let entry = entry.map_err(|error| error.to_string())?;
                taken.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }

    let slug = match explicit_slug
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => {
            if value.eq_ignore_ascii_case("backlog") {
                return Err(format!(
                    "invalid slug {value:?}: the name 'backlog' is reserved"
                ));
            }
            if taken.contains(value) {
                return Err(format!(
                    "a personal project with slug {value:?} already exists; refusing to adopt it"
                ));
            }
            value.to_string()
        }
        None => next_free_project_slug(&derive_project_slug(name), &taken),
    };
    let root = dirs
        .managed_project_path(&slug)
        .map_err(|error| error.to_string())?;
    if root.exists() {
        return Err(format!(
            "a personal project already exists at {}; refusing to adopt it",
            root.display()
        ));
    }
    let source_key = personal_source_key(&slug)?;
    let project_hrn = personal_project_hrn(&slug)?;
    if catalog.resolve_project(&project_hrn).is_some() {
        return Err(format!(
            "project {project_hrn} is already catalogued; refusing to adopt it"
        ));
    }
    let writer_id = default_writer(writer);
    let project = LocalProject::create(
        &root,
        LocalProjectParams {
            slug: slug.clone(),
            source_key: source_key.clone(),
            profile: SourceProfile::ServiceManaged,
            ref_name: None,
            task_prefix,
            writer_id,
        },
    )
    .map_err(|error| error.to_string())?;

    let cleanup = || {
        let _ = std::fs::remove_dir_all(&root);
    };
    let source_id = match SourceId::new(slug.clone()) {
        Ok(source_id) => source_id,
        Err(error) => {
            cleanup();
            return Err(error.to_string());
        }
    };
    let record = match Project::new(
        PERSONAL_PARTITION,
        PERSONAL_REGION,
        PERSONAL_ACCOUNT,
        &slug,
        name.to_string(),
        source_id,
        Vec::new(),
    ) {
        Ok(record) => record,
        Err(error) => {
            cleanup();
            return Err(error.to_string());
        }
    };
    if let Err(error) = catalog.record_project(&dirs, &record, ReassignmentPolicy::Refuse) {
        cleanup();
        return Err(error.to_string());
    }
    let assigned = catalog
        .resolve_project(&project_hrn)
        .map(|entry| entry.slug)
        .unwrap_or_default();
    if assigned != slug {
        cleanup();
        return Err(format!(
            "catalog assigned slug {assigned:?} instead of {slug:?}; refusing the divergent assignment"
        ));
    }
    if let Err(error) = catalog.save(&dirs) {
        cleanup();
        return Err(error.to_string());
    }
    drop(project);
    Ok(PersonalInitOutcome {
        slug,
        root,
        source_key,
        project_hrn,
    })
}

/// Session named by `HODEI_BOARDS_SESSION`, when set and
/// non-empty; its binding participates in personal resolution
/// only through the catalog-only variant (no ancestor walk, no
/// Git probe).
fn personal_session() -> Option<String> {
    let session = std::env::var(ACTIVE_SESSION_ENV).ok()?;
    let session = session.trim();
    (!session.is_empty()).then(|| session.to_string())
}

/// Opens the personal project named by `selector` for reading.
///
/// Resolution is the catalog-only personal variant (HDB-384):
/// canonical HRN, then local alias, then directory slug, plus
/// the session-conflict rule. It never walks the caller's
/// ancestors and never probes Git, so an unknown selector is a
/// typed not-found even when a legacy ancestor shares its folder
/// name. Reading is never blocked by the write gate; a
/// `Missing` directory surfaces as the store's typed not-found
/// error instead of being recreated.
pub fn open_personal_read(selector: &str) -> Result<LocalProject, String> {
    let dirs = dirs()?;
    let catalog = load_catalog(&dirs)?;
    let session = personal_session();
    let identity = resolve_personal_project(&dirs, &catalog, selector, session.as_deref())
        .map_err(|error| error.to_string())?;
    let root = identity
        .root
        .ok_or_else(|| format!("project {selector:?} has no directory"))?;
    LocalProject::open(PathBuf::from(root)).map_err(|error| error.to_string())
}

/// Opens the personal project named by `selector` for writing,
/// through the writable gate (HDB-384): a `Missing` catalogued
/// directory, an ambiguous intention or a session conflict is
/// refused before anything is written.
pub fn open_personal_write(selector: &str) -> Result<LocalProject, String> {
    let dirs = dirs()?;
    let catalog = load_catalog(&dirs)?;
    let session = personal_session();
    let identity = require_writable_personal_project(&dirs, &catalog, selector, session.as_deref())
        .map_err(|error| error.to_string())?;
    let root = identity
        .root
        .ok_or_else(|| format!("project {selector:?} has no directory"))?;
    LocalProject::open(PathBuf::from(root)).map_err(|error| error.to_string())
}

fn block_on<Fut: std::future::Future>(future: Fut) -> Result<Fut::Output, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    Ok(runtime.block_on(future))
}

fn task_file_path(project: &LocalProject, task_id: &str) -> PathBuf {
    project
        .root()
        .join("tasks")
        .join(format!("{}.md", task_id.to_lowercase()))
}

fn render_view_plain(snapshot: &TaskSnapshot) -> String {
    let mut out = format!(
        "{} - {}\nStatus: {}\n",
        snapshot.id, snapshot.title, snapshot.status
    );
    if !snapshot.dependencies.is_empty() {
        out.push_str(&format!(
            "Dependencies: {}\n",
            snapshot.dependencies.join(", ")
        ));
    }
    if let Some(description) = &snapshot.description {
        out.push_str(&format!("Description: {description}\n"));
    }
    if let Some(notes) = &snapshot.notes {
        out.push_str(&format!("Notes: {notes}\n"));
    }
    if !snapshot.acceptance_criteria.is_empty() {
        out.push_str("Acceptance Criteria:\n");
        for entry in &snapshot.acceptance_criteria {
            let mark = if entry.checked { "- [x] " } else { "- [ ] " };
            out.push_str(mark);
            out.push_str(&entry.text);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn split_list(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        for part in value.split(',') {
            let part = part.trim();
            if !part.is_empty() {
                out.push(part.to_string());
            }
        }
    }
    out
}

/// Extracts `--plain`/`--json` (in either position) from `args`.
fn take_output_flags(args: &[String]) -> (bool, bool, Vec<String>) {
    let mut plain = false;
    let mut json = false;
    let mut rest = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--plain" => plain = true,
            "--json" => json = true,
            _ => rest.push(arg.clone()),
        }
    }
    (plain, json, rest)
}

fn option_value<'a>(
    args: &'a [String],
    index: &mut usize,
    inline: Option<&'a str>,
    label: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("error: option '{label}' argument missing"))
}

/// Runs `init --personal` with the `--personal` token already
/// removed by the dispatcher.
pub fn init_command(args: &[String]) -> ExitCode {
    let mut slug: Option<String> = None;
    let mut task_prefix: Option<String> = None;
    let mut writer: Option<String> = None;
    let mut project_name: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(INIT_PERSONAL_HELP),
            "--defaults" | "--no-git" => {}
            "--slug" => {
                match option_value(args, &mut index, inline_value.as_deref(), "--slug <slug>") {
                    Ok(value) => slug = Some(value),
                    Err(message) => return fail(&message),
                }
            }
            "--task-prefix" => {
                match option_value(
                    args,
                    &mut index,
                    inline_value.as_deref(),
                    "--task-prefix <prefix>",
                ) {
                    Ok(value) => task_prefix = Some(value),
                    Err(message) => return fail(&message),
                }
            }
            "--writer" => {
                match option_value(args, &mut index, inline_value.as_deref(), "--writer <id>") {
                    Ok(value) => writer = Some(value),
                    Err(message) => return fail(&message),
                }
            }
            "--backlog-dir"
            | "--config-location"
            | "--agent-instructions"
            | "--integration-mode" => {
                return fail(&format!(
                    "error: option '{name}' belongs to the legacy Backlog.md profile and cannot be combined with --personal. Omit it, or run plain `init` for the checkout layout."
                ));
            }
            other if other.starts_with('-') => {
                return fail(&format!(
                    "error: unknown option '{other}'\nRun with --help to see accepted fields and examples."
                ));
            }
            positional => {
                if project_name.is_none() {
                    project_name = Some(positional.to_string());
                } else {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
            }
        }
        index += 1;
    }
    let Some(project_name) = project_name else {
        return fail("Project name is required. Supply it with `hodei-boards init --personal \"My Project\"`.");
    };
    match init_personal_project(
        &project_name,
        slug.as_deref(),
        task_prefix,
        writer.as_deref(),
    ) {
        Ok(outcome) => {
            println!("Initialized personal project: {project_name}");
            println!("Slug: {}", outcome.slug);
            println!("Project: {}", outcome.project_hrn);
            println!("Source: {}", outcome.source_key);
            println!("Root: {}", outcome.root.display());
            println!("Profile: personal (managed local storage, no Git)");
            ExitCode::SUCCESS
        }
        Err(message) => fail(&message),
    }
}

fn personal_list(selector: &str, args: &[String]) -> ExitCode {
    let (plain, json, rest) = take_output_flags(args);
    if plain && json {
        return fail("--json cannot be combined with --plain.");
    }
    for arg in &rest {
        if arg == "-h" || arg == "--help" {
            return print_help(
                "Usage: hodei-boards task list --personal <selector> [--plain|--json]\n\nList tasks of a personal managed project (HDB-386). The selector is a catalog HRN, alias or slug. Reading never opens the legacy checkout profile.\n",
            );
        }
        if arg.starts_with('-') {
            return fail(&format!("error: unknown option '{arg}'"));
        }
        return fail(&format!(
            "error: too many arguments for 'list'. Expected 0 arguments but got 1: {arg}."
        ));
    }
    let project = match open_personal_read(selector) {
        Ok(project) => project,
        Err(message) => return fail(&message),
    };
    let tasks = match project.list_tasks() {
        Ok(tasks) => tasks,
        Err(message) => return fail(&message.to_string()),
    };
    if json {
        let slug = project.authority().slug;
        let rendered = serde_json::json!({
            "kind": "personal-task-list",
            "schemaVersion": 1,
            "project": slug,
            "root": project.root().display().to_string(),
            "tasks": tasks.iter().map(|task| serde_json::json!({
                "id": task.id,
                "title": task.title,
                "status": task.status,
                "dependencies": task.dependencies,
            })).collect::<Vec<_>>(),
        });
        println!("{rendered}");
        return ExitCode::SUCCESS;
    }
    if tasks.is_empty() {
        println!("No tasks in personal project {}.", project.authority().slug);
        return ExitCode::SUCCESS;
    }
    for task in &tasks {
        let suffix = if task.dependencies.is_empty() {
            String::new()
        } else {
            format!(" (depends on {})", task.dependencies.join(", "))
        };
        println!("{} - {} [{}]{suffix}", task.id, task.title, task.status);
    }
    ExitCode::SUCCESS
}

fn personal_view(selector: &str, args: &[String]) -> ExitCode {
    let (plain, json, rest) = take_output_flags(args);
    if plain && json {
        return fail("--json cannot be combined with --plain.");
    }
    let mut positionals: Vec<String> = Vec::new();
    for arg in &rest {
        match arg.as_str() {
            "-h" | "--help" => {
                return print_help(
                    "Usage: hodei-boards task view <id> --personal <selector> [--plain|--json]\n\nShow one task of a personal managed project (HDB-386).\n",
                )
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"))
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return fail("error: missing required argument 'taskId'\nRun with --help to see accepted fields and examples.");
    }
    if positionals.len() > 1 {
        return fail(&format!(
            "error: too many arguments for 'view'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let project = match open_personal_read(selector) {
        Ok(project) => project,
        Err(message) => return fail(&message),
    };
    let snapshot = match project.get_task(&positionals[0]) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return fail(&format!("Task {} not found", positionals[0])),
        Err(message) => return fail(&message.to_string()),
    };
    if json {
        let slug = project.authority().slug;
        let rendered = serde_json::json!({
            "kind": "personal-task-view",
            "schemaVersion": 1,
            "project": slug,
            "root": project.root().display().to_string(),
            "id": snapshot.id,
            "title": snapshot.title,
            "status": snapshot.status,
            "dependencies": snapshot.dependencies,
            "description": snapshot.description,
            "notes": snapshot.notes,
            "acceptanceCriteria": snapshot.acceptance_criteria.iter().map(|entry| serde_json::json!({
                "text": entry.text,
                "checked": entry.checked,
            })).collect::<Vec<_>>(),
            "document": snapshot.document,
        });
        println!("{rendered}");
    } else {
        println!("{}", render_view_plain(&snapshot));
    }
    ExitCode::SUCCESS
}

fn personal_create(selector: &str, args: &[String]) -> ExitCode {
    let (plain, json, rest) = take_output_flags(args);
    if json {
        return fail("error: unknown option '--json'");
    }
    let mut description: Option<String> = None;
    let mut status: Option<String> = None;
    let mut notes: Option<String> = None;
    let mut acceptance: Vec<String> = Vec::new();
    let mut dependencies: Vec<String> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < rest.len() {
        let arg = &rest[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        macro_rules! value {
            ($label:expr) => {
                match option_value(&rest, &mut index, inline_value.as_deref(), $label) {
                    Ok(value) => value,
                    Err(message) => return fail(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => {
                return print_help(
                    "Usage: hodei-boards task create <title> --personal <selector> [options]\n\nCreate one task in a personal managed project (HDB-386), through the writable gate. Options: -d/--description, -s/--status, --notes, --ac (repeatable), --depends-on (repeatable), --plain.\n",
                )
            }
            "-d" | "--description" | "--desc" => description = Some(value!("--description <text>")),
            "-s" | "--status" => status = Some(value!("--status <status>")),
            "--notes" => notes = Some(value!("--notes <text>")),
            "--ac" | "--acceptance-criteria" => acceptance.push(value!("--ac <criteria>")),
            "--depends-on" | "--dep" => dependencies.push(value!("--depends-on <taskIds>")),
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"))
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return fail(&format!(
            "error: too many arguments for 'create'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(title) = positionals
        .first()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return fail("error: missing required argument 'title'");
    };
    let project = match open_personal_write(selector) {
        Ok(project) => project,
        Err(message) => return fail(&message),
    };
    let before: BTreeSet<String> = match project.list_tasks() {
        Ok(tasks) => tasks.into_iter().map(|task| task.id).collect(),
        Err(message) => return fail(&message.to_string()),
    };
    let input = NewTask {
        title,
        status,
        description,
        notes,
        acceptance_criteria: acceptance.into_iter().map(ChecklistEntry::from).collect(),
        dependencies: split_list(&dependencies),
    };
    if let Err(message) = block_on(project.create_task(input)) {
        return fail(&message.to_string());
    }
    let created_id = match project.list_tasks() {
        Ok(tasks) => tasks
            .into_iter()
            .map(|task| task.id)
            .find(|id| !before.contains(id)),
        Err(message) => return fail(&message.to_string()),
    };
    let Some(created_id) = created_id else {
        return fail("personal create did not store a new task");
    };
    if plain {
        match project.get_task(&created_id) {
            Ok(Some(snapshot)) => println!("{}", render_view_plain(&snapshot)),
            Ok(None) => return fail("personal create did not store a new task"),
            Err(message) => return fail(&message.to_string()),
        }
    } else {
        println!("Created task {created_id}");
        println!("File: {}", task_file_path(&project, &created_id).display());
    }
    ExitCode::SUCCESS
}

fn personal_edit(selector: &str, args: &[String]) -> ExitCode {
    let (plain, json, rest) = take_output_flags(args);
    if json {
        return fail("error: unknown option '--json'");
    }
    let mut title: Option<String> = None;
    let mut status: Option<String> = None;
    let mut description: Option<String> = None;
    let mut notes: Option<String> = None;
    let mut acceptance: Option<Vec<String>> = None;
    let mut dependencies: Option<Vec<String>> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < rest.len() {
        let arg = &rest[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        macro_rules! value {
            ($label:expr) => {
                match option_value(&rest, &mut index, inline_value.as_deref(), $label) {
                    Ok(value) => value,
                    Err(message) => return fail(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => {
                return print_help(
                    "Usage: hodei-boards task edit <id> --personal <selector> [options]\n\nEdit one task of a personal managed project (HDB-386), through the writable gate. Options: --title, -s/--status, -d/--description, --notes, --ac (repeatable, replaces criteria), --depends-on (repeatable, replaces dependencies), --plain.\n",
                )
            }
            "--title" => title = Some(value!("--title <text>")),
            "-s" | "--status" => status = Some(value!("--status <status>")),
            "-d" | "--description" | "--desc" => description = Some(value!("--description <text>")),
            "--notes" => notes = Some(value!("--notes <text>")),
            "--ac" | "--acceptance-criteria" => {
                acceptance
                    .get_or_insert_with(Vec::new)
                    .push(value!("--ac <criteria>"))
            }
            "--depends-on" | "--dep" => {
                dependencies
                    .get_or_insert_with(Vec::new)
                    .push(value!("--depends-on <taskIds>"))
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"))
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return fail("error: missing required argument 'taskId'\nRun with --help to see accepted fields and examples.");
    }
    if positionals.len() > 1 {
        return fail(&format!(
            "error: too many arguments for 'edit'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let project = match open_personal_write(selector) {
        Ok(project) => project,
        Err(message) => return fail(&message),
    };
    let edit = TaskEdit {
        title,
        status,
        description,
        notes,
        acceptance_criteria: acceptance.map(|values| {
            values
                .into_iter()
                .map(ChecklistEntry::from)
                .collect::<Vec<_>>()
        }),
        dependencies: dependencies.map(|values| split_list(&values)),
    };
    if let Err(message) = block_on(project.edit_task(&positionals[0], edit)) {
        return fail(&message.to_string());
    }
    if plain {
        match project.get_task(&positionals[0]) {
            Ok(Some(snapshot)) => println!("{}", render_view_plain(&snapshot)),
            Ok(None) => return fail(&format!("Task {} not found", positionals[0])),
            Err(message) => return fail(&message.to_string()),
        }
    } else {
        println!("Updated task {}", positionals[0]);
    }
    ExitCode::SUCCESS
}

/// Runs one `task <op> --personal <selector>` command (HDB-386).
///
/// Only `list`, `view`, `create` and `edit` have a personal form;
/// any other subcommand with `--personal` is refused explicitly
/// instead of silently falling back to the legacy profile.
pub fn task_command(subcommand: &str, selector: &str, args: &[String]) -> ExitCode {
    match subcommand {
        "list" => personal_list(selector, args),
        "view" => personal_view(selector, args),
        "create" => personal_create(selector, args),
        "edit" => personal_edit(selector, args),
        other => fail(&format!(
            "error: --personal is supported only for task list, view, create and edit (got '{other}'); run the legacy profile without --personal for this operation"
        )),
    }
}
