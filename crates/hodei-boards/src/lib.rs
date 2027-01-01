//! Hodei Boards application composition library.
//!
//! This crate composes the published Hodei contracts (`hodei-hrn`,
//! `hodei-authz`) with the product crates (`hodei-boards-core`,
//! `hodei-boards-backlog`, `hodei-boards-store`) into the running
//! application: the local CLI (`cli`, `main`), the MCP stdio server
//! (`mcp`, `interfaces`), the local and hosted APIs (`browser`,
//! `hosted`, `interfaces`), the federation sync services
//! (`federation`, `task_changes`), the background sync daemon
//! (`daemon`), agents and Code Mode (`code_mode`, `capabilities`,
//! `typescript`), the interactive board (`tui`) and the shared use
//! cases behind them (claims, context capsules, dossier, evidence,
//! execution outbox). Board behaviour is implemented here; the pure
//! domain rules stay in `hodei-boards-core`.
//!
//! # Synchronization guarantees
//!
//! Sync and change-apply outcomes use one presentation vocabulary
//! ([`sync_presentation`]): `prepared`, `applied_local`,
//! `pending_remote` and `confirmed_by_receipt`. A local receipt
//! proves the local write only, so a locally applied item stays
//! `applied_local` and pending remote confirmation; only a remote
//! receipt presented in the report can produce
//! `confirmed_by_receipt`, which the local surfaces never present.
//! Conflicts are retained (a publishing run preserves the candidate)
//! and present as `prepared` (the detail stays on the report item);
//! resolving them is explicit, never automatic. Runs are synchronous with no
//! cancellation token or state: an interrupted run produces no
//! report, and retrying reuses confirmed receipts by operation
//! identity (a repeated sync converges to a no-change local receipt
//! at the same resulting revision) without ever upgrading a local
//! success to a remote confirmation. Permissions fail closed in
//! [`task_changes::sync_changes`] (mode, source policy, specific
//! decision grants, allow-list, visible scope, token binding and
//! claim revalidation), while presentation itself performs no
//! authorization. See [`sync_presentation`] and
//! [`task_changes::sync_changes`] for the full contract.
//!
//! # Public surface classification (HDB-139)
//!
//! Every module below is current surface: the binary (`main`, `cli`),
//! the integration tests, the generated TypeScript SDK
//! (`sdk/generated/boards.ts`, produced by `typescript`), or a
//! feature-gated profile consumes it. Two modules are compatibility
//! surface and must not be removed on absence of an in-crate call
//! alone: `fabric_wire` (only under the `fabric-wire` feature) and
//! `build_identity` (the same file is compiled directly by `build.rs`
//! through a `#[path]` include, and its unit tests run from here).
//! A public item with no internal caller is therefore conserved:
//! absence of an internal call does not prove absence of an external
//! consumer. Only proven private items (no public re-export, no
//! caller in any target) are retired.

#![forbid(unsafe_code)]

pub mod audit;
pub mod authz;
pub mod browser;
pub mod browser_export;
/// Build-revision formatting shared with `build.rs` (compatibility
/// surface, HDB-139): the build script includes this file directly
/// through `#[path]`, so it stays public here and its unit tests keep
/// running from the library target even though no in-crate caller
/// uses it.
pub mod build_identity;
pub mod build_info;
/// Versioned capability catalog and discovery (HDB-89 / DIST-API1).
pub mod capabilities;
/// Local CLI commands for initialization, configuration and task reading.
pub mod cli;
/// Isolated Code Mode recipe execution over authorized hosted
/// queries, with hard limits and explicit unavailability (HDB-91 /
/// DIST-API3).
pub mod code_mode;
/// Separate team Code Mode worker process (HDB-289 / KUBE-28):
/// optional isolated execution delegated by the team server to a
/// distinct worker process over stdio, with quotas, fail-closed
/// profile gating and per-run audit.
pub mod code_mode_worker;
/// Shell completion scripts and the internal completion protocol.
pub mod completion;
/// Optional per-user background sync daemon (HDB-84 / DIST-DAE1):
/// private runtime socket, on-demand start, burst grouping,
/// Markdown observation and cursor-based recovery.
pub mod daemon;
/// External finding reference adapter (HDB-48 / A06): Guard,
/// AgentChanges and generic reference documents read as
/// references only, never as gates or tasks.
pub mod external_findings;
/// Fabric control adapter over the INT-01 execution outbox (HDB-38).
pub mod fabric_adapter;
/// Real gRPC wire transport behind the Fabric driver seam
/// (HDB-38 AC5), only in `fabric-wire` builds.
#[cfg(feature = "fabric-wire")]
pub mod fabric_wire;
pub mod federation;
/// Isolated guided tours linked to `instructions.get` and real
/// catalog capabilities, with denied-action alternatives (HDB-240).
pub mod guided_tours;
pub mod hosted;
/// Hosted SQL claim provider over the operation journal (HDB-29).
pub mod hosted_claims;
/// Hosted-profile isolation: quotas, cancellation, write
/// confinement and safe rendering for untrusted content (HDB-33).
pub mod hosted_isolation;
/// Uniform retry keys for mutating agent operations: one scoped
/// receipt per key in the project ledger, replayed on a matching
/// retry and a typed conflict on different content.
pub(crate) mod idempotency;
pub mod interfaces;
/// GitHub Issues interop preview/apply CLI adapter (HDB-377).
pub mod interop_github;
/// Private shared presentation of milestone rename outcomes
/// (HDB-272): CLI, local API and MCP supply their due-date and
/// task-list renderings; the branch structure lives here once.
pub(crate) mod milestone_presentation;
/// MCP stdio server for the project surface.
pub mod mcp;
pub mod mcp_remote;
/// Multi-project portfolio use cases (HDB-41 / UX-03).
/// Personal-profile composition over managed local projects (HDB-386).
pub mod personal_project;
pub mod portfolio;
/// Operational PostgreSQL migration cycle (HDB-426 / R14): plan,
/// migrate, observe and application readiness over the existing
/// versioned migrator, with separated identities.
pub mod postgres_cycle;
pub(crate) mod query_core;
pub mod registry;
/// Bounded semantic explanation composed from eligibility and
/// evidence, shared by UI/API, MCP and CLI (HDB-37 / SEM-01).
pub mod semantic_query;
/// Change-proposal and synchronization use cases (HDB-34 /
/// DIST-SYN3/SYN5): preview, apply and sync with per-item local
/// receipts, retained conflicts and operation-identity retry.
pub mod task_changes;
pub mod task_claims;
/// Context capsule use cases shared by CLI, MCP, local API and TUI (HDB-30).
pub mod task_context;
/// Work dossier composition over native, observed and evidence
/// planes (HDB-42 / UX-04).
pub mod task_dossier;
/// Task/draft edit argument parsing and single-pass intent
/// validation shared by both edit surfaces (HDB-117).
pub mod task_edit_command;
/// Local-profile criterion-evidence use cases shared by CLI, MCP and the API.
pub mod task_evidence;
/// Execution outbox and reference delivery use cases (HDB-35).
pub mod task_execution;
/// Local verification runs: bounded command execution, durable run
/// receipt and criterion evidence (R12-RUN).
pub mod task_run;
/// Studio execution center over the INT-01 outbox (HDB-329).
pub mod task_executions;
/// CLI `task ask` / `task answer` commands extracted from the CLI
/// dispatcher (HDB-144); `cli` stays the single dispatch point.
pub mod task_questions;
/// Anchored review loop (HDB-375): open, verdict and show over
/// one task revision, shared by CLI, MCP and the local API.
pub mod task_review;
/// Honest presentation of sync outcomes (HDB-108 / REV1-CLI1):
/// prepared, applied locally, pending remote, or confirmed by a
/// remote receipt; shared by the CLI and MCP surfaces. Conflicts,
/// cancellation, retry and permissions are documented at module
/// level (HDB-127).
pub mod sync_presentation;
/// Interactive terminal UI for tasks and the kanban board.
pub mod tui;
/// TypeScript client generation from the capability catalog and
/// pinned MCP schemas (HDB-90 / DIST-API2).
pub mod typescript;
/// Central TLS configuration (HDB-356): the one crypto
/// provider and the client/server config builders shared by
/// the team server and the remote CLI.
pub mod tls_config;
/// Explicit authenticated team server process (HDB-281 / KUBE-19):
/// composes the hosted router and the gated browser API over TLS
/// with a separate loopback administration listener.
pub mod team_server;
/// Resumable initialization plan and execution for an empty team
/// server (HDB-423 / R14), shared by every installer.
pub mod team_init;
/// Persistent driver for JSON watch streams.
pub mod watch;
/// Work-experience use cases shared by CLI, local API and TUI (HDB-39).
pub mod work_experience;
