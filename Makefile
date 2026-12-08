# Build, test and install libydb (Rust) with its C/C++/Python/TypeScript interfaces.
PREFIX  ?= /usr/local
LIBDIR  ?= $(PREFIX)/lib
INCDIR  ?= $(PREFIX)/include
BINDIR  ?= $(PREFIX)/bin
VERSION := 0.1.0
OUT     := target/release

.PHONY: all build test test-rust test-c test-cpp test-python test-ts install uninstall clean

all: build

build:
	cargo build --release --workspace
	ln -sf libydb.so $(OUT)/libydb.so.0

test: test-rust test-c test-cpp test-python test-ts

test-rust:
	cargo test --workspace

test-c: build
	$(CC) -std=c11 -Wall -Wextra -Werror -Iinclude examples/c/example.c -L$(OUT) -lydb -o $(OUT)/c_example
	LD_LIBRARY_PATH=$(OUT) $(OUT)/c_example

test-cpp: build
	$(CXX) -std=c++17 -Wall -Wextra -Werror -Iinclude -DYANG_DIR='"$(CURDIR)/ydb/tests/yang"' examples/cpp/example.cpp -L$(OUT) -lydb -o $(OUT)/cpp_example
	LD_LIBRARY_PATH=$(OUT) $(OUT)/cpp_example

test-python: build
	cd bindings/python && YDB_LIBRARY=$(CURDIR)/$(OUT)/libydb.so python3 -m unittest -v test_ydb

test-ts: build
	cd bindings/typescript && npm install --silent && YDB_LIBRARY=$(CURDIR)/$(OUT)/libydb.so node --test test/ydb.test.ts

install: build
	install -d $(DESTDIR)$(LIBDIR) $(DESTDIR)$(INCDIR) $(DESTDIR)$(BINDIR) $(DESTDIR)$(LIBDIR)/pkgconfig
	install -m 755 $(OUT)/libydb.so $(DESTDIR)$(LIBDIR)/libydb.so.$(VERSION)
	ln -sf libydb.so.$(VERSION) $(DESTDIR)$(LIBDIR)/libydb.so.0
	ln -sf libydb.so.0 $(DESTDIR)$(LIBDIR)/libydb.so
	install -m 644 $(OUT)/libydb.a $(DESTDIR)$(LIBDIR)/libydb.a
	install -m 644 include/ydb.h include/ydb.hpp $(DESTDIR)$(INCDIR)/
	install -m 755 $(OUT)/ydb $(DESTDIR)$(BINDIR)/ydb
	sed -e 's|@PREFIX@|$(PREFIX)|; s|@LIBDIR@|$(LIBDIR)|; s|@INCDIR@|$(INCDIR)|; s|@VERSION@|$(VERSION)|' ydb.pc.in > $(DESTDIR)$(LIBDIR)/pkgconfig/ydb.pc
	-ldconfig 2>/dev/null

uninstall:
	rm -f $(DESTDIR)$(LIBDIR)/libydb.so* $(DESTDIR)$(LIBDIR)/libydb.a $(DESTDIR)$(LIBDIR)/pkgconfig/ydb.pc
	rm -f $(DESTDIR)$(INCDIR)/ydb.h $(DESTDIR)$(INCDIR)/ydb.hpp $(DESTDIR)$(BINDIR)/ydb

clean:
	cargo clean
	rm -rf bindings/typescript/node_modules bindings/typescript/dist
