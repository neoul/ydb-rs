// A real `yhub` for each test program, and the checks.
#pragma once

#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <poll.h>
#include <sys/prctl.h>
#include <string>
#include <sys/wait.h>
#include <unistd.h>

#include "ydbx.hpp"

#define CHECK(c)                                                            \
    do {                                                                    \
        if (!(c)) {                                                         \
            std::fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #c);    \
            std::exit(1);                                                   \
        }                                                                   \
    } while (0)

// `expr` throws `type`, with the code `code_` (empty: any).
#define THROWS(expr, type, code_)                                           \
    do {                                                                    \
        bool thrown_ = false;                                               \
        try {                                                               \
            expr;                                                           \
        } catch (const type &e_) {                                          \
            thrown_ = true;                                                 \
            CHECK(std::string(code_).empty() || e_.code == (code_));        \
        }                                                                   \
        CHECK(thrown_);                                                     \
    } while (0)

// The registration of an owner that answers calls.
inline ydbx::Registration as_owner(std::int64_t priority = 0,
                                   ydbx::OnLost on_lost = ydbx::OnLost::Stale) {
    auto r = ydbx::Registration::as_owner(priority);
    r.handle_call = true;
    r.on_lost = on_lost;
    return r;
}
// An owner that answers calls and gives fresh data, at most once in `every`.
inline ydbx::Registration as_refresher(std::chrono::milliseconds every) {
    auto r = as_owner();
    r.handle_refresh = true;
    r.refresh = every;
    return r;
}
// The registration of a subscriber.
inline ydbx::Registration as_subscriber(bool initial = true, bool local = true) {
    auto r = ydbx::Registration::as_subscriber();
    r.initial = initial;
    r.local = local;
    return r;
}

// If `e` is a `load`, answer it with the data that the peer held before it connected again.
// After the first registration, the answer has no data.
inline void answer_load(ydbx::Peer &p, const ydbx::Event &e) {
    if (e.kind == ydbx::Kind::Load)
        p.respond(e, e.yaml);
}

// Answer the `load` of the hub for a new owner registration of `p` with `yaml`, and wait for
// the result. Without `yaml`, the owner has no data. After it, the paths of the registration
// are open for the other peers (docs/owner-load-design.md). The other events of that time
// are lost.
inline void give_load(ydbx::Peer &p, const std::optional<std::string> &yaml = std::nullopt) {
    for (int k = 0; k < 500; k++) {
        bool done = false;
        for (const ydbx::Event &e : p.poll(std::chrono::milliseconds(20))) {
            if (e.kind == ydbx::Kind::Load) {
                p.respond(e, yaml);
            } else if (e.kind == ydbx::Kind::Loaded) {
                CHECK(e.code.empty());
                done = true;
            }
        }
        if (done)
            return;
    }
    CHECK(!"the result of the load came");
}

// give_load() for an owner whose data is what the hub has in `datastore` now.
inline void keep_load(ydbx::Peer &p, const std::string &datastore) {
    give_load(p, p.get(datastore, "/").yaml);
}

// A hub with `main`, `shared`, `running` and `candidate`.
class Hub {
public:
    std::string addr;

    explicit Hub(const char *name) {
        addr = "unix-abstract://ydbx-cpp-" + std::string(name) + "-" + std::to_string(getpid());
        start();
    }

    // Start the hub at `addr`. It has no data. Without `shared`, it has no datastore
    // `shared`.
    void start(bool shared = true) {
        const std::string module = "/tmp/ydbx-cpp-" + std::to_string(getpid()) + ".yang";
        std::ofstream(module) << "module s { namespace \"urn:s\"; prefix s;"
                                 " container sys { leaf host { type string; } leaf note { type string; } } }\n";
        const char *yhub = std::getenv("YHUB");
        CHECK(yhub);
        const std::string schema = "s=" + module;
        const std::string config = "schema=s,content=config";
        const std::string running = "running:" + config;
        const std::string candidate = "candidate:" + config + ",commit_to=running";
        pid_ = fork();
        CHECK(pid_ >= 0);
        if (pid_ == 0) {
            // a check that fails ends the test without destructors: the hub goes too
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            std::freopen("/dev/null", "w", stderr);
            // without `shared`, the hub gets `main` two times in its place: one datastore
            execl(yhub, yhub, "-l", addr.c_str(), "--schema",
                  schema.c_str(), "-D", "main",
                  "-D", shared ? "shared" : "spare", "-D", running.c_str(), "-D",
                  candidate.c_str(), static_cast<char *>(nullptr));
            std::_Exit(127);
        }
        for (int i = 0;; i++) {
            try {
                ydbx::Peer probe(addr, "probe");
                break;
            } catch (const ydbx::Error &) {
                CHECK(i < 500);
                usleep(10000);
            }
        }
        std::remove(module.c_str());
    }
    Hub(const Hub &) = delete;
    Hub &operator=(const Hub &) = delete;
    ~Hub() { stop(); }

    void stop() {
        if (pid_ > 0) {
            kill(pid_, SIGKILL);
            waitpid(pid_, nullptr, 0);
            pid_ = 0;
        }
    }

private:
    pid_t pid_ = 0;
};
