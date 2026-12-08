/*
 * ydb.h — C interface of YAML DataBlock (Rust implementation).
 *
 * Link with -lydb (libydb.so or libydb.a; the static library also needs
 * -lpthread -ldl -lm).
 *
 * Conventions
 *  - Functions returning ydb_res give YDB_OK (0) or an error code;
 *    ydb_last_error() describes the last error on the calling thread.
 *  - Every returned `char *` is owned by the caller: release it with ydb_free().
 *  - Paths are slash paths ("/a/b/0") or yq-style expressions (".a.b[0]",
 *    ".list[]", "..name", ".ifs[] | select(.name == \"eth0\")").
 *    YANG list entries are addressed by key in either syntax:
 *    "/interfaces/interface[name=eth0]/mtu", ".interfaces.interface[name=eth0].mtu".
 *    Paths reported back (hooks, walk, query) use the yq form.
 *  - A handle may be shared between threads; calls are serialized.
 *    Calling into the same handle from a hook or walk callback returns
 *    YDB_E_BUSY.
 */
#ifndef YDB_H
#define YDB_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ydb_s ydb_t;
typedef struct ydb_buf ydb_buf;
typedef int ydb_res;

enum {
    YDB_OK = 0,
    YDB_E_INVALID_ARGS = 1, /* NULL/invalid argument, bad address or flags */
    YDB_E_YAML = 2,         /* malformed or unsupported YAML, or an unreadable .yang module */
    YDB_E_PATH = 3,         /* malformed path, or not usable for the operation */
    YDB_E_NOT_FOUND = 4,
    YDB_E_TYPE = 5,
    YDB_E_IO = 6,
    YDB_E_TIMEOUT = 7,
    YDB_E_NO_CONN = 8,
    YDB_E_CONN = 9,          /* address already in use */
    YDB_E_PROTOCOL = 10,
    YDB_E_BUSY = 11,         /* re-entrant call from a callback */
    YDB_E_PANIC = 12,        /* internal error */
    YDB_E_INVALID = 13,      /* data violates its YANG annotation (type, list key) */
    YDB_E_SCHEMA = 14,       /* .yang module unusable: syntax error, no module statement,
                                or (unless lenient) an unresolved reference */
    YDB_E_MODULE_NOT_FOUND = 15, /* imported/included/named YANG module not on the search path */
    YDB_E_PATH_MISMATCH = 16     /* well-formed path that does not fit the data
                                    (non-index key on a sequence, index out of range, wrong list keys) */
};

/* ydb_walk() flags */
#define YDB_WALK_LEAF_ONLY  1 /* only nodes without children */
#define YDB_WALK_VALUE_ONLY 2 /* only scalars */
#define YDB_WALK_LEAF_FIRST 4 /* leaves before branches at each level */

/* ---- lifecycle -------------------------------------------------------- */

const char *ydb_version(void);
const char *ydb_last_error(void);

/* Create an instance; its id (origin of the data it writes) is "name.pid". */
ydb_t *ydb_open(const char *name);
void ydb_close(ydb_t *db);
const char *ydb_id(ydb_t *db);
ydb_res ydb_set_id(ydb_t *db, const char *id);
void ydb_free(char *str);

/* ---- writing ---------------------------------------------------------- */

/* Merge YAML: mappings merge, scalars replace, sequence entries append,
 * a node tagged !ydb!delete is removed. */
ydb_res ydb_write(ydb_t *db, const char *yaml);
/* Delete what the YAML describes (a key without children removes the
 * subtree; a sequence of N entries pops N entries from the head). */
ydb_res ydb_delete(ydb_t *db, const char *yaml);
ydb_res ydb_load(ydb_t *db, const char *file);

/* "/a/b=1" or ".a.b = \"1\"". `count` (nullable) gets the number of nodes
 * written; wildcards and filters write every match; "[+]" appends. */
ydb_res ydb_path_write(ydb_t *db, const char *assignment, size_t *count);
ydb_res ydb_set(ydb_t *db, const char *path, const char *value, size_t *count);
ydb_res ydb_write_at(ydb_t *db, const char *path, const char *yaml);
ydb_res ydb_write_json(ydb_t *db, const char *path, const char *json);
/* YANG: declare a keyed list (keys "name" or "prefix next-hop", in key
 * statement order) or a leaf-list at `path`. The same can be written in
 * YAML with the tags !yang!list:k1;k2, !yang!user-list:k, !yang!leaf-list. */
ydb_res ydb_define_list(ydb_t *db, const char *path, const char *keys, int user_ordered);
ydb_res ydb_define_leaf_list(ydb_t *db, const char *path, int user_ordered);
/* YANG modules: once loaded, every write is checked (node kinds, types with
 * range/length/pattern/enum/bits/union/identityref/leafref), lists and
 * leaf-lists are keyed automatically, and missing leaves read as their
 * default. ydb_validate() returns a JSON array of {"path","message"} for
 * mandatory, min/max-elements, unique, choice and leafref-target problems. */
ydb_res ydb_load_yang(ydb_t *db, const char *file);
ydb_res ydb_add_yang_path(ydb_t *db, const char *dir);
ydb_res ydb_set_strict(ydb_t *db, int strict);
/* 0 (default): loading a module with an unresolved reference fails (YDB_E_SCHEMA).
 * 1: it loads anyway; the problem is only a warning. Call before ydb_load_yang(). */
ydb_res ydb_set_lenient_schema(ydb_t *db, int lenient);
char *ydb_validate(ydb_t *db);
char *ydb_schema_tree(ydb_t *db);
/* `count` (nullable) gets the number of nodes that existed. */
ydb_res ydb_remove(ydb_t *db, const char *path, size_t *count);
ydb_res ydb_clear(ydb_t *db);

/* ---- reading (runs read hooks first) ---------------------------------- */

/* Scalar value, or NULL if missing / not a scalar. Free with ydb_free(). */
char *ydb_get(ydb_t *db, const char *path);
int ydb_exists(ydb_t *db, const char *path);
/* YAML / JSON of a subtree (path NULL or "/" = everything). */
char *ydb_dump(ydb_t *db, const char *path);
char *ydb_get_json(ydb_t *db, const char *path);
/* JSON array of {"path": ".a[0]", "value": ...} for every match. */
char *ydb_query(ydb_t *db, const char *expr);

/* `value` is NULL for containers. Return non-zero to stop. */
typedef int (*ydb_walk_cb)(void *user, const char *path, const char *value);
ydb_res ydb_walk(ydb_t *db, const char *path, int flags, ydb_walk_cb cb, void *user);

/* ---- hooks ------------------------------------------------------------ */

/* op: 'c' create, 'r' replace, 'd' delete. Values are NULL for containers. */
typedef void (*ydb_write_hook)(void *user, char op, const char *path,
                               const char *old_value, const char *new_value);
/* Returns a hook id (0 on error). */
uint64_t ydb_on_write(ydb_t *db, const char *path, ydb_write_hook hook, void *user);

/* Write YAML (relative to the hook path) into `out` with ydb_buf_write();
 * it is merged before the read completes. */
typedef void (*ydb_read_hook)(void *user, const char *path, ydb_buf *out);
uint64_t ydb_on_read(ydb_t *db, const char *path, ydb_read_hook hook, void *user);
void ydb_buf_write(ydb_buf *out, const char *yaml);

ydb_res ydb_remove_hook(ydb_t *db, uint64_t id);

/* ---- IPC -------------------------------------------------------------- */

/* addr:  "us:///path/sock", "uss://name" (abstract), "tcp://host:port"
 * flags: "pub" | "sub" [":" w (writable), u (unsubscribe), s (sync-before-read)] */
ydb_res ydb_connect(ydb_t *db, const char *addr, const char *flags);
ydb_res ydb_disconnect(ydb_t *db, const char *addr);
int ydb_is_connected(ydb_t *db);
/* Process traffic; wait up to timeout_ms (negative = forever). */
ydb_res ydb_serve(ydb_t *db, int timeout_ms);
/* epoll fd that becomes readable when ydb_serve() has work; -1 if none. */
int ydb_fd(ydb_t *db);
ydb_res ydb_flush(ydb_t *db);
/* Refresh `path` from the publisher (runs its read hooks) and wait. */
ydb_res ydb_sync(ydb_t *db, const char *path);
ydb_res ydb_set_timeout(ydb_t *db, int ms);
/* Write/delete in the instance that owns the data at the path. */
ydb_res ydb_whisper_write(ydb_t *db, const char *assignment);
ydb_res ydb_whisper_delete(ydb_t *db, const char *path);

#ifdef __cplusplus
}
#endif
#endif /* YDB_H */
