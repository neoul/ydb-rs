# Build, test and install ydb-rs.
PREFIX  ?= /usr/local
BINDIR  ?= $(PREFIX)/bin
OUT     := target/release

GO ?= go
NODE ?= node

.PHONY: all build test test-rust test-bindings check-docs hooks install uninstall clean

all: build

build:
	cargo build --release --workspace

test: test-rust test-bindings

test-rust:
	cargo test --workspace
	YDB_HUB_IO_THREADS=2 YDB_HUB_PERSIST_THREAD=1 cargo test -p ydb

# A language without its tool is skipped, and the output says so.
test-bindings:
	@if command -v python3 >/dev/null; then python3 ydbx/python/run_tests.py; \
	else echo "test-bindings: SKIPPED Python: python3 is not found"; fi
	@if command -v $(CXX) >/dev/null; then ydbx/cpp/run_tests.sh; \
	else echo "test-bindings: SKIPPED C++: $(CXX) is not found"; fi
	@if command -v $(GO) >/dev/null; then GO=$(GO) ydbx/go/run_tests.sh; \
	else echo "test-bindings: SKIPPED Go: $(GO) is not found"; fi
	@if $(NODE) -e 'process.exit(Number(process.versions.node.split(".")[0]) < 24 ? 1 : 0)' 2>/dev/null; then ydbx/node/run_tests.sh; \
	else echo "test-bindings: SKIPPED Node: $(NODE) 24 or later is not found"; fi

check-docs:
	cargo test -p repo-checks

# Once for each clone: git runs the hooks of .githooks/
hooks:
	git config core.hooksPath .githooks

install: build
	install -d $(DESTDIR)$(BINDIR)
	install -m 755 $(OUT)/ydb $(OUT)/yhub $(OUT)/ypeer $(OUT)/yyang $(DESTDIR)$(BINDIR)/

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/ydb $(DESTDIR)$(BINDIR)/yhub $(DESTDIR)$(BINDIR)/ypeer $(DESTDIR)$(BINDIR)/yyang

clean:
	cargo clean
