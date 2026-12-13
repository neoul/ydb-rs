# Build, test and install ydb-rs.
PREFIX  ?= /usr/local
BINDIR  ?= $(PREFIX)/bin
OUT     := target/release

.PHONY: all build test test-rust check-docs hooks install uninstall clean

all: build

build:
	cargo build --release --workspace

test: test-rust

test-rust:
	cargo test --workspace

check-docs:
	cargo test -p repo-checks

# Once for each clone: git runs the hooks of .githooks/
hooks:
	git config core.hooksPath .githooks

install: build
	install -d $(DESTDIR)$(BINDIR)
	install -m 755 $(OUT)/ydb $(OUT)/yhub $(OUT)/ypeer $(DESTDIR)$(BINDIR)/

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/ydb $(DESTDIR)$(BINDIR)/yhub $(DESTDIR)$(BINDIR)/ypeer

clean:
	cargo clean
