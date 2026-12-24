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

    /* an owner keeps the data of its path */
    OK(ydbx_register(p, "main", "/own", OWNER(), &other));
    OK(ydbx_merge(p, "main", "/own/rpm", "1200", 0));
    CHECK(has(p, "/own/rpm", "1200"));
    OK(ydbx_unregister(p, other));
    FAILS(ydbx_read(p, "main", "/own", &c), YDBX_INVALID, NULL);

    /* with YDBX_REG_NO_LOCAL, an owner keeps nothing */
    OK(ydbx_register(p, "main", "/x", OWNER(.flags = YDBX_REG_NO_LOCAL), &reg_));
    OK(ydbx_merge(p, "main", "/x/if[name=e0]/mtu", "1500", 0));

    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);
    CHECK(c == NULL);

    /* with YDBX_REG_NO_LOCAL, or without the content of now, the peer keeps nothing */
    OK(ydbx_register(p, "main", "/x/**", SUBSCRIBER(.flags = YDBX_REG_NO_LOCAL), &sub));
    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);
    OK(ydbx_unregister(p, sub));
    OK(ydbx_register(p, "main", "/x/**", SUBSCRIBER(.flags = YDBX_REG_NO_INITIAL), &sub));
    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);
    OK(ydbx_unregister(p, sub));

    /* a subscriber keeps the data */
    OK(ydbx_register(p, "main", "/x/**", SUBSCRIBER(), &sub));
    CHECK(sub != 0);
    CHECK(has(p, "/x/if[name=e0]/mtu", "1500"));
    /* the data is there when the edit returns */
    OK(ydbx_merge(p, "main", "/x", "if: [{name: e0, up: true}, {name: e1}]", 0));
    CHECK(has(p, "/x/if[name=e0]", "mtu: 1500") && has(p, "/x/if[name=e0]", "up:"));
    CHECK(has(p, "/x/if[name=e1]/name", "e1") && has(p, "/x/none", NULL));
    OK(ydbx_delete(p, "main", "/x/if[name=e1]"));
    CHECK(has(p, "/x/if[name=e1]", NULL));

    /* what it refuses */
    FAILS(ydbx_register(p, "main", "y", SUBSCRIBER(), &other), YDBX_INVALID, NULL);
    /* a second registration can have the same data */
    OK(ydbx_register(p, "main", "/x/if", SUBSCRIBER(), &other));
    CHECK(has(p, "/x/if[name=e0]", "mtu: 1500"));
    OK(ydbx_unregister(p, other));
    CHECK(has(p, "/x/if[name=e0]", "mtu: 1500"));
    FAILS(ydbx_register(p, "nothing", "/y", SUBSCRIBER(), &other), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_register(p, "main", NULL, SUBSCRIBER(), &other), YDBX_INVALID, NULL);
    FAILS(ydbx_register(p, "main", "/y", SUBSCRIBER(), NULL), YDBX_INVALID, NULL);
    FAILS(ydbx_register(NULL, "main", "/y", SUBSCRIBER(), &other), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/y", &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/x/*", &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", NULL, &c), YDBX_INVALID, NULL);
    FAILS(ydbx_read(p, "main", "/x", NULL), YDBX_INVALID, NULL);
    FAILS(ydbx_read(NULL, "main", "/x", &c), YDBX_INVALID, NULL);

    /* a request that does not block keeps data too */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_REGISTER);
    r.datastore = "main";
    r.path = "/z";
    r.registration = SUBSCRIBER();
    uint64_t id = 0;
    OK(ydbx_start(p, &r, &id));
    int synced = 0;
    while (!synced) {
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 5000, &events));
        for (size_t i = 0; i < events->count; i++)
            synced |= events->items[i].kind == YDBX_EVENT_SYNCED && events->items[i].reg == id;
        ydbx_events_free(events);
    }
    CHECK(has(p, "/z", NULL));

    /* the end of the subscription removes the data */
    OK(ydbx_unregister(p, sub));
    FAILS(ydbx_read(p, "main", "/x", &c), YDBX_INVALID, NULL);

    ydbx_close(p);
    return 0;
}
