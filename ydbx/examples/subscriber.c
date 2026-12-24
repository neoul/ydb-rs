/*
 * A subscriber of the data of owner.c: it reads, subscribes, calls and shows the change.
 *
 *   cc -Iydbx/include -o subscriber ydbx/examples/subscriber.c LIBDIR/libydbx.so -Wl,-rpath,LIBDIR
 *   ./subscriber [hub address]
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ydbx.h"

static void check(ydbx_status status, const char *what) {
    if (status != YDBX_OK) {
        const ydbx_error *e = ydbx_last_error();
        fprintf(stderr, "%s: %s\n", what, e ? e->message : "no detail");
        exit(1);
    }
}

/* The text of a YAML scalar, without the end of line. */
static int length(const char *yaml) { return (int)strcspn(yaml, "\n"); }

int main(int argc, char **argv) {
    const char *addr = argc > 1 ? argv[1] : "unix-abstract://yhub";
    ydbx_options options;
    ydbx_options_init(&options, "subscriber");
    ydbx_peer *peer = NULL;
    check(ydbx_connect(addr, &options, &peer), "connect");

    ydbx_content *content = NULL;
    check(ydbx_get(peer, "main", "/demo/level", &content), "get");
    if (content->yaml)
        printf("level before: %.*s\n", length(content->yaml), content->yaml);
    ydbx_content_free(content);

    uint64_t sub = 0;
    ydbx_registration subscriber = {.roles = YDBX_ROLE_SUBSCRIBER,
                                    .flags = YDBX_REG_NO_INITIAL};
    check(ydbx_register(peer, "main", "/demo/**", &subscriber, &sub), "register");

    char *reply = NULL;
    check(ydbx_call(peer, "main", "/demo", "5", 5000, &reply), "call");
    if (reply) {
        printf("reply: %.*s\n", length(reply), reply);
        ydbx_string_free(reply);
    }

    int seen = 0;
    for (int i = 0; i < 50 && !seen; i++) {
        ydbx_events *events = NULL;
        check(ydbx_poll(peer, 100, &events), "poll");
        for (size_t k = 0; k < events->count; k++) {
            const ydbx_event *e = &events->items[k];
            if (e->kind == YDBX_EVENT_CHANGE && e->yaml) {
                printf("change: %s = %.*s\n", e->path, length(e->yaml), e->yaml);
                seen = 1;
            }
        }
        ydbx_events_free(events);
    }

    ydbx_close(peer);
    return seen ? 0 : 1;
}
