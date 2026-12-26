#include "check.h"

int main(int argc, char **argv) {
    CHECK(argc == 2);
    const char *addr = argv[1];

    CHECK(ydbx_abi_version() == YDBX_ABI_VERSION);
    CHECK(ydbx_last_error() == NULL);

    ydbx_peer *none = NULL;
    FAILS(ydbx_connect("nowhere://x", NULL, &none), YDBX_INVALID, NULL);
    CHECK(none == NULL);
    CHECK(ydbx_connect("unix-abstract://ydbx-no-hub", NULL, &none) != YDBX_OK);
    FAILS(ydbx_connect(NULL, NULL, &none), YDBX_INVALID, NULL);
    FAILS(ydbx_connect(addr, NULL, NULL), YDBX_INVALID, NULL);

    ydbx_peer *p = join(addr, "c-data");
    CHECK(ydbx_last_error() == NULL);
    CHECK(strncmp(ydbx_id(p), "c-data.", 7) == 0);
    CHECK(strlen(ydbx_hub_id(p)) > 0 && ydbx_lease_ms(p) > 0);
    CHECK(ydbx_id(NULL) == NULL);

    ydbx_datastores *ds = NULL;
    OK(ydbx_get_datastores(p, &ds));
    CHECK(ds->count == 4 && strcmp(ds->items[0].name, "main") == 0);
    CHECK(!ds->items[0].schema);
    CHECK(strcmp(ds->items[3].commit_to, "running") == 0);
    ydbx_datastores_free(ds);

    ydbx_peers *peers = NULL;
    OK(ydbx_list_peers(p, "c-data", &peers));
    CHECK(peers->count == 1 && strcmp(peers->items[0].id, ydbx_id(p)) == 0);
    CHECK(peers->items[0].info_count > 0 && peers->items[0].registration_count == 0);
    ydbx_peers_free(peers);

    /* A path without an owner is open. The path of an owner that did not give its data
     * is closed for the other peers. */
    ydbx_peer *holder = join(addr, "c-holder");
    uint64_t held = 0;
    OK(ydbx_register(holder, "main", "/held", OWNER(.priority = 0), &held));
    FAILS(ydbx_merge(p, "main", "/held", "1", 0), YDBX_REMOTE, "owner_lost");
    /* the flag changes nothing at an open path */
    OK(ydbx_merge(p, "main", "/open", "1", YDBX_IGNORE_NOT_OWNER));
    ydbx_content *kept = NULL;
    OK(ydbx_get(p, "main", "/held", &kept));
    CHECK(kept->yaml == NULL);
    ydbx_content_free(kept);
    ydbx_close(holder);
    FAILS(ydbx_register(p, "main", "/x", OWNER(.on_lost = "forget"), &reg_), YDBX_INVALID, NULL);
    uint64_t own = 0;
    OK(ydbx_register(p, "main", "/x", OWNER(), &own));
    /* the list of peers has the registration, and a peer without one has none */
    OK(ydbx_list_peers(p, "c-data", &peers));
    CHECK(peers->items[0].registration_count == 1);
    const ydbx_registration_summary *rs = &peers->items[0].registrations[0];
    CHECK(rs->reg == own && strcmp(rs->datastore, "main") == 0 && rs->priority == 0);
    CHECK(rs->path_count == 1 && strcmp(rs->paths[0], "/x") == 0);
    /* an owner keeps the data of its path, so it is a subscriber for the hub too */
    CHECK(rs->roles == (YDBX_ROLE_OWNER | YDBX_ROLE_SUBSCRIBER) && rs->handles == YDBX_HANDLE_CALL);
    ydbx_peers_free(peers);
    OK(ydbx_merge(p, "main", "/x/y", "text with spaces", 0));
    FAILS(ydbx_merge(p, "main", "/x", "[", 0), YDBX_INVALID, NULL);
    FAILS(ydbx_merge(p, "main", NULL, "1", 0), YDBX_INVALID, NULL);
    FAILS(ydbx_merge(p, "main", "/x", "\xff", 0), YDBX_INVALID, NULL);
    FAILS(ydbx_merge(NULL, "main", "/x", "1", 0), YDBX_INVALID, NULL);

    ydbx_content *c = NULL;
    OK(ydbx_get(p, "main", "/x/y", &c));
    CHECK(c->yaml && strstr(c->yaml, "text with spaces") && c->stale_count == 0);
    char version[64];
    snprintf(version, sizeof version, "%s", c->version);
    ydbx_content_free(c);
    OK(ydbx_get(p, "main", "/x/none", &c));
    CHECK(c->yaml == NULL);
    ydbx_content_free(c);
    FAILS(ydbx_get(p, "nothing", "/x", &c), YDBX_REMOTE, "bad_value");
    CHECK(c == NULL);

    ydbx_edit_entry changes[2] = {{YDBX_EDIT_MERGE, "/x/a", "1"}, {YDBX_EDIT_REMOVE, "/x/y", NULL}};
    OK(ydbx_edit(p, "main", changes, 2, version, 0));
    FAILS(ydbx_edit(p, "main", changes, 2, version, 0), YDBX_REMOTE, "version_mismatch");
    CHECK(strcmp(ydbx_last_error()->error_tag, "operation-failed") == 0);
    changes[0].op = YDBX_EDIT_CREATE;
    FAILS(ydbx_edit(p, "main", changes, 1, NULL, 0), YDBX_REMOTE, "exists");
    /* `none` changes nothing, and the node must exist (RFC 6241 §7.2) */
    ydbx_edit_entry check = {YDBX_EDIT_NONE, "/x/a", NULL};
    OK(ydbx_edit(p, "main", &check, 1, NULL, 0));
    check.path = "/x/none";
    FAILS(ydbx_edit(p, "main", &check, 1, NULL, 0), YDBX_REMOTE, "missing");
    changes[0].op = 42;
    FAILS(ydbx_edit(p, "main", changes, 1, NULL, 0), YDBX_INVALID, NULL);
    FAILS(ydbx_edit(p, "main", NULL, 1, NULL, 0), YDBX_INVALID, NULL);

    OK(ydbx_delete(p, "main", "/x/a"));
    FAILS(ydbx_delete(p, "main", "/x/a"), YDBX_REMOTE, "missing");
    CHECK(strcmp(ydbx_last_error()->error_tag, "data-missing") == 0);
    CHECK(ydbx_last_error()->error_path != NULL);
    OK(ydbx_remove(p, "main", "/x/a"));
    OK(ydbx_unregister(p, own));
    FAILS(ydbx_unregister(p, own), YDBX_REMOTE, "bad_value");

    ydbx_peer *q = join(addr, "c-other");
    OK(ydbx_lock(p, "shared"));
    FAILS(ydbx_lock(q, "shared"), YDBX_REMOTE, "lock_denied");
    OK(ydbx_unlock(p, "shared"));
    FAILS(ydbx_unlock(p, "shared"), YDBX_REMOTE, "lock_denied");

    OK(ydbx_merge(p, "candidate", "/sys/host", "a", 0));
    OK(ydbx_validate(p, "candidate"));
    OK(ydbx_commit(p, "candidate"));
    OK(ydbx_get(p, "running", "/sys/host", &c));
    CHECK(c->yaml && c->yaml[0] == 'a');
    ydbx_content_free(c);
    OK(ydbx_merge(p, "candidate", "/sys/host", "b", 0));
    OK(ydbx_discard(p, "candidate"));
    FAILS(ydbx_commit(p, "main"), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_discard(p, "main"), YDBX_REMOTE, "bad_value");
    FAILS(ydbx_validate(p, "main"), YDBX_REMOTE, "bad_value");

    ydbx_close(q);
    ydbx_close(p);
    ydbx_close(NULL);
    ydbx_content_free(NULL);
    ydbx_events_free(NULL);
    ydbx_datastores_free(NULL);
    ydbx_peers_free(NULL);
    ydbx_string_free(NULL);
    return 0;
}
