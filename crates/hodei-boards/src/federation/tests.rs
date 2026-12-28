use hodei_boards_core::{index_decision, IndexDecision};

use super::wire::revision_json;
use super::*;

#[test]
fn revision_json_roundtrips_git_and_provider_kinds() {
    let git = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("git");
    let provider = SourceRevision::provider_generation("jira", "gen-7").expect("provider");
    assert_eq!(
        parse_revision_json(&revision_json(&git)).expect("parse git"),
        git
    );
    assert_eq!(
        parse_revision_json(&revision_json(&provider)).expect("parse provider"),
        provider
    );
}

#[test]
fn unknown_index_entries_are_invalidated() {
    assert!(matches!(
        index_decision(
            None,
            &SourceRevision::git_sha("0123456789abcdef", "HEAD").unwrap(),
            None
        ),
        IndexDecision::Invalidated
    ));
}
