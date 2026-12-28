//! Saved views (HDB-167): a conserved filter plus the scope it
//! was saved against, executed only over the caller's
//! authorized slice.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;

use super::scope::{valid_token, ExperienceScope};
use super::{project_work_item, WorkFilter, WorkItemView, WorkTaskInput};

/// A saved query: filter plus the scope it was saved against.
/// Visibility of this definition grants nothing by itself;
/// execution always runs over the caller's authorized slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    /// Stable query identifier chosen by its owner.
    pub id: String,
    /// Human title.
    pub title: String,
    /// Owner principal that saved the query.
    pub owner: String,
    /// Scope the query conserves and executes against.
    pub scope: ExperienceScope,
    /// Conserved filter.
    #[serde(default)]
    pub filter: WorkFilter,
}

impl SavedQuery {
    /// Builds a saved query, refusing malformed identifiers.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        owner: impl Into<String>,
        scope: ExperienceScope,
        filter: WorkFilter,
    ) -> Option<Self> {
        let id = id.into();
        if !valid_token(&id) {
            return None;
        }
        Some(Self {
            id,
            title: title.into(),
            owner: owner.into(),
            scope,
            filter,
        })
    }
}

/// Executes a saved query for `principal` over `authorized` tasks.
///
/// Only tasks that are both inside the query scope and present in
/// the caller's authorized slice can appear: knowing or seeing the
/// query definition never grants access to its data. The executor
/// (not the query owner) is `principal`, so role fields describe
/// the person asking now.
#[must_use]
pub fn execute_saved_query(
    query: &SavedQuery,
    authorized: &[WorkTaskInput],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    principal: &str,
    now_unix: i64,
) -> Vec<WorkItemView> {
    let mut items: Vec<WorkItemView> = authorized
        .iter()
        .filter(|task| task.scope == query.scope && query.filter.matches(task))
        .map(|task| {
            let claim = claims.get(&task.id).and_then(|record| record.as_ref());
            project_work_item(task, claim, claims_known, principal, now_unix)
        })
        .collect();
    items.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    items
}
