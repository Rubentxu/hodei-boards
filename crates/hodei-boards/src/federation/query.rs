//! Federated query projection over every registered source.

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    index_decision, project_navigation, CoverageStatus, IndexDecision, ProviderStatus,
    SourceFreshness,
};
use hodei_hrn::Hrn;

use super::index_refresh;
use super::wire::query_result_json;
use super::{
    FederatedProvider, FederatedQueryResult, FederationError, FederationService, IndexState,
};
use crate::hosted::TrustedScope;

impl FederationService {
    /// Queries the federated projection for the verified account.
    pub fn query(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<FederatedQueryResult, FederationError> {
        let account = context.account().as_str().to_string();
        let mut navigation = Vec::new();
        if let Some(project_hrn) = project_hrn {
            let selection = self.registry.select_project(context, project_hrn)?;
            let scope = TrustedScope::from_selection(&selection);
            if !self.authorizer.can_read_project(context, &scope) {
                return Err(FederationError::NotFound);
            }
            navigation =
                project_navigation(selection.project(), selection.source(), selection.views())?;
        }

        let sources = self.registry.list_sources(context)?;
        let mut providers = Vec::with_capacity(sources.len());
        let mut items = Vec::new();
        let mut failed_sources = 0usize;
        let mut withheld_sources = 0usize;
        let mut withheld_items_total = 0usize;
        let mut unreadable_sources = 0usize;

        for source in &sources {
            let scope = self.scope_for_source(context, source)?;
            if !self.authorizer.can_read_source(context, &scope) {
                withheld_sources += 1;
                unreadable_sources += 1;
                providers.push(FederatedProvider {
                    source_id: None,
                    source_hrn: None,
                    status: ProviderStatus::PermissionDenied,
                    revision: None,
                    freshness: None,
                    index_state: IndexState::Unavailable,
                    withheld_items: 0,
                });
                continue;
            }
            let source_key = source.hrn().canonical();
            let cached = index_refresh::cached_entry(&self.index, &account, &source_key);
            match self.adapter.read_source(source) {
                Err(failure) => {
                    failed_sources += 1;
                    unreadable_sources += 1;
                    providers.push(FederatedProvider {
                        source_id: Some(source.source_id().to_string()),
                        source_hrn: Some(source.hrn().clone()),
                        status: ProviderStatus::from_failure(failure),
                        revision: cached.as_ref().map(|entry| entry.revision.clone()),
                        freshness: cached
                            .as_ref()
                            .map(|entry| SourceFreshness::new(entry.observed_at_unix)),
                        index_state: IndexState::Unavailable,
                        withheld_items: 0,
                    });
                }
                Ok(snapshot) => {
                    let decision = index_decision(
                        cached
                            .as_ref()
                            .map(|entry| (&entry.revision, entry.content_digest.as_deref())),
                        &snapshot.revision,
                        snapshot.content_digest.as_deref(),
                    );
                    let (entry, index_state) = match (decision, cached) {
                        (IndexDecision::Fresh, Some(entry)) => (entry, IndexState::Cached),
                        _ => {
                            let entry = index_refresh::build_entry(
                                context,
                                &self.authorizer,
                                &scope,
                                source,
                                &snapshot,
                                now_unix,
                            )?;
                            index_refresh::store_entry(&self.index, &account, &source_key, &entry);
                            (entry, IndexState::Rebuilt)
                        }
                    };
                    withheld_items_total += entry.withheld_items;
                    items.extend(entry.items.iter().cloned());
                    providers.push(FederatedProvider {
                        source_id: Some(source.source_id().to_string()),
                        source_hrn: Some(source.hrn().clone()),
                        status: ProviderStatus::Ok,
                        revision: Some(entry.revision.clone()),
                        freshness: Some(SourceFreshness::new(entry.observed_at_unix)),
                        index_state,
                        withheld_items: entry.withheld_items,
                    });
                }
            }
        }

        items.sort_by_key(|item| item.global_id.canonical());
        let coverage_status =
            if unreadable_sources > 0 && providers.iter().all(|p| !p.status.is_ok()) {
                CoverageStatus::Unknown
            } else if failed_sources > 0 || withheld_sources > 0 || withheld_items_total > 0 {
                CoverageStatus::Partial
            } else {
                CoverageStatus::Complete
            };
        Ok(FederatedQueryResult {
            account,
            project_hrn: project_hrn.cloned(),
            atomic_snapshot: false,
            coverage_status,
            failed_sources,
            withheld_sources,
            providers,
            items,
            navigation,
        })
    }

    /// Clears the derived index and rebuilds it from canonical sources.
    pub fn rebuild_index(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<FederatedQueryResult, FederationError> {
        self.clear_index(context);
        self.query(context, project_hrn, now_unix)
    }

    /// Serializes a query result to the wire JSON shape.
    pub fn query_json(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(query_result_json(
            &self.query(context, project_hrn, now_unix)?,
            now_unix,
        ))
    }

    /// Rebuilds the index and serializes the resulting wire JSON.
    pub fn rebuild_json(
        &self,
        context: &VerifiedContext,
        project_hrn: Option<&Hrn>,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(query_result_json(
            &self.rebuild_index(context, project_hrn, now_unix)?,
            now_unix,
        ))
    }
}
