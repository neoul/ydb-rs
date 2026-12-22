#!/bin/sh
# Build libydbx and yhub, then check and test the Go package.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo build -q -p ydbx -p ydb --lib --bin yhub
target=${CARGO_TARGET_DIR:-$root/target}/debug
export YHUB="$target/yhub"
export CGO_LDFLAGS="-L$target -Wl,-rpath,$target"
# The Go build cache does not see a change of ydbx.h, which is outside the package. The
# checksum in the flags makes Go build the package again when the header changes.
export CGO_CFLAGS="-DYDBX_HEADER_SUM=$(cksum <ydbx/include/ydbx.h | cut -d' ' -f1)"
# no download of another Go
export GOTOOLCHAIN=local
cd ydbx/go
"${GO:-go}" vet ./...
"${GO:-go}" test -race -count=1 ./...
