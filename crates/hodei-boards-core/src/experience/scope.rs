//! Trusted shell scope (HDB-167): the tenant account, project
//! and source identity every derived view is bound to.

use serde::{Deserialize, Serialize};

/// The trusted scope of the shell: tenant account, project and source.
///
/// Every derived view (lists, caches, saved-query results, panels)
/// is bound to one scope. Switching scope purges derived state so
/// nothing from the previous scope survives in the new view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceScope {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Project identifier inside the account, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Stable source identifier inside the account.
    pub source_id: String,
}

pub(super) fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != '@')
}

impl ExperienceScope {
    /// Builds a scope, refusing empty or malformed identity tokens.
    #[must_use]
    pub fn new(
        account: impl Into<String>,
        project_id: Option<String>,
        source_id: impl Into<String>,
    ) -> Option<Self> {
        let account = account.into();
        let source_id = source_id.into();
        if !valid_token(&account) || !valid_token(&source_id) {
            return None;
        }
        if let Some(project) = &project_id {
            if !valid_token(project) {
                return None;
            }
        }
        Some(Self {
            account,
            project_id,
            source_id,
        })
    }
}
