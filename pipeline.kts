pipeline {
    stages {
        // HDB-126 impact selection explains why each suite would run
        // or be skipped; HDB-141 makes that plan effective ONLY for
        // the accredited CLI-edit pilot. Every delivery stage below
        // first asks the selector gate for its suite:
        //   decision=omit-justified  -> the stage command is omitted
        //     because format-2 evidence bound to this exact change
        //     (base, candidate, fingerprint, selection, selector and
        //     environment) already accredits the suite positively.
        //     Omitting it is not skipping a delivery gate: that exact
        //     suite already passed for this exact change.
        //   decision=run-pilot-subset -> workspace-tests runs only
        //     the pilot edit binaries instead of the full workspace.
        //   decision=run-full / run-selected -> the stage runs its
        //     original command below, unchanged.
        // Any uncertainty returns immediately to full coverage:
        // absent or rejected evidence, provider failure, broad or
        // non-pilot plans, and binding mismatches all decide
        // run-full. Force the complete suite any time with
        // HDB141_FORCE_FULL=1. Evidence path: $HDB141_SHADOW_EVIDENCE,
        // else target/hdb141-evidence.json when present; absent
        // evidence simply executes everything.
        // Each guard anchors its case pattern at the start of the
        // gate line ("HDB141-GATE suite=... decision=... reason="*):
        // the reason embeds changed paths, so a crafted filename
        // such as decision=omit-justified.rs lands in the reason of
        // a run-full line and must never forge the decision token.
        stage("impact-selection") {
            sh("python3 scripts/impact_select.py plan --shadow")
            sh("python3 scripts/impact_select.py gate --suite workspace-tests")
            sh("python3 scripts/test_impact_select.py")
            sh("python3 scripts/test_impact_bench.py")
            // HDB-128/HDB-145: new-debt warning beside the shadow
            // selector. Static scan of the CLI-edit pilot and the
            // capability catalog over live code (comments, literals
            // and #[cfg(test)] fixtures are inert): legacy debt in
            // debt-baseline.json is reported but never fails; only
            // NEW blocking findings fail (an announced capability
            // without handler or duplicated declarations; a cost
            // regression only as measured by gate-cost metrics).
            // Textual/size/timing noise stays advisory, and check
            // runs no suite and never rewrites the baseline. Rule
            // retirement: scripts/debt-warn.md.
            sh("python3 scripts/test_debt_warn.py")
            sh("python3 scripts/debt_warn.py check")
            // HDB-277: pin the web bundle gate negatives (altered source
            // and removed license notice must both exit 1) plus the
            // positive rebuild, offline against the pinned oracle.
            sh("python3 scripts/test_rebuild_web_bundle.py")
        }
        // HDB-277: the embedded web bundle must rebuild byte-for-byte
        // from the pinned oracle plus the versioned patch series, and
        // carry its license notices (Backlog.md MIT, full Geist OFL and
        // the transitive JavaScript graph). The control exits non-zero
        // on any hash drift or missing license text; it reads only the
        // pinned local oracle checkout and never touches the network.
        stage("web-bundle") {
            sh("python3 scripts/rebuild_web_bundle.py --out-manifest - > /dev/null")
        }
        stage("compat") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite compat)\" || decision=\"HDB141-GATE suite=compat decision=run-full reason=gate-command-failed\"; echo \"HDB141 compat: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=compat decision=omit-justified reason=\"*) echo \"OMITTED compat: accredited pilot evidence already covers this suite\";; *) python3 compat/runner/run_compat.py self-test;; esac")
        }
        stage("contracts") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite contracts)\" || decision=\"HDB141-GATE suite=contracts decision=run-full reason=gate-command-failed\"; echo \"HDB141 contracts: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=contracts decision=omit-justified reason=\"*) echo \"OMITTED contracts: accredited pilot evidence already covers this suite\";; *) cargo test --offline --quiet -p hodei-boards-core compat;; esac")
        }
        stage("workspace-tests") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite workspace-tests)\" || decision=\"HDB141-GATE suite=workspace-tests decision=run-full reason=gate-command-failed\"; echo \"HDB141 workspace-tests: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=workspace-tests decision=omit-justified reason=\"*) echo \"OMITTED workspace-tests: accredited pilot evidence already covers the full workspace suite\";; \"HDB141-GATE suite=workspace-tests decision=run-pilot-subset reason=\"*) echo \"NARROWED workspace-tests to the pilot subset\"; cargo test --offline -p hodei-boards --test task_edit_command --test task_content_edit --test cli;; *) cargo test --offline --workspace;; esac")
        }
        stage("release-build") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite release-build)\" || decision=\"HDB141-GATE suite=release-build decision=run-full reason=gate-command-failed\"; echo \"HDB141 release-build: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=release-build decision=omit-justified reason=\"*) echo \"OMITTED release-build: accredited pilot evidence already covers this suite\";; *) cargo build --offline --release;; esac")
        }
        stage("binary-identity") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite binary-identity)\" || decision=\"HDB141-GATE suite=binary-identity decision=run-full reason=gate-command-failed\"; echo \"HDB141 binary-identity: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=binary-identity decision=omit-justified reason=\"*) echo \"OMITTED binary-identity: accredited pilot evidence already covers this suite\";; *) set -eu; bin=\"\$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards\"; \"\$bin\" --version; \"\$bin\" --help;; esac")
        }
        stage("ops-chart") {
            // Private-chart gate: strict lint, the alta / recuperacion /
            // pvc-existente renders with strict schema validation
            // (Recreate, claim retention and digest confirmed on the
            // render) and rejection of the nine invalid variants. The
            // script belongs to the chart consumer; a missing tool is
            // BLOCKED (exit 2), never a bare PASS.
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite ops-chart)\" || decision=\"HDB141-GATE suite=ops-chart decision=run-full reason=gate-command-failed\"; echo \"HDB141 ops-chart: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=ops-chart decision=omit-justified reason=\"*) echo \"OMITTED ops-chart: accredited pilot evidence already covers this suite\";; *) python3 deploy/helm/validate_chart.py;; esac")
        }
        stage("ops-image") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite ops-image)\" || decision=\"HDB141-GATE suite=ops-image decision=run-full reason=gate-command-failed\"; echo \"HDB141 ops-image: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=ops-image decision=omit-justified reason=\"*) echo \"OMITTED ops-image: accredited pilot evidence already covers this suite\";; *) set -eu; stage_dir=\$(mktemp -d); cp \"\$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/hodei-boards\" \"\$stage_dir/hodei-boards\"; podman build -f deploy/oci/Dockerfile.runtime -t hodei-boards:0.1.0 \"\$stage_dir\"; rm -rf \"\$stage_dir\";; esac")
        }
    }
}
