#!/usr/bin/env bash
set -euo pipefail
cd /home/builder/app
umask 077
mkdir -p "$TMPDIR"
chmod 700 "$TMPDIR"
if [[ ${NATIVE_APP:?} == files ]]; then
    cargo test --locked --offline --workspace --all-targets -- --test-threads=1
elif [[ $NATIVE_APP == calendar ]]; then
    cargo test --locked --offline --all-targets -- --test-threads=1
else
    printf 'Unknown test app: %s\n' "$NATIVE_APP" >&2
    exit 64
fi
