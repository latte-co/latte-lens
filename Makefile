SHELL := /bin/bash

# Auto-enable sccache if installed; CI/dev environments without it are unaffected
SCCACHE := $(shell command -v sccache 2>/dev/null)
ifneq ($(SCCACHE),)
export RUSTC_WRAPPER := sccache
endif

CARGO ?= cargo
PYTHON ?= python3
UT_COVERAGE_MIN ?= 93
E2E_COVERAGE_MIN ?= 85
UT_COVERAGE_IGNORE_REGEX ?= /(app|content_safety|git|main|repo_graph|runtime|tree|ui)\.rs$$
E2E_COVERAGE_IGNORE_REGEX ?= (/crates/latte-term-test/|/preview/|/(clipboard|content_safety|diff|git|headless|preview|repo_graph|runtime|search|system_preview|text_layout|tree)\.rs$$)
E2E_COVERAGE_TARGET_DIR ?= target/llvm-cov-e2e
BINARY := latte-lens
E2E_ARTIFACT_DIR ?= target/e2e-artifacts
# Rust PTY E2E failure SVGs land beside the Python harness artifacts so CI uploads both.
TERM_HARNESS_ARTIFACT_DIR ?= $(E2E_ARTIFACT_DIR)/term-harness

.DEFAULT_GOAL := help

.PHONY: help setup fmt fmt-check check lint test test-term-harness test-navigation-real installer-check script-test pages-build e2e-self-test e2e-files e2e-git e2e-search e2e-navigation e2e-tab-shell e2e coverage coverage-unit coverage-e2e coverage-html bench ci build release package package-smoke install clean

help: ## Show available commands
	@awk 'BEGIN {FS = ":.*## "; printf "Latte Lens engineering commands:\n\n"} /^[a-zA-Z0-9_-]+:.*## / {printf "  %-15s %s\n", $$1, $$2}' $(MAKEFILE_LIST)

setup: ## Install Rust components and the local coverage command
	rustup component add rustfmt clippy llvm-tools-preview
	cargo install cargo-llvm-cov --locked

fmt: ## Format Rust sources
	$(CARGO) fmt --all

fmt-check: ## Check Rust formatting without changing files
	$(CARGO) fmt --all --check

check: ## Type-check workspace, default, and --no-default-features configurations
	$(CARGO) check --workspace --all-targets --all-features --locked
	$(CARGO) check --all-targets --no-default-features --locked
	$(CARGO) check -p latte-term-test --all-targets --no-default-features --locked

lint: ## Run Clippy across the workspace with warnings denied
	$(CARGO) clippy --workspace --all-targets --all-features --locked -- -D warnings

test: ## Run workspace unit and integration tests
	LATTE_E2E_ARTIFACT_DIR='$(TERM_HARNESS_ARTIFACT_DIR)' $(CARGO) test --workspace --all-targets --all-features --locked
	$(CARGO) test -p latte-term-test --no-default-features --locked

test-term-harness: ## Run shared latte-term-test crate tests and Rust PTY E2E smoke
	$(CARGO) test -p latte-term-test --all-targets --all-features --locked
	$(CARGO) test -p latte-term-test --no-default-features --locked
	LATTE_E2E_ARTIFACT_DIR='$(TERM_HARNESS_ARTIFACT_DIR)' $(CARGO) test --locked --test e2e_pty_term_test

test-navigation-real: ## Run real framed-LSP and process-tree lifecycle journeys
	$(CARGO) test --locked --features navigation-test-support --test app_tui_integration production_spawner_runs_framed_definition_journey -- --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration cleanup_terminates_pipe_holding_descendant -- --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration ready_session_cleanup_terminates_exit_first_descendant -- --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration incompatible_position_encoding_forces_terminal_cleanup -- --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration repeated_real_crashes_back_off_and_fifth_failure_stops_spawning -- --exact --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration escaped_pipe_owner_is_quarantined_without_fake_cleanup_or_unbounded_drop -- --exact --nocapture
	$(CARGO) test --locked --features navigation-test-support --test lsp_process_integration distinct_session_keys_have_no_fixed_count_cap_and_reuse_identical_key -- --exact --nocapture

installer-check: ## Check the POSIX installer syntax
	sh -n install.sh

script-test: installer-check ## Run installer, Pages, and release automation tests
	$(PYTHON) -m unittest scripts/test_install.py scripts/test_install_windows.py scripts/test_generate_release_notes.py scripts/test_verify_release_package.py scripts/test_build_pages.py

pages-build: ## Build and verify the static GitHub Pages site under target/pages
	$(PYTHON) scripts/build_pages.py --out target/pages --check-links

e2e-self-test: ## Verify the PTY parser, sandbox, evidence, and cleanup harness
	$(PYTHON) scripts/e2e_tui.py --self-test

e2e-files: e2e-self-test ## Exercise Files navigation and refresh through the production TUI
	$(CARGO) build --locked
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario files --artifact-dir $(E2E_ARTIFACT_DIR)

e2e-git: e2e-self-test ## Exercise Git Changes and diff journeys through the production TUI
	$(CARGO) build --locked
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario git-changes --artifact-dir $(E2E_ARTIFACT_DIR)

e2e-search: e2e-self-test ## Exercise file/text search and Preview find through the production TUI
	$(CARGO) build --locked
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario search-preview --artifact-dir $(E2E_ARTIFACT_DIR)

e2e-navigation: e2e-self-test ## Exercise configured and unavailable code navigation
	$(CARGO) build --locked
	$(CARGO) build --locked --features navigation-test-support --bin latte-lens-lsp-test-helper
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario code-navigation --artifact-dir $(E2E_ARTIFACT_DIR)

e2e-tab-shell: e2e-self-test ## Exercise tab open/switch/close and ⌘P palette
	$(CARGO) build --locked
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario tab-shell --artifact-dir $(E2E_ARTIFACT_DIR)

e2e: e2e-self-test ## Build and run every production TUI scenario
	$(CARGO) build --locked
	$(CARGO) build --locked --features navigation-test-support --bin latte-lens-lsp-test-helper
	$(PYTHON) scripts/e2e_tui.py target/debug/$(BINARY) --scenario all --artifact-dir $(E2E_ARTIFACT_DIR)

coverage: coverage-unit coverage-e2e ## Enforce UT and production PTY E2E coverage floors
	rm -rf target/llvm-cov-target target/llvm-cov-e2e coverage lcov.info

coverage-unit: ## Enforce 93% line coverage for the direct unit-test responsibility surface
	@command -v cargo-llvm-cov >/dev/null 2>&1 || { echo "cargo-llvm-cov is missing; run 'make setup'"; exit 1; }
	$(CARGO) llvm-cov --workspace --all-features --lib --bins --locked \
		--ignore-filename-regex '$(UT_COVERAGE_IGNORE_REGEX)' \
		--fail-under-lines $(UT_COVERAGE_MIN)

coverage-e2e: e2e-self-test ## Enforce 85% line coverage for the production PTY interaction surface
	@command -v cargo-llvm-cov >/dev/null 2>&1 || { echo "cargo-llvm-cov is missing; run 'make setup'"; exit 1; }
	CARGO='$(CARGO)' PYTHON='$(PYTHON)' BINARY='$(BINARY)' \
		E2E_COVERAGE_MIN='$(E2E_COVERAGE_MIN)' \
		E2E_COVERAGE_IGNORE_REGEX='$(E2E_COVERAGE_IGNORE_REGEX)' \
		E2E_COVERAGE_TARGET_DIR='$(E2E_COVERAGE_TARGET_DIR)' \
		scripts/coverage-e2e.sh

coverage-html: ## Generate an HTML coverage report
	@command -v cargo-llvm-cov >/dev/null 2>&1 || { echo "cargo-llvm-cov is missing; run 'make setup'"; exit 1; }
	$(CARGO) llvm-cov --workspace --all-targets --all-features --locked --html
	@echo "Coverage report: target/llvm-cov/html/index.html"

bench: ## Run performance benchmarks
	$(CARGO) bench --locked

ci: fmt-check check lint test script-test e2e ## Run the same quality gate used by CI

build: ## Build a debug binary
	$(CARGO) build --locked

release: ## Build an optimized binary
	$(CARGO) build --release --locked

package: ## Build a release archive and SHA-256 checksum
	scripts/build-release.sh

package-smoke: package ## Build and verify the release archive contents and checksum
	$(PYTHON) scripts/verify-release-package.py "dist/*.tar.gz" --binary $(BINARY)

install: ## Install latte-lens from this checkout
	$(CARGO) install --path . --locked --force

clean: ## Remove generated build and package artifacts
	$(CARGO) clean
	rm -rf dist
