#include <poll.h>

#include "check.h"

/* What a poll gave and the test did not look at yet. */
static ydbx_events *held[64];
static size_t held_count;

/* Wait on the fd until an event of `kind` (and of `id`, if not 0) arrives. Each result of
 * ydbx_poll is kept until the end. */
static const ydbx_event *next(ydbx_peer *p, ydbx_event_kind kind, uint64_t id) {
    static int seen[64][16];
    static ydbx_peer *owner[64];
    for (int i = 0; i < 100; i++) {
        for (size_t h = 0; h < held_count; h++) {
            for (size_t k = 0; owner[h] == p && k < held[h]->count && k < 16; k++) {
                const ydbx_event *e = &held[h]->items[k];
                if (!seen[h][k] && e->kind == kind && (id == 0 || e->id == id)) {
                    seen[h][k] = 1;
                    return e;
                }
            }
        }
        struct pollfd f = {ydbx_fd(p), POLLIN, 0};
        CHECK(poll(&f, 1, 100) >= 0);
        ydbx_events *ev = NULL;
        OK(ydbx_poll(p, 0, &ev));
        if (ev->count == 0) {
            ydbx_events_free(ev);
        } else {
            CHECK(held_count < 64);
            owner[held_count] = p;
            held[held_count++] = ev;
        }
    }
    fprintf(stderr, "no event of kind %d\n", (int)kind);
    exit(1);
}

static const ydbx_reply *reply(ydbx_peer *p, uint64_t id) {
    const ydbx_event *e = next(p, YDBX_EVENT_REPLY, id);
    CHECK(e->reply);
    return e->reply;
}

static uint64_t start(ydbx_peer *p, const ydbx_request *r) {
    uint64_t id = 0;
    OK(ydbx_start(p, r, &id));
    CHECK(id);
    return id;
}

static ydbx_request on(ydbx_request_kind kind, const char *datastore, const char *path) {
    ydbx_request r;
    ydbx_request_init(&r, kind);
    r.datastore = datastore;
    r.path = path;
    return r;
}

static void done(ydbx_peer *p, ydbx_request r) {
    const ydbx_reply *a = reply(p, start(p, &r));
    CHECK(a->status == YDBX_OK && a->answer == YDBX_ANSWER_DONE && !a->error);
}

static void refused(ydbx_peer *p, ydbx_request r, const char *code) {
    const ydbx_reply *a = reply(p, start(p, &r));
    CHECK(a->status == YDBX_REMOTE && a->error && a->error->status == YDBX_REMOTE);
    CHECK(strcmp(a->error->code, code) == 0 && a->error->message);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    CHECK(ydbx_abi_version() == 15);
    ydbx_peer *p = join(argv[1], "p");
    ydbx_peer *ui = join(argv[1], "ui");
    uint64_t id = 0;

    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_CALL);
    CHECK(r.kind == YDBX_REQ_CALL && r.registration == NULL && r.flags == 0);
    CHECK(r.timeout_ms == 5000);

    r = on(YDBX_REQ_REGISTER, "main", "/x");
    r.registration = OWNER();
    done(p, r);
    ydbx_change changes[] = {{YDBX_EDIT_MERGE, "/x/y", "1"}};
    r = on(YDBX_REQ_EDIT, "main", NULL);
    r.changes = changes;
    r.change_count = 1;
    done(p, r);
    r = on(YDBX_REQ_EVENT, "main", "/x");
    r.yaml = "alarm";
    done(p, r);
    done(p, on(YDBX_REQ_LOCK, "shared", NULL));
    done(p, on(YDBX_REQ_UNLOCK, "shared", NULL));
    done(p, on(YDBX_REQ_VALIDATE, "candidate", NULL));
    done(p, on(YDBX_REQ_COMMIT, "candidate", NULL));
    done(p, on(YDBX_REQ_DISCARD, "candidate", NULL));
    refused(p, on(YDBX_REQ_UNLOCK, "shared", NULL), "lock_denied");

    r = on(YDBX_REQ_GET, "main", "/x/y");
    const ydbx_reply *a = reply(p, start(p, &r));
    CHECK(a->status == YDBX_OK && a->answer == YDBX_ANSWER_CONTENT && a->content);
    CHECK(a->content->yaml && a->content->yaml[0] == '1' && strlen(a->content->version) > 0);

    r = on(YDBX_REQ_LIST_PEERS, NULL, NULL);
    r.name = "ui";
    a = reply(p, start(p, &r));
    CHECK(a->answer == YDBX_ANSWER_PEERS && a->peers && a->peers->count == 1);
    CHECK(strcmp(a->peers->items[0].id, ydbx_id(ui)) == 0);

    /* a registration has the id of its request */
    r = on(YDBX_REQ_REGISTER, "main", "/x/**");
    r.registration = SUBSCRIBER();
    uint64_t sub = start(ui, &r);
    CHECK(reply(ui, sub)->status == YDBX_OK);
    CHECK(next(ui, YDBX_EVENT_SYNCED, 0)->reg == sub);
    r = on(YDBX_REQ_UNREGISTER, NULL, NULL);
    r.reg = sub;
    done(ui, r);

    /* two calls at once, answered in the other order */
    r = on(YDBX_REQ_CALL, "main", "/x");
    r.yaml = "a";
    uint64_t first = start(ui, &r);
    r.yaml = "b";
    uint64_t second = start(ui, &r);
    const ydbx_event *one = next(p, YDBX_EVENT_CALL, 0);
    const ydbx_event *two = next(p, YDBX_EVENT_CALL, 0);
    OK(ydbx_respond(p, two->from, two->id, "B"));
    a = reply(ui, second);
    CHECK(a->status == YDBX_OK && a->answer == YDBX_ANSWER_CALL && a->yaml[0] == 'B');
    OK(ydbx_respond(p, one->from, one->id, NULL));
    a = reply(ui, first);
    CHECK(a->answer == YDBX_ANSWER_CALL && !a->yaml);

    /* a peer calls its own path */
    id = start(p, &r);
    const ydbx_event *own = next(p, YDBX_EVENT_CALL, 0);
    OK(ydbx_respond(p, own->from, own->id, "self"));
    CHECK(reply(p, id)->status == YDBX_OK);

    /* cancel */
    id = start(ui, &r);
    next(p, YDBX_EVENT_CALL, 0);
    OK(ydbx_cancel(ui, id));
    CHECK(next(p, YDBX_EVENT_CANCELLED, 0)->id == id);
    OK(ydbx_cancel(ui, id)); /* a second cancel does nothing */
    r = on(YDBX_REQ_GET, "main", "/x");
    id = start(ui, &r);
    FAILS(ydbx_cancel(ui, id), YDBX_INVALID, NULL);
    CHECK(reply(ui, id)->status == YDBX_OK);

    /* the hub ends a call that nobody answers */
    r = on(YDBX_REQ_CALL, "main", "/x");
    r.timeout_ms = 200;
    refused(ui, r, "timeout");

    /* a function that waits keeps the replies, and the fd says that they are there */
    r = on(YDBX_REQ_GET, "main", "/x");
    id = start(ui, &r);
    OK(ydbx_lock(ui, "shared"));
    OK(ydbx_unlock(ui, "shared"));
    struct pollfd waiting = {ydbx_fd(ui), POLLIN, 0};
    CHECK(poll(&waiting, 1, 1000) == 1);
    ydbx_events *got = NULL;
    OK(ydbx_poll(ui, 0, &got));
    CHECK(got->count == 1 && got->items[0].id == id && got->items[0].reply);
    ydbx_events_free(got);

    /* what cannot be sent is refused at once */
    FAILS(ydbx_start(p, NULL, &id), YDBX_INVALID, NULL);
    r = on(YDBX_REQ_GET, "main", "/x");
    FAILS(ydbx_start(p, &r, NULL), YDBX_INVALID, NULL);
    r.kind = 99;
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);
    r = on(YDBX_REQ_GET, NULL, "/x");
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);
    r = on(YDBX_REQ_EVENT, "main", "/x");
    r.yaml = "[";
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);
    r = on(YDBX_REQ_REGISTER, "main", "/y");
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL); /* no registration */
    r.registration = OWNER(.on_lost = "forget");
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);
    r = on(YDBX_REQ_EDIT, "main", NULL);
    r.change_count = 1; /* with no changes */
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);

    /* a request that does not fit in the send queue: YDBX_QUEUE_FULL, and the peer stays
     * connected */
    ydbx_options small;
    ydbx_options_init(&small, "c-small");
    CHECK(small.send_queue == 0);
    small.send_queue = 4096;
    ydbx_peer *q = NULL;
    OK(ydbx_connect(argv[1], &small, &q));
    OK(ydbx_register(q, "main", "/q", OWNER(), &reg_));
    static char big[8192];
    memset(big, 'v', sizeof big - 1);
    FAILS(ydbx_merge(q, "main", "/q/v", big, 0), YDBX_QUEUE_FULL, NULL);
    CHECK(strstr(ydbx_last_error()->message, "full"));
    r = on(YDBX_REQ_EDIT, "main", NULL);
    ydbx_change change = {YDBX_EDIT_MERGE, "/q/v", big};
    r.changes = &change;
    r.change_count = 1;
    FAILS(ydbx_start(q, &r, &id), YDBX_QUEUE_FULL, NULL);
    CHECK(ydbx_connected(q));
    OK(ydbx_merge(q, "main", "/q/v", "small", 0));
    ydbx_close(q);

    for (size_t h = 0; h < held_count; h++)
        ydbx_events_free(held[h]);
    ydbx_close(p);
    ydbx_close(ui);
    return 0;
}
