#!/usr/bin/env bash
set -euo pipefail

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

cargo_command=${CARGO:-cargo}
python_command=${PYTHON:-python3}
binary=${BINARY:-latte-lens}
minimum=${E2E_COVERAGE_MIN:-85}
ignore_regex=${E2E_COVERAGE_IGNORE_REGEX:-'(/crates/latte-term-test/|/agent/|/bin/agent_observability_harness\.rs$|/(clipboard|content_safety|diff|git|preview|repo_graph|runtime|search|text_layout|tree)\.rs$)'}
target_dir=${E2E_COVERAGE_TARGET_DIR:-target/llvm-cov-e2e}
helper_target_dir=$repo_root/target

case "$target_dir" in
  /*) ;;
  *) target_dir="$repo_root/$target_dir" ;;
esac
target_dir=$("$python_command" -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).resolve())' "$target_dir")
helper_target_dir=$("$python_command" -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).resolve())' "$helper_target_dir")
if [[ "$target_dir" == "$helper_target_dir" ]]; then
  echo "E2E_COVERAGE_TARGET_DIR must not resolve to the non-instrumented helper target: $helper_target_dir" >&2
  exit 2
fi

# Keep the deterministic LSP peer outside the instrumented production target.
# A clean coverage checkout still needs the helper journeys to be self-contained.
CARGO_TARGET_DIR=$helper_target_dir \
  "$cargo_command" build --locked --features navigation-test-support \
  --bin latte-lens-lsp-test-helper
export CARGO_TARGET_DIR=$target_dir

env_file=$(mktemp "${TMPDIR:-/tmp}/latte-lens-coverage-env.XXXXXX")
trap 'rm -f "$env_file"' EXIT

"$cargo_command" llvm-cov clean --workspace
"$cargo_command" llvm-cov show-env --sh >"$env_file"
# cargo-llvm-cov owns this generated environment and quotes every exported value.
# shellcheck disable=SC1090
source "$env_file"

"$cargo_command" build --locked
"$python_command" scripts/e2e_tui.py \
  "$CARGO_TARGET_DIR/debug/$binary" \
  --scenario all \
  --artifact-dir "$CARGO_TARGET_DIR/e2e-artifacts"
# Exercise every final-binary CLI branch as part of the process-level profile.
# The live Hook case accepts an idempotent metadata fallback when coverage
# instrumentation consumes the fixed 5 ms ACK budget.
# Run all integration tests (not just cli_e2e) so that headless App, LSP
# process, git, tree, and repo graph tests all contribute to the E2E profile.
"$cargo_command" test --all-features --locked --tests
"$cargo_command" build --locked --features agent-observability-harness \
  --bin latte-lens-agent-harness
"$python_command" scripts/agent_e2e_tui.py \
  "$CARGO_TARGET_DIR/debug/latte-lens-agent-harness" \
  --artifact-dir "$CARGO_TARGET_DIR/e2e-artifacts/agent"
"$cargo_command" llvm-cov report \
  --ignore-filename-regex "$ignore_regex" \
  --fail-under-lines "$minimum"
