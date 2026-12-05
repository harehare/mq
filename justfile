set working-directory := '.'

export RUST_BACKTRACE := "1"

# Run the CLI with the provided arguments
run *args:
    cargo run -- {{args}}

# Start the web playground development server
[working-directory: 'packages/mq-playground']
playground:
    pnpm run dev

# Start the Chrome extension development server
[working-directory: 'packages/mq-chrome-extension']
chrome-extension:
    pnpm run dev

# Run benchmarks using codspeed
[working-directory: 'crates/mq-lang']
bench: build-bench
    cargo codspeed run

# Run benchmarks locally
[working-directory: 'crates/mq-lang']
bench-local:
    cargo bench

# Build the project in release mode
build:
    MQ_FORBID_DEBUGGER=1 cargo build --release -p mq-run --bin mq
    cargo build --release -p mq-run --bin mq-dbg --features="debugger"
    cargo build --release -p mq-lsp
    cargo build --release -p mq-crawler -p mq-bench
    cargo build --release -p mq-test
    cargo build --release -p mq-check --features="cli"
    cargo build --release -p mq-lint --features="cli"
    cargo build --release -p mq-formatter

# Build for a specific target architecture
build-target target:
    MQ_FORBID_DEBUGGER=1 cargo build --release --target {{target}} -p mq-run --bin mq
    cargo build --release --target {{target}} -p mq-run --bin mq-dbg --features="debugger"
    cargo build --release --target {{target}} -p mq-lsp
    cargo build --release --target {{target}} -p mq-crawler -p mq-bench
    cargo build --release --target {{target}} -p mq-test
    cargo build --release --target {{target}} -p mq-check --features="cli"
    cargo build --release --target {{target}} -p mq-lint --features="cli"
    cargo build --release --target {{target}} -p mq-formatter

# Dumps Tarn bytecode for a query via mq-dbg, verifying debugger => debug-trace wiring.
# Example: just dump-bytecode '1 + 2'
dump-bytecode query:
    cargo run -p mq-run --bin mq-dbg --features="debugger" -- -C --dump-bytecode -I null '{{query}}'

# Profiles production Tarn bytecode without debugger-only boundaries. The profile changes
# dispatch cost, so use it to find hot instructions, not to measure elapsed time.
# Example: just vm-profile 'var i = 10000 | while(i > 0): i -= 1; | i'
vm-profile query:
    cargo run -p mq-run --bin mq --features="vm-profile" -- --vm-profile -I null '{{query}}'

# Build benchmarks with codspeed.
[working-directory: 'crates/mq-lang']
build-bench:
    cargo codspeed build

# Build WebAssembly package for web use (size-optimized, wasm only)
[working-directory: 'crates/mq-wasm']
build-wasm:
    CARGO_PROFILE_RELEASE_OPT_LEVEL=z wasm-pack build --release --target web --out-dir ../../packages/mq-web/mq-wasm
    rm ../../packages/mq-web/mq-wasm/README.md
    rm ../../packages/mq-web/mq-wasm/package.json

# Build mq-web package
[working-directory: 'packages/mq-web']
build-web: build-wasm
    pnpm run build

# Build the Chrome extension (loadable unpacked from .output/chrome-mv3)
[working-directory: 'packages/mq-chrome-extension']
build-chrome-extension:
    pnpm run build

# Build @mqlang/node package
[working-directory: 'crates/mq-wasm']
build-node-wasm:
    CARGO_PROFILE_RELEASE_OPT_LEVEL=z wasm-pack build --release --target nodejs --out-dir ../../packages/mq-nodejs/mq-wasm -- --no-default-features
    rm ../../packages/mq-nodejs/mq-wasm/README.md
    rm ../../packages/mq-nodejs/mq-wasm/package.json

# Build @mqlang/node package
[working-directory: 'packages/mq-nodejs']
build-node: build-node-wasm
    pnpm run build

# Run formatting
fmt:
    cargo fmt --all -- --check

# Check that crates/mq-lang .mq files are formatted (skipped if mq-fmt is not on PATH)
fmt-mq:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v mq-fmt >/dev/null; then
        cd crates/mq-lang && mq-fmt --check
    else
        echo "mq-fmt not found, skipping .mq format check"
    fi

# Regenerate the module table in docs/books/src/start/modules.md from docs/modules.json.
modules-table:
    cargo run -q -p mq-run --bin mq -- --allow-read --allow-write -I null -f scripts/modules_table.mq

# Run bundled mq tests through the Tarn bytecode VM.
test-mq:
    cargo run -p mq-test -- crates/mq-lang/builtin_tests.mq crates/mq-lang/modules/*_test.mq crates/mq-test/modules/*_test.mq

# Time bundled mq benches through the Tarn bytecode VM.
bench-mq:
    cargo run --release -p mq-bench -- crates/mq-lang/benches/mq_benches.mq

# Peak RSS of `mq` on generated Markdown: 2.7 MB of headings, links, lists and tables, and 0.8 MB of small blocks.
peak-rss:
    #!/usr/bin/env bash
    set -euo pipefail
    MQ_FORBID_DEBUGGER=1 cargo build -q --release -p mq-run --bin mq
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' EXIT
    awk 'BEGIN { for (i = 0; i < 12369; i++) printf "## Section %d\n\nSome *text* with a [link](https://example.com/%d \"t\") and `code` and **bold** words here.\n\n- item one [a](u%d)\n- item two\n  - nested **x**\n\n| a | b | c |\n|---|:-:|--:|\n| 1 | 2 | 3 |\n| x | y | z |\n\n", i, i, i }' > "$dir/mixed.md"
    awk 'BEGIN { for (i = 0; i < 35749; i++) printf "p%d\n\n- a\n\n# h%d\n\n", i, i }' > "$dir/small.md"
    if [[ "$(uname)" == Darwin ]]; then
        rss() { /usr/bin/time -l "$@" 2>&1 >/dev/null | awk '/maximum resident/ { printf "%.1f MB", $1 / 1048576 }'; }
    else
        rss() { /usr/bin/time -v "$@" 2>&1 >/dev/null | awk '/Maximum resident/ { printf "%.1f MB", $6 / 1024 }'; }
    fi
    for input in mixed small; do
        cp "$dir/$input.md" "$dir/update.md"
        echo "$input: . $(rss target/release/mq . "$dir/$input.md"), -U -i $(rss target/release/mq -U -i . "$dir/update.md"), -A sort $(rss target/release/mq -A sort "$dir/$input.md")"
    done

# Time mq-check per input and pipeline stage (divan).
bench-check:
    cargo bench -p mq-check --bench benchmark

# Step through the .mq test suite and check that runtime values fit the inferred types of `let` bindings.
test-conformance:
    cargo test --release -p mq-check --test runtime_conformance_test -- --ignored

# Fuzz the checker against the runtime: FUZZ_COUNT programs (default 5000), FUZZ_NOISE percent of
# sub-expressions with a wrong type (0 = all programs well typed), FUZZ_SEED.
fuzz-check:
    cargo test --release -p mq-check --test differential_fuzz_test -- --ignored --nocapture

# Call every native builtin with every argument type and list the calls that compute a value but are rejected by the checker (AUDIT_FUNCTION, AUDIT_TRIPLES).
audit-builtins:
    AUDIT_REPORT_ONLY=1 cargo test --release -p mq-check --test builtin_audit_test -- --ignored --nocapture

# Print the median time of each mq-check phase per input.
bench-check-phases:
    cargo run --release -p mq-check --example phase_profile

# Check -U round-trip fidelity against the GFM spec examples (fetches spec.txt over the network)
test-gfm-spec:
    cargo test -p mq-markdown --test gfm_roundtrip_fidelity -- --ignored --nocapture

# Render every example of the CommonMark, GFM and GFM extensions specs (fetches them over the network)
test-spec:
    cargo test -p mq-markdown --lib -- --ignored spec_examples
    cargo test -p mq-markdown --lib --features obsidian -- --ignored spec_examples

test-doc:
    cargo test --doc --workspace

# Run the `# =>` examples in the docs, README and `.mq` doc comments. Opt a block out with `<!-- doc-test: skip -->` on the line before its fence.
test-doc-examples:
    cargo run -p mq-test -- doc $(find docs/books/src -name '*.md') README.md crates/mq-test/README.md crates/mq-lang/builtin.mq crates/mq-lang/modules/*.mq

test-all-features:
    cargo nextest run --workspace --all-features

# Workspace dependencies enable `debugger`, which excludes the production bytecode cache.
# Test mq-lang separately to cover both Rc and Arc cache implementations.
test-lang-cached:
    cargo nextest run -p mq-lang --lib --features mqc
    cargo nextest run -p mq-lang --lib --features mqc,sync
    cargo nextest run -p mq-syntax --features cst
    cargo nextest run -p mq-syntax --features cst,sync

test-workspace:
    cargo nextest run --workspace

# Default-feature builds of the crates that gate code behind features, built without feature unification from the rest of the workspace.
test-default:
    cargo nextest run -p mq-lang -p mq-run

# Build each feature on its own (with dev-deps, so test code is covered) to catch missing cfg gates.
check-features partition="1/1":
    cargo hack check --workspace --exclude mq-wasm --each-feature --tests --keep-going --partition {{partition}}

# Smoke-run mq-run built without default features.
check-no-default-features:
    cargo run -q -p mq-run --no-default-features -- --help > /dev/null
    cargo run -q -p mq-run --no-default-features -- completion zsh > /dev/null

# Pairwise feature combinations of the crates with the most features.
check-features-powerset:
    cargo hack check -p mq-lang -p mq-run -p mq-syntax -p mq-markdown --feature-powerset --depth 2 --tests --keep-going

test: test-lang-cached test-workspace

# Lint and type check all tracked .mq files with the in-tree mq-lint/mq-check, run per directory so sibling modules resolve
lint-mq:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -q -p mq-lint -p mq-check --features mq-lint/cli,mq-check/cli
    bin="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/debug"
    status=0
    for dir in $(git ls-files '*.mq' | xargs -n1 dirname | sort -u); do
        files=$(git ls-files "$dir/*.mq" | grep -v "^$dir/.*/" | xargs -n1 basename)
        (cd "$dir" && "$bin/mq-lint" --min-severity error $files && "$bin/mq-check" $files) || status=1
    done
    exit $status

# Run formatting, linting and all tests
test-all: fmt fmt-mq lint-mq lint test-mq test-doc test-doc-examples test-all-features test-lang-cached test-default check-features check-no-default-features

# Run tests with code coverage reporting
test-cov:
    cargo llvm-cov --open --html --workspace --all-features --ignore-filename-regex 'crates/mq-(crawler|test|bench|wasm|dap|python|lsp/src/capabilities\.rs|repl/src/repl\.rs)'

# Run the FFI unit tests under Miri (nightly). Extra args go to cargo miri test, e.g. `-- values`
test-miri *args:
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test -p mq-ffi --lib {{args}}

# Run fuzzing tests (targets: interpreter, grammar, mqc, mqc_roundtrip, markdown, markdown_roundtrip, markdown_scaling, stdlib). Extra args go to cargo-fuzz, e.g. `-- -max_total_time=60`
test-fuzz target="interpreter" *args:
    #!/usr/bin/env sh
    set -eu
    if cargo +nightly -V >/dev/null 2>&1; then
        cargo +nightly fuzz run {{target}} {{args}}
    elif [ -n "${FUZZ_RUSTUP_TOOLCHAIN_BIN:-}" ]; then
        PATH="$FUZZ_RUSTUP_TOOLCHAIN_BIN:$PATH" cargo-fuzz run {{target}} {{args}}
    elif command -v rustup >/dev/null 2>&1; then
        PATH="$(dirname "$(rustup which --toolchain nightly cargo)"):$PATH" cargo-fuzz run {{target}} {{args}}
    else
        echo "error: a nightly Rust toolchain is required to fuzz; run 'rustup toolchain install nightly'" >&2
        exit 1
    fi

# Prove mq-lang and mq-syntax properties with Kani. Run manually: `cargo install --locked kani-verifier && cargo kani setup`.
kani *args:
    cargo kani -p mq-lang --features mqc {{args}}
    cargo kani -p mq-syntax {{args}}

# Prove mq-markdown properties with Kani.
kani-markdown *args:
    cargo kani -p mq-markdown {{args}}

# Run WebAssembly tests in Chrome (main thread and dedicated worker)
[working-directory: 'crates/mq-wasm']
test-wasm:
    wasm-pack test --chrome --headless
    wasm-pack test --chrome --headless -- --features test-in-worker

# Run formatter and linter
lint:
    cargo clippy  --all-targets --all-features --workspace -- -D clippy::all

# Check for unused dependencies
deps:
    cargo +nightly udeps

# Update documentation
docs:
  ./scripts/update_doc.sh

# Bump version for all crates (bump: major|minor|patch|X.Y.Z, default: patch)
bump-version bump="patch":
    cd scripts && ./bump_version.sh {{bump}}

# Publish crates
publish:
    cargo publish --workspace
