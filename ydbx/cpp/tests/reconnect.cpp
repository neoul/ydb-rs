// A peer that connects again (docs/reconnect-design.md).
#include <deque>

#include "check.hpp"

// Poll until an event of `kind` comes. An event of kind `never` before it is an error.
static ydbx::Event wait_for(ydbx::Peer &p, ydbx::Kind kind, ydbx::Kind never = ydbx::Kind::Error) {
    // the events that came with an event that the test took
    static std::deque<ydbx::Event> kept;
    for (int tries = 0; tries < 400; tries++) {
        if (kept.empty())
            for (auto &event : p.poll(std::chrono::milliseconds(50)))
                kept.push_back(std::move(event));
        while (!kept.empty()) {
            ydbx::Event event = std::move(kept.front());
            kept.pop_front();
            if (event.kind == kind)
                return event;
            CHECK(event.kind != never);
        }
    }
    CHECK(!"the event came");
    std::exit(1);
}

int main() {
    Hub hub("reconnect");
    ydbx::Options options;
    CHECK(!options.reconnect);
    ydbx::Peer plain(hub.addr, "plain", options);
    options.reconnect = true;
    ydbx::Peer p(hub.addr, "p", options);
    CHECK(p.connected() && plain.connected());
    p.claim("main", "/x");
    p.subscribe("main", "/x/**", ydbx::SubOptions::with_local());
    p.merge("main", "/x/if[name=e0]/mtu", "1500");
    // a call that the peer does not answer
    ydbx::Request asked{ydbx::RequestKind::Call};
    asked.datastore = "main";
    asked.path = "/x";
    asked.timeout = std::chrono::seconds(60);
    plain.start(asked);
    const auto call = wait_for(p, ydbx::Kind::Call);

    hub.stop();
    // the call is cancelled, then the loss is told
    CHECK(wait_for(p, ydbx::Kind::Cancelled, ydbx::Kind::Lost).id == call.id);
    wait_for(p, ydbx::Kind::Lost);
    CHECK(!p.connected());
    // a write of data that the peer holds goes into the local data
    p.merge("main", "/x/if[name=e0]/mtu", "9000");
    CHECK(p.read("main", "/x/if[name=e0]/mtu").yaml->find("9000") != std::string::npos);
    THROWS(p.get("main", "/x"), ydbx::NotConnected, "");
    THROWS(p.merge("main", "/y", "1"), ydbx::NotConnected, "");
    // a peer without the option ends with its connection
    THROWS(
        {
            for (int tries = 0; tries < 400; tries++)
                plain.poll(std::chrono::milliseconds(50));
        },
        ydbx::NotConnected, "");
    CHECK(!plain.connected());

    hub.start();
    wait_for(p, ydbx::Kind::Connected);
    CHECK(p.connected() && !p.id().empty());
    CHECK(p.get("main", "/x/if[name=e0]/mtu").yaml->find("9000") != std::string::npos);
    THROWS(plain.get("main", "/x"), ydbx::NotConnected, "");
    return 0;
}
