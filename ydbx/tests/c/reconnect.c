/* A peer that connects again (docs/reconnect-design.md). */
#include "check.h"

/* Poll until an event of `kind` comes. Its id comes back. An event of kind `not` before
 * it is an error. `*next` is the kind of the event that came with it and after it, or -1. */
static uint64_t wait_with(ydbx_peer *p, ydbx_event_kind kind, int not, int *next) {
    for (int tries = 0; tries < 400; tries++) {
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 50, &events));
        int found = 0;
        uint64_t id = 0;
        size_t i = 0;
        for (; i < events->count && !found; i++) {
            CHECK((int)events->items[i].kind != not);
            found = events->items[i].kind == kind;
            id = events->items[i].id;
        }
        if (next)
            *next = found && i < events->count ? (int)events->items[i].kind : -1;
        ydbx_events_free(events);
        if (found)
            return id;
    }
    CHECK(!"the event came");
    return 0;
}

static uint64_t wait_before(ydbx_peer *p, ydbx_event_kind kind, int not) {
    return wait_with(p, kind, not, NULL);
}

static uint64_t wait_for(ydbx_peer *p, ydbx_event_kind kind) {
    return wait_before(p, kind, -1);
}

/* The number of the owner registration in `shared`. The second hub does not have that
 * datastore. */
static uint64_t gone_;

/* If `e` is the result of a restore, its kind. If not, -1. A failed restore has the
 * registration in `shared`, and nothing more. */
static int result_of(const ydbx_event *e) {
    if (e->kind == YDBX_EVENT_CONNECTED) {
        CHECK(e->failures == NULL && e->failure_count == 0);
        return YDBX_EVENT_CONNECTED;
    }
    if (e->kind != YDBX_EVENT_RESTORE_FAILED)
        return -1;
    CHECK(e->failure_count == 1 && e->failures);
    const ydbx_restore_failure *f = &e->failures[0];
    CHECK(f->reg == gone_);
    CHECK(!strcmp(f->datastore, "shared") && !strcmp(f->path, "/z"));
    CHECK(!strcmp(f->code, "bad_value") && strlen(f->message) > 0);
    return YDBX_EVENT_RESTORE_FAILED;
}

/* Poll until the result of a restore comes: YDBX_EVENT_CONNECTED or
 * YDBX_EVENT_RESTORE_FAILED. */
static int restore_result(ydbx_peer *p) {
    for (int tries = 0; tries < 400; tries++) {
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 50, &events));
        int result = -1;
        for (size_t i = 0; i < events->count; i++) {
            /* the program gives back the data that the peer held */
            answer_load(p, &events->items[i]);
            if (result == -1)
                result = result_of(&events->items[i]);
        }
        ydbx_events_free(events);
        if (result != -1)
            return result;
    }
    CHECK(!"the result of the restore came");
    return -1;
}

/* Poll until the hub tells the state of the owner registration on /y. The result of a
 * restore that came with it comes back, or -1. */
static int owner_is(ydbx_peer *p, int owner) {
    for (int tries = 0; tries < 400; tries++) {
        ydbx_events *events = NULL;
        OK(ydbx_poll(p, 50, &events));
        int found = 0, connected = -1;
        for (size_t i = 0; i < events->count; i++) {
            const ydbx_event *e = &events->items[i];
            answer_load(p, e);
            if (result_of(e) != -1)
                connected = result_of(e);
            if (e->kind != YDBX_EVENT_OWNER)
                continue;
            int state = owner ? YDBX_OWNER_FIRST : YDBX_OWNER_WAITING;
            CHECK(!strcmp(e->datastore, "main") && !strcmp(e->path, "/y") && e->state == state);
            found = 1;
        }
        ydbx_events_free(events);
        if (found)
            return connected;
    }
    CHECK(!"the event came");
    return 0;
}

static void step(const char *name) {
    puts(name);
    fflush(stdout);
    CHECK(getchar() == 'g');
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    /* a peer without the option */
    ydbx_peer *plain = join(argv[1], "c-plain");
    ydbx_options o;
    ydbx_options_init(&o, "c-reconnect");
    CHECK(o.reconnect == 0);
    o.reconnect = 1;
    ydbx_peer *p = NULL;
    OK(ydbx_connect(argv[1], &o, &p));
    CHECK(ydbx_connected(p) == 1 && ydbx_connected(NULL) == 0);
    const char *first_id = ydbx_id(p);
    uint64_t sub = 0;
    OK(ydbx_register(p, "main", "/x", OWNER(), &reg_));
    give_load(p, NULL);
    OK(ydbx_register(p, "main", "/x/**", SUBSCRIBER(), &sub));
    OK(ydbx_merge(p, "main", "/x/if[name=e0]/mtu", "1500", 0));
    /* two owner registrations on one path: the second one learns that it is not the owner */
    OK(ydbx_register(p, "main", "/y", OWNER(.priority = 10, .group = "y"), &reg_));
    give_load(p, NULL);
    ydbx_options_init(&o, "c-backup");
    o.reconnect = 1;
    ydbx_peer *backup = NULL;
    OK(ydbx_connect(argv[1], &o, &backup));
    OK(ydbx_register(backup, "main", "/y", OWNER(.priority = 5, .group = "y"), &reg_));
    owner_is(backup, 0);
    OK(ydbx_register(p, "shared", "/z", OWNER(), &gone_));
    give_load(p, NULL);
    /* a call that the peer does not answer */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_CALL);
    r.datastore = "main";
    r.path = "/x";
    r.timeout_ms = 60000;
    uint64_t started = 0;
    OK(ydbx_start(plain, &r, &started));
    uint64_t call = wait_for(p, YDBX_EVENT_CALL);

    step("ready"); /* the hub is gone now */
    ydbx_events *none = NULL;
    ydbx_status ended = YDBX_OK;
    for (int tries = 0; tries < 400 && ended == YDBX_OK; tries++) {
        ended = ydbx_poll(plain, 50, &none);
        ydbx_events_free(none);
        none = NULL;
    }
    CHECK(ended == YDBX_NOT_CONNECTED && ydbx_connected(plain) == 0);
    ydbx_close(plain);
    /* the call is cancelled, then the loss is told */
    int next = -1;
    CHECK(wait_with(p, YDBX_EVENT_CANCELLED, YDBX_EVENT_LOST, &next) == call);
    CHECK(next == YDBX_EVENT_LOST);
    CHECK(ydbx_connected(p) == 0);
    /* a write of data that the peer holds goes into the local data */
    OK(ydbx_merge(p, "main", "/x/if[name=e0]/mtu", "9000", 0));
    ydbx_content *c = NULL;
    OK(ydbx_read(p, "main", "/x/if[name=e0]/mtu", &c));
    CHECK(c->yaml && strstr(c->yaml, "9000") && c->stale_count == 1);
    ydbx_content_free(c);
    c = NULL;
    /* each other request needs the hub */
    FAILS(ydbx_merge(p, "main", "/y", "1", 0), YDBX_NOT_CONNECTED, NULL);
    FAILS(ydbx_get(p, "main", "/x", &c), YDBX_NOT_CONNECTED, NULL);
    FAILS(ydbx_delete(p, "main", "/x/none"), YDBX_REMOTE, "missing");

    step("lost"); /* a new hub is there now */
    /* the backup connects first, so it is the active peer of the group, and the first peer waits */
    wait_for(backup, YDBX_EVENT_CONNECTED);
    /* The new hub has no datastore `shared`. So the first peer gets the list of what is
     * not restored, and no event of kind connected. The connection works. */
    int result = owner_is(p, 0);
    if (result == -1)
        result = restore_result(p);
    CHECK(result == YDBX_EVENT_RESTORE_FAILED && ydbx_connected(p) == 1);
    FAILS(ydbx_merge(p, "shared", "/z/v", "1", 0), YDBX_REMOTE, "bad_value");
    OK(ydbx_merge(backup, "main", "/y/v", "2", 0));
    ydbx_close(backup);
    owner_is(p, 1);
    OK(ydbx_merge(p, "main", "/y/v", "1", 0));
    CHECK(ydbx_connected(p) == 1);
    /* the first id is valid until ydbx_close */
    CHECK(strlen(first_id) > 0 && strlen(ydbx_id(p)) > 0);
    OK(ydbx_get(p, "main", "/x/if[name=e0]/mtu", &c));
    CHECK(c->yaml && strstr(c->yaml, "9000"));
    ydbx_content_free(c);
    ydbx_close(p);
    return 0;
}
