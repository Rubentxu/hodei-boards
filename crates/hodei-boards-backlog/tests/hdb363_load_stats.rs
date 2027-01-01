//! HDB-363 in-process load-cost harness (R11-G).
//!
//! Measures `TaskCardLoadStats` (entries scanned / Markdown opens /
//! cache hits) for the exact loaders the board endpoints use
//! (`load_tasks_card_light`, `load_archived_tasks_card_light`), cold
//! (empty on-disk cache) and warm, over synthetic corpora generated
//! by position. This is the split HTTP cannot expose: key scans may
//! touch every entry while Markdown opens must not grow with the
//! corpus on a warm cache.
//!
//! Ignored on purpose: it generates up to 100,000 files and must
//! never run in a normal CI pass. Run explicitly, in release:
//!
//! ```bash
//! free -h   # MemAvailable must stay well above 20 GiB
//! HDB363_STATS_OUT=/tmp/muse-hdb363-load-stats.json \
//!   cargo test --release -p hodei-boards-backlog --test hdb363_load_stats \
//!   -j2 -- --ignored --nocapture
//! ```
//!
//! Hosted-mode variant (on-disk cache disabled by
//! `HODEI_BOARDS_HOSTED_MODE`, the documented HDB-359 deviation):
//!
//! ```bash
//! HDB363_SCALES=10000 HDB363_HOSTED=1 \
//! HDB363_STATS_OUT=/tmp/muse-hdb363-load-stats-hosted.json \
//!   cargo test --release -p hodei-boards-backlog --test hdb363_load_stats \
//!   -j2 -- --ignored --nocapture
//! ```
//!
//! `HDB363_SCALES` is a comma list (default `1000,10000,100000`).
//! Corpora live under `std::env::temp_dir()` and are deleted after
//! each scale unless `HDB363_KEEP=1`. No corpus is committed.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{
    load_archived_tasks_card_light, load_tasks_card_light, TaskCardLoadStats,
};

const CONFIG: &str = "project_name: \"HDB-363 Stats Synthetic\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: [\"backend\", \"frontend\", \"ops\"]\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/true\"\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

fn classify(position: usize) -> &'static str {
    match position % 100 {
        0..=54 => "todo",
        55..=81 => "doing",
        82..=88 => "done",
        89..=93 => "archived",
        _ => "legacy",
    }
}

fn task_markdown(position: usize) -> (String, &'static str) {
    let kind = classify(position);
    let status = match kind {
        "todo" => "To Do",
        "doing" => "In Progress",
        _ => "Done",
    };
    let assignee = ["ana", "bob", "carol"][position % 3];
    let label = ["backend", "frontend", "ops"][position % 3];
    let mut text = format!(
        "---\nid: TASK-{position}\ntitle: Synthetic task {position}\nstatus: {status}\n\
         assignee: [{assignee}]\ncreated_date: '2026-01-01T00:00:00Z'\n\
         updated_date: '2026-01-01T00:00:00Z'\nlabels: [{label}]\n\
         dependencies: []\npriority: medium\n"
    );
    if matches!(kind, "todo" | "doing" | "done") {
        text.push_str(&format!("ordinal: {position}\n"));
    }
    if matches!(kind, "done" | "archived") {
        // Deterministic stamp by position (seconds since 2026-01-01).
        let total = position as u64 * 10;
        let stamp = format!(
            "2026-01-{:02}T{:02}:{:02}:{:02}Z",
            1 + (total / 86_400) as u32,
            (total / 3_600) % 24,
            (total / 60) % 60,
            total % 60
        );
        text.push_str(&format!("completed_at: '{stamp}'\ncompleted_at_origin: shared-write\n"));
    }
    if kind == "archived" {
        text.push_str("archived_at: '2026-01-02T00:00:00Z'\narchived_at_origin: shared-write\n");
    }
    // legacy: no stamps at all (Unknown event date), like the Python harness.
    text.push_str(&format!(
        "---\n\n## Description\n\nSynthetic task {position} for HDB-363 load stats.\n\n\
         ## Acceptance Criteria\n\n- [ ] Criterion {position}\n"
    ));
    (text, kind)
}

fn build_project(root: &Path, count: usize) {
    for dir in ["backlog/tasks", "backlog/archive/tasks", "backlog/completed"] {
        fs::create_dir_all(root.join(dir)).expect("create corpus dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    for position in 1..=count {
        let (text, kind) = task_markdown(position);
        let dir = match kind {
            "archived" => "backlog/archive/tasks",
            "legacy" => "backlog/completed",
            _ => "backlog/tasks",
        };
        fs::write(
            root.join(dir)
                .join(format!("task-{position} - Synthetic task {position}.md")),
            text,
        )
        .expect("write task");
    }
}

fn stats_json(label: &str, tasks_len: usize, stats: TaskCardLoadStats, ms: f64) -> String {
    format!(
        "{{\"label\":\"{label}\",\"tasks\":{tasks_len},\"entriesScanned\":{},\
         \"markdownOpens\":{},\"cacheHits\":{},\"ms\":{ms:.3}}}",
        stats.entries_scanned, stats.markdown_opens, stats.cache_hits
    )
}

#[test]
#[ignore = "HDB-363 scale harness: generates up to 100k files; run explicitly with --ignored"]
fn hdb363_load_stats_by_scale() {
    let scales: Vec<usize> = std::env::var("HDB363_SCALES")
        .unwrap_or_else(|_| "1000,10000,100000".to_string())
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    let hosted = std::env::var_os("HDB363_HOSTED").is_some_and(|value| value != "0")
        || std::env::var_os("HODEI_BOARDS_HOSTED_MODE")
            .is_some_and(|value| !value.is_empty() && value != "0");
    if hosted {
        std::env::set_var("HODEI_BOARDS_HOSTED_MODE", "1");
    }
    let keep = std::env::var_os("HDB363_KEEP").is_some_and(|value| value != "0");
    let mut scale_results: Vec<String> = Vec::new();

    for scale in scales {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let base: PathBuf =
            std::env::temp_dir().join(format!("muse-hdb363-stats-{scale}-{}-{stamp}", std::process::id()));
        let cache_dir = base.join("cache");
        fs::create_dir_all(&cache_dir).expect("create cache dir");
        std::env::set_var("HODEI_BOARDS_CACHE_DIR", &cache_dir);
        if hosted {
            std::env::set_var("HODEI_BOARDS_HOSTED_MODE", "1");
        }
        let root = base.join("project");
        let started = Instant::now();
        build_project(&root, scale);
        let generation_ms = started.elapsed().as_secs_f64() * 1000.0;
        let project = ProjectContext::open(&root).expect("open project");

        // Cold: empty cache dir (first load builds it, unless hosted).
        let started = Instant::now();
        let (active, active_stats) = load_tasks_card_light(&project).expect("load active");
        let (archived, archived_stats) =
            load_archived_tasks_card_light(&project).expect("load archived");
        let cold_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut cold_stats = active_stats;
        cold_stats.absorb(archived_stats);

        // Warm: second and third loads against the populated cache.
        let started = Instant::now();
        let (active2, active_stats2) = load_tasks_card_light(&project).expect("reload active");
        let (archived2, archived_stats2) =
            load_archived_tasks_card_light(&project).expect("reload archived");
        let warm_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut warm_stats = active_stats2;
        warm_stats.absorb(archived_stats2);

        let started = Instant::now();
        let (_active3, active_stats3) = load_tasks_card_light(&project).expect("third active load");
        let (_archived3, archived_stats3) =
            load_archived_tasks_card_light(&project).expect("third archived load");
        let warm2_ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut warm2_stats = active_stats3;
        warm2_stats.absorb(archived_stats3);

        let result = format!(
            "{{\"scale\":{scale},\"generationMs\":{generation_ms:.3},\
             \"hosted\":{hosted},\
             \"cold\":{}}}\",\"warm\":{},\"warmAgain\":{}}}",
            stats_json("cold", active.len() + archived.len(), cold_stats, cold_ms),
            stats_json("warm", active2.len() + archived2.len(), warm_stats, warm_ms),
            stats_json("warmAgain", active.len() + archived.len(), warm2_stats, warm2_ms),
        );
        println!("HDB363_STATS {result}");
        scale_results.push(result);

        std::env::remove_var("HODEI_BOARDS_CACHE_DIR");
        if !keep {
            let _ = fs::remove_dir_all(&base);
        }
    }

    if let Ok(out) = std::env::var("HDB363_STATS_OUT") {
        let document = format!(
            "{{\"task\":\"HDB-363\",\"harness\":\"crates/hodei-boards-backlog/tests/hdb363_load_stats.rs\",\
             \"hosted\":{hosted},\"scales\":[{}]}}\n",
            scale_results.join(",")
        );
        fs::write(&out, document).expect("write stats json");
        println!("HDB363_STATS_OUT {out}");
    }
}
