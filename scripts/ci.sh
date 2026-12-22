#!/bin/sh
# Everything CI checks. Needs a running Postgres; see SECRET_TEST_ADMIN_URL in
# crates/secret-db/src/testing.rs. Independent checks run side by side.
set -eu
cd "$(dirname "$0")/.."

if [ ! -x .tools/bin/cargo-audit ]; then
    cargo install cargo-audit --locked --root .tools
fi

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT

cargo fmt --all --check >"$logs/fmt" 2>&1 & fmt=$!
.tools/bin/cargo-audit audit --deny warnings >"$logs/audit" 2>&1 & audit=$!
# These share the build directory's lock, so they run in turn.
{
    cargo clippy --workspace --all-targets --locked -- -D warnings &&
    cargo test --workspace --locked --no-run
} >"$logs/build" 2>&1 & build=$!

failed=0
wait $fmt || { failed=1; echo "--- formatting failed"; cat "$logs/fmt"; }
wait $audit || { failed=1; echo "--- dependency audit failed"; cat "$logs/audit"; }
if wait $build; then
    # Already built, so each crate's tests can run side by side. Each test has
    # its own database.
    crates=$(ls crates)
    for crate in $crates; do
        { cargo test --locked --no-fail-fast -p "$crate" >"$logs/test-$crate" 2>&1 &&
            touch "$logs/passed-$crate"; } &
    done
    wait
    for crate in $crates; do
        if [ -e "$logs/passed-$crate" ]; then
            echo "$crate: $(grep -c '^test .* ok$' "$logs/test-$crate" || true) tests passed"
        else
            failed=1; echo "--- $crate tests failed"; cat "$logs/test-$crate"
        fi
    done
else
    failed=1; echo "--- build or clippy failed"; cat "$logs/build"
fi
if [ $failed -eq 0 ]; then echo "All checks passed."; fi
exit $failed
