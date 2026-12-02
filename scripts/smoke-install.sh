#!/bin/sh
set -eu
[ "$#" -eq 2 ] || { printf '%s\n' 'Usage: smoke-install.sh ARCHIVE SHA256SUMS' >&2; exit 2; }
install=$(dirname "$0")/install.sh
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
bin="$scratch/bin with spaces"
archive=$1
checksums=$2

printf '%064d  %s\n' 0 "${archive##*/}" > "$scratch/wrong.sha256"
if "$install" --bin-dir "$bin" "$archive" "$scratch/wrong.sha256"; then
    printf '%s\n' 'Installer accepted an invalid checksum' >&2
    exit 1
fi
[ ! -e "$bin/session-bridge" ]
"$install" --bin-dir "$bin" "$archive" "$checksums"
"$bin/session-bridge" --help
if "$install" --bin-dir "$bin" "$archive" "$checksums"; then
    printf '%s\n' 'Installer replaced an executable without authorization' >&2
    exit 1
fi
"$install" --bin-dir "$bin" --replace "$archive" "$checksums"
"$bin/session-bridge" --version
"$install" --bin-dir "$bin" --uninstall
[ ! -e "$bin/session-bridge" ]
