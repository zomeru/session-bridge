#!/bin/sh
set -eu

fail() { printf '%s\n' "$*" >&2; exit 1; }
usage() {
    printf '%s\n' 'Usage: install.sh [--bin-dir DIR] [--replace] ARCHIVE SHA256SUMS' \
        '       install.sh [--bin-dir DIR] --uninstall'
}

bin_dir=${HOME:?}/.local/bin
replace=false
uninstall=false
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bin-dir)
            [ "$#" -ge 2 ] || fail '--bin-dir requires a directory'
            bin_dir=$2
            shift 2
            ;;
        --replace) replace=true; shift ;;
        --uninstall) uninstall=true; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        -*) fail "Unknown option: $1" ;;
        *) break ;;
    esac
done

case "$bin_dir" in /*) ;; *) bin_dir="$PWD/$bin_dir" ;; esac
target_file="$bin_dir/session-bridge"
if [ -L "$target_file" ] || { [ -e "$target_file" ] && [ ! -f "$target_file" ]; }; then
    fail "Expected a regular file at $target_file"
fi
if "$uninstall"; then
    if [ "$#" -ne 0 ] || "$replace"; then
        fail 'Use --uninstall without an archive or --replace'
    fi
    rm -f "$target_file"
    printf 'Removed %s\n' "$target_file"
    exit 0
fi

[ "$#" -eq 2 ] || { usage >&2; exit 2; }
[ ! -e "$target_file" ] || "$replace" || fail "Use --replace to upgrade $target_file"
case "$(uname -s):$(uname -m)" in
    Linux:x86_64) triple=x86_64-unknown-linux-gnu ;;
    Linux:aarch64|Linux:arm64) triple=aarch64-unknown-linux-gnu ;;
    Darwin:arm64) triple=aarch64-apple-darwin ;;
    *) fail 'Expected Linux/WSL x86_64 or ARM64, or macOS Apple Silicon' ;;
esac

archive=$1
case "$archive" in /*) ;; *) archive="$PWD/$archive" ;; esac
checksums=$2
case "$checksums" in /*) ;; *) checksums="$PWD/$checksums" ;; esac
archive_name=${archive##*/}
case "$archive_name" in
    session-bridge-v*-"$triple".tar.gz) ;;
    *) fail "Expected a release archive for $triple" ;;
esac
version=${archive_name#session-bridge-v}
version=${version%-"$triple".tar.gz}
printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' ||
    fail 'Expected a stable semantic version in the release archive name'
expected=$(awk -v name="$archive_name" '$2 == name { print $1; seen++ } END { if (seen != 1) exit 1 }' "$checksums") ||
    fail "Expected exactly one checksum for $archive_name"
if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum < "$archive") || fail 'Could not hash the release archive'
else
    digest=$(shasum -a 256 < "$archive") || fail 'Could not hash the release archive'
fi
[ "${digest%% *}" = "$expected" ] || fail 'Release archive checksum mismatch'

mkdir -p "$bin_dir"
temporary=$(mktemp "$bin_dir/.session-bridge.XXXXXXXX")
trap 'rm -f "$temporary"' EXIT
trap 'exit 1' HUP INT TERM
tar -xOf "$archive" session-bridge >"$temporary"
chmod 755 "$temporary"
actual=$("$temporary" --version) || fail 'Binary could not run on this machine'
[ "$actual" = "session-bridge $version" ] || fail "Unexpected executable version: $actual"
if "$replace"; then
    mv -f "$temporary" "$target_file"
else
    ln "$temporary" "$target_file" || fail "Could not install $target_file"
fi
printf 'Installed %s at %s\n' "$actual" "$target_file"
