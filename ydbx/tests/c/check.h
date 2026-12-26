#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ydbx.h"

#define CHECK(c)                                                              \
    do {                                                                      \
        if (!(c)) {                                                           \
            const ydbx_error *e_ = ydbx_last_error();                         \
            fprintf(stderr, "%s:%d: %s (%s)\n", __FILE__, __LINE__, #c,       \
                    e_ ? e_->message : "no error");                           \
            exit(1);                                                          \
        }                                                                     \
    } while (0)

#define OK(c) CHECK((c) == YDBX_OK)

/* The call fails with `status`, and the error has `code_` (or no code). */
#define FAILS(c, status_, code_)                                              \
    do {                                                                      \
        CHECK((c) == (status_));                                              \
        const ydbx_error *f_ = ydbx_last_error();                             \
        CHECK(f_ && f_->status == (status_) && f_->message);                  \
        if (code_)                                                            \
            CHECK(f_->code && strcmp(f_->code, (code_) ? (code_) : "") == 0); \
    } while (0)

/* The registration of an owner that answers calls, with more fields. */
#define OWNER(...)                                                            \
    (&(ydbx_registration){.roles = YDBX_ROLE_OWNER, .handles = YDBX_HANDLE_CALL, __VA_ARGS__})
/* An owner that answers calls and gives fresh data, at most once in `ms`. */
#define REFRESHER(ms, ...)                                                    \
    (&(ydbx_registration){.roles = YDBX_ROLE_OWNER,                           \
                          .handles = YDBX_HANDLE_CALL,                        \
                          .refresh_ms = (ms), __VA_ARGS__})
/* The registration of a subscriber, with more fields. */
#define SUBSCRIBER(...) (&(ydbx_registration){.roles = YDBX_ROLE_SUBSCRIBER, __VA_ARGS__})

/* Answer the first `get` of the hub for a new owner registration of `p` with `yaml` (NULL: the
 * owner has no data), and wait for the result. After it, the paths of the registration
 * are open for the other peers (docs/owner-load-design.md). The other events of that time
 * are lost. */
static void give_data(ydbx_peer *p, const char *yaml) __attribute__((unused));
static void give_data(ydbx_peer *p, const char *yaml) {
    for (int k = 0; k < 500; k++) {
        ydbx_events *list = NULL;
        OK(ydbx_poll(p, 20, &list));
        int done = 0;
        for (size_t i = 0; i < list->count; i++) {
            const ydbx_event *e = &list->items[i];
            if (e->kind == YDBX_EVENT_GET) {
                OK(ydbx_respond(p, e->from, e->id, yaml));
            } else if (e->kind == YDBX_EVENT_LOAD_RESULT) {
                CHECK(e->code == NULL);
                done = 1;
            }
        }
        ydbx_events_free(list);
        if (done) {
            return;
        }
    }
    CHECK(!"no result of the data");
}

/* [give_data] for an owner whose data is what the hub has in `datastore` now. */
static void keep_data(ydbx_peer *p, const char *datastore) __attribute__((unused));
static void keep_data(ydbx_peer *p, const char *datastore) {
    ydbx_content *now = NULL;
    OK(ydbx_get(p, datastore, "/", &now));
    give_data(p, now->yaml);
    ydbx_content_free(now);
}

/* If `e` is the `get` of the hub, answer it with the data that the peer held before it connected
 * again (NULL after the first registration). */
static void answer_get(ydbx_peer *p, const ydbx_event *e) __attribute__((unused));
static void answer_get(ydbx_peer *p, const ydbx_event *e) {
    if (e->kind == YDBX_EVENT_GET) {
        OK(ydbx_respond(p, e->from, e->id, e->yaml));
    }
}

/* The number of a registration that the test does not use. */
static uint64_t reg_ __attribute__((unused));

static ydbx_peer *join(const char *addr, const char *name) {
    ydbx_options o;
    ydbx_options_init(&o, name);
    ydbx_peer *p = NULL;
    OK(ydbx_connect(addr, &o, &p));
    CHECK(p);
    return p;
}
