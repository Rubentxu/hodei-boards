//! Wire JSON shapes and parsing for federation results.

use hodei_boards_core::{
    CoverageStatus, NavigationEntry, SourceFreshness, SourceRevision, SyncStatusView,
};

use super::{
    FederatedItem, FederatedMutation, FederatedProvider, FederatedQueryResult, FederationError,
    FetchReport, SyncFetchAdvance,
};

pub(super) fn fetch_report_json(report: &FetchReport) -> serde_json::Value {
    serde_json::json!({
        "sourceHrn": report.source_hrn.canonical(),
        "refName": report.ref_name,
        "alreadyUpToDate": report.already_up_to_date,
        "applied": report.applied,
        "tombstonesApplied": report.tombstones_applied,
        "duplicatesSkipped": report.duplicates_skipped,
        "cursorBefore": report.cursor_before,
        "cursorAfter": report.cursor_after,
        "revision": report.revision.as_ref().map(revision_json),
        "coverage": report.coverage.as_str(),
        "needsRebuild": report.needs_rebuild,
    })
}

pub(super) fn sync_fetch_advance_json(advance: &SyncFetchAdvance) -> serde_json::Value {
    serde_json::json!({
        "mode": advance.mode.as_str(),
        "networkOpened": advance.network_opened,
        "dryRun": advance.dry_run,
        "provisional": advance.provisional,
        "skippedReason": advance.skipped_reason,
        "stagedCount": advance.staged.len(),
        "report": advance.report.as_ref().map(fetch_report_json),
    })
}

pub(super) fn sync_status_json(view: &SyncStatusView) -> serde_json::Value {
    serde_json::json!({
        "account": view.key().account(),
        "sourceHrn": view.key().source_key(),
        "refName": view.key().ref_name(),
        "baseLabel": view.base_label(),
        "remoteObserved": view.remote_observed().map(revision_json),
        "cursorSequence": view.cursor_sequence(),
        "observedAt": view.observed_at_unix(),
        "ageSeconds": view.age_seconds(),
        "stale": view.stale(),
        "pendingLocal": view.pending_local(),
        "stagedUpserts": view.staged_upserts(),
        "stagedTombstones": view.staged_tombstones(),
        "coverage": view.coverage().as_str(),
        "state": view.state().as_str(),
    })
}

pub(super) fn revision_json(revision: &SourceRevision) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("kind".to_string(), revision.kind().as_str().into());
    map.insert("value".to_string(), revision.value().into());
    if let Some(provider) = revision.provider() {
        map.insert("provider".to_string(), provider.into());
    }
    if let Some(git_ref) = revision.git_ref() {
        map.insert("gitRef".to_string(), git_ref.into());
    }
    serde_json::Value::Object(map)
}

fn navigation_json(entry: &NavigationEntry) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("kind".to_string(), entry.kind().as_str().into());
    map.insert("hrn".to_string(), entry.hrn().canonical().into());
    map.insert("name".to_string(), entry.name().into());
    map.insert("editable".to_string(), entry.editable().into());
    if let Some(location) = entry.location() {
        map.insert("location".to_string(), location.as_str().into());
    }
    if let Some(source_id) = entry.source_id() {
        map.insert("sourceId".to_string(), source_id.as_str().into());
    }
    serde_json::Value::Object(map)
}

fn provider_json(provider: &FederatedProvider, now_unix: i64) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Some(source_id) = &provider.source_id {
        map.insert("sourceId".to_string(), source_id.clone().into());
    } else {
        map.insert("sourceId".to_string(), serde_json::Value::Null);
    }
    if let Some(hrn) = &provider.source_hrn {
        map.insert("sourceHrn".to_string(), hrn.canonical().into());
    } else {
        map.insert("sourceHrn".to_string(), serde_json::Value::Null);
    }
    map.insert("status".to_string(), provider.status.as_str().into());
    map.insert(
        "revision".to_string(),
        provider
            .revision
            .as_ref()
            .map(revision_json)
            .unwrap_or(serde_json::Value::Null),
    );
    map.insert(
        "freshness".to_string(),
        provider
            .freshness
            .map(|freshness| {
                serde_json::json!({
                    "observedAt": freshness.observed_at_unix(),
                    "ageSeconds": freshness.age_seconds(now_unix),
                })
            })
            .unwrap_or(serde_json::Value::Null),
    );
    map.insert(
        "indexState".to_string(),
        provider.index_state.as_str().into(),
    );
    map.insert("withheldItems".to_string(), provider.withheld_items.into());
    if !provider.status.is_ok() {
        map.insert("error".to_string(), provider.status.as_str().into());
    }
    serde_json::Value::Object(map)
}

fn item_json(item: &FederatedItem, now_unix: i64) -> serde_json::Value {
    let references: Vec<serde_json::Value> = item
        .external_references
        .iter()
        .map(|reference| {
            serde_json::json!({
                "ownerProduct": reference.owner_product(),
                "contract": reference.contract(),
                "reference": reference.reference(),
            })
        })
        .collect();
    serde_json::json!({
        "globalId": item.global_id.canonical(),
        "visibleId": item.visible_id,
        "sourceId": item.source_id,
        "sourceHrn": item.source_hrn.canonical(),
        "title": item.title,
        "status": item.status,
        "revision": revision_json(&item.revision),
        "fileRevision": item.file_revision,
        "ageSeconds": SourceFreshness::new(item.observed_at_unix).age_seconds(now_unix),
        "externalReferences": references,
    })
}

/// Wire JSON for a federated query result.
pub fn query_result_json(result: &FederatedQueryResult, now_unix: i64) -> serde_json::Value {
    serde_json::json!({
        "account": result.account,
        "projectHrn": result.project_hrn.as_ref().map(|hrn| hrn.canonical()),
        "atomicSnapshot": result.atomic_snapshot,
        "coverage": {
            "status": result.coverage_status.as_str(),
            "partial": result.coverage_status != CoverageStatus::Complete,
            "complete": result.coverage_status == CoverageStatus::Complete,
            "failedSources": result.failed_sources,
            "withheldSources": result.withheld_sources,
        },
        "providers": result.providers.iter().map(|p| provider_json(p, now_unix)).collect::<Vec<_>>(),
        "navigation": result.navigation.iter().map(navigation_json).collect::<Vec<_>>(),
        "items": result.items.iter().map(|item| item_json(item, now_unix)).collect::<Vec<_>>(),
    })
}

/// Wire JSON for a routed mutation result.
pub fn mutation_json(mutation: &FederatedMutation) -> serde_json::Value {
    serde_json::json!({
        "globalId": mutation.global_id.canonical(),
        "visibleId": mutation.global_id.visible_id(),
        "sourceId": mutation.source_id,
        "sourceHrn": mutation.source_hrn.canonical(),
        "revision": revision_json(&mutation.revision),
        "fileRevision": mutation.file_revision,
        "commit": mutation.commit,
    })
}

/// Parses a wire revision object returned by a query.
pub fn parse_revision_json(value: &serde_json::Value) -> Result<SourceRevision, FederationError> {
    let kind = value
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .and_then(hodei_boards_core::RevisionKind::parse)
        .ok_or_else(|| FederationError::InvalidInput("revision kind".to_string()))?;
    let raw = value
        .get("value")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| FederationError::InvalidInput("revision value".to_string()))?;
    SourceRevision::from_parts(
        kind,
        raw,
        value.get("provider").and_then(serde_json::Value::as_str),
        value.get("gitRef").and_then(serde_json::Value::as_str),
    )
    .map_err(FederationError::from)
}
