//! Typed label-edit intent (HDB-179): resolves the `--label`,
//! `--add-label`, `--remove-label` and `--clear-labels` flags into
//! omission, empty replacement, clear or adjustment, keeping the
//! committed conflict diagnostics.

use crate::cli::split_cli_list;

/// Committed diagnostic for combining `--clear-labels` with another label flag.
const LABEL_CLEAR_CONFLICT: &str = "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set.";

/// Committed diagnostic for combining `--label` with `--add-label` or `--remove-label`.
const LABEL_REPLACE_CONFLICT: &str = "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label.";

/// Typed intent of a label edit, resolved from the `--label`, `--add-label`,
/// `--remove-label` and `--clear-labels` flags before any file is touched.
///
/// The replacement patch fields of `EditTaskInput` already express every
/// variant (`Some(vec![])` is an explicit empty set, `None` with empty
/// add/remove lists leaves labels untouched), so the intent only has to
/// keep omission, empty replacement, clear, add and remove apart at the
/// CLI boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LabelEditIntent {
    /// No label flag was given: keep the current labels.
    Unchanged,
    /// `--label` was given: replace the whole set. An empty flag value
    /// resolves to an explicit empty replacement, never to `Unchanged`.
    Replace(Vec<String>),
    /// `--clear-labels` was given: remove every label.
    Clear,
    /// Only `--add-label` and/or `--remove-label` were given.
    Adjust {
        /// Labels to add, in flag order.
        add: Vec<String>,
        /// Labels to remove, in flag order.
        remove: Vec<String>,
    },
}

impl LabelEditIntent {
    /// Maps the intent onto the `(labels, add_labels, remove_labels)` patch
    /// triple consumed by `EditTaskInput`.
    pub(crate) fn patch_parts(self) -> (Option<Vec<String>>, Vec<String>, Vec<String>) {
        match self {
            LabelEditIntent::Unchanged => (None, Vec::new(), Vec::new()),
            LabelEditIntent::Replace(values) => (Some(values), Vec::new(), Vec::new()),
            LabelEditIntent::Clear => (Some(Vec::new()), Vec::new(), Vec::new()),
            LabelEditIntent::Adjust { add, remove } => (None, add, remove),
        }
    }
}

/// Resolves the label flags collected during argument parsing into a typed
/// intent without touching the filesystem or a Git repository.
///
/// Presence decides conflicts, exactly as the committed diagnostics require:
/// any `--label` occurrence conflicts with `--clear-labels`, `--add-label`
/// or `--remove-label`, and `--clear-labels` conflicts with every other
/// label flag, regardless of flag order or of whether the values split to
/// empty lists. Incompatible combinations return the committed diagnostic
/// string; valid combinations return the intent.
pub(crate) fn resolve_label_edit_intent(
    label_seen: bool,
    label_values: &[String],
    add_label_values: &[String],
    remove_label_values: &[String],
    clear_labels: bool,
) -> Result<LabelEditIntent, &'static str> {
    if clear_labels
        && (label_seen || !add_label_values.is_empty() || !remove_label_values.is_empty())
    {
        return Err(LABEL_CLEAR_CONFLICT);
    }
    if label_seen && (!add_label_values.is_empty() || !remove_label_values.is_empty()) {
        return Err(LABEL_REPLACE_CONFLICT);
    }
    if label_seen {
        return Ok(LabelEditIntent::Replace(split_cli_list(label_values)));
    }
    if clear_labels {
        return Ok(LabelEditIntent::Clear);
    }
    if !add_label_values.is_empty() || !remove_label_values.is_empty() {
        return Ok(LabelEditIntent::Adjust {
            add: split_cli_list(add_label_values),
            remove: split_cli_list(remove_label_values),
        });
    }
    Ok(LabelEditIntent::Unchanged)
}

#[cfg(test)]
mod label_intent_tests {
    use super::{
        resolve_label_edit_intent, LabelEditIntent, LABEL_CLEAR_CONFLICT, LABEL_REPLACE_CONFLICT,
    };

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn resolve(
        label: &[&str],
        add: &[&str],
        remove: &[&str],
        clear: bool,
    ) -> Result<LabelEditIntent, &'static str> {
        resolve_label_edit_intent(
            !label.is_empty(),
            &owned(label),
            &owned(add),
            &owned(remove),
            clear,
        )
    }

    #[test]
    fn omission_is_unchanged_with_empty_patch() {
        let intent = resolve(&[], &[], &[], false).expect("omission resolves");
        assert_eq!(intent, LabelEditIntent::Unchanged);
        assert_eq!(intent.patch_parts(), (None, Vec::new(), Vec::new()));
    }

    #[test]
    fn empty_replacement_is_not_omission() {
        for value in ["", ",", " "] {
            let intent = resolve(&[value], &[], &[], false).expect("empty label resolves");
            assert_eq!(intent, LabelEditIntent::Replace(Vec::new()));
            assert_ne!(intent.clone(), LabelEditIntent::Unchanged);
            assert_eq!(
                intent.patch_parts(),
                (Some(Vec::new()), Vec::new(), Vec::new())
            );
        }
    }

    #[test]
    fn replacement_splits_and_accumulates_repeated_flags() {
        assert_eq!(
            resolve(&["gamma,delta"], &[], &[], false),
            Ok(LabelEditIntent::Replace(owned(&["gamma", "delta"])))
        );
        assert_eq!(
            resolve(&["gamma", "delta"], &[], &[], false),
            Ok(LabelEditIntent::Replace(owned(&["gamma", "delta"])))
        );
    }

    #[test]
    fn clear_is_an_explicit_empty_replacement() {
        let intent = resolve(&[], &[], &[], true).expect("clear resolves");
        assert_eq!(intent, LabelEditIntent::Clear);
        assert_ne!(intent.clone(), LabelEditIntent::Unchanged);
        assert_eq!(
            intent.patch_parts(),
            (Some(Vec::new()), Vec::new(), Vec::new())
        );
    }

    #[test]
    fn add_remove_and_combined_adjustments_keep_flag_order() {
        assert_eq!(
            resolve(&[], &["gamma"], &[], false),
            Ok(LabelEditIntent::Adjust {
                add: owned(&["gamma"]),
                remove: Vec::new(),
            })
        );
        assert_eq!(
            resolve(&[], &[], &["alpha"], false),
            Ok(LabelEditIntent::Adjust {
                add: Vec::new(),
                remove: owned(&["alpha"]),
            })
        );
        assert_eq!(
            resolve(&[], &["gamma,delta"], &["alpha"], false),
            Ok(LabelEditIntent::Adjust {
                add: owned(&["gamma", "delta"]),
                remove: owned(&["alpha"]),
            })
        );
        assert_eq!(
            resolve(&[], &[""], &[], false),
            Ok(LabelEditIntent::Adjust {
                add: Vec::new(),
                remove: Vec::new(),
            })
        );
    }

    #[test]
    fn incompatible_combinations_keep_committed_diagnostics() {
        assert_eq!(
            LABEL_CLEAR_CONFLICT,
            "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set."
        );
        assert_eq!(
            LABEL_REPLACE_CONFLICT,
            "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label."
        );
        for result in [
            resolve(&["a"], &[], &[], true),
            resolve(&[""], &[], &[], true),
            resolve(&[], &["x"], &[], true),
            resolve(&[], &[], &["x"], true),
            resolve(&[], &[""], &[], true),
            resolve(&["a"], &["b"], &[], true),
        ] {
            assert_eq!(result, Err(LABEL_CLEAR_CONFLICT));
        }
        for result in [
            resolve(&["a"], &["b"], &[], false),
            resolve(&["a"], &[], &["b"], false),
            resolve(&[""], &["b"], &[], false),
            resolve(&["a"], &[""], &[], false),
            resolve(&[""], &[], &[""], false),
        ] {
            assert_eq!(result, Err(LABEL_REPLACE_CONFLICT));
        }
    }
}
