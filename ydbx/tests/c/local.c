/* The local data of a peer (docs/local-data-design.md). */
#include "check.h"

static int has(ydbx_peer *p, const char *path, const char *text) {
    ydbx_content *c = NULL;
    OK(ydbx_read(p, "main", path, &c));
    int found = text ? (c->yaml && strstr(c->yaml, text) != NULL) : c->yaml == NULL;
    ydbx_content_free(c);
    return found;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-local");
    ydbx_content *c = NULL;
    uint64_t sub = 0, other = 0;

    OK(ydbx_claim(p, "main", "/x", 0, YDBX_ON_LOST_STALE));
    OK(ydbx_merge(p, "main", "/x/if[name=e0]/mtu", "1500", 0));

    /* nothing is kept yet */
    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);
    CHECK(c == NULL);

    OK(ydbx_subscribe(p, "main", "/x/**", YDBX_LOCAL, &sub));
    CHECK(sub != 0);
    /* the local data is complete after the event of kind synced */
    for (int synced = 0, tries = 0; !synced; tries++) {
        CHECK(tries < 100);
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 100, &events));
        for (size_t i = 0; i < events->count; i++)
            synced |= events->items[i].kind == YDBX_EVENT_SYNCED;
        ydbx_events_free(events);
    }
    CHECK(has(p, "/x/if[name=e0]/mtu", "1500"));
    /* the data is there when the edit returns */
    OK(ydbx_merge(p, "main", "/x", "if: [{name: e0, up: true}, {name: e1}]", 0));
    CHECK(has(p, "/x/if[name=e0]", "mtu: 1500") && has(p, "/x/if[name=e0]", "up:"));
    CHECK(has(p, "/x/if[name=e1]/name", "e1") && has(p, "/x/none", NULL));
    OK(ydbx_delete(p, "main", "/x/if[name=e1]"));
    CHECK(has(p, "/x/if[name=e1]", NULL));

    /* what it refuses */
    FAILS(ydbx_subscribe(p, "main", "/x/if", YDBX_LOCAL, &other), YDBX_INVALID, NULL);
    FAILS(ydbx_subscribe(p, "main", "/x/*/z", YDBX_LOCAL, &other), YDBX_INVALID, NULL);
    FAILS(ydbx_subscribe(p, "nothing", "/y", YDBX_LOCAL, &other), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_subscribe(p, "main", NULL, YDBX_LOCAL, &other), YDBX_INVALID, NULL);
    FAILS(ydbx_subscribe(p, "main", "/y", YDBX_LOCAL, NULL), YDBX_INVALID, NULL);
    FAILS(ydbx_subscribe(NULL, "main", "/y", YDBX_LOCAL, &other), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/y", &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/x/*", &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", NULL, &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/x", NULL), YDBX_INVALID, NULL);
    FAILS(ydbx_read(NULL, "main", "/x", &c), YDBX_INVALID, NULL);

    /* a request that does not block keeps data too */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_SUBSCRIBE);
    r.datastore = "main";
    r.path = "/z";
    r.flags = YDBX_LOCAL;
    uint64_t id = 0;
    OK(ydbx_start(p, &r, &id));
    int synced = 0;
    while (!synced) {
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 5000, &events));
        for (size_t i = 0; i < events->count; i++)
            synced |= events->items[i].kind == YDBX_EVENT_SYNCED && events->items[i].sub == id;
        ydbx_events_free(events);
    }
    CHECK(has(p, "/z", NULL));

    /* the end of the subscription removes the data */
    OK(ydbx_unsubscribe(p, sub));
    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);

    ydbx_close(p);
    return 0;
}
