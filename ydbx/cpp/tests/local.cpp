// The local data of a peer (docs/local-data-design.md).
#include "check.hpp"

int main() {
    Hub hub("local");
    ydbx::Peer p(hub.addr, "p");
    p.claim("main", "/x");
    p.merge("main", "/x/if[name=e0]/mtu", "1500");

    THROWS(p.read("main", "/x"), ydbx::Invalid, "");
    auto sub = p.subscribe("main", "/x/**", ydbx::SubOptions::with_local());
    CHECK(sub != 0);
    CHECK(p.read("main", "/x/if[name=e0]/mtu").yaml->rfind("1500", 0) == 0);
    // the data is there when the edit returns
    p.merge("main", "/x", "if: [{name: e0, up: true}, {name: e1}]");
    auto e0 = p.read("main", "/x/if[name=e0]");
    CHECK(e0.yaml->find("mtu: 1500") != std::string::npos);
    CHECK(e0.yaml->find("up:") != std::string::npos && e0.stale.empty());
    CHECK(p.read("main", "/x/if[name=e1]").yaml);
    CHECK(!p.read("main", "/x/none").yaml);
    p.remove("main", "/x/if[name=e1]");
    CHECK(!p.read("main", "/x/if[name=e1]").yaml);

    THROWS(p.subscribe("main", "/x/if", ydbx::SubOptions::with_local()), ydbx::Invalid, "");
    THROWS(p.subscribe("main", "/x/*/z", ydbx::SubOptions::with_local()), ydbx::Invalid, "");
    THROWS(p.subscribe("nothing", "/y", ydbx::SubOptions::with_local()), ydbx::Remote, "bad_value");
    THROWS(p.read("main", "/y"), ydbx::Invalid, "");
    THROWS(p.read("main", "/x/*"), ydbx::Invalid, "");

    // a request that does not block keeps data too
    ydbx::Request r{ydbx::RequestKind::Subscribe};
    r.datastore = "main";
    r.path = "/z";
    r.local = true;
    auto id = p.start(r);
    for (bool synced = false; !synced;)
        for (const auto &event : p.poll(std::chrono::milliseconds(5000)))
            synced |= event.kind == ydbx::Kind::Synced && event.sub == id;
    CHECK(!p.read("main", "/z").yaml);

    p.unsubscribe(sub);
    THROWS(p.read("main", "/x"), ydbx::Invalid, "");
    return 0;
}
