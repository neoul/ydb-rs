/*
 * Two peers in a loop of the kind of the thread library of GNU Zebra, with callbacks
 * (docs/callback-design.md). No function waits for the hub after the start.
 *
 *   cc -Iydbx/include -o thread_loop ydbx/examples/thread_loop.c LIBDIR/libydbx.so -Wl,-rpath,LIBDIR
 *   ./thread_loop [hub address]
 *
 * The small loop below is written for this example. It contains no code of Zebra, Quagga
 * or ZebOS. In a daemon of that kind, use its own functions:
 *
 *   this example              thread library
 *   loop_add_read             thread_add_read (one time: add it again in the function)
 *   loop_add_timer            thread_add_timer_msec
 *   loop_fetch, loop_call     thread_fetch, thread_call
 *
 * "daemon" owns /demo. It answers a call and gives fresh /demo/stats when a peer reads it.
 * "cli" subscribes to /demo/level, calls /demo/reset and reads /demo/stats.
 */
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include "ydbx.h"

/* ---- A small loop: functions for one time on a read fd, and timers ---- */

struct task;
typedef void (*task_func)(struct task *t);

struct task {
    task_func func;
    void *arg;
    int fd;       /* -1 for a timer */
    long due_ms;  /* for a timer */
    int used;
};

#define TASKS 8
static struct task tasks[TASKS];

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000L + t.tv_nsec / 1000000L;
}

static void loop_add(task_func func, void *arg, int fd, long due_ms) {
    for (int k = 0; k < TASKS; k++) {
        if (!tasks[k].used) {
            tasks[k] = (struct task){func, arg, fd, due_ms, 1};
            return;
        }
    }
    fprintf(stderr, "no free task\n");
    exit(1);
}

static void loop_add_read(task_func func, void *arg, int fd) { loop_add(func, arg, fd, 0); }
static void loop_add_timer(task_func func, void *arg, long ms) {
    loop_add(func, arg, -1, now_ms() + ms);
}

/* Wait until a task is ready, take it out of the list, and give it. */
static int loop_fetch(struct task *out) {
    for (;;) {
        struct pollfd fds[TASKS];
        int index[TASKS], n = 0, wait = -1;
        for (int k = 0; k < TASKS; k++) {
            if (!tasks[k].used)
                continue;
            if (tasks[k].fd < 0) {
                long left = tasks[k].due_ms - now_ms();
                if (left <= 0) {
                    *out = tasks[k];
                    tasks[k].used = 0;
                    return 1;
                }
                if (wait < 0 || left < wait)
                    wait = (int)left;
            } else {
                fds[n] = (struct pollfd){tasks[k].fd, POLLIN, 0};
                index[n++] = k;
            }
        }
        if (n == 0 && wait < 0)
            return 0;
        if (poll(fds, n, wait) > 0) {
            for (int i = 0; i < n; i++) {
                if (fds[i].revents) {
                    *out = tasks[index[i]];
                    tasks[index[i]].used = 0;
                    return 1;
                }
            }
        }
    }
}

static void loop_call(struct task *t) { t->func(t); }

/* ---- The peers ---- */

static ydbx_peer *daemon_peer, *cli;
static int done;

static void check(ydbx_status status, const char *what) {
    if (status != YDBX_OK) {
        const ydbx_error *e = ydbx_last_error();
        fprintf(stderr, "%s: %s\n", what, e ? e->message : "no detail");
        exit(1);
    }
}

/* The text of a YAML scalar, without the end of line. */
static int length(const char *yaml) { return (int)strcspn(yaml, "\n"); }

static void send_request(ydbx_peer *peer, ydbx_request_kind kind, const char *path,
                         const char *yaml, ydbx_callback callback) {
    ydbx_request r;
    ydbx_request_init(&r, kind);
    r.datastore = "main";
    r.path = path;
    r.yaml = yaml;
    /* only a request of YDBX_REQ_REGISTER uses it */
    ydbx_registration subscriber = {.roles = YDBX_ROLE_SUBSCRIBER};
    r.registration = &subscriber;
    r.callback = callback;
    check(ydbx_start(peer, &r, NULL), "start");
}

/* A merge that does not wait: an edit of one change. */
static void merge(ydbx_peer *peer, const char *path, const char *yaml, ydbx_callback cb) {
    ydbx_change change = {YDBX_EDIT_MERGE, path, yaml};
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_EDIT);
    r.datastore = "main";
    r.changes = &change;
    r.change_count = 1;
    r.callback = cb;
    check(ydbx_start(peer, &r, NULL), "merge");
}

static void failed(const ydbx_event *e) {
    if (e->kind == YDBX_EVENT_REPLY && e->reply->status != YDBX_OK) {
        fprintf(stderr, "a request failed: %s\n",
                e->reply->error ? e->reply->error->message : "no detail");
        exit(1);
    }
}

static void cli_subscribed(ydbx_peer *peer, const ydbx_event *e, void *arg);

/* daemon: the events of its registration at /demo, and the replies of its edits */
static void on_demo(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)arg;
    failed(e);
    static int registered;
    switch (e->kind) {
    case YDBX_EVENT_REPLY:
        /* the first reply is the one of the registration: the client starts */
        if (!registered++)
            send_request(cli, YDBX_REQ_REGISTER, "/demo/level", NULL, cli_subscribed);
        break;
    case YDBX_EVENT_CALL:
        /* the hub applies the edit before it sends the answer */
        merge(peer, "/demo/level", "5", on_demo);
        check(ydbx_respond(peer, e->from, e->id, "done"), "respond");
        break;
    case YDBX_EVENT_REFRESH:
        merge(peer, "/demo/stats", "rx: 42", on_demo);
        check(ydbx_respond(peer, e->from, e->id, NULL), "respond");
        break;
    case YDBX_EVENT_LOAD:
        /* the hub asks each owner for its data: this one has none at its start */
        check(ydbx_respond(peer, e->from, e->id, NULL), "respond");
        break;
    case YDBX_EVENT_APPLY:
        /* a change of another peer at /demo: this program accepts each one */
        check(ydbx_respond(peer, e->from, e->id, NULL), "respond");
        break;
    default:
        break;
    }
}

static void cli_read(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)peer;
    (void)arg;
    failed(e);
    const char *yaml = e->reply->content->yaml;
    printf("stats: %.*s\n", length(yaml), yaml);
    done = 1;
}

static void cli_called(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)arg;
    failed(e);
    printf("reply: %.*s\n", length(e->reply->yaml), e->reply->yaml);
    send_request(peer, YDBX_REQ_GET, "/demo/stats", NULL, cli_read);
}

/* cli: the events of its subscription */
static void cli_subscribed(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)arg;
    failed(e);
    if (e->kind == YDBX_EVENT_SYNCED)
        send_request(peer, YDBX_REQ_CALL, "/demo/reset", NULL, cli_called);
    if (e->kind == YDBX_EVENT_CHANGE && e->yaml)
        printf("change: %s = %.*s\n", e->path, length(e->yaml), e->yaml);
}

/* The events that no request gets: here only a lost connection matters. */
static void on_other(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)peer;
    (void)arg;
    if (e->kind == YDBX_EVENT_ERROR) {
        fprintf(stderr, "error: %s\n", e->message);
        exit(1);
    }
}

/* The read function of a peer: serve its events, then add it again. */
static void on_readable(struct task *t) {
    ydbx_peer *peer = t->arg;
    /* at most 16 events, so the other tasks also run */
    check(ydbx_serve(peer, 16, NULL), "serve");
    loop_add_read(on_readable, peer, ydbx_fd(peer));
}

static void too_late(struct task *t) {
    (void)t;
    fprintf(stderr, "no answer in 5 s\n");
    exit(1);
}

int main(int argc, char **argv) {
    const char *addr = argc > 1 ? argv[1] : "unix-abstract://ydb-hub";
    ydbx_options o;
    ydbx_options_init(&o, "daemon");
    check(ydbx_connect(addr, &o, &daemon_peer), "connect");
    ydbx_options_init(&o, "cli");
    check(ydbx_connect(addr, &o, &cli), "connect");
    check(ydbx_set_callback(daemon_peer, on_other, NULL), "callback");
    check(ydbx_set_callback(cli, on_other, NULL), "callback");

    ydbx_request request;
    /* the owner of /demo answers calls and gives fresh data, at most once in a second */
    ydbx_registration owner = {.roles = YDBX_ROLE_OWNER,
                               .handles = YDBX_HANDLE_CALL | YDBX_HANDLE_REFRESH,
                               .refresh_ms = 1000};
    ydbx_request_init(&request, YDBX_REQ_REGISTER);
    request.datastore = "main";
    request.path = "/demo";
    request.registration = &owner;
    request.callback = on_demo;
    check(ydbx_start(daemon_peer, &request, NULL), "register");

    loop_add_read(on_readable, daemon_peer, ydbx_fd(daemon_peer));
    loop_add_read(on_readable, cli, ydbx_fd(cli));
    loop_add_timer(too_late, NULL, 5000);
    struct task t;
    while (!done && loop_fetch(&t))
        loop_call(&t);
    ydbx_close(cli);
    ydbx_close(daemon_peer);
    return done ? 0 : 1;
}
