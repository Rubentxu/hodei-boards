//! Work-item identity expressed with the Hodei Resource Name contract.
//!
//! `hodei-hrn` is a pure parsing and canonicalization contract: it performs
//! no IO and knows nothing about Cedar. Keeping it in the core crate gives the
//! domain one canonical resource identity without exposing storage or
//! authorization concerns.

use std::fmt;
use std::str::FromStr;

use hodei_hrn::{Hrn, HrnError};

/// HRN service name for Boards resources.
pub const HRN_SERVICE: &str = "boards";

/// HRN resource type for work items.
pub const HRN_RESOURCE_TYPE: &str = "WorkItem";

/// Canonical HRN identity of a work item.
///
/// The HRN is the only resource identity Boards introduces; the visible work
/// item key (for example `HDB-1`) is the resource path and is not by itself a
/// complete identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkItemRef {
    hrn: Hrn,
}

impl WorkItemRef {
    /// Builds a work-item HRN from its scope and visible item path.
    ///
    /// `resource_path` may contain `/` for nested work items.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        resource_path: &str,
    ) -> Result<Self, HrnError> {
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_RESOURCE_TYPE,
            resource_path,
        )?;
        Ok(Self { hrn })
    }

    /// Parses a canonical HRN and checks that it identifies a Boards work item.
    pub fn parse(input: &str) -> Result<Self, HrnError> {
        let hrn = Hrn::parse(input)?;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_RESOURCE_TYPE {
            return Err(HrnError::InvalidResourcePart);
        }
        Ok(Self { hrn })
    }

    /// Returns the underlying canonical HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the account boundary of the work item.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the visible work-item path inside the account.
    #[must_use]
    pub fn path(&self) -> &str {
        self.hrn.resource_path()
    }
}

impl fmt::Display for WorkItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hrn.canonical())
    }
}

impl FromStr for WorkItemRef {
    type Err = HrnError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_canonical_work_item_hrn() {
        let item = WorkItemRef::new("hodei", "global", "acme", "HDB-1").expect("valid HRN");
        assert_eq!(
            item.to_string(),
            "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
        );
        assert_eq!(item.account(), "acme");
        assert_eq!(item.path(), "HDB-1");
    }

    #[test]
    fn round_trips_through_parser() {
        let raw = "hrn:hodei:boards:eu:acme:WorkItem/HDB-42/subtask";
        let item: WorkItemRef = raw.parse().expect("valid work item ref");
        assert_eq!(item.hrn().canonical(), raw);
        assert_eq!(item.hrn().service(), HRN_SERVICE);
    }

    #[test]
    fn rejects_hrn_of_another_resource_type_or_service() {
        let other_type = "hrn:hodei:boards:global:acme:Repository/repo";
        assert!(WorkItemRef::parse(other_type).is_err());
        let other_service = "hrn:hodei:artifacts:global:acme:WorkItem/HDB-1";
        assert!(WorkItemRef::parse(other_service).is_err());
    }

    #[test]
    fn canonicalizes_service_case_from_contract() {
        let raw = "hrn:hodei:Boards:global:acme:WorkItem/HDB-1";
        let item = WorkItemRef::parse(raw).expect("service is lowercased by hodei-hrn");
        assert_eq!(
            item.to_string(),
            "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
        );
    }
}
