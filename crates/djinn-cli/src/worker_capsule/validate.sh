#!/usr/bin/env bash
# Run from the repository root. No installed application or real providers used.
set -euo pipefail
base="${XDG_CACHE_HOME:-$HOME/.cache}/agent-test-runs"
test -d "$base"
df -h -T "$base"
case "$(stat -f -c %T "$base")" in tmpfs|ramfs) exit 2 ;; esac
read -r free_blocks block_bytes < <(stat -f -c '%a %S' "$base")
test "$((free_blocks * block_bytes))" -gt 8589934592
if [[ -n "${DJINN_CAPSULE_OWNED_RUN:-}" ]]; then
    run="$DJINN_CAPSULE_OWNED_RUN"
    [[ "$run" == "$base"/arc0022.* && "${run#"$base"/}" != */* ]]
    test -d "$run" && test ! -L "$run" && test -f "$run/.owned-arc0022"
    test "$(stat -c %u "$run/.owned-arc0022")" = "$(id -u)"
else
    run="$(mktemp -d "$base/arc0022.XXXXXXXX")"
    touch "$run/.owned-arc0022"
fi
pid=''
cleanup() {
    rc=$?
    trap - EXIT INT TERM
    if [[ -n "$pid" ]]; then
        kill -TERM -- "-$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        # Cargo/test children belong exclusively to this new session/group.
        for unused in {1..100}; do
            kill -0 -- "-$pid" 2>/dev/null || break
            sleep 0.05
        done
        if kill -0 -- "-$pid" 2>/dev/null; then
            kill -KILL -- "-$pid" 2>/dev/null || true
            sleep 0.1
        fi
        if kill -0 -- "-$pid" 2>/dev/null; then
            printf 'Cleanup blocked: owned process group still exists; retaining %s\n' "$run" >&2
            exit 2
        fi
    fi
    if [[ "${DJINN_CAPSULE_RETAIN_TARGET:-0}" == 1 ]]; then
        printf 'Stopped owned debugging run retained for next focused validation: %s\n' "$run"
        du -sh "$run"
    elif rm -rf -- "$run"; then
        printf 'Verified owned run cleanup: %s\n' "$run"
    else
        printf 'Cleanup failed: %s\n' "$run" >&2
        exit 2
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$run/tmp" "$run/target"
export TMPDIR="$run/tmp" CARGO_TARGET_DIR="$run/target" DJINN_CAPSULE_TEST_DISK_ROOT="$run"
export OPENSSL_LIB_DIR=/usr/lib OPENSSL_INCLUDE_DIR=/usr/include OPENSSL_NO_VENDOR=1
export PKG_CONFIG_LIBDIR=/usr/lib/pkgconfig:/usr/share/pkgconfig
unset OPENSSL_DIR LD_LIBRARY_PATH RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CC CXX
export CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
if [[ "${DJINN_CAPSULE_LINT_ONLY:-0}" != 1 ]]; then
    setsid cargo test --offline --locked -p djinn-cli --bin djinn worker_capsule -- --test-threads=2 &
    pid=$!
    wait "$pid"
    if kill -0 -- "-$pid" 2>/dev/null; then
        printf 'Owned test group unexpectedly remains after wait\n' >&2
        exit 2
    fi
    pid=''
    setsid cargo test --offline --locked -p djinn-cli --test worker_capsule -- --test-threads=2 &
    pid=$!
    wait "$pid"
fi
# Keep the group identity through EXIT cleanup, including on test failure.
if [[ "${DJINN_CAPSULE_LINT:-0}" == 1 || "${DJINN_CAPSULE_LINT_ONLY:-0}" == 1 ]]; then
    if [[ -n "$pid" ]] && kill -0 -- "-$pid" 2>/dev/null; then exit 2; fi
    pid=''
    # New module, new integration target and narrow native transport method use
    # deny(warnings, clippy::all); unrelated pre-existing code is not rewritten.
    setsid cargo clippy --offline --locked -p djinn-cli --bin djinn --tests &
    pid=$!
    wait "$pid"
fi
