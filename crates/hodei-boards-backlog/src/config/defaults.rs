//! Schema-migration defaults: the oracle defaults applied to the
//! fields a parsed configuration leaves absent. This is the only
//! place those fill-in values live; parsing itself applies just its
//! load-time defaults (statuses and date format) in
//! [`super::parse`].

use super::{BacklogConfig, ConfigNumber, DEFAULT_STATUSES};

impl BacklogConfig {
    /// Whether the parsed configuration is missing one of the fields the
    /// oracle migrates with schema defaults.
    #[must_use]
    pub fn requires_schema_migration(&self) -> bool {
        self.default_port.is_none()
            || self.auto_open_browser.is_none()
            || self.remote_operations.is_none()
            || self.auto_commit.is_none()
    }

    /// Applies the oracle's schema migration defaults to missing fields.
    #[must_use]
    pub fn migrate(self) -> Self {
        Self {
            project_name: self.project_name,
            default_editor: Some(self.default_editor.unwrap_or_default()),
            default_status: Some(self.default_status.unwrap_or_default()),
            statuses: if self.statuses.is_empty() {
                DEFAULT_STATUSES.iter().map(|s| (*s).to_string()).collect()
            } else {
                self.statuses
            },
            labels: self.labels,
            date_format: self.date_format,
            max_column_width: self.max_column_width.or(Some(ConfigNumber::Int(80))),
            auto_open_browser: self.auto_open_browser.or(Some(true)),
            default_port: self.default_port.or(Some(ConfigNumber::Int(6420))),
            remote_operations: self.remote_operations.or(Some(true)),
            auto_commit: self.auto_commit.or(Some(false)),
            bypass_git_hooks: self.bypass_git_hooks.or(Some(false)),
            check_active_branches: self.check_active_branches.or(Some(true)),
            active_branch_days: self.active_branch_days.or(Some(ConfigNumber::Int(30))),
            ..self
        }
    }
}
