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
        // HDB-279 build-once: identity is never impact-omitted. This
        // stage deliberately has no selector gate: a dirty tree, a
        // cache recorded for another lock and an unknown SHA abort
        // the lane even when accredited pilot evidence would cover
        // the change. It builds the release binary exactly once with
        // cargo --locked --offline --target x86_64-unknown-linux-gnu
        // under the rust-toolchain.toml pin, verifies the embedded
        // revision/profile against clean HEAD and writes the receipt
        // under target/ (committed copy: compat/evidence/hdb-279/).
        // Later stages reuse this binary; they never rebuild identity.
        // The lane passes --expect-sha: $HDB279_EXPECT_SHA when set,
        // otherwise the HEAD resolved at lane start. That binds the
        // build to the revision the lane began with -- drift between
        // lane start and build aborts as unknown-sha. The lane
        // invents no external SHA it does not know; the unknown-SHA
        // negative itself is exercised through the CLI by
        // scripts/test_build_once.py.
        stage("build-once") {
            sh("set -eu; expected=\"\${HDB279_EXPECT_SHA:-\$(git rev-parse HEAD)}\"; python3 scripts/build_once.py --expect-sha \"\$expected\"")
            sh("python3 scripts/test_build_once.py")
        }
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
        // HDB-291: artifact signing and provenance, offline. The
        // test lane generates ephemeral cosign key pairs in
        // temporary directories (never in the repo), issues a
        // synthetic provenance through the real CLI pair and
        // checks the substitution, tamper, wrong-root and
        // vulnerability/exception negatives under a dead proxy.
        // The committed evidence provenance is re-verified in
        // provenance-only mode against the pinned trust root in
        // security/signing/ (artifact bytes are not committed;
        // the digest skip is declared in the verifier output).
        // No stage here touches the network: cargo-audit evidence
        // generation (--no-fetch) lives in the exercise runner,
        // and cosign signing uses an empty Sigstore config.
        // Production/KMS issuance is NOT_RUN (operator decision).
        stage("signing") {
            sh("python3 scripts/test_sign_artifacts.py")
            sh("python3 scripts/verify_provenance.py --provenance-only --provenance compat/evidence/hdb-291/provenance-binary.json --signature compat/evidence/hdb-291/provenance-binary.json.bundle.json")
            sh("python3 scripts/verify_provenance.py --provenance-only --provenance compat/evidence/hdb-291/provenance-package.json --signature compat/evidence/hdb-291/provenance-package.json.bundle.json")
            sh("python3 scripts/verify_provenance.py --provenance-only --provenance compat/evidence/hdb-291/provenance-oci.json --signature compat/evidence/hdb-291/provenance-oci.json.bundle.json")
        }
        // HDB-296: staging publish lane. Starts a real registry:2
        // container plus the Bearer token server on loopback
        // (publisher pull+push+delete scoped to hdb296/*, consumer
        // pull-only, both enforced by the registry), signs synthetic
        // artifacts through the HDB-291 CLI pair, publishes an
        // immutable candidate index and verifies it from the consumer
        // principal under a dead proxy. Negatives: identical retry is
        // a no-op, same version with a different hash aborts, a lost
        // signature blob aborts the consumer, an unknown index digest
        // aborts, a consumer-token publish is rejected (401) and GC
        // deletes only an orphan blob. Exit 2 (BLOCKED, stage fails)
        // when podman or the cached registry:2 image is unavailable;
        // nothing here contacts a network beyond loopback.
        stage("publish-staging") {
            sh("python3 scripts/test_publish_staging.py")
        }
        // HDB-300: channel promotion over the same staging registry.
        // The lane publishes synthetic candidates through the
        // HDB-291/296 lanes, then moves the rc/stable pointers with
        // scripts/promote_channel.py (registered approval, cosign
        // signature over the movement with an ephemeral exercise
        // key, release notes; the digest never changes, so nothing
        // is recompiled) and verifies every step from the pull-only
        // consumer through scripts/verify_channel.py. Negatives: a
        // prerelease rename aborts (a final candidate needs new
        // bytes), an untested digest aborts, promotion without
        // approval or signature aborts, a revoked promotion
        // restores the previous stable pointer, and a tampered
        // channel signature is rejected by the consumer. External
        // GitHub Releases/npm publication stays NOT_RUN (no
        // credentials); security/signing/ is untouched.
        stage("promote-channel") {
            sh("python3 scripts/test_promote_channel.py")
        }
        stage("compat") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite compat)\" || decision=\"HDB141-GATE suite=compat decision=run-full reason=gate-command-failed\"; echo \"HDB141 compat: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=compat decision=omit-justified reason=\"*) echo \"OMITTED compat: accredited pilot evidence already covers this suite\";; *) python3 compat/runner/run_compat.py self-test;; esac")
        }
        // HDB-308 (R9-01): offline integrity of the Studio harness —
        // forged-receipt, substituted-reference and GUI-label-drift
        // negatives plus verification of the committed receipt
        // self-hash and 138-case manifest binding. The full capture
        // run needs the external kit, the build-once binary and a
        // browser; its evidence lives in compat/evidence/hdb-308/
        // and is re-verified here by hash, never regenerated silently.
        stage("r9-01") {
            sh("python3 compat/runner/hdb308_receipt.py --self-test")
            sh("python3 compat/runner/hdb308_receipt.py --verify compat/evidence/hdb-308/receipt.json")
        }
        // HDB-309 (R9-02): offline integrity of the Studio frame harness —
        // forged-receipt, substituted-reference, destination-order and
        // region-drift negatives plus verification of the committed
        // receipt self-hash and manifest binding. The full capture and
        // keyboard-journey run needs the external kit, the build-once
        // binary and a browser; its evidence lives in
        // compat/evidence/hdb-309/ and is re-verified here by hash.
        stage("r9-02") {
            sh("python3 compat/runner/hdb309_receipt.py --self-test")
            sh("python3 compat/runner/hdb309_receipt.py --verify compat/evidence/hdb-309/receipt.json")
        }
        // HDB-335 (R9-28): global acceptance evidence over the
        // complete lot, COLLECTION only since HDB-355. Offline
        // integrity first (self-test negatives: forged receipt, each
        // AC3 negative uncaught, pixel budget break, missing inherited
        // edge/flat, NOT_RUN counted as parity, plus the HDB-347/HDB-355
        // evaluator negatives; all must flip the computed verdict to
        // FAIL), then the committed receipt self-hash plus verdict
        // recomputation. --verify exits 0 on an honest receipt even
        // when its verdict is FAIL, so a red receipt never blocks the
        // change-test stages below from collecting their results: the
        // promotion DECISION is the final "promotion" stage, which
        // runs --assert-pass and still BLOCKS the lane (exit 1) while
        // the computed verdict is not PASS. That block conserves the
        // R9-28 contract ("bloquear la aceptacion global si falla el
        // recorrido real"), never a repainted PASS. The committed
        // receipt verdict is FAIL by measurement (documented lot
        // deviations recomputed fresh over the single build-once
        // artifact), so promotion stays RED until those deviations
        // are closed by their owners and the 138-case run is refreshed.
        // The full 138-capture run is executed by the harness with
        // HDB344_BUILD_ONCE pointing at the build-once receipt; this
        // stage re-verifies its evidence by hash and recomputation.
        // HDB-344 re-ran the control over the corrected bundle-163
        // artifact (57 region budgets still fail, verdict FAIL by
        // measurement); the HDB-335 runner/evidence stay untouched as
        // the historical record of the bundle-158 run.
        stage("r9-28") {
            sh("python3 compat/runner/hdb344_receipt.py --self-test")
            sh("python3 compat/runner/hdb344_receipt.py --verify compat/evidence/hdb-344/receipt.json")
        }
        stage("contracts") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite contracts)\" || decision=\"HDB141-GATE suite=contracts decision=run-full reason=gate-command-failed\"; echo \"HDB141 contracts: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=contracts decision=omit-justified reason=\"*) echo \"OMITTED contracts: accredited pilot evidence already covers this suite\";; *) cargo test --locked --offline --quiet -p hodei-boards-core compat;; esac")
        }
        stage("workspace-tests") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite workspace-tests)\" || decision=\"HDB141-GATE suite=workspace-tests decision=run-full reason=gate-command-failed\"; echo \"HDB141 workspace-tests: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=workspace-tests decision=omit-justified reason=\"*) echo \"OMITTED workspace-tests: accredited pilot evidence already covers the full workspace suite\";; \"HDB141-GATE suite=workspace-tests decision=run-pilot-subset reason=\"*) echo \"NARROWED workspace-tests to the pilot subset\"; cargo test --locked --offline -p hodei-boards --test task_edit_command --test task_content_edit --test cli;; *) cargo test --locked --offline --workspace;; esac")
        }
        // HDB-279: build-once already compiled the release binary
        // exactly once. This stage never invokes cargo build again;
        // run-full only proves the build-once artifact exists and
        // reports its digest. A missing artifact fails the lane.
        stage("release-build") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite release-build)\" || decision=\"HDB141-GATE suite=release-build decision=run-full reason=gate-command-failed\"; echo \"HDB141 release-build: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=release-build decision=omit-justified reason=\"*) echo \"OMITTED release-build: accredited pilot evidence already covers this suite\";; *) set -eu; bin=\"\$(cargo metadata --locked --offline --format-version 1 --no-deps | jq -r .target_directory)/x86_64-unknown-linux-gnu/release/hodei-boards\"; test -f \"\$bin\"; echo \"REUSED build-once artifact \$bin sha256=\$(sha256sum \"\$bin\" | cut -d' ' -f1)\";; esac")
        }
        stage("binary-identity") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite binary-identity)\" || decision=\"HDB141-GATE suite=binary-identity decision=run-full reason=gate-command-failed\"; echo \"HDB141 binary-identity: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=binary-identity decision=omit-justified reason=\"*) echo \"OMITTED binary-identity: accredited pilot evidence already covers this suite\";; *) set -eu; bin=\"\$(cargo metadata --locked --offline --format-version 1 --no-deps | jq -r .target_directory)/x86_64-unknown-linux-gnu/release/hodei-boards\"; \"\$bin\" --version; \"\$bin\" --help;; esac")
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
        // HDB-285: single OCI definition (deploy/oci/Dockerfile)
        // built from the build-once binary staged by the checker,
        // which also probes metadata, explicit bootstrap, partial
        // state refusal, read-only root and SIGTERM. Podman here;
        // the same Dockerfile builds unchanged with Docker.
        stage("ops-image") {
            sh("decision=\"\$(python3 scripts/impact_select.py gate --suite ops-image)\" || decision=\"HDB141-GATE suite=ops-image decision=run-full reason=gate-command-failed\"; echo \"HDB141 ops-image: \$decision\"; case \"\$decision\" in \"HDB141-GATE suite=ops-image decision=omit-justified reason=\"*) echo \"OMITTED ops-image: accredited pilot evidence already covers this suite\";; *) set -eu; bin=\"\$(cargo metadata --locked --offline --format-version 1 --no-deps | jq -r .target_directory)/x86_64-unknown-linux-gnu/release/hodei-boards\"; python3 scripts/oci_image_check.py --binary \"\$bin\" --runner podman --tag hodei-boards:0.1.0;; esac")
        }
        // HDB-355: promotion DECISION, last by construction. Every
        // collection and change-test stage above has already run and
        // recorded its results; only now does --assert-pass block the
        // lane (exit 1) while the recomputed global verdict is not
        // PASS (FAIL budgets, INVALID/ineligible format or NOT_RUN
        // parity all block, HDB-347 rejection conserved). A red
        // receipt therefore blocks promotion without ever hiding
        // change-test results behind it. No impact gate: identity is
        // never omitted, exactly as the former r9-28 assert behaved.
        stage("promotion") {
            sh("python3 compat/runner/hdb344_receipt.py --assert-pass compat/evidence/hdb-344/receipt.json")
        }
    }
}
