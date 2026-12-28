pipeline {
    stages {
        // HDB-126: impact selection in shadow mode. The selector explains
        // why each suite would be selected for the current change and
        // assesses compilation-cache compatibility; every stage below
        // still runs, so nothing is omitted without shadow evidence
        // compared against the full suite. Unknown, shared-contract and
        // configuration changes always widen to broad coverage.
        stage("impact-selection") {
            sh("python3 scripts/impact_select.py plan --shadow")
            sh("python3 scripts/test_impact_select.py")
            // HDB-128: new-debt warning beside the shadow selector.
            // Static scan of the CLI-edit pilot and the capability
            // catalog: legacy debt in debt-baseline.json is reported
            // but never fails; only NEW blocking findings fail (an
            // announced capability without handler, duplicated
            // declarations, or growth of a known-expensive pattern).
            // Size/timing noise stays advisory. No compilation is
            // repeated. Rule retirement: scripts/debt-warn.md.
            sh("python3 scripts/test_debt_warn.py")
            sh("python3 scripts/debt_warn.py check")
        }
        stage("compat") {
            sh("python3 compat/runner/run_compat.py self-test")
        }
        stage("contracts") {
            sh("cargo test --offline --quiet -p hodei-boards-core compat")
        }
        stage("workspace-tests") {
            sh("cargo test --offline --workspace")
        }
        stage("release-build") {
            sh("cargo build --offline --release")
        }
        stage("binary-identity") {
            sh("set -eu; bin=\"$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards\"; \"\$bin\" --version; \"\$bin\" --help")
        }
        stage("ops-chart") {
            sh("helm lint deploy/helm/hodei-boards")
            sh("helm template hodei-boards deploy/helm/hodei-boards --namespace hodei-boards > /tmp/hodei-boards-rendered.yaml && grep -q 'kind: Deployment' /tmp/hodei-boards-rendered.yaml && grep -q 'kind: NetworkPolicy' /tmp/hodei-boards-rendered.yaml")
        }
        stage("ops-image") {
            sh("set -eu; stage_dir=$(mktemp -d); cp \"$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards\" \"\$stage_dir/hodei-boards\"; podman build -f deploy/oci/Dockerfile.runtime -t hodei-boards:0.1.0 \"\$stage_dir\"; rm -rf \"\$stage_dir\"")
        }
    }
}
