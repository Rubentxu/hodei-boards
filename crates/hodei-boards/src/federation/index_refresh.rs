//! Derived index cache and entry rebuild for the federation facade.

use std::collections::BTreeMap;
use std::sync::RwLock;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_core::{BacklogSource, GlobalWorkItemId, SourceRevision};

use super::{FederatedItem, FederationError, SourceSnapshot};
use crate::hosted::{HostedAuthorizer, TrustedScope};

#[derive(Debug, Clone)]
pub(super) struct IndexedSource {
    pub(super) revision: SourceRevision,
    pub(super) content_digest: Option<String>,
    pub(super) observed_at_unix: i64,
    pub(super) items: Vec<FederatedItem>,
    pub(super) withheld_items: usize,
}

pub(super) type SourceIndex = BTreeMap<String, BTreeMap<String, IndexedSource>>;

pub(super) fn cached_entry(
    index: &RwLock<SourceIndex>,
    account: &str,
    source_key: &str,
) -> Option<IndexedSource> {
    index
        .read()
        .expect("index lock")
        .get(account)
        .and_then(|entries| entries.get(source_key))
        .cloned()
}

pub(super) fn store_entry(
    index: &RwLock<SourceIndex>,
    account: &str,
    source_key: &str,
    entry: &IndexedSource,
) {
    index
        .write()
        .expect("index lock")
        .entry(account.to_string())
        .or_default()
        .insert(source_key.to_string(), entry.clone());
}

pub(super) fn clear_account(index: &RwLock<SourceIndex>, account: &str) {
    index.write().expect("index lock").remove(account);
}

pub(super) fn invalidate_source(index: &RwLock<SourceIndex>, account: &str, source_key: &str) {
    let mut guard = index.write().expect("index lock");
    if let Some(entries) = guard.get_mut(account) {
        entries.remove(source_key);
    }
}

pub(super) fn build_entry(
    context: &VerifiedContext,
    authorizer: &HostedAuthorizer,
    scope: &TrustedScope,
    source: &BacklogSource,
    snapshot: &SourceSnapshot,
    now_unix: i64,
) -> Result<IndexedSource, FederationError> {
    let mut visible_items = Vec::new();
    let mut withheld_items = 0usize;
    for task in &snapshot.tasks {
        if !authorizer.can_read_task(context, &scope, &task.id) {
            withheld_items += 1;
            continue;
        }
        let global_id = GlobalWorkItemId::new(source.hrn().clone(), task.id.clone())?;
        let external_references = snapshot
            .external_references
            .get(&task.id)
            .cloned()
            .unwrap_or_default();
        let file_revision = task
            .file_path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .map(|bytes| sha256_hex(&bytes));
        visible_items.push(FederatedItem {
            global_id,
            source_hrn: source.hrn().clone(),
            source_id: source.source_id().to_string(),
            visible_id: task.id.clone(),
            title: task.title.clone(),
            status: task.status.clone(),
            revision: snapshot.revision.clone(),
            observed_at_unix: now_unix,
            file_revision,
            external_references,
        });
    }
    let entry = IndexedSource {
        revision: snapshot.revision.clone(),
        content_digest: snapshot.content_digest.clone(),
        observed_at_unix: now_unix,
        items: visible_items,
        withheld_items,
    };
    Ok(entry)
}
