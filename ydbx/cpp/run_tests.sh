#!/bin/sh
# Build libydbx and yhub, then the C++ tests and examples, and run them.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo build -q -p ydbx -p ydb --lib --bin yhub
target=${CARGO_TARGET_DIR:-$root/target}/debug
out=$(mktemp -d)
pids=
trap 'kill $pids 2>/dev/null || true; rm -rf "$out"' EXIT
export YHUB="$target/yhub"

cxx() { "${CXX:-c++}" -std=c++17 -Wall -Wextra -Werror -Iydbx/include "$@" \
    -L"$target" -lydbx -Wl,-rpath,"$target" -pthread; }
cc_() { "${CC:-cc}" -std=c11 -D_DEFAULT_SOURCE -Iydbx/include "$@" \
    -L"$target" -lydbx -Wl,-rpath,"$target"; }

for t in register data events nonblocking local reconnect callbacks apply load; do
    cxx -o "$out/$t" "ydbx/cpp/tests/$t.cpp"
    "$out/$t"
    echo "test-bindings: C++ $t ok"
done

# the examples of C++ and of C work with each other
cxx -o "$out/provider" ydbx/cpp/examples/provider.cpp
cxx -o "$out/consumer" ydbx/cpp/examples/consumer.cpp
cc_ -o "$out/c_provider" ydbx/examples/provider.c
cc_ -o "$out/c_consumer" ydbx/examples/consumer.c
printf 'level before: 1\nreply: done\nchange: /demo/level = 5\n' >"$out/expected"

# pair NAME PROVIDER CONSUMER
pair() {
    name=ydbx-cpp-examples-$$-$1
    "$YHUB" -l "unix-abstract://$name" >/dev/null 2>&1 &
    hub=$!
    pids=$hub
    i=0
    until grep -q "@$name" /proc/net/unix; do
        i=$((i + 1))
        [ $i -lt 100 ]
        sleep 0.05
    done
    mkfifo "$out/$1.ready"
    "$out/$2" "unix-abstract://$name" >"$out/$1.ready" 2>/dev/null &
    serving=$!
    pids="$hub $serving"
    read -r line <"$out/$1.ready"
    [ "$line" = ready ]
    "$out/$3" "unix-abstract://$name" >"$out/got"
    diff "$out/expected" "$out/got"
    kill "$hub"
    # a provider whose hub is gone ends with a failure
    if wait "$serving" 2>/dev/null; then
        echo "test-bindings: $2 did not fail without its hub" >&2
        exit 1
    fi
    pids=
    echo "test-bindings: examples $2 + $3 ok"
}
pair cpp provider consumer
pair cpp-c provider c_consumer
pair c-cpp c_provider consumer
