//! Shared constructors for the format errors the parser reports,
//! so every invalid-list and invalid-YAML failure is built with the
//! same path/key/detail shape.

use std::path::Path;

use super::ConfigError;

pub(super) fn invalid_list(path: &Path, key: &str, detail: &str) -> ConfigError {
    ConfigError::InvalidList {
        path: path.display().to_string(),
        key: key.to_string(),
        detail: detail.to_string(),
    }
}

pub(super) fn invalid_yaml(path: &Path, key: &str, detail: &str) -> ConfigError {
    ConfigError::InvalidYaml {
        path: path.display().to_string(),
        key: key.to_string(),
        detail: detail.to_string(),
    }
}
