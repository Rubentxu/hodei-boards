//! Durable operational state for Hodei Boards.
//!
//! This crate will own projections and operational records (journal,
//! receipts, coordination) derived from or alongside the canonical
//! Git-native source. It is a bootstrap placeholder: no persistence is
//! implemented yet and none may be claimed from its mere presence.

#![forbid(unsafe_code)]

pub mod registry;
