#!/bin/bash
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd -P)"
out="$root/build"
module_cache="${KEEL_SWIFT_MODULE_CACHE:-${TMPDIR:-/tmp}/keel-swift-module-cache}"
dry_run=false
app_only=false

usage() {
    printf 'Usage: %s [--dry-run] [--app-only] [--out-dir DIRECTORY]\n' "$0"
}

while (( $# )); do
    case "$1" in
        --dry-run) dry_run=true ;;
        --app-only) app_only=true ;;
        --out-dir)
            if [[ -z "${2:-}" || "$2" == --* ]]; then
                usage >&2
                exit 2
            fi
            out="$2"
            shift
            ;;
        --help|-h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done

run() {
    printf '%q ' "$@"
    printf '\n'
    if [[ "$dry_run" == false ]]; then
        "$@"
    fi
}

if [[ "$out" != /* ]]; then out="$PWD/$out"; fi
stage="$out/.KeelMenuBar-stage.$$"
app="$stage/KeelMenuBar.app"
target="$(uname -m)-apple-macosx13.0"

# Stage a fresh bundle so files from a previous build cannot enter the image.
run /usr/bin/plutil -lint "$root/Info.plist"
run mkdir -p "$out"
run mkdir "$stage"
run mkdir -p "$app/Contents/MacOS"
run /usr/bin/swiftc -swift-version 6 -O -framework AppKit -warnings-as-errors \
    -parse-as-library -target "$target" -module-cache-path "$module_cache" \
    "$root/Sources/KeelMenuBar.swift" -o "$app/Contents/MacOS/KeelMenuBar"
run cp "$root/Info.plist" "$app/Contents/Info.plist"
run /usr/bin/codesign --force --sign - "$app"
run /usr/bin/codesign --verify --strict "$app"

if [[ "$app_only" == false ]]; then
    run ln -s /Applications "$stage/Applications"
    trap 'if [[ "$dry_run" == false && -L "$stage/Applications" ]]; then unlink "$stage/Applications"; fi' EXIT
    run /usr/bin/hdiutil create -volname KeelMenuBar -srcfolder "$stage" \
        -format UDZO -ov "$out/KeelMenuBar.dmg"
    run unlink "$stage/Applications"
    trap - EXIT
fi

if [[ -e "$out/KeelMenuBar.app" || -L "$out/KeelMenuBar.app" ]]; then
    run mv "$out/KeelMenuBar.app" "$out/KeelMenuBar.app.$(date +%Y%m%d%H%M%S).$$.bak"
fi
run mv "$app" "$out/KeelMenuBar.app"
run rmdir "$stage"
