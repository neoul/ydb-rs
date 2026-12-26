/* Callbacks: ydbx_serve calls the function of a request for each event of the request
 * (docs/callback-design.md). One thread serves both peers, as an event loop does. */
#include <time.h>

#include "check.h"

/* What a callback saw. */
typedef struct {
    int replies, changes, synced, calls, gets, cancelled, other;
    ydbx_status status;   /* of the last reply */
    char code[32];        /* of the last reply, or "" */
    char yaml[256];       /* of the last reply or change, or "" */
    char path[128];       /* of the last change, call or get */
    uint64_t id;          /* of the last reply */
    size_t unrefreshed;   /* of the last reply with content */
    int respond;          /* 1: answer a call or a get in the callback */
    void *arg;            /* the arg that the callback got */
} seen;

static void copy(char *to, size_t n, const char *from) {
    snprintf(to, n, "%s", from ? from : "");
}

static void note(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    seen *s = arg;
    s->arg = arg;
    switch (e->kind) {
    case YDBX_EVENT_REPLY:
        s->replies++;
        s->id = e->id;
        s->status = e->reply->status;
        copy(s->code, sizeof s->code, e->reply->error ? e->reply->error->code : NULL);
        copy(s->yaml, sizeof s->yaml,
             e->reply->content ? e->reply->content->yaml : e->reply->yaml);
        s->unrefreshed = e->reply->content ? e->reply->content->unrefreshed_count : 0;
        break;
    case YDBX_EVENT_CHANGE:
        s->changes++;
        copy(s->yaml, sizeof s->yaml, e->yaml);
        copy(s->path, sizeof s->path, e->path);
        break;
    case YDBX_EVENT_SYNCED:
        s->synced++;
        break;
    case YDBX_EVENT_CALL:
    case YDBX_EVENT_GET:
        if (e->kind == YDBX_EVENT_CALL)
            s->calls++;
        else
            s->gets++;
        copy(s->path, sizeof s->path, e->path);
        if (s->respond)
            OK(ydbx_respond(peer, e->from, e->id, "done: 1"));
        break;
    case YDBX_EVENT_CANCELLED:
        s->cancelled++;
        break;
    default:
        s->other++;
    }
}

static ydbx_peer *p, *ui;

/* Serve both peers, as a loop does, until `*count` is at least `want`, or 5 s. */
static void serve_until(const int *count, int want) {
    time_t end = time(NULL) + 5;
    while (*count < want) {
        CHECK(time(NULL) < end);
        struct pollfd f[2] = {{ydbx_fd(p), POLLIN, 0}, {ydbx_fd(ui), POLLIN, 0}};
        poll(f, 2, 50);
        OK(ydbx_serve(p, 0, NULL));
        OK(ydbx_serve(ui, 0, NULL));
    }
}

static uint64_t start_with(ydbx_peer *peer, int kind, const char *path, seen *s,
                           const ydbx_registration *registration) {
    ydbx_request r;
    ydbx_request_init(&r, kind);
    r.datastore = "main";
    r.path = path;
    r.registration = registration;
    if (s) {
        r.callback = note;
        r.arg = s;
    }
    uint64_t id = 0;
    OK(ydbx_start(peer, &r, &id));
    return id;
}

static uint64_t start(ydbx_peer *peer, int kind, const char *path, seen *s) {
    return start_with(peer, kind, path, s, NULL);
}

/* Start a registration. Its events go to `s`. */
static uint64_t start_reg(ydbx_peer *peer, const ydbx_registration *registration,
                          const char *path, seen *s) {
    return start_with(peer, YDBX_REQ_REGISTER, path, s, registration);
}

/* The checks of the functions that a callback cannot call. */
static int refused;

static void blocking_in_callback(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)e;
    (void)arg;
    ydbx_content *c = NULL;
    ydbx_datastores *ds = NULL;
    ydbx_peers *ps = NULL;
    ydbx_events *ev = NULL;
    char *reply = NULL;
    uint64_t sub = 0;
    ydbx_edit_entry ch = {YDBX_EDIT_MERGE, "/a", "1"};
    ydbx_status got[] = {
        ydbx_list_peers(peer, NULL, &ps),
        ydbx_register(peer, "main", "/a", OWNER(), &reg_),
        ydbx_register(peer, "main", "/a", REFRESHER(100), &reg_),
        ydbx_lock(peer, "main"),
        ydbx_unlock(peer, "main"),
        ydbx_commit(peer, "main"),
        ydbx_discard(peer, "main"),
        ydbx_validate(peer, "main"),
        ydbx_merge(peer, "main", "/a", "1", 0),
        ydbx_delete(peer, "main", "/a"),
        ydbx_remove(peer, "main", "/a"),
        ydbx_edit(peer, "main", &ch, 1, NULL, 0),
        ydbx_get(peer, "main", "/a", &c),
        ydbx_get_within(peer, "main", "/a", 100, &c),
        ydbx_event_send(peer, "main", "/a", "x: 1"),
        ydbx_register(peer, "main", "/a", SUBSCRIBER(), &sub),
        ydbx_unregister(peer, 1),
        ydbx_call(peer, "main", "/a", NULL, 100, &reply),
        ydbx_serve(peer, 0, NULL),
        ydbx_poll(peer, 0, &ev),
    };
    for (size_t k = 0; k < sizeof got / sizeof got[0]; k++) {
        if (got[k] != YDBX_IN_CALLBACK) {
            fprintf(stderr, "function %zu of the list was not refused\n", k);
            exit(1);
        }
    }
    /* the order of the list is not fixed in C, so check one message alone */
    CHECK(ydbx_get(peer, "main", "/a", &c) == YDBX_IN_CALLBACK);
    CHECK(ydbx_last_error()->status == YDBX_IN_CALLBACK && ydbx_last_error()->code == NULL);
    CHECK(strstr(ydbx_last_error()->message, "ydbx_get"));
    CHECK(strstr(ydbx_last_error()->message, "ydbx_start"));
    /* the non-blocking functions work */
    OK(ydbx_get_datastores(peer, &ds));
    ydbx_datastores_free(ds);
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_GET);
    r.datastore = "main";
    r.path = "/a";
    uint64_t id = 0;
    OK(ydbx_start(peer, &r, &id));
    refused++;
}

/* A callback that closes its peer. */
static int after_close;

static void close_in_callback(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    (void)e;
    (void)arg;
    if (after_close++ == 0)
        ydbx_close(peer);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    CHECK(ydbx_abi_version() == 17);
    p = join(argv[1], "c-cb-p");
    ui = join(argv[1], "c-cb-ui");

    /* request_init: no callback */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_GET);
    CHECK(r.callback == NULL && r.arg == NULL);

    /* a reply goes to the callback of its request, with its arg */
    seen get = {0}, all = {0};
    OK(ydbx_set_callback(ui, note, &all));
    uint64_t id = start(ui, YDBX_REQ_GET, "/x", &get);
    serve_until(&get.replies, 1);
    CHECK(get.id == id && get.status == YDBX_OK && get.arg == &get);
    CHECK(all.replies == 0);

    /* a reply of a request without a callback goes to the callback of the peer */
    start(ui, YDBX_REQ_GET, "/x", NULL);
    serve_until(&all.replies, 1);
    CHECK(all.arg == &all);

    /* without a callback of the peer, ydbx_serve drops the event */
    OK(ydbx_set_callback(ui, NULL, NULL));
    start(ui, YDBX_REQ_GET, "/x", NULL);
    size_t served = 0;
    for (time_t end = time(NULL) + 5; served == 0;) {
        CHECK(time(NULL) < end);
        OK(ydbx_serve(ui, 0, &served));
    }
    CHECK(all.replies == 1);
    FAILS(ydbx_set_callback(NULL, note, NULL), YDBX_INVALID, NULL);
    FAILS(ydbx_serve(NULL, 0, NULL), YDBX_INVALID, NULL);

    /* a subscription: its reply, synced and changes. Two subscriptions both get a change. */
    seen sub = {0}, wide = {0};
    OK(ydbx_register(p, "main", "/x", OWNER(), &reg_));
    start_reg(ui, SUBSCRIBER(), "/x/**", &sub);
    start_reg(ui, SUBSCRIBER(), "/**", &wide);
    serve_until(&sub.synced, 1);
    serve_until(&wide.synced, 1);
    CHECK(sub.replies == 1 && sub.status == YDBX_OK);
    OK(ydbx_merge(p, "main", "/x/y", "7", 0));
    serve_until(&sub.changes, 1);
    serve_until(&wide.changes, 1);
    CHECK(strcmp(sub.path, "/x/y") == 0 && strstr(sub.yaml, "7"));

    /* a subscription that fails gets its reply and nothing more */
    seen bad = {0};
    start_reg(ui, SUBSCRIBER(.flags = YDBX_REG_NO_LOCAL), "bad", &bad);
    serve_until(&bad.replies, 1);
    CHECK(bad.status == YDBX_REMOTE && strcmp(bad.code, "bad_value") == 0);

    /* an owner gets the calls at its path and below. The owner with the longer path wins. */
    seen svc = {0}, deep = {0}, call = {0};
    svc.respond = deep.respond = 1;
    start_reg(p, OWNER(), "/svc", &svc);
    start_reg(p, OWNER(), "/svc/deep", &deep);
    serve_until(&svc.replies, 1);
    serve_until(&deep.replies, 1);
    start(ui, YDBX_REQ_CALL, "/svc/reset", &call);
    serve_until(&call.replies, 1);
    CHECK(svc.calls == 1 && strcmp(svc.path, "/svc/reset") == 0);
    CHECK(call.status == YDBX_OK && strstr(call.yaml, "done"));
    start(ui, YDBX_REQ_CALL, "/svc/deep/x", &call);
    serve_until(&call.replies, 2);
    CHECK(deep.calls == 1 && svc.calls == 1);

    /* a call that the owner does not answer in time: the owner gets cancelled */
    svc.respond = 0;
    ydbx_request_init(&r, YDBX_REQ_CALL);
    r.datastore = "main";
    r.path = "/svc/slow";
    r.timeout_ms = 200;
    r.callback = note;
    r.arg = &call;
    OK(ydbx_start(ui, &r, NULL));
    serve_until(&svc.cancelled, 1);
    serve_until(&call.replies, 3);
    CHECK(svc.calls == 2 && strcmp(call.code, "timeout") == 0);

    /* an owner with refresh_ms gets an event for its first data, and one for a read */
    seen stats = {0}, read = {0};
    stats.respond = 1;
    ydbx_request_init(&r, YDBX_REQ_REGISTER);
    r.datastore = "main";
    r.path = "/stats";
    r.registration = REFRESHER(1);
    r.callback = note;
    r.arg = &stats;
    OK(ydbx_start(p, &r, NULL));
    serve_until(&stats.other, 1); /* YDBX_EVENT_LOAD_RESULT */
    CHECK(stats.replies == 1 && stats.gets == 1);
    start(ui, YDBX_REQ_GET, "/stats", &read);
    serve_until(&read.replies, 1);
    CHECK(stats.gets == 2 && read.status == YDBX_OK && read.unrefreshed == 0);

    /* a call and a get that no callback gets: the answer is no_handler at once */
    OK(ydbx_register(p, "main", "/bare", OWNER(), &reg_));
    OK(ydbx_register(p, "main", "/cold", REFRESHER(1), &reg_));
    seen orphan = {0};
    time_t begin = time(NULL);
    start(ui, YDBX_REQ_CALL, "/bare", &orphan);
    serve_until(&orphan.replies, 1);
    CHECK(orphan.status == YDBX_REMOTE && strcmp(orphan.code, "no_handler") == 0);
    start(ui, YDBX_REQ_GET, "/cold", &orphan);
    serve_until(&orphan.replies, 2);
    CHECK(orphan.status == YDBX_OK && orphan.unrefreshed == 1);
    CHECK(time(NULL) - begin < 4);

    /* a callback cannot call a blocking function, ydbx_serve or ydbx_poll */
    ydbx_request_init(&r, YDBX_REQ_GET);
    r.datastore = "main";
    r.path = "/x";
    r.callback = blocking_in_callback;
    OK(ydbx_start(ui, &r, NULL));
    serve_until(&refused, 1);

    /* ydbx_serve takes at most `max` events. The fd stays readable for the rest. First
     * drop what still waits, such as the reply of the request of blocking_in_callback. */
    struct timespec wait = {0, 200 * 1000 * 1000};
    nanosleep(&wait, NULL);
    OK(ydbx_serve(ui, 0, NULL));
    seen some = {0};
    for (int k = 0; k < 3; k++)
        start(ui, YDBX_REQ_GET, "/x", &some);
    struct pollfd f = {ydbx_fd(ui), POLLIN, 0};
    CHECK(poll(&f, 1, 5000) == 1);
    nanosleep(&wait, NULL);
    OK(ydbx_serve(ui, 1, &served));
    CHECK(served == 1 && some.replies == 1);
    CHECK(poll(&f, 1, 0) == 1);
    serve_until(&some.replies, 3);

    /* ydbx_close in a callback: the peer closes when ydbx_serve returns, and the other
     * events get no callback */
    ydbx_request_init(&r, YDBX_REQ_GET);
    r.datastore = "main";
    r.path = "/x";
    r.callback = close_in_callback;
    OK(ydbx_start(ui, &r, NULL));
    OK(ydbx_start(ui, &r, NULL));
    CHECK(poll(&f, 1, 5000) == 1);
    nanosleep(&wait, NULL);
    OK(ydbx_serve(ui, 0, NULL));
    CHECK(after_close == 1);

    ydbx_close(p);
    return 0;
}
