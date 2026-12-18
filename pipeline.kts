pipeline {
    stages {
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
