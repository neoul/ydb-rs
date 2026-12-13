#include "check.h"

/* A C program does not ignore SIGPIPE. The hub goes away, then the program writes. */
int main(int argc, char **argv) {
    CHECK(argc == 2);
    ydbx_peer *p = join(argv[1], "c-gone");
    puts("ready");
    fflush(stdout);
    CHECK(getchar() == 'g');
    FAILS(ydbx_merge(p, "main", "/x", "1", 0), YDBX_NOT_CONNECTED, NULL);
    FAILS(ydbx_merge(p, "main", "/x", "1", 0), YDBX_NOT_CONNECTED, NULL);
    ydbx_close(p);
    return 0;
}
