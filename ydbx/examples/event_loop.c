/*
 * The subscriber of subscriber.c, in an epoll loop: no function waits for the hub
 * (docs/event-loop.md). It works with owner.c.
 *
 *   cc -Iydbx/include -o event_loop ydbx/examples/event_loop.c LIBDIR/libydbx.so -Wl,-rpath,LIBDIR
 *   ./event_loop [hub address]
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>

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

/* What the program waits for. The next request starts when a reply arrives. */
struct app {
    ydbx_peer *peer;
    uint64_t get, subscribe, call;
    int replied, changed;
    char change[128];
};

static uint64_t start(struct app *app, ydbx_request_kind kind, const char *path,
                      const char *yaml) {
    ydbx_request r;
    ydbx_request_init(&r, kind);
    r.datastore = "main";
    r.path = path;
    r.yaml = yaml;
    /* only a request of YDBX_REQ_REGISTER uses it: a subscriber without the content of now */
    ydbx_registration subscriber = {.roles = YDBX_ROLE_SUBSCRIBER,
                                    .flags = YDBX_REG_NO_INITIAL};
    r.registration = &subscriber;
    uint64_t id = 0;
    check(ydbx_start(app->peer, &r, &id), "start");
    return id;
}

static void on_reply(struct app *app, uint64_t id, const ydbx_reply *reply) {
    if (reply->status != YDBX_OK) {
        fprintf(stderr, "reply: %s\n", reply->error->message);
        exit(1);
    }
    if (id == app->get) {
        if (reply->content->yaml)
            printf("level before: %.*s\n", length(reply->content->yaml),
                   reply->content->yaml);
        app->subscribe = start(app, YDBX_REQ_REGISTER, "/demo/**", NULL);
    } else if (id == app->subscribe) {
        app->call = start(app, YDBX_REQ_CALL, "/demo", "5");
    } else if (id == app->call) {
        if (reply->yaml)
            printf("reply: %.*s\n", length(reply->yaml), reply->yaml);
        app->replied = 1;
    }
}

/* The fd of the peer is readable: take all that arrived. */
static void on_readable(struct app *app) {
    ydbx_events *events = NULL;
    check(ydbx_poll(app->peer, 0, &events), "poll");
    for (size_t i = 0; i < events->count; i++) {
        const ydbx_event *e = &events->items[i];
        if (e->kind == YDBX_EVENT_REPLY) {
            on_reply(app, e->id, e->reply);
        } else if (e->kind == YDBX_EVENT_CHANGE && e->yaml) {
            snprintf(app->change, sizeof app->change, "change: %s = %.*s", e->path,
                     length(e->yaml), e->yaml);
            app->changed = 1;
        }
    }
    ydbx_events_free(events);
}

int main(int argc, char **argv) {
    const char *addr = argc > 1 ? argv[1] : "unix-abstract://yhub";
    ydbx_options options;
    ydbx_options_init(&options, "event-loop");
    struct app app = {0};
    /* ydbx_connect waits: connect before the loop starts */
    check(ydbx_connect(addr, &options, &app.peer), "connect");

    int loop = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event watch = {.events = EPOLLIN, .data = {.ptr = &app}};
    /* one fd for each peer, and it does not change: add it once */
    if (loop < 0 || epoll_ctl(loop, EPOLL_CTL_ADD, ydbx_fd(app.peer), &watch) < 0) {
        perror("epoll");
        return 1;
    }

    app.get = start(&app, YDBX_REQ_GET, "/demo/level", NULL);
    while (!app.replied || !app.changed) {
        struct epoll_event ready[8];
        /* the program adds its own fds to the same loop */
        int n = epoll_wait(loop, ready, 8, 10000);
        if (n <= 0) {
            fprintf(stderr, "no answer\n");
            return 1;
        }
        for (int i = 0; i < n; i++)
            on_readable(ready[i].data.ptr);
    }
    puts(app.change);
    ydbx_close(app.peer);
    return 0;
}
