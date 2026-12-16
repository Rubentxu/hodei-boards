//! Hodei Boards application composition library.
//!
//! Bootstrap stage: exposes the build identity and the authorization
//! composition seam over the published Hodei contracts. No board behaviour is
//! implemented yet.

#![forbid(unsafe_code)]

pub mod authz;
pub mod build_info;
pub mod audit;
pub mod interfaces;
pub mod registry;
