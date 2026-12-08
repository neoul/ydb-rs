/**
 * TypeScript / Node.js interface of YAML DataBlock (koffi FFI binding to libydb.so).
 *
 *   import { Ydb } from "ydb";
 *   const db = new Ydb("system");
 *   db.write("system:\n  hostname: box\n");
 *   db.set(".system.fan[0].speed", 100);       // yq path (slash paths work too)
 *   db.get("/system/fan/0/speed");             // "100"
 *   db.toObject(".system");                    // { fan: [{ speed: "100" }], hostname: "box" }
 *   db.onWrite(".system", (c) => console.log(c.op, c.path, c.newValue));
 *
 * The library is loaded from $YDB_LIBRARY, or "libydb.so" on the system path.
 */
import koffi from "koffi";

export const WALK_LEAF_ONLY = 1;
export const WALK_VALUE_ONLY = 2;
export const WALK_LEAF_FIRST = 4;

export class YdbError extends Error {
  readonly code: number;
  constructor(code: number, message: string) {
    super(`${message} (code ${code})`);
    this.name = "YdbError";
    this.code = code;
  }
}

export type Op = "c" | "r" | "d";

/** One node-level change passed to write hooks. */
export interface Change {
  op: Op; // create, replace, delete
  path: string; // yq form, e.g. ".system.fan[0].speed"
  oldValue: string | null; // null for containers / creates
  newValue: string | null; // null for containers / deletes
}

export type Json = null | string | Json[] | { [key: string]: Json };

const lib = koffi.load(process.env.YDB_LIBRARY ?? "libydb.so");

koffi.opaque("ydb_t");
koffi.opaque("ydb_buf");
const freeStr = lib.func("void ydb_free(void *p)");
const OwnedStr = koffi.disposable("OwnedStr", "str", freeStr);

const WriteHook = koffi.proto(
  "void ydb_write_hook(void *user, char op, const char *path, const char *old_value, const char *new_value)",
);
const ReadHook = koffi.proto("void ydb_read_hook(void *user, const char *path, ydb_buf *out)");
const WalkCb = koffi.proto("int ydb_walk_cb(void *user, const char *path, const char *value)");

const c = {
  version: lib.func("const char *ydb_version()"),
  lastError: lib.func("const char *ydb_last_error()"),
  open: lib.func("ydb_t *ydb_open(const char *name)"),
  close: lib.func("void ydb_close(ydb_t *db)"),
  id: lib.func("const char *ydb_id(ydb_t *db)"),
  setId: lib.func("int ydb_set_id(ydb_t *db, const char *id)"),
  write: lib.func("int ydb_write(ydb_t *db, const char *yaml)"),
  delete: lib.func("int ydb_delete(ydb_t *db, const char *yaml)"),
  load: lib.func("int ydb_load(ydb_t *db, const char *file)"),
  pathWrite: lib.func("int ydb_path_write(ydb_t *db, const char *assignment, _Out_ size_t *count)"),
  set: lib.func("int ydb_set(ydb_t *db, const char *path, const char *value, _Out_ size_t *count)"),
  writeAt: lib.func("int ydb_write_at(ydb_t *db, const char *path, const char *yaml)"),
  writeJson: lib.func("int ydb_write_json(ydb_t *db, const char *path, const char *json)"),
  remove: lib.func("int ydb_remove(ydb_t *db, const char *path, _Out_ size_t *count)"),
  defineList: lib.func("int ydb_define_list(ydb_t *db, const char *path, const char *keys, int user_ordered)"),
  defineLeafList: lib.func("int ydb_define_leaf_list(ydb_t *db, const char *path, int user_ordered)"),
  loadYang: lib.func("int ydb_load_yang(ydb_t *db, const char *file)"),
  addYangPath: lib.func("int ydb_add_yang_path(ydb_t *db, const char *dir)"),
  setStrict: lib.func("int ydb_set_strict(ydb_t *db, int strict)"),
  setLenientSchema: lib.func("int ydb_set_lenient_schema(ydb_t *db, int lenient)"),
  validate: lib.func("ydb_validate", OwnedStr, ["ydb_t *"]),
  schemaTree: lib.func("ydb_schema_tree", OwnedStr, ["ydb_t *"]),
  clear: lib.func("int ydb_clear(ydb_t *db)"),
  get: lib.func("ydb_get", OwnedStr, ["ydb_t *", "const char *"]),
  exists: lib.func("int ydb_exists(ydb_t *db, const char *path)"),
  dump: lib.func("ydb_dump", OwnedStr, ["ydb_t *", "const char *"]),
  getJson: lib.func("ydb_get_json", OwnedStr, ["ydb_t *", "const char *"]),
  query: lib.func("ydb_query", OwnedStr, ["ydb_t *", "const char *"]),
  walk: lib.func("int ydb_walk(ydb_t *db, const char *path, int flags, ydb_walk_cb *cb, void *user)"),
  onWrite: lib.func("uint64_t ydb_on_write(ydb_t *db, const char *path, ydb_write_hook *hook, void *user)"),
  onRead: lib.func("uint64_t ydb_on_read(ydb_t *db, const char *path, ydb_read_hook *hook, void *user)"),
  bufWrite: lib.func("void ydb_buf_write(ydb_buf *out, const char *yaml)"),
  removeHook: lib.func("int ydb_remove_hook(ydb_t *db, uint64_t id)"),
  connect: lib.func("int ydb_connect(ydb_t *db, const char *addr, const char *flags)"),
  disconnect: lib.func("int ydb_disconnect(ydb_t *db, const char *addr)"),
  isConnected: lib.func("int ydb_is_connected(ydb_t *db)"),
  serve: lib.func("int ydb_serve(ydb_t *db, int timeout_ms)"),
  fd: lib.func("int ydb_fd(ydb_t *db)"),
  flush: lib.func("int ydb_flush(ydb_t *db)"),
  sync: lib.func("int ydb_sync(ydb_t *db, const char *path)"),
  setTimeout: lib.func("int ydb_set_timeout(ydb_t *db, int ms)"),
  whisperWrite: lib.func("int ydb_whisper_write(ydb_t *db, const char *assignment)"),
  whisperDelete: lib.func("int ydb_whisper_delete(ydb_t *db, const char *path)"),
};

function check(code: number): void {
  if (code !== 0) throw new YdbError(code, c.lastError() ?? "");
}

function text(v: unknown): string {
  if (v === null || v === undefined) return "";
  return typeof v === "boolean" ? (v ? "true" : "false") : String(v);
}

/** Version of the loaded libydb. */
export function version(): string {
  return c.version();
}

/**
 * A YAML DataBlock instance. Paths are slash paths (`/a/b/0`) or yq-style
 * expressions (`.a.b[0]`, `.list[]`, `..name`, `.ifs[] | select(.name == "eth0")`).
 * Call `close()` when done (or use `using` with TypeScript 5.2+).
 */
export class Ydb {
  #h: unknown;
  #hooks = new Map<bigint, unknown>();

  constructor(name = "ydb") {
    this.#h = c.open(name);
    if (!this.#h) throw new YdbError(1, c.lastError() ?? "ydb_open failed");
  }

  #db(): unknown {
    if (!this.#h) throw new YdbError(1, "the Ydb instance is closed");
    return this.#h;
  }

  close(): void {
    if (this.#h) {
      c.close(this.#h);
      this.#h = null;
      for (const cb of this.#hooks.values()) koffi.unregister(cb as bigint);
      this.#hooks.clear();
    }
  }

  [Symbol.dispose](): void {
    this.close();
  }

  get id(): string {
    return c.id(this.#db());
  }
  set id(v: string) {
    check(c.setId(this.#db(), v));
  }

  // -- writing ---------------------------------------------------------
  /** Merge YAML (`!ydb!delete` removes a node). */
  write(yaml: string): void {
    check(c.write(this.#db(), yaml));
  }
  /** Delete what the YAML describes. */
  delete(yaml: string): void {
    check(c.delete(this.#db(), yaml));
  }
  load(file: string): void {
    check(c.load(this.#db(), file));
  }
  /** `/a/b=1` or `.a.b = 1` (`.list[+] = {k: v}` appends a map). Returns nodes written. */
  writePath(assignment: string): number {
    const n = [0];
    check(c.pathWrite(this.#db(), assignment, n));
    return Number(n[0]);
  }
  /** Set `path`; objects and arrays are merged as a subtree, other values stored as text. */
  set(path: string, value: unknown): number {
    if (value !== null && typeof value === "object") {
      check(c.writeJson(this.#db(), path, JSON.stringify(value)));
      return 1;
    }
    const n = [0];
    check(c.set(this.#db(), path, text(value), n));
    return Number(n[0]);
  }
  writeAt(path: string, yaml: string): void {
    check(c.writeAt(this.#db(), path, yaml));
  }
  /** YANG: declare a keyed list (`"name"` or `["prefix", "next-hop"]`); entries merge by key, path `list[name=eth0]`. */
  defineList(path: string, keys: string | string[], userOrdered = false): void {
    const k = Array.isArray(keys) ? keys.join(" ") : keys;
    check(c.defineList(this.#db(), path, k, userOrdered ? 1 : 0));
  }
  /** YANG: declare a leaf-list (unique values). */
  defineLeafList(path: string, userOrdered = false): void {
    check(c.defineLeafList(this.#db(), path, userOrdered ? 1 : 0));
  }
  /** Load a YANG module; from now on writes are checked against it. */
  loadYang(file: string): void {
    check(c.loadYang(this.#db(), file));
  }
  addYangPath(dir: string): void {
    check(c.addYangPath(this.#db(), dir));
  }
  /** Strict (default): reject data the modules do not define. */
  setStrict(strict: boolean): void {
    check(c.setStrict(this.#db(), strict ? 1 : 0));
  }
  /** Default (false): loadYang fails (code 14) on an unresolved reference. True: it loads anyway. */
  setLenientSchema(lenient: boolean): void {
    check(c.setLenientSchema(this.#db(), lenient ? 1 : 0));
  }
  /** Whole-tree check; empty when valid. */
  validate(): Array<{ path: string; message: string }> {
    return JSON.parse(c.validate(this.#db()) ?? "[]");
  }
  schemaTree(): string | undefined {
    return c.schemaTree(this.#db()) ?? undefined;
  }
  /** Delete node(s) at `path`; returns how many existed. */
  remove(path: string): number {
    const n = [0];
    check(c.remove(this.#db(), path, n));
    return Number(n[0]);
  }
  clear(): void {
    check(c.clear(this.#db()));
  }

  // -- reading ---------------------------------------------------------
  /** The scalar at `path` (first match), or undefined. */
  get(path: string): string | undefined {
    return c.get(this.#db(), path) ?? undefined;
  }
  exists(path: string): boolean {
    return c.exists(this.#db(), path) !== 0;
  }
  /** YAML of the subtree at `path`. */
  dump(path = "/"): string | undefined {
    return c.dump(this.#db(), path) ?? undefined;
  }
  /** The subtree as plain objects/arrays/strings. */
  toObject(path = "/"): Json | undefined {
    const s: string | null = c.getJson(this.#db(), path);
    return s === null ? undefined : (JSON.parse(s) as Json);
  }
  /** Every match of an expression. */
  query(expr: string): Array<{ path: string; value: Json }> {
    const s: string | null = c.query(this.#db(), expr);
    if (s === null) throw new YdbError(3, c.lastError() ?? "");
    return JSON.parse(s);
  }
  /** Descendants of `path` as [path, value] (value null for containers). */
  walk(path = "/", flags = 0): Array<[string, string | null]> {
    const out: Array<[string, string | null]> = [];
    const cb = koffi.register((_u: unknown, p: string, v: string | null) => {
      out.push([p, v]);
      return 0;
    }, koffi.pointer(WalkCb));
    try {
      check(c.walk(this.#db(), path, flags, cb, null));
    } finally {
      koffi.unregister(cb);
    }
    return out;
  }

  // -- hooks (callbacks must not call back into this instance) ---------
  /** Call `fn` for every change at or below `path`. Returns a hook id. */
  onWrite(path: string, fn: (change: Change) => void): bigint {
    const cb = koffi.register(
      (_u: unknown, op: number, p: string, o: string | null, n: string | null) =>
        fn({ op: String.fromCharCode(op) as Op, path: p, oldValue: o, newValue: n }),
      koffi.pointer(WriteHook),
    );
    return this.#addHook(c.onWrite(this.#db(), path, cb, null), cb);
  }
  /** Before data at/around `path` is read, `fn(readPath)` may return YAML (relative to `path`) to merge. */
  onRead(path: string, fn: (readPath: string) => string | null | undefined): bigint {
    const cb = koffi.register((_u: unknown, p: string, out: unknown) => {
      const y = fn(p);
      if (y) c.bufWrite(out, y);
    }, koffi.pointer(ReadHook));
    return this.#addHook(c.onRead(this.#db(), path, cb, null), cb);
  }
  removeHook(id: bigint): void {
    check(c.removeHook(this.#db(), id));
    const cb = this.#hooks.get(id);
    if (cb !== undefined) koffi.unregister(cb as bigint);
    this.#hooks.delete(id);
  }
  #addHook(id: number | bigint, cb: unknown): bigint {
    const key = BigInt(id);
    if (key === 0n) {
      koffi.unregister(cb as bigint);
      throw new YdbError(1, c.lastError() ?? "");
    }
    this.#hooks.set(key, cb);
    return key;
  }

  // -- IPC -------------------------------------------------------------
  /** `addr`: `us:///path`, `uss://name`, `tcp://host:port`; `flags`: `pub` or `sub` plus `:w`, `u`, `s`. */
  connect(addr: string, flags = "sub"): void {
    check(c.connect(this.#db(), addr, flags));
  }
  disconnect(addr: string): void {
    check(c.disconnect(this.#db(), addr));
  }
  get connected(): boolean {
    return c.isConnected(this.#db()) !== 0;
  }
  /** Process IPC traffic, waiting up to `timeoutMs` (negative: forever). Blocks the JS thread. */
  serve(timeoutMs = 0): void {
    check(c.serve(this.#db(), timeoutMs));
  }
  /** Serve on a timer so the event loop stays free. Returns a function that stops it. */
  serveInBackground(intervalMs = 10): () => void {
    const t = setInterval(() => this.serve(0), intervalMs);
    return () => clearInterval(t);
  }
  fd(): number {
    return c.fd(this.#db());
  }
  flush(): void {
    check(c.flush(this.#db()));
  }
  sync(path = "/"): void {
    check(c.sync(this.#db(), path));
  }
  setTimeout(ms: number): void {
    check(c.setTimeout(this.#db(), ms));
  }
  whisperWrite(assignment: string): void {
    check(c.whisperWrite(this.#db(), assignment));
  }
  whisperDelete(path: string): void {
    check(c.whisperDelete(this.#db(), path));
  }
}
