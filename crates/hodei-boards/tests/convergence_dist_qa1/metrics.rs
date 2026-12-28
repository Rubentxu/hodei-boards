//! Pass measurement and reporting: the per-pass report,
//! CPU and RSS sampling of the harness process, nearest-rank
//! percentiles, the metric and fingerprint lines, and the
//! AC1 invariants every pass must satisfy.

use super::*;

/// Outcome of one full pass (base or fault-injected).
pub(super) struct PassReport {
    pub(super) claim_lines: Vec<String>,
    pub(super) receipt_lines: Vec<String>,
    pub(super) worktree_lines: Vec<String>,
    pub(super) process_session_lines: Vec<String>,
    pub(super) latencies_ms: Vec<f64>,
    pub(super) simulated_clients: usize,
    pub(super) winners: usize,
    pub(super) contended: usize,
    pub(super) recoveries: usize,
    pub(super) wall: Duration,
    pub(super) prepare: Duration,
    pub(super) process_sessions: Duration,
    pub(super) claims: Duration,
    pub(super) claims_winners: Duration,
    pub(super) claims_confirms: Duration,
    pub(super) claims_rivals: Duration,
    pub(super) claims_restart: Duration,
    pub(super) cpu_seconds: f64,
    pub(super) rss_start_kb: u64,
    pub(super) rss_end_kb: u64,
    pub(super) rss_peak_kb: u64,
}

fn clock_ticks_per_second() -> f64 {
    Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|ticks| *ticks > 0.0)
        .unwrap_or(100.0)
}

/// Process CPU seconds (user + system) from `/proc/self/stat`.
/// Falls back to 0.0 off Linux; the journey itself is Linux-only
/// in CI, and the metric is comparative evidence, not a gate.
pub(super) fn cpu_seconds() -> f64 {
    let Ok(stat) = fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return 0.0;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the comm field: state(3) is index 0 here, so
    // utime(14) is index 11 and stime(15) is index 12.
    let parse = |index: usize| fields.get(index).and_then(|v| v.parse::<u64>().ok());
    match (parse(11), parse(12)) {
        (Some(user), Some(system)) => (user + system) as f64 / clock_ticks_per_second(),
        _ => 0.0,
    }
}

/// `(current RSS, peak RSS)` in KiB from `/proc/self/status`.
pub(super) fn memory_kib() -> (u64, u64) {
    let read = |key: &str| -> u64 {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix(key)
                        .and_then(|rest| rest.split_whitespace().next())
                        .and_then(|number| number.parse::<u64>().ok())
                })
            })
            .unwrap_or(0)
    };
    (read("VmRSS:"), read("VmHWM:"))
}

/// Nearest-rank percentile over millisecond samples (sorted here).
pub(super) fn percentile_ms(samples: &[f64], percent: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

pub(super) fn print_pass_metrics(label: &str, report: &PassReport) {
    println!(
        "HDB98_METRIC pass={label} simulated_clients={} p50_ms={:.3} p95_ms={:.3} cpu_s={:.3} rss_start_kb={} rss_end_kb={} rss_peak_kb={} wall_s={:.3}",
        report.simulated_clients,
        percentile_ms(&report.latencies_ms, 50.0),
        percentile_ms(&report.latencies_ms, 95.0),
        report.cpu_seconds,
        report.rss_start_kb,
        report.rss_end_kb,
        report.rss_peak_kb,
        report.wall.as_secs_f64()
    );
    println!(
        "HDB98_FINGERPRINT pass={label} claims_sha256={} receipts_sha256={} worktrees_sha256={}",
        sha256_hex(report.claim_lines.join("\n").as_bytes()),
        sha256_hex(report.receipt_lines.join("\n").as_bytes()),
        sha256_hex(report.worktree_lines.join("\n").as_bytes())
    );
    for line in &report.process_session_lines {
        println!("HDB98_PROCESS_SESSION pass={label} {line}");
    }
    println!(
        "HDB109_PHASE pass={label} prepare_ms={:.3} process_sessions_ms={:.3} claims_ms={:.3} claims_winners_ms={:.3} claims_confirms_ms={:.3} claims_rivals_ms={:.3} claims_restart_ms={:.3} wall_ms={:.3}",
        report.prepare.as_secs_f64() * 1000.0,
        report.process_sessions.as_secs_f64() * 1000.0,
        report.claims.as_secs_f64() * 1000.0,
        report.claims_winners.as_secs_f64() * 1000.0,
        report.claims_confirms.as_secs_f64() * 1000.0,
        report.claims_rivals.as_secs_f64() * 1000.0,
        report.claims_restart.as_secs_f64() * 1000.0,
        report.wall.as_secs_f64() * 1000.0
    );
}

pub(super) fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Asserts the AC1 invariants that must hold in every pass.
pub(super) fn assert_pass_invariants(label: &str, report: &PassReport) {
    assert_eq!(report.winners, 20, "{label}: one winner per scope");
    assert_eq!(report.contended, 30, "{label}: typed contention only");
    assert_eq!(report.simulated_clients, 50, "{label}: simulated clients");
    assert_eq!(report.claim_lines.len(), 20, "{label}: claim lines");
    assert_eq!(report.receipt_lines.len(), 20, "{label}: receipts");
    assert_eq!(report.worktree_lines.len(), 20, "{label}: worktrees");
    assert_eq!(
        report.process_session_lines.len(),
        2,
        "{label}: two independent process sessions"
    );
}
