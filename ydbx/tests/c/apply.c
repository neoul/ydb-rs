/* The owners of a path examine and apply a change before the datastore has it
 * (docs/transaction-design.md). */
#include <pthread.h>
#include <unistd.h>

#include "check.h"

/* The registration of an owner that applies, with more fields. One path has the owners of
 * one group only, so each owner of this test has a path of its own. */
#define APPLIER(...)                                                          \
    (&(ydbx_registration){.roles = YDBX_ROLE_OWNER, __VA_ARGS__})

/* An owner in its own thread, and what it got last. */
typedef struct {
    ydbx_peer *p;
    uint64_t reg;
    volatile int stop;
    volatile int refuse;  /* answer `invalid` to a check and to an apply */
    volatile int slow_ms; /* wait before each answer */
    volatile int checks, applies;
    size_t count;
    int op;
    /* the entry of the differences for the host or the first one, then the two trees of
     * the event: "(null)" is no data, and "(none)" is no trees */
    char path[64], old_yaml[64], new_yaml[64];
    char old_all[64], new_all[64];
    /* the path of the last entry, and if the event takes a change back */
    char last_path[64];
    int back;
    const char *want_path; /* the path of the event */
} owner;

static void copy(char *to, const char *from) {
    snprintf(to, 64, "%s", from ? from : "(null)");
}

static void *serve_owner(void *arg) {
    owner *o = arg;
    while (!o->stop) {
        ydbx_events *ev = NULL;
        OK(ydbx_poll(o->p, 20, &ev));
        for (size_t k = 0; k < ev->count; k++) {
            ydbx_event e = ev->items[k];
            if (e.kind != YDBX_EVENT_CHECK && e.kind != YDBX_EVENT_APPLY) {
                continue;
            }
            CHECK(e.reg == o->reg && strcmp(e.datastore, "running") == 0);
            CHECK(e.timeout_ms > 0 && strlen(e.from) > 0);
            CHECK(e.delta_count > 0 && e.deltas != NULL);
            CHECK(strcmp(e.path, o->want_path ? o->want_path : "/sys") == 0);
            /* the data of the paths before and after the change, from the root */
            ydbx_trees *trees = NULL;
            if (ydbx_change_trees(o->p, e.from, e.id, &trees) == YDBX_OK) {
                CHECK(trees->old_yaml != NULL || trees->new_yaml != NULL);
                copy(o->old_all, trees->old_yaml);
                copy(o->new_all, trees->new_yaml);
                ydbx_trees_free(trees);
            } else {
                CHECK(ydbx_last_error()->status == YDBX_INVALID && trees == NULL);
                copy(o->old_all, "(none)");
                copy(o->new_all, "(none)");
            }
            copy(o->last_path, e.deltas[e.delta_count - 1].path);
            o->back = e.back;
            o->count = e.delta_count;
            /* the entry of the host, or the first one */
            size_t d = 0;
            for (size_t i = 0; i < e.delta_count; i++) {
                if (strcmp(e.deltas[i].path, "/s:sys/host") == 0) {
                    d = i;
                }
            }
            o->op = e.deltas[d].op;
            copy(o->path, e.deltas[d].path);
            copy(o->old_yaml, e.deltas[d].old_yaml);
            copy(o->new_yaml, e.deltas[d].new_yaml);
            usleep(o->slow_ms * 1000);
            if (o->refuse) {
                OK(ydbx_respond_error(o->p, e.from, e.id, "invalid", "no such host"));
            } else {
                OK(ydbx_respond(o->p, e.from, e.id, NULL));
            }
            /* an event that has its answer has no trees */
            FAILS(ydbx_change_trees(o->p, e.from, e.id, &trees), YDBX_INVALID, NULL);
            FAILS(ydbx_change_trees(o->p, e.from, e.id, NULL), YDBX_INVALID, NULL);
            if (e.kind == YDBX_EVENT_CHECK) {
                o->checks++;
            } else {
                o->applies++;
            }
        }
        ydbx_events_free(ev);
    }
    return NULL;
}

/* An owner of `path` in `running` with `registration`, served by the thread `t`. */
static void own(owner *o, const char *addr, const char *name, const char *path,
                const ydbx_registration *registration, pthread_t *t) {
    memset(o, 0, sizeof *o);
    o->p = join(addr, name);
    o->want_path = path;
    OK(ydbx_register(o->p, "running", path, registration, &o->reg));
    keep_data(o->p, "running");
    CHECK(pthread_create(t, NULL, serve_owner, o) == 0);
}

/* The owner ends, so that a different owner can have its path. */
static void end(owner *o, pthread_t t) {
    o->stop = 1;
    CHECK(pthread_join(t, NULL) == 0);
    /* an owner that goes without this is lost, and its path stays closed */
    OK(ydbx_unregister(o->p, o->reg));
    ydbx_close(o->p);
}

static void wait_for(volatile int *n, int want) {
    for (int k = 0; k < 500 && *n < want; k++) {
        usleep(10 * 1000);
    }
    CHECK(*n == want);
}

/* An owner without a function for its events. */
static void *serve_nothing(void *arg) {
    owner *o = arg;
    while (!o->stop) {
        OK(ydbx_serve(o->p, 0, NULL));
        usleep(10 * 1000);
    }
    return NULL;
}

static void host_is(ydbx_peer *ui, const char *want) {
    ydbx_content *c = NULL;
    OK(ydbx_get(ui, "running", "/sys/host", &c));
    CHECK(c->yaml && strstr(c->yaml, want));
    ydbx_content_free(c);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    CHECK(ydbx_abi_version() == 17 && YDBX_ABI_VERSION == 17);
    ydbx_peer *ui = join(argv[1], "c-ui");

    /* An applier gets the differences of a change, and the data of its path before and
     * after it. The edit waits for its answer. */
    owner a, b, c, n;
    pthread_t ta, tb, tc, tn;
    own(&a, argv[1], "c-apply", "/sys", APPLIER(), &ta);
    OK(ydbx_merge(ui, "running", "/sys/host", "r1", 0));
    CHECK(a.applies == 1 && a.count == 1 && a.op == YDBX_DELTA_CREATED);
    CHECK(strcmp(a.path, "/s:sys/host") == 0);
    CHECK(strcmp(a.old_yaml, "(null)") == 0 && strstr(a.new_yaml, "r1"));
    /* the path had no data before, and the tree starts at the root */
    CHECK(strcmp(a.old_all, "(null)") == 0 && strcmp(a.new_all, "sys:\n  host: r1\n") == 0);
    CHECK(strcmp(a.last_path, "/s:sys/host") == 0 && a.back == 0);
    OK(ydbx_merge(ui, "running", "/sys/host", "r2", 0));
    CHECK(a.applies == 2 && a.op == YDBX_DELTA_MODIFIED);
    CHECK(strstr(a.old_yaml, "r1") && strstr(a.new_yaml, "r2"));
    CHECK(strstr(a.old_all, "host: r1") && strstr(a.new_all, "host: r2"));

    /* An error of an applier is the error of the edit. The applier that applied before
     * it gets a second apply, with the differences the other way. The owner of a deeper
     * path gets its part of the change, and the owner above gets all of it. */
    own(&b, argv[1], "c-refuse", "/sys/note", APPLIER(.priority = -1), &tb);
    b.refuse = 1;
    FAILS(ydbx_merge(ui, "running", "/sys", "{host: r3, note: n3}", 0), YDBX_REMOTE, "invalid");
    CHECK(strstr(ydbx_last_error()->message, "no such host"));
    wait_for(&a.applies, 4);
    CHECK(a.op == YDBX_DELTA_MODIFIED);
    CHECK(strstr(a.old_yaml, "r3") && strstr(a.new_yaml, "r2"));
    CHECK(strstr(a.old_all, "host: r3") && strstr(a.new_all, "host: r2"));
    CHECK(a.back == 1 && b.applies == 1 && b.back == 0);
    host_is(ui, "r2");
    end(&b, tb);

    /* an owner that examines: its error ends the edit before an apply */
    own(&c, argv[1], "c-check", "/sys/note",
        &(ydbx_registration){.roles = YDBX_ROLE_OWNER, .handles = YDBX_HANDLE_CHECK}, &tc);
    c.refuse = 1;
    FAILS(ydbx_merge(ui, "running", "/sys", "{host: r4, note: n4}", 0), YDBX_REMOTE, "invalid");
    CHECK(c.checks == 1 && a.applies == 4);
    c.refuse = 0;
    OK(ydbx_merge(ui, "running", "/sys", "{host: r4, note: n4}", 0));
    /* each owner applies, also one that names only the check */
    CHECK(c.checks == 2 && c.applies == 1 && a.applies == 5);
    /* each owner gets the data of its own path, with the part of an owner below */
    CHECK(strcmp(c.old_all, "(null)") == 0 && strstr(c.new_all, "n4"));
    CHECK(strstr(a.new_all, "host: r4") && strstr(a.new_all, "note: n4"));
    end(&c, tc);

    /* the time that the owners have */
    ydbx_edit_entry change = {YDBX_EDIT_MERGE, "/sys/host", "r5"};
    a.slow_ms = 500;
    FAILS(ydbx_edit_within(ui, "running", &change, 1, NULL, 0, 100), YDBX_REMOTE, "timeout");
    usleep(1000 * 1000);
    host_is(ui, "r4");
    OK(ydbx_edit_within(ui, "running", &change, 1, NULL, 0, 5000));
    host_is(ui, "r5");
    FAILS(ydbx_edit_within(ui, "running", &change, 1, NULL, 0, 60001), YDBX_REMOTE,
          "bad_value");
    OK(ydbx_merge(ui, "candidate", "/sys/host", "r6", 0));
    FAILS(ydbx_commit_within(ui, "candidate", 100), YDBX_REMOTE, "timeout");
    usleep(1000 * 1000);
    OK(ydbx_commit_within(ui, "candidate", 5000));
    host_is(ui, "r6");
    a.slow_ms = 0;
    /* 0 is the time of the hub */
    OK(ydbx_merge(ui, "candidate", "/sys/host", "r7", 0));
    OK(ydbx_commit_within(ui, "candidate", 0));
    change.yaml = "r8";
    OK(ydbx_edit_within(ui, "running", &change, 1, NULL, 0, 0));
    host_is(ui, "r8");
    /* a request that does not block has the time too, and 0 is its default */
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_EDIT);
    CHECK(r.timeout_ms == 0);
    ydbx_request_init(&r, YDBX_REQ_COMMIT);
    CHECK(r.timeout_ms == 0);
    ydbx_request_init(&r, YDBX_REQ_GET);
    CHECK(r.timeout_ms == 5000);

    /* a handle that the library does not know */
    ydbx_registration bad = {.roles = YDBX_ROLE_OWNER, .handles = 32};
    FAILS(ydbx_register(ui, "running", "/sys", &bad, &reg_), YDBX_INVALID, NULL);
    /* a path that the schema does not have */
    FAILS(ydbx_register(ui, "running", "/nothing", APPLIER(), &reg_), YDBX_REMOTE, "bad_value");

    /* an apply that no function gets: the answer is no_handler at once */
    memset(&n, 0, sizeof n);
    n.p = join(argv[1], "c-nobody");
    OK(ydbx_register(n.p, "running", "/sys/note", APPLIER(.priority = 5), &n.reg));
    keep_data(n.p, "running");
    CHECK(pthread_create(&tn, NULL, serve_nothing, &n) == 0);
    FAILS(ydbx_merge(ui, "running", "/sys/note", "n9", 0), YDBX_REMOTE, "no_handler");
    host_is(ui, "r8");

    /* An owner with more than one path, and with a pattern: it gets only the nodes that
     * its paths match and that change, in one event. */
    n.stop = 1;
    CHECK(pthread_join(tn, NULL) == 0);
    OK(ydbx_unregister(n.p, n.reg));
    ydbx_close(n.p);
    const char *more[] = {"/sys/note"};
    memset(&n, 0, sizeof n);
    n.p = join(argv[1], "c-paths");
    n.want_path = "/sys/*";
    OK(ydbx_register(n.p, "running", "/sys/*", APPLIER(), &n.reg));
    keep_data(n.p, "running");
    CHECK(pthread_create(&tn, NULL, serve_owner, &n) == 0);
    OK(ydbx_merge(ui, "running", "/sys", "{host: r10, note: n1}", 0));
    CHECK(n.applies == 1 && n.count == 2 && strcmp(n.last_path, "/s:sys/note") == 0);
    CHECK(strstr(n.old_all, "r8") && strstr(n.new_all, "r10"));
    n.stop = 1;
    CHECK(pthread_join(tn, NULL) == 0);
    OK(ydbx_unregister(n.p, n.reg));
    ydbx_close(n.p);
    memset(&n, 0, sizeof n);
    n.p = join(argv[1], "c-two");
    n.want_path = "/sys/host";
    /* this owner keeps no data, so it gets the differences and no trees */
    OK(ydbx_register(n.p, "running", "/sys/host",
                     APPLIER(.more_paths = more, .more_path_count = 1,
                             .flags = YDBX_REG_NO_LOCAL),
                     &n.reg));
    keep_data(n.p, "running");
    CHECK(pthread_create(&tn, NULL, serve_owner, &n) == 0);
    OK(ydbx_merge(ui, "running", "/sys/note", "n2", 0));
    CHECK(n.applies == 1 && n.count == 1 && strcmp(n.last_path, "/s:sys/note") == 0);
    CHECK(strcmp(n.old_all, "(none)") == 0 && strcmp(n.new_all, "(none)") == 0);
    /* two paths that can match one node, and a count without the paths */
    const char *same[] = {"/sys"};
    FAILS(ydbx_register(ui, "running", "/sys/host",
                        APPLIER(.more_paths = same, .more_path_count = 1), &reg_),
          YDBX_REMOTE, "bad_value");
    FAILS(ydbx_register(ui, "running", "/sys/host", APPLIER(.more_path_count = 1), &reg_),
          YDBX_INVALID, NULL);

    end(&a, ta);
    end(&n, tn);
    ydbx_close(ui);
    return 0;
}
