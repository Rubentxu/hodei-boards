//! HDB-274 measurement probe: `parse_task` cost and equivalence.
//!
//! Committed so the HDB-274 evidence (`scripts/hdb274-evidence.json`)
//! is reproducible from the repo alone. Synthetic corpus only; no
//! private data is read or written.
//!
//! Modes:
//!   bench  — parse_task over synthetic corpora (20/200 tasks x 2/80
//!            criteria per list, plus a CRLF-input large corpus),
//!            reporting wall time per rep of 1000 parses, allocation
//!            count/bytes per corpus pass (counting global allocator,
//!            deterministic across reps) and peak RSS (VmHWM).
//!            7 reps (5 for CRLF); report medians and full rep walls.
//!   equiv  — dump a Debug rendering of the parsed Task model for
//!            fixed equivalence cases (LF/CRLF sentinels, legacy
//!            headings, ambiguous sentinels, fenced fake sentinels,
//!            foreign sentinels). Diffing the dump across a change
//!            proves model equivalence; designs are pinned by the
//!            committed tests in `structured::tests` and `task::tests`.
//!
//! Reproduce (from the repo root):
//!   cargo run --offline --release -p hodei-boards-backlog \
//!       --example hdb274_probe -- bench
//!   cargo run --offline --release -p hodei-boards-backlog \
//!       --example hdb274_probe -- equiv

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use hodei_boards_backlog::task::parse_task;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ENABLED.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ENABLED.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(new_size.saturating_sub(layout.size()), Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn vmhwm_kb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn task_content(index: usize, criteria: usize, crlf: bool) -> String {
    let mut s = String::new();
    s.push_str("---\n");
    s.push_str(&format!("id: HDB-{index:04}\n"));
    s.push_str(&format!("title: Probe task {index}\n"));
    s.push_str("status: To Do\nassignee:\n  - '@probe'\n");
    s.push_str("created_date: 2026-01-01\nupdated_date: 2026-01-02\n");
    s.push_str("---\n\n");
    s.push_str("## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\n");
    s.push_str(&format!(
        "Description body for probe task {index} with enough text to scan.\n"
    ));
    s.push_str("<!-- SECTION:DESCRIPTION:END -->\n\n");
    s.push_str("## Acceptance Criteria\n<!-- AC:BEGIN -->\n");
    for i in 1..=criteria {
        s.push_str(&format!(
            "- [ ] #{i} Acceptance criterion number {i} for task {index}\n"
        ));
    }
    s.push_str("<!-- AC:END -->\n\n");
    s.push_str("## Definition of Done\n<!-- DOD:BEGIN -->\n");
    for i in 1..=criteria {
        s.push_str(&format!(
            "- [x] #{i} Definition of done item number {i} for task {index}\n"
        ));
    }
    s.push_str("<!-- DOD:END -->\n\n");
    s.push_str("## Comments\n<!-- COMMENTS:BEGIN -->\n");
    for c in 1..=2 {
        s.push_str(&format!(
            "author: Probe {c}\ncreated: 2026-01-0{c}\n\n---\n\nComment body {c} for task {index}.\n\n---\n\n"
        ));
    }
    s.push_str("<!-- COMMENTS:END -->\n\n");
    s.push_str("## Questions & answers\n<!-- SECTION:QUESTIONS:BEGIN -->\n");
    s.push_str("### Q1\n\nAsked 2026-01-01 by Probe\n\n> A probe question?\n");
    s.push_str("<!-- SECTION:QUESTIONS:END -->\n");
    if crlf {
        s.replace('\n', "\r\n")
    } else {
        s
    }
}

fn bench(label: &str, tasks: usize, criteria: usize, rounds: usize, reps: usize, crlf: bool) {
    let corpus: Vec<String> = (0..tasks)
        .map(|i| task_content(i, criteria, crlf))
        .collect();
    let corpus_bytes: usize = corpus.iter().map(|c| c.len()).sum();
    let mut walls = Vec::new();
    let mut allocs = Vec::new();
    let mut bytes = Vec::new();
    let mut checksum: usize = 0;
    for _rep in 0..reps {
        ALLOCS.store(0, Ordering::Relaxed);
        BYTES.store(0, Ordering::Relaxed);
        ENABLED.store(true, Ordering::Relaxed);
        let start = Instant::now();
        for _round in 0..rounds {
            for content in &corpus {
                let task = parse_task(content, None).expect("probe parse");
                checksum += task.acceptance_criteria_items.len() * 31
                    + task.definition_of_done_items.len() * 17
                    + task.comments.len() * 7
                    + task.questions.len() * 3
                    + task.description.len();
                std::hint::black_box(task);
            }
        }
        let wall = start.elapsed();
        ENABLED.store(false, Ordering::Relaxed);
        walls.push(wall);
        allocs.push(ALLOCS.load(Ordering::Relaxed) / rounds);
        bytes.push(BYTES.load(Ordering::Relaxed) / rounds);
    }
    let mut sorted = walls.clone();
    sorted.sort();
    let median = sorted[sorted.len() / 2];
    let min = sorted[0];
    let max = sorted[sorted.len() - 1];
    let spread_pct = if median.as_secs_f64() > 0.0 {
        (max - min).as_secs_f64() / median.as_secs_f64() * 100.0
    } else {
        0.0
    };
    let a_med = median_of(&allocs);
    let b_med = median_of(&bytes);
    println!(
        "{label} tasks={tasks} criteria={criteria} corpusBytes={corpus_bytes} roundsPerRep={rounds} reps={reps}"
    );
    println!(
        "  wallMedianMs={:.3} wallMinMs={:.3} wallMaxMs={:.3} spreadPct={:.1}",
        median.as_secs_f64() * 1e3,
        min.as_secs_f64() * 1e3,
        max.as_secs_f64() * 1e3,
        spread_pct
    );
    println!(
        "  wallAllMs={:?}",
        walls
            .iter()
            .map(|w| (w.as_secs_f64() * 1e3 * 1000.0) as u64)
            .collect::<Vec<_>>()
    );
    println!("  allocsPerPassMedian={a_med} allocBytesPerPassMedian={b_med}");
    println!("  allocsPerPassAll={allocs:?}");
    println!("  allocBytesPerPassAll={bytes:?}");
    println!("  vmhwmKb={} checksum={checksum}", vmhwm_kb());
}

fn median_of(v: &[usize]) -> usize {
    let mut s = v.to_vec();
    s.sort_unstable();
    s[s.len() / 2]
}

fn equiv_case(name: &str, content: &str) {
    match parse_task(content, None) {
        Ok(task) => {
            println!("=== {name} OK ===");
            println!("{task:#?}");
        }
        Err(e) => {
            println!("=== {name} ERR ===");
            println!("{e:?}");
        }
    }
}

fn equiv() {
    let lf = task_content(7, 3, false);
    equiv_case("lf-sentinel", &lf);
    let crlf = task_content(7, 3, true);
    equiv_case("crlf-sentinel", &crlf);

    let legacy = "---\nid: HDB-0007\ntitle: Legacy\nstatus: To Do\ncreated_date: 01/02/2026\ncustom_field: keep-me\n---\n\n## Description\n\nLegacy description text.\n\n## Acceptance Criteria\n\n- [ ] First legacy criterion\n- [x] Second legacy criterion\n\n## Definition of Done\n\n- [ ] Legacy done item\n\n## Notes\n\nLegacy notes body.\n\n## Comments\n\nauthor: Ana\ncreated: 2026-01-01\n\n---\n\nLegacy comment body.\n\n---\n";
    equiv_case("legacy-headings", legacy);
    equiv_case("legacy-headings-crlf", &legacy.replace('\n', "\r\n"));

    // Negative control: ambiguous AC sentinels (repeated BEGIN).
    let ambiguous = "---\nid: HDB-0008\ntitle: Ambiguous\nstatus: To Do\n---\n\n## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nDesc.\n<!-- SECTION:DESCRIPTION:END -->\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 One\n<!-- AC:BEGIN -->\n- [ ] #2 Two\n<!-- AC:END -->\n";
    equiv_case("ambiguous-repeated-begin", ambiguous);

    // Negative control: unclosed AC sentinel.
    let unclosed = "---\nid: HDB-0009\ntitle: Unclosed\nstatus: To Do\n---\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 One\n";
    equiv_case("ambiguous-unclosed-begin", unclosed);

    // Negative control: stray AC END.
    let stray_end = "---\nid: HDB-0010\ntitle: Stray\nstatus: To Do\n---\n\n## Acceptance Criteria\n- [ ] #1 One\n<!-- AC:END -->\n";
    equiv_case("ambiguous-stray-end", stray_end);

    // Fenced fake questions sentinel before the real one.
    let fenced = "---\nid: HDB-0011\ntitle: Fenced\nstatus: To Do\n---\n\n# Task title\n\n```\n<!-- SECTION:QUESTIONS:BEGIN -->\n<!-- SECTION:QUESTIONS:END -->\n### Q99\n```\n\n## Questions & answers\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01 by Ana\n\n> Body?\n<!-- SECTION:QUESTIONS:END -->\n\nAfter.\n";
    equiv_case("fenced-fake-questions", fenced);

    // Foreign sentinel: AC markers inside the Description sentinel body.
    let foreign = "---\nid: HDB-0012\ntitle: Foreign\nstatus: To Do\n---\n\n## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nText before.\n<!-- AC:BEGIN -->\n- [ ] #1 Fake\n<!-- AC:END -->\nText after.\n<!-- SECTION:DESCRIPTION:END -->\n";
    equiv_case("foreign-ac-inside-description", foreign);

    // Comment markers inside a section body (protected content).
    let protected_comment = "---\nid: HDB-0013\ntitle: Protected\nstatus: To Do\n---\n\n## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\n## Comments\n<!-- COMMENTS:BEGIN -->\nnot a real comments section\n<!-- COMMENTS:END -->\n<!-- SECTION:DESCRIPTION:END -->\n";
    equiv_case("comments-inside-description", protected_comment);

    equiv_case(
        "no-frontmatter",
        "Just a body.\n\n## Description\n\nPlain.\n",
    );
    equiv_case("empty", "");
}

fn main() {
    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "bench".to_string());
    match mode.as_str() {
        "equiv" => equiv(),
        _ => {
            bench("small", 20, 2, 50, 7, false);
            bench("large", 200, 80, 5, 7, false);
            bench("large-crlf-input", 200, 80, 5, 5, true);
        }
    }
}
