// A peer that connects again (docs/reconnect-design.md).
#include "check.hpp"

static void wait_for(ydbx::Peer &p, ydbx::Kind kind) {
    for (int tries = 0; tries < 400; tries++)
        for (const auto &event : p.poll(std::chrono::milliseconds(50)))
            if (event.kind == kind)
                return;
    CHECK(!"the event came");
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

    hub.stop();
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
