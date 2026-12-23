#!/usr/bin/env bash
# The merge gate. There is no GitHub Actions CI on pushes or PRs; this script is
# what "green" means before a merge.
#
# It forces the runner-like environment on purpose: during PR #23, eight green
# local passes missed a failure because a live Ollama sent tests down the live
# path. IONE_SKIP_LIVE=1 keeps every run on the skip path.
#
# Usage:
#   scripts/ci-mirror.sh              # everything except the browser suite
#   scripts/ci-mirror.sh --with-e2e   # add the Playwright suite
set -uo pipefail

cd "$(dirname "$0")/.."

WITH_E2E=0
[ "${1:-}" = "--with-e2e" ] && WITH_E2E=1

# ── Environment ───────────────────────────────────────────────────────────────
export CARGO_TERM_COLOR=always
export RUST_BACKTRACE=1
export SQLX_OFFLINE=true
export IONE_SKIP_LIVE=1
# The owner: suites migrate and write fixtures with it, and run the application as
# ione_app (tests/support/runtime_pool.rs).
export DATABASE_URL="${DATABASE_URL:-postgres://ione:ione@localhost:5433/ione}"

# If a live Ollama is reachable, say so — IONE_SKIP_LIVE=1 keeps this run on the
# skip path, but a bare `cargo test` in this shell would not.
ollama="${OLLAMA_BASE_URL:-http://localhost:11434}"
if curl -fsS --max-time 2 "$ollama" >/dev/null 2>&1; then
  echo "note: a live Ollama is reachable at $ollama."
  echo "      IONE_SKIP_LIVE=1 is forced here so this run takes the skip path."
fi

failed=()
step() {
  local name="$1"; shift
  echo "── $name"
  if ! "$@"; then
    failed+=("$name")
    echo "   FAILED: $name"
  fi
}

# ── fmt · clippy · check ──────────────────────────────────────────────────────
step "cargo fmt --check"    cargo fmt --all -- --check
step "cargo clippy"         cargo clippy --all-targets -- -D warnings
step "cargo check"          cargo check --all-targets
step "contract citations"   python3 scripts/check-contract-citations.py
step "migrations append-only" bash scripts/check-migrations-immutable.sh

# ── integration tests ─────────────────────────────────────────────────────────
step "unit tests"           cargo test --lib --bins
step "phase01_chat"         cargo test --test phase01_chat

# Serial, live DB. --include-ignored, not --ignored: the latter runs ONLY
# #[ignore]d tests, so a suite with no ignore-gated tests would run none.
suites="
  phase02_conversations phase03_workspaces phase04_nws_connector
  phase05_signals phase05b_rule_diagnostics phase06_critic phase07_routing
  phase08_auth phase09_delivery phase10_auto_exec phase11_mcp_server
  phase12_peer phase13_connectors phase13_demo phase14_bindings
  phase_event_layers phase_geojson_poll phase_map_layers phase_chart_aggregates
  phase_chart_peer phase_table phase_table_peer phase_document_panels
  phase_peer_token_refresh phase_push_ingress phase_rule_nested_field
  phase_workspace_patch phase_federation_hardening audit_export_integration
  auto_exec_governance_integration catalog_search_integration
  federation_hardening_regression_integration headless_provisioning_integration
  integration_oauth_roundtrip integration_peer_manifest integration_telemetry
  observability_capture_integration observability_push_integration
  observability_read_integration rbac_integration contract_api_routes
  contract_demo_workspace contract_errors contract_schema
  contract_v1_integration peer_credential_integration
  stub_peer_conformance_integration mcp_conformance_integration
  identity_broker_integration peer_ref_rendering_integration
  peer_lifecycle_e2e_integration credential_presentation_integration
  tool_allowlist_integration mcp_session_integration
  peer_join_followups_integration peer_projection_contract_integration
  whoami_and_error_mapping_integration rls_enforcement_integration
  health_ready_integration graceful_shutdown_integration
  list_limit_clamp_integration
"

echo "── integration suites ($(echo "$suites" | wc -w | tr -d ' '))"
for p in $suites; do
  if ! out="$(cargo test --test "$p" -- --include-ignored --test-threads=1 2>&1)"; then
    failed+=("$p")
    echo "=== $p FAILED"
    echo "$out" | grep -E '^---- |panicked at' | head -4
  else
    echo "=== $p $(echo "$out" | grep -E '^test result' | tail -1)"
  fi
done

step "release build"        cargo build --release --bin ione

# ── playwright e2e ────────────────────────────────────────────────────────────
if [ "$WITH_E2E" = 1 ]; then
  step "build server" cargo build --bin ione
  step "playwright" npm run test:e2e
else
  echo "── playwright e2e SKIPPED (pass --with-e2e to run it)"
fi

echo
if [ ${#failed[@]} -eq 0 ]; then
  echo "Merge gate: everything green."
  [ "$WITH_E2E" = 1 ] || echo "The Playwright suite did not run; pass --with-e2e before merging UI or browser-contract changes."
  exit 0
fi
echo "Merge gate: ${#failed[@]} failure(s): ${failed[*]}"
exit 1
