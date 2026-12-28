use super::aliases::{AliasAssignment, AliasError, HumanAlias};
use super::identity::{WorkItemRef, HRN_RESOURCE_TYPE};

/// Provisional-to-final map of one publication batch.
///
/// It must be built from the assignments of the publishing clone's own
/// batch only: across clones the same provisional alias legitimately
/// names different tasks, so a merged map is ambiguous and building
/// one fails. References are rewritten only when they were authored
/// inside this batch, where a provisional alias has exactly one owner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PublicationMap {
    by_provisional: std::collections::BTreeMap<HumanAlias, HumanAlias>,
    finals: std::collections::BTreeSet<HumanAlias>,
}

impl PublicationMap {
    /// Builds the map from one batch of assignments.
    pub fn from_assignments(assignments: &[AliasAssignment]) -> Result<Self, AliasError> {
        let mut map = Self::default();
        for assignment in assignments {
            let provisional = assignment.provisional().clone();
            if let Some(existing) = map.by_provisional.get(&provisional) {
                if existing != assignment.final_alias() {
                    return Err(AliasError::AmbiguousProvisional {
                        alias: provisional.as_str().to_string(),
                    });
                }
                continue;
            }
            map.by_provisional
                .insert(provisional, assignment.final_alias().clone());
            map.finals.insert(assignment.final_alias().clone());
        }
        Ok(map)
    }

    /// Returns the final alias a provisional alias resolves to, when
    /// this batch owns that provisional alias.
    #[must_use]
    pub fn resolve(&self, provisional: &HumanAlias) -> Option<&HumanAlias> {
        self.by_provisional.get(provisional)
    }

    /// Returns whether an alias is a final alias of this batch.
    #[must_use]
    pub fn is_final(&self, alias: &HumanAlias) -> bool {
        self.finals.contains(alias)
    }
}

/// Structured references of one task: dependencies, parent, subtasks
/// and typed evidence/work-item links.
///
/// Free text (title, description, comments) is deliberately not part
/// of this view, so rewriting it can never touch prose mentions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskStructuredRefs {
    /// Direct dependency aliases.
    pub dependencies: Vec<HumanAlias>,
    /// Parent task alias, when present.
    pub parent_task_id: Option<HumanAlias>,
    /// Subtask aliases.
    pub subtasks: Vec<HumanAlias>,
    /// Typed links whose target may be a work-item HRN.
    pub evidence_links: Vec<crate::extension::TypedLink>,
}

/// Outcome of rewriting structured references against a publication map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewriteReport {
    rewritten: usize,
    unresolved: Vec<HumanAlias>,
}

impl RewriteReport {
    /// Returns how many references changed.
    #[must_use]
    pub const fn rewritten(&self) -> usize {
        self.rewritten
    }

    /// Returns aliases the batch map did not resolve (left unchanged,
    /// in first-seen order without duplicates).
    #[must_use]
    pub fn unresolved(&self) -> &[HumanAlias] {
        &self.unresolved
    }
}

fn rewrite_alias(alias: &mut HumanAlias, map: &PublicationMap, report: &mut RewriteReport) {
    if let Some(final_alias) = map.resolve(alias) {
        if final_alias != alias {
            *alias = final_alias.clone();
            report.rewritten += 1;
        }
        return;
    }
    if !map.is_final(alias) && !report.unresolved.contains(alias) {
        report.unresolved.push(alias.clone());
    }
}

fn rewrite_link_target(target: &mut String, map: &PublicationMap, report: &mut RewriteReport) {
    let Ok(work_item) = WorkItemRef::parse(target) else {
        return;
    };
    let Ok(mut alias) = HumanAlias::parse(work_item.path()) else {
        return;
    };
    let before = report.rewritten;
    rewrite_alias(&mut alias, map, report);
    if report.rewritten == before {
        return;
    }
    let canonical = work_item.hrn().canonical();
    let marker = format!("{HRN_RESOURCE_TYPE}/");
    let Some(start) = canonical.rfind(&marker) else {
        return;
    };
    let rewritten = format!("{}{}", &canonical[..start + marker.len()], alias);
    if WorkItemRef::parse(&rewritten).is_ok() {
        *target = rewritten;
    }
}

/// Rewrites every structured reference of `refs` in place against one
/// publication batch map and reports what changed and what the batch
/// could not resolve. Unresolved references are left byte-identical:
/// ambiguous or foreign aliases are never guessed at. Free text is
/// not reachable through this function.
pub fn rewrite_structured_refs(
    refs: &mut TaskStructuredRefs,
    map: &PublicationMap,
) -> RewriteReport {
    let mut report = RewriteReport::default();
    for dependency in &mut refs.dependencies {
        rewrite_alias(dependency, map, &mut report);
    }
    if let Some(parent) = &mut refs.parent_task_id {
        rewrite_alias(parent, map, &mut report);
    }
    for subtask in &mut refs.subtasks {
        rewrite_alias(subtask, map, &mut report);
    }
    for link in &mut refs.evidence_links {
        rewrite_link_target(&mut link.target, map, &mut report);
    }
    report
}
