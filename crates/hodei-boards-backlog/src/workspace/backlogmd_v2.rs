//! Read-only Backlog.md 2.x multiproject workspaces (HDB-376).
//!
//! Backlog.md 2.x turns the root `projects` configuration key into a list
//! of project mounts (`./apps/storefront`). Version 1.57.4 used the same
//! key as a task category label list, so this reader only treats
//! `projects` as mounts when at least one entry is path-like or names an
//! existing directory under the root. Reading never creates a directory,
//! lock, manifest or checkout: the workspace stays a catalog of physical
//! mounts and never redefines the logical Hodei Workspace.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::parse_config;
use crate::project::resolve_backlog_directory;

use super::manifest::{directory_identity, node_io_message, resolve_lexical};

const MAX_WORKSPACE_DEPTH: usize = 16;

/// One project mount configured in a Backlog.md 2.x workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogMd2xProject {
    /// Slugified project key derived from the mount folder name.
    pub id: String,
    /// Tree path when mounts nest: `parent/child` identifiers.
    pub tree_path: String,
    /// Mount value as written in the root configuration.
    pub mount: String,
    /// Absolute mount path, symlink-resolved when it exists.
    pub path: PathBuf,
    /// Root-relative display path using forward slashes.
    pub relative_path: String,
    /// Child configuration `project_name`, when present.
    pub name: Option<String>,
    /// Why this mount cannot be read, when it cannot.
    pub error: Option<String>,
    /// Child project IDs mounted by this project, in configuration order.
    pub children: Vec<String>,
    /// Whether a Groma bundle is present beside the mount. Groma is never
    /// interpreted as authority and its bytes are never read here.
    pub has_groma: bool,
}

/// A parsed Backlog.md 2.x multiproject workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogMd2xWorkspace {
    /// Canonical workspace root directory.
    pub root: PathBuf,
    /// Root configuration file declaring the mounts.
    pub config_path: PathBuf,
    /// Mounted projects in resolution order.
    pub projects: Vec<BacklogMd2xProject>,
    /// Root `labels` configuration, already present after the 1.x category
    /// migration.
    pub labels: Vec<String>,
}

/// Whether a `projects` entry reads as a path mount rather than a category
/// label: a relative prefix, any separator or an absolute path.
#[must_use]
pub fn is_path_like_mount(raw: &str) -> bool {
    let mount = raw.trim().replace('\\', "/");
    if mount.is_empty() {
        return false;
    }
    mount.starts_with("./")
        || mount.starts_with("../")
        || mount.contains('/')
        || Path::new(&mount).is_absolute()
}

fn normalized_mount(raw: &str) -> String {
    raw.trim().replace('\\', "/")
}

fn slugify_project_id(raw: &str) -> String {
    let mapped: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let mut collapsed = String::with_capacity(mapped.len());
    let mut previous_dash = false;
    for ch in mapped.chars() {
        if ch == '-' {
            if !previous_dash {
                collapsed.push('-');
            }
            previous_dash = true;
        } else {
            collapsed.push(ch);
            previous_dash = false;
        }
    }
    let trimmed = collapsed.trim_matches(|ch| ch == '-' || ch == '_');
    if trimmed.is_empty() {
        "project".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_relative_path(root: &Path, target: &Path) -> String {
    match target.strip_prefix(root) {
        Ok(relative) => {
            let rendered = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if rendered.is_empty() {
                ".".to_string()
            } else if rendered.starts_with("./") || rendered.starts_with("../") {
                rendered
            } else {
                format!("./{rendered}")
            }
        }
        Err(_) => target.display().to_string(),
    }
}

fn detect_groma_bundle(project_dir: &Path) -> bool {
    [
        "groma/config.json",
        "groma/index.md",
        ".groma/config.json",
        ".groma/index.md",
    ]
    .iter()
    .any(|relative| project_dir.join(relative).exists())
}

struct WalkState {
    root: PathBuf,
    root_identity: String,
    projects: Vec<BacklogMd2xProject>,
    used_ids: HashMap<String, String>,
    used_names: HashMap<String, String>,
    mounted: HashMap<String, usize>,
}

impl WalkState {
    fn push_entry(&mut self, parent: Option<usize>, entry: BacklogMd2xProject) -> usize {
        let id = entry.id.clone();
        let index = self.projects.len();
        self.projects.push(entry);
        if let Some(parent_index) = parent {
            if !self.projects[parent_index].children.contains(&id) {
                self.projects[parent_index].children.push(id);
            }
        }
        index
    }

    fn visit(
        &mut self,
        parent: Option<usize>,
        parent_dir: &Path,
        parent_tree_path: &str,
        parent_path: Option<&str>,
        mounts: &[String],
        ancestors: &HashSet<String>,
        depth: usize,
    ) {
        if depth > MAX_WORKSPACE_DEPTH {
            return;
        }
        let mut siblings_by_identity: HashMap<String, String> = HashMap::new();
        let mount_display = parent_path.unwrap_or(".");
        for raw in mounts {
            let mount = normalized_mount(raw);
            let candidate = if mount.is_empty() {
                parent_dir.to_path_buf()
            } else {
                resolve_lexical(parent_dir, &mount)
            };
            let basename = candidate
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "project".to_string());
            let id = slugify_project_id(&basename);
            let tree_path = if parent_tree_path.is_empty() {
                id.clone()
            } else {
                format!("{parent_tree_path}/{id}")
            };
            let mut entry = BacklogMd2xProject {
                id: id.clone(),
                tree_path: tree_path.clone(),
                mount: mount.clone(),
                path: candidate.clone(),
                relative_path: format_relative_path(&self.root, &candidate),
                name: None,
                error: None,
                children: Vec::new(),
                has_groma: false,
            };
            if mount.is_empty() {
                entry.error = Some(format!(
                    "Empty workspace project mount under {mount_display}."
                ));
                self.push_entry(parent, entry);
                continue;
            }
            let real_target = match fs::canonicalize(&candidate) {
                Ok(real_target) => match fs::metadata(&real_target) {
                    Ok(metadata) if metadata.is_dir() => real_target,
                    Ok(_) => {
                        entry.error =
                            Some(format!("Not a project directory: {}", candidate.display()));
                        self.push_entry(parent, entry);
                        continue;
                    }
                    Err(error) => {
                        entry.error = Some(node_io_message("lstat", &candidate, &error));
                        self.push_entry(parent, entry);
                        continue;
                    }
                },
                Err(error) => {
                    entry.error = Some(node_io_message("lstat", &candidate, &error));
                    self.push_entry(parent, entry);
                    continue;
                }
            };
            entry.path = real_target.clone();
            entry.relative_path = format_relative_path(&self.root, &real_target);
            let resolution = resolve_backlog_directory(&real_target);
            let Some(config_path) = resolution.config_path.clone() else {
                entry.error = Some(format!(
                    "No Backlog project configuration at {}.",
                    real_target.display()
                ));
                self.push_entry(parent, entry);
                continue;
            };
            let child_config = fs::read_to_string(&config_path)
                .map_err(|error| node_io_message("open", &config_path, &error))
                .and_then(|content| {
                    parse_config(&content, &config_path)
                        .map(|document| document.config)
                        .map_err(|error| error.to_string())
                });
            let child_config = match child_config {
                Ok(config) => config,
                Err(message) => {
                    entry.error = Some(message);
                    self.push_entry(parent, entry);
                    continue;
                }
            };
            let data_dir = resolution
                .backlog_path
                .clone()
                .unwrap_or_else(|| real_target.join("backlog"));
            let identity = match directory_identity(&data_dir) {
                Ok(identity) => identity,
                Err(message) => {
                    entry.error = Some(message);
                    self.push_entry(parent, entry);
                    continue;
                }
            };
            if identity == self.root_identity || ancestors.contains(&identity) {
                let overlap = if identity == self.root_identity {
                    ".".to_string()
                } else {
                    parent_path.unwrap_or(".").to_string()
                };
                entry.error = Some(format!(
                    "Workspace project cycle or storage overlap with \"{overlap}\"."
                ));
                self.push_entry(parent, entry);
                continue;
            }
            if let Some(previous_id) = siblings_by_identity.get(&identity) {
                entry.error = Some(format!("Same project data directory as \"{previous_id}\"."));
                self.push_entry(parent, entry);
                continue;
            }
            siblings_by_identity.insert(identity.clone(), id.clone());
            if let Some(existing_index) = self.mounted.get(&identity).copied() {
                let existing_id = self.projects[existing_index].id.clone();
                if let Some(parent_index) = parent {
                    if !self.projects[parent_index].children.contains(&existing_id) {
                        self.projects[parent_index].children.push(existing_id);
                    }
                }
                continue;
            }
            if let Some(location) = self.used_ids.get(&id).cloned() {
                entry.error = Some(format!(
                    "Duplicate project name \"{id}\" (already mounted at {location}). Workspace project names must be unique."
                ));
                self.push_entry(parent, entry);
                continue;
            }
            if !child_config.project_name.trim().is_empty() {
                let project_name = child_config.project_name.trim().to_string();
                let normalized_name = project_name.to_lowercase();
                if let Some(location) = self.used_names.get(&normalized_name).cloned() {
                    entry.error = Some(format!(
                        "Duplicate project name \"{project_name}\" (already used at {location}). Workspace project names must be unique."
                    ));
                    self.push_entry(parent, entry);
                    continue;
                }
                self.used_names
                    .insert(normalized_name, entry.relative_path.clone());
                entry.name = Some(project_name);
            }
            entry.has_groma = detect_groma_bundle(&real_target);
            self.used_ids
                .insert(id.clone(), entry.relative_path.clone());
            let index = self.push_entry(parent, entry);
            self.mounted.insert(identity.clone(), index);
            let child_mounts = child_config.projects.unwrap_or_default();
            if !child_mounts.is_empty() {
                let mut next_ancestors = ancestors.clone();
                next_ancestors.insert(identity);
                self.visit(
                    Some(index),
                    &real_target,
                    &tree_path,
                    Some(&self.projects[index].relative_path.clone()),
                    &child_mounts,
                    &next_ancestors,
                    depth + 1,
                );
            }
        }
    }
}

/// Reads the `projects` mounts of a Backlog.md 2.x workspace root.
///
/// Returns `Ok(None)` when the root has no `projects` entries or when every
/// entry reads as a 1.57.4 category label instead of a path mount, so a
/// legacy category list is never reinterpreted as a multiproject workspace.
/// An entry is path-like when it starts with `./`/`../`, contains a
/// separator or is absolute; a bare name without separators only counts as a
/// mount when it names an existing directory that contains a readable
/// Backlog configuration. If any entry is path-like, every entry is resolved
/// as a mount and the unresolvable bare ones stay per-entry errors.
/// Mount resolution follows the 2.x tree rules: lexical relative
/// resolution, slugged IDs, nested mounts up to depth 16, sibling data
/// directory conflicts, cycles and duplicate IDs kept as per-entry errors.
///
/// # Errors
///
/// Returns the IO or parse message when the root configuration cannot be
/// read or its data directory identity cannot be computed.
pub fn read_backlogmd_v2_workspace(root: &Path) -> Result<Option<BacklogMd2xWorkspace>, String> {
    let resolution = resolve_backlog_directory(root);
    let Some(config_path) = resolution.config_path.clone() else {
        return Ok(None);
    };
    let content = fs::read_to_string(&config_path)
        .map_err(|error| node_io_message("open", &config_path, &error))?;
    let config = parse_config(&content, &config_path)
        .map_err(|error| error.to_string())?
        .config;
    let Some(entries) = config.projects.as_ref().filter(|values| !values.is_empty()) else {
        return Ok(None);
    };
    let looks_like_mounts = entries.iter().any(|raw| {
        let mount = normalized_mount(raw);
        if is_path_like_mount(raw) {
            return true;
        }
        if mount.is_empty() {
            return false;
        }
        let candidate = root.join(&mount);
        candidate.is_dir() && resolve_backlog_directory(&candidate).config_path.is_some()
    });
    if !looks_like_mounts {
        return Ok(None);
    }
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root_data_dir = resolution
        .backlog_path
        .clone()
        .unwrap_or_else(|| canonical_root.join("backlog"));
    let root_identity = directory_identity(&root_data_dir)?;
    let mut ancestors = HashSet::new();
    ancestors.insert(root_identity.clone());
    let mut state = WalkState {
        root: canonical_root.clone(),
        root_identity,
        projects: Vec::new(),
        used_ids: HashMap::new(),
        used_names: HashMap::new(),
        mounted: HashMap::new(),
    };
    state.visit(None, &canonical_root, "", None, entries, &ancestors, 1);
    Ok(Some(BacklogMd2xWorkspace {
        root: canonical_root,
        config_path,
        projects: state.projects,
        labels: config.labels,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::preview_import;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-backlogmd-v2-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(&path, content).expect("write");
    }

    fn task(id: &str, title: &str, labels: &[&str]) -> String {
        let label_lines = if labels.is_empty() {
            "labels: []\n".to_string()
        } else {
            let mut text = String::from("labels:\n");
            for label in labels {
                text.push_str(&format!("  - {label}\n"));
            }
            text
        };
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2027-01-01T00:00:00Z'\n{label_lines}dependencies: []\npriority: medium\nordinal: 1\n---\n\n## Description\n\n{title} body.\n"
        )
    }

    #[test]
    fn category_lists_are_not_mistaken_for_mounts() {
        let root = scratch("categories");
        write(
            &root,
            "backlog/config.yml",
            "project_name: Legacy\nstatuses: [To Do, Done]\nprojects:\n  - Storefront\n  - Billing\n",
        );
        assert_eq!(
            read_backlogmd_v2_workspace(&root).expect("read"),
            None,
            "1.57.4 categories must stay categories"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_flat_mounts_without_writing_anything() {
        let root = scratch("flat");
        let config = "project_name: Root\nstatuses: [To Do, Done]\nprojects:\n  - ./apps/storefront\n  - ./services/billing\n";
        write(&root, "backlog/config.yml", config);
        write(
            &root,
            "backlog/tasks/task-1 - Root.md",
            &task("TASK-1", "Root", &["platform"]),
        );
        write(
            &root,
            "apps/storefront/backlog/config.yml",
            "project_name: Storefront\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        write(
            &root,
            "apps/storefront/backlog/tasks/task-1 - Cart.md",
            &task("TASK-1", "Cart", &["checkout"]),
        );
        write(
            &root,
            "services/billing/backlog/config.yml",
            "project_name: Billing\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        let workspace = read_backlogmd_v2_workspace(&root)
            .expect("read")
            .expect("workspace");
        let ids: Vec<(&str, Option<&str>)> = workspace
            .projects
            .iter()
            .map(|project| (project.id.as_str(), project.name.as_deref()))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("storefront", Some("Storefront")),
                ("billing", Some("Billing"))
            ]
        );
        assert!(workspace
            .projects
            .iter()
            .all(|project| project.error.is_none()));
        assert_eq!(
            fs::read_to_string(root.join("backlog/config.yml")).expect("config"),
            config,
            "reading never rewrites the root configuration"
        );
        assert!(!root.join("backlog-workspace.yml").exists());
        assert!(!root.join("backlog/.locks").exists());
        assert!(!root.join("apps/storefront/backlog/.locks").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mount_errors_stay_per_entry() {
        let root = scratch("errors");
        write(
            &root,
            "backlog/config.yml",
            "project_name: Root\nstatuses: [To Do, Done]\nprojects:\n  - ./missing\n  - ./\n  - ./apps/shop\n  - ./other/shop\n",
        );
        write(
            &root,
            "apps/shop/backlog/config.yml",
            "project_name: Shop\nstatuses: [To Do, Done]\n",
        );
        write(
            &root,
            "other/shop/backlog/config.yml",
            "project_name: Shop Two\nstatuses: [To Do, Done]\n",
        );
        let workspace = read_backlogmd_v2_workspace(&root)
            .expect("read")
            .expect("workspace");
        let errors: Vec<(&str, Option<&str>)> = workspace
            .projects
            .iter()
            .map(|project| (project.id.as_str(), project.error.as_deref()))
            .collect();
        assert!(
            errors[0].1.is_some(),
            "missing mount reports an error: {errors:?}"
        );
        assert!(
            errors[1]
                .1
                .as_deref()
                .is_some_and(|text| text.contains("overlap")),
            "mounting the root itself is refused: {errors:?}"
        );
        assert!(
            errors.iter().any(|(id, error)| *id == "shop"
                && error.is_some_and(|text| text.contains("Duplicate project name"))),
            "{errors:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_preview_inventories_mounts_readonly() {
        let root = scratch("preview");
        let config = "project_name: Root\nstatuses: [To Do, Done]\nprojects:\n  - ./apps/storefront\n  - ./services/billing\n";
        write(&root, "backlog/config.yml", config);
        write(
            &root,
            "backlog/tasks/task-1 - Root.md",
            &task("TASK-1", "Root", &["platform"]),
        );
        write(
            &root,
            "apps/storefront/backlog/config.yml",
            "project_name: Storefront\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        write(
            &root,
            "apps/storefront/backlog/tasks/task-1 - Cart.md",
            &task("TASK-1", "Cart", &["checkout"]),
        );
        write(
            &root,
            "services/billing/backlog/config.yml",
            "project_name: Billing\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        write(
            &root,
            "services/billing/backlog/tasks/task-1 - Invoice.md",
            &task("TASK-1", "Invoice", &["finance"]),
        );
        let preview = preview_import(&root, None).expect("preview");
        let tasks: Vec<(&str, &str)> = preview
            .elements
            .iter()
            .filter(|element| element.kind == crate::workspace::ImportElementKind::Task)
            .map(|element| (element.origin.as_str(), element.path.as_str()))
            .collect();
        assert!(
            tasks.contains(&("storefront", "storefront/backlog/tasks/task-1 - Cart.md")),
            "{tasks:?}"
        );
        assert!(
            tasks.contains(&("billing", "billing/backlog/tasks/task-1 - Invoice.md")),
            "{tasks:?}"
        );
        assert!(
            tasks.contains(&("source", "backlog/tasks/task-1 - Root.md")),
            "{tasks:?}"
        );
        assert_eq!(
            fs::read_to_string(root.join("backlog/config.yml")).expect("config"),
            config
        );
        assert!(!root.join("backlog-workspace.yml").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn versioned_2x_fixture_reads_and_inventories_readonly() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb376-backlogmd-2x");
        if !fixture.is_dir() {
            return;
        }
        let workspace = read_backlogmd_v2_workspace(&fixture)
            .expect("read fixture")
            .expect("2.x workspace");
        let ids: Vec<&str> = workspace
            .projects
            .iter()
            .map(|project| project.id.as_str())
            .collect();
        assert_eq!(ids, vec!["storefront", "billing"]);
        assert_eq!(workspace.labels, Vec::<String>::new());
        let preview = preview_import(&fixture, None).expect("fixture preview");
        assert!(preview.elements.iter().any(|element| {
            element.origin == "storefront"
                && element.path == "storefront/backlog/tasks/task-1 - Add-product-filters.md"
        }));
        assert!(preview.elements.iter().any(|element| {
            element.origin == "billing"
                && element.path == "billing/backlog/tasks/task-1 - Charge-invoices-in-UTC.md"
        }));
        assert!(preview.elements.iter().any(|element| {
            element.origin == "source"
                && element.path == "backlog/tasks/task-1 - Adopt-Backlog.md-2.0-workspace.md"
        }));
    }

    #[test]
    fn categories_with_plain_directories_are_not_mounts() {
        let root = scratch("categories-dirs");
        write(
            &root,
            "backlog/config.yml",
            "project_name: Legacy\nstatuses: [To Do, Done]\nprojects:\n  - Storefront\n  - Billing\n",
        );
        write(&root, "Storefront/notes.txt", "not a backlog project\n");
        write(&root, "Billing/README.md", "not a backlog project\n");
        assert_eq!(
            read_backlogmd_v2_workspace(&root).expect("read"),
            None,
            "plain directories without Backlog configuration must not turn categories into mounts"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bare_directory_mount_requires_a_backlog_configuration() {
        let root = scratch("bare-mount");
        write(
            &root,
            "backlog/config.yml",
            "project_name: Root\nstatuses: [To Do, Done]\nprojects:\n  - storefront\n",
        );
        write(
            &root,
            "storefront/backlog/config.yml",
            "project_name: Storefront\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        let workspace = read_backlogmd_v2_workspace(&root)
            .expect("read")
            .expect("bare module with a Backlog configuration is a mount");
        assert_eq!(workspace.projects.len(), 1);
        assert_eq!(workspace.projects[0].id, "storefront");
        assert_eq!(workspace.projects[0].name.as_deref(), Some("Storefront"));
        assert!(workspace.projects[0].error.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_mounts_inventory_once_with_their_own_tree_paths() {
        let root = scratch("nested");
        write(
            &root,
            "backlog/config.yml",
            "project_name: Root\nstatuses: [To Do, Done]\nprojects:\n  - ./apps\n",
        );
        write(
            &root,
            "apps/backlog/config.yml",
            "project_name: Apps\nstatuses: [To Do, Done]\ntask_prefix: TASK\nprojects:\n  - ./web\n",
        );
        write(
            &root,
            "apps/backlog/tasks/task-1 - Parent.md",
            &task("TASK-1", "Parent", &["apps"]),
        );
        write(
            &root,
            "apps/web/backlog/config.yml",
            "project_name: Web\nstatuses: [To Do, Done]\ntask_prefix: TASK\n",
        );
        write(
            &root,
            "apps/web/backlog/tasks/task-1 - Child.md",
            &task("TASK-1", "Child", &["web"]),
        );
        write(
            &root,
            "apps/web/backlog/docs/Web-guide.md",
            "---\nid: doc-1\ntitle: Web guide\ncreated_date: '2027-01-01T00:00:00Z'\n---\nWeb guide.\n",
        );
        let workspace = read_backlogmd_v2_workspace(&root)
            .expect("read")
            .expect("nested workspace");
        let members: Vec<(&str, &str)> = workspace
            .projects
            .iter()
            .map(|project| (project.id.as_str(), project.tree_path.as_str()))
            .collect();
        assert_eq!(members, vec![("apps", "apps"), ("web", "apps/web")]);
        let child_member = workspace
            .projects
            .iter()
            .find(|project| project.id == "web")
            .expect("child mount");
        assert_eq!(child_member.tree_path, "apps/web");
        assert!(workspace.projects[0].children.contains(&"web".to_string()));
        let preview = preview_import(&root, None).expect("nested preview");
        let tuples: Vec<(String, String)> = preview
            .elements
            .iter()
            .map(|element| (element.origin.clone(), element.path.clone()))
            .collect();
        assert!(
            tuples.contains(&(
                "apps".to_string(),
                "apps/backlog/tasks/task-1 - Parent.md".to_string()
            )),
            "{tuples:?}"
        );
        assert!(
            tuples.contains(&(
                "web".to_string(),
                "apps/web/backlog/tasks/task-1 - Child.md".to_string()
            )),
            "{tuples:?}"
        );
        assert!(
            tuples.contains(&(
                "web".to_string(),
                "apps/web/backlog/docs/Web-guide.md".to_string()
            )),
            "{tuples:?}"
        );
        assert!(
            !tuples
                .iter()
                .any(|(origin, path)| origin == "apps" && path.starts_with("apps/web/")),
            "nested mount files must not be inventoried under the parent origin: {tuples:?}"
        );
        let child_mentions = tuples
            .iter()
            .filter(|(_, path)| path.ends_with("apps/web/backlog/tasks/task-1 - Child.md"))
            .count();
        assert_eq!(
            child_mentions, 1,
            "nested task inventoried once: {tuples:?}"
        );
        let unique: std::collections::BTreeSet<(String, String)> = tuples.into_iter().collect();
        assert_eq!(
            unique.len(),
            preview.elements.len(),
            "no duplicate inventory elements"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
