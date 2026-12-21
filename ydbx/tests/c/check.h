#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ydbx.h"

#define CHECK(c)                                                              \
    do {                                                                      \
        if (!(c)) {                                                           \
            const ydbx_error *e_ = ydbx_last_error();                         \
            fprintf(stderr, "%s:%d: %s (%s)\n", __FILE__, __LINE__, #c,       \
                    e_ ? e_->message : "no error");                           \
            exit(1);                                                          \
        }                                                                     \
    } while (0)

#define OK(c) CHECK((c) == YDBX_OK)

/* The call fails with `status`, and the error has `code_` (or no code). */
#define FAILS(c, status_, code_)                                              \
    do {                                                                      \
        CHECK((c) == (status_));                                              \
        const ydbx_error *f_ = ydbx_last_error();                             \
        CHECK(f_ && f_->status == (status_) && f_->message);                  \
        if (code_)                                                            \
            CHECK(f_->code && strcmp(f_->code, (code_) ? (code_) : "") == 0); \
    } while (0)

/* The registration of an owner that answers calls, with more fields. */
#define OWNER(...)                                                            \
    (&(ydbx_registration){.roles = YDBX_ROLE_OWNER, .handles = YDBX_HANDLE_CALL, __VA_ARGS__})
/* An owner that answers calls and gives fresh data, at most once in `ms`. */
#define REFRESHER(ms, ...)                                                    \
    (&(ydbx_registration){.roles = YDBX_ROLE_OWNER,                           \
                          .handles = YDBX_HANDLE_CALL | YDBX_HANDLE_REFRESH,  \
                          .refresh_ms = (ms), __VA_ARGS__})
/* The registration of a subscriber, with more fields. */
#define SUBSCRIBER(...) (&(ydbx_registration){.roles = YDBX_ROLE_SUBSCRIBER, __VA_ARGS__})

/* The number of a registration that the test does not use. */
static uint64_t reg_ __attribute__((unused));

static ydbx_peer *join(const char *addr, const char *name) {
    ydbx_options o;
    ydbx_options_init(&o, name);
    ydbx_peer *p = NULL;
    OK(ydbx_connect(addr, &o, &p));
    CHECK(p);
    return p;
}
