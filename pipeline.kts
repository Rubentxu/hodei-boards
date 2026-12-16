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
    }
}
