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
    check(ydbx_merge(peer, "main", "/demo", "{level: 1}", 0), "merge");
    puts("ready");
    fflush(stdout);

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
            if (e->kind != YDBX_EVENT_CALL)
                continue;
            if (e->yaml) {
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
