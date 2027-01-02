//! Operational PostgreSQL migration cycle (HDB-426 / R14): one
//! common step that emits the versioned plan before applying
//! migrations and keeps migration, application and observation
//! identities separate.
//!
//! The three identities are never interchangeable: `plan`/`observe`
//! run read-only through the observer credential, `migrate` runs DDL
//! through the migrator credential, and `ready` verifies the
//! application credential without issuing any DDL. Credentials travel
//! only in role-specific environment variables, never in arguments or
//! output. Every refusal is recoverable: it names the state and the
//! next step, leaves readiness blocked and never leaves partial rows.
//!
//! Without the `hosted-postgres` feature the commands still exist and
//! report honestly that the build cannot open PostgreSQL; they never
//! pretend to have applied or observed anything.

use std::process::ExitCode;

/// Help text for `hodei-boards postgres`.
pub const POSTGRES_HELP: &str = "Usage: hodei-boards postgres <plan|migrate|observe|ready> [options]\n\nOperational PostgreSQL migration cycle for the hosted profile (HDB-426): one common step that emits the versioned schema plan before executing, keeps migration, application and observation identities separate, and reports a recoverable next step whenever readiness is blocked.\n\nIdentities and credentials (environment only; never passed as arguments):\n  HODEI_BOARDS_PG_MIGRATOR_URL   migration identity: role with CREATE on the schema (deploy/postgres/roles.sql)\n  HODEI_BOARDS_PG_APP_URL        application identity: DML only, never DDL\n  HODEI_BOARDS_PG_OBSERVER_URL   observation identity: read-only, no DDL and no DML\n\nCommands:\n  plan      Print the read-only schema plan (current/target versions, applied and pending versions with SHA-256 checksums). Never issues DDL.\n  migrate   Verify the migrator identity, emit the plan, apply pending migrations exactly once under the advisory lock, record version and checksums, and verify readiness. Concurrent processes serialize: the first applies, the rest observe an up-to-date plan.\n  observe   Read readiness without writing (Ready, Migrating, SchemaBehind, SchemaCorrupt, Unreachable) and print the recovery step. Exit 0 only when Ready.\n  ready     Application readiness gate: reports schema readiness and verifies the application identity has DML and no DDL privilege. Exit 0 only when Ready.\n\nOptions:\n  --plain   Plain text output (default)\n  --json    Versioned JSON output (one object per line for migrate: plan event then result event)\n  -h, --help  Display this help\n\nExit codes:\n  0  the requested step succeeded (plan emitted, migrations applied and Ready, or readiness Ready)\n  1  blocked or refused: missing/invalid credentials, wrong identity, TLS policy refusal, schema drift, schema behind, migration in progress or unreachable database. Output names the recoverable next step; no partial migration is left behind.\n\nTLS policy:\n  Any non-loopback host requires sslmode=verify-full (with sslrootcert when needed). Loopback keeps plaintext allowed for disposable test instances and local loopback deployments; no external target ever downgrades.\n\nLimits:\n  Credentials are never echoed and no schema or journal data is printed beyond version, name and checksum metadata. There are no down migrations: recovery from drift restores the matching binary or the previous pg_dump. Observation is read-only and cannot repair a blocked schema.\n";

/// Environment variable carrying the migrator identity URL.
pub const MIGRATOR_URL_ENV: &str = "HODEI_BOARDS_PG_MIGRATOR_URL";
/// Environment variable carrying the application identity URL.
pub const APPLICATION_URL_ENV: &str = "HODEI_BOARDS_PG_APP_URL";
/// Environment variable carrying the read-only observer identity URL.
pub const OBSERVER_URL_ENV: &str = "HODEI_BOARDS_PG_OBSERVER_URL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Plan,
    Migrate,
    Observe,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parsed {
    action: Action,
    json: bool,
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut action = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--plain" => json = false,
            other if other.starts_with('-') => {
                return Err(format!(
                    "error: unknown option '{other}'\n\n{POSTGRES_HELP}"
                ));
            }
            other => {
                let parsed = match other {
                    "plan" => Action::Plan,
                    "migrate" => Action::Migrate,
                    "observe" => Action::Observe,
                    "ready" => Action::Ready,
                    _ => {
                        return Err(format!(
                            "error: unrecognized postgres command; expected plan, migrate, observe or ready (credentials belong in environment variables, never in arguments)\n\n{POSTGRES_HELP}"
                        ));
                    }
                };
                if action.is_some() {
                    return Err(format!("error: unexpected argument '{other}'"));
                }
                action = Some(parsed);
            }
        }
    }
    action
        .map(|action| Parsed { action, json })
        .ok_or_else(|| format!("error: missing postgres command\n\n{POSTGRES_HELP}"))
}

/// Runs the `postgres` command over `args` and returns the process
/// exit code. Help always succeeds; blocked readiness and refused
/// steps exit 1 with a recoverable next step.
pub fn run(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{POSTGRES_HELP}");
        return ExitCode::SUCCESS;
    }
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(message) => return crate::cli::fail(&message),
    };
    run_parsed(parsed)
}

#[cfg(not(feature = "hosted-postgres"))]
fn run_parsed(_parsed: Parsed) -> ExitCode {
    crate::cli::fail(
        "error: postgres operational commands require a build with the hosted-postgres feature; no database change was attempted",
    )
}

#[cfg(feature = "hosted-postgres")]
fn run_parsed(parsed: Parsed) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return crate::cli::fail(&format!("error: cannot start the runtime: {error}"))
        }
    };
    runtime.block_on(hosted::execute(parsed))
}

#[cfg(feature = "hosted-postgres")]
mod hosted {
    use super::{Action, Parsed, APPLICATION_URL_ENV, MIGRATOR_URL_ENV, OBSERVER_URL_ENV};
    use hodei_boards_store::postgres::migrate::{
        self, connect_operational, MigrationPlan, MigrationReport, OperationalRole,
    };
    use hodei_boards_store::{OpStoreError, Readiness};
    use std::process::ExitCode;

    const PLAN_SCHEMA: &str = "hodei-boards.postgres-plan@1";
    const MIGRATE_SCHEMA: &str = "hodei-boards.postgres-migrate@1";
    const OBSERVE_SCHEMA: &str = "hodei-boards.postgres-observe@1";
    const READY_SCHEMA: &str = "hodei-boards.postgres-ready@1";

    const RECOVERY_CONNECT: &str = "check the role-specific database URL environment variable, credentials, grants and server/TLS reachability; no schema change was made";
    const RECOVERY_TLS: &str = "use sslmode=verify-full (and sslrootcert when needed) for non-loopback hosts; no connection was attempted";
    const RECOVERY_MIGRATOR_ROLE: &str = "use the migration identity (HODEI_BOARDS_PG_MIGRATOR_URL) with CREATE on the schema from deploy/postgres/roles.sql; no DDL was applied";
    const RECOVERY_OBSERVER_ROLE: &str = "use the read-only observation identity (HODEI_BOARDS_PG_OBSERVER_URL); migrator and application identities are refused here";
    const RECOVERY_APP_ROLE: &str = "use the application identity (HODEI_BOARDS_PG_APP_URL) with DML grants and without DDL (deploy/postgres/roles.sql); writes stay blocked until it verifies";
    const RECOVERY_DRIFT: &str = "restore the matching binary or the previous pg_dump; migration and writes stay blocked until the recorded schema history matches this build";
    const RECOVERY_GENERIC: &str = "inspect the error, remove the cause and re-run the observation; do not enable writers until readiness reports Ready";

    pub(super) async fn execute(parsed: Parsed) -> ExitCode {
        match parsed.action {
            Action::Plan => run_plan(parsed.json).await,
            Action::Migrate => run_migrate(parsed.json).await,
            Action::Observe => run_observe(parsed.json).await,
            Action::Ready => run_ready(parsed.json).await,
        }
    }

    fn env_url(var: &str) -> Option<String> {
        std::env::var(var)
            .ok()
            .filter(|value| !value.trim().is_empty())
    }

    fn failure(
        json: bool,
        schema: &str,
        action: &str,
        role: &str,
        state: &str,
        detail: &str,
        recovery: &str,
    ) -> ExitCode {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "schema": schema,
                    "action": action,
                    "role": role,
                    "ok": false,
                    "state": state,
                    "detail": detail,
                    "recovery": recovery,
                })
            );
        } else {
            eprintln!("error: postgres {action} role={role} state={state}: {detail}");
            eprintln!("recovery: {recovery}");
        }
        ExitCode::from(1)
    }

    fn missing_credential_failure(
        json: bool,
        schema: &str,
        action: &str,
        role: &str,
        var: &str,
    ) -> ExitCode {
        let detail = format!(
            "{var} is not set; provide the role-specific PostgreSQL URL in the environment (never in arguments)"
        );
        let recovery = format!("set {var} with the {role} identity URL; no schema change was made");
        failure(
            json,
            schema,
            action,
            role,
            "MissingCredential",
            &detail,
            &recovery,
        )
    }

    fn connect_failure(
        json: bool,
        schema: &str,
        action: &str,
        role: &str,
        error: &OpStoreError,
    ) -> ExitCode {
        let message = error.to_string();
        let (state, recovery) = if message.contains("sslmode=verify-full") {
            ("TlsPolicyRefused", RECOVERY_TLS)
        } else {
            ("Unreachable", RECOVERY_CONNECT)
        };
        failure(json, schema, action, role, state, &message, recovery)
    }

    pub(super) fn classify_store_error(
        error: &OpStoreError,
    ) -> (&'static str, String, &'static str) {
        match error {
            OpStoreError::SchemaNotReady {
                found_version,
                expected_version,
            } => (
                "SchemaBehind",
                format!("found schema version {found_version}, expected {expected_version}"),
                Readiness::SchemaBehind {
                    found_version: *found_version,
                    expected_version: *expected_version,
                }
                .recovery(),
            ),
            OpStoreError::MigrationChecksumMismatch { version } => (
                "SchemaCorrupt",
                format!("recorded checksum diverges for migration version {version}"),
                RECOVERY_DRIFT,
            ),
            OpStoreError::Backend(detail)
                if detail.contains("not contiguous")
                    || detail.contains("newer than this build supports") =>
            {
                ("SchemaCorrupt", detail.clone(), RECOVERY_DRIFT)
            }
            OpStoreError::Backend(detail) if detail.contains("migrator identity") => {
                ("RoleRefused", detail.clone(), RECOVERY_MIGRATOR_ROLE)
            }
            OpStoreError::Backend(detail) if detail.contains("observer identity") => {
                ("RoleRefused", detail.clone(), RECOVERY_OBSERVER_ROLE)
            }
            OpStoreError::Backend(detail)
                if detail.contains("application identity") || detail.contains("DML") =>
            {
                ("RoleRefused", detail.clone(), RECOVERY_APP_ROLE)
            }
            OpStoreError::Backend(detail) if detail.contains("migration in progress") => {
                ("Migrating", detail.clone(), Readiness::Migrating.recovery())
            }
            other => ("Error", other.to_string(), RECOVERY_GENERIC),
        }
    }

    pub(super) fn render_plan_plain(plan: &MigrationPlan, role: &str) -> String {
        let mut out = format!(
            "plan role={role} currentVersion={} targetVersion={} pending={} upToDate={}\n",
            plan.current_version,
            plan.target_version,
            plan.pending.len(),
            plan.is_up_to_date()
        );
        if plan.applied.is_empty() {
            out.push_str("applied none\n");
        } else {
            for record in &plan.applied {
                out.push_str(&format!(
                    "applied version={} name={} checksum={}\n",
                    record.version, record.name, record.checksum
                ));
            }
        }
        for pending in &plan.pending {
            out.push_str(&format!(
                "pending version={} name={} checksum={}\n",
                pending.version, pending.name, pending.checksum
            ));
        }
        if plan.pending.is_empty() {
            out.push_str("plan: up-to-date\n");
        } else {
            out.push_str(&format!(
                "plan: {} migration(s) pending\n",
                plan.pending.len()
            ));
        }
        out
    }

    pub(super) fn plan_json_value(
        plan: &MigrationPlan,
        action: &str,
        role: &str,
        event: Option<&str>,
    ) -> serde_json::Value {
        let mut value = serde_json::json!({
            "schema": PLAN_SCHEMA,
            "action": action,
            "role": role,
            "currentVersion": plan.current_version,
            "targetVersion": plan.target_version,
            "upToDate": plan.is_up_to_date(),
            "applied": plan.applied.iter().map(|record| serde_json::json!({
                "version": record.version,
                "name": record.name,
                "checksum": record.checksum,
            })).collect::<Vec<_>>(),
            "pending": plan.pending.iter().map(|pending| serde_json::json!({
                "version": pending.version,
                "name": pending.name,
                "checksum": pending.checksum,
            })).collect::<Vec<_>>(),
        });
        if let Some(event) = event {
            if let Some(map) = value.as_object_mut() {
                map.insert("event".to_string(), serde_json::json!(event));
            }
        }
        value
    }

    pub(super) fn render_readiness_plain(
        action: &str,
        role: &str,
        readiness: &Readiness,
    ) -> String {
        let mut line = format!(
            "{action} role={role} state={} ready={}",
            readiness.state(),
            readiness.is_ready()
        );
        match readiness {
            Readiness::Ready => {
                line.push_str(&format!(
                    " schemaVersion={}",
                    migrate::CURRENT_SCHEMA_VERSION
                ));
            }
            Readiness::SchemaBehind {
                found_version,
                expected_version,
            } => {
                line.push_str(&format!(
                    " foundVersion={found_version} expectedVersion={expected_version}"
                ));
            }
            Readiness::SchemaCorrupt { detail } | Readiness::Unreachable { detail } => {
                line.push_str(&format!(" detail={detail:?}"));
            }
            Readiness::Migrating => {}
        }
        format!("{line}\nrecovery: {}\n", readiness.recovery())
    }

    pub(super) fn readiness_json_value(
        schema: &str,
        action: &str,
        role: &str,
        readiness: &Readiness,
    ) -> serde_json::Value {
        let mut value = serde_json::json!({
            "schema": schema,
            "action": action,
            "role": role,
            "ok": readiness.is_ready(),
            "state": readiness.state(),
            "ready": readiness.is_ready(),
            "expectedVersion": migrate::CURRENT_SCHEMA_VERSION,
            "recovery": readiness.recovery(),
        });
        if let Some(map) = value.as_object_mut() {
            match readiness {
                Readiness::SchemaBehind { found_version, .. } => {
                    map.insert("foundVersion".to_string(), serde_json::json!(found_version));
                }
                Readiness::SchemaCorrupt { detail } | Readiness::Unreachable { detail } => {
                    map.insert("detail".to_string(), serde_json::json!(detail));
                }
                _ => {}
            }
        }
        value
    }

    pub(super) fn render_migrate_result_plain(
        report: &MigrationReport,
        readiness: &Readiness,
    ) -> String {
        let mut out = format!(
            "result role=migration schemaVersion={} recorded={} appliedNow={}\n",
            report.final_version,
            report.recorded.len(),
            report.plan.pending.len()
        );
        for record in &report.recorded {
            out.push_str(&format!(
                "recorded version={} name={} checksum={}\n",
                record.version, record.name, record.checksum
            ));
        }
        out.push_str(&format!(
            "state={} ready={}\nrecovery: {}\n",
            readiness.state(),
            readiness.is_ready(),
            readiness.recovery()
        ));
        if readiness.is_ready() {
            out.push_str(&format!(
                "migrate: ok schemaVersion={} appliedNow={}\n",
                report.final_version,
                report.plan.pending.len()
            ));
        } else {
            out.push_str(&format!("migrate: blocked state={}\n", readiness.state()));
        }
        out
    }

    fn emit_readiness(
        json: bool,
        schema: &str,
        action: &str,
        role: &str,
        readiness: &Readiness,
    ) -> ExitCode {
        if json {
            println!("{}", readiness_json_value(schema, action, role, readiness));
        } else {
            print!("{}", render_readiness_plain(action, role, readiness));
        }
        if readiness.is_ready() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        }
    }

    async fn run_plan(json: bool) -> ExitCode {
        let Some(url) = env_url(OBSERVER_URL_ENV) else {
            return missing_credential_failure(
                json,
                PLAN_SCHEMA,
                "plan",
                "observation",
                OBSERVER_URL_ENV,
            );
        };
        let pool = match connect_operational(&url, OperationalRole::Observation).await {
            Ok(pool) => pool,
            Err(error) => {
                return connect_failure(json, PLAN_SCHEMA, "plan", "observation", &error);
            }
        };
        if let Err(error) = migrate::verify_observer_role(&pool).await {
            let (state, detail, recovery) = classify_store_error(&error);
            return failure(
                json,
                PLAN_SCHEMA,
                "plan",
                "observation",
                state,
                &detail,
                recovery,
            );
        }
        match migrate::plan(&pool).await {
            Ok(plan) => {
                if json {
                    println!("{}", plan_json_value(&plan, "plan", "observation", None));
                } else {
                    print!("{}", render_plan_plain(&plan, "observation"));
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                let (state, detail, recovery) = classify_store_error(&error);
                failure(
                    json,
                    PLAN_SCHEMA,
                    "plan",
                    "observation",
                    state,
                    &detail,
                    recovery,
                )
            }
        }
    }

    async fn run_migrate(json: bool) -> ExitCode {
        let Some(url) = env_url(MIGRATOR_URL_ENV) else {
            return missing_credential_failure(
                json,
                MIGRATE_SCHEMA,
                "migrate",
                "migration",
                MIGRATOR_URL_ENV,
            );
        };
        let pool = match connect_operational(&url, OperationalRole::Migration).await {
            Ok(pool) => pool,
            Err(error) => {
                return connect_failure(json, MIGRATE_SCHEMA, "migrate", "migration", &error);
            }
        };
        if let Err(error) = migrate::verify_migrator_role(&pool).await {
            let (state, detail, recovery) = classify_store_error(&error);
            return failure(
                json,
                MIGRATE_SCHEMA,
                "migrate",
                "migration",
                state,
                &detail,
                recovery,
            );
        }
        let report = match migrate::migrate_with_plan(&pool, |plan| {
            if json {
                println!(
                    "{}",
                    plan_json_value(plan, "migrate", "migration", Some("plan"))
                );
            } else {
                print!("{}", render_plan_plain(plan, "migration"));
            }
        })
        .await
        {
            Ok(report) => report,
            Err(error) => {
                let (state, detail, recovery) = classify_store_error(&error);
                return failure(
                    json,
                    MIGRATE_SCHEMA,
                    "migrate",
                    "migration",
                    state,
                    &detail,
                    recovery,
                );
            }
        };
        let readiness = migrate::readiness_settled(&pool).await;
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "schema": MIGRATE_SCHEMA,
                    "action": "migrate",
                    "event": "result",
                    "role": "migration",
                    "ok": readiness.is_ready(),
                    "schemaVersion": report.final_version,
                    "state": readiness.state(),
                    "recovery": readiness.recovery(),
                    "appliedNow": report.plan.pending.iter().map(|pending| serde_json::json!({
                        "version": pending.version,
                        "name": pending.name,
                        "checksum": pending.checksum,
                    })).collect::<Vec<_>>(),
                    "recorded": report.recorded.iter().map(|record| serde_json::json!({
                        "version": record.version,
                        "name": record.name,
                        "checksum": record.checksum,
                    })).collect::<Vec<_>>(),
                })
            );
        } else {
            print!("{}", render_migrate_result_plain(&report, &readiness));
        }
        if readiness.is_ready() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        }
    }

    async fn run_observe(json: bool) -> ExitCode {
        let Some(url) = env_url(OBSERVER_URL_ENV) else {
            return missing_credential_failure(
                json,
                OBSERVE_SCHEMA,
                "observe",
                "observation",
                OBSERVER_URL_ENV,
            );
        };
        let pool = match connect_operational(&url, OperationalRole::Observation).await {
            Ok(pool) => pool,
            Err(error) => {
                return connect_failure(json, OBSERVE_SCHEMA, "observe", "observation", &error);
            }
        };
        if let Err(error) = migrate::verify_observer_role(&pool).await {
            let (state, detail, recovery) = classify_store_error(&error);
            return failure(
                json,
                OBSERVE_SCHEMA,
                "observe",
                "observation",
                state,
                &detail,
                recovery,
            );
        }
        let readiness = migrate::readiness(&pool).await;
        emit_readiness(json, OBSERVE_SCHEMA, "observe", "observation", &readiness)
    }

    async fn run_ready(json: bool) -> ExitCode {
        let Some(url) = env_url(APPLICATION_URL_ENV) else {
            return missing_credential_failure(
                json,
                READY_SCHEMA,
                "ready",
                "application",
                APPLICATION_URL_ENV,
            );
        };
        let pool = match connect_operational(&url, OperationalRole::Application).await {
            Ok(pool) => pool,
            Err(error) => {
                return connect_failure(json, READY_SCHEMA, "ready", "application", &error);
            }
        };
        let readiness = migrate::readiness(&pool).await;
        if !readiness.is_ready() {
            return emit_readiness(json, READY_SCHEMA, "ready", "application", &readiness);
        }
        match migrate::verify_runtime_ready(&pool).await {
            Ok(()) => emit_readiness(
                json,
                READY_SCHEMA,
                "ready",
                "application",
                &Readiness::Ready,
            ),
            Err(error) => {
                let (state, detail, recovery) = classify_store_error(&error);
                failure(
                    json,
                    READY_SCHEMA,
                    "ready",
                    "application",
                    state,
                    &detail,
                    recovery,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn help_lists_commands_identities_and_recovery_without_credentials() {
        assert!(POSTGRES_HELP.contains("postgres <plan|migrate|observe|ready>"));
        for expected in [
            MIGRATOR_URL_ENV,
            APPLICATION_URL_ENV,
            OBSERVER_URL_ENV,
            "plan",
            "migrate",
            "observe",
            "ready",
            "sslmode=verify-full",
            "recovery",
            "never passed as arguments",
        ] {
            assert!(POSTGRES_HELP.contains(expected), "missing {expected}");
        }
        assert!(!POSTGRES_HELP.contains("postgres://"));
    }

    #[test]
    fn parse_args_accepts_each_command_and_output_mode() {
        assert_eq!(
            parse_args(&args(&["plan"])).expect("plan"),
            Parsed {
                action: Action::Plan,
                json: false
            }
        );
        assert_eq!(
            parse_args(&args(&["migrate", "--json"])).expect("migrate json"),
            Parsed {
                action: Action::Migrate,
                json: true
            }
        );
        assert_eq!(
            parse_args(&args(&["observe", "--plain"])).expect("observe"),
            Parsed {
                action: Action::Observe,
                json: false
            }
        );
        assert_eq!(
            parse_args(&args(&["ready", "--json"])).expect("ready"),
            Parsed {
                action: Action::Ready,
                json: true
            }
        );
    }

    #[test]
    fn parse_args_rejects_missing_unknown_and_extra_inputs() {
        assert!(parse_args(&args(&[])).is_err());
        assert!(parse_args(&args(&["unknown"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());
        assert!(parse_args(&args(&["plan", "migrate"])).is_err());
        assert!(parse_args(&args(&["postgres://user:pw@host/db"])).is_err());
    }
}

#[cfg(all(test, feature = "hosted-postgres"))]
mod hosted_tests {
    use super::hosted::{
        classify_store_error, plan_json_value, readiness_json_value, render_migrate_result_plain,
        render_plan_plain, render_readiness_plain,
    };
    use hodei_boards_store::postgres::migrate::{
        MigrationPlan, MigrationReport, PendingMigration, RecordedMigration,
    };
    use hodei_boards_store::{OpStoreError, Readiness, CURRENT_SCHEMA_VERSION};

    fn sample_plan() -> MigrationPlan {
        MigrationPlan {
            current_version: 1,
            target_version: CURRENT_SCHEMA_VERSION,
            applied: vec![RecordedMigration {
                version: 1,
                name: "baseline-journal-tables".to_string(),
                checksum: "a".repeat(64),
            }],
            pending: vec![PendingMigration {
                version: 2,
                name: "journal-lookup-indexes",
                checksum: "b".repeat(64),
            }],
        }
    }

    #[test]
    fn plan_rendering_publishes_versions_and_checksums_before_each_other() {
        let plan = sample_plan();
        let plain = render_plan_plain(&plan, "observation");
        assert!(plain.contains("plan role=observation currentVersion=1 targetVersion=2 pending=1"));
        assert!(plain.contains(&format!(
            "applied version=1 name=baseline-journal-tables checksum={}",
            "a".repeat(64)
        )));
        assert!(plain.contains(&format!(
            "pending version=2 name=journal-lookup-indexes checksum={}",
            "b".repeat(64)
        )));
        let json = plan_json_value(&plan, "migrate", "migration", Some("plan"));
        assert_eq!(json["schema"], "hodei-boards.postgres-plan@1");
        assert_eq!(json["event"], "plan");
        assert_eq!(json["currentVersion"], 1);
        assert_eq!(json["pending"][0]["checksum"], "b".repeat(64));
    }

    #[test]
    fn readiness_rendering_carries_state_recovery_and_versions() {
        let behind = Readiness::SchemaBehind {
            found_version: 1,
            expected_version: CURRENT_SCHEMA_VERSION,
        };
        let plain = render_readiness_plain("observe", "observation", &behind);
        assert!(plain.contains("state=SchemaBehind ready=false"));
        assert!(plain.contains(&format!(
            "foundVersion=1 expectedVersion={CURRENT_SCHEMA_VERSION}"
        )));
        assert!(plain.contains("recovery: run `hodei-boards postgres migrate`"));
        let json = readiness_json_value(
            "hodei-boards.postgres-observe@1",
            "observe",
            "observation",
            &behind,
        );
        assert_eq!(json["ok"], false);
        assert_eq!(json["foundVersion"], 1);
        assert_eq!(json["recovery"], behind.recovery());

        let ready = render_readiness_plain("ready", "application", &Readiness::Ready);
        assert!(ready.contains("state=Ready ready=true"));
        assert!(ready.contains("recovery: none"));
        let drift = render_readiness_plain(
            "observe",
            "observation",
            &Readiness::SchemaCorrupt {
                detail: "checksum".to_string(),
            },
        );
        assert!(drift.contains("state=SchemaCorrupt"));
        assert!(drift.contains("restore"));
    }

    #[test]
    fn migrate_result_rendering_reports_recorded_checksums_and_blocked_state() {
        let report = MigrationReport {
            plan: sample_plan(),
            final_version: CURRENT_SCHEMA_VERSION,
            recorded: vec![
                RecordedMigration {
                    version: 1,
                    name: "baseline-journal-tables".to_string(),
                    checksum: "a".repeat(64),
                },
                RecordedMigration {
                    version: 2,
                    name: "journal-lookup-indexes".to_string(),
                    checksum: "b".repeat(64),
                },
            ],
        };
        let ready = render_migrate_result_plain(&report, &Readiness::Ready);
        assert!(ready.contains("recorded=2 appliedNow=1"));
        assert!(ready.contains(&format!(
            "recorded version=2 name=journal-lookup-indexes checksum={}",
            "b".repeat(64)
        )));
        assert!(ready.contains("migrate: ok schemaVersion=2 appliedNow=1"));
        let blocked = render_migrate_result_plain(
            &report,
            &Readiness::SchemaCorrupt {
                detail: "drift".to_string(),
            },
        );
        assert!(blocked.contains("migrate: blocked state=SchemaCorrupt"));
    }

    #[test]
    fn store_errors_are_classified_into_recoverable_states() {
        let behind = OpStoreError::SchemaNotReady {
            found_version: 1,
            expected_version: CURRENT_SCHEMA_VERSION,
        };
        let classified = classify_store_error(&behind);
        assert_eq!(classified.0, "SchemaBehind");
        assert!(classified.2.contains("postgres migrate"));
        let drift = OpStoreError::MigrationChecksumMismatch { version: 1 };
        let classified = classify_store_error(&drift);
        assert_eq!(classified.0, "SchemaCorrupt");
        assert!(classified.2.contains("restore"));
        let role = OpStoreError::Backend(
            "migration requires the migrator identity: no create".to_string(),
        );
        let classified = classify_store_error(&role);
        assert_eq!(classified.0, "RoleRefused");
        assert!(classified.2.contains("HODEI_BOARDS_PG_MIGRATOR_URL"));

        // Non-contiguous history and a schema newer than this build
        // are schema corruption (same state as readiness/probe), not
        // a generic error.
        let gap = OpStoreError::Backend(
            "schema_migrations is not contiguous: expected version 1, found 2".to_string(),
        );
        let classified = classify_store_error(&gap);
        assert_eq!(classified.0, "SchemaCorrupt");
        assert!(classified.1.contains("not contiguous"));
        assert!(classified.2.contains("restore"));
        let newer = OpStoreError::Backend(
            "database schema version 3 is newer than this build supports (2); upgrade the binary before migrating".to_string(),
        );
        let classified = classify_store_error(&newer);
        assert_eq!(classified.0, "SchemaCorrupt");
        assert!(classified.2.contains("restore"));
    }
}
