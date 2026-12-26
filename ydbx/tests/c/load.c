/* An owner gives its data when the hub asks for it (docs/owner-load-design.md). */
#include "check.h"

/* the hub asks each owner: the registration names no handle for it */
#define LOADER (&(ydbx_registration){.roles = YDBX_ROLE_OWNER})

/* Wait for the next event of `kind` of `p`, and give the list that has it. */
static const ydbx_event *next(ydbx_peer *p, int kind, ydbx_events **list) {
    for (int k = 0; k < 500; k++) {
        OK(ydbx_poll(p, 20, list));
        for (size_t i = 0; i < (*list)->count; i++) {
            if ((int)(*list)->items[i].kind == kind) {
                return &(*list)->items[i];
            }
        }
        ydbx_events_free(*list);
    }
    CHECK(!"the event did not come");
    return NULL;
}

/* An owner of `path` that answers the first `get` of the hub with `yaml`. The result has the code of the
 * error that the hub told, or "" if the hub has the data. */
static const char *load(const char *addr, const char *name, const char *path, const char *yaml,
                        ydbx_peer **peer) {
    static char code[32];
    ydbx_peer *p = join(addr, name);
    uint64_t reg = 0;
    OK(ydbx_register(p, "running", path, LOADER, &reg));
    ydbx_events *list = NULL;
    const ydbx_event *e = next(p, YDBX_EVENT_GET, &list);
    CHECK(e->reg == reg && strcmp(e->datastore, "running") == 0 && strcmp(e->path, path) == 0);
    CHECK(e->timeout_ms > 0 && strlen(e->from) > 0 && e->yaml == NULL);
    CHECK(e->initial == 1 && e->path_count == 1 && strcmp(e->paths[0], path) == 0);
    OK(ydbx_respond(p, e->from, e->id, yaml));
    ydbx_events_free(list);
    e = next(p, YDBX_EVENT_LOAD_RESULT, &list);
    CHECK(e->reg == reg && strcmp(e->datastore, "running") == 0);
    CHECK(e->warning_count == 0 && e->warnings == NULL);
    CHECK((e->code == NULL) == (e->message == NULL));
    snprintf(code, sizeof code, "%s", e->code ? e->code : "");
    ydbx_events_free(list);
    *peer = p;
    return code;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    CHECK(ydbx_abi_version() == 17 && YDBX_ABI_VERSION == 17);
    ydbx_peer *ui = join(argv[1], "c-ui");
    ydbx_peer *a = NULL, *b = NULL;

    /* the hub has the data of the owner after its answer */
    CHECK(strcmp(load(argv[1], "c-load", "/sys/host", "sys: {host: r1}", &a), "") == 0);
    ydbx_content *c = NULL;
    OK(ydbx_get(ui, "running", "/sys/host", &c));
    CHECK(c->yaml && strstr(c->yaml, "r1"));
    ydbx_content_free(c);

    /* data that the schema refuses: the hub tells the error, and the path stays closed */
    CHECK(strcmp(load(argv[1], "c-bad", "/sys/note", "sys: {note: [1, 2]}", &b), "invalid") == 0);
    FAILS(ydbx_merge(ui, "running", "/sys/note", "n1", 0), YDBX_REMOTE, "owner_lost");

    /* a handle that the library does not know */
    FAILS(ydbx_register(ui, "running", "/sys",
                        &(ydbx_registration){.roles = YDBX_ROLE_OWNER, .handles = 8u}, &reg_),
          YDBX_INVALID, NULL);
    ydbx_close(b);
    ydbx_close(a);
    ydbx_close(ui);
    return 0;
}
