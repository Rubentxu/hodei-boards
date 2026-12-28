use serde::Serialize;

use super::request::SemanticBudgetRequest;

/// Hard cap for `maxDepth` (dependency walk depth).
pub const MAX_SEMANTIC_DEPTH: u32 = 5;
/// Hard cap for `maxNodes` (task nodes visited by the walk).
pub const MAX_SEMANTIC_NODES: usize = 200;
/// Hard cap for `maxTimeMs`.
pub const MAX_SEMANTIC_TIME_MS: u64 = 5_000;
/// Hard cap for `pageSize`.
pub const MAX_SEMANTIC_PAGE_SIZE: usize = 50;
/// Default `maxDepth` when the caller does not state one.
pub const DEFAULT_SEMANTIC_DEPTH: u32 = 2;
/// Default `maxNodes` when the caller does not state one.
pub const DEFAULT_SEMANTIC_NODES: usize = 50;
/// Default `maxTimeMs` when the caller does not state one.
pub const DEFAULT_SEMANTIC_TIME_MS: u64 = 1_000;
/// Default `pageSize` when the caller does not state one.
pub const DEFAULT_SEMANTIC_PAGE_SIZE: usize = 20;

/// Effective budget echoed in the DTO, with clamped field names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticBudget {
    /// Effective maximum walk depth.
    pub max_depth: u32,
    /// Effective maximum visited task nodes.
    pub max_nodes: usize,
    /// Effective walk time budget in milliseconds.
    pub max_time_ms: u64,
    /// Effective criteria page size.
    pub page_size: usize,
    /// Effective criteria page offset.
    pub page_offset: usize,
    /// Requested fields clamped to a hard cap or minimum.
    pub clamped: Vec<&'static str>,
}

pub(super) fn clamp_budget(request: SemanticBudgetRequest) -> SemanticBudget {
    let mut clamped = Vec::new();
    let mut take = |value: Option<u32>, default: u32, cap: u32, name: &'static str| {
        let value = value.unwrap_or(default);
        let effective = value.min(cap);
        if effective != value {
            clamped.push(name);
        }
        effective
    };
    let max_depth = take(
        request.max_depth,
        DEFAULT_SEMANTIC_DEPTH,
        MAX_SEMANTIC_DEPTH,
        "maxDepth",
    );
    let max_nodes = {
        let value = request.max_nodes.unwrap_or(DEFAULT_SEMANTIC_NODES);
        let effective = value.min(MAX_SEMANTIC_NODES);
        if effective != value {
            clamped.push("maxNodes");
        }
        effective
    };
    let max_time_ms = {
        let value = request.max_time_ms.unwrap_or(DEFAULT_SEMANTIC_TIME_MS);
        let effective = value.min(MAX_SEMANTIC_TIME_MS);
        if effective != value {
            clamped.push("maxTimeMs");
        }
        effective
    };
    let page_size = {
        let value = request.page_size.unwrap_or(DEFAULT_SEMANTIC_PAGE_SIZE);
        let effective = value.clamp(1, MAX_SEMANTIC_PAGE_SIZE);
        if effective != value {
            clamped.push("pageSize");
        }
        effective
    };
    let page_offset = request.page_offset.unwrap_or(0);
    SemanticBudget {
        max_depth,
        max_nodes,
        max_time_ms,
        page_size,
        page_offset,
        clamped,
    }
}
