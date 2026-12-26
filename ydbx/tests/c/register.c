/* ydbx_register and ydbx_unregister: what a peer does at a path
 * (docs/register-design.md). */
#include "check.h"

/* Poll until an event of `kind` arrives. */
static ydbx_event next(ydbx_peer *p, ydbx_event_kind kind, ydbx_events **keep) {
    for (int i = 0; i < 100; i++) {
        ydbx_events *ev = NULL;
        OK(ydbx_poll(p, 100, &ev));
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

/* What the callback of a registration saw. */
typedef struct {
    int replies, changes, synced, calls, other, loaded;
    uint64_t id;  /* of the reply */
    uint64_t reg; /* of the last change or synced */
} seen;

static void note(ydbx_peer *peer, const ydbx_event *e, void *arg) {
    seen *s = arg;
    switch (e->kind) {
    case YDBX_EVENT_REPLY:
        CHECK(e->reply->status == YDBX_OK);
        s->replies++;
        s->id = e->id;
        break;
    case YDBX_EVENT_CHANGE:
        s->changes++;
        s->reg = e->reg;
        break;
    case YDBX_EVENT_SYNCED:
        s->synced++;
        s->reg = e->reg;
        break;
    case YDBX_EVENT_CALL:
        s->calls++;
        OK(ydbx_respond(peer, e->from, e->id, "done: 1"));
        break;
    case YDBX_EVENT_GET:
        /* each owner gives its data: this one has none */
        OK(ydbx_respond(peer, e->from, e->id, NULL));
        break;
    case YDBX_EVENT_LOAD_RESULT:
        CHECK(e->code == NULL);
        s->loaded++;
        break;
    default:
        s->other++;
    }
}

/* Serve the two peers until `*count` is `want`. */
static void serve(ydbx_peer *a, ydbx_peer *b, const int *count, int want) {
    for (int i = 0; i < 200 && *count < want; i++) {
        OK(ydbx_serve(a, 10, NULL));
        OK(ydbx_serve(b, 10, NULL));
    }
    CHECK(*count == want);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-owner");
    ydbx_peer *ui = join(argv[1], "c-ui");
    ydbx_events *keep = NULL;
    uint64_t own = 0, quiet = 0, watch = 0;

    /* an owner, and a subscriber that gets what the owner writes */
    ydbx_registration owner = {.roles = YDBX_ROLE_OWNER, .handles = YDBX_HANDLE_CALL,
                               .on_lost = "remove"};
    OK(ydbx_register(p, "main", "/x", &owner, &own));
    CHECK(own != 0);
    ydbx_registration subscriber = {.roles = YDBX_ROLE_SUBSCRIBER,
                                    .flags = YDBX_REG_NO_INITIAL};
    OK(ydbx_register(ui, "main", "/x/**", &subscriber, &watch));
    OK(ydbx_merge(p, "main", "/x/y", "1", 0));
    ydbx_event e = next(ui, YDBX_EVENT_CHANGE, &keep);
    CHECK(e.reg == watch && strcmp(e.path, "/x/y") == 0);
    /* only an event of the kind owner has a state */
    CHECK(e.state == YDBX_OWNER_NONE && YDBX_OWNER_NONE == 0);
    ydbx_events_free(keep);
    /* the owner did not give its data, so its path is closed for the other peers */
    FAILS(ydbx_merge(ui, "main", "/x/y", "2", 0), YDBX_REMOTE, "owner_lost");

    /* a call goes only to an owner that handles calls */
    ydbx_registration silent = {.roles = YDBX_ROLE_OWNER};
    OK(ydbx_register(p, "main", "/quiet", &silent, &quiet));
    char *reply = NULL;
    FAILS(ydbx_call(ui, "main", "/quiet/reset", NULL, 5000, &reply), YDBX_REMOTE, "no_owner");
    ydbx_request call;
    ydbx_request_init(&call, YDBX_REQ_CALL);
    call.datastore = "main";
    call.path = "/x/reset";
    uint64_t id = 0;
    OK(ydbx_start(ui, &call, &id));
    e = next(p, YDBX_EVENT_CALL, &keep);
    /* the call names the registration of the owner */
    CHECK(e.reg == own && strcmp(e.path, "/x/reset") == 0);
    OK(ydbx_respond(p, e.from, e.id, "done: 1"));
    ydbx_events_free(keep);
    e = next(ui, YDBX_EVENT_REPLY, &keep);
    CHECK(e.id == id && e.reply->status == YDBX_OK);
    ydbx_events_free(keep);

    /* the two roles in one request: its callback gets each event of the registration */
    seen s = {0};
    ydbx_registration both = {.roles = YDBX_ROLE_OWNER | YDBX_ROLE_SUBSCRIBER,
                              .handles = YDBX_HANDLE_CALL};
    ydbx_request r;
    ydbx_request_init(&r, YDBX_REQ_REGISTER);
    r.datastore = "main";
    r.path = "/both";
    r.registration = &both;
    r.callback = note;
    r.arg = &s;
    uint64_t reg = 0;
    OK(ydbx_start(p, &r, &reg));
    serve(p, ui, &s.synced, 1);
    CHECK(s.replies == 1 && s.id == reg && s.reg == reg);
    /* the answer without data deletes what is at the path, so the edit comes after it */
    serve(p, ui, &s.loaded, 1);
    ydbx_request edit;
    ydbx_edit_entry change = {YDBX_EDIT_MERGE, "/both/z", "1"};
    ydbx_request_init(&edit, YDBX_REQ_EDIT);
    edit.datastore = "main";
    edit.edits = &change;
    edit.edit_count = 1;
    OK(ydbx_start(p, &edit, &id));
    serve(p, ui, &s.changes, 1);
    CHECK(s.reg == reg);
    call.path = "/both/reset";
    OK(ydbx_start(ui, &call, &id));
    serve(p, ui, &s.calls, 1);
    CHECK(s.other == 0);

    /* a call at an owner without a callback does not go to the callback of an owner above it */
    uint64_t deep = 0;
    OK(ydbx_register(p, "main", "/both/deep", OWNER(), &deep));
    seen rest = {0};
    OK(ydbx_set_callback(p, note, &rest));
    call.path = "/both/deep/reset";
    OK(ydbx_start(ui, &call, &id));
    serve(p, ui, &rest.calls, 1);
    CHECK(s.calls == 1);
    OK(ydbx_set_callback(p, NULL, NULL));
    OK(ydbx_unregister(p, deep));

    /* unregister ends the two roles */
    ydbx_request_init(&r, YDBX_REQ_UNREGISTER);
    r.reg = reg;
    OK(ydbx_start(p, &r, &id));
    e = next(p, YDBX_EVENT_REPLY, &keep);
    CHECK(e.id == id && e.reply->status == YDBX_OK);
    ydbx_events_free(keep);
    FAILS(ydbx_event_send(p, "main", "/both", "alarm"), YDBX_REMOTE, "not_owner");
    CHECK(s.changes == 1);
    OK(ydbx_unregister(p, own));
    FAILS(ydbx_unregister(p, own), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_event_send(p, "main", "/x", "alarm"), YDBX_REMOTE, "not_owner");
    OK(ydbx_unregister(ui, watch));
    FAILS(ydbx_unregister(ui, watch), YDBX_REMOTE, "bad_value");

    /* a registration that the library cannot use */
    ydbx_registration none = {0};
    FAILS(ydbx_register(p, "main", "/a", &none, &own), YDBX_INVALID, NULL);
    FAILS(ydbx_register(p, "main", "/a", NULL, &own), YDBX_INVALID, NULL);
    FAILS(ydbx_register(p, "main", "/a", &owner, NULL), YDBX_INVALID, NULL);
    ydbx_registration bad = {.roles = 4};
    FAILS(ydbx_register(p, "main", "/a", &bad, &own), YDBX_INVALID, NULL);
    bad = (ydbx_registration){.roles = YDBX_ROLE_OWNER, .handles = 32};
    FAILS(ydbx_register(p, "main", "/a", &bad, &own), YDBX_INVALID, NULL);
    bad = (ydbx_registration){.roles = YDBX_ROLE_OWNER, .on_lost = "forget"};
    FAILS(ydbx_register(p, "main", "/a", &bad, &own), YDBX_INVALID, NULL);
    bad = (ydbx_registration){.roles = YDBX_ROLE_OWNER, .flags = 1};
    FAILS(ydbx_register(p, "main", "/a", &bad, &own), YDBX_INVALID, NULL);
    ydbx_request_init(&r, YDBX_REQ_REGISTER);
    r.datastore = "main";
    r.path = "/a";
    FAILS(ydbx_start(p, &r, &id), YDBX_INVALID, NULL);
    /* the hub refuses what a role cannot have */
    bad = (ydbx_registration){.roles = YDBX_ROLE_SUBSCRIBER, .handles = YDBX_HANDLE_CALL};
    FAILS(ydbx_register(p, "main", "/a", &bad, &own), YDBX_REMOTE, "bad_value");
    /* nothing stays of them */
    OK(ydbx_register(p, "main", "/a", &silent, &own));

    ydbx_close(p);
    ydbx_close(ui);
    return 0;
}
