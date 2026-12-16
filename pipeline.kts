pipeline {
    stages {
        stage("compat") {
            sh("python3 compat/runner/run_compat.py self-test")
        }
        stage("contracts") {
            sh("cargo test --offline --quiet -p hodei-boards-core compat")
        }
    }
}
