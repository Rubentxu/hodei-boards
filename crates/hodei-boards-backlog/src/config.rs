//! Backlog.md configuration file parsing, preservation and serialization.
//!
//! The configuration format is a YAML mapping owned partly by Backlog.md
//! (known keys) and partly by the user (comments, custom keys). Serialization
//! updates only owned keys in place so comments, custom keys and ordering are
//! preserved across read-modify-write cycles, matching the pinned oracle's
//! observable behaviour.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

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

fn canonical_key(key: &str) -> String {
    match key {
        "filesystemOnly" => "filesystem_only".to_string(),
        "on_status_change" => "onStatusChange".to_string(),
        "backlogDirectory" => "backlog_directory".to_string(),
        other => other.to_string(),
    }
}

fn decode_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

/// Splits a YAML scalar/flow value from a trailing inline comment.
fn split_inline_comment(raw: &str) -> (String, Option<String>) {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut prev_ws = true;
    for (index, ch) in raw.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            prev_ws = false;
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                prev_ws = false;
            }
            '#' if prev_ws => {
                let value = raw[..index].trim_end().to_string();
                let comment = raw[index..].trim_end().to_string();
                return (value, Some(comment));
            }
            _ => {
                prev_ws = ch.is_whitespace();
            }
        }
    }
    (raw.trim_end().to_string(), None)
}

fn decode_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if first == b'\'' && last == b'\'' {
            return trimmed[1..trimmed.len() - 1].replace("''", "'");
        }
        if first == b'"' && last == b'"' {
            if let Ok(value) = serde_json::from_str::<String>(trimmed) {
                return value;
            }
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn parse_flow_list(body: &str) -> Result<Vec<String>, &'static str> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in body.chars() {
        if let Some(active) = quote {
            current.push(ch);
            if active == '"' && escaped {
                escaped = false;
                continue;
            }
            if active == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                let item = decode_scalar(&current);
                if !item.is_empty() || !current.trim().is_empty() {
                    items.push(item);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if quote.is_some() {
        return Err("YAML Parse error: Unexpected EOF");
    }
    let item = decode_scalar(&current);
    if !item.is_empty() || !current.trim().is_empty() {
        items.push(item);
    }
    Ok(items)
}

fn invalid_list(path: &Path, key: &str, detail: &str) -> ConfigError {
    ConfigError::InvalidList {
        path: path.display().to_string(),
        key: key.to_string(),
        detail: detail.to_string(),
    }
}

fn invalid_yaml(path: &Path, key: &str, detail: &str) -> ConfigError {
    ConfigError::InvalidYaml {
        path: path.display().to_string(),
        key: key.to_string(),
        detail: detail.to_string(),
    }
}

fn is_list_key(key: &str) -> bool {
    matches!(
        key,
        "statuses"
            | "decision_statuses"
            | "labels"
            | "types"
            | "priorities"
            | "projects"
            | "default_assignee"
            | "definition_of_done"
    )
}

/// Parses a configuration file into a typed configuration.
///
/// List-valued keys are validated strictly: a scalar where a list is expected
/// returns ConfigError::InvalidList rather than silently falling back to a
/// default. Unknown keys and comments are accepted and ignored by the parser;
/// serialization keeps them in place.
pub fn parse_config(content: &str, path: &Path) -> Result<ConfigDocument, ConfigError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let lines: Vec<&str> = content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut config = BacklogConfig {
        statuses: DEFAULT_STATUSES.iter().map(|s| (*s).to_string()).collect(),
        labels: Vec::new(),
        date_format: "yyyy-mm-dd".to_string(),
        ..BacklogConfig::default()
    };
    let mut present = BTreeSet::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent > 0 {
            index += 1;
            continue;
        }
        let Some(colon) = line.find(':') else {
            index += 1;
            continue;
        };
        let raw_key = line[..colon].trim();
        let key = canonical_key(&decode_key(raw_key));
        let raw_rest = line[colon + 1..].trim_start();
        let (value_part, _comment) = split_inline_comment(raw_rest);
        if is_list_key(&key) {
            let value_trimmed = value_part.trim();
            let parsed_list;
            if value_trimmed.starts_with('[') {
                let mut combined = value_trimmed.to_string();
                let mut closed = value_trimmed.ends_with(']');
                let mut lookahead = index + 1;
                while !closed && lookahead < lines.len() {
                    let next_line = lines[lookahead];
                    let next_indent = next_line.len() - next_line.trim_start().len();
                    let (segment, _) = split_inline_comment(next_line.trim());
                    let segment_trimmed = segment.trim();
                    let is_blank_or_comment = segment_trimmed.is_empty();
                    if next_indent == 0 && !is_blank_or_comment && !segment_trimmed.starts_with(']')
                    {
                        break;
                    }
                    combined.push_str(segment_trimmed);
                    if segment_trimmed.ends_with(']') {
                        closed = true;
                        index = lookahead;
                        break;
                    }
                    lookahead += 1;
                }
                if !closed {
                    return Err(invalid_yaml(
                        path,
                        &key,
                        "YAML Parse error: Unexpected token",
                    ));
                }
                let open = combined.find('[').unwrap_or(0);
                let close = combined.rfind(']').unwrap_or(combined.len());
                if close <= open {
                    return Err(invalid_yaml(
                        path,
                        &key,
                        "YAML Parse error: Unexpected token",
                    ));
                }
                parsed_list = parse_flow_list(&combined[open + 1..close])
                    .map_err(|detail| invalid_yaml(path, &key, detail))?;
            } else if !value_trimmed.is_empty() {
                let detail = if value_trimmed.starts_with('{') {
                    "expected a list, got a mapping"
                } else {
                    "expected a list, got a scalar"
                };
                return Err(invalid_list(path, &key, detail));
            } else {
                let mut items = Vec::new();
                let mut lookahead = index + 1;
                while lookahead < lines.len() {
                    let candidate = lines[lookahead];
                    let candidate_trimmed = candidate.trim();
                    if candidate_trimmed.is_empty() || candidate_trimmed.starts_with('#') {
                        lookahead += 1;
                        continue;
                    }
                    let candidate_indent = candidate.len() - candidate.trim_start().len();
                    if candidate_indent == 0 {
                        break;
                    }
                    if let Some(item) = candidate_trimmed.strip_prefix('-') {
                        let (item_value, _) = split_inline_comment(item);
                        items.push(decode_scalar(&item_value));
                        index = lookahead;
                        lookahead += 1;
                    } else {
                        break;
                    }
                }
                parsed_list = items;
            }
            present.insert(key.clone());
            match key.as_str() {
                "statuses" => {
                    if !parsed_list.is_empty() || value_trimmed == "[]" {
                        config.statuses = parsed_list;
                    }
                }
                "decision_statuses" => config.decision_statuses = Some(parsed_list),
                "labels" => config.labels = parsed_list,
                "types" => config.task_types = Some(parsed_list),
                "priorities" => config.priorities = Some(parsed_list),
                "projects" => config.projects = Some(parsed_list),
                "default_assignee" => config.default_assignee = Some(parsed_list),
                "definition_of_done" => config.definition_of_done = Some(parsed_list),
                _ => {}
            }
            index += 1;
            continue;
        }
        let scalar = decode_scalar(&value_part);
        present.insert(key.clone());
        match key.as_str() {
            "project_name" => config.project_name = scalar.clone(),
            "default_reporter" => config.default_reporter = Some(scalar.clone()),
            "default_status" => config.default_status = Some(scalar.clone()),
            "date_format" => config.date_format = scalar.clone(),
            "max_column_width" => {
                config.max_column_width = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "default_editor" => config.default_editor = Some(scalar.clone()),
            "auto_open_browser" => {
                config.auto_open_browser = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "hide_empty_columns" => {
                config.hide_empty_columns = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "default_port" => {
                config.default_port = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "remote_operations" => {
                config.remote_operations = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "auto_commit" => config.auto_commit = Some(scalar.eq_ignore_ascii_case("true")),
            "filesystem_only" => config.filesystem_only = Some(scalar.eq_ignore_ascii_case("true")),
            "zero_padded_ids" => {
                config.zero_padded_ids = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "bypass_git_hooks" => {
                config.bypass_git_hooks = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "check_active_branches" => {
                config.check_active_branches = Some(scalar.eq_ignore_ascii_case("true"))
            }
            "active_branch_days" => {
                config.active_branch_days = Some(ConfigNumber::parse_decimal_prefix(&scalar));
            }
            "onStatusChange" => config.on_status_change = Some(scalar.clone()),
            "task_prefix" => config.task_prefix = Some(scalar.clone()),
            "backlog_directory" => config.backlog_directory = Some(scalar.clone()),
            _ => {}
        }
        if key == "browser_hostname" {
            let hostname =
                crate::browser_host::normalize_browser_hostname(&scalar).map_err(|()| {
                    ConfigError::InvalidBrowserHostname {
                        path: path.display().to_string(),
                    }
                })?;
            config.browser_hostname = Some(hostname);
        }
        index += 1;
    }
    Ok(ConfigDocument {
        config,
        present_keys: present,
    })
}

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

#[derive(PartialEq)]
enum SerValue {
    Str(String),
    Single(String),
    Bool(bool),
    Int(i64),
    Nan,
    List(Vec<String>),
}

fn double_quoted(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{}\"", value.replace('"', "\\\"")))
}

fn format_ser_value(value: &SerValue) -> String {
    match value {
        SerValue::Str(text) => double_quoted(text),
        SerValue::Single(text) => format!("'{}'", text.replace('\'', "''")),
        SerValue::Bool(flag) => flag.to_string(),
        SerValue::Int(number) => number.to_string(),
        SerValue::Nan => ".nan".to_string(),
        SerValue::List(items) => {
            let rendered: Vec<String> = items.iter().map(|item| double_quoted(item)).collect();
            format!("[{}]", rendered.join(", "))
        }
    }
}

fn owned_entries(
    config: &BacklogConfig,
    is_root_config: bool,
) -> Vec<(&'static str, Option<SerValue>)> {
    fn non_empty(value: &Option<String>) -> Option<String> {
        value.clone().filter(|text| !text.is_empty())
    }
    vec![
        (
            "project_name",
            Some(SerValue::Str(config.project_name.clone())),
        ),
        (
            "default_assignee",
            config
                .default_assignee
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "default_reporter",
            non_empty(&config.default_reporter).map(SerValue::Str),
        ),
        (
            "default_status",
            non_empty(&config.default_status).map(SerValue::Str),
        ),
        ("statuses", Some(SerValue::List(config.statuses.clone()))),
        (
            "decision_statuses",
            config
                .decision_statuses
                .as_ref()
                .map(|items| SerValue::List(items.clone())),
        ),
        ("labels", Some(SerValue::List(config.labels.clone()))),
        ("milestones", None),
        (
            "types",
            config
                .task_types
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "priorities",
            config
                .priorities
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "projects",
            config
                .projects
                .as_ref()
                .filter(|items| !items.is_empty())
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "definition_of_done",
            config
                .definition_of_done
                .as_ref()
                .map(|items| SerValue::List(items.clone())),
        ),
        (
            "date_format",
            Some(SerValue::Str(config.date_format.clone())),
        ),
        (
            "max_column_width",
            match config.max_column_width {
                Some(ConfigNumber::Int(width)) if width != 0 => Some(SerValue::Int(width)),
                _ => None,
            },
        ),
        (
            "default_editor",
            non_empty(&config.default_editor).map(SerValue::Single),
        ),
        (
            "auto_open_browser",
            config.auto_open_browser.map(SerValue::Bool),
        ),
        (
            "hide_empty_columns",
            config.hide_empty_columns.map(SerValue::Bool),
        ),
        (
            "default_port",
            match config.default_port {
                Some(ConfigNumber::Int(port)) if port != 0 => Some(SerValue::Int(port)),
                _ => None,
            },
        ),
        (
            "browser_hostname",
            non_empty(&config.browser_hostname).map(SerValue::Str),
        ),
        (
            "remote_operations",
            config.remote_operations.map(SerValue::Bool),
        ),
        ("auto_commit", config.auto_commit.map(SerValue::Bool)),
        (
            "filesystem_only",
            config.filesystem_only.map(SerValue::Bool),
        ),
        (
            "zero_padded_ids",
            config.zero_padded_ids.map(|digits| match digits {
                ConfigNumber::Int(value) => SerValue::Int(value),
                ConfigNumber::NotANumber => SerValue::Nan,
            }),
        ),
        (
            "bypass_git_hooks",
            config.bypass_git_hooks.map(SerValue::Bool),
        ),
        (
            "check_active_branches",
            config.check_active_branches.map(SerValue::Bool),
        ),
        (
            "active_branch_days",
            config.active_branch_days.map(|days| match days {
                ConfigNumber::Int(value) => SerValue::Int(value),
                ConfigNumber::NotANumber => SerValue::Nan,
            }),
        ),
        (
            "onStatusChange",
            non_empty(&config.on_status_change).map(SerValue::Str),
        ),
        (
            "task_prefix",
            non_empty(&config.task_prefix).map(SerValue::Str),
        ),
        (
            "backlog_directory",
            if is_root_config {
                non_empty(&config.backlog_directory).map(SerValue::Str)
            } else {
                None
            },
        ),
    ]
}

fn root_key_of(line: &str) -> Option<String> {
    if line.starts_with(' ') || line.starts_with('\t') {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let colon = line.find(':')?;
    Some(canonical_key(&decode_key(&line[..colon])))
}

fn serialize_line(key: &str, value: &SerValue, original_line: Option<&str>) -> String {
    let indent = original_line
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .unwrap_or("");
    let comment = original_line.and_then(|line| {
        let colon = line.find(':')?;
        let rest = line[colon + 1..].trim_start();
        split_inline_comment(rest).1
    });
    let mut rendered = format!("{indent}{key}: {}", format_ser_value(value));
    if let Some(comment) = comment {
        rendered.push(' ');
        rendered.push_str(&comment);
    }
    rendered
}

/// Serializes a configuration while preserving unknown keys and comments.
///
/// Owned keys are updated in place or appended in Backlog.md's canonical
/// order. Owned keys with no configured value are removed. Unknown keys,
/// comments, blank lines and ordering are left untouched.
#[must_use]
pub fn serialize_config(
    config: &BacklogConfig,
    original: Option<&str>,
    is_root_config: bool,
) -> String {
    let raw_original = original.unwrap_or("");
    let original = raw_original
        .strip_prefix('\u{feff}')
        .unwrap_or(raw_original);
    let mut lines: Vec<String> = if original.is_empty() {
        Vec::new()
    } else {
        original
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
            .collect()
    };
    while matches!(lines.last(), Some(last) if last.is_empty()) {
        lines.pop();
    }

    // Trailing comment lines are document-level comments in the oracle's YAML
    // document. New owned keys are appended to the mapping before they print.
    let mut trailing_start = lines.len();
    while trailing_start > 0 {
        let candidate = lines[trailing_start - 1].trim();
        if candidate.is_empty() || candidate.starts_with('#') {
            trailing_start -= 1;
        } else {
            break;
        }
    }
    let trailing_comments: Vec<String> = lines[trailing_start..]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .cloned()
        .collect();
    lines.truncate(trailing_start);
    while matches!(lines.last(), Some(last) if last.is_empty()) {
        lines.pop();
    }

    // Normalize legacy key aliases in place before owned-key updates.
    for line in &mut lines {
        let Some(colon) = line.find(':') else {
            continue;
        };
        if line[..colon].trim_start().starts_with(' ') {
            continue;
        }
        let raw_key = line[..colon].trim().to_string();
        let normalized = canonical_key(&decode_key(&raw_key));
        if normalized != raw_key.trim() {
            let rest = &line[colon..];
            let indent_len = line.len() - line.trim_start().len();
            let indent = line[..indent_len].to_string();
            *line = format!("{indent}{normalized}{rest}");
        }
    }

    let previous_entries = parse_config(original, std::path::Path::new(""))
        .ok()
        .map(|document| owned_entries(&document.config, is_root_config));
    let entries = owned_entries(config, is_root_config);
    for (key, value) in entries {
        let positions: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| root_key_of(line).as_deref() == Some(key))
            .map(|(position, _)| position)
            .collect();
        match value {
            Some(value) => {
                if let Some(&position) = positions.last() {
                    let unchanged = previous_entries.as_ref().is_some_and(|previous| {
                        previous
                            .iter()
                            .find(|(previous_key, _)| *previous_key == key)
                            .is_some_and(|(_, previous_value)| {
                                previous_value.as_ref() == Some(&value)
                            })
                    });
                    if unchanged {
                        continue;
                    }
                    let existing = lines[position].clone();
                    let raw_value = existing
                        .find(':')
                        .map(|colon| existing[colon + 1..].trim_start().to_string())
                        .unwrap_or_default();
                    let flow_open =
                        raw_value.starts_with('[') && !raw_value.trim_end().ends_with(']');
                    lines[position] = serialize_line(key, &value, Some(&existing));
                    let cursor = position + 1;
                    if flow_open {
                        while cursor < lines.len() {
                            let removed = lines.remove(cursor);
                            if removed.trim_end().ends_with(']') {
                                break;
                            }
                        }
                    } else {
                        while cursor < lines.len() {
                            let candidate = &lines[cursor];
                            if candidate.starts_with(' ') || candidate.starts_with('\t') {
                                lines.remove(cursor);
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    lines.push(format!("{key}: {}", format_ser_value(&value)));
                }
            }
            None => {
                if positions.is_empty() {
                    continue;
                }
                let first_position = positions[0];
                for &position in positions.iter().rev() {
                    lines.remove(position);
                }
                // Remove block-list continuation lines that belonged to a removed key.
                let cursor = first_position;
                while cursor < lines.len() {
                    let candidate = &lines[cursor];
                    if candidate.trim().is_empty() {
                        break;
                    }
                    if candidate.starts_with(' ') || candidate.starts_with('\t') {
                        lines.remove(cursor);
                    } else {
                        break;
                    }
                }
            }
        }
    }

    let mut output = lines.join("\n");
    if !trailing_comments.is_empty() {
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&trailing_comments.join("\n"));
    }
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

/// Returns configured priority options as (label, normalized value) pairs,
/// falling back to the default High/Medium/Low set when none are configured.
#[must_use]
pub fn priority_options(config: &BacklogConfig) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = Vec::new();
    if let Some(configured) = &config.priorities {
        for entry in configured {
            let label = entry.split_whitespace().collect::<Vec<_>>().join(" ");
            let value = label.to_lowercase();
            if !value.is_empty() && !options.iter().any(|(_, existing)| *existing == value) {
                options.push((label, value));
            }
        }
    }
    if options.is_empty() {
        DEFAULT_PRIORITIES
            .iter()
            .map(|(label, value)| ((*label).to_string(), (*value).to_string()))
            .collect()
    } else {
        options
    }
}

/// Returns configured task types, falling back to the default types.
#[must_use]
pub fn task_type_values(config: &BacklogConfig) -> Vec<String> {
    if let Some(configured) = &config.task_types {
        let mut values: Vec<String> = Vec::new();
        for entry in configured {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.to_lowercase();
            if !values
                .iter()
                .any(|existing: &String| existing.to_lowercase() == normalized)
            {
                values.push(trimmed.to_string());
            }
        }
        if !values.is_empty() {
            return values;
        }
    }
    DEFAULT_TASK_TYPES
        .iter()
        .map(|entry| (*entry).to_string())
        .collect()
}

/// Returns configured decision statuses, falling back to the default set.
#[must_use]
pub fn decision_status_values(config: &BacklogConfig) -> Vec<String> {
    match &config.decision_statuses {
        Some(values) if !values.is_empty() => values.clone(),
        _ => DEFAULT_DECISION_STATUSES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect(),
    }
}

/// Returns configured projects (empty when none are configured).
///
/// Values are trimmed, blank entries are dropped, and duplicates are removed
/// case-insensitively, keeping the first entry's original case. Every surface
/// that exposes configured projects (MCP schemas, config reads and project
/// validation messages) consumes this normalized list.
#[must_use]
pub fn project_values(config: &BacklogConfig) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in config.projects.clone().unwrap_or_default() {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.to_lowercase();
        if seen.contains(&normalized) {
            continue;
        }
        seen.push(normalized);
        values.push(trimmed.to_string());
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_rejects_scalar_list() {
        let doc = parse_config(
            "project_name: \"P\"\nstatuses: [\"To Do\", \"Done\"]\n",
            Path::new("/x/config.yml"),
        )
        .expect("parse");
        assert_eq!(doc.config.project_name, "P");
        assert_eq!(doc.config.statuses, vec!["To Do", "Done"]);
        assert_eq!(doc.config.date_format, "yyyy-mm-dd");
        let error = parse_config("statuses: nope\n", Path::new("/x/config.yml")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Backlog could not start because /x/config.yml has an invalid value for \"statuses\": expected a list, got a scalar. Edit that key so its value is a list, then run the command again."
        );
    }

    #[test]
    fn project_values_trim_dedup_case_insensitively_and_drop_blanks() {
        let mut config = parse_config(
            "project_name: \"P\"\nprojects: [\"Core\", \"core\", \" WEB \", \"\", \"  \"]\n",
            Path::new("/x/config.yml"),
        )
        .expect("parse")
        .config;
        assert_eq!(project_values(&config), vec!["Core", "WEB"]);
        config.projects = Some(vec![" ".to_string(), String::new()]);
        assert!(project_values(&config).is_empty());
        config.projects = None;
        assert!(project_values(&config).is_empty());
    }

    #[test]
    fn roundtrip_preserves_comments_custom_keys_and_aliases() {
        let original = "# top\nproject_name: \"P\" # inline\ncustom_key: keep\non_status_change: \"echo hi\"\nfilesystemOnly: false\nauto_commit: false\n";
        let parsed = parse_config(original, Path::new("/x/config.yml")).expect("parse");
        let mut config = parsed.config;
        config.auto_commit = Some(true);
        let written = serialize_config(&config, Some(original), false);
        assert!(written.contains("# top\n"));
        assert!(written.contains("project_name: \"P\" # inline\n"));
        assert!(written.contains("custom_key: keep\n"));
        assert!(written.contains("onStatusChange: \"echo hi\"\n"));
        assert!(written.contains("filesystem_only: false\n"));
        assert!(written.contains("auto_commit: true\n"));
        let reparsed = parse_config(&written, Path::new("/x/config.yml")).expect("reparse");
        assert_eq!(reparsed.config.auto_commit, Some(true));
    }

    #[test]
    fn migration_fills_missing_oracle_defaults() {
        let parsed = parse_config(
            "project_name: \"P\"\nstatuses: [\"To Do\", \"Done\"]\n",
            Path::new("/x/config.yml"),
        )
        .expect("parse");
        assert!(parsed.config.requires_schema_migration());
        let migrated = parsed.config.migrate();
        assert_eq!(migrated.max_column_width, Some(ConfigNumber::Int(80)));
        assert_eq!(migrated.default_port, Some(ConfigNumber::Int(6420)));
        assert_eq!(migrated.remote_operations, Some(true));
        assert_eq!(migrated.auto_commit, Some(false));
    }

    #[test]
    fn validates_browser_hostname_like_oracle() {
        for (value, expected) in [
            ("::1", "::1"),
            ("[::1]", "::1"),
            ("localhost", "localhost"),
            ("LOCALHOST", "localhost"),
            ("127.0.0.1 ", "127.0.0.1"),
            ("fe80::1", "fe80::1"),
            ("a.b.", "a.b."),
        ] {
            let doc = parse_config(
                &format!("project_name: \"P\"\nbrowser_hostname: \"{value}\"\n"),
                Path::new("/x/config.yml"),
            )
            .unwrap_or_else(|error| panic!("{value}: {error}"));
            assert_eq!(
                doc.config.browser_hostname.as_deref(),
                Some(expected),
                "{value}"
            );
        }
        for value in [
            "",
            " ",
            "-5",
            "[]",
            "{}",
            "999.999.999.999",
            "a_b",
            "my_host",
            "a..b",
            "256.1.1.1",
            "1.2.3.4.5",
        ] {
            let error = parse_config(
                &format!("project_name: \"P\"\nbrowser_hostname: \"{value}\"\n"),
                Path::new("/x/config.yml"),
            )
            .expect_err(value);
            assert_eq!(
                error.to_string(),
                "Backlog could not start because /x/config.yml has an invalid value for \"browser_hostname\": Invalid browser hostname: use a hostname or IP address without a protocol, port, or path.. Use a quoted hostname or IP address without a protocol, port, or path.",
                "{value}"
            );
        }
    }

    #[test]
    fn rejects_unclosed_flow_list_and_accepts_multiline_flow() {
        let error = parse_config(
            "labels: [unclosed\nstatuses: [\"To Do\", \"Done\"]\n",
            Path::new("/x/config.yml"),
        )
        .expect_err("unclosed");
        assert_eq!(
            error.to_string(),
            "Backlog could not start because /x/config.yml has an invalid value for \"labels\": YAML Parse error: Unexpected token. Edit that key so its value is valid YAML, then run the command again."
        );
        let multiline = parse_config(
            "labels: [\n  \"one\",\n  \"two\"\n]\nstatuses: [\"To Do\", \"Done\"]\n",
            Path::new("/x/config.yml"),
        )
        .expect("multiline");
        assert_eq!(multiline.config.labels, vec!["one", "two"]);
        let error = parse_config("labels: [\"one]\n", Path::new("/x/config.yml"))
            .expect_err("unterminated quote");
        assert!(error
            .to_string()
            .contains("YAML Parse error: Unexpected EOF."));
    }

    #[test]
    fn preserves_oracle_numeric_parsing_and_serialization() {
        let doc = parse_config(
            "project_name: \"P\"\nmax_column_width: -5\ndefault_port: abc\nzero_padded_ids: abc\nactive_branch_days: -5\nauto_open_browser: true\nremote_operations: false\nauto_commit: false\n",
            Path::new("/x/config.yml"),
        )
        .expect("parse");
        assert_eq!(doc.config.max_column_width, Some(ConfigNumber::Int(-5)));
        assert_eq!(doc.config.default_port, Some(ConfigNumber::NotANumber));
        assert_eq!(doc.config.zero_padded_ids, Some(ConfigNumber::NotANumber));
        assert_eq!(doc.config.active_branch_days, Some(ConfigNumber::Int(-5)));
        assert!(!doc.config.requires_schema_migration());
        let written = serialize_config(&doc.config, None, false);
        assert!(written.contains("max_column_width: -5\n"));
        assert!(!written.contains("default_port:"));
        assert!(written.contains("zero_padded_ids: .nan\n"));
        assert!(written.contains("active_branch_days: -5\n"));
        let zero = parse_config(
            "max_column_width: 0\ndefault_port: 0\n",
            Path::new("/x/config.yml"),
        )
        .expect("zero");
        let written = serialize_config(&zero.config, None, false);
        assert!(!written.contains("max_column_width:"));
        assert!(!written.contains("default_port:"));
    }
}
