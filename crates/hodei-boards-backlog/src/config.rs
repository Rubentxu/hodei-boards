//! Backlog.md configuration file parsing, preservation and serialization.
//!
//! The configuration format is a YAML mapping owned partly by Backlog.md
//! (known keys) and partly by the user (comments, custom keys). Serialization
//! updates only owned keys in place so comments, custom keys and ordering are
//! preserved across read-modify-write cycles, matching the pinned oracle's
//! observable behaviour.
//!
//! The implementation is split by responsibility into private
//! submodules: `parse` (the reading side: file decoding and typed
//! parsing), `validation` (the shared error constructors the parser
//! reports through), `defaults` (the schema-migration defaults),
//! `serialize` (the writing side: in-place preservation of comments,
//! custom keys and ordering) and `values` (the effective values a
//! caller observes: configured priorities, types, decision statuses
//! and projects over their defaults). This module keeps the shared
//! types and constants plus the public facade re-exports; the
//! reading side never depends on the effective values, and no
//! submodule duplicates another's rules.

mod defaults;
mod parse;
mod serialize;
mod validation;
mod values;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fmt;

pub use parse::parse_config;
pub use serialize::serialize_config;
pub use values::{decision_status_values, priority_options, project_values, task_type_values};

/// Default task statuses used when the configuration does not define any.
pub const DEFAULT_STATUSES: [&str; 3] = ["To Do", "In Progress", "Done"];
/// Default decision statuses.
pub const DEFAULT_DECISION_STATUSES: [&str; 4] = ["proposed", "accepted", "rejected", "superseded"];
/// Default task types.
pub const DEFAULT_TASK_TYPES: [&str; 7] = [
    "bug",
    "feature",
    "enhancement",
    "task",
    "chore",
    "docs",
    "spike",
];
/// Default priority labels paired with their normalized values.
pub const DEFAULT_PRIORITIES: [(&str, &str); 3] =
    [("High", "high"), ("Medium", "medium"), ("Low", "low")];

/// Typed configuration failures that a user can provoke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// A list-valued key was present but could not be read as a list.
    InvalidList {
        /// Configuration file path reported in the message.
        path: String,
        /// Configuration key.
        key: String,
        /// What was found instead of a list.
        detail: String,
    },
    /// A key's YAML value could not be parsed at all.
    InvalidYaml {
        /// Configuration file path reported in the message.
        path: String,
        /// Configuration key.
        key: String,
        /// YAML parser detail reported in the message.
        detail: String,
    },
    /// The browser hostname contains a protocol, port, path or whitespace.
    InvalidBrowserHostname {
        /// Configuration file path reported in the message.
        path: String,
    },
    /// The configuration file could not be read or written.
    Io {
        /// Configuration file path.
        path: String,
        /// Operating-system error text.
        message: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidList { path, key, detail } => write!(
                f,
                "Backlog could not start because {path} has an invalid value for \"{key}\": {detail}. Edit that key so its value is a list, then run the command again."
            ),
            Self::InvalidYaml { path, key, detail } => write!(
                f,
                "Backlog could not start because {path} has an invalid value for \"{key}\": {detail}. Edit that key so its value is valid YAML, then run the command again."
            ),
            Self::InvalidBrowserHostname { path } => write!(
                f,
                "Backlog could not start because {path} has an invalid value for \"browser_hostname\": Invalid browser hostname: use a hostname or IP address without a protocol, port, or path.. Use a quoted hostname or IP address without a protocol, port, or path."
            ),
            Self::Io { path, message } => write!(f, "Cannot access config {path}: {message}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Numeric configuration value with the oracle's `Number.parseInt` semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigNumber {
    /// An integer parsed from the decimal prefix of the value.
    Int(i64),
    /// An unparseable value, equivalent to JavaScript `NaN`.
    NotANumber,
}

impl ConfigNumber {
    /// Parses the leading base-10 integer of a scalar like JavaScript `parseInt(value, 10)`.
    #[must_use]
    pub fn parse_decimal_prefix(value: &str) -> Self {
        let trimmed = value.trim_start();
        let bytes = trimmed.as_bytes();
        let mut end = 0;
        if end < bytes.len() && (bytes[end] == b'-' || bytes[end] == b'+') {
            end += 1;
        }
        let digits_start = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end == digits_start {
            return Self::NotANumber;
        }
        match trimmed[..end].parse::<i64>() {
            Ok(number) => Self::Int(number),
            Err(_) => Self::NotANumber,
        }
    }
}

impl fmt::Display for ConfigNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(number) => write!(f, "{number}"),
            Self::NotANumber => write!(f, "NaN"),
        }
    }
}

/// Parsed project configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BacklogConfig {
    /// Human-readable project name.
    pub project_name: String,
    /// Default assignees, when configured.
    pub default_assignee: Option<Vec<String>>,
    /// Default reporter, when configured.
    pub default_reporter: Option<String>,
    /// Default status for new tasks.
    pub default_status: Option<String>,
    /// Configured task statuses in board order.
    pub statuses: Vec<String>,
    /// Configured decision statuses.
    pub decision_statuses: Option<Vec<String>>,
    /// Configured labels.
    pub labels: Vec<String>,
    /// Configured task types.
    pub task_types: Option<Vec<String>>,
    /// Configured priorities.
    pub priorities: Option<Vec<String>>,
    /// Configured project names.
    pub projects: Option<Vec<String>>,
    /// Default Definition of Done items.
    pub definition_of_done: Option<Vec<String>>,
    /// Display date format.
    pub date_format: String,
    /// Preferred maximum column width.
    pub max_column_width: Option<ConfigNumber>,
    /// Default editor command.
    pub default_editor: Option<String>,
    /// Whether the web UI opens a browser automatically.
    pub auto_open_browser: Option<bool>,
    /// Whether empty board columns are hidden.
    pub hide_empty_columns: Option<bool>,
    /// Default web UI port.
    pub default_port: Option<ConfigNumber>,
    /// Browser hostname used by the local web UI.
    pub browser_hostname: Option<String>,
    /// Whether Git remote operations are enabled.
    pub remote_operations: Option<bool>,
    /// Whether task mutations auto-commit.
    pub auto_commit: Option<bool>,
    /// Whether the project works without Git integration.
    pub filesystem_only: Option<bool>,
    /// Number of digits used when zero-padding task IDs.
    pub zero_padded_ids: Option<ConfigNumber>,
    /// Whether Git hooks are bypassed on commits.
    pub bypass_git_hooks: Option<bool>,
    /// Whether active branches are checked for task state.
    pub check_active_branches: Option<bool>,
    /// Number of days a branch remains active.
    pub active_branch_days: Option<ConfigNumber>,
    /// Hook command run on status changes.
    pub on_status_change: Option<String>,
    /// Task ID prefix.
    pub task_prefix: Option<String>,
    /// Project-relative backlog directory stored in root configuration.
    pub backlog_directory: Option<String>,
}

/// Parsed configuration plus the set of canonical keys present in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDocument {
    /// Parsed configuration with load-time defaults applied.
    pub config: BacklogConfig,
    /// Canonical keys present in the source file (aliases normalized).
    pub present_keys: BTreeSet<String>,
}
