//! Wake subscription registry (HDB-178): which actor may read
//! which tasks, checked before any delivery.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// Maximum accepted length of one wake actor identity.
pub const MAX_WAKE_ACTOR_LEN: usize = 512;

/// Identity-based visibility registry for wake consumers.
///
/// Maps a verified actor identity to the task ids it may read.
/// Hosted surfaces fill it from their authorizer; the local profile
/// fills it from its declared actor scope. Filtering happens here,
/// before delivery: an event whose task the actor cannot read never
/// leaves the consumer, so no payload reaches an unauthorized actor
/// for the client to filter out afterwards. Clones share one
/// registry, so revoking an actor takes effect on live consumers.
#[derive(Debug, Clone, Default)]
pub struct WakeAccess {
    grants: Arc<Mutex<HashMap<String, BTreeSet<String>>>>,
}

impl WakeAccess {
    /// Creates an empty registry (no actor registered).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_grants(&self) -> std::sync::MutexGuard<'_, HashMap<String, BTreeSet<String>>> {
        self.grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Grants `actor` visibility of `task_ids`, registering the actor.
    ///
    /// Returns `false` without registering when the actor identity
    /// is empty, overlong or contains control characters.
    pub fn grant(
        &self,
        actor: &str,
        task_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> bool {
        if actor.is_empty()
            || actor.len() > MAX_WAKE_ACTOR_LEN
            || actor.chars().any(char::is_control)
        {
            return false;
        }
        let mut grants = self.lock_grants();
        let visible = grants.entry(actor.to_string()).or_default();
        visible.extend(
            task_ids
                .into_iter()
                .map(Into::into)
                .filter(|task_id| !task_id.is_empty()),
        );
        true
    }

    /// Revokes every visibility of `actor` and unregisters it: live
    /// consumers of that actor stop receiving events immediately.
    pub fn revoke_actor(&self, actor: &str) {
        self.lock_grants().remove(actor);
    }

    /// Revokes only `task_id` for `actor`; the actor stays registered.
    pub fn revoke_task(&self, actor: &str, task_id: &str) {
        if let Some(visible) = self.lock_grants().get_mut(actor) {
            visible.remove(task_id);
        }
    }

    /// Whether `actor` is registered (may hold a wake subscription).
    #[must_use]
    pub fn actor_registered(&self, actor: &str) -> bool {
        self.lock_grants().contains_key(actor)
    }

    /// Whether `actor` may read `task_id` right now.
    #[must_use]
    pub fn can_read(&self, actor: &str, task_id: &str) -> bool {
        self.lock_grants()
            .get(actor)
            .is_some_and(|visible| visible.contains(task_id))
    }
}
