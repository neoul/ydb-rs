/* A get that asks the provider for fresh data first (docs/pull-read-design.md). */
#include <pthread.h>
#include <unistd.h>

#include "check.h"

/* The provider: answer one refresh with fresh data, then refuse one. */
static void *provide(void *arg) {
    ydbx_peer *p = arg;
    for (int n = 0; n < 2;) {
        ydbx_events *ev = NULL;
        OK(ydbx_poll(p, 100, &ev));
        for (size_t k = 0; k < ev->count; k++) {
            ydbx_event e = ev->items[k];
            if (e.kind != YDBX_EVENT_REFRESH) {
                continue;
            }
            CHECK(strcmp(e.datastore, "main") == 0 && strcmp(e.path, "/stats") == 0);
            CHECK(e.timeout_ms > 0 && strlen(e.from) > 0 && e.yaml == NULL);
            if (n == 0) {
                OK(ydbx_merge(p, "main", "/stats", "rx: 5", 0));
                OK(ydbx_respond(p, e.from, e.id, NULL));
            } else {
                OK(ydbx_respond_error(p, e.from, e.id, "denied", "no counters"));
            }
            n++;
        }
        ydbx_events_free(ev);
    }
    return NULL;
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-stats");
    ydbx_peer *ui = join(argv[1], "c-ui");
    /* an owner that gives fresh data states the time */
    FAILS(ydbx_register(p, "main", "/stats", REFRESHER(0), &reg_), YDBX_REMOTE, "bad_value");
    /* a time is only for an owner that gives fresh data */
    FAILS(ydbx_register(p, "main", "/stats", OWNER(.refresh_ms = 5), &reg_), YDBX_REMOTE,
          "bad_value");
    OK(ydbx_register(p, "main", "/stats", REFRESHER(1), &reg_));
    pthread_t t;
    CHECK(pthread_create(&t, NULL, provide, p) == 0);

    ydbx_content *c = NULL;
    OK(ydbx_get(ui, "main", "/stats", &c));
    CHECK(c->yaml && strstr(c->yaml, "rx: 5") && c->unrefreshed_count == 0);
    ydbx_content_free(c);
    usleep(150 * 1000);
    OK(ydbx_get_within(ui, "main", "/stats", 2000, &c));
    CHECK(c->yaml && strstr(c->yaml, "rx: 5"));
    CHECK(c->unrefreshed_count == 1 && strcmp(c->unrefreshed[0], "/stats") == 0);
    ydbx_content_free(c);
    FAILS(ydbx_get_within(ui, "main", "/stats", 0, &c), YDBX_REMOTE, "bad_value");
    CHECK(pthread_join(t, NULL) == 0);

    /* the same with a request that does not block */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_REGISTER);
    CHECK(r.registration == NULL);
    r.datastore = "main";
    r.path = "/other";
    r.registration = REFRESHER(1000);
    uint64_t id = 0;
    OK(ydbx_start(p, &r, &id));

    ydbx_close(ui);
    ydbx_close(p);
    return 0;
}
