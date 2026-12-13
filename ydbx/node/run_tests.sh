#!/bin/sh
# Build libydbx and yhub, then check the types and test the Node package.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo build -q -p ydbx -p ydb --lib --bin yhub
target=${CARGO_TARGET_DIR:-$root/target}/debug
export YHUB="$target/yhub"
export YDBX_LIBRARY="$target/libydbx.so"
cd ydbx/node
# the versions of package-lock.json, and no script of a package
[ -d node_modules ] || npm ci --ignore-scripts --no-audit --no-fund
node_modules/.bin/tsc -p tsconfig.json
node --test --test-timeout=60000 'test/*.test.ts'
