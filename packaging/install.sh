#!/bin/sh
set -eu
export LC_ALL=C

fail() {
    printf 'keel installer: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'USAGE'
Usage: install.sh --version vX.Y.Z [--repo owner/repo] [--install-dir dir] [--dry-run]
       install.sh --help

Set KEEL_REPO to supply the repository without --repo.
The default installation directory is $HOME/.local/bin.
USAGE
}

repo=${KEEL_REPO:-}
version=
install_dir=
dry_run=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version|--repo|--install-dir)
            [ "$#" -ge 2 ] && [ -n "$2" ] || fail "$1 requires a value"
            case "$1" in
                --version) version=$2 ;;
                --repo) repo=$2 ;;
                --install-dir) install_dir=$2 ;;
            esac
            shift 2
            ;;
        --dry-run) dry_run=true; shift ;;
        --help) usage; exit 0 ;;
        *) fail "unknown argument: $1" ;;
    esac
done

case "$version" in
    *[!v0-9.]*) fail 'version must have the form vX.Y.Z' ;;
esac
printf '%s\n' "$version" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' ||
    fail 'version must have the form vX.Y.Z'

case "$repo" in
    *[!a-zA-Z0-9_./-]*|*/.|*/..) fail 'repo must have the form owner/repo' ;;
esac
printf '%s\n' "$repo" | grep -Eq '^[a-zA-Z0-9][a-zA-Z0-9-]*/[a-zA-Z0-9_.-]+$' ||
    fail 'set --repo or KEEL_REPO to owner/repo'

if [ -z "$install_dir" ]; then
    [ -n "${HOME:-}" ] || fail 'set HOME or pass --install-dir'
    install_dir=$HOME/.local/bin
fi
case "$install_dir" in
    /*) ;;
    *) install_dir=./$install_dir ;;
esac
destination=${install_dir%/}/keel

case "$(uname -s)" in
    Darwin) platform=apple-darwin ;;
    Linux) platform=unknown-linux-gnu ;;
    *) fail 'unsupported operating system' ;;
esac
case "$(uname -m)" in
    arm64|aarch64) arch=aarch64 ;;
    x86_64) arch=x86_64 ;;
    *) fail 'unsupported CPU architecture' ;;
esac

asset=keel-$version-$arch-$platform.tar.gz
release_url=https://github.com/$repo/releases/download/$version
archive_url=$release_url/$asset
checksum_url=$release_url/SHA256SUMS
if [ "$dry_run" = true ]; then
    printf 'Download URL: %s\nChecksum URL: %s\nDestination: %s\n' \
        "$archive_url" "$checksum_url" "$destination"
    exit 0
fi

if command -v shasum >/dev/null 2>&1; then
    digest() { shasum -a 256 < "$1"; }
elif command -v sha256sum >/dev/null 2>&1; then
    digest() { sha256sum < "$1"; }
else
    fail 'shasum or sha256sum is required'
fi

umask 077
stage=$(mktemp -d "${TMPDIR:-/tmp}/keel-install.XXXXXXXX")
install_stage=
cleanup() {
    rm -rf -- "$stage"
    if [ -n "$install_stage" ]; then
        rm -rf -- "$install_stage"
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --output "$stage/$asset" "$archive_url"
curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --output "$stage/SHA256SUMS" "$checksum_url"

expected=$(awk -v asset="$asset" '
    $2 == asset || $2 == "*" asset {
        matches++
        if (NF == 2 && length($1) == 64 && $1 !~ /[^[:xdigit:]]/) hash = tolower($1)
    }
    END {
        if (matches != 1 || hash == "") exit 1
        print hash
    }
' "$stage/SHA256SUMS") || fail "expected exactly one valid checksum for $asset"
actual=$(digest "$stage/$asset") || fail 'could not compute SHA-256'
[ "${actual%% *}" = "$expected" ] || fail "SHA-256 mismatch for $asset"

# Stream the binary to a fixed file. Archive paths and links never become files.
tar -xOzf "$stage/$asset" keel > "$stage/keel" || fail 'could not extract keel'
[ -s "$stage/keel" ] || fail 'archive contains an empty keel file'
chmod 0755 "$stage/keel"
"$stage/keel" --version >/dev/null || fail 'downloaded keel failed --version'

# Stage on the destination filesystem so each replacement is an atomic rename.
backup=$destination.bak
for path in "$destination" "$backup"; do
    if [ -L "$path" ] || { [ -e "$path" ] && [ ! -f "$path" ]; }; then
        fail "expected a regular file or no file at $path"
    fi
done
mkdir -p "$install_dir"
install_stage=$(mktemp -d "${install_dir%/}/.keel-install.XXXXXXXX")
cp -p "$stage/keel" "$install_stage/keel"
if [ -f "$destination" ]; then
    cp -p "$destination" "$install_stage/keel.bak"
    mv -f "$install_stage/keel.bak" "$backup"
    printf 'backed up %s\n' "$backup"
fi
mv -f "$install_stage/keel" "$destination"
"$destination" --version || fail 'installed keel failed --version'
printf 'installed %s\n' "$destination"
