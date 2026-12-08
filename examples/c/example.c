/* C example and smoke test for libydb (Rust). */
#define _POSIX_C_SOURCE 200809L /* mkdtemp, getpid under -std=c11 */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "ydb.h"

static int changes;

/* Write a .yang file into a fresh temp directory; returns the path in `path`. */
static void write_module(char *path, size_t size, const char *name, const char *text)
{
    char dir[] = "/tmp/ydb-c-XXXXXX";
    assert(mkdtemp(dir) != NULL);
    snprintf(path, size, "%s/%s.yang", dir, name);
    FILE *f = fopen(path, "w");
    assert(f != NULL);
    fputs(text, f);
    fclose(f);
}

static void on_change(void *user, char op, const char *path, const char *old_value, const char *new_value)
{
    (void)user;
    changes++;
    printf("  hook: %c %s %s -> %s\n", op, path, old_value ? old_value : "-", new_value ? new_value : "-");
}

static void on_stats(void *user, const char *path, ydb_buf *out)
{
    int *rx = user;
    char yaml[64];
    (void)path;
    snprintf(yaml, sizeof(yaml), "rx: %d\n", ++*rx);
    ydb_buf_write(out, yaml);
}

static int print_leaf(void *user, const char *path, const char *value)
{
    (void)user;
    printf("  %s = %s\n", path, value ? value : "(branch)");
    return 0;
}

int main(void)
{
    printf("libydb %s\n", ydb_version());
    ydb_t *db = ydb_open("c-example");
    assert(db);

    assert(ydb_write(db,
        "system:\n"
        "  hostname: my-machine\n"
        "  fan:\n"
        "    - {admin: true, speed: 100}\n") == YDB_OK);

    uint64_t hook = ydb_on_write(db, ".system.fan", on_change, NULL);
    assert(hook != 0);

    size_t n = 0;
    assert(ydb_path_write(db, ".system.fan[+] = {admin: false, speed: 50}", &n) == YDB_OK);
    assert(ydb_set(db, ".system.fan[].speed", "80", &n) == YDB_OK && n == 2);
    assert(ydb_set(db, "/system/fan/1/admin", "true", NULL) == YDB_OK);

    char *v = ydb_get(db, ".system.fan[-1].speed");
    assert(v && strcmp(v, "80") == 0);
    ydb_free(v);

    assert(ydb_get(db, ".missing") == NULL);
    printf("  expected error: %s\n", ydb_last_error());
    assert(ydb_set(db, ".a[", "x", NULL) == YDB_E_PATH);

    char *q = ydb_query(db, ".system.fan[] | select(.admin == \"true\") | .speed");
    printf("  query: %s\n", q);
    ydb_free(q);

    int rx = 0;
    assert(ydb_on_read(db, "/stats", on_stats, &rx));
    v = ydb_get(db, "/stats/rx");
    assert(v && strcmp(v, "1") == 0);
    ydb_free(v);

    assert(ydb_walk(db, "/system", YDB_WALK_VALUE_ONLY, print_leaf, NULL) == YDB_OK);
    assert(ydb_remove_hook(db, hook) == YDB_OK);
    assert(changes > 0);

    char *json = ydb_get_json(db, "/system");
    printf("  json: %s\n", json);
    ydb_free(json);

    /* YANG: keyed list addressed by key. */
    assert(ydb_define_list(db, "/routing/route", "prefix next-hop", 0) == YDB_OK);
    assert(ydb_set(db, "/routing/route[prefix=10.0.0.0/8][next-hop=192.0.2.1]/metric", "10", NULL) == YDB_OK);
    v = ydb_get(db, ".routing.route[next-hop=192.0.2.1][prefix=10.0.0.0/8].prefix");
    assert(v && strcmp(v, "10.0.0.0/8") == 0);
    ydb_free(v);
    assert(ydb_remove(db, ".routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.1].prefix", NULL) == YDB_E_INVALID);

    /* Error codes: path vs data mismatch, YANG schema and module errors. */
    assert(ydb_write(db, "a: [1, 2]\n") == YDB_OK);
    assert(ydb_set(db, ".a[", "1", NULL) == YDB_E_PATH);          /* malformed */
    assert(ydb_set(db, ".a.x", "1", NULL) == YDB_E_PATH_MISMATCH); /* not an index */
    assert(ydb_set(db, ".a[9]", "1", NULL) == YDB_E_PATH_MISMATCH);
    {
        ydb_t *y = ydb_open("c-codes");
        char path[128];
        write_module(path, sizeof path, "bad", "module bad {");
        assert(ydb_load_yang(y, path) == YDB_E_SCHEMA);
        write_module(path, sizeof path, "m",
                     "module m { namespace \"urn:m\"; prefix m; import no-such-module { prefix x; } }");
        assert(ydb_load_yang(y, path) == YDB_E_MODULE_NOT_FOUND);
        write_module(path, sizeof path, "ug",
                     "module ug { namespace \"urn:ug\"; prefix ug; container c { uses nope; } }");
        assert(ydb_load_yang(y, path) == YDB_E_SCHEMA);          /* strict by default */
        assert(ydb_set_lenient_schema(y, 1) == YDB_OK);
        assert(ydb_load_yang(y, path) == YDB_OK);
        ydb_close(y);
    }

    /* IPC: publisher and subscriber in one process. */
    char addr[64];
    snprintf(addr, sizeof(addr), "uss://ydb-c-example-%d", getpid());
    ydb_t *sub = ydb_open("c-sub");
    assert(ydb_connect(db, addr, "pub") == YDB_OK);
    assert(ydb_connect(sub, addr, "sub") == YDB_OK);
    for (int i = 0; i < 100 && !ydb_exists(sub, "/system/hostname"); i++) {
        ydb_serve(db, 5);
        ydb_serve(sub, 5);
    }
    assert(ydb_exists(sub, "/system/hostname"));
    assert(ydb_fd(sub) >= 0);

    char *dump = ydb_dump(sub, "/");
    printf("subscriber has:\n%s", dump);
    ydb_free(dump);

    ydb_close(sub);
    ydb_close(db);
    printf("C example OK\n");
    return 0;
}
