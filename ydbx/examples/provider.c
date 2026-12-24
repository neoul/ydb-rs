/*
 * A provider with its own event loop. It owns /demo of the datastore `main`, and a call
 * sets /demo/level.
 *
 *   cargo build -p ydbx
 *   cc -Iydbx/include -o provider ydbx/examples/provider.c LIBDIR/libydbx.so -Wl,-rpath,LIBDIR
 *   yhub &
 *   ./provider [hub address]
 *
 * LIBDIR is the absolute path of the directory with libydbx.so. The program runs until
 * the connection to the hub is lost.
 */
#include <poll.h>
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

int main(int argc, char **argv) {
    const char *addr = argc > 1 ? argv[1] : "unix-abstract://yhub";
    ydbx_options options;
    ydbx_options_init(&options, "provider");
    ydbx_peer *peer = NULL;
    check(ydbx_connect(addr, &options, &peer), "connect");

    /* the data goes when this program goes */
    ydbx_registration owner = {.roles = YDBX_ROLE_OWNER, .handles = YDBX_HANDLE_CALL,
                               .on_lost = "remove"};
    uint64_t reg = 0;
    check(ydbx_register(peer, "main", "/demo", &owner, &reg), "register");
    /* The hub asks each owner for its data with a load. The answer is one tree from the
     * root. Until the hub has it, the other peers cannot change /demo
     * (docs/owner-load-design.md). */
    char level[64] = "1";
    int ready = 0;

    for (;;) {
        /* a program with more to do adds its own fds to this poll */
        struct pollfd fd = {ydbx_fd(peer), POLLIN, 0};
        if (poll(&fd, 1, -1) < 0) {
            perror("poll");
            return 1;
        }
        ydbx_events *events = NULL;
        check(ydbx_poll(peer, 0, &events), "poll");
        for (size_t i = 0; i < events->count; i++) {
            const ydbx_event *e = &events->items[i];
            if (e->kind == YDBX_EVENT_LOAD) {
                char data[96];
                snprintf(data, sizeof data, "demo: {level: %s}", level);
                check(ydbx_respond(peer, e->from, e->id, data), "respond");
            } else if (e->kind == YDBX_EVENT_LOADED && !ready++) {
                puts("ready");
                fflush(stdout);
            } else if (e->kind == YDBX_EVENT_APPLY) {
                /* a change of another peer at /demo: this program accepts each one */
                check(ydbx_respond(peer, e->from, e->id, NULL), "respond");
            }
            if (e->kind != YDBX_EVENT_CALL)
                continue;
            if (e->yaml) {
                snprintf(level, sizeof level, "%s", e->yaml);
                level[strcspn(level, "\n")] = 0;
                check(ydbx_merge(peer, "main", "/demo/level", e->yaml, 0), "merge");
                check(ydbx_respond(peer, e->from, e->id, "done"), "respond");
            } else {
                check(ydbx_respond_error(peer, e->from, e->id, "bad_value", "no level"),
                      "respond");
            }
        }
        ydbx_events_free(events);
    }
}
