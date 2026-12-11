# Build, test and install ydb-rs.
PREFIX  ?= /usr/local
BINDIR  ?= $(PREFIX)/bin
OUT     := target/release

.PHONY: all build test test-rust install uninstall clean

all: build

build:
	cargo build --release --workspace

test: test-rust

test-rust:
	cargo test --workspace

install: build
	install -d $(DESTDIR)$(BINDIR)
	install -m 755 $(OUT)/ydb $(OUT)/yhub $(OUT)/ypeer $(DESTDIR)$(BINDIR)/

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/ydb $(DESTDIR)$(BINDIR)/yhub $(DESTDIR)$(BINDIR)/ypeer

clean:
	cargo clean
