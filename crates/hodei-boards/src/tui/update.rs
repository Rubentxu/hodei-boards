//! Pure state-transition mechanics behind the keys: selection and
//! board-move bookkeeping plus mouse hit handling. No terminal IO and
//! no drawing. Callers are `super::keymap`, `super::render` (row
//! memory) and the event loop in the parent module.

use super::*;
use crossterm::event::MouseEventKind;

impl App {
    pub(super) fn ensure_rows(&mut self, count: usize) {
        if self.board_rows.len() < count {
            self.board_rows.resize(count, 0);
        }
    }

    pub(super) fn clamp_selected(&mut self, config: &BacklogConfig) {
        let len = self.display_tasks(config).len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub(super) fn move_selection(&mut self, delta: i64, config: &BacklogConfig) {
        let len = self.display_tasks(config).len() as i64;
        if len == 0 {
            return;
        }
        let next = (self.selected as i64 + delta).clamp(0, len - 1);
        self.selected = next as usize;
        self.message = None;
    }

    pub(super) fn board_move_row(&mut self, delta: i64, config: &BacklogConfig) {
        let columns = self.columns(config);
        let Some(column) = columns.get(self.board_col) else {
            return;
        };
        let len = column.tasks.len() as i64;
        if len == 0 {
            return;
        }
        self.ensure_rows(columns.len());
        let current = self.board_rows[self.board_col] as i64;
        self.board_rows[self.board_col] = (current + delta).clamp(0, len - 1) as usize;
        self.sync_list_to_board(config);
    }

    pub(super) fn board_move_col(&mut self, delta: i64, config: &BacklogConfig) {
        let count = self.columns(config).len() as i64;
        if count == 0 {
            return;
        }
        let next = (self.board_col as i64 + delta).clamp(0, count - 1);
        self.board_col = next as usize;
        self.ensure_rows(count as usize);
        self.sync_list_to_board(config);
    }

    pub(super) fn sync_list_to_board(&mut self, config: &BacklogConfig) {
        if let Some(task) = self.board_task(config) {
            if let Some(index) = self
                .display_tasks(config)
                .iter()
                .position(|t| t.id == task.id)
            {
                self.selected = index;
            }
        }
    }

    pub(super) fn sync_board_to_list(&mut self, config: &BacklogConfig) {
        if let Some(task) = self.selected_task(config) {
            let columns = self.columns(config);
            for (col, column) in columns.iter().enumerate() {
                if let Some(row) = column.tasks.iter().position(|t| t.id == task.id) {
                    self.board_col = col;
                    self.ensure_rows(columns.len());
                    self.board_rows[col] = row;
                    break;
                }
            }
        }
    }

    pub(super) fn open_detail(&mut self, config: &BacklogConfig) {
        if self.active_task(config).is_some() {
            self.return_view = if self.view == View::Board {
                View::Board
            } else {
                View::List
            };
            self.view = View::Detail;
            self.detail_scroll = 0;
        }
    }

    pub(super) fn enter_move_mode(&mut self, config: &BacklogConfig) {
        let Some(task) = self.board_task(config) else {
            return;
        };
        let columns = self.columns(config);
        let row = self.board_rows.get(self.board_col).copied().unwrap_or(0);
        self.move_op = Some(MoveOp {
            grabbed_id: task.id.clone(),
            selected_ids: vec![task.id],
            target_col: self.board_col,
            target_index: row,
            highlight_id: None,
        });
        let _ = columns;
        self.message = Some(
            "Move: arrows/j/k choose target, M recruits, Enter/m confirms, Esc cancels".into(),
        );
    }

    /// Recruitment fallback from the snapshot: toggle the nearest
    /// unrecruited task below the grabbed row, else the nearest above.
    pub fn recruit_nearest(
        selected_ids: &[String],
        grabbed_id: &str,
        column_ids: &[String],
    ) -> Option<String> {
        let grabbed = column_ids.iter().position(|id| id == grabbed_id)?;
        let recruited: Vec<&String> = selected_ids.iter().collect();
        let find = |from: i64, step: i64| -> Option<String> {
            let mut index = from;
            while index >= 0 && (index as usize) < column_ids.len() {
                let id = &column_ids[index as usize];
                if id != grabbed_id && !recruited.contains(&id) {
                    return Some(id.clone());
                }
                index += step;
            }
            None
        };
        find(grabbed as i64 + 1, 1).or_else(|| find(grabbed as i64 - 1, -1))
    }

    pub(super) fn toggle_recruit(&mut self, config: &BacklogConfig) {
        let Some(op) = self.move_op.clone() else {
            return;
        };
        let columns = self.columns(config);
        let Some(column) = columns.get(op.target_col) else {
            return;
        };
        let column_ids: Vec<String> = column.tasks.iter().map(|t| t.id.clone()).collect();
        let candidate = match &op.highlight_id {
            Some(id) => Some(id.clone()),
            None => Self::recruit_nearest(&op.selected_ids, &op.grabbed_id, &column_ids),
        };
        let Some(candidate) = candidate else {
            self.message = Some("No task to select here.".into());
            return;
        };
        if candidate == op.grabbed_id {
            return;
        }
        if let Some(op) = &mut self.move_op {
            if op.selected_ids.contains(&candidate) {
                op.selected_ids.retain(|id| id != &candidate);
            } else {
                op.selected_ids.push(candidate);
            }
        }
    }

    pub(super) fn walk_highlight(&mut self, delta: i64, config: &BacklogConfig) {
        let Some(mut op) = self.move_op.clone() else {
            return;
        };
        let columns = self.columns(config);
        let Some(column) = columns.get(op.target_col) else {
            return;
        };
        let ids: Vec<String> = column
            .tasks
            .iter()
            .filter(|t| t.id != op.grabbed_id)
            .map(|t| t.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let current = op
            .highlight_id
            .as_ref()
            .and_then(|id| ids.iter().position(|x| x == id))
            .map(|i| i as i64)
            .unwrap_or(-1);
        let next = (current + delta).clamp(0, ids.len() as i64 - 1);
        op.highlight_id = Some(ids[next as usize].clone());
        self.move_op = Some(op);
    }

    pub(super) fn move_target_row(&mut self, delta: i64, config: &BacklogConfig) {
        let Some(mut op) = self.move_op.clone() else {
            return;
        };
        let columns = self.columns(config);
        let Some(column) = columns.get(op.target_col) else {
            return;
        };
        let others = column
            .tasks
            .iter()
            .filter(|t| !op.selected_ids.contains(&t.id))
            .count() as i64;
        let next = (op.target_index as i64 + delta).clamp(0, others);
        op.target_index = next as usize;
        self.move_op = Some(op);
    }

    pub(super) fn move_target_col(&mut self, delta: i64, config: &BacklogConfig) {
        let Some(mut op) = self.move_op.clone() else {
            return;
        };
        let columns = self.columns(config);
        if columns.is_empty() {
            return;
        }
        let next = (op.target_col as i64 + delta).clamp(0, columns.len() as i64 - 1) as usize;
        op.target_col = next;
        let others = columns[next]
            .tasks
            .iter()
            .filter(|t| !op.selected_ids.contains(&t.id))
            .count();
        op.target_index = op.target_index.min(others);
        self.move_op = Some(op);
    }
}

pub(super) fn handle_mouse(app: &mut App, mouse: event::MouseEvent, config: &BacklogConfig) {
    match mouse.kind {
        MouseEventKind::ScrollDown => match app.view {
            View::Detail | View::Context => {
                app.detail_scroll = app.detail_scroll.saturating_add(3);
            }
            View::Board => app.board_move_row(1, config),
            _ => app.move_selection(1, config),
        },
        MouseEventKind::ScrollUp => match app.view {
            View::Detail | View::Context => {
                app.detail_scroll = app.detail_scroll.saturating_sub(3);
            }
            View::Board => app.board_move_row(-1, config),
            _ => app.move_selection(-1, config),
        },
        MouseEventKind::Down(event::MouseButton::Left) => {
            let hit = app
                .row_areas
                .iter()
                .find(|(rect, _)| {
                    mouse.column >= rect.x
                        && mouse.column < rect.x + rect.width
                        && mouse.row >= rect.y
                        && mouse.row < rect.y + rect.height
                })
                .map(|(_, id)| id.clone());
            if let Some(id) = hit {
                match app.view {
                    View::List => {
                        if let Some(index) =
                            app.display_tasks(config).iter().position(|t| t.id == id)
                        {
                            app.selected = index;
                        }
                    }
                    View::Board => {
                        let columns = app.columns(config);
                        for (col, column) in columns.iter().enumerate() {
                            if let Some(row) = column.tasks.iter().position(|t| t.id == id) {
                                app.board_col = col;
                                app.ensure_rows(columns.len());
                                app.board_rows[col] = row;
                                app.sync_list_to_board(config);
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
