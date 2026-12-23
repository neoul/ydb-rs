#include <pthread.h>

#include "check.h"

/* Wait on the fd, as an event loop does, until an event of `kind` arrives. */
static ydbx_event next(ydbx_peer *p, ydbx_event_kind kind, ydbx_events **keep) {
    for (int i = 0; i < 100; i++) {
        struct pollfd f = {ydbx_fd(p), POLLIN, 0};
        CHECK(poll(&f, 1, 100) >= 0);
        ydbx_events *ev = NULL;
        OK(ydbx_poll(p, 0, &ev));
        for (size_t k = 0; k < ev->count; k++) {
            if (ev->items[k].kind == kind) {
                *keep = ev;
                return ev->items[k];
            }
        }
        ydbx_events_free(ev);
    }
    fprintf(stderr, "no event of kind %d\n", (int)kind);
    exit(1);
}

/* Does the provider get the call and, in the same poll or later, its cancel? */
static int cancelled(ydbx_peer *p) {
    for (int i = 0; i < 100; i++) {
        ydbx_events *ev = NULL;
        OK(ydbx_poll(p, 100, &ev));
        for (size_t k = 0; k < ev->count; k++) {
            if (ev->items[k].kind == YDBX_EVENT_CANCELLED) {
                CHECK(strlen(ev->items[k].from) > 0);
                ydbx_events_free(ev);
                return 1;
            }
        }
        ydbx_events_free(ev);
    }
    return 0;
}

/* The provider, on its own thread with its own peer. */
static void *serve(void *arg) {
    ydbx_peer *p = arg;
    for (int n = 0; n < 2; n++) {
        ydbx_events *keep = NULL;
        ydbx_event call = next(p, YDBX_EVENT_CALL, &keep);
        CHECK(strcmp(call.path, "/x") == 0 && strcmp(call.datastore, "main") == 0);
        CHECK(call.timeout_ms > 0 && strlen(call.from) > 0);
        if (call.yaml && strstr(call.yaml, "no")) {
            FAILS(ydbx_respond_error(p, call.from, call.id, "nonsense", "no"), YDBX_INVALID, NULL);
            OK(ydbx_respond_error(p, call.from, call.id, "denied", "not today"));
        } else {
            OK(ydbx_respond(p, call.from, call.id, "done"));
        }
        ydbx_events_free(keep);
    }
    return NULL;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-provider");
    ydbx_peer *ui = join(argv[1], "c-ui");
    OK(ydbx_register(p, "main", "/x", OWNER(.on_lost = "remove"), &reg_));
    CHECK(ydbx_fd(p) >= 0 && ydbx_fd(NULL) == -1);

    uint64_t sub = 0;
    FAILS(ydbx_register(ui, "main", "bad", SUBSCRIBER(.flags = YDBX_REG_NO_LOCAL), &sub), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_register(ui, "main", "/x/**", SUBSCRIBER(), NULL), YDBX_INVALID, NULL);
    OK(ydbx_register(ui, "main", "/x/**", SUBSCRIBER(.flags = YDBX_REG_NO_INITIAL), &sub));

    ydbx_events *keep = NULL;
    OK(ydbx_merge(p, "main", "/x/y", "1", 0));
    ydbx_event e = next(ui, YDBX_EVENT_CHANGE, &keep);
    CHECK(e.reg == sub && strcmp(e.path, "/x/y") == 0 && e.yaml && e.yaml[0] == '1');
    ydbx_events_free(keep);
    OK(ydbx_delete(p, "main", "/x/y"));
    e = next(ui, YDBX_EVENT_CHANGE, &keep);
    CHECK(e.yaml == NULL);
    ydbx_events_free(keep);
    OK(ydbx_event_send(p, "main", "/x", "alarm"));
    e = next(ui, YDBX_EVENT_EVENT, &keep);
    CHECK(strstr(e.yaml, "alarm"));
    ydbx_events_free(keep);
    FAILS(ydbx_event_send(ui, "main", "/x", "alarm"), YDBX_REMOTE, "not_owner");

    pthread_t t;
    CHECK(pthread_create(&t, NULL, serve, p) == 0);
    char *reply = NULL;
    OK(ydbx_call(ui, "main", "/x", "yes", 5000, &reply));
    CHECK(reply && strstr(reply, "done"));
    ydbx_string_free(reply);
    FAILS(ydbx_call(ui, "main", "/x", "no", 5000, &reply), YDBX_REMOTE, "denied");
    CHECK(reply == NULL);
    CHECK(pthread_join(t, NULL) == 0);
    FAILS(ydbx_call(ui, "main", "/nobody", NULL, 5000, &reply), YDBX_REMOTE, "no_owner");

    /* a call that the provider does not answer in time */
    FAILS(ydbx_call(ui, "main", "/x", NULL, 200, &reply), YDBX_REMOTE, "timeout");
    CHECK(cancelled(p));

    /* a change that is larger than a message of the peer comes in parts */
    {
        ydbx_options o;
        ydbx_options_init(&o, "c-small");
        o.max_frame = 1024;
        ydbx_peer *small = NULL;
        OK(ydbx_connect(argv[1], &o, &small));
        uint64_t big = 0;
        OK(ydbx_register(small, "main", "/x/big/**", SUBSCRIBER(.flags = YDBX_REG_NO_INITIAL), &big));
        char yaml[4096] = "{";
        for (int i = 0; i < 40; i++)
            snprintf(yaml + strlen(yaml), sizeof yaml - strlen(yaml), "k%d: v%040d, ", i, i);
        strcat(yaml, "}");
        OK(ydbx_merge(p, "main", "/x/big", yaml, 0));
        int parts = 0, more = 1;
        for (int i = 0; i < 100 && more; i++) {
            ydbx_events *ev = NULL;
            OK(ydbx_poll(small, 100, &ev));
            for (size_t k = 0; k < ev->count; k++) {
                /* no event comes after the last part */
                CHECK(more && ev->items[k].kind == YDBX_EVENT_CHANGE && ev->items[k].reg == big);
                more = ev->items[k].more;
                parts++;
            }
            ydbx_events_free(ev);
        }
        CHECK(!more && parts > 1);
        /* a small change is whole */
        OK(ydbx_merge(p, "main", "/x/big/k0", "1", 0));
        e = next(small, YDBX_EVENT_CHANGE, &keep);
        CHECK(e.more == 0);
        ydbx_events_free(keep);
        ydbx_close(small);
    }

    /* the data of a provider that is gone */
    OK(ydbx_register(p, "main", "/x/s", OWNER(), &reg_));
    OK(ydbx_merge(p, "main", "/x/s", "1", 0));
    ydbx_close(p);
    e = next(ui, YDBX_EVENT_STALE, &keep);
    CHECK(e.reg == sub && strstr(e.path, "/x/s"));
    ydbx_events_free(keep);
    ydbx_content *content = NULL;
    OK(ydbx_get(ui, "main", "/x/s", &content));
    CHECK(content->stale_count == 1 && strstr(content->stale[0], "/x/s"));
    ydbx_content_free(content);

    OK(ydbx_unregister(ui, sub));
    FAILS(ydbx_unregister(ui, sub), YDBX_REMOTE, "bad_value");
    ydbx_close(ui);
    return 0;
}
