//! Frame drawing: header/footer lines and one `draw_*` per surface.
//! Rendering may clamp scroll offsets and record mouse hit areas on
//! `App`, but it never drives navigation state or returns effects.

use super::*;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

/// Board help text shown by `?`; every binding listed here is handled.
const BOARD_HELP: &[&str] = &[
    "Board / task list help",
    "",
    " q / Ctrl-C        Quit (terminal is restored)",
    " Tab               Switch between task list and board",
    " j/k,-arrowsup      Move selection up/down (vim and arrows)",
    " h/l, arrowsleft    Previous/next column (board), detail back/forward (list)",
    " g/G, Home/End     First/last row",
    " PageUp/PageDown, Ctrl-U/Ctrl-D  Page the selection",
    " Enter             Open task detail (confirm move in move mode)",
    " n                 New task (composer)",
    " e                 Edit selected task in the external editor",
    " m                 Enter move mode / confirm move",
    " M                 Recruit neighbour into the move set (in move mode)",
    " Shift+Up/Down     Walk the recruitment highlight (in move mode)",
    " Esc               Cancel move mode, close detail, or quit from the top level",
    " /                 Search tasks",
    " f                 Focus filters; arrows choose, Up/Down cycle values",
    " s / p / t         Cycle status / priority / type filter",
    " u                 Toggle unassigned-only filter",
    " o                 Project overview (statistics)",
    " r                 Records: documents, decisions, drafts, milestones, questions",
    " w                 Edit task questions in the external editor (task detail)",
    " In records: Enter detail, e editor, a archive, p promote (drafts), / search, Esc back",
    " v                 Toggle horizontal/vertical board layout",
    " y                 Copy selected task ID to the clipboard",
    " a                 Archive selected task",
    " ?                 This help",
];

fn header_line(app: &App, config: &BacklogConfig) -> String {
    let view = match app.view {
        View::List => "Tasks",
        View::Board => "Board",
        View::Detail => "Task detail",
        View::Composer => "New task",
        View::Help => "Help",
        View::Overview => "Overview",
        View::Records => match app.record_family {
            Some(family) => family.label(),
            None => "Records",
        },
        View::RecordDetail => "Record detail",
        View::Context => "Context capsule",
        View::MyWork => "My Work",
        View::MyWorkDetail => "My Work detail",
    };
    let layout = match app.layout {
        BoardLayout::Horizontal => "horizontal",
        BoardLayout::Vertical => "vertical",
    };
    let mut line = format!("{} — {} [{}]", config.project_name, view, layout);
    if app.filters.is_active() {
        line.push_str(&format!("  (filters: {})", app.filters.summary()));
    }
    if app.move_op.is_some() {
        line.push_str("  [move mode: Enter confirms, Esc cancels, M recruits]");
    }
    line
}

fn footer_line(app: &App) -> String {
    if app.searching {
        return format!("/{}  (Enter/Esc done)", app.filters.search);
    }
    if app.filter_focus {
        let slots = [
            format!("search:{}", empty_or(&app.filters.search)),
            format!("status:{}", empty_or_opt(&app.filters.status)),
            format!("priority:{}", empty_or_opt(&app.filters.priority)),
            format!("type:{}", empty_or_opt(&app.filters.task_type)),
            format!(
                "unassigned:{}",
                if app.filters.unassigned { "yes" } else { "no" }
            ),
            format!("milestone:{}", empty_or_opt(&app.filters.milestone)),
            format!("label:{}", empty_or_opt(&app.filters.label)),
        ];
        let rendered: Vec<String> = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if i == app.filter_slot {
                    format!("«{s}»")
                } else {
                    s.clone()
                }
            })
            .collect();
        return format!(
            "Filters {}  (arrows choose/cycle, Esc done)",
            rendered.join("  ")
        );
    }
    if let Some(message) = &app.message {
        return message.clone();
    }
    if let Some((_, _, title)) = &app.pending_create {
        return format!("Title: {title}  (Enter edits body, Esc cancels)");
    }
    match app.view {
        View::List => "j/k move · Enter detail · n new · e editor · m my work · / search · s/p/t/u filters · o overview · r records · Tab board · ? help · q quit".into(),
        View::Board => "j/k/h/l move · Enter detail · m move · M recruit · n new · e editor · o overview · r records · v layout · Tab list · ? help · q quit".into(),
        View::Detail => "j/k scroll · e editor · w questions · c context · o overview · r records · Esc back · ? help".into(),
        View::Composer => "Tab/Up/Down/Enter field · Left/Right value · Enter on Create creates · Esc cancel".into(),
        View::Help => "Esc/q back".into(),
        View::Overview => "j/k scroll · Esc back".into(),
        View::Records => "j/k move · Enter open · e editor · a archive · p promote draft · / search records · Esc back · q quit".into(),
        View::RecordDetail => "j/k scroll · e editor · a archive · Esc back".into(),
        View::Context => "j/k scroll · Esc back".into(),
        View::MyWork => "j/k move · Space mark · Enter detail · y copy marked · Esc back · q quit".into(),
        View::MyWorkDetail => "j/k scroll · Esc back".into(),
    }
}

fn empty_or(value: &str) -> String {
    if value.trim().is_empty() {
        "-".into()
    } else {
        value.to_string()
    }
}

fn empty_or_opt(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "-".into())
}

fn task_list_item(task: &Task) -> ListItem<'static> {
    let progress = progress_label(task);
    let labels = if task.labels.is_empty() {
        String::new()
    } else {
        format!("  [{}]", task.labels.join(", "))
    };
    let priority = task
        .priority
        .as_deref()
        .map(|p| format!(" ({p})"))
        .unwrap_or_default();
    let progress_part = if progress.is_empty() {
        String::new()
    } else {
        format!("  {progress}")
    };
    ListItem::new(format!(
        "{} {}{}{}{}",
        task.id, task.title, priority, progress_part, labels
    ))
}

fn board_card_lines(task: &Task) -> Vec<Line<'static>> {
    let progress = progress_label(task);
    let labels = if task.labels.is_empty() {
        String::new()
    } else {
        format!(" [{}]", task.labels.join(", "))
    };
    let meta = format!("{}{}", progress, labels);
    vec![
        Line::from(Span::raw(format!("{} {}", task.id, task.title))),
        Line::from(Span::raw(format!("  {meta}"))),
    ]
}

fn draw_list(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let tasks = app.display_tasks(config);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Tasks ({}) ", tasks.len()));
    let inner = block.inner(area);
    let items: Vec<ListItem> = if tasks.is_empty() {
        vec![ListItem::new("No tasks found.")]
    } else {
        tasks.iter().map(task_list_item).collect()
    };
    let mut state = ListState::default();
    state.select(if tasks.is_empty() {
        None
    } else {
        Some(app.selected.min(tasks.len() - 1))
    });
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, area, &mut state);
    let offset = state.offset();
    app.row_areas.clear();
    for (i, task) in tasks.iter().enumerate().skip(offset) {
        let row = i - offset;
        let y = inner.y + row as u16;
        if y >= inner.y + inner.height {
            break;
        }
        app.row_areas.push((
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
            task.id.clone(),
        ));
    }
}

fn draw_board(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let columns = app.columns(config);
    if columns.is_empty() {
        let block = Block::default().borders(Borders::ALL).title(" Board ");
        frame.render_widget(Paragraph::new("No tasks found.").block(block), area);
        return;
    }
    app.ensure_rows(columns.len());
    let chunks: Vec<Rect> = match app.layout {
        BoardLayout::Horizontal => Layout::default()
            .direction(Direction::Horizontal)
            .constraints(vec![Constraint::Min(18); columns.len()])
            .split(area)
            .to_vec(),
        BoardLayout::Vertical => Layout::default()
            .direction(Direction::Vertical)
            .constraints(vec![Constraint::Min(4); columns.len()])
            .split(area)
            .to_vec(),
    };
    app.row_areas.clear();
    for (col_index, (column, rect)) in columns.iter().zip(chunks.iter()).enumerate() {
        let title = format!(" {} ({}) ", column.title, column.tasks.len());
        let block = Block::default().borders(Borders::ALL).title(title);
        let inner = block.inner(*rect);
        // Row order, with the move ghost spliced into the target column.
        let mut rows: Vec<Task> = column.tasks.clone();
        if let Some(op) = &app.move_op {
            if op.target_col == col_index {
                let by_id = |id: &str| {
                    columns
                        .iter()
                        .flat_map(|c| c.tasks.iter())
                        .find(|t| &t.id == id)
                        .cloned()
                };
                let block_tasks: Vec<Task> =
                    op.selected_ids.iter().filter_map(|id| by_id(id)).collect();
                rows.retain(|t| !op.selected_ids.contains(&t.id));
                let at = op.target_index.min(rows.len());
                for (offset, task) in block_tasks.into_iter().enumerate() {
                    rows.insert(at + offset, task);
                }
            }
        }
        let cursor = if let Some(op) = &app.move_op {
            if op.target_col == col_index {
                op.target_index
            } else {
                app.board_rows.get(col_index).copied().unwrap_or(0)
            }
        } else {
            app.board_rows.get(col_index).copied().unwrap_or(0)
        };
        let items: Vec<ListItem> = rows
            .iter()
            .map(|task| ListItem::new(board_card_lines(task)))
            .collect();
        let mut state = ListState::default();
        state.select(if rows.is_empty() {
            None
        } else {
            Some(cursor.min(rows.len() - 1))
        });
        let list = List::new(items)
            .block(block)
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(list, *rect, &mut state);
        let offset = state.offset();
        for (i, task) in rows.iter().enumerate().skip(offset) {
            let y = inner.y + (i - offset) as u16 * 2;
            if y + 1 >= inner.y + inner.height && inner.height > 0 {
                if y >= inner.y + inner.height {
                    break;
                }
            }
            if app.layout == BoardLayout::Horizontal {
                app.row_areas.push((
                    Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 2,
                    },
                    task.id.clone(),
                ));
            }
        }
    }
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let Some(task) = app.active_task(config) else {
        let block = Block::default().borders(Borders::ALL).title(" Task ");
        frame.render_widget(Paragraph::new("No task selected.").block(block), area);
        return;
    };
    let lines = detail_lines(&task, config);
    let height = area.height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(height.max(1)) as u16;
    if app.detail_scroll > max_scroll {
        app.detail_scroll = max_scroll;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", task.id));
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_context(frame: &mut Frame, area: Rect, app: &mut App) {
    let text = app
        .context_plain
        .clone()
        .unwrap_or_else(|| "No context capsule loaded.".to_string());
    let height = area.height.saturating_sub(2) as usize;
    let max_scroll = text.lines().count().saturating_sub(height.max(1)) as u16;
    if app.detail_scroll > max_scroll {
        app.detail_scroll = max_scroll;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" context {} ", app.context_task_id));
    let paragraph = Paragraph::new(text)
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_composer(frame: &mut Frame, area: Rect, app: &App, config: &BacklogConfig) {
    let Some(composer) = &app.composer else {
        return;
    };
    let marker = |field: usize| if composer.field == field { ">" } else { " " };
    let status = composer.status.clone().unwrap_or_else(|| {
        config
            .default_status
            .clone()
            .unwrap_or_else(|| "To Do".to_string())
    });
    let mut lines = vec![
        format!("{} Title:       {}", marker(0), composer.title),
        format!("{} Description: {}", marker(1), composer.description),
        format!("{} Due date:    {}", marker(2), composer.due_date),
        format!("{} Status:      {}", marker(3), status),
        format!(
            "{} Type:        {}",
            marker(4),
            composer.task_type.clone().unwrap_or_else(|| "-".into())
        ),
        format!(
            "{} Priority:    {}",
            marker(5),
            composer.priority.clone().unwrap_or_else(|| "-".into())
        ),
    ];
    if composer_has_project(config) {
        lines.push(format!(
            "{} Project:     {}",
            marker(6),
            composer.project.clone().unwrap_or_else(|| "-".into())
        ));
    }
    lines.push(String::new());
    lines.push(format!(
        "{} [Create task]",
        marker(composer_button_field(config))
    ));
    lines.push(String::new());
    lines.push("Tab/Enter/Up/Down choose a field, Left/Right changes the selectors,".into());
    lines.push("type title/description/due date, Enter on Create creates, Esc cancels.".into());
    let block = Block::default().borders(Borders::ALL).title(" New task ");
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(block)
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

fn draw_records(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let _ = config;
    let visible = app.visible_records();
    let title = match app.record_family {
        Some(family) => format!(
            " {} ({}) ",
            match &app.records.first().map(|item| &item.source) {
                Some(RecordSource::Workspace(manifest)) => {
                    format!("Workspace records · {}", manifest.display())
                }
                _ => family.label().to_string(),
            },
            visible.len()
        ),
        None => match &app.records.first().map(|item| &item.source) {
            Some(RecordSource::Workspace(manifest)) => {
                format!(" Workspace records · {} ", manifest.display())
            }
            _ => " Records ".to_string(),
        },
    };
    let block = Block::default().borders(Borders::ALL).title(title);
    let items: Vec<ListItem> = if visible.is_empty() {
        vec![ListItem::new("No records found.")]
    } else {
        visible
            .iter()
            .map(|item| {
                let suffix = if item.meta.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", item.meta)
                };
                let archived = if item.archived { "  [archived]" } else { "" };
                let id = if item.id.is_empty() {
                    String::new()
                } else {
                    format!("{} ", item.id)
                };
                ListItem::new(format!("{id}{}{suffix}{archived}", item.title))
            })
            .collect()
    };
    let mut state = ListState::default();
    state.select(if visible.is_empty() {
        None
    } else {
        Some(app.record_selected.min(visible.len() - 1))
    });
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, area, &mut state);
}

pub(super) fn work_detail_lines(row: &crate::work_experience::WorkItemOut) -> Vec<String> {
    let item = &row.item;
    let mut lines = vec![
        format!("{} — {}", item.task_id, item.title),
        format!("Status: {}", item.status),
        format!(
            "Scope: {}/{}/{}",
            item.scope.account,
            item.scope.project_id.as_deref().unwrap_or("-"),
            item.scope.source_id
        ),
        format!("Deep link: {}", row.deep_link),
        String::new(),
        format!(
            "Assignee (human): {}",
            if item.is_assignee { "yes" } else { "no" }
        ),
        format!("Claim holder: {}", item.claim_role.state),
    ];
    if let Some(holder) = &item.claim_role.holder_subject {
        lines.push(format!("Claim holder subject: {holder}"));
    }
    if let Some(agent) = &item.agent_execution {
        lines.push(format!(
            "Agent execution: {} (generation {})",
            agent.reference, agent.generation
        ));
    }
    lines.push(format!("Roles: {}", item.roles.join(", ")));
    lines
}

fn draw_my_work(frame: &mut Frame, area: Rect, app: &mut App) {
    let title = format!(
        " My Work · {} ({}) marked {} ",
        app.work_actor,
        app.work_rows.len(),
        app.work_focus.marked_ids().len()
    );
    let block = Block::default().borders(Borders::ALL).title(title);
    let items: Vec<ListItem> = match app.work_focus.state() {
        hodei_boards_core::NavState::Loading => vec![ListItem::new("Loading…")],
        hodei_boards_core::NavState::Error => vec![ListItem::new(format!(
            "Error: {}",
            app.work_focus.error().unwrap_or("load failed")
        ))],
        hodei_boards_core::NavState::Empty => vec![ListItem::new(format!(
            "No work for {} in this scope.",
            app.work_actor
        ))],
        hodei_boards_core::NavState::Ready => app
            .work_rows
            .iter()
            .map(|row| {
                let item = &row.item;
                let mark = if app.work_focus.is_marked(&item.task_id) {
                    "[x]"
                } else {
                    "[ ]"
                };
                ListItem::new(format!(
                    "{mark} {} {} ({} claim:{})",
                    item.task_id,
                    item.title,
                    if item.roles.is_empty() {
                        "—".to_string()
                    } else {
                        item.roles.join(", ")
                    },
                    item.claim_role.state
                ))
            })
            .collect(),
    };
    let mut state = ListState::default();
    state.select(app.work_focus.focused_index());
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_my_work_detail(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(row) = app.selected_work_item() else {
        let block = Block::default().borders(Borders::ALL).title(" My Work ");
        frame.render_widget(Paragraph::new("No work item selected.").block(block), area);
        return;
    };
    let lines = work_detail_lines(&row);
    let height = area.height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(height.max(1)) as u16;
    if app.detail_scroll > max_scroll {
        app.detail_scroll = max_scroll;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", row.item.task_id));
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_record_detail(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let _ = config;
    let Some(item) = app.selected_record() else {
        let block = Block::default().borders(Borders::ALL).title(" Record ");
        frame.render_widget(Paragraph::new("No record selected.").block(block), area);
        return;
    };
    let mut lines = item.detail.clone();
    if item.archived {
        lines.push(String::new());
        lines.push("(archived — readonly)".to_string());
    }
    let height = area.height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(height.max(1)) as u16;
    if app.text_scroll > max_scroll {
        app.text_scroll = max_scroll;
    }
    let title = if item.id.is_empty() {
        item.title.clone()
    } else {
        item.id.clone()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "));
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.text_scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_overview(frame: &mut Frame, area: Rect, app: &mut App, config: &BacklogConfig) {
    let lines = overview_lines(&app.tasks, app.overview_drafts, config);
    let height = area.height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(height.max(1)) as u16;
    if app.text_scroll > max_scroll {
        app.text_scroll = max_scroll;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} - Project Overview ", config.project_name));
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.text_scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" Help ");
    let paragraph = Paragraph::new(BOARD_HELP.join("\n"))
        .block(block)
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

/// Renders one frame.
pub(super) fn draw(frame: &mut Frame, app: &mut App, config: &BacklogConfig) {
    let area = frame.area();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(header_line(app, config)).alignment(Alignment::Left),
        rows[0],
    );
    match app.view {
        View::List => draw_list(frame, rows[1], app, config),
        View::Board => draw_board(frame, rows[1], app, config),
        View::Detail => draw_detail(frame, rows[1], app, config),
        View::Context => draw_context(frame, rows[1], app),
        View::Overview => draw_overview(frame, rows[1], app, config),
        View::Records => draw_records(frame, rows[1], app, config),
        View::RecordDetail => draw_record_detail(frame, rows[1], app, config),
        View::MyWork => draw_my_work(frame, rows[1], app),
        View::MyWorkDetail => draw_my_work_detail(frame, rows[1], app),
        View::Composer => {
            let popup = centered_rect(area);
            frame.render_widget(Clear, popup);
            draw_composer(frame, popup, app, config);
        }
        View::Help => {
            let popup = centered_rect(area);
            frame.render_widget(Clear, popup);
            draw_help(frame, popup);
        }
    }
    frame.render_widget(Paragraph::new(footer_line(app)), rows[2]);
}

fn centered_rect(area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(15),
            Constraint::Percentage(70),
            Constraint::Percentage(15),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(10),
            Constraint::Percentage(80),
            Constraint::Percentage(10),
        ])
        .split(vertical[1]);
    horizontal[1]
}
