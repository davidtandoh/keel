#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C COPYFILE_DISABLE=1

usage() {
    printf 'Usage: %s [--ref HEAD] [--working-tree] --output <dir>\n' "$0" >&2
    exit 2
}

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
ref=HEAD
working_tree=false
output=
while (( $# )); do
    case "$1" in
        --ref) [[ -n ${2:-} && $2 != -* ]] || usage; ref=$2; shift 2 ;;
        --working-tree) working_tree=true; shift ;;
        --output) [[ -n ${2:-} && $2 != --* ]] || usage; output=$2; shift 2 ;;
        *) usage ;;
    esac
done
[[ -n $output ]] || usage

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
# Build beside the destination so a failed check cannot leave a partial export.
parent=$(cd -- "$(dirname -- "$output")" && pwd -P)
output="$parent/$(basename -- "$output")"
case "$output" in
    "$root"|"$root"/*) printf 'Choose an output outside the source tree\n' >&2; exit 1 ;;
esac
if [[ -L $output || ( -e $output && ! -d $output ) ]]; then
    printf 'Expected a new or empty output directory: %s\n' "$output" >&2
    exit 1
fi
if [[ -d $output ]] && [[ -n $(find "$output" -mindepth 1 -maxdepth 1 -print -quit) ]]; then
    printf 'Output directory must be empty: %s\n' "$output" >&2
    exit 1
fi

stage=$(mktemp -d "$parent/.keel-export.XXXXXXXX")
cleanup() {
    if [[ -d $stage ]]; then
        find "$stage" -depth -delete
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

cd "$root"
changes=$(git --no-optional-locks status --porcelain --untracked-files=normal -- .)
if [[ $working_tree == true || -n $changes ]]; then
    printf 'Exporting Keel working tree\n'
    # Include untracked source, respect Git ignores and omit unstaged deletions.
    # NUL delimiters preserve paths with whitespace, newlines or leading dashes.
    git ls-files --cached --others --exclude-standard --deduplicate -z -- . |
        while IFS= read -r -d '' path; do
            case "/$path/" in */target/*|*/node_modules/*|*/.git/*) continue ;; esac
            if [[ -L $path || ( -e $path && ! -f $path ) ]]; then
                printf 'Expected a regular source file: %s\n' "$path" >&2
                exit 1
            fi
            if [[ -f $path ]]; then printf '%s\0' "$path"; fi
        done |
        tar -cf - --no-recursion --null -T - | tar -xf - -C "$stage"
else
    printf 'Exporting Keel at %s\n' "$ref"
    git -C "$root/.." archive --format=tar "$ref:keel" | tar -xf - -C "$stage"
fi

cd "$stage"
invalid=$(find . \( -name target -o -name node_modules -o -name .git -o \( ! -type d ! -type f \) \) -print -quit)
if [[ -n $invalid ]]; then
    printf 'Unexpected build, Git or special entry in export: %s\n' "$invalid" >&2
    exit 1
fi
python3 "$root/scripts/check_markdown_links.py" --prepare-export
./scripts/verify-public-ready.sh --standalone
cd "$parent"
# rename(2) also refuses a destination populated while the gate was running.
python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$stage" "$output"
printf 'Exported verified Keel source to %s\n' "$output"
