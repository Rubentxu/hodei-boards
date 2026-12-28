//! Markdown tree export and import: publishing the stored
//! documents verbatim to `<target>/tasks/*.md`, and importing a
//! tree back keyed by frontmatter identifier. Export writes no
//! journal row and cannot change authority; import validates the
//! whole set first, then journals each document through the
//! facade mutation flow.

use std::fs;
use std::path::Path;

use super::paths::{absolute_lexical, valid_task_id, TASKS_DIR};
use super::storage::{parse_view, write_file_atomic};
use super::{invalid, io, ExportReport, ImportReport, LocalProject, LocalProjectError};

impl LocalProject {
    /// Exports every task document verbatim to
    /// `<target>/tasks/<id>.md`, a Backlog.md-shaped tree.
    ///
    /// Export is an output only: it writes no journal row, advances
    /// no confirmed head and cannot change the project's authority
    /// profile. The target must sit outside the project root.
    pub fn export_markdown(&self, target: &Path) -> Result<ExportReport, LocalProjectError> {
        let root_abs = absolute_lexical(&self.root);
        let target_abs = absolute_lexical(target);
        if target_abs == root_abs
            || target_abs.starts_with(&root_abs)
            || root_abs.starts_with(&target_abs)
        {
            return Err(invalid(format!(
                "export target {} must sit outside the project root {}",
                target.display(),
                self.root.display()
            )));
        }
        let out_dir = target.join(TASKS_DIR);
        fs::create_dir_all(&out_dir).map_err(|e| io(&out_dir, e))?;
        let mut ids = Vec::new();
        for (_, document, view) in self.load_all()? {
            write_file_atomic(
                &out_dir.join(format!("{}.md", view.id.to_lowercase())),
                document.as_bytes(),
            )?;
            ids.push(view.id);
        }
        Ok(ExportReport {
            directory: target.to_path_buf(),
            task_ids: ids,
        })
    }

    /// Imports a Markdown tree (`<source>/tasks/*.md`, or flat
    /// `<source>/*.md`) keyed by frontmatter task identifier.
    ///
    /// Documents are stored verbatim - dependencies and unknown
    /// sections included - after the whole set validates (identifiers
    /// unique inside the source, dependencies resolvable against the
    /// stored-plus-incoming set). Reimporting identical bytes is a
    /// no-op per task (`unchanged`, no journal row, never a
    /// duplicate); changed bytes update the same identifier, so
    /// reimporting an earlier export after edits rolls the content
    /// back to those bytes under the same identifiers.
    ///
    /// Application is per document, not atomic across the set: the
    /// whole set validates before anything is written, but a journal
    /// failure midway leaves earlier documents applied. Retrying
    /// the import converges, because applied documents then read as
    /// `unchanged`.
    pub async fn import_markdown(&self, source: &Path) -> Result<ImportReport, LocalProjectError> {
        let dir = {
            let nested = source.join(TASKS_DIR);
            if nested.is_dir() {
                nested
            } else {
                source.to_path_buf()
            }
        };
        if !dir.is_dir() {
            return Err(invalid(format!(
                "import source {} is not a directory",
                source.display()
            )));
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
        files.sort();
        let mut incoming: Vec<(String, String, Vec<String>)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for path in &files {
            let bytes = fs::read(path).map_err(|e| io(path, e))?;
            let document = String::from_utf8(bytes)
                .map_err(|_| invalid(format!("{}: not valid UTF-8", path.display())))?;
            let view = parse_view(&document, path)?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "{}: invalid or missing task id {:?}",
                    path.display(),
                    view.id
                )));
            }
            if seen.iter().any(|id| id.eq_ignore_ascii_case(&view.id)) {
                return Err(LocalProjectError::DuplicateTaskId { task_id: view.id });
            }
            seen.push(view.id.clone());
            incoming.push((view.id, document, view.dependencies));
        }
        let existing = self.load_all()?;
        let mut union: Vec<String> = existing.iter().map(|(_, _, v)| v.id.clone()).collect();
        for (id, _, _) in &incoming {
            if !union.iter().any(|known| known.eq_ignore_ascii_case(id)) {
                union.push(id.clone());
            }
        }
        for (_, _, dependencies) in &incoming {
            self.resolve_dependencies(dependencies, &union)?;
        }
        let mut report = ImportReport::default();
        for (id, document, _) in incoming {
            let current = existing
                .iter()
                .find(|(_, _, v)| v.id.eq_ignore_ascii_case(&id));
            match current {
                Some((_, stored, view)) if *stored == document => {
                    report.unchanged.push(view.id.clone());
                }
                Some((_, _, view)) => {
                    let canonical = view.id.clone();
                    let doc = document.clone();
                    let for_closure = canonical.clone();
                    self.journal_mutation("import-update", move |_| {
                        Ok((for_closure.clone(), doc.clone()))
                    })
                    .await?;
                    report.updated.push(canonical);
                }
                None => {
                    let doc = document.clone();
                    let new_id = id.clone();
                    self.journal_mutation("import-create", move |_| Ok((new_id, doc)))
                        .await?;
                    report.created.push(id);
                }
            }
        }
        Ok(report)
    }
}
