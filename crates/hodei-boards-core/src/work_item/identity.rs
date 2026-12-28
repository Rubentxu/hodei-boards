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
