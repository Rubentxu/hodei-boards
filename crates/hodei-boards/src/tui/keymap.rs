//! Keyboard-to-effect transitions: every `handle_*_key` binding lives
//! here and only mutates `App` state or returns an `Effect` for the
//! event loop in the parent module to execute. Pure selection and move
//! mechanics live in `super::update`; drawing in `super::render`.

use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

impl App {
    /// Applies one key event and returns the effect for the loop to run.
    /// Bindings mirror the snapshot inventory: q/Ctrl-C quit, Tab switches
    /// list/board, vim+arrow navigation, `/`/Ctrl-F search, `f` filter
    /// focus, `s`/`p`/`t`/`u` direct filter cycles, `n` composer, `e`
    /// external editor, `m`/`M` move mode and recruitment, `v` layout,
    /// `y` copy id, `a` archive, `?` help.
    pub fn handle_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        if key.kind == KeyEventKind::Release {
            return Effect::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Effect::Quit;
        }
        if self.pending_create.is_some() {
            return self.handle_create_title_key(key);
        }
        if self.pending_move.is_some() && self.view == View::Records {
            return self.handle_move_confirm_key(key);
        }
        if self.searching {
            return self.handle_search_key(key);
        }
        if self.view == View::Composer {
            return self.handle_composer_key(key, config);
        }
        if self.filter_focus {
            return self.handle_filter_focus_key(key, config);
        }
        match self.view {
            View::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?')
                ) {
                    self.view = self.return_view;
                }
                Effect::None
            }
            View::Detail => self.handle_detail_key(key, config),
            View::List => self.handle_list_key(key, config),
            View::Board => self.handle_board_key(key, config),
            View::Overview => self.handle_overview_key(key),
            View::Records => self.handle_records_key(key, config),
            View::RecordDetail => self.handle_record_detail_key(key, config),
            View::Context => self.handle_context_key(key),
            View::MyWork => self.handle_my_work_key(key),
            View::MyWorkDetail => self.handle_my_work_detail_key(key),
            View::Composer => Effect::None,
        }
    }

    fn handle_create_title_key(&mut self, key: KeyEvent) -> Effect {
        let Some((family, manifest, title)) = self.pending_create.clone() else {
            return Effect::None;
        };
        match key.code {
            KeyCode::Esc => {
                self.pending_create = None;
                self.message = Some("Create cancelled".into());
            }
            KeyCode::Enter => {
                let title = title.trim().to_string();
                if title.is_empty() {
                    self.message = Some("Enter a title.".into());
                    return Effect::None;
                }
                self.pending_create = None;
                return Effect::CreateWorkspaceRecord {
                    family,
                    manifest,
                    title,
                };
            }
            KeyCode::Backspace => {
                if let Some((_, _, text)) = &mut self.pending_create {
                    text.pop();
                }
                self.refresh_create_title_message();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some((_, _, text)) = &mut self.pending_create {
                    text.push(c);
                }
                self.refresh_create_title_message();
            }
            _ => {}
        }
        Effect::None
    }

    fn refresh_create_title_message(&mut self) {
        if let Some((_, _, title)) = &self.pending_create {
            self.message = Some(format!("Title: {title}  (Enter edits body, Esc cancels)"));
        }
    }

    fn handle_move_confirm_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(pending) = self.pending_move.take() {
                    return Effect::PromoteWorkspaceDecision(pending);
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.pending_move = None;
                self.message = Some("Move cancelled".into());
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_overview_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.overview_is_root {
                    return Effect::Quit;
                }
                self.view = self.return_view;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.text_scroll = self.text_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.text_scroll = self.text_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.text_scroll = self.text_scroll.saturating_add(10);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.text_scroll = self.text_scroll.saturating_sub(10);
            }
            KeyCode::Home | KeyCode::Char('g') => self.text_scroll = 0,
            KeyCode::Char('?') => {
                self.return_view = View::Overview;
                self.view = View::Help;
            }
            _ => {}
        }
        Effect::None
    }

    fn back_from_records(&mut self) {
        self.pending_create = None;
        self.pending_move = None;
        match &self
            .selected_record()
            .map(|item| item.source.clone())
            .unwrap_or(RecordSource::Project)
        {
            RecordSource::Workspace(manifest) => {
                let items = Self::workspace_menu(manifest);
                self.set_records(items, None);
            }
            RecordSource::Project => {
                if self.record_family.is_some() {
                    let items = self.records_menu();
                    self.set_records(items, None);
                } else {
                    self.view = self.return_view;
                }
            }
        }
    }

    fn handle_records_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        let _ = config;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if key.code == KeyCode::Char('q') {
                    return Effect::Quit;
                }
                if self.record_family.is_none() {
                    match self.records.first().map(|item| item.source.clone()) {
                        Some(RecordSource::Workspace(_)) => return Effect::Quit,
                        _ => {
                            self.view = self.records_return;
                            self.pending_create = None;
                            self.pending_move = None;
                        }
                    }
                } else {
                    self.back_from_records();
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_record_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_record_selection(-1),
            KeyCode::PageDown => self.move_record_selection(page_size() as i64),
            KeyCode::PageUp => self.move_record_selection(-(page_size() as i64)),
            KeyCode::Home | KeyCode::Char('g') => self.record_selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                let len = self.visible_records().len();
                self.record_selected = len.saturating_sub(1);
            }
            KeyCode::Char('/') => {
                self.searching = true;
            }
            KeyCode::Char('?') => {
                self.return_view = View::Records;
                self.view = View::Help;
            }
            KeyCode::Enter => return self.activate_record(),
            KeyCode::Char('e') | KeyCode::Char('E') => {
                if let Some(item) = self.selected_record() {
                    if item.archived {
                        self.message = Some(format!("{} is archived (readonly).", item.id));
                    } else if let Some(path) = &item.path {
                        return Effect::OpenEditorPath(path.clone(), item.id.clone());
                    } else {
                        self.message = Some("This row has no file to edit.".into());
                    }
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(item) = self.selected_record() {
                    if item.menu.is_some() {
                        self.message = Some("Select a record first.".into());
                    } else if item.archived {
                        self.message = Some(format!("{} is archived (readonly).", item.id));
                    } else if self.record_family == Some(RecordFamily::Questions) {
                        self.message = Some(
                            "Questions belong to a task; archive the task from the list.".into(),
                        );
                    } else {
                        return Effect::ArchiveRecord(item, self.record_family);
                    }
                }
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                if self.record_family == Some(RecordFamily::Drafts) {
                    if let Some(item) = self.selected_record() {
                        return Effect::PromoteDraft(item.id.clone());
                    }
                }
            }
            _ => {}
        }
        Effect::None
    }

    fn activate_record(&mut self) -> Effect {
        let Some(item) = self.selected_record() else {
            return Effect::None;
        };
        if let Some(action) = item.menu.clone() {
            return self.activate_menu(action, item.source.clone());
        }
        self.view = View::RecordDetail;
        self.text_scroll = 0;
        Effect::None
    }

    fn activate_menu(&mut self, action: MenuAction, source: RecordSource) -> Effect {
        match action {
            MenuAction::Back => match &source {
                RecordSource::Workspace(_) => Effect::Quit,
                RecordSource::Project => {
                    self.view = self.records_return;
                    Effect::None
                }
            },
            MenuAction::Overview => {
                self.open_overview();
                Effect::None
            }
            MenuAction::OpenFamily(family, source) => Effect::LoadRecords(family, source),
            MenuAction::CreateWorkspace(family, manifest) => {
                self.pending_create = Some((family, manifest, String::new()));
                self.message = Some("Title: (Enter edits body, Esc cancels)".into());
                Effect::None
            }
            MenuAction::MoveProjectDecision(manifest) => Effect::StartMovePick(manifest),
            MenuAction::PickProject(key, path) => {
                let manifest = match &source {
                    RecordSource::Workspace(manifest) => manifest.clone(),
                    RecordSource::Project => PathBuf::new(),
                };
                Effect::LoadProjectDecisions {
                    manifest,
                    key,
                    path,
                }
            }
            MenuAction::PickDecision {
                manifest,
                key,
                path,
                decision_id,
                title,
            } => {
                self.pending_move = Some(PendingMove {
                    manifest,
                    key,
                    path,
                    decision_id: decision_id.clone(),
                    title: title.clone(),
                });
                self.message = Some(format!(
                    "Move {decision_id} \"{title}\" to this workspace? (y/n)"
                ));
                Effect::None
            }
        }
    }

    fn handle_record_detail_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Char('h') => {
                self.view = View::Records;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.text_scroll = self.text_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.text_scroll = self.text_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.text_scroll = self.text_scroll.saturating_add(10);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.text_scroll = self.text_scroll.saturating_sub(10);
            }
            KeyCode::Home | KeyCode::Char('g') => self.text_scroll = 0,
            KeyCode::Char('e') | KeyCode::Char('E') => {
                if let Some(item) = self.selected_record() {
                    if item.archived {
                        self.message = Some(format!("{} is archived (readonly).", item.id));
                    } else if let Some(path) = &item.path {
                        return Effect::OpenEditorPath(path.clone(), item.id.clone());
                    }
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(item) = self.selected_record() {
                    if !item.archived && item.menu.is_none() {
                        return Effect::ArchiveRecord(item, self.record_family);
                    }
                    self.message = Some(format!("{} is archived (readonly).", item.id));
                }
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                let in_drafts = self.record_family == Some(RecordFamily::Drafts)
                    || self
                        .selected_record()
                        .and_then(|item| item.path.clone())
                        .is_some_and(|path| {
                            path.parent()
                                .and_then(|p| p.file_name())
                                .is_some_and(|name| name == "drafts")
                        });
                if in_drafts {
                    self.message =
                        Some("Questions are available on tasks after draft promotion.".into());
                }
            }
            KeyCode::Char('?') => {
                self.return_view = View::RecordDetail;
                self.view = View::Help;
            }
            _ => {}
        }
        let _ = config;
        Effect::None
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => self.searching = false,
            KeyCode::Backspace => {
                self.filters.search.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filters.search.push(c);
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_detail_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Char('h') => {
                self.view = self.return_view;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.detail_scroll = self.detail_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.detail_scroll = self.detail_scroll.saturating_add(10);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(10);
            }
            KeyCode::Home | KeyCode::Char('g') => self.detail_scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.detail_scroll = u16::MAX,
            KeyCode::Char('e') | KeyCode::Char('E') => {
                if let Some(task) = self.active_task(config) {
                    return Effect::OpenEditor(task.id);
                }
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                if let Some(task) = self.active_task(config) {
                    let in_drafts = task.file_path.as_ref().is_some_and(|path| {
                        path.parent()
                            .and_then(|p| p.file_name())
                            .is_some_and(|name| name == "drafts")
                    });
                    if in_drafts {
                        self.message =
                            Some("Questions are available on tasks after draft promotion.".into());
                    } else if let Some(path) = &task.file_path {
                        return Effect::OpenEditorPath(path.clone(), task.id);
                    }
                }
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if let Some(task) = self.active_task(config) {
                    return Effect::LoadContext(task.id);
                }
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                self.open_overview();
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.open_records_menu();
            }
            KeyCode::Char('?') => {
                self.return_view = View::Detail;
                self.view = View::Help;
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(task) = self.active_task(config) {
                    return Effect::CopyText(task.id);
                }
            }
            KeyCode::Tab => {
                self.view = if self.return_view == View::Board {
                    View::List
                } else {
                    View::Board
                };
                self.sync_board_to_list(config);
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_context_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Char('h') => {
                self.view = View::Detail;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.detail_scroll = self.detail_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.detail_scroll = self.detail_scroll.saturating_add(10);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(10);
            }
            KeyCode::Home | KeyCode::Char('g') => self.detail_scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.detail_scroll = u16::MAX,
            _ => {}
        }
        Effect::None
    }

    fn handle_my_work_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.view = self.work_return_view;
            }
            KeyCode::Down | KeyCode::Char('j') => self.work_focus.move_next(),
            KeyCode::Up | KeyCode::Char('k') => self.work_focus.move_prev(),
            KeyCode::PageDown => self.work_focus.move_page(page_size() as i64),
            KeyCode::PageUp => self.work_focus.move_page(-(page_size() as i64)),
            KeyCode::Home | KeyCode::Char('g') => self.work_focus.move_home(),
            KeyCode::End | KeyCode::Char('G') => self.work_focus.move_end(),
            KeyCode::Char(' ') => {
                self.work_focus.toggle_mark_focused();
            }
            KeyCode::Enter => {
                if self.selected_work_item().is_some() {
                    self.view = View::MyWorkDetail;
                    self.detail_scroll = 0;
                }
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let marked = self.work_focus.marked_ids();
                if !marked.is_empty() {
                    return Effect::CopyText(marked.join(","));
                }
                if let Some(id) = self.work_focus.focused_id() {
                    return Effect::CopyText(id.to_string());
                }
            }
            KeyCode::Char('?') => {
                self.return_view = View::MyWork;
                self.view = View::Help;
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_my_work_detail_key(&mut self, key: KeyEvent) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Char('h') => {
                self.view = View::MyWork;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.detail_scroll = self.detail_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.detail_scroll = self.detail_scroll.saturating_add(10);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.detail_scroll = self.detail_scroll.saturating_sub(10);
            }
            KeyCode::Home | KeyCode::Char('g') => self.detail_scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.detail_scroll = u16::MAX,
            _ => {}
        }
        Effect::None
    }

    fn handle_composer_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        let Some(composer) = self.composer.as_mut() else {
            self.view = self.return_view;
            return Effect::None;
        };
        match key.code {
            KeyCode::Esc => {
                self.composer = None;
                self.view = self.return_view;
                return Effect::None;
            }
            KeyCode::Enter if composer.field >= composer_button_field(config) => {
                let draft = self.composer.clone().unwrap_or_default();
                return Effect::CreateTask(draft);
            }
            KeyCode::Enter | KeyCode::Tab | KeyCode::Down => {
                let button = composer_button_field(config);
                composer.field = (composer.field + 1).min(button);
            }
            KeyCode::BackTab | KeyCode::Up => {
                composer.field = composer.field.saturating_sub(1);
            }
            KeyCode::Backspace => match composer.field {
                0 => {
                    composer.title.pop();
                }
                1 => {
                    composer.description.pop();
                }
                2 => {
                    composer.due_date.pop();
                }
                _ => {}
            },
            KeyCode::Left | KeyCode::Right => {
                let statuses = config.statuses.clone();
                let priorities = config.priorities.clone().unwrap_or_default();
                let types = config.task_types.clone().unwrap_or_default();
                let projects = config
                    .projects
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>();
                let cycle =
                    |current: &Option<String>, values: &[String]| cycle_filter(current, values);
                match composer.field {
                    3 => composer.status = cycle(&composer.status.clone(), &statuses),
                    4 => composer.task_type = cycle(&composer.task_type.clone(), &types),
                    5 => composer.priority = cycle(&composer.priority.clone(), &priorities),
                    6 if composer_has_project(config) => {
                        composer.project = cycle(&composer.project.clone(), &projects)
                    }
                    _ => {}
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                match composer.field {
                    0 => composer.title.push(c),
                    1 => composer.description.push(c),
                    2 => composer.due_date.push(c),
                    _ => {}
                }
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_filter_focus_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') | KeyCode::Char('F') => {
                self.filter_focus = false;
                self.clamp_selected(config);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.filter_slot = self.filter_slot.saturating_sub(1);
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.filter_slot = (self.filter_slot + 1).min(6);
            }
            KeyCode::Up | KeyCode::Down => {
                let down = key.code == KeyCode::Down;
                self.cycle_filter_slot(down, config);
            }
            KeyCode::Backspace => {
                if self.filter_slot == 0 {
                    self.filters.search.pop();
                }
            }
            KeyCode::Char(c) if self.filter_slot == 0 => {
                self.filters.search.push(c);
                self.clamp_selected(config);
            }
            _ => {}
        }
        Effect::None
    }

    fn cycle_filter_slot(&mut self, down: bool, config: &BacklogConfig) {
        let statuses = config.statuses.clone();
        let priorities = config.priorities.clone().unwrap_or_default();
        let types = config.task_types.clone().unwrap_or_default();
        let step = |current: &Option<String>, values: &[String]| -> Option<String> {
            if values.is_empty() {
                return None;
            }
            match current {
                None => Some(values[0].clone()),
                Some(value) => {
                    let index = values.iter().position(|v| v == value);
                    match index {
                        Some(i) if down && i + 1 < values.len() => Some(values[i + 1].clone()),
                        Some(i) if !down && i > 0 => Some(values[i - 1].clone()),
                        Some(0) if !down => None,
                        _ => None,
                    }
                }
            }
        };
        match self.filter_slot {
            1 => self.filters.status = step(&self.filters.status.clone(), &statuses),
            2 => self.filters.priority = step(&self.filters.priority.clone(), &priorities),
            3 => self.filters.task_type = step(&self.filters.task_type.clone(), &types),
            4 => self.filters.unassigned = !self.filters.unassigned,
            5 => {
                let mut values: Vec<String> = Vec::new();
                for task in &self.tasks {
                    if let Some(milestone) = &task.milestone {
                        if !milestone.is_empty() && !values.contains(milestone) {
                            values.push(milestone.clone());
                        }
                    }
                }
                self.filters.milestone = step(&self.filters.milestone.clone(), &values);
            }
            6 => {
                let mut values: Vec<String> = Vec::new();
                for task in &self.tasks {
                    for label in &task.labels {
                        if !values.contains(label) {
                            values.push(label.clone());
                        }
                    }
                }
                values.sort();
                self.filters.label = step(&self.filters.label.clone(), &values);
            }
            _ => {}
        }
        self.clamp_selected(config);
    }

    fn handle_filter_shortcuts(&mut self, key: KeyEvent, config: &BacklogConfig) -> Option<Effect> {
        // Ctrl combos keep their paging/search meaning (Ctrl-U/Ctrl-D page,
        // Ctrl-F searches); plain letters own the filter cycles.
        if key.modifiers.contains(KeyModifiers::CONTROL) && !matches!(key.code, KeyCode::Char('f'))
        {
            return None;
        }
        match key.code {
            KeyCode::Char('/') => {
                self.searching = true;
                Some(Effect::None)
            }
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.searching = true;
                Some(Effect::None)
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                self.filter_focus = true;
                self.filter_slot = 0;
                Some(Effect::None)
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                let values = config.statuses.clone();
                self.filters.status = cycle_filter(&self.filters.status.clone(), &values);
                self.clamp_selected(config);
                Some(Effect::None)
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                let values = config.priorities.clone().unwrap_or_default();
                self.filters.priority = cycle_filter(&self.filters.priority.clone(), &values);
                self.clamp_selected(config);
                Some(Effect::None)
            }
            KeyCode::Char('t') | KeyCode::Char('T') => {
                let values = config.task_types.clone().unwrap_or_default();
                self.filters.task_type = cycle_filter(&self.filters.task_type.clone(), &values);
                self.clamp_selected(config);
                Some(Effect::None)
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                self.filters.unassigned = !self.filters.unassigned;
                self.clamp_selected(config);
                Some(Effect::None)
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                self.open_overview();
                Some(Effect::None)
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.open_records_menu();
                Some(Effect::None)
            }
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.layout = match self.layout {
                    BoardLayout::Horizontal => BoardLayout::Vertical,
                    BoardLayout::Vertical => BoardLayout::Horizontal,
                };
                Some(Effect::None)
            }
            _ => None,
        }
    }

    fn handle_list_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        if let Some(effect) = self.handle_filter_shortcuts(key, config) {
            return effect;
        }
        match key.code {
            KeyCode::Char('q') => return Effect::Quit,
            KeyCode::Esc => return Effect::Quit,
            KeyCode::Tab => {
                self.view = View::Board;
                self.sync_board_to_list(config);
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1, config),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1, config),
            KeyCode::PageDown => self.move_selection(page_size() as i64, config),
            KeyCode::PageUp => self.move_selection(-(page_size() as i64), config),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_selection(page_size() as i64, config)
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_selection(-(page_size() as i64), config)
            }
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                let len = self.display_tasks(config).len();
                self.selected = len.saturating_sub(1);
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_detail(config),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                self.return_view = View::List;
                self.composer = Some(Composer::new());
                self.view = View::Composer;
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                if let Some(task) = self.selected_task(config) {
                    return Effect::OpenEditor(task.id);
                }
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(task) = self.selected_task(config) {
                    return Effect::CopyText(task.id);
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(task) = self.selected_task(config) {
                    return Effect::Archive(task.id);
                }
            }
            KeyCode::Char('m') | KeyCode::Char('M') => {
                if self.work_actor.trim().is_empty() {
                    self.message = Some(
                        "My Work needs an actor: hodei-boards work my-work --tui --actor <name>"
                            .into(),
                    );
                } else {
                    return self.open_my_work(self.work_actor.clone());
                }
            }
            KeyCode::Char('?') => {
                self.return_view = View::List;
                self.view = View::Help;
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_board_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        if self.move_op.is_some() {
            return self.handle_move_key(key, config);
        }
        if let Some(effect) = self.handle_filter_shortcuts(key, config) {
            return effect;
        }
        match key.code {
            KeyCode::Char('q') => return Effect::Quit,
            KeyCode::Esc => return Effect::Quit,
            KeyCode::Tab => {
                self.view = View::List;
                self.sync_list_to_board(config);
            }
            KeyCode::Down | KeyCode::Char('j') => self.board_move_row(1, config),
            KeyCode::Up | KeyCode::Char('k') => self.board_move_row(-1, config),
            KeyCode::Left | KeyCode::Char('h') => self.board_move_col(-1, config),
            KeyCode::Right | KeyCode::Char('l') => self.board_move_col(1, config),
            KeyCode::PageDown => self.board_move_row(page_size() as i64, config),
            KeyCode::PageUp => self.board_move_row(-(page_size() as i64), config),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.board_move_row(page_size() as i64, config)
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.board_move_row(-(page_size() as i64), config)
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.ensure_rows(self.columns(config).len());
                if !self.board_rows.is_empty() {
                    self.board_rows[self.board_col] = 0;
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                let columns = self.columns(config);
                if let Some(column) = columns.get(self.board_col) {
                    self.ensure_rows(columns.len());
                    self.board_rows[self.board_col] = column.tasks.len().saturating_sub(1);
                }
            }
            KeyCode::Enter => self.open_detail(config),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                self.return_view = View::Board;
                self.composer = Some(Composer::new());
                self.view = View::Composer;
            }
            KeyCode::Char('e') | KeyCode::Char('E') => {
                if let Some(task) = self.board_task(config) {
                    return Effect::OpenEditor(task.id);
                }
            }
            KeyCode::Char('m') => self.enter_move_mode(config),
            KeyCode::Char('M') => self.enter_move_mode(config),
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(task) = self.board_task(config) {
                    return Effect::CopyText(task.id);
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                if let Some(task) = self.board_task(config) {
                    return Effect::Archive(task.id);
                }
            }
            KeyCode::Char('H') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.hide_empty = !self.hide_empty;
                self.board_col = 0;
                self.message = Some(
                    if self.hide_empty {
                        "Hiding empty columns"
                    } else {
                        "Showing empty columns"
                    }
                    .into(),
                );
                return Effect::PersistHideEmpty(self.hide_empty);
            }
            KeyCode::Char('?') => {
                self.return_view = View::Board;
                self.view = View::Help;
            }
            _ => {}
        }
        Effect::None
    }

    fn handle_move_key(&mut self, key: KeyEvent, config: &BacklogConfig) -> Effect {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => {
                self.move_op = None;
                self.message = Some("Move cancelled".into());
            }
            KeyCode::Enter => {
                if let Some(op) = self.move_op.take() {
                    return Effect::ConfirmMove(op);
                }
            }
            KeyCode::Char('m') => {
                if let Some(op) = self.move_op.take() {
                    return Effect::ConfirmMove(op);
                }
            }
            KeyCode::Char('M') => self.toggle_recruit(config),
            KeyCode::Up if shift => self.walk_highlight(-1, config),
            KeyCode::Down if shift => self.walk_highlight(1, config),
            KeyCode::Up | KeyCode::Char('k') => self.move_target_row(-1, config),
            KeyCode::Down | KeyCode::Char('j') => self.move_target_row(1, config),
            KeyCode::Left | KeyCode::Char('h') => self.move_target_col(-1, config),
            KeyCode::Right | KeyCode::Char('l') => self.move_target_col(1, config),
            _ => {}
        }
        Effect::None
    }
}
