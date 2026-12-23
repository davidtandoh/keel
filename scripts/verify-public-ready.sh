#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

if (( $# > 1 )) || [[ $# == 1 && $1 != --standalone ]]; then
    printf 'Usage: %s [--standalone]\n' "$0" >&2
    exit 2
fi

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
# Optional private terms, one per line. The Cargo scan reads the same variable.
# Check the real path here because later steps scan a copy of this tree.
if [[ -n ${KEEL_PRIVATE_DENYLIST:-} ]]; then
    KEEL_PRIVATE_DENYLIST=$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$KEEL_PRIVATE_DENYLIST")
    export KEEL_PRIVATE_DENYLIST
    if [[ ! -f $KEEL_PRIVATE_DENYLIST || $KEEL_PRIVATE_DENYLIST == "$root/"* ]]; then
        printf 'KEEL_PRIVATE_DENYLIST must name a file outside the Keel source tree.\n' >&2
        exit 2
    fi
fi
# Respect the caller's scratch directory and never copy the workspace into itself.
scratch=$(cd -- "${TMPDIR:-/tmp}" && pwd -P)
if [[ "$scratch/" == "$root/"* ]]; then
    printf 'Choose a TMPDIR outside the Keel source tree.\n' >&2
    exit 2
fi
workspace=$(mktemp -d "$scratch/keel-public-ready.XXXXXXXX")
check=copy
cleanup() {
    local result=$?
    find "$workspace" -depth -delete
    if (( result != 0 )); then
        printf 'FAIL: Keel public readiness (%s)\n' "$check" >&2
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

mkdir "$workspace/source"
# Copy the working tree so the gate also checks changes before a commit.
tar -C "$root" --exclude=target --exclude=.git -cf - . |
    tar -C "$workspace/source" -xf -
cd "$workspace/source"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$workspace/target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
# Test binaries embed the copied manifest path. Keep their cache local to this run.
export CARGO_BUILD_BUILD_DIR="$workspace/build"

check='private references'
special_path=$(find . ! -type d ! -type f -print -quit)
if [[ -n "$special_path" ]]; then
    printf 'Expected only regular files and directories in the public tree\n' >&2
    exit 1
fi
# Split the patterns so the scanner can scan its own source. The Cargo test
# suite also runs the canonical private identifier and symlink checks.
estate_ref='\.\./''estate'
engine_ref='fleet-''ops/'
if grep -rilaE "$estate_ref|$engine_ref" .; then
    exit 1
else
    result=$?
    (( result == 1 )) || exit "$result"
fi

check='Markdown links'
# Include Markdown even in directories omitted from the temporary Cargo build.
(cd "$root" && python3 scripts/check_markdown_links.py "$@")
python3 -B tests/test_standalone_links.py

check='shell scripts'
find packaging scripts -type f -name '*.sh' -print0 > "$workspace/scripts"
while IFS= read -r -d '' script; do
    IFS= read -r shebang < "$script"
    case "$shebang" in
        '#!/bin/sh'|'#!/usr/bin/env sh') sh -n "$script" ;;
        '#!/bin/bash'|'#!/usr/bin/env bash') bash -n "$script" ;;
        *) printf 'Unsupported shell in %s\n' "$script" >&2; exit 1 ;;
    esac
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "$script"
    fi
done < "$workspace/scripts"
if ! command -v shellcheck >/dev/null 2>&1; then
    printf 'SKIP: ShellCheck unavailable\n'
fi

check='cargo fmt'
cargo fmt --check
check='cargo clippy'
cargo clippy --all-targets --locked -- -D warnings
check='cargo test and public-tree scan'
cargo test --locked

printf 'PASS: Keel public readiness\n'
