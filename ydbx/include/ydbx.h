/*
 * libydbx: a peer of the ydb hub for C (docs/ffi-design.md).
 *
 * - Strings are UTF-8 and end with a zero byte. Data is YAML text.
 * - The library owns what it returns. Free each result with its _free function.
 *   The strings of a result are valid until then.
 * - One thread uses a peer at a time. Different peers can be on different threads.
 * - A function that returns a status sets the detail for ydbx_last_error() of the
 *   thread. It also clears the detail of the call before.
 * - A child of fork() must not use a peer of its parent.
 */
#ifndef YDBX_H
#define YDBX_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define YDBX_ABI_VERSION 1

/* flags of ydbx_merge and ydbx_edit */
#define YDBX_IGNORE_NOT_OWNER 1u /* drop the edit without an error */

typedef struct ydbx_peer ydbx_peer;

typedef enum {
    YDBX_OK = 0,
    YDBX_REMOTE,        /* the hub or a peer refused */
    YDBX_TIMEOUT,       /* no answer in time */
    YDBX_NOT_CONNECTED, /* the connection is lost, or there is none */
    YDBX_INVALID,       /* an argument is not usable */
    YDBX_FAILED,        /* another failure */
    YDBX_PANIC          /* an error in the library; the peer is not usable */
} ydbx_status;

typedef enum { YDBX_ON_LOST_REMOVE = 0, YDBX_ON_LOST_STALE, YDBX_ON_LOST_KEEP } ydbx_on_lost;

typedef enum {
    YDBX_EDIT_MERGE = 0,
    YDBX_EDIT_REPLACE,
    YDBX_EDIT_CREATE,
    YDBX_EDIT_DELETE,
    YDBX_EDIT_REMOVE
} ydbx_edit_op;

typedef struct {
    int op;           /* ydbx_edit_op */
    const char *path;
    const char *yaml; /* NULL for delete and remove */
} ydbx_change;

typedef struct {
    const char *name;
    int provider;
    int consumer;
    uint64_t lease_ms;           /* 0: the hub decides */
    uint32_t connect_timeout_ms; /* 0: 5000 */
    size_t max_frame;            /* 0: 16 MiB */
} ydbx_options;

/* The detail of a failure. A field that is not known is NULL. */
typedef struct {
    ydbx_status status;
    const char *code; /* docs/errors.md, for YDBX_REMOTE */
    const char *message;
    const char *error_tag;
    const char *error_app_tag;
    const char *error_path;
} ydbx_error;

typedef struct {
    const char *yaml; /* NULL: nothing at the path */
    const char *const *stale;
    size_t stale_count;
    const char *version;
} ydbx_content;

typedef enum {
    YDBX_EVENT_CHANGE = 0, /* sub, path, yaml (NULL for a delete) */
    YDBX_EVENT_EVENT,      /* sub, path, yaml */
    YDBX_EVENT_STALE,      /* sub, path */
    YDBX_EVENT_SYNCED,     /* sub */
    YDBX_EVENT_CALL,       /* from, id, datastore, path, timeout_ms, yaml */
    YDBX_EVENT_CANCELLED,  /* from, id */
    YDBX_EVENT_ERROR       /* code, message */
} ydbx_event_kind;

typedef struct {
    ydbx_event_kind kind;
    uint64_t sub;
    uint64_t id;
    uint64_t timeout_ms;
    const char *from;
    const char *datastore;
    const char *path;
    const char *yaml;
    const char *code;
    const char *message;
} ydbx_event;

typedef struct {
    const ydbx_event *items;
    size_t count;
} ydbx_events;

typedef struct {
    const char *name;
    const char *write_permission; /* "owner" or "any" */
    const char *schema;           /* NULL: no schema */
    const char *content;          /* "all" or "config" */
    const char *config_from;      /* NULL if not set */
    const char *message_defaults; /* "keep" or "add" */
    const char *commit_to;        /* NULL: not a candidate */
} ydbx_datastore;

typedef struct {
    const ydbx_datastore *items;
    size_t count;
} ydbx_datastores;

typedef struct {
    const char *name;
    const char *value;
} ydbx_pair;

typedef struct {
    const char *id;
    const char *name;
    const char *const *roles;
    size_t role_count;
    const char *transport;
    const ydbx_pair *info;
    size_t info_count;
} ydbx_peer_summary;

typedef struct {
    const ydbx_peer_summary *items;
    size_t count;
} ydbx_peers;

uint32_t ydbx_abi_version(void);
/* The last failure of this thread, or NULL. Valid until the next call with a status. */
const ydbx_error *ydbx_last_error(void);

/* Set the defaults: a provider and consumer called `name`. */
void ydbx_options_init(ydbx_options *opts, const char *name);
/* `opts` can be NULL: the name is then "ydbx". */
ydbx_status ydbx_connect(const char *addr, const ydbx_options *opts, ydbx_peer **out);
void ydbx_close(ydbx_peer *peer);

/* Valid until ydbx_close. */
const char *ydbx_id(const ydbx_peer *peer);
const char *ydbx_hub_id(const ydbx_peer *peer);
uint64_t ydbx_lease_ms(const ydbx_peer *peer);
ydbx_status ydbx_get_datastores(ydbx_peer *peer, ydbx_datastores **out);
void ydbx_datastores_free(ydbx_datastores *list);
ydbx_status ydbx_list_peers(ydbx_peer *peer, const char *name /* or NULL */, ydbx_peers **out);
void ydbx_peers_free(ydbx_peers *list);

ydbx_status ydbx_claim(ydbx_peer *peer, const char *datastore, const char *path,
                       int64_t priority, int on_lost /* ydbx_on_lost */);
ydbx_status ydbx_unclaim(ydbx_peer *peer, const char *datastore, const char *path);
ydbx_status ydbx_lock(ydbx_peer *peer, const char *datastore);
ydbx_status ydbx_unlock(ydbx_peer *peer, const char *datastore);
ydbx_status ydbx_commit(ydbx_peer *peer, const char *candidate);
ydbx_status ydbx_discard(ydbx_peer *peer, const char *candidate);
ydbx_status ydbx_validate(ydbx_peer *peer, const char *datastore);

ydbx_status ydbx_merge(ydbx_peer *peer, const char *datastore, const char *path,
                       const char *yaml, unsigned flags);
ydbx_status ydbx_delete(ydbx_peer *peer, const char *datastore, const char *path);
ydbx_status ydbx_remove(ydbx_peer *peer, const char *datastore, const char *path);
/* All changes apply, or none. With `if_version` (or NULL), only at that version. */
ydbx_status ydbx_edit(ydbx_peer *peer, const char *datastore, const ydbx_change *changes,
                      size_t count, const char *if_version, unsigned flags);
ydbx_status ydbx_get(ydbx_peer *peer, const char *datastore, const char *path,
                     ydbx_content **out);
void ydbx_content_free(ydbx_content *content);

ydbx_status ydbx_event_send(ydbx_peer *peer, const char *datastore, const char *path,
                            const char *yaml);
ydbx_status ydbx_subscribe(ydbx_peer *peer, const char *datastore, const char *pattern,
                           int initial, uint64_t *sub);
ydbx_status ydbx_unsubscribe(ydbx_peer *peer, uint64_t sub);

/* `yaml` can be NULL. `*reply` is NULL for a reply without data; free it with
 * ydbx_string_free. */
ydbx_status ydbx_call(ydbx_peer *peer, const char *datastore, const char *path,
                      const char *yaml, uint64_t timeout_ms, char **reply);
void ydbx_string_free(char *text);
ydbx_status ydbx_respond(ydbx_peer *peer, const char *from, uint64_t id,
                         const char *yaml /* or NULL */);
ydbx_status ydbx_respond_error(ydbx_peer *peer, const char *from, uint64_t id,
                               const char *code, const char *message);

/* Watch this fd. When it is readable, call ydbx_poll(peer, 0, &events). */
int ydbx_fd(const ydbx_peer *peer);
/* Wait up to `timeout_ms` for what arrived that no call was waiting for. */
ydbx_status ydbx_poll(ydbx_peer *peer, uint32_t timeout_ms, ydbx_events **out);
void ydbx_events_free(ydbx_events *events);

#ifdef __cplusplus
}
#endif
#endif /* YDBX_H */
