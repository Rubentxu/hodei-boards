//! Personal local catalog: a rebuildable index from local aliases
//! and managed-project directory slugs to core registry identities
//! (HDB-382).
//!
//! The catalog extends [`super::BoardsDirs`] with an index of the
//! user's spaces, projects, groups and local paths. Identity always
//! comes from the core registry (`Workspace`/`Project`/
//! `ProjectGroup` HRNs; in local mode a directory without a registry
//! record is identified by its root slug plus the manifest source
//! HRN): the catalog maps aliases and paths to those identities and
//! never replaces an identity with a display name or a slug.
//!
//! The index file (`catalog.toml` below the config app directory)
//! is discardable. Rebuilding it from the registry records and the
//! real directories under `projects/` loses nothing durable:
//! pending proposals, promotion receipts and journaled operations
//! keep living inside each project directory (the `.proposals`
//! records, the `promotion_pending` receipts and the store journal),
//! and rebuilding only reads directory existence and the
//! `project.toml` manifest, never writing inside a project tree.
//! A registered project whose directory is absent is recorded as
//! [`PathStatus::Missing`] and is never recreated by the catalog.
//! Custom aliases are index data: they survive a rebuild while the
//! previous file exists, and reset to no alias when the file was
//! deleted.
//!
//! Slug policy: a project's directory slug is assigned once, when
//! the project is first catalogued, and kept for the life of the
//! identity. Renaming the visible project name or changing its
//! alias never moves the folder. Collisions are resolved at
//! assignment time by a deterministic rule (see
//! [`LocalCatalog::rebuild`]): viable slugs from the previous
//! catalog file are reserved first for projects still in the
//! caller's list, a source-matched existing directory keeps its
//! name, otherwise projects in canonical-HRN order take the
//! smallest free derived slug (`-2`, `-3`, … on collision), and an
//! existing directory owned by another identity is never stolen
//! or merged.
//!
//! Reassignment policy: [`Project::with_workspace`] in the core
//! registry silently lets the last assignment win. This catalog
//! fixes its own user-facing policy instead: recording a project
//! under a different workspace than the catalogued one is refused
//! unless the caller passes [`ReassignmentPolicy::ExplicitOrder`]
//! (see [`LocalCatalog::record_project`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use hodei_boards_core::{
    Project, ProjectGroup, RegistryError, Workspace, HRN_BACKLOG_SOURCE_TYPE,
    HRN_PROJECT_GROUP_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE, HRN_WORKSPACE_TYPE,
};
use hodei_hrn::Hrn;

use super::dirs::valid_account_segment;
use super::promotion::write_atomic;
use super::{BoardsDirs, DirsError};

/// HRN path segment of the implicit personal workspace of an account.
pub const PERSONAL_WORKSPACE_PATH: &str = "personal";
/// Display name of the implicit personal workspace.
pub const PERSONAL_WORKSPACE_NAME: &str = "Personal";
/// Manifest file inside every managed local project root.
const PROJECT_MANIFEST_FILE: &str = "project.toml";
/// Slug base used when a project name slugifies to nothing usable.
const FALLBACK_SLUG: &str = "local";
/// Maximum slug length derived from a display name, before suffixes.
const MAX_DERIVED_SLUG_LEN: usize = 48;

/// Failure of a local-catalog operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// Per-user directory resolution or a personal file failed.
    Dirs(DirsError),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
    /// A local alias is not a single safe segment.
    InvalidAlias(String),
    /// The alias already names another catalogued identity.
    AliasConflict {
        /// Alias that is taken.
        alias: String,
        /// Canonical identity (or local slug) that owns it.
        owner: String,
    },
    /// No catalogued project has the given identity or name.
    UnknownProject(String),
    /// No catalogued workspace has the given identity or name.
    UnknownWorkspace(String),
    /// No catalogued group has the given identity.
    UnknownGroup(String),
    /// A paginated query asked for a zero limit.
    InvalidPagination {
        /// Requested page offset.
        offset: usize,
        /// Requested page limit.
        limit: usize,
    },
    /// A group member HRN resolves to no known project.
    UnknownGroupMember {
        /// Canonical group HRN.
        group: String,
        /// Canonical member HRN that did not resolve.
        member: String,
    },
    /// Recording would move a project to another workspace without
    /// an explicit reassignment order.
    WorkspaceReassignmentRefused {
        /// Canonical project HRN.
        project: String,
        /// Workspace the catalog currently assigns.
        current: String,
        /// Workspace the caller asked for.
        requested: String,
    },
    /// A group member belongs to another workspace than the group.
    GroupWorkspaceMismatch {
        /// Canonical group HRN.
        group: String,
        /// Canonical member HRN.
        member: String,
        /// Workspace of the group.
        expected: String,
        /// Workspace the member actually belongs to.
        actual: String,
    },
    /// A pure core registry rule rejected the transition.
    Core(RegistryError),
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dirs(error) => error.fmt(formatter),
            Self::Io { path, message } => write!(formatter, "Cannot access {path}: {message}"),
            Self::InvalidAlias(alias) => write!(
                formatter,
                "Invalid alias {alias:?}: expected a single token of letters, digits, '.', '_' or '-' starting with a letter or digit"
            ),
            Self::AliasConflict { alias, owner } => {
                write!(formatter, "Alias {alias:?} already names {owner}")
            }
            Self::UnknownProject(name) => write!(formatter, "No catalogued project {name:?}"),
            Self::UnknownWorkspace(name) => write!(formatter, "No catalogued workspace {name:?}"),
            Self::UnknownGroup(name) => write!(formatter, "No catalogued group {name:?}"),
            Self::InvalidPagination { offset, limit } => write!(
                formatter,
                "Invalid pagination offset {offset} limit {limit}: limit must be at least 1"
            ),
            Self::UnknownGroupMember { group, member } => {
                write!(formatter, "Group {group} member {member} is not a known project")
            }
            Self::WorkspaceReassignmentRefused {
                project,
                current,
                requested,
            } => write!(
                formatter,
                "Project {project} is catalogued in workspace {current}; refusing silent reassignment to {requested} without an explicit order"
            ),
            Self::GroupWorkspaceMismatch {
                group,
                member,
                expected,
                actual,
            } => write!(
                formatter,
                "Project {member} belongs to workspace {actual}, not to workspace {expected} of group {group}"
            ),
            Self::Core(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for CatalogError {}

impl From<DirsError> for CatalogError {
    fn from(error: DirsError) -> Self {
        Self::Dirs(error)
    }
}

impl From<RegistryError> for CatalogError {
    fn from(error: RegistryError) -> Self {
        Self::Core(error)
    }
}

fn catalog_io(path: &Path, error: std::io::Error) -> CatalogError {
    CatalogError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Whether a catalogued project directory currently exists.
///
/// The status is recorded at rebuild/refresh time from the real
/// filesystem. `Missing` never triggers creation: the catalog
/// describes directories, the store creates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PathStatus {
    /// The directory exists below `projects/`.
    Present,
    /// The directory does not exist (recorded, never recreated here).
    Missing,
}

impl PathStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Missing => "missing",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "present" => Some(Self::Present),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// Whether recording a project may move it to another workspace.
///
/// The core transition `Project::with_workspace` lets the last
/// assignment win silently; the catalog refuses that behavior for
/// user-facing recording unless the caller states an explicit
/// reassignment order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReassignmentPolicy {
    /// Refuse to change the workspace of an already catalogued
    /// project when the requested workspace differs.
    Refuse,
    /// The caller explicitly orders the reassignment; recording
    /// applies it (identity, slug and alias are preserved).
    ExplicitOrder,
}

/// Catalogued workspace: core identity plus an optional local alias.
///
/// The display name stays in the registry; the index only maps
/// names back to the HRN identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntry {
    /// Canonical workspace HRN.
    pub hrn: Hrn,
    /// Local alias, when the user set one.
    pub alias: Option<String>,
}

/// Catalogued project: core identity, assigned workspace, local
/// alias, directory slug below `projects/` and path status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    /// Canonical project HRN.
    pub hrn: Hrn,
    /// Workspace HRN this catalog assigns the project to (the
    /// implicit personal workspace when the registry record has
    /// none assigned).
    pub workspace_hrn: Hrn,
    /// Local alias, when the user set one.
    pub alias: Option<String>,
    /// Directory segment below `projects/` (assigned once, kept
    /// for the life of the identity).
    pub slug: String,
    /// Whether the directory currently exists.
    pub status: PathStatus,
}

/// Adopted local project directory without a registry project
/// record: identified by its root slug plus the manifest source
/// HRN, as pre-catalogue installations keep them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProjectEntry {
    /// Directory segment below `projects/`.
    pub slug: String,
    /// Canonical `BacklogSource` HRN declared by the manifest.
    pub source_key: String,
    /// Whether the directory currently exists.
    pub status: PathStatus,
}

/// Catalogued project group: core identity, its workspace and the
/// member project HRNs (validated against project assignments
/// before grouping, never from bare HRNs alone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry {
    /// Canonical project-group HRN.
    pub hrn: Hrn,
    /// Workspace whose projects the group relates.
    pub workspace_hrn: Hrn,
    /// Member project HRNs, each once.
    pub members: Vec<Hrn>,
}

/// Outcome of [`LocalCatalog::rebuild`]: what the regenerated index holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildReport {
    /// Workspaces in the rebuilt catalog.
    pub workspaces: usize,
    /// Registry projects whose directory exists.
    pub projects_present: usize,
    /// Registry projects whose directory is absent (marked, not created).
    pub projects_missing: usize,
    /// Pre-existing project directories adopted without a registry
    /// project record.
    pub locals_adopted: usize,
    /// Groups in the rebuilt catalog.
    pub groups: usize,
    /// A previous catalog file existed but could not be read, so
    /// its slug and alias assignments could not be preserved.
    pub previous_catalog_unreadable: bool,
}

/// Filters of one scoped project query over the catalog.
///
/// The three lists form a union: a catalogued project is a
/// candidate when any filter selects it. An empty query (all
/// lists empty) selects every catalogued project, so operating
/// without a group needs no special case. Every candidate is
/// intersected with the caller's authorized set before paging;
/// identity is always the project HRN, never a display name, so
/// two projects with the same visible name stay distinct.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopedProjectQuery {
    /// Explicit project HRNs.
    pub project_hrns: Vec<Hrn>,
    /// Group HRNs whose members are candidates.
    pub group_hrns: Vec<Hrn>,
    /// Workspace (space) HRNs whose projects are candidates.
    pub workspace_hrns: Vec<Hrn>,
}

/// One page of [`LocalCatalog::query_projects_scoped`].
///
/// `missing_sources` names every explicit filter source that did
/// not resolve to an authorized candidate, as `project:<hrn>`,
/// `group:<hrn>` or `workspace:<hrn>`, in sorted order. A
/// non-empty list means partial coverage: the page is honest
/// about what it could not include and
/// [`ScopedProjectPage::allows_bulk_write`] is false, so a
/// partial page never enables implicit massive writes. Members
/// of a resolved group that the caller is not authorized for are
/// excluded by the authorization intersection; they are not
/// missing sources, because the group filter selects a set
/// rather than naming each project explicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedProjectPage {
    /// Page items in canonical project-HRN order.
    pub projects: Vec<ProjectEntry>,
    /// Explicit sources that resolved to no authorized candidate.
    pub missing_sources: Vec<String>,
    /// Total matching projects across all pages.
    pub total: usize,
    /// Requested page offset.
    pub offset: usize,
    /// Requested page limit.
    pub limit: usize,
}

impl ScopedProjectPage {
    /// Whether any explicit source was missing, so the page
    /// covers only part of what was asked for.
    #[must_use]
    pub fn is_partial(&self) -> bool {
        !self.missing_sources.is_empty()
    }

    /// Whether bulk writes may act on this page: only complete
    /// coverage enables them, never a partial one.
    #[must_use]
    pub fn allows_bulk_write(&self) -> bool {
        !self.is_partial()
    }
}

/// Outcome of [`LocalCatalog::refresh_paths`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RefreshReport {
    /// Entries whose directory appeared since they were recorded.
    pub became_present: usize,
    /// Entries whose directory disappeared since they were recorded.
    pub became_missing: usize,
}

/// The implicit personal workspace of an account: the workspace
/// path `personal` in the project's own partition/region/account.
///
/// A project registered without a workspace belongs here without
/// changing its identity (`Project::with_workspace` only assigns).
pub fn personal_workspace_for(project: &Project) -> Result<Workspace, CatalogError> {
    let hrn = project.hrn();
    Ok(Workspace::new(
        hrn.partition(),
        hrn.region(),
        project.account(),
        PERSONAL_WORKSPACE_PATH,
        PERSONAL_WORKSPACE_NAME,
    )?)
}

/// Whether a slug can name one managed-project directory: the
/// account-segment rule plus the store rule that no path component
/// may be named `backlog`.
fn valid_slug(value: &str) -> bool {
    valid_account_segment(value) && !value.eq_ignore_ascii_case("backlog")
}

/// Derives a directory slug from a display name: lowercase ASCII
/// alphanumerics, `_`, `-` and `.` are kept, everything else
/// becomes `-`, edge dashes are trimmed, an unusable result falls
/// back to `local`, and the base is capped for filesystem limits.
fn slugify_name(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            slug.push(ch.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty()
        || !slug
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        FALLBACK_SLUG.to_string()
    } else {
        slug.to_string()
    };
    let mut end = slug.len().min(MAX_DERIVED_SLUG_LEN);
    while end > 0 && !slug.is_char_boundary(end) {
        end -= 1;
    }
    slug[..end].trim_end_matches('-').to_string()
}

/// Derives the base directory slug for a display name (HDB-386):
/// the same derivation the catalog applies when it first assigns
/// a slug, exposed so personal-profile composition picks the slug
/// before creating the managed directory. The catalog still owns
/// collision policy through [`next_free_project_slug`] and
/// rebuild; this helper only derives the base.
#[must_use]
pub fn derive_project_slug(name: &str) -> String {
    slugify_name(name)
}

/// Smallest free slug for `base` given the taken set: the base
/// itself first, then `base-2`, `base-3`, … (HDB-386). A base of
/// `backlog` is never handed out, so such a project starts at
/// `backlog-2`.
#[must_use]
pub fn next_free_project_slug(base: &str, taken: &BTreeSet<String>) -> String {
    next_free_slug(base, taken)
}

/// Smallest free slug for `base`: the base itself first, then
/// `base-2`, `base-3`, … A base of `backlog` is never handed out
/// (see [`valid_slug`]), so such a project starts at `backlog-2`.
fn next_free_slug(base: &str, taken: &BTreeSet<String>) -> String {
    let mut candidate = base.to_string();
    let mut suffix = 2u32;
    while taken.contains(&candidate) || !valid_slug(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

/// One managed-project directory found by scanning `projects/`:
/// existence and manifest source only, never its contents.
#[derive(Debug, Clone)]
struct ScannedLocal {
    dir_name: String,
    source_key: String,
}

/// Reads the `slug`/`source_key` pair of one project manifest.
/// Returns `None` when the manifest is absent or unusable; the
/// directory is then foreign to the catalog and never touched.
fn read_manifest_source(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut source_key: Option<String> = None;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        if line[..eq].trim() != "source_key" {
            continue;
        }
        let raw = line[eq + 1..].trim();
        let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
        source_key = Some(inner.to_string());
    }
    let source_key = source_key?;
    // Only a well-formed BacklogSource HRN can settle identity;
    // anything else leaves the directory unadopted.
    let hrn = Hrn::parse(&source_key).ok()?;
    if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE {
        return None;
    }
    Some(hrn.canonical())
}

/// Scans `projects/` for managed-project directories, in directory
/// name order. A missing projects tree scans as empty. Directory
/// names that cannot be slugs are skipped, as are directories
/// without a usable manifest.
fn scan_projects_dir(dirs: &BoardsDirs) -> Result<Vec<ScannedLocal>, CatalogError> {
    let Some(projects_dir) = dirs.projects_dir() else {
        return Ok(Vec::new());
    };
    if !projects_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = Vec::new();
    let entries = fs::read_dir(&projects_dir).map_err(|error| catalog_io(&projects_dir, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| catalog_io(&projects_dir, error))?;
        if !entry
            .file_type()
            .map_err(|error| catalog_io(&entry.path(), error))?
            .is_dir()
        {
            continue;
        }
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    let mut scanned = Vec::new();
    for dir_name in names {
        if !valid_slug(&dir_name) {
            continue;
        }
        if let Some(source_key) =
            read_manifest_source(&projects_dir.join(&dir_name).join(PROJECT_MANIFEST_FILE))
        {
            scanned.push(ScannedLocal {
                dir_name,
                source_key,
            });
        }
    }
    Ok(scanned)
}

/// Canonical source HRN of a project's owning source, rebuilt from
/// the project HRN fields plus the stable source identifier.
fn project_source_hrn(project: &Project) -> Result<String, CatalogError> {
    let hrn = project.hrn();
    let source = Hrn::new(
        hrn.partition(),
        HRN_SERVICE,
        hrn.region(),
        project.account(),
        HRN_BACKLOG_SOURCE_TYPE,
        project.owner_source().as_str(),
    )
    .map_err(|_| CatalogError::Core(RegistryError::InvalidHrn))?;
    Ok(source.canonical())
}

/// The personal local catalog index.
///
/// In memory it is four ordered maps (workspaces, projects, adopted
/// local-only dirs, groups) keyed by canonical HRN or slug; on disk
/// it renders as the `catalog.toml` line format written by
/// [`LocalCatalog::save`]. Loading never scans the filesystem for
/// status beyond trusting the file; call
/// [`LocalCatalog::refresh_paths`] to reconcile statuses after
/// directories appear or disappear.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalCatalog {
    workspaces: BTreeMap<String, WorkspaceEntry>,
    projects: BTreeMap<String, ProjectEntry>,
    locals: BTreeMap<String, LocalProjectEntry>,
    groups: BTreeMap<String, GroupEntry>,
}

impl LocalCatalog {
    /// An empty catalog (no workspaces, projects, locals or groups).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads the catalog file below the config app directory. A
    /// missing file means an empty catalog (pre-catalogue
    /// installations open unchanged and rebuild on demand); an
    /// invalid file is a typed error naming its origin.
    pub fn load(dirs: &BoardsDirs) -> Result<Self, CatalogError> {
        let Some(path) = dirs.catalog_file() else {
            return Ok(Self::new());
        };
        if !path.is_file() {
            return Ok(Self::new());
        }
        let content = fs::read_to_string(&path).map_err(|error| catalog_io(&path, error))?;
        parse_catalog(&content, &path)
    }

    /// Persists the catalog through a same-directory atomic rename,
    /// creating parent folders. Project directories are never
    /// written by this method.
    pub fn save(&self, dirs: &BoardsDirs) -> Result<std::path::PathBuf, CatalogError> {
        let path = dirs
            .catalog_file()
            .ok_or_else(|| CatalogError::Dirs(DirsError::HomeUnavailable))?;
        let content = render_catalog(self).map_err(|message| {
            CatalogError::Dirs(DirsError::InvalidPersonalFile {
                path: path.display().to_string(),
                message,
            })
        })?;
        write_atomic(&path, &content).map_err(|message| CatalogError::Io {
            path: path.display().to_string(),
            message,
        })?;
        Ok(path)
    }

    /// All catalogued workspaces, in canonical-HRN order.
    #[must_use]
    pub fn workspaces(&self) -> Vec<WorkspaceEntry> {
        self.workspaces.values().cloned().collect()
    }

    /// All catalogued projects, in canonical-HRN order.
    #[must_use]
    pub fn projects(&self) -> Vec<ProjectEntry> {
        self.projects.values().cloned().collect()
    }

    /// All adopted local-only project directories, in slug order.
    #[must_use]
    pub fn locals(&self) -> Vec<LocalProjectEntry> {
        self.locals.values().cloned().collect()
    }

    /// All catalogued groups, in canonical-HRN order.
    #[must_use]
    pub fn groups(&self) -> Vec<GroupEntry> {
        self.groups.values().cloned().collect()
    }

    /// Regenerates the index from registry records and the real
    /// `projects/` directories, without writing the file (call
    /// [`LocalCatalog::save`] to persist the result) and without
    /// ever writing inside a project directory.
    ///
    /// Deterministic slug assignment: viable slugs from the
    /// previous catalog file are reserved first, for projects
    /// still in the caller's list, and never move in this rebuild
    /// regardless of the HRN order in which new projects arrive.
    /// A previous slug is viable when no scanned directory bears
    /// it or the scanned directory's manifest source matches the
    /// project. Remaining projects, in canonical-project-HRN
    /// order, take the directory whose manifest source matches
    /// the project's owning source when it is free; otherwise
    /// they take the smallest free slug derived from the display
    /// name ([`next_free_slug`]), avoiding reserved, assigned and
    /// scanned directory names. Status uses the same criterion
    /// as [`LocalCatalog::refresh_paths`]: `Present` iff the
    /// directory for the assigned slug exists; the manifest scan
    /// anchors slugs and adoption but does not decide status, so
    /// a folder without a legible manifest does not flap between
    /// rebuild and refresh. Existing scanned directories are
    /// never stolen (a previous slug occupied by a scanned
    /// directory of another source is not viable, and the derived
    /// fallback avoids scanned names): a scanned directory whose
    /// source matches no project is adopted as a local-only entry
    /// under its own name. Projects without
    /// a registry workspace are assigned the implicit personal
    /// workspace, so two projects with the same display name in
    /// different workspaces resolve to independent directories.
    /// Previous aliases are preserved per identity when the
    /// previous file could be read (`previous_catalog_unreadable`
    /// reports the contrary); groups are validated member by
    /// member against the effective project assignments, built
    /// empty and attached with `ProjectGroup::with_project`, and
    /// an unknown or foreign member fails the rebuild typed.
    pub fn rebuild(
        dirs: &BoardsDirs,
        workspaces: &[Workspace],
        projects: &[Project],
        groups: &[ProjectGroup],
    ) -> Result<(Self, RebuildReport), CatalogError> {
        let (previous, previous_unreadable) = match Self::load(dirs) {
            Ok(catalog) => (Some(catalog), false),
            Err(_) => (None, dirs.catalog_file().is_some_and(|path| path.is_file())),
        };
        let scanned = scan_projects_dir(dirs)?;
        let scanned_by_name: BTreeMap<&str, &ScannedLocal> = scanned
            .iter()
            .map(|local| (local.dir_name.as_str(), local))
            .collect();
        let scanned_names: BTreeSet<String> =
            scanned.iter().map(|local| local.dir_name.clone()).collect();

        let mut catalog = Self::new();
        for workspace in workspaces {
            catalog.insert_workspace_entry(workspace.hrn().clone(), previous.as_ref());
        }

        let mut sorted: Vec<&Project> = projects.iter().collect();
        sorted.sort_by_key(|project| project.hrn().canonical());
        sorted.dedup_by_key(|project| project.hrn().canonical());

        // Reserve viable previous slugs before assigning any new
        // slug. Without this pass a new project with a smaller
        // canonical HRN could take the base slug of an existing
        // project whose folder is currently absent (Missing):
        // nothing on disk would hold the slug, only the previous
        // file does, and the single-pass HRN order would move it.
        let mut reserved_slugs: BTreeMap<String, String> = BTreeMap::new();
        let mut reserved_names: BTreeSet<String> = BTreeSet::new();
        if let Some(previous_catalog) = previous.as_ref() {
            for project in &sorted {
                let canonical = project.hrn().canonical();
                let Some(entry) = previous_catalog.projects.get(&canonical) else {
                    continue;
                };
                let slug = entry.slug.clone();
                let source_key = project_source_hrn(project)?;
                let viable = valid_slug(&slug)
                    && !reserved_names.contains(&slug)
                    && scanned_by_name
                        .get(slug.as_str())
                        .is_none_or(|local| local.source_key == source_key);
                if viable {
                    reserved_names.insert(slug.clone());
                    reserved_slugs.insert(canonical, slug);
                }
            }
        }

        let mut assigned_slugs: BTreeSet<String> = reserved_names.clone();
        let mut claimed_dirs: BTreeSet<String> = BTreeSet::new();
        let mut assigned_aliases: BTreeSet<String> = BTreeSet::new();
        let mut effective: Vec<Project> = Vec::new();
        let mut present = 0usize;
        let mut missing = 0usize;

        for project in sorted {
            let personal;
            let effective_project = match project.workspace_hrn() {
                Some(workspace_hrn) => {
                    catalog.insert_workspace_entry(workspace_hrn.clone(), previous.as_ref());
                    (*project).clone()
                }
                None => {
                    personal = personal_workspace_for(project)?;
                    catalog.insert_workspace_entry(personal.hrn().clone(), previous.as_ref());
                    project.with_workspace(&personal)?
                }
            };
            let canonical = project.hrn().canonical();
            let source_key = project_source_hrn(project)?;
            let previous_entry = previous
                .as_ref()
                .and_then(|catalog| catalog.projects.get(&canonical));

            let matched_dir = scanned
                .iter()
                .find(|local| {
                    local.source_key == source_key && !claimed_dirs.contains(&local.dir_name)
                })
                .map(|local| local.dir_name.clone());

            // Reserved previous slugs win; the manifest-matched
            // directory only anchors projects without a viable
            // previous slug (in particular when the previous file
            // is absent or unreadable), as before.
            let slug = if let Some(reserved) = reserved_slugs.get(&canonical) {
                reserved.clone()
            } else if let Some(matched) = matched_dir.filter(|dir| !assigned_slugs.contains(dir)) {
                matched
            } else {
                let mut taken = assigned_slugs.clone();
                taken.extend(scanned_names.iter().cloned());
                next_free_slug(&slugify_name(project.name()), &taken)
            };
            assigned_slugs.insert(slug.clone());
            if scanned_by_name.contains_key(slug.as_str()) {
                claimed_dirs.insert(slug.clone());
            }
            // Same `Present` criterion as `refresh_paths`:
            // `is_dir` on the assigned slug's directory. The scan
            // above only anchors slugs and adopts locals, so a
            // folder with no legible manifest is still Present
            // here and stays Present after a refresh. Scanned
            // directories of another identity cannot be marked
            // this way: reserved slugs occupied by a foreign
            // scanned dir are not viable, matched dirs carry this
            // project's source, and the fallback avoids scanned
            // names.
            let entry_status = if dirs
                .projects_dir()
                .is_some_and(|projects_dir| projects_dir.join(&slug).is_dir())
            {
                present += 1;
                PathStatus::Present
            } else {
                missing += 1;
                PathStatus::Missing
            };
            let alias = previous_entry
                .and_then(|entry| entry.alias.clone())
                .filter(|alias| assigned_aliases.insert(alias.clone()));
            catalog.projects.insert(
                canonical.clone(),
                ProjectEntry {
                    hrn: project.hrn().clone(),
                    workspace_hrn: effective_project
                        .workspace_hrn()
                        .expect("effective project always carries a workspace")
                        .clone(),
                    alias,
                    slug,
                    status: entry_status,
                },
            );
            effective.push(effective_project);
        }

        let mut locals_adopted = 0usize;
        for local in &scanned {
            if claimed_dirs.contains(&local.dir_name) {
                continue;
            }
            locals_adopted += 1;
            catalog.locals.insert(
                local.dir_name.clone(),
                LocalProjectEntry {
                    slug: local.dir_name.clone(),
                    source_key: local.source_key.clone(),
                    status: PathStatus::Present,
                },
            );
        }

        let mut group_count = 0usize;
        for group in groups {
            catalog.store_validated_group(group, &effective)?;
            group_count += 1;
        }

        let report = RebuildReport {
            workspaces: catalog.workspaces.len(),
            projects_present: present,
            projects_missing: missing,
            locals_adopted,
            groups: group_count,
            previous_catalog_unreadable: previous_unreadable,
        };
        Ok((catalog, report))
    }

    fn insert_workspace_entry(&mut self, hrn: Hrn, previous: Option<&LocalCatalog>) {
        let canonical = hrn.canonical();
        if self.workspaces.contains_key(&canonical) {
            return;
        }
        let alias = previous
            .and_then(|catalog| catalog.workspaces.get(&canonical))
            .and_then(|entry| entry.alias.clone());
        self.workspaces
            .insert(canonical, WorkspaceEntry { hrn, alias });
    }

    /// Validates group membership against effective projects
    /// (assigned or implicit-personal workspace) and stores the
    /// group. Construction starts empty and attaches each resolved
    /// project with `ProjectGroup::with_project`, so a member of
    /// another workspace is refused by the core invariant itself;
    /// a member that resolves to no project is a typed error.
    fn store_validated_group(
        &mut self,
        group: &ProjectGroup,
        effective_projects: &[Project],
    ) -> Result<(), CatalogError> {
        let group_hrn = group.hrn().clone();
        let mut built = ProjectGroup::new(
            group_hrn.partition(),
            group_hrn.region(),
            group.account(),
            group_hrn.resource_path(),
            group.name(),
            group.workspace_hrn().clone(),
            Vec::new(),
        )?;
        for member in group.members() {
            let project = effective_projects
                .iter()
                .find(|project| project.hrn() == member)
                .ok_or_else(|| CatalogError::UnknownGroupMember {
                    group: group_hrn.canonical(),
                    member: member.canonical(),
                })?;
            let (next, _) = built.with_project(project).map_err(|error| match error {
                RegistryError::WorkspaceMismatch => CatalogError::GroupWorkspaceMismatch {
                    group: group_hrn.canonical(),
                    member: member.canonical(),
                    expected: group.workspace_hrn().canonical(),
                    actual: project
                        .workspace_hrn()
                        .map_or_else(|| String::new(), |hrn| hrn.canonical()),
                },
                other => CatalogError::Core(other),
            })?;
            built = next;
        }
        self.insert_workspace_entry(group.workspace_hrn().clone(), None);
        self.groups.insert(
            built.hrn().canonical(),
            GroupEntry {
                hrn: built.hrn().clone(),
                workspace_hrn: built.workspace_hrn().clone(),
                members: built.members().to_vec(),
            },
        );
        Ok(())
    }

    /// Catalogues one workspace without touching an existing alias.
    pub fn record_workspace(&mut self, workspace: &Workspace) {
        self.insert_workspace_entry(workspace.hrn().clone(), None);
    }

    /// Records one registry project in the catalog and returns the
    /// effective project (with its workspace assignment applied).
    ///
    /// A project without a registry workspace is assigned the
    /// implicit personal workspace via `Project::with_workspace`;
    /// its HRN identity never changes. A project already catalogued
    /// under another workspace is refused under
    /// [`ReassignmentPolicy::Refuse`] and reassigned only under
    /// [`ReassignmentPolicy::ExplicitOrder`]; either way the slug
    /// and alias are preserved. A new project takes the slug of its
    /// source-matched existing directory when there is one, else
    /// the smallest free derived slug, and its status reflects
    /// whether that directory exists. Nothing is created on disk.
    pub fn record_project(
        &mut self,
        dirs: &BoardsDirs,
        project: &Project,
        policy: ReassignmentPolicy,
    ) -> Result<Project, CatalogError> {
        let canonical = project.hrn().canonical();
        let personal;
        let effective_project = match project.workspace_hrn() {
            Some(_) => project.clone(),
            None => {
                personal = personal_workspace_for(project)?;
                project.with_workspace(&personal)?
            }
        };
        let workspace_hrn = effective_project
            .workspace_hrn()
            .expect("effective project always carries a workspace")
            .clone();

        let existing = self.projects.get(&canonical).cloned();
        if let Some(entry) = &existing {
            if entry.workspace_hrn != workspace_hrn && policy == ReassignmentPolicy::Refuse {
                return Err(CatalogError::WorkspaceReassignmentRefused {
                    project: canonical,
                    current: entry.workspace_hrn.canonical(),
                    requested: workspace_hrn.canonical(),
                });
            }
        }

        self.insert_workspace_entry(workspace_hrn.clone(), None);

        let slug = match &existing {
            Some(entry) => entry.slug.clone(),
            None => {
                let scanned = scan_projects_dir(dirs)?;
                let source_key = project_source_hrn(project)?;
                match scanned.iter().find(|local| local.source_key == source_key) {
                    Some(matched) if !self.slug_taken(&matched.dir_name) => {
                        matched.dir_name.clone()
                    }
                    _ => {
                        let mut taken: BTreeSet<String> = self
                            .projects
                            .values()
                            .map(|entry| entry.slug.clone())
                            .collect();
                        taken.extend(self.locals.keys().cloned());
                        taken.extend(scanned.iter().map(|local| local.dir_name.clone()));
                        next_free_slug(&slugify_name(project.name()), &taken)
                    }
                }
            }
        };
        let status = project_status(dirs, &slug)?;
        self.projects.insert(
            canonical,
            ProjectEntry {
                hrn: project.hrn().clone(),
                workspace_hrn,
                alias: existing.and_then(|entry| entry.alias),
                slug,
                status,
            },
        );
        Ok(effective_project)
    }

    fn slug_taken(&self, slug: &str) -> bool {
        self.projects.values().any(|entry| entry.slug == slug) || self.locals.contains_key(slug)
    }

    /// Catalogues one group, validating every member first: each
    /// member HRN must resolve to a project (from `projects` when
    /// given there, else from the catalogued entries) whose
    /// effective workspace equals the group workspace. Members
    /// resolved from `Project` records are proven through the
    /// empty-plus-`with_project` construction; catalogued members
    /// validate against their recorded assignment. Unknown or
    /// foreign members are typed errors and nothing is stored.
    pub fn record_group(
        &mut self,
        group: &ProjectGroup,
        projects: &[Project],
    ) -> Result<(), CatalogError> {
        let group_hrn = group.hrn().clone();
        let mut built = ProjectGroup::new(
            group_hrn.partition(),
            group_hrn.region(),
            group.account(),
            group_hrn.resource_path(),
            group.name(),
            group.workspace_hrn().clone(),
            Vec::new(),
        )?;
        for member in group.members() {
            match projects.iter().find(|project| project.hrn() == member) {
                Some(project) => {
                    let personal;
                    let effective = match project.workspace_hrn() {
                        Some(_) => (*project).clone(),
                        None => {
                            personal = personal_workspace_for(project)?;
                            project.with_workspace(&personal)?
                        }
                    };
                    let (next, _) =
                        built
                            .with_project(&effective)
                            .map_err(|error| match error {
                                RegistryError::WorkspaceMismatch => {
                                    CatalogError::GroupWorkspaceMismatch {
                                        group: group_hrn.canonical(),
                                        member: member.canonical(),
                                        expected: group.workspace_hrn().canonical(),
                                        actual: effective
                                            .workspace_hrn()
                                            .map_or_else(String::new, |hrn| hrn.canonical()),
                                    }
                                }
                                other => CatalogError::Core(other),
                            })?;
                    built = next;
                }
                None => match self.projects.get(&member.canonical()) {
                    Some(entry) if entry.workspace_hrn == *group.workspace_hrn() => {}
                    Some(entry) => {
                        return Err(CatalogError::GroupWorkspaceMismatch {
                            group: group_hrn.canonical(),
                            member: member.canonical(),
                            expected: group.workspace_hrn().canonical(),
                            actual: entry.workspace_hrn.canonical(),
                        });
                    }
                    None => {
                        return Err(CatalogError::UnknownGroupMember {
                            group: group_hrn.canonical(),
                            member: member.canonical(),
                        });
                    }
                },
            }
        }
        self.insert_workspace_entry(group.workspace_hrn().clone(), None);
        self.groups.insert(
            group_hrn.canonical(),
            GroupEntry {
                hrn: group_hrn,
                workspace_hrn: group.workspace_hrn().clone(),
                members: group.members().to_vec(),
            },
        );
        Ok(())
    }

    /// Sets the local alias of one catalogued project.
    ///
    /// Only the alias changes: the HRN identity, the directory slug
    /// and the path status are preserved, and no directory is
    /// created, moved or removed. The alias must be one safe
    /// segment and must not name another project (by its alias or
    /// slug) or an adopted local directory.
    pub fn set_project_alias(
        &mut self,
        project_hrn: &Hrn,
        alias: &str,
    ) -> Result<(), CatalogError> {
        if !valid_account_segment(alias) {
            return Err(CatalogError::InvalidAlias(alias.to_string()));
        }
        let canonical = project_hrn.canonical();
        if !self.projects.contains_key(&canonical) {
            return Err(CatalogError::UnknownProject(canonical));
        }
        for entry in self.projects.values() {
            if entry.hrn == *project_hrn {
                continue;
            }
            if entry.alias.as_deref() == Some(alias) || entry.slug == alias {
                return Err(CatalogError::AliasConflict {
                    alias: alias.to_string(),
                    owner: entry.hrn.canonical(),
                });
            }
        }
        if self.locals.contains_key(alias) {
            return Err(CatalogError::AliasConflict {
                alias: alias.to_string(),
                owner: alias.to_string(),
            });
        }
        if let Some(entry) = self.projects.get_mut(&canonical) {
            entry.alias = Some(alias.to_string());
        }
        Ok(())
    }

    /// Clears the local alias of one catalogued project; identity,
    /// slug and status are unchanged.
    pub fn clear_project_alias(&mut self, project_hrn: &Hrn) -> Result<(), CatalogError> {
        let canonical = project_hrn.canonical();
        match self.projects.get_mut(&canonical) {
            Some(entry) => {
                entry.alias = None;
                Ok(())
            }
            None => Err(CatalogError::UnknownProject(canonical)),
        }
    }

    /// Sets the local alias of one catalogued workspace, with the
    /// same segment and conflict rules as project aliases.
    pub fn set_workspace_alias(
        &mut self,
        workspace_hrn: &Hrn,
        alias: &str,
    ) -> Result<(), CatalogError> {
        if !valid_account_segment(alias) {
            return Err(CatalogError::InvalidAlias(alias.to_string()));
        }
        let canonical = workspace_hrn.canonical();
        if !self.workspaces.contains_key(&canonical) {
            return Err(CatalogError::UnknownWorkspace(canonical));
        }
        for entry in self.workspaces.values() {
            if entry.hrn == *workspace_hrn {
                continue;
            }
            if entry.alias.as_deref() == Some(alias) {
                return Err(CatalogError::AliasConflict {
                    alias: alias.to_string(),
                    owner: entry.hrn.canonical(),
                });
            }
        }
        if let Some(entry) = self.workspaces.get_mut(&canonical) {
            entry.alias = Some(alias.to_string());
        }
        Ok(())
    }

    /// Clears the local alias of one catalogued workspace.
    pub fn clear_workspace_alias(&mut self, workspace_hrn: &Hrn) -> Result<(), CatalogError> {
        let canonical = workspace_hrn.canonical();
        match self.workspaces.get_mut(&canonical) {
            Some(entry) => {
                entry.alias = None;
                Ok(())
            }
            None => Err(CatalogError::UnknownWorkspace(canonical)),
        }
    }

    /// Resolves a project by exact canonical HRN first, then by
    /// local alias, then by directory slug. Display names never
    /// resolve: identity is the HRN, the alias is local shorthand.
    #[must_use]
    pub fn resolve_project(&self, name: &str) -> Option<ProjectEntry> {
        if let Some(entry) = self.projects.get(name) {
            return Some(entry.clone());
        }
        self.projects
            .values()
            .find(|entry| entry.alias.as_deref() == Some(name))
            .cloned()
            .or_else(|| {
                self.projects
                    .values()
                    .find(|entry| entry.slug == name)
                    .cloned()
            })
    }

    /// Projects whose visible name matches `name` only through
    /// the slug derived from it, in canonical-HRN order.
    ///
    /// A project's slug is assigned once from its visible name
    /// ([`slugify_name`], with a `-2`, `-3`, … suffix when another
    /// project already took the base), so projects sharing one
    /// visible name carry slugs under that same base (`core`,
    /// `core-2`, …). A reference that slugifies to such a base —
    /// or to the slugified local alias — therefore names a
    /// visible name, never an identity: zero candidates means the
    /// reference names nothing catalogued, and two or more means
    /// it is ambiguous and only an exact HRN, alias or slug can
    /// resolve it. This helper never resolves a reference by
    /// itself; callers compare its count against
    /// [`LocalCatalog::resolve_project`] (HDB-404, goldfish F1).
    #[must_use]
    pub fn project_name_candidates(&self, name: &str) -> Vec<ProjectEntry> {
        let base = slugify_name(name);
        let prefixed = format!("{base}-");
        self.projects
            .values()
            .filter(|entry| {
                entry.slug == base
                    || entry.slug.starts_with(&prefixed)
                    || entry
                        .alias
                        .as_deref()
                        .is_some_and(|alias| slugify_name(alias) == base)
            })
            .cloned()
            .collect()
    }

    /// Resolves a workspace by exact canonical HRN first, then by
    /// local alias.
    #[must_use]
    pub fn resolve_workspace(&self, name: &str) -> Option<WorkspaceEntry> {
        if let Some(entry) = self.workspaces.get(name) {
            return Some(entry.clone());
        }
        self.workspaces
            .values()
            .find(|entry| entry.alias.as_deref() == Some(name))
            .cloned()
    }

    /// Resolves an adopted local-only directory by slug.
    #[must_use]
    pub fn resolve_local(&self, slug: &str) -> Option<LocalProjectEntry> {
        self.locals.get(slug).cloned()
    }

    /// Managed-project directory of one catalogued project,
    /// derived from the per-user data home. The path is returned
    /// even when its status is [`PathStatus::Missing`]; this
    /// method never creates it.
    pub fn project_dir(
        &self,
        dirs: &BoardsDirs,
        project_hrn: &Hrn,
    ) -> Result<std::path::PathBuf, CatalogError> {
        let entry = self
            .projects
            .get(&project_hrn.canonical())
            .ok_or_else(|| CatalogError::UnknownProject(project_hrn.canonical()))?;
        Ok(dirs.managed_project_path(&entry.slug)?)
    }

    /// Projects assigned to one workspace, in canonical-HRN order.
    #[must_use]
    pub fn projects_in_workspace(&self, workspace_hrn: &Hrn) -> Vec<ProjectEntry> {
        self.projects
            .values()
            .filter(|entry| entry.workspace_hrn == *workspace_hrn)
            .cloned()
            .collect()
    }

    /// Groups catalogued in one workspace, in canonical-HRN order.
    #[must_use]
    pub fn groups_in_workspace(&self, workspace_hrn: &Hrn) -> Vec<GroupEntry> {
        self.groups
            .values()
            .filter(|entry| entry.workspace_hrn == *workspace_hrn)
            .cloned()
            .collect()
    }

    /// Groups containing one project: the inverse membership query
    /// materialized by this index (the core registry stores
    /// membership only on the group side), in canonical-HRN order.
    #[must_use]
    pub fn groups_for_project(&self, project_hrn: &Hrn) -> Vec<GroupEntry> {
        self.groups
            .values()
            .filter(|entry| entry.members.contains(project_hrn))
            .cloned()
            .collect()
    }

    /// Resolves a group by exact canonical HRN (or any parseable
    /// spelling of it). Groups carry no local alias in the catalog
    /// format, so identity is the HRN alone.
    #[must_use]
    pub fn resolve_group(&self, name: &str) -> Option<GroupEntry> {
        if let Some(entry) = self.groups.get(name) {
            return Some(entry.clone());
        }
        let hrn = Hrn::parse(name).ok()?;
        self.groups.get(&hrn.canonical()).cloned()
    }

    /// Creates an empty group in one catalogued workspace.
    ///
    /// The group HRN path is the workspace resource path plus the
    /// slug derived from `name`; when that identity is already
    /// taken, the smallest free `-2`, `-3`, … suffix is used, so
    /// creating a second group with the same name never overwrites
    /// the first. The core constructor validates the display name
    /// and the HRN shape. The catalog format stores group identity
    /// and membership only, never the display name.
    pub fn create_group(
        &mut self,
        workspace_hrn: &Hrn,
        name: &str,
    ) -> Result<GroupEntry, CatalogError> {
        let workspace = self
            .workspaces
            .get(&workspace_hrn.canonical())
            .cloned()
            .ok_or_else(|| CatalogError::UnknownWorkspace(workspace_hrn.canonical()))?;
        let base_path = format!("{}/{}", workspace.hrn.resource_path(), slugify_name(name));
        let mut candidate = base_path.clone();
        let mut suffix = 2u32;
        loop {
            let group = ProjectGroup::new(
                workspace.hrn.partition(),
                workspace.hrn.region(),
                workspace.hrn.account(),
                &candidate,
                name,
                workspace.hrn.clone(),
                Vec::new(),
            )?;
            match self.groups.entry(group.hrn().canonical()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    let entry = GroupEntry {
                        hrn: group.hrn().clone(),
                        workspace_hrn: workspace.hrn.clone(),
                        members: Vec::new(),
                    };
                    slot.insert(entry.clone());
                    return Ok(entry);
                }
                std::collections::btree_map::Entry::Occupied(_) => {
                    candidate = format!("{base_path}-{suffix}");
                    suffix += 1;
                }
            }
        }
    }

    /// Adds one catalogued project to a catalogued group.
    ///
    /// The project must be assigned to the group workspace;
    /// another workspace is a typed mismatch, never a silent
    /// grouping. Adding an existing member is idempotent and
    /// returns the group unchanged.
    pub fn add_group_member(
        &mut self,
        group_hrn: &Hrn,
        project_hrn: &Hrn,
    ) -> Result<GroupEntry, CatalogError> {
        let canonical_group = group_hrn.canonical();
        let group = self
            .groups
            .get(&canonical_group)
            .cloned()
            .ok_or_else(|| CatalogError::UnknownGroup(canonical_group.clone()))?;
        let project = self
            .projects
            .get(&project_hrn.canonical())
            .cloned()
            .ok_or_else(|| CatalogError::UnknownProject(project_hrn.canonical()))?;
        if project.workspace_hrn != group.workspace_hrn {
            return Err(CatalogError::GroupWorkspaceMismatch {
                group: canonical_group,
                member: project_hrn.canonical(),
                expected: group.workspace_hrn.canonical(),
                actual: project.workspace_hrn.canonical(),
            });
        }
        let entry = self
            .groups
            .get_mut(&canonical_group)
            .expect("group checked above");
        if !entry.members.contains(project_hrn) {
            entry.members.push(project_hrn.clone());
        }
        Ok(entry.clone())
    }

    /// Removes one membership from a catalogued group. The
    /// project itself, its directory and its records are never
    /// touched; only the link is dropped. An absent membership
    /// is a typed error.
    pub fn remove_group_member(
        &mut self,
        group_hrn: &Hrn,
        project_hrn: &Hrn,
    ) -> Result<GroupEntry, CatalogError> {
        let canonical_group = group_hrn.canonical();
        let entry = self
            .groups
            .get_mut(&canonical_group)
            .ok_or_else(|| CatalogError::UnknownGroup(canonical_group.clone()))?;
        let position = entry
            .members
            .iter()
            .position(|member| member == project_hrn)
            .ok_or_else(|| CatalogError::UnknownGroupMember {
                group: canonical_group.clone(),
                member: project_hrn.canonical(),
            })?;
        entry.members.remove(position);
        Ok(entry.clone())
    }

    /// Deletes one catalogued group and returns it. Only the
    /// membership links die with it: member projects and
    /// everything recorded against them stay untouched.
    pub fn delete_group(&mut self, group_hrn: &Hrn) -> Result<GroupEntry, CatalogError> {
        let canonical_group = group_hrn.canonical();
        self.groups
            .remove(&canonical_group)
            .ok_or(CatalogError::UnknownGroup(canonical_group))
    }

    /// Resolves projects for `query` in one paginated pass,
    /// intersected with the caller's `authorized` project set.
    ///
    /// An empty query selects every authorized catalogued
    /// project, which is how callers operate without a group.
    /// Explicit project HRNs that are unknown or unauthorized,
    /// unknown groups and unknown workspaces are reported in
    /// [`ScopedProjectPage::missing_sources`] instead of failing
    /// the whole query; any missing source makes the page partial
    /// and disables bulk writes on it. Results are sorted by
    /// canonical project HRN, so two projects sharing a visible
    /// name remain distinct entries and paging is stable within
    /// one loaded catalog snapshot. There is no snapshot token
    /// between invocations: a catalog change between two paged
    /// calls (for example two CLI runs) can duplicate or omit
    /// entries across the pages, so callers must not treat
    /// offset paging across processes as a consistent snapshot
    /// (HDB-404, goldfish F3).
    pub fn query_projects_scoped(
        &self,
        query: &ScopedProjectQuery,
        authorized: &[Hrn],
        offset: usize,
        limit: usize,
    ) -> Result<ScopedProjectPage, CatalogError> {
        if limit == 0 {
            return Err(CatalogError::InvalidPagination { offset, limit });
        }
        let authorized: BTreeSet<String> = authorized.iter().map(|hrn| hrn.canonical()).collect();
        let mut missing: BTreeSet<String> = BTreeSet::new();
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        let has_filters = !query.project_hrns.is_empty()
            || !query.group_hrns.is_empty()
            || !query.workspace_hrns.is_empty();
        if !has_filters {
            for entry in self.projects.values() {
                if authorized.contains(&entry.hrn.canonical()) {
                    candidates.insert(entry.hrn.canonical());
                }
            }
        } else {
            for hrn in &query.project_hrns {
                match self.projects.get(&hrn.canonical()) {
                    Some(entry) if authorized.contains(&entry.hrn.canonical()) => {
                        candidates.insert(entry.hrn.canonical());
                    }
                    _ => {
                        missing.insert(format!("project:{}", hrn.canonical()));
                    }
                }
            }
            for hrn in &query.group_hrns {
                match self.groups.get(&hrn.canonical()) {
                    Some(group) => {
                        for member in &group.members {
                            if let Some(entry) = self.projects.get(&member.canonical()) {
                                if authorized.contains(&entry.hrn.canonical()) {
                                    candidates.insert(entry.hrn.canonical());
                                }
                            }
                        }
                    }
                    None => {
                        missing.insert(format!("group:{}", hrn.canonical()));
                    }
                }
            }
            for hrn in &query.workspace_hrns {
                match self.workspaces.get(&hrn.canonical()) {
                    Some(workspace) => {
                        for entry in self.projects_in_workspace(&workspace.hrn) {
                            if authorized.contains(&entry.hrn.canonical()) {
                                candidates.insert(entry.hrn.canonical());
                            }
                        }
                    }
                    None => {
                        missing.insert(format!("workspace:{}", hrn.canonical()));
                    }
                }
            }
        }
        let total = candidates.len();
        let projects = candidates
            .iter()
            .skip(offset)
            .take(limit)
            .filter_map(|canonical| self.projects.get(canonical).cloned())
            .collect();
        Ok(ScopedProjectPage {
            projects,
            missing_sources: missing.into_iter().collect(),
            total,
            offset,
            limit,
        })
    }

    /// Reconciles recorded path statuses with the filesystem:
    /// present iff the project directory exists. Entries flip
    /// between [`PathStatus::Present`] and [`PathStatus::Missing`]
    /// without creating, moving or deleting anything.
    pub fn refresh_paths(&mut self, dirs: &BoardsDirs) -> Result<RefreshReport, CatalogError> {
        let mut report = RefreshReport::default();
        for entry in self.projects.values_mut() {
            let next = project_status(dirs, &entry.slug)?;
            if next != entry.status {
                match next {
                    PathStatus::Present => report.became_present += 1,
                    PathStatus::Missing => report.became_missing += 1,
                }
                entry.status = next;
            }
        }
        for entry in self.locals.values_mut() {
            let next = project_status(dirs, &entry.slug)?;
            if next != entry.status {
                match next {
                    PathStatus::Present => report.became_present += 1,
                    PathStatus::Missing => report.became_missing += 1,
                }
                entry.status = next;
            }
        }
        Ok(report)
    }
}

/// Path status of one slug: `Present` iff its managed-project
/// directory exists. Reading never creates it.
fn project_status(dirs: &BoardsDirs, slug: &str) -> Result<PathStatus, CatalogError> {
    let path = dirs.managed_project_path(slug)?;
    Ok(if path.is_dir() {
        PathStatus::Present
    } else {
        PathStatus::Missing
    })
}

/// Renders the catalog in the line format shared with the other
/// personal registry files: one `key = "a|b|c"` line per record.
/// Every stored field is an HRN canonical (whose charset cannot
/// contain the separator) or a validated segment, so rendering
/// fails only on a programmatically corrupted index.
fn render_catalog(catalog: &LocalCatalog) -> Result<String, String> {
    fn field(value: &str, what: &str) -> Result<String, String> {
        if value.contains('|')
            || value.contains('"')
            || value.contains('\\')
            || value.chars().any(char::is_control)
        {
            return Err(format!(
                "{what} {value:?} cannot be stored in the catalog file"
            ));
        }
        Ok(value.to_string())
    }
    let mut content = String::from("version = 1\n");
    for entry in catalog.workspaces.values() {
        let hrn = field(&entry.hrn.canonical(), "workspace HRN")?;
        let alias = field(
            entry.alias.as_deref().unwrap_or_default(),
            "workspace alias",
        )?;
        content.push_str(&format!("workspace = \"{hrn}|{alias}\"\n"));
    }
    for entry in catalog.projects.values() {
        let hrn = field(&entry.hrn.canonical(), "project HRN")?;
        let workspace = field(&entry.workspace_hrn.canonical(), "workspace HRN")?;
        let alias = field(entry.alias.as_deref().unwrap_or_default(), "project alias")?;
        let slug = field(&entry.slug, "project slug")?;
        content.push_str(&format!(
            "project = \"{hrn}|{workspace}|{alias}|{slug}|{}\"\n",
            entry.status.as_str()
        ));
    }
    for entry in catalog.locals.values() {
        let slug = field(&entry.slug, "local slug")?;
        let source = field(&entry.source_key, "local source key")?;
        content.push_str(&format!(
            "local = \"{slug}|{source}|{}\"\n",
            entry.status.as_str()
        ));
    }
    for entry in catalog.groups.values() {
        let hrn = field(&entry.hrn.canonical(), "group HRN")?;
        let workspace = field(&entry.workspace_hrn.canonical(), "workspace HRN")?;
        content.push_str(&format!("group = \"{hrn}|{workspace}\"\n"));
        for member in &entry.members {
            let member = field(&member.canonical(), "group member HRN")?;
            content.push_str(&format!("group_member = \"{hrn}|{member}\"\n"));
        }
    }
    Ok(content)
}

fn parse_catalog(content: &str, path: &Path) -> Result<LocalCatalog, CatalogError> {
    let invalid = |message: String| {
        CatalogError::Dirs(DirsError::InvalidPersonalFile {
            path: path.display().to_string(),
            message,
        })
    };
    let parse_hrn = |raw: &str, expected_type: &str, what: &str| -> Result<Hrn, CatalogError> {
        let hrn = Hrn::parse(raw).map_err(|_| invalid(format!("invalid {what} HRN {raw:?}")))?;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != expected_type {
            return Err(invalid(format!(
                "invalid {what} HRN {raw:?}: expected a {expected_type} HRN of service {HRN_SERVICE}"
            )));
        }
        Ok(hrn)
    };
    fn split_fields<'x>(
        value: &'x str,
        expected: usize,
        line: &str,
    ) -> Result<Vec<&'x str>, String> {
        let fields: Vec<&'x str> = value.split('|').collect();
        if fields.len() != expected {
            return Err(format!(
                "expected {expected} fields in {line:?}, found {}",
                fields.len()
            ));
        }
        Ok(fields)
    }

    let mut catalog = LocalCatalog::new();
    let mut seen_version = false;
    let mut pending_members: Vec<(String, Hrn)> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let separator = [line.find('='), line.find(':')]
            .into_iter()
            .flatten()
            .min()
            .ok_or_else(|| invalid(format!("expected a `key = value` line, found {line:?}")))?;
        let key = line[..separator].trim();
        let value = line[separator + 1..]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        match key {
            "version" => {
                if value != "1" {
                    return Err(invalid(format!(
                        "unsupported catalog version {value:?}: expected 1"
                    )));
                }
                seen_version = true;
            }
            "workspace" => {
                let fields = split_fields(value, 2, line).map_err(invalid)?;
                let hrn = parse_hrn(fields[0], HRN_WORKSPACE_TYPE, "workspace")?;
                let alias = fields[1];
                if !alias.is_empty() && !valid_account_segment(alias) {
                    return Err(invalid(format!("invalid workspace alias {alias:?}")));
                }
                if catalog
                    .workspaces
                    .insert(
                        hrn.canonical(),
                        WorkspaceEntry {
                            hrn,
                            alias: (!alias.is_empty()).then(|| alias.to_string()),
                        },
                    )
                    .is_some()
                {
                    return Err(invalid(format!("duplicate workspace in {line:?}")));
                }
            }
            "project" => {
                let fields = split_fields(value, 5, line).map_err(invalid)?;
                let hrn = parse_hrn(fields[0], HRN_PROJECT_TYPE, "project")?;
                let workspace_hrn = parse_hrn(fields[1], HRN_WORKSPACE_TYPE, "project workspace")?;
                let alias = fields[2];
                if !alias.is_empty() && !valid_account_segment(alias) {
                    return Err(invalid(format!("invalid project alias {alias:?}")));
                }
                let slug = fields[3];
                if !valid_slug(slug) {
                    return Err(invalid(format!("invalid project slug {slug:?}")));
                }
                let status = PathStatus::parse(fields[4]).ok_or_else(|| {
                    invalid(format!(
                        "invalid project status {:?} in {line:?}",
                        fields[4]
                    ))
                })?;
                if catalog.projects.values().any(|entry| entry.slug == slug)
                    || catalog.locals.contains_key(slug)
                {
                    return Err(invalid(format!("duplicate project slug {slug:?}")));
                }
                if catalog
                    .projects
                    .insert(
                        hrn.canonical(),
                        ProjectEntry {
                            hrn,
                            workspace_hrn,
                            alias: (!alias.is_empty()).then(|| alias.to_string()),
                            slug: slug.to_string(),
                            status,
                        },
                    )
                    .is_some()
                {
                    return Err(invalid(format!("duplicate project in {line:?}")));
                }
            }
            "local" => {
                let fields = split_fields(value, 3, line).map_err(invalid)?;
                let slug = fields[0];
                if !valid_slug(slug) {
                    return Err(invalid(format!("invalid local slug {slug:?}")));
                }
                let source = parse_hrn(fields[1], HRN_BACKLOG_SOURCE_TYPE, "local source")?;
                let status = PathStatus::parse(fields[2]).ok_or_else(|| {
                    invalid(format!("invalid local status {:?} in {line:?}", fields[2]))
                })?;
                if catalog.locals.contains_key(slug)
                    || catalog.projects.values().any(|entry| entry.slug == slug)
                {
                    return Err(invalid(format!("duplicate local slug {slug:?}")));
                }
                catalog.locals.insert(
                    slug.to_string(),
                    LocalProjectEntry {
                        slug: slug.to_string(),
                        source_key: source.canonical(),
                        status,
                    },
                );
            }
            "group" => {
                let fields = split_fields(value, 2, line).map_err(invalid)?;
                let hrn = parse_hrn(fields[0], HRN_PROJECT_GROUP_TYPE, "group")?;
                let workspace_hrn = parse_hrn(fields[1], HRN_WORKSPACE_TYPE, "group workspace")?;
                if catalog
                    .groups
                    .insert(
                        hrn.canonical(),
                        GroupEntry {
                            hrn,
                            workspace_hrn,
                            members: Vec::new(),
                        },
                    )
                    .is_some()
                {
                    return Err(invalid(format!("duplicate group in {line:?}")));
                }
            }
            "group_member" => {
                let fields = split_fields(value, 2, line).map_err(invalid)?;
                let group = parse_hrn(fields[0], HRN_PROJECT_GROUP_TYPE, "group")?;
                let member = parse_hrn(fields[1], HRN_PROJECT_TYPE, "group member")?;
                pending_members.push((group.canonical(), member));
            }
            // Unknown keys are ignored so newer files stay readable;
            // they carry no identity (see module docs).
            _ => {}
        }
    }
    if !seen_version {
        return Err(invalid(
            "missing catalog version: expected `version = 1`".to_string(),
        ));
    }
    // A hand-edited file must not repeat an alias within one
    // namespace: no writer in this module can produce that
    // (`set_*_alias` refuses it and rebuild de-duplicates previous
    // aliases), so a repeat is unambiguous tampering. An alias
    // equal to another project's slug is deliberately not rejected
    // here: slug producers (a manifest-matched folder or the
    // derived fallback) do not consult aliases, so a file written
    // by this module can carry that combination, and
    // `resolve_project` precedence (HRN, then alias, then slug)
    // keeps it deterministic.
    let mut project_aliases: BTreeSet<String> = BTreeSet::new();
    for entry in catalog.projects.values() {
        if let Some(alias) = &entry.alias {
            if !project_aliases.insert(alias.clone()) {
                return Err(invalid(format!("duplicate project alias {alias:?}")));
            }
        }
    }
    let mut workspace_aliases: BTreeSet<String> = BTreeSet::new();
    for entry in catalog.workspaces.values() {
        if let Some(alias) = &entry.alias {
            if !workspace_aliases.insert(alias.clone()) {
                return Err(invalid(format!("duplicate workspace alias {alias:?}")));
            }
        }
    }
    for (group_canonical, member) in pending_members {
        let group = catalog
            .groups
            .get_mut(&group_canonical)
            .ok_or_else(|| invalid(format!("group_member for unknown group {group_canonical}")))?;
        if !group.members.contains(&member) {
            group.members.push(member);
        }
    }
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::SourceId;
    use std::path::PathBuf;

    const PARTITION: &str = "hodei";
    const REGION: &str = "global";
    const ACCOUNT: &str = "acme";

    fn temp_dirs(tag: &str) -> BoardsDirs {
        let base = std::env::temp_dir().join(format!(
            "hb-catalog-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&base);
        BoardsDirs {
            config_home: Some(base.join("config")),
            data_home: Some(base.join("data")),
            state_home: Some(base.join("state")),
            cache_home: Some(base.join("cache")),
            runtime_dir: Some(base.join("runtime")),
        }
    }

    fn cleanup(dirs: &BoardsDirs) {
        if let Some(config_home) = &dirs.config_home {
            if let Some(base) = config_home.parent() {
                let _ = fs::remove_dir_all(base);
            }
        }
    }

    fn make_workspace(path: &str, name: &str) -> Workspace {
        Workspace::new(PARTITION, REGION, ACCOUNT, path, name).expect("workspace")
    }

    fn make_project(
        path: &str,
        name: &str,
        source_id: &str,
        workspace: Option<&Workspace>,
    ) -> Project {
        let project = Project::new(
            PARTITION,
            REGION,
            ACCOUNT,
            path,
            name,
            SourceId::new(source_id).expect("source id"),
            Vec::new(),
        )
        .expect("project");
        match workspace {
            Some(workspace) => project.with_workspace(workspace).expect("with workspace"),
            None => project,
        }
    }

    fn source_hrn(source_id: &str) -> String {
        format!("hrn:{PARTITION}:boards:{REGION}:{ACCOUNT}:BacklogSource/{source_id}")
    }

    fn seed_project_dir(dirs: &BoardsDirs, slug: &str, source_id: &str) -> PathBuf {
        let root = dirs.managed_project_path(slug).expect("managed path");
        fs::create_dir_all(root.join("tasks")).expect("seed dirs");
        fs::write(
            root.join(PROJECT_MANIFEST_FILE),
            format!(
                "version = 1\nslug = \"{slug}\"\nsource_key = \"{}\"\nprofile = \"service-managed\"\nref_name = \"refs/heads/main\"\ntask_prefix = \"TASK\"\nwriter_id = \"tester\"\n",
                source_hrn(source_id)
            ),
        )
        .expect("seed manifest");
        root
    }

    fn seed_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("seed dirs");
        fs::write(path, content).expect("seed file");
    }

    #[test]
    fn derived_slug_helpers_match_catalog_assignment_rules() {
        // HDB-386: personal composition derives the base slug with
        // the catalog rule and takes the smallest free suffix; the
        // reserved `backlog` base is never handed out.
        assert_eq!(derive_project_slug("Demo Project"), "demo-project");
        assert_eq!(derive_project_slug("  "), "local");
        let taken: BTreeSet<String> = ["demo-project".to_string()].into_iter().collect();
        assert_eq!(
            next_free_project_slug("demo-project", &taken),
            "demo-project-2"
        );
        assert_eq!(
            next_free_project_slug("backlog", &BTreeSet::new()),
            "backlog-2"
        );
    }

    #[test]
    fn same_project_name_in_two_workspaces_gets_independent_folders() {
        let dirs = temp_dirs("two-workspaces");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        let proj_a = make_project("core-a", "Core", "src-a", Some(&ws_a));
        let proj_b = make_project("core-b", "Core", "src-b", Some(&ws_b));
        let root_a = seed_project_dir(&dirs, "core", "src-a");
        let root_b = seed_project_dir(&dirs, "core-2", "src-b");
        seed_file(&root_a.join("tasks/task-1.md"), "alpha task");
        seed_file(&root_b.join("tasks/task-1.md"), "beta task");

        let (catalog, report) = LocalCatalog::rebuild(
            &dirs,
            &[ws_a.clone(), ws_b.clone()],
            &[proj_b.clone(), proj_a.clone()],
            &[],
        )
        .expect("rebuild");

        assert_eq!(report.projects_present, 2);
        assert_eq!(report.projects_missing, 0);
        assert_eq!(report.locals_adopted, 0);
        // Canonical order core-a < core-b decides the base slug.
        let entry_a = catalog
            .resolve_project(&proj_a.hrn().canonical())
            .expect("project a catalogued");
        let entry_b = catalog
            .resolve_project(&proj_b.hrn().canonical())
            .expect("project b catalogued");
        assert_eq!(entry_a.slug, "core");
        assert_eq!(entry_b.slug, "core-2");
        assert_eq!(entry_a.workspace_hrn, ws_a.hrn().clone());
        assert_eq!(entry_b.workspace_hrn, ws_b.hrn().clone());
        assert_eq!(entry_a.status, PathStatus::Present);
        assert_eq!(entry_b.status, PathStatus::Present);
        let dir_a = catalog.project_dir(&dirs, proj_a.hrn()).expect("dir a");
        let dir_b = catalog.project_dir(&dirs, proj_b.hrn()).expect("dir b");
        assert_ne!(dir_a, dir_b);
        assert_eq!(dir_a, root_a);
        assert_eq!(dir_b, root_b);
        // Independent content: nothing was merged or overwritten.
        assert_eq!(
            fs::read_to_string(dir_a.join("tasks/task-1.md")).expect("read a"),
            "alpha task"
        );
        assert_eq!(
            fs::read_to_string(dir_b.join("tasks/task-1.md")).expect("read b"),
            "beta task"
        );
        cleanup(&dirs);
    }

    #[test]
    fn changing_alias_preserves_identity_slug_and_folder() {
        let dirs = temp_dirs("alias");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));
        let root = seed_project_dir(&dirs, "core", "src-a");
        seed_file(&root.join("marker.txt"), "keep me");

        let mut catalog = LocalCatalog::new();
        catalog.record_workspace(&ws);
        let effective = catalog
            .record_project(&dirs, &project, ReassignmentPolicy::Refuse)
            .expect("record");
        assert_eq!(effective.hrn(), project.hrn());
        let before = catalog
            .resolve_project(&project.hrn().canonical())
            .expect("catalogued");
        assert_eq!(before.slug, "core");
        assert_eq!(before.status, PathStatus::Present);

        catalog
            .set_project_alias(project.hrn(), "mine")
            .expect("set alias");
        let by_alias = catalog.resolve_project("mine").expect("resolve alias");
        assert_eq!(by_alias.hrn, project.hrn().clone());
        assert_eq!(by_alias.slug, "core");
        assert_eq!(
            fs::read_to_string(root.join("marker.txt")).expect("marker survives"),
            "keep me"
        );

        catalog
            .set_project_alias(project.hrn(), "other")
            .expect("rename alias");
        assert!(catalog.resolve_project("mine").is_none());
        let renamed = catalog.resolve_project("other").expect("resolve new alias");
        assert_eq!(renamed.hrn, project.hrn().clone());
        assert_eq!(renamed.slug, "core");
        // No folder was created or moved by alias changes.
        assert!(root.is_dir());
        assert!(!dirs
            .projects_dir()
            .expect("projects dir")
            .join("mine")
            .exists());
        assert!(!dirs
            .projects_dir()
            .expect("projects dir")
            .join("other")
            .exists());

        catalog
            .clear_project_alias(project.hrn())
            .expect("clear alias");
        assert!(catalog.resolve_project("other").is_none());
        assert_eq!(
            catalog
                .resolve_project(&project.hrn().canonical())
                .expect("still by hrn")
                .slug,
            "core"
        );
        cleanup(&dirs);
    }

    #[test]
    fn visible_rename_never_moves_the_folder() {
        let dirs = temp_dirs("rename");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));
        let root = seed_project_dir(&dirs, "core", "src-a");

        let (catalog, _) = LocalCatalog::rebuild(&dirs, &[ws.clone()], &[project.clone()], &[])
            .expect("rebuild 1");
        catalog.save(&dirs).expect("save 1");
        assert_eq!(
            catalog
                .resolve_project(&project.hrn().canonical())
                .expect("entry")
                .slug,
            "core"
        );

        // Same identity and source, new display name.
        let renamed = make_project("core-a", "Corely Renamed", "src-a", Some(&ws));
        assert_eq!(renamed.hrn(), project.hrn());
        let (catalog2, _) = LocalCatalog::rebuild(&dirs, &[ws.clone()], &[renamed.clone()], &[])
            .expect("rebuild with previous file");
        assert_eq!(
            catalog2
                .resolve_project(&renamed.hrn().canonical())
                .expect("entry 2")
                .slug,
            "core",
            "previous slug assignment survives a rename"
        );

        // And from the filesystem alone (catalog file deleted):
        // the source-matched directory keeps the project anchored.
        let catalog_path = dirs.catalog_file().expect("catalog path");
        fs::remove_file(&catalog_path).expect("delete catalog");
        let (catalog3, _) =
            LocalCatalog::rebuild(&dirs, &[ws], &[renamed.clone()], &[]).expect("rebuild fresh");
        let entry3 = catalog3
            .resolve_project(&renamed.hrn().canonical())
            .expect("entry 3");
        assert_eq!(entry3.slug, "core");
        assert_eq!(entry3.status, PathStatus::Present);
        assert_eq!(
            catalog3.project_dir(&dirs, renamed.hrn()).expect("dir"),
            root
        );
        cleanup(&dirs);
    }

    #[test]
    fn rebuild_after_deletion_recovers_index_without_touching_project_files() {
        let dirs = temp_dirs("rebuild-deletion");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));
        let root = seed_project_dir(&dirs, "core", "src-a");
        // Sentinels standing in for the durable per-project records
        // the catalog must never rewrite: a pending proposal record,
        // the operation journal and a task document.
        let pending = root.join("backlog/.proposals/op-1/record.toml");
        let journal = root.join("boards.db");
        let task = root.join("tasks/task-1.md");
        seed_file(&pending, "pending proposal op-1");
        fs::write(&journal, b"journal-bytes").expect("seed journal");
        seed_file(&task, "task body");

        let (mut catalog, _) = LocalCatalog::rebuild(&dirs, &[ws.clone()], &[project.clone()], &[])
            .expect("rebuild 1");
        catalog
            .set_project_alias(project.hrn(), "mine")
            .expect("alias");
        catalog.save(&dirs).expect("save");
        let catalog_path = dirs.catalog_file().expect("catalog path");
        fs::remove_file(&catalog_path).expect("delete catalog file");
        assert!(!catalog_path.exists());

        let (rebuilt, report) =
            LocalCatalog::rebuild(&dirs, &[ws], &[project.clone()], &[]).expect("rebuild 2");
        assert!(!report.previous_catalog_unreadable);
        let entry = rebuilt
            .resolve_project(&project.hrn().canonical())
            .expect("identity recovered");
        assert_eq!(entry.slug, "core");
        assert_eq!(entry.status, PathStatus::Present);
        // Declared index-data loss: the custom alias lived only in
        // the deleted file and resets to none.
        assert_eq!(entry.alias, None);
        assert!(rebuilt.resolve_project("mine").is_none());
        // Durable project files survived byte for byte.
        assert_eq!(
            fs::read_to_string(&pending).expect("pending survives"),
            "pending proposal op-1"
        );
        assert_eq!(
            fs::read(&journal).expect("journal survives"),
            b"journal-bytes"
        );
        assert_eq!(
            fs::read_to_string(&task).expect("task survives"),
            "task body"
        );

        // Save/load round-trip preserves the rebuilt index.
        rebuilt.save(&dirs).expect("save rebuilt");
        let loaded = LocalCatalog::load(&dirs).expect("reload");
        assert_eq!(loaded, rebuilt);

        // A corrupt previous file is reported, not fatal: the
        // rebuild still recovers identities from registry + scan.
        seed_file(&catalog_path, "version = 99\nproject = \"nonsense\"\n");
        let (recovered, report2) =
            LocalCatalog::rebuild(&dirs, &[], &[project.clone()], &[]).expect("rebuild 3");
        assert!(report2.previous_catalog_unreadable);
        assert_eq!(
            recovered
                .resolve_project(&project.hrn().canonical())
                .expect("recovered")
                .slug,
            "core"
        );
        cleanup(&dirs);
    }

    #[test]
    fn missing_directory_is_marked_and_never_recreated() {
        let dirs = temp_dirs("missing");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));
        let expected_dir = dirs.managed_project_path("core").expect("path");

        let (mut catalog, report) =
            LocalCatalog::rebuild(&dirs, &[ws], &[project.clone()], &[]).expect("rebuild");
        assert_eq!(report.projects_missing, 1);
        let entry = catalog
            .resolve_project(&project.hrn().canonical())
            .expect("entry");
        assert_eq!(entry.status, PathStatus::Missing);
        assert!(
            !expected_dir.exists(),
            "rebuild must not create the directory"
        );

        // The store creates the directory later; refresh flips the
        // status without the catalog creating anything itself.
        let refresh = catalog.refresh_paths(&dirs).expect("refresh");
        assert_eq!(refresh, RefreshReport::default());
        seed_project_dir(&dirs, "core", "src-a");
        let refresh = catalog.refresh_paths(&dirs).expect("refresh 2");
        assert_eq!(refresh.became_present, 1);
        assert_eq!(
            catalog
                .resolve_project(&project.hrn().canonical())
                .expect("entry 2")
                .status,
            PathStatus::Present
        );
        fs::remove_dir_all(&expected_dir).expect("remove dir");
        let refresh = catalog.refresh_paths(&dirs).expect("refresh 3");
        assert_eq!(refresh.became_missing, 1);
        assert!(!expected_dir.exists());
        cleanup(&dirs);
    }

    #[test]
    fn reassignment_requires_explicit_order() {
        let dirs = temp_dirs("reassignment");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        let in_a = make_project("core-a", "Core", "src-a", Some(&ws_a));
        let in_b = in_a.with_workspace(&ws_b).expect("reassign source record");

        let mut catalog = LocalCatalog::new();
        catalog.record_workspace(&ws_a);
        catalog.record_workspace(&ws_b);
        catalog
            .record_project(&dirs, &in_a, ReassignmentPolicy::Refuse)
            .expect("record in a");
        catalog
            .set_project_alias(in_a.hrn(), "mine")
            .expect("alias");

        let refused = catalog
            .record_project(&dirs, &in_b, ReassignmentPolicy::Refuse)
            .expect_err("silent reassignment must be refused");
        assert!(
            matches!(refused, CatalogError::WorkspaceReassignmentRefused { .. }),
            "{refused}"
        );
        let entry = catalog
            .resolve_project(&in_a.hrn().canonical())
            .expect("entry unchanged");
        assert_eq!(entry.workspace_hrn, ws_a.hrn().clone());

        let effective = catalog
            .record_project(&dirs, &in_b, ReassignmentPolicy::ExplicitOrder)
            .expect("explicit order records");
        assert_eq!(effective.workspace_hrn(), Some(ws_b.hrn()));
        assert_eq!(effective.hrn(), in_a.hrn());
        let entry = catalog
            .resolve_project(&in_a.hrn().canonical())
            .expect("entry moved");
        assert_eq!(entry.workspace_hrn, ws_b.hrn().clone());
        assert_eq!(entry.slug, "core");
        assert_eq!(entry.alias.as_deref(), Some("mine"));
        cleanup(&dirs);
    }

    #[test]
    fn implicit_personal_workspace_keeps_project_identity() {
        let dirs = temp_dirs("personal");
        let project = make_project("core-a", "Core", "src-a", None);
        assert_eq!(project.workspace_hrn(), None);

        let mut catalog = LocalCatalog::new();
        let effective = catalog
            .record_project(&dirs, &project, ReassignmentPolicy::Refuse)
            .expect("record");
        let personal_canonical = "hrn:hodei:boards:global:acme:Workspace/personal";
        assert_eq!(effective.hrn(), project.hrn(), "identity unchanged");
        assert_eq!(
            effective.workspace_hrn().expect("assigned").canonical(),
            personal_canonical
        );
        let entry = catalog
            .resolve_project(&project.hrn().canonical())
            .expect("entry");
        assert_eq!(entry.workspace_hrn.canonical(), personal_canonical);
        assert!(catalog.resolve_workspace(personal_canonical).is_some());

        // Rebuild applies the same assignment from the registry record.
        let (rebuilt, report) =
            LocalCatalog::rebuild(&dirs, &[], &[project.clone()], &[]).expect("rebuild");
        assert_eq!(report.workspaces, 1);
        assert_eq!(
            rebuilt
                .resolve_project(&project.hrn().canonical())
                .expect("rebuilt entry")
                .workspace_hrn
                .canonical(),
            personal_canonical
        );
        cleanup(&dirs);
    }

    #[test]
    fn groups_validate_membership_and_answer_the_inverse_query() {
        let dirs = temp_dirs("groups");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        let proj_a = make_project("core-a", "Core A", "src-a", Some(&ws_a));
        let proj_b = make_project("core-b", "Core B", "src-b", Some(&ws_a));
        let proj_c = make_project("core-c", "Core C", "src-c", Some(&ws_b));

        let mut catalog = LocalCatalog::new();
        for project in [&proj_a, &proj_b, &proj_c] {
            catalog
                .record_project(&dirs, project, ReassignmentPolicy::Refuse)
                .expect("record project");
        }
        let group = ProjectGroup::new(
            PARTITION,
            REGION,
            ACCOUNT,
            "pipelinek",
            "PipelineK",
            ws_a.hrn().clone(),
            vec![proj_a.hrn().clone(), proj_b.hrn().clone()],
        )
        .expect("group");
        catalog
            .record_group(&group, &[proj_a.clone(), proj_b.clone(), proj_c.clone()])
            .expect("valid group records");
        let for_a = catalog.groups_for_project(proj_a.hrn());
        assert_eq!(for_a.len(), 1);
        assert_eq!(for_a[0].hrn, group.hrn().clone());
        assert_eq!(for_a[0].members.len(), 2);
        assert!(catalog.groups_for_project(proj_c.hrn()).is_empty());
        assert_eq!(catalog.groups_in_workspace(ws_a.hrn()).len(), 1);
        assert!(catalog.groups_in_workspace(ws_b.hrn()).is_empty());

        // A bare-HRN group smuggling a foreign-workspace member is
        // refused by resolution, even though the core constructor
        // admitted it.
        let foreign = ProjectGroup::new(
            PARTITION,
            REGION,
            ACCOUNT,
            "mixed",
            "Mixed",
            ws_a.hrn().clone(),
            vec![proj_a.hrn().clone(), proj_c.hrn().clone()],
        )
        .expect("core admits bare hrns");
        let error = catalog
            .record_group(&foreign, &[proj_a.clone(), proj_b.clone(), proj_c.clone()])
            .expect_err("foreign member must be refused");
        assert!(
            matches!(error, CatalogError::GroupWorkspaceMismatch { .. }),
            "{error}"
        );
        assert_eq!(catalog.groups().len(), 1, "nothing was stored");

        let ghost = Hrn::parse(&format!(
            "hrn:{PARTITION}:boards:{REGION}:{ACCOUNT}:Project/ghost"
        ))
        .expect("ghost hrn");
        let unknown = ProjectGroup::new(
            PARTITION,
            REGION,
            ACCOUNT,
            "ghostly",
            "Ghostly",
            ws_a.hrn().clone(),
            vec![ghost],
        )
        .expect("core admits unknown member hrn");
        let error = catalog
            .record_group(&unknown, &[])
            .expect_err("unknown member");
        assert!(
            matches!(error, CatalogError::UnknownGroupMember { .. }),
            "{error}"
        );

        // Rebuild applies the same validation to registry groups.
        let projects = vec![proj_a.clone(), proj_b.clone(), proj_c.clone()];
        let (rebuilt, report) = LocalCatalog::rebuild(
            &dirs,
            &[ws_a.clone(), ws_b.clone()],
            &projects,
            &[group.clone()],
        )
        .expect("rebuild with valid group");
        assert_eq!(report.groups, 1);
        assert_eq!(rebuilt.groups_for_project(proj_b.hrn()).len(), 1);
        let error = LocalCatalog::rebuild(&dirs, &[], &projects, &[foreign])
            .expect_err("rebuild must refuse the foreign group");
        assert!(
            matches!(error, CatalogError::GroupWorkspaceMismatch { .. }),
            "{error}"
        );
        cleanup(&dirs);
    }

    #[test]
    fn legacy_projects_dir_without_catalog_opens_and_adopts() {
        let dirs = temp_dirs("legacy");
        let root = seed_project_dir(&dirs, "demo", "local-demo");
        // No catalog file exists yet: loading is an empty catalog,
        // and the historical managed path resolves unchanged.
        let loaded = LocalCatalog::load(&dirs).expect("load without file");
        assert!(loaded.projects().is_empty());
        assert!(loaded.locals().is_empty());
        assert_eq!(
            dirs.managed_project_path("demo").expect("path"),
            root,
            "pre-catalogue installations open at the same path"
        );

        let (catalog, report) = LocalCatalog::rebuild(&dirs, &[], &[], &[]).expect("rebuild");
        assert_eq!(report.locals_adopted, 1);
        let adopted = catalog.resolve_local("demo").expect("adopted");
        assert_eq!(adopted.source_key, source_hrn("local-demo"));
        assert_eq!(adopted.status, PathStatus::Present);
        assert!(root.join(PROJECT_MANIFEST_FILE).is_file());
        cleanup(&dirs);
    }

    #[test]
    fn orphan_directory_is_adopted_never_stolen() {
        let dirs = temp_dirs("orphan");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));
        // `projects/core` belongs to another source identity.
        let orphan_root = seed_project_dir(&dirs, "core", "src-foreign");
        seed_file(&orphan_root.join("foreign.txt"), "not yours");

        let (catalog, report) =
            LocalCatalog::rebuild(&dirs, &[ws], &[project.clone()], &[]).expect("rebuild");
        assert_eq!(report.locals_adopted, 1);
        let entry = catalog
            .resolve_project(&project.hrn().canonical())
            .expect("entry");
        assert_eq!(entry.slug, "core-2");
        assert_eq!(entry.status, PathStatus::Missing);
        let local = catalog.resolve_local("core").expect("orphan adopted");
        assert_eq!(local.source_key, source_hrn("src-foreign"));
        assert_eq!(
            fs::read_to_string(orphan_root.join("foreign.txt")).expect("orphan intact"),
            "not yours"
        );
        assert!(!orphan_root.join("core-2").exists());
        cleanup(&dirs);
    }

    #[test]
    fn invalid_catalog_file_is_a_typed_error() {
        let dirs = temp_dirs("invalid");
        let path = dirs.catalog_file().expect("catalog path");
        seed_file(&path, "version = 99\n");
        let error = LocalCatalog::load(&dirs).expect_err("bad version");
        assert!(
            matches!(
                error,
                CatalogError::Dirs(DirsError::InvalidPersonalFile { .. })
            ),
            "{error}"
        );
        seed_file(&path, "project = \"only-one-field\"\n");
        let error = LocalCatalog::load(&dirs).expect_err("missing version");
        assert!(
            matches!(
                error,
                CatalogError::Dirs(DirsError::InvalidPersonalFile { .. })
            ),
            "{error}"
        );
        cleanup(&dirs);
    }

    #[test]
    fn derived_slugs_skip_the_reserved_name_and_empty_names() {
        let dirs = temp_dirs("slug-rules");
        let backlog_named = make_project("backlog-proj", "Backlog", "src-a", None);
        let bang_named = make_project("bang-proj", "!!!", "src-b", None);
        let bang_named_2 = make_project("bang-proj-2", "!!!", "src-c", None);
        let (catalog, _) = LocalCatalog::rebuild(
            &dirs,
            &[],
            &[backlog_named.clone(), bang_named.clone(), bang_named_2],
            &[],
        )
        .expect("rebuild");
        assert_eq!(
            catalog
                .resolve_project(&backlog_named.hrn().canonical())
                .expect("backlog project")
                .slug,
            "backlog-2"
        );
        assert_eq!(
            catalog
                .resolve_project(&bang_named.hrn().canonical())
                .expect("bang project")
                .slug,
            "local"
        );
        cleanup(&dirs);
    }

    #[test]
    fn rebuild_reserves_previous_slug_of_missing_project_against_new_lower_hrn() {
        let dirs = temp_dirs("reserve-previous-slug");
        let ws = make_workspace("ws-a", "Alpha");
        // A sorts after B by canonical HRN but was catalogued first.
        let proj_a = make_project("core-z", "Core", "src-z", Some(&ws));
        let proj_b = make_project("core-a", "Core", "src-a", Some(&ws));

        // First catalogue A alone: it takes `core` and its folder
        // stays absent (Missing), so nothing durable holds the slug
        // besides the previous catalog file.
        let (catalog, report) = LocalCatalog::rebuild(&dirs, &[ws.clone()], &[proj_a.clone()], &[])
            .expect("rebuild with a only");
        assert_eq!(report.projects_missing, 1);
        assert_eq!(
            catalog
                .resolve_project(&proj_a.hrn().canonical())
                .expect("a catalogued")
                .slug,
            "core"
        );
        catalog.save(&dirs).expect("save previous catalog");

        // A new project B with a smaller HRN and the same visible
        // name arrives. B must not take A's reserved `core`.
        let (rebuilt, report) =
            LocalCatalog::rebuild(&dirs, &[ws], &[proj_b.clone(), proj_a.clone()], &[])
                .expect("rebuild with a and b");
        assert_eq!(report.projects_missing, 2);
        let entry_a = rebuilt
            .resolve_project(&proj_a.hrn().canonical())
            .expect("a rebuilt");
        let entry_b = rebuilt
            .resolve_project(&proj_b.hrn().canonical())
            .expect("b rebuilt");
        assert_eq!(entry_a.slug, "core", "previous slug is for life");
        assert_eq!(entry_a.status, PathStatus::Missing);
        assert_ne!(entry_b.slug, "core", "new lower-HRN project stole the slug");
        assert_eq!(entry_b.slug, "core-2");
        cleanup(&dirs);
    }

    #[test]
    fn rebuild_marks_present_folder_without_readable_manifest_like_refresh() {
        let dirs = temp_dirs("present-without-manifest");
        let ws = make_workspace("ws-a", "Alpha");
        let project = make_project("core-a", "Core", "src-a", Some(&ws));

        // Catalogue first with no folder: slug `core`, Missing.
        let (catalog, _) = LocalCatalog::rebuild(&dirs, &[ws.clone()], &[project.clone()], &[])
            .expect("rebuild without folder");
        catalog.save(&dirs).expect("save catalog");

        // The folder appears but its manifest carries no legible
        // source_key, so the scan cannot anchor identity from it.
        let root = dirs.managed_project_path("core").expect("managed path");
        fs::create_dir_all(root.join("tasks")).expect("seed folder");
        fs::write(
            root.join(PROJECT_MANIFEST_FILE),
            "version = 1\nsource_key = \"not-a-hrn\"\n",
        )
        .expect("seed unreadable manifest");

        let (mut rebuilt, report) = LocalCatalog::rebuild(&dirs, &[ws], &[project.clone()], &[])
            .expect("rebuild with folder");
        assert_eq!(report.projects_present, 1);
        assert_eq!(report.projects_missing, 0);
        assert_eq!(report.locals_adopted, 0);
        let entry = rebuilt
            .resolve_project(&project.hrn().canonical())
            .expect("entry");
        assert_eq!(entry.slug, "core");
        assert_eq!(entry.status, PathStatus::Present);

        // Refresh agrees: no Missing -> Present flapping.
        let refresh = rebuilt.refresh_paths(&dirs).expect("refresh");
        assert_eq!(refresh, RefreshReport::default());
        assert_eq!(
            rebuilt
                .resolve_project(&project.hrn().canonical())
                .expect("entry after refresh")
                .status,
            PathStatus::Present
        );
        cleanup(&dirs);
    }

    #[test]
    fn catalog_file_with_duplicate_project_alias_is_rejected() {
        let dirs = temp_dirs("duplicate-alias");
        let ws = make_workspace("ws-a", "Alpha");
        let proj_a = make_project("core-a", "Core A", "src-a", Some(&ws));
        let proj_b = make_project("core-b", "Core B", "src-b", Some(&ws));
        let ws_hrn = ws.hrn().canonical();
        let path = dirs.catalog_file().expect("catalog path");
        seed_file(
            &path,
            &format!(
                "version = 1\nworkspace = \"{ws_hrn}|\"\nproject = \"{}|{ws_hrn}|mine|core-a|missing\"\nproject = \"{}|{ws_hrn}|mine|core-b|missing\"\n",
                proj_a.hrn().canonical(),
                proj_b.hrn().canonical()
            ),
        );
        let error = LocalCatalog::load(&dirs).expect_err("duplicate alias must be rejected");
        assert!(
            matches!(
                error,
                CatalogError::Dirs(DirsError::InvalidPersonalFile { .. })
            ),
            "{error}"
        );
        cleanup(&dirs);
    }

    #[test]
    fn group_create_add_remove_delete_round_trip_through_save_load() {
        let dirs = temp_dirs("group-crud");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        let proj_a = make_project("core-a", "Core", "src-a", Some(&ws_a));
        let proj_b = make_project("core-b", "Core", "src-b", Some(&ws_a));
        let proj_c = make_project("core-c", "Core", "src-c", Some(&ws_b));
        let mut catalog = LocalCatalog::new();
        for project in [&proj_a, &proj_b, &proj_c] {
            catalog
                .record_project(&dirs, project, ReassignmentPolicy::Refuse)
                .expect("record project");
        }

        let group = catalog
            .create_group(ws_a.hrn(), "Pipeline K")
            .expect("create group");
        assert!(group.members.is_empty());
        assert_eq!(catalog.groups().len(), 1);
        let second = catalog
            .create_group(ws_a.hrn(), "Pipeline K")
            .expect("create same-named group");
        assert_ne!(second.hrn, group.hrn, "same name never overwrites");
        catalog.delete_group(&second.hrn).expect("delete second");

        let group = catalog
            .add_group_member(&group.hrn, proj_a.hrn())
            .expect("add a");
        let group = catalog
            .add_group_member(&group.hrn, proj_b.hrn())
            .expect("add b");
        let again = catalog
            .add_group_member(&group.hrn, proj_a.hrn())
            .expect("add a again is idempotent");
        assert_eq!(again.members.len(), 2);
        assert_eq!(
            catalog
                .resolve_group(&group.hrn.canonical())
                .expect("resolve"),
            again
        );
        assert!(catalog.resolve_group("no-such-group").is_none());

        let foreign = catalog
            .add_group_member(&group.hrn, proj_c.hrn())
            .expect_err("foreign workspace member refused");
        assert!(
            matches!(foreign, CatalogError::GroupWorkspaceMismatch { .. }),
            "{foreign}"
        );
        let ghost = Hrn::parse(&format!(
            "hrn:{PARTITION}:boards:{REGION}:{ACCOUNT}:Project/ghost"
        ))
        .expect("ghost hrn");
        let unknown_project = catalog
            .add_group_member(&group.hrn, &ghost)
            .expect_err("unknown project refused");
        assert!(
            matches!(unknown_project, CatalogError::UnknownProject(_)),
            "{unknown_project}"
        );

        let group = catalog
            .remove_group_member(&group.hrn, proj_b.hrn())
            .expect("remove b");
        assert_eq!(group.members, vec![proj_a.hrn().clone()]);
        let absent = catalog
            .remove_group_member(&group.hrn, proj_b.hrn())
            .expect_err("absent membership refused");
        assert!(
            matches!(absent, CatalogError::UnknownGroupMember { .. }),
            "{absent}"
        );

        catalog.save(&dirs).expect("save");
        let loaded = LocalCatalog::load(&dirs).expect("load");
        let reloaded = loaded
            .resolve_group(&group.hrn.canonical())
            .expect("reloaded");
        assert_eq!(reloaded.members, vec![proj_a.hrn().clone()]);

        let mut loaded = loaded;
        let deleted = loaded.delete_group(&group.hrn).expect("delete");
        assert_eq!(deleted.hrn, group.hrn.clone());
        assert!(loaded.groups().is_empty());
        let gone = loaded
            .delete_group(&group.hrn)
            .expect_err("second delete refused");
        assert!(matches!(gone, CatalogError::UnknownGroup(_)), "{gone}");
        cleanup(&dirs);
    }

    #[test]
    fn scoped_query_filters_paginate_and_reports_partial_coverage() {
        let dirs = temp_dirs("scoped-query");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        // proj_a and proj_c share the visible name "Core".
        let proj_a = make_project("core-a", "Core", "src-a", Some(&ws_a));
        let proj_b = make_project("core-b", "Other", "src-b", Some(&ws_a));
        let proj_c = make_project("core-c", "Core", "src-c", Some(&ws_b));
        let proj_d = make_project("core-d", "Extra", "src-d", Some(&ws_a));
        let mut catalog = LocalCatalog::new();
        for project in [&proj_a, &proj_b, &proj_c, &proj_d] {
            catalog
                .record_project(&dirs, project, ReassignmentPolicy::Refuse)
                .expect("record project");
        }
        let group = catalog.create_group(ws_a.hrn(), "Team").expect("group");
        catalog
            .add_group_member(&group.hrn, proj_a.hrn())
            .expect("add a");
        catalog
            .add_group_member(&group.hrn, proj_b.hrn())
            .expect("add b");

        let canon = |page: &ScopedProjectPage| {
            page.projects
                .iter()
                .map(|entry| entry.hrn.canonical())
                .collect::<Vec<_>>()
        };
        let all: Vec<Hrn> = catalog
            .projects()
            .iter()
            .map(|entry| entry.hrn.clone())
            .collect();

        // No group and no filters: everything authorized, paged stably.
        let first = catalog
            .query_projects_scoped(&ScopedProjectQuery::default(), &all, 0, 2)
            .expect("first page");
        assert_eq!(first.total, 4);
        assert_eq!(first.projects.len(), 2);
        assert!(!first.is_partial() && first.allows_bulk_write());
        let second = catalog
            .query_projects_scoped(&ScopedProjectQuery::default(), &all, 2, 2)
            .expect("second page");
        let mut union = canon(&first);
        union.extend(canon(&second));
        union.sort();
        let mut expected: Vec<String> = all.iter().map(|hrn| hrn.canonical()).collect();
        expected.sort();
        assert_eq!(union, expected);

        let by_group = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    group_hrns: vec![group.hrn.clone()],
                    ..Default::default()
                },
                &all,
                0,
                10,
            )
            .expect("by group");
        assert_eq!(
            canon(&by_group),
            vec![proj_a.hrn().canonical(), proj_b.hrn().canonical()]
        );

        let by_space = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    workspace_hrns: vec![ws_b.hrn().clone()],
                    ..Default::default()
                },
                &all,
                0,
                10,
            )
            .expect("by space");
        assert_eq!(canon(&by_space), vec![proj_c.hrn().canonical()]);

        let by_project = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    project_hrns: vec![proj_c.hrn().clone()],
                    ..Default::default()
                },
                &all,
                0,
                10,
            )
            .expect("by project");
        assert_eq!(
            canon(&by_project),
            vec![proj_c.hrn().canonical()],
            "the homonym in the other workspace stays distinct"
        );

        // Authorization narrows every source; an explicit
        // unauthorized project is a missing source, a group member
        // outside the authorized set is simply filtered out.
        let subset: Vec<Hrn> = [proj_a.hrn(), proj_b.hrn(), proj_c.hrn()]
            .into_iter()
            .cloned()
            .collect();
        let narrowed = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    workspace_hrns: vec![ws_a.hrn().clone()],
                    ..Default::default()
                },
                &subset,
                0,
                10,
            )
            .expect("narrowed by authorization");
        assert_eq!(
            canon(&narrowed),
            vec![proj_a.hrn().canonical(), proj_b.hrn().canonical()]
        );
        assert!(!narrowed.is_partial());
        let explicit = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    project_hrns: vec![proj_d.hrn().clone()],
                    ..Default::default()
                },
                &subset,
                0,
                10,
            )
            .expect("explicit unauthorized project");
        assert!(explicit.projects.is_empty());
        assert_eq!(
            explicit.missing_sources,
            vec![format!("project:{}", proj_d.hrn().canonical())]
        );
        assert!(explicit.is_partial() && !explicit.allows_bulk_write());

        let unknown_group = Hrn::parse(&format!(
            "hrn:{PARTITION}:boards:{REGION}:{ACCOUNT}:ProjectGroup/nope"
        ))
        .expect("unknown group hrn");
        let partial = catalog
            .query_projects_scoped(
                &ScopedProjectQuery {
                    group_hrns: vec![unknown_group.clone()],
                    ..Default::default()
                },
                &all,
                0,
                10,
            )
            .expect("unknown group is partial, not an error");
        assert_eq!(
            partial.missing_sources,
            vec![format!("group:{}", unknown_group.canonical())]
        );
        assert!(partial.is_partial() && !partial.allows_bulk_write());

        let bad_page = catalog
            .query_projects_scoped(&ScopedProjectQuery::default(), &all, 0, 0)
            .expect_err("zero limit refused");
        assert!(
            matches!(bad_page, CatalogError::InvalidPagination { .. }),
            "{bad_page}"
        );
        cleanup(&dirs);
    }

    #[test]
    fn project_name_candidates_distinguish_unknown_from_shared_visible_name() {
        // Goldfish F1 (HDB-404): a reference that names no
        // catalogued project (0 candidates) is unknown and must be
        // reportable as a missing source, while a visible name
        // shared by 2+ projects is ambiguous and must never
        // resolve silently. Exact HRN/alias/slug resolution keeps
        // its documented precedence (see resolve_project).
        let dirs = temp_dirs("name-candidates");
        let ws_a = make_workspace("ws-a", "Alpha");
        let ws_b = make_workspace("ws-b", "Beta");
        let proj_a = make_project("core-a", "Core", "src-a", Some(&ws_a));
        let proj_b = make_project("core-b", "Core", "src-b", Some(&ws_b));
        let proj_c = make_project("solo", "Solo", "src-c", Some(&ws_a));
        let mut catalog = LocalCatalog::new();
        for project in [&proj_a, &proj_b, &proj_c] {
            catalog
                .record_project(&dirs, project, ReassignmentPolicy::Refuse)
                .expect("record project");
        }
        // The shared visible name derives slug bases core/core-2.
        let slugs: Vec<String> = catalog
            .projects()
            .iter()
            .map(|entry| entry.slug.clone())
            .collect();
        assert!(slugs.contains(&"core".to_string()), "{slugs:?}");
        assert!(slugs.contains(&"core-2".to_string()), "{slugs:?}");

        let shared = catalog.project_name_candidates("Core");
        assert_eq!(
            shared
                .iter()
                .map(|entry| entry.hrn.canonical())
                .collect::<Vec<_>>(),
            vec![proj_a.hrn().canonical(), proj_b.hrn().canonical()],
            "the shared visible name has two candidates"
        );
        assert_eq!(catalog.project_name_candidates("Solo").len(), 1);
        assert!(
            catalog.project_name_candidates("nope-alias").is_empty(),
            "an unknown alias has zero candidates"
        );
        // The helper never resolves: the visible name itself still
        // does not resolve, the exact slug still does.
        assert!(catalog.resolve_project("Core").is_none());
        assert_eq!(
            catalog
                .resolve_project("core")
                .expect("exact slug resolves")
                .hrn,
            proj_a.hrn().clone()
        );
        cleanup(&dirs);
    }
}
