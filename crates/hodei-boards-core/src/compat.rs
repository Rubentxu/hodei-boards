//! Pure contracts for behavioral compatibility scenarios.
//!
//! The local oracle runner and the Rust port share these types so a scenario
//! has one identity, one result vocabulary, one explicit comparator with
//! declared normalizations and one execution receipt. Nothing here performs
//! IO: reading fixtures, running processes and writing evidence belong to
//! adapters outside this crate.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable identifier of a compatibility scenario.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ScenarioId(pub String);

impl ScenarioId {
    /// Builds a scenario identifier from its readable name.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Terminal classification of a compatibility evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Outcome {
    /// The normalized evidence matches the oracle contract.
    Pass,
    /// The normalized evidence differs from the oracle contract.
    Fail,
    /// The evaluation could not start because a required resource is unavailable.
    Blocked,
    /// The evaluation was not executed; it makes no claim either way.
    NotRun,
    /// The scenario or executable no longer matches the pinned oracle.
    Stale,
}

impl Outcome {
    /// Returns the wire spelling used by receipts and the local runner.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Blocked => "BLOCKED",
            Self::NotRun => "NOT_RUN",
            Self::Stale => "STALE",
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Identity of one compatibility scenario tied to a pinned oracle snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioIdentity {
    /// Stable scenario identifier.
    pub id: ScenarioId,
    /// Full commit of the upstream oracle that defines expected behavior.
    pub reference_commit: String,
    /// Digest of the oracle source tree at reference_commit.
    pub reference_digest: String,
    /// Repository-relative fixture path the scenario starts from.
    pub fixture: String,
    /// Ordered step names executed by the scenario.
    pub steps: Vec<String>,
    /// Declared normalization names applied before comparison.
    pub normalizations: Vec<String>,
}

/// Normalization allowed by an explicit comparator.
///
/// Only declared noise may be folded. Implementations never reorder, drop or
/// wildcard lines and never replace identifiers or meaningful fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Normalization {
    /// Replace the absolute work-directory prefix with `<WORKDIR>`.
    Workdir,
    /// Replace date/time values with `<TIMESTAMP>`, keeping field names.
    Timestamps,
}

impl Normalization {
    /// Returns the declaration name used in scenarios and receipts.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Workdir => "workdir",
            Self::Timestamps => "timestamps",
        }
    }
}

/// One captured scenario step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedStep {
    /// Scenario step name.
    pub step: String,
    /// Process exit status.
    pub exit_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Files in the working copy after the step, keyed by relative path.
    pub files: BTreeMap<String, String>,
    /// Captured Git status after the step.
    pub git_status: String,
}

/// Captured evidence for every step of a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioEvidence {
    /// Identity of the scenario that produced the evidence.
    pub scenario: ScenarioIdentity,
    /// Absolute working-directory root of this capture.
    pub workdir: String,
    /// Captured steps in execution order.
    pub steps: Vec<CapturedStep>,
}

/// Location and values of one observed mismatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    /// Stable path such as `step[2:edit].files[backlog/tasks/x.md]:L12`.
    pub location: String,
    /// Normalized expected value or line.
    pub expected: String,
    /// Normalized actual value or line.
    pub actual: String,
}

/// Result of comparing two evidence captures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparisonResult {
    /// Scenario identifier the result belongs to.
    pub scenario: ScenarioId,
    /// Terminal classification.
    pub outcome: Outcome,
    /// Differences found when outcome is FAIL.
    pub differences: Vec<Difference>,
    /// Explanation for non-fail outcomes such as BLOCKED, NOT_RUN or STALE.
    pub reason: Option<String>,
}

impl ComparisonResult {
    /// Builds a passing result.
    #[must_use]
    pub fn pass(scenario: ScenarioId) -> Self {
        Self {
            scenario,
            outcome: Outcome::Pass,
            differences: Vec::new(),
            reason: None,
        }
    }

    /// Builds a failing result from located differences.
    #[must_use]
    pub fn fail(scenario: ScenarioId, differences: Vec<Difference>) -> Self {
        Self {
            scenario,
            outcome: Outcome::Fail,
            differences,
            reason: None,
        }
    }

    /// Builds a result for an evaluation that was not executed.
    #[must_use]
    pub fn not_run(scenario: ScenarioId, reason: impl Into<String>) -> Self {
        Self {
            scenario,
            outcome: Outcome::NotRun,
            differences: Vec::new(),
            reason: Some(reason.into()),
        }
    }

    /// Builds a result for an evaluation blocked by missing resources.
    #[must_use]
    pub fn blocked(scenario: ScenarioId, reason: impl Into<String>) -> Self {
        Self {
            scenario,
            outcome: Outcome::Blocked,
            differences: Vec::new(),
            reason: Some(reason.into()),
        }
    }

    /// Builds a result refusing to evaluate a non-pinned oracle reference.
    #[must_use]
    pub fn stale(scenario: ScenarioId, reason: impl Into<String>) -> Self {
        Self {
            scenario,
            outcome: Outcome::Stale,
            differences: Vec::new(),
            reason: Some(reason.into()),
        }
    }

    /// Reports whether the result is a clean pass.
    #[must_use]
    pub fn is_pass(&self) -> bool {
        self.outcome == Outcome::Pass
    }
}

/// Explicit comparator with declared normalizations.
///
/// The comparator is constructed with the exact normalization list and the
/// working-directory prefix of the capture. It never infers extra tolerance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceComparator {
    normalizations: Vec<Normalization>,
}

impl EvidenceComparator {
    /// Builds a comparator from the declared normalization list.
    #[must_use]
    pub fn new(normalizations: Vec<Normalization>) -> Self {
        Self { normalizations }
    }

    /// Returns the declared normalizations in application order.
    #[must_use]
    pub fn normalizations(&self) -> &[Normalization] {
        &self.normalizations
    }

    /// Applies only declared normalizations to a text channel of one capture.
    #[must_use]
    pub fn normalize_text(&self, text: &str, workdir: &str) -> String {
        let mut normalized = text.to_string();
        for normalization in &self.normalizations {
            normalized = match normalization {
                Normalization::Workdir => {
                    if workdir.is_empty() {
                        normalized
                    } else {
                        normalized.replace(workdir, "<WORKDIR>")
                    }
                }
                Normalization::Timestamps => replace_timestamps(&normalized),
            };
        }
        normalized
    }

    /// Compares expected and actual evidence and localizes every mismatch.
    #[must_use]
    pub fn compare(
        &self,
        expected: &ScenarioEvidence,
        actual: &ScenarioEvidence,
    ) -> ComparisonResult {
        let scenario = expected.scenario.id.clone();
        if expected.scenario.reference_commit != actual.scenario.reference_commit
            || expected.scenario.reference_digest != actual.scenario.reference_digest
        {
            return ComparisonResult::stale(
                scenario,
                "captured evidence belongs to a different oracle reference",
            );
        }

        let mut differences = Vec::new();
        if expected.steps.len() != actual.steps.len() {
            differences.push(Difference {
                location: "steps".to_string(),
                expected: expected.steps.len().to_string(),
                actual: actual.steps.len().to_string(),
            });
        }
        for (index, (expected_step, actual_step)) in
            expected.steps.iter().zip(actual.steps.iter()).enumerate()
        {
            let prefix = format!("step[{index}:{}]", expected_step.step);
            compare_scalar(
                &mut differences,
                &format!("{prefix}.exit_code"),
                &expected_step.exit_code.to_string(),
                &actual_step.exit_code.to_string(),
            );
            compare_lines(
                &mut differences,
                &format!("{prefix}.stdout"),
                &self.normalize_text(&expected_step.stdout, &expected.workdir),
                &self.normalize_text(&actual_step.stdout, &actual.workdir),
            );
            compare_lines(
                &mut differences,
                &format!("{prefix}.stderr"),
                &self.normalize_text(&expected_step.stderr, &expected.workdir),
                &self.normalize_text(&actual_step.stderr, &actual.workdir),
            );
            compare_files(
                &mut differences,
                &prefix,
                self,
                expected,
                actual,
                expected_step,
                actual_step,
            );
            compare_lines(
                &mut differences,
                &format!("{prefix}.git_status"),
                &self.normalize_text(&expected_step.git_status, &expected.workdir),
                &self.normalize_text(&actual_step.git_status, &actual.workdir),
            );
        }

        if differences.is_empty() {
            ComparisonResult::pass(scenario)
        } else {
            ComparisonResult::fail(scenario, differences)
        }
    }
}

/// Refuses an evaluation whose scenario does not match the pinned oracle.
pub fn verify_reference(
    scenario: &ScenarioIdentity,
    lock_commit: &str,
    lock_digest: &str,
) -> Result<(), ComparisonResult> {
    if scenario.reference_commit == lock_commit && scenario.reference_digest == lock_digest {
        return Ok(());
    }
    Err(ComparisonResult::stale(
        scenario.id.clone(),
        format!(
            "scenario reference {} / {} differs from oracle.lock {} / {}",
            scenario.reference_commit, scenario.reference_digest, lock_commit, lock_digest
        ),
    ))
}

/// Identity of an executable involved in a compatibility run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutableIdentity {
    /// Resolved path of the executable that actually ran.
    pub path: String,
    /// SHA-256 digest of the executable file.
    pub sha256: String,
    /// Runtime observed for the executable, for example bun 1.3.13.
    pub runtime: String,
}

/// Receipt recorded for one compatibility execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReceipt {
    /// Scenario identity evaluated.
    pub scenario: ScenarioIdentity,
    /// Oracle executable that produced expected evidence.
    pub oracle: ExecutableIdentity,
    /// Candidate executable evaluated, when the run compares a candidate.
    pub candidate: Option<ExecutableIdentity>,
    /// Host operating system.
    pub os: String,
    /// Configuration profile description, for example fixture config digest.
    pub configuration_profile: String,
    /// Commands executed, each as an argv vector in step order.
    pub commands: Vec<Vec<String>>,
    /// Channels covered by the comparison.
    pub channels: Vec<String>,
    /// Path of the stored evidence directory.
    pub evidence_path: String,
    /// Classification of the run.
    pub outcome: Outcome,
    /// Explanation for non-pass outcomes.
    pub reason: Option<String>,
}

impl ExecutionReceipt {
    /// Builds a receipt that carries the result of a comparison.
    #[must_use]
    pub fn from_result(
        scenario: ScenarioIdentity,
        oracle: ExecutableIdentity,
        candidate: Option<ExecutableIdentity>,
        os: impl Into<String>,
        configuration_profile: impl Into<String>,
        commands: Vec<Vec<String>>,
        channels: Vec<String>,
        evidence_path: impl Into<String>,
        result: &ComparisonResult,
    ) -> Self {
        Self {
            scenario,
            oracle,
            candidate,
            os: os.into(),
            configuration_profile: configuration_profile.into(),
            commands,
            channels,
            evidence_path: evidence_path.into(),
            outcome: result.outcome,
            reason: result.reason.clone(),
        }
    }
}

fn compare_scalar(differences: &mut Vec<Difference>, location: &str, expected: &str, actual: &str) {
    if expected != actual {
        differences.push(Difference {
            location: location.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
        });
    }
}

fn compare_lines(differences: &mut Vec<Difference>, location: &str, expected: &str, actual: &str) {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let common = expected_lines.len().min(actual_lines.len());
    for index in 0..common {
        if expected_lines[index] != actual_lines[index] {
            differences.push(Difference {
                location: format!("{location}:L{}", index + 1),
                expected: expected_lines[index].to_string(),
                actual: actual_lines[index].to_string(),
            });
            return;
        }
    }
    if expected_lines.len() != actual_lines.len() {
        let line = common + 1;
        differences.push(Difference {
            location: format!("{location}:L{line}"),
            expected: expected_lines
                .get(common)
                .map_or("<missing>", |line| *line)
                .to_string(),
            actual: actual_lines
                .get(common)
                .map_or("<missing>", |line| *line)
                .to_string(),
        });
    }
}

fn compare_files(
    differences: &mut Vec<Difference>,
    prefix: &str,
    comparator: &EvidenceComparator,
    expected: &ScenarioEvidence,
    actual: &ScenarioEvidence,
    expected_step: &CapturedStep,
    actual_step: &CapturedStep,
) {
    for (path, expected_content) in &expected_step.files {
        match actual_step.files.get(path) {
            Some(actual_content) => compare_lines(
                differences,
                &format!("{prefix}.files[{path}]"),
                &comparator.normalize_text(expected_content, &expected.workdir),
                &comparator.normalize_text(actual_content, &actual.workdir),
            ),
            None => differences.push(Difference {
                location: format!("{prefix}.files[{path}]"),
                expected: "present".to_string(),
                actual: "missing".to_string(),
            }),
        }
    }
    for path in actual_step.files.keys() {
        if !expected_step.files.contains_key(path) {
            differences.push(Difference {
                location: format!("{prefix}.files[{path}]"),
                expected: "missing".to_string(),
                actual: "present".to_string(),
            });
        }
    }
}

/// Replaces date/time values with '<TIMESTAMP>' while keeping field names.
fn replace_timestamps(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = timestamp_end(bytes, index) {
            output.push_str("<TIMESTAMP>");
            index = end;
        } else {
            let ch = text[index..].chars().next().expect("valid char boundary");
            output.push(ch);
            index += ch.len_utf8();
        }
    }
    output
}

fn timestamp_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && is_token_byte(bytes[start - 1]) {
        return None;
    }
    if bytes.len() < start + 10 {
        return None;
    }
    if !is_digits(bytes, start, 4)
        || bytes[start + 4] != b'-'
        || !is_digits(bytes, start + 5, 2)
        || bytes[start + 7] != b'-'
        || !is_digits(bytes, start + 8, 2)
    {
        return None;
    }
    let mut end = start + 10;
    if bytes
        .get(end)
        .is_some_and(|byte| *byte == b'T' || *byte == b' ')
    {
        let time_start = end + 1;
        if bytes.len() >= time_start + 5
            && is_digits(bytes, time_start, 2)
            && bytes[time_start + 2] == b':'
            && is_digits(bytes, time_start + 3, 2)
        {
            end = time_start + 5;
            if bytes.len() >= end + 3 && bytes[end] == b':' && is_digits(bytes, end + 1, 2) {
                end += 3;
                if bytes
                    .get(end)
                    .is_some_and(|byte| *byte == b'.' || *byte == b',')
                {
                    let fraction_start = end + 1;
                    let mut fraction_end = fraction_start;
                    while fraction_end < bytes.len() && bytes[fraction_end].is_ascii_digit() {
                        fraction_end += 1;
                    }
                    if fraction_end > fraction_start {
                        end = fraction_end;
                    }
                }
            }
            if bytes.get(end) == Some(&b'Z') {
                end += 1;
            } else if bytes
                .get(end)
                .is_some_and(|byte| *byte == b'+' || *byte == b'-')
            {
                let sign = end;
                if bytes.len() >= sign + 6
                    && is_digits(bytes, sign + 1, 2)
                    && bytes[sign + 3] == b':'
                    && is_digits(bytes, sign + 4, 2)
                {
                    end = sign + 6;
                }
            }
        }
    }
    if bytes.get(end).is_some_and(|byte| is_token_byte(*byte)) {
        return None;
    }
    Some(end)
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

fn is_digits(bytes: &[u8], start: usize, len: usize) -> bool {
    bytes
        .get(start..start + len)
        .is_some_and(|slice| slice.iter().all(u8::is_ascii_digit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> ScenarioIdentity {
        ScenarioIdentity {
            id: ScenarioId::new("create-view-edit"),
            reference_commit: "236629be15381f6c3694026854d6e53441b2280c".to_string(),
            reference_digest: "90aded".to_string(),
            fixture: "compat/fixtures/minimal-project".to_string(),
            steps: vec!["create".to_string()],
            normalizations: vec!["workdir".to_string(), "timestamps".to_string()],
        }
    }

    fn step() -> CapturedStep {
        let mut files = BTreeMap::new();
        files.insert(
            "backlog/tasks/task-1 - Demo.md".to_string(),
            "---\nid: TASK-1\ntitle: Demo\ncreated_date: '2026-12-16T20:43:31Z'\n---\n\nStatus: To Do\n".to_string(),
        );
        CapturedStep {
            step: "create".to_string(),
            exit_code: 0,
            stdout: "File: /tmp/a/backlog/tasks/task-1 - Demo.md\nTask TASK-1 - Demo\nCreated: 2026-12-16 20:43 (UTC)\n".to_string(),
            stderr: String::new(),
            files,
            git_status: "?? backlog/tasks/task-1 - Demo.md\n".to_string(),
        }
    }

    fn evidence(step: CapturedStep) -> ScenarioEvidence {
        ScenarioEvidence {
            scenario: scenario(),
            workdir: "/tmp/a".to_string(),
            steps: vec![step],
        }
    }

    fn actual_evidence(step: CapturedStep) -> ScenarioEvidence {
        ScenarioEvidence {
            scenario: scenario(),
            workdir: "/tmp/b".to_string(),
            steps: vec![step],
        }
    }

    fn comparator() -> EvidenceComparator {
        EvidenceComparator::new(vec![Normalization::Workdir, Normalization::Timestamps])
    }

    #[test]
    fn passes_when_only_declared_workdir_and_timestamps_differ() {
        let mut other = step();
        other.stdout = other.stdout.replace("/tmp/a", "/tmp/b");
        other.stdout = other.stdout.replace("2026-12-16 20:43", "2026-12-17 21:44");
        other.files.insert(
            "backlog/tasks/task-1 - Demo.md".to_string(),
            other.files["backlog/tasks/task-1 - Demo.md"]
                .replace("2026-12-16T20:43:31Z", "2026-12-17T21:44:32Z"),
        );
        let result = comparator().compare(&evidence(step()), &actual_evidence(other));
        assert_eq!(result.outcome, Outcome::Pass, "{result:?}");
        assert!(result.differences.is_empty());
    }

    #[test]
    fn fails_on_changed_task_id_with_stdout_location() {
        let mut changed = step();
        changed.stdout = changed.stdout.replace("TASK-1", "TASK-2");
        let result = comparator().compare(&evidence(step()), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        let diff = result
            .differences
            .iter()
            .find(|diff| diff.location.contains(".stdout:"))
            .expect("stdout difference");
        assert_eq!(diff.location, "step[0:create].stdout:L2");
        assert!(diff.expected.contains("TASK-1"));
        assert!(diff.actual.contains("TASK-2"));
    }

    #[test]
    fn fails_on_reordered_output_lines() {
        let mut changed = step();
        changed.stdout = "Task TASK-1 - Demo\nFile: /tmp/a/backlog/tasks/task-1 - Demo.md\nCreated: 2026-12-16 20:43 (UTC)\n".to_string();
        let result = comparator().compare(&evidence(step()), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        assert_eq!(result.differences[0].location, "step[0:create].stdout:L1");
    }

    #[test]
    fn fails_on_changed_significant_field_in_file() {
        let mut changed = step();
        changed.files.insert(
            "backlog/tasks/task-1 - Demo.md".to_string(),
            changed.files["backlog/tasks/task-1 - Demo.md"]
                .replace("Status: To Do", "Status: Done"),
        );
        let result = comparator().compare(&evidence(step()), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        let diff = &result.differences[0];
        assert_eq!(
            diff.location,
            "step[0:create].files[backlog/tasks/task-1 - Demo.md]:L7"
        );
        assert!(diff.expected.contains("Status: To Do"));
        assert!(diff.actual.contains("Status: Done"));
    }

    #[test]
    fn fails_on_changed_error_message_in_stderr() {
        let mut expected = step();
        expected.stderr = "error: task TASK-1 cannot be archived\n".to_string();
        let mut changed = expected.clone();
        changed.stderr = "error: task TASK-1 archived\n".to_string();
        let result = comparator().compare(&evidence(expected), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        let diff = &result.differences[0];
        assert_eq!(diff.location, "step[0:create].stderr:L1");
        assert!(diff.expected.contains("cannot be archived"));
        assert!(diff.actual.contains("archived"));
    }

    #[test]
    fn fails_on_changed_exit_code() {
        let mut changed = step();
        changed.exit_code = 1;
        let result = comparator().compare(&evidence(step()), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        assert_eq!(result.differences[0].location, "step[0:create].exit_code");
    }

    #[test]
    fn fails_on_changed_git_status() {
        let mut changed = step();
        changed.git_status = "?? backlog/tasks/other.md\n".to_string();
        let result = comparator().compare(&evidence(step()), &evidence(changed));
        assert_eq!(result.outcome, Outcome::Fail);
        assert_eq!(
            result.differences[0].location,
            "step[0:create].git_status:L1"
        );
    }

    #[test]
    fn timestamp_normalization_keeps_field_names_and_identifiers() {
        let comparator = comparator();
        let normalized = comparator.normalize_text(
            "Task TASK-2026-12-16\nCreated: 2026-12-16 20:43 (UTC)\nid: 2026-12-16T20:43:31Z\n",
            "/tmp/a",
        );
        assert_eq!(
            normalized,
            "Task TASK-2026-12-16\nCreated: <TIMESTAMP> (UTC)\nid: <TIMESTAMP>\n"
        );
    }

    #[test]
    fn reference_mismatch_is_stale_and_never_pass() {
        let scenario = scenario();
        let result = verify_reference(&scenario, "other", "90aded");
        let result = result.expect_err("mismatched reference must be refused");
        assert_eq!(result.outcome, Outcome::Stale);
        assert!(result.reason.unwrap_or_default().contains("differs"));
        assert!(verify_reference(
            &scenario,
            &scenario.reference_commit,
            &scenario.reference_digest
        )
        .is_ok());
    }

    #[test]
    fn outcome_vocabulary_is_explicit_and_distinct() {
        assert_eq!(Outcome::Pass.as_str(), "PASS");
        assert_eq!(Outcome::Fail.as_str(), "FAIL");
        assert_eq!(Outcome::Blocked.as_str(), "BLOCKED");
        assert_eq!(Outcome::NotRun.as_str(), "NOT_RUN");
        assert_eq!(Outcome::Stale.as_str(), "STALE");
        let id = ScenarioId::new("scenario");
        assert_eq!(
            ComparisonResult::blocked(id.clone(), "missing").outcome,
            Outcome::Blocked
        );
        assert_eq!(
            ComparisonResult::not_run(id.clone(), "skipped").outcome,
            Outcome::NotRun
        );
        assert_eq!(ComparisonResult::stale(id, "drift").outcome, Outcome::Stale);
    }

    #[test]
    fn receipt_records_identity_runtime_config_and_outcome() {
        let scenario = scenario();
        let result = ComparisonResult::pass(scenario.id.clone());
        let receipt = ExecutionReceipt::from_result(
            scenario,
            ExecutableIdentity {
                path: "lab/oracle-bin/backlog-oracle-236629be".to_string(),
                sha256: "16d9".to_string(),
                runtime: "bun 1.3.13".to_string(),
            },
            Some(ExecutableIdentity {
                path: "target/release/hodei-boards".to_string(),
                sha256: "candidate".to_string(),
                runtime: "native rust".to_string(),
            }),
            "Linux test",
            "fixture config sha256 3f80",
            vec![vec!["task".to_string(), "create".to_string()]],
            vec!["stdout".to_string(), "files".to_string()],
            "compat/evidence/run",
            &result,
        );
        assert_eq!(receipt.outcome, Outcome::Pass);
        assert_eq!(receipt.oracle.runtime, "bun 1.3.13");
        assert!(receipt.candidate.is_some());
        assert_eq!(receipt.commands[0][0], "task");
        assert_eq!(
            receipt.scenario.reference_commit,
            "236629be15381f6c3694026854d6e53441b2280c"
        );
    }
}
