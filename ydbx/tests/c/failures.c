/* Each function refuses what it cannot use. */
#include "check.h"

#define INVALID(c) FAILS(c, YDBX_INVALID, NULL)

int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-failures");
    ydbx_peer *none = NULL;
    uint64_t sub;
    char *reply;
    ydbx_content *content;
    ydbx_events *events;

    CHECK(ydbx_id(NULL) == NULL && ydbx_hub_id(NULL) == NULL);
    CHECK(ydbx_lease_ms(NULL) == 0 && ydbx_fd(NULL) == -1);
    ydbx_options_init(NULL, "x");

    INVALID(ydbx_get_datastores(NULL, NULL));
    INVALID(ydbx_get_datastores(p, NULL));
    INVALID(ydbx_list_peers(p, NULL, NULL));
    INVALID(ydbx_register(none, "main", "/x", OWNER(.on_lost = "keep"), &reg_));
    INVALID(ydbx_register(p, NULL, "/x", OWNER(), &reg_));
    INVALID(ydbx_register(p, "main", "/x", NULL, &reg_));
    INVALID(ydbx_lock(p, NULL));
    INVALID(ydbx_unlock(none, "shared"));
    INVALID(ydbx_commit(p, NULL));
    INVALID(ydbx_discard(p, NULL));
    INVALID(ydbx_validate(p, NULL));
    INVALID(ydbx_delete(p, "main", NULL));
    INVALID(ydbx_remove(p, "main", NULL));
    INVALID(ydbx_edit(p, "main", NULL, 1, NULL, 0));
    INVALID(ydbx_get(p, "main", "/", NULL));
    INVALID(ydbx_event_send(p, "main", "/x", NULL));
    INVALID(ydbx_unregister(none, 1));
    INVALID(ydbx_register(none, "main", "/x", SUBSCRIBER(), &sub));
    INVALID(ydbx_call(p, "main", "/x", NULL, 100, NULL));
    INVALID(ydbx_call(p, "main", NULL, NULL, 100, &reply));
    INVALID(ydbx_respond(p, NULL, 1, NULL));
    INVALID(ydbx_respond_error(p, "a", 1, NULL, "m"));
    INVALID(ydbx_poll(p, 0, NULL));
    INVALID(ydbx_poll(none, 0, &events));
    FAILS(ydbx_get(p, "nothing", "/", &content), YDBX_REMOTE, "bad_value");

    /* options that the library cannot use */
    ydbx_options o;
    ydbx_options_init(&o, NULL);
    INVALID(ydbx_connect(argv[1], &o, &none));
    ydbx_options_init(&o, "big");
    o.max_frame = (size_t)1 << 40;
    CHECK(ydbx_connect(argv[1], &o, &none) != YDBX_OK && none == NULL);
    /* and options that it uses */
    ydbx_options_init(&o, "small");
    o.lease_ms = 2000;
    o.connect_timeout_ms = 1000;
    o.provider = 0;
    OK(ydbx_connect(argv[1], &o, &none));
    CHECK(ydbx_lease_ms(none) == 2000);
    FAILS(ydbx_register(none, "main", "/x", OWNER(), &reg_), YDBX_REMOTE, "denied");
    ydbx_close(none);

    ydbx_close(p);
    return 0;
}
