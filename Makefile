# Everything CI runs is `make check`. Each target also works on its own.
RITA := target/release/rita
PY := python3

# Two build speeds, one output directory. Locally, `make` builds fast: the release profile with no
# LTO, many codegen units, incremental compilation and opt-level 1, laid over Cargo.toml through
# Cargo's CARGO_PROFILE_RELEASE_* variables. The binaries stay in target/release, so plugin
# manifests, the e2e harness and the scaffold check are unchanged. CI (GitHub sets CI=true) and
# `FULL=1` build with the full release profile from Cargo.toml: use it for a release and for perf
# trend numbers, which are only comparable with the baseline on a full build.
ifeq ($(or $(FULL),$(CI)),)
BUILD := fast
export CARGO_PROFILE_RELEASE_LTO := false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS := 256
export CARGO_PROFILE_RELEASE_INCREMENTAL := true
export CARGO_PROFILE_RELEASE_OPT_LEVEL := 1
else
BUILD := full
endif
# One e2e scenario or a few: `make e2e E2E=16-claude-code-status` (names that contain any word).
E2E ?=

.PHONY: setup build test e2e perf perf-trend perf-baseline perf-full-only lint fmt check quick conformance scaffold clean

# The test suites' build: with RITA_TEST_ENFORCE=1 it blocks again before 1.0.0, so enforcement stays
# tested. Releases are built without it (release.yml fails a binary that carries it).
TEST_FEATURES := --features rita-cli/test-enforce

setup: ## Check the toolchain. Nothing is installed system-wide and no service is started.
	@command -v cargo >/dev/null || { echo "setup: cargo is missing. Fix: install stable Rust (https://rustup.rs)."; exit 1; }
	@command -v cc >/dev/null || { echo "setup: no C toolchain (cc). Fix: Debian/Ubuntu \`sudo apt install build-essential\`, macOS \`xcode-select --install\` (CONTRIBUTING.md)."; exit 1; }
	@command -v $(PY) >/dev/null || { echo "setup: python3 is missing. Fix: install Python 3.11 or newer."; exit 1; }
	@$(PY) -c "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)" || { echo "setup: Python 3.11 or newer is needed."; exit 1; }
	@rustup component add rustfmt clippy >/dev/null 2>&1 || true
	cargo fetch --locked
	@echo "setup: ok ($$(rustc --version), $$($(PY) --version))"

build: ## The release binary, the example plugin and the conformance example (fast locally; FULL=1 or CI: full).
	@echo "build: $(BUILD) profile"
	cargo build --release --locked --workspace $(TEST_FEATURES)
	cargo build --release --locked -p rita-sdk --example conformance

test: build conformance ## Unit and integration tests, both SDKs, every plugin's scenarios.
	cargo test --release --locked --workspace $(TEST_FEATURES)
	$(PY) -m unittest discover -s sdk/python/tests
	$(RITA) test --all --no-cargo
	$(PY) -m unittest discover -s deploy/tests
	$(PY) -m unittest discover -s tests/install
	$(PY) -m unittest discover -s tools/tests
	$(PY) -m unittest discover -s tests/live/tests

conformance: build ## Both SDKs against the protocol cases; the schemas; a broken plugin must fail.
	$(PY) proto/conformance/run.py --schemas
	$(PY) proto/conformance/run.py -- $(PY) sdk/python/conformance_plugin.py
	$(PY) proto/conformance/run.py -- target/release/examples/conformance
	sdk/elixir/test.sh        # the Elixir SDK; prints SKIP when elixir is not installed
	@if $(PY) proto/conformance/run.py -- $(PY) proto/conformance/broken_plugin.py >/dev/null 2>&1; then \
		echo "conformance: the broken plugin passed, so the suite proves nothing"; exit 1; \
	else echo "conformance: the broken plugin fails, as it must"; fi

scaffold: build ## Every `rita plugin new` template builds and passes its own tests.
	tools/scaffold-check.sh

e2e: build ## The core loop against the real binary and daemon: zero plugins and `minimal`.
	$(PY) tests/e2e/run.py $(E2E)
	$(PY) tests/e2e/run.py --deploy single $(E2E)

perf: build ## Absolute budgets always; the 15% trend check vs baseline.json only on a quiet machine, full build.
	$(PY) tests/perf/run.py --self-test
ifeq ($(BUILD),fast)
	@echo "perf: fast local build, so only the budgets are checked; \`make perf FULL=1\` also runs the trend check."
	RITA_PERF_TREND=0 $(PY) tests/perf/run.py
else
	$(PY) tests/perf/run.py
endif

perf-trend: perf-full-only build ## Budgets and the trend check, whatever the load (RITA_PERF_TREND=1). Full build only.
	RITA_PERF_TREND=1 $(PY) tests/perf/run.py

perf-baseline: perf-full-only build ## Re-measure and rewrite the baseline. Commit it with the change that moved it.
	$(PY) tests/perf/run.py --update

perf-full-only:
ifeq ($(BUILD),fast)
	@echo "perf: the baseline was measured on a full build, so a fast build cannot be compared with it. Fix: add FULL=1."; exit 1
endif

lint: ## Formatting, clippy with warnings as errors, Python syntax, the ratchets.
	cargo fmt --all --check
	cargo clippy --release --locked --workspace --all-targets $(TEST_FEATURES) -- -D warnings
	$(PY) -m compileall -q sdk/python plugins tests tools proto deploy
	$(PY) tools/ratchets.py --self-test
	$(PY) tools/ratchets.py

fmt:
	cargo fmt --all

size: build ## The binary-size ceiling (tools/ratchets.json). Full builds only: a fast build is not what ships.
ifeq ($(BUILD),full)
	$(PY) tools/ratchets.py --binary target/release/rita
else
	@echo "size: skipped on a fast build (FULL=1 to check)"
endif

check: lint test scaffold e2e perf size ## Everything CI runs.
	@echo "check: ok"

live: build ## Opt-in, costs money: a real model through rita (tests/live). DEEPSEEK_API_KEY or ANTHROPIC_API_KEY; LIVE="--agent pi" for pi.
	$(PY) tests/live/run.py $(LIVE)

quick: lint test ## The inner loop: lint and tests, no scaffold, e2e or perf. Pair with `make e2e E2E=<name>`.
	@echo "quick: ok"

clean:
	cargo clean
