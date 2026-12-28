//! Owner edit routing for the federation facade.

use hodei_authz::VerifiedContext;
use hodei_boards_core::{AuthorityMode, GlobalWorkItemId};
use hodei_hrn::Hrn;

use super::wire::{mutation_json, parse_revision_json};
use super::{
    FederatedEditRequest, FederatedMutation, FederationError, FederationService,
    SourceMutationRequest,
};

impl FederationService {
    /// Routes an edit to its single editable owner source.
    pub fn edit_item(
        &self,
        context: &VerifiedContext,
        request: FederatedEditRequest,
    ) -> Result<FederatedMutation, FederationError> {
        let source = self
            .registry
            .select_source_hrn(context, &request.source_hrn)?;
        let scope = self.scope_for_source(context, &source)?;
        if !self.authorizer.can_write_source(context, &scope)
            || !self
                .authorizer
                .can_write_task(context, &scope, &request.item_id)
        {
            return Err(FederationError::NotFound);
        }
        if !source.is_editable() || source.authority_mode() != AuthorityMode::Owner {
            return Err(FederationError::NotEditable(source.source_id().to_string()));
        }
        let global_id = GlobalWorkItemId::new(source.hrn().clone(), request.item_id.clone())?;
        let mutation_request = SourceMutationRequest {
            item_id: request.item_id,
            title: request.title,
            status: request.status,
            expected_revision: request.expected_revision,
            expected_file_revision: request.expected_file_revision,
        };
        let result = self.adapter.apply_edit(&source, &mutation_request)?;
        self.invalidate_source(context.account().as_str(), &source.hrn().canonical());
        Ok(FederatedMutation {
            global_id,
            source_hrn: source.hrn().clone(),
            source_id: source.source_id().to_string(),
            revision: result.revision,
            file_revision: result.file_revision,
            commit: result.commit,
        })
    }

    /// Routes an edit and serializes the result.
    pub fn edit_json(
        &self,
        context: &VerifiedContext,
        request: FederatedEditRequest,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(mutation_json(&self.edit_item(context, request)?))
    }
}

/// Parses a wire edit payload into a typed request for the owner source.
pub fn parse_edit_request(
    source_hrn: Hrn,
    item_id: String,
    body: &serde_json::Value,
) -> Result<FederatedEditRequest, FederationError> {
    let expected = body
        .get("expectedRevision")
        .ok_or_else(|| FederationError::InvalidInput("expectedRevision".to_string()))?;
    let expected_revision = parse_revision_json(expected)?;
    let title = body
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let status = body
        .get("status")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if title.is_none() && status.is_none() {
        return Err(FederationError::InvalidInput(
            "edit requires title or status".to_string(),
        ));
    }
    let expected_file_revision = body
        .get("expectedFileRevision")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    Ok(FederatedEditRequest {
        source_hrn,
        item_id,
        title,
        status,
        expected_revision,
        expected_file_revision,
    })
}
