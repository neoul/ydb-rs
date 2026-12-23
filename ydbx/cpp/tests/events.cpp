#include <thread>

#include "check.hpp"

// Wait on the fd, as an event loop does, until an event of `kind` arrives.
static ydbx::Event next(ydbx::Peer &peer, ydbx::Kind kind) {
    for (int i = 0; i < 100; i++) {
        pollfd fd{peer.fd(), POLLIN, 0};
        CHECK(poll(&fd, 1, 100) >= 0);
        for (auto &event : peer.poll()) {
            if (event.kind == kind)
                return event;
        }
    }
    std::fprintf(stderr, "no event of kind %d\n", static_cast<int>(kind));
    std::exit(1);
}

int main() {
    Hub hub("events");
    ydbx::Peer ui(hub.addr, "ui");
    std::optional<ydbx::Peer> p(std::in_place, hub.addr, "provider");
    p->register_("main", "/x", as_owner(0, ydbx::OnLost::Remove));

    THROWS(ui.register_("main", "bad", as_subscriber(true, false)), ydbx::Remote, "bad_value");
    const auto sub = ui.register_("main", "/x/**", as_subscriber(false));
    p->merge("main", "/x/y", "1");
    auto e = next(ui, ydbx::Kind::Change);
    CHECK(e.reg == sub && e.path == "/x/y" && e.yaml && e.yaml->rfind("1", 0) == 0);
    p->erase("main", "/x/y");
    CHECK(!next(ui, ydbx::Kind::Change).yaml);
    p->event("main", "/x", "alarm");
    CHECK(next(ui, ydbx::Kind::Event).yaml->find("alarm") != std::string::npos);
    THROWS(ui.event("main", "/x", "alarm"), ydbx::Remote, "not_owner");

    std::thread serve([&p] {
        for (int n = 0; n < 2; n++) {
            auto call = next(*p, ydbx::Kind::Call);
            CHECK(call.path == "/x" && call.datastore == "main" && call.timeout.count() > 0);
            if (call.yaml && call.yaml->find("no") != std::string::npos) {
                THROWS(p->respond_error(call, "nonsense", "no"), ydbx::Invalid, "");
                p->respond_error(call, "denied", "not today");
            } else {
                p->respond(call, "done");
            }
        }
    });
    auto reply = ui.call("main", "/x", "yes");
    CHECK(reply && reply->find("done") != std::string::npos);
    THROWS(ui.call("main", "/x", "no"), ydbx::Remote, "denied");
    serve.join();
    THROWS(ui.call("main", "/nobody"), ydbx::Remote, "no_owner");
    THROWS(ui.call("main", "/x", std::nullopt, std::chrono::milliseconds(200)), ydbx::Remote,
           "timeout");
    next(*p, ydbx::Kind::Cancelled);
    THROWS(p->respond(ydbx::Event{}), ydbx::Invalid, "");

    // a change that is larger than a message of the peer comes in parts
    {
        ydbx::Options options;
        options.max_frame = 1024;
        ydbx::Peer small(hub.addr, "small", options);
        const auto big = small.register_("main", "/x/big/**", as_subscriber(false));
        std::string yaml = "{";
        for (int i = 0; i < 40; i++)
            yaml += "k" + std::to_string(i) + ": v" + std::string(40, '0') + ", ";
        p->merge("main", "/x/big", yaml + "}");
        int parts = 0;
        bool more = true;
        for (int i = 0; i < 100 && more; i++) {
            pollfd fd{small.fd(), POLLIN, 0};
            CHECK(poll(&fd, 1, 100) >= 0);
            for (auto &event : small.poll()) {
                // no event comes after the last part
                CHECK(more && event.kind == ydbx::Kind::Change && event.reg == big);
                more = event.more;
                parts++;
            }
        }
        CHECK(!more && parts > 1);
        // a small change is whole
        p->merge("main", "/x/big/k0", "1");
        CHECK(!next(small, ydbx::Kind::Change).more);
    }

    p->register_("main", "/x/s", as_owner());
    p->merge("main", "/x/s", "1");
    p.reset();  // closes the peer
    CHECK(next(ui, ydbx::Kind::Stale).path.find("/x/s") != std::string::npos);
    CHECK(ui.get("main", "/x/s").stale.size() == 1);
    ui.unregister(sub);
    THROWS(ui.unregister(sub), ydbx::Remote, "bad_value");

    // a get asks the provider for fresh data first (docs/pull-read-design.md)
    ydbx::Peer stats(hub.addr, "stats");
    // an owner that gives fresh data states the time
    THROWS(stats.register_("main", "/stats", as_refresher(std::chrono::milliseconds(0))),
           ydbx::Remote, "bad_value");
    // a time is only for an owner that gives fresh data
    auto timed = as_owner();
    timed.refresh = std::chrono::milliseconds(5);
    THROWS(stats.register_("main", "/stats", timed), ydbx::Remote, "bad_value");
    stats.register_("main", "/stats", as_refresher(std::chrono::milliseconds(1)));
    // a negative time is refused, not a very long one
    THROWS(stats.register_("main", "/neg", as_refresher(std::chrono::milliseconds(-1))),
           ydbx::Invalid, "");
    ydbx::Request neg{ydbx::RequestKind::Register};
    neg.datastore = "main";
    neg.path = "/neg";
    neg.registration = as_refresher(std::chrono::milliseconds(-5));
    THROWS(stats.start(neg), ydbx::Invalid, "");
    std::thread provide([&stats] {
        for (int n = 0; n < 2; n++) {
            auto r = next(stats, ydbx::Kind::Refresh);
            CHECK(r.path == "/stats" && r.datastore == "main" && !r.yaml);
            if (n == 0) {
                stats.merge("main", "/stats", "rx: 5");
                stats.respond(r);
            } else {
                stats.respond_error(r, "denied", "no counters");
            }
        }
    });
    auto fresh = ui.get("main", "/stats");
    CHECK(fresh.yaml && fresh.yaml->find("rx: 5") != std::string::npos);
    CHECK(fresh.unrefreshed.empty());
    std::this_thread::sleep_for(std::chrono::milliseconds(150));
    auto old = ui.get("main", "/stats", std::chrono::milliseconds(2000));
    CHECK(old.unrefreshed == std::vector<std::string>{"/stats"});
    provide.join();
    THROWS(ui.get("main", "/stats", std::chrono::milliseconds(0)), ydbx::Remote, "bad_value");
    ydbx::Request other{ydbx::RequestKind::Register};
    other.datastore = "main";
    other.path = "/other";
    other.registration = as_refresher(std::chrono::milliseconds(1000));
    const auto id = stats.start(other);
    auto done = next(stats, ydbx::Kind::Reply);
    CHECK(done.id == id && done.reply && done.reply->ok());

    hub.stop();
    THROWS(ui.merge("main", "/x", "1"), ydbx::NotConnected, "");
    THROWS(ui.poll(), ydbx::NotConnected, "");
    return 0;
}
