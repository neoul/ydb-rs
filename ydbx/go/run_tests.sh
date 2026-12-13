#!/bin/sh
# Build libydbx and yhub, then check and test the Go package.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo build -q -p ydbx -p ydb --lib --bin yhub
target=${CARGO_TARGET_DIR:-$root/target}/debug
export YHUB="$target/yhub"
export CGO_LDFLAGS="-L$target -Wl,-rpath,$target"
# no download of another Go
export GOTOOLCHAIN=local
cd ydbx/go
"${GO:-go}" vet ./...
"${GO:-go}" test -race -count=1 ./...
