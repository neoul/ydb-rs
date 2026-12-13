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

static ydbx_peer *join(const char *addr, const char *name) {
    ydbx_options o;
    ydbx_options_init(&o, name);
    ydbx_peer *p = NULL;
    OK(ydbx_connect(addr, &o, &p));
    CHECK(p);
    return p;
}
