//! Shell navigation focus (HDB-167): list state and the pure
//! keyboard focus list; renderers only draw what this decides.

use std::collections::BTreeSet;

/// Loading/empty/error/ready state of a shell list, shared by
/// every surface so the states mean the same everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavState {
    /// Data is being loaded; no stale items are shown.
    Loading,
    /// Items are present and navigable.
    Ready,
    /// Loaded successfully with no items.
    Empty,
    /// Loading failed; the error is shown instead of stale data.
    Error,
}

impl NavState {
    /// Stable label of the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Empty => "empty",
            Self::Error => "error",
        }
    }
}

/// Keyboard focus list: the pure navigation state behind the
/// shell lists (visible focus, clamped movement, bulk marks).
/// Renderers only draw `focused_index`; all movement rules live
/// here so keyboard journeys are testable without a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusList {
    state: NavState,
    items: Vec<String>,
    focused: Option<usize>,
    marked: BTreeSet<String>,
    error: Option<String>,
}

impl Default for FocusList {
    fn default() -> Self {
        Self::new_loading()
    }
}

impl FocusList {
    /// A fresh list in the loading state, showing nothing stale.
    #[must_use]
    pub fn new_loading() -> Self {
        Self {
            state: NavState::Loading,
            items: Vec::new(),
            focused: None,
            marked: BTreeSet::new(),
            error: None,
        }
    }

    /// Current list state.
    #[must_use]
    pub const fn state(&self) -> NavState {
        self.state
    }

    /// Failure message while in the error state.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Visible item ids in display order.
    #[must_use]
    pub fn items(&self) -> &[String] {
        &self.items
    }

    /// Index a renderer must draw as the visible focus.
    #[must_use]
    pub const fn focused_index(&self) -> Option<usize> {
        self.focused
    }

    /// Focused item id, when the list is ready.
    #[must_use]
    pub fn focused_id(&self) -> Option<&str> {
        self.focused
            .and_then(|index| self.items.get(index))
            .map(String::as_str)
    }

    /// Marks kept for bulk operations, sorted.
    #[must_use]
    pub fn marked_ids(&self) -> Vec<String> {
        self.marked.iter().cloned().collect()
    }

    /// Whether `id` is marked for a bulk operation.
    #[must_use]
    pub fn is_marked(&self, id: &str) -> bool {
        self.marked.contains(id)
    }

    /// Enters the loading state and drops every item and mark.
    pub fn set_loading(&mut self) {
        self.state = NavState::Loading;
        self.items.clear();
        self.focused = None;
        self.marked.clear();
        self.error = None;
    }

    /// Enters the error state; stale items and marks never survive
    /// into it.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.state = NavState::Error;
        self.items.clear();
        self.focused = None;
        self.marked.clear();
        self.error = Some(message.into());
    }

    /// Loads a fresh item set. Focus stays on the same id when it
    /// is still present, otherwise it clamps into range; marks for
    /// vanished ids are dropped. An empty set is the empty state.
    pub fn set_ready(&mut self, items: Vec<String>) {
        let previous = self.focused_id().map(str::to_string);
        let previous_index = self.focused.unwrap_or(0);
        self.marked.retain(|id| items.contains(id));
        self.items = items;
        self.error = None;
        if self.items.is_empty() {
            self.state = NavState::Empty;
            self.focused = None;
            return;
        }
        self.state = NavState::Ready;
        self.focused = Some(match previous {
            Some(id) => self
                .items
                .iter()
                .position(|candidate| *candidate == id)
                .unwrap_or_else(|| previous_index.min(self.items.len() - 1)),
            None => 0,
        });
    }

    fn move_by(&mut self, delta: i64) {
        if self.state != NavState::Ready {
            return;
        }
        let len = self.items.len() as i64;
        if len == 0 {
            return;
        }
        let current = self.focused.unwrap_or(0) as i64;
        self.focused = Some((current + delta).clamp(0, len - 1) as usize);
    }

    /// Moves focus one item down (clamped at the end).
    pub fn move_next(&mut self) {
        self.move_by(1);
    }

    /// Moves focus one item up (clamped at the start).
    pub fn move_prev(&mut self) {
        self.move_by(-1);
    }

    /// Moves focus by a page of `delta` items (clamped).
    pub fn move_page(&mut self, delta: i64) {
        self.move_by(delta);
    }

    /// Focuses the first item.
    pub fn move_home(&mut self) {
        if self.state == NavState::Ready && !self.items.is_empty() {
            self.focused = Some(0);
        }
    }

    /// Focuses the last item.
    pub fn move_end(&mut self) {
        if self.state == NavState::Ready && !self.items.is_empty() {
            self.focused = Some(self.items.len() - 1);
        }
    }

    /// Toggles the bulk mark of the focused item; returns the new
    /// mark state (`false` when nothing is focused).
    pub fn toggle_mark_focused(&mut self) -> bool {
        let Some(id) = self.focused_id().map(str::to_string) else {
            return false;
        };
        if self.marked.contains(&id) {
            self.marked.remove(&id);
            false
        } else {
            self.marked.insert(id);
            true
        }
    }

    /// Toggles the bulk mark of `id` when it is in the list.
    pub fn toggle_mark(&mut self, id: &str) -> bool {
        if !self.items.iter().any(|candidate| candidate == id) {
            return false;
        }
        if self.marked.contains(id) {
            self.marked.remove(id);
            false
        } else {
            self.marked.insert(id.to_string());
            true
        }
    }
}
