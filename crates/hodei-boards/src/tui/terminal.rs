//! Terminal session seam: the raw-mode/alternate-screen guard, the
//! signal watcher, the external-editor suspend/re-enter hand-off and
//! the OSC 52 clipboard write. The event loop and effect execution
//! stay in the parent module, which coordinates this seam with
//! `super::keymap`, `super::update` and `super::render`.

use super::*;
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use std::io::Write;

/// RAII terminal guard: raw mode + alternate screen + mouse capture while
/// alive; every exit path (quit key, signal flag, error, editor hand-off
/// midpoint) restores through the same sequence.
pub(super) struct TerminalGuard;

impl TerminalGuard {
    pub(super) fn enter() -> Result<Self, String> {
        enable_raw_mode().map_err(|e| e.to_string())?;
        let mut stdout = std::io::stdout();
        execute!(stdout, EnterAlternateScreen, event::EnableMouseCapture)
            .map_err(|e| e.to_string())?;
        Ok(TerminalGuard)
    }

    pub(super) fn restore(&self) {
        let _ = disable_raw_mode();
        let mut stdout = std::io::stdout();
        let _ = execute!(stdout, event::DisableMouseCapture, LeaveAlternateScreen);
        let _ = stdout.flush();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Watches SIGINT/SIGTERM on a helper thread and flips a flag the event
/// loop polls, so external termination still restores the terminal.
/// Ctrl-C typed in raw mode arrives as a key event instead.
#[cfg(unix)]
pub(super) fn spawn_signal_watcher(flag: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => return,
        };
        runtime.block_on(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let mut interrupt = signal(SignalKind::interrupt()).ok();
            let mut terminate = signal(SignalKind::terminate()).ok();
            loop {
                let fired = tokio::select! {
                    result = async {
                        match interrupt.as_mut() {
                            Some(s) => s.recv().await.is_some(),
                            None => std::future::pending::<bool>().await,
                        }
                    } => result,
                    result = async {
                        match terminate.as_mut() {
                            Some(s) => s.recv().await.is_some(),
                            None => std::future::pending::<bool>().await,
                        }
                    } => result,
                };
                if fired {
                    flag.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    });
}

#[cfg(not(unix))]
pub(super) fn spawn_signal_watcher(_flag: Arc<AtomicBool>) {}

/// Editor command for the hand-off: config `default_editor`, then
/// `$VISUAL`, then `$EDITOR`, then `vi`. The snapshot editor failure path
/// keeps the TUI alive with a transient message, which the loop mirrors.
fn editor_command(config: &BacklogConfig) -> String {
    if let Some(command) = config.default_editor.as_deref() {
        if !command.trim().is_empty() {
            return command.trim().to_string();
        }
    }
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                return value.trim().to_string();
            }
        }
    }
    "vi".to_string()
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = std::io::stdout();
    let _ = execute!(stdout, event::DisableMouseCapture, LeaveAlternateScreen);
    let _ = stdout.flush();
}

pub(super) fn open_external_editor(project: &ProjectContext, task_id: &str) -> Result<(), String> {
    let tasks = load_tasks(project).map_err(|e| e.to_string())?;
    let task = tasks
        .iter()
        .find(|t| t.id == task_id)
        .ok_or_else(|| format!("Task {task_id} not found."))?;
    let path: PathBuf = task
        .file_path
        .clone()
        .ok_or_else(|| format!("Task {task_id} has no file to edit."))?;
    restore_terminal();
    let command_text = editor_command(&project.config);
    let mut parts = command_text.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let extra: Vec<&str> = parts.collect();
    let status = std::process::Command::new(program)
        .args(&extra)
        .arg(&path)
        .status()
        .map_err(|e| format!("Failed to open editor: {e}"));
    match status {
        Ok(_) => Ok(()),
        Err(message) => Err(message),
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub(super) fn copy_osc52<W: Write>(writer: &mut W, text: &str) {
    let encoded = base64_encode(text.as_bytes());
    let _ = write!(writer, "\x1b]52;c;{encoded}\x07");
    let _ = writer.flush();
}

/// Runs the external editor on an arbitrary file with the same
/// suspend/re-enter seam as the task editor hand-off.
pub(super) fn run_editor_on_path(
    _terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    project: &ProjectContext,
    path: &PathBuf,
) -> Result<(), String> {
    restore_terminal();
    let command_text = editor_command(&project.config);
    let mut parts = command_text.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let extra: Vec<&str> = parts.collect();
    let status = std::process::Command::new(program)
        .args(&extra)
        .arg(path)
        .status()
        .map_err(|e| format!("Failed to open editor: {e}"));
    enable_raw_mode().map_err(|e| e.to_string())?;
    let mut stdout = std::io::stdout();
    let _ = stdout.execute(EnterAlternateScreen);
    let _ = stdout.execute(event::EnableMouseCapture);
    match status {
        Ok(_) => Ok(()),
        Err(message) => Err(message),
    }
}
