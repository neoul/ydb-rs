// The local data of a peer (docs/local-data-design.md).
#include "check.hpp"

int main() {
    Hub hub("local");
    ydbx::Peer p(hub.addr, "p");
    p.claim("main", "/x");
    p.merge("main", "/x/if[name=e0]/mtu", "1500");

    THROWS(p.local("main", "/x"), ydbx::Invalid, "");
    auto sub = p.subscribe_kept("main", "/x/**");
    CHECK(sub != 0);
    CHECK(p.local("main", "/x/if[name=e0]/mtu").yaml->rfind("1500", 0) == 0);
    // the data is there when the edit returns
    p.merge("main", "/x", "if: [{name: e0, up: true}, {name: e1}]");
    auto e0 = p.local("main", "/x/if[name=e0]");
    CHECK(e0.yaml->find("mtu: 1500") != std::string::npos);
    CHECK(e0.yaml->find("up:") != std::string::npos && e0.stale.empty());
    CHECK(p.local("main", "/x/if[name=e1]").yaml);
    CHECK(!p.local("main", "/x/none").yaml);
    p.remove("main", "/x/if[name=e1]");
    CHECK(!p.local("main", "/x/if[name=e1]").yaml);

    THROWS(p.subscribe_kept("main", "/x/if"), ydbx::Invalid, "");
    THROWS(p.subscribe_kept("main", "/x/*/z"), ydbx::Invalid, "");
    THROWS(p.subscribe_kept("nothing", "/y"), ydbx::Remote, "bad_value");
    THROWS(p.local("main", "/y"), ydbx::Invalid, "");
    THROWS(p.local("main", "/x/*"), ydbx::Invalid, "");

    // a request that does not block keeps data too
    ydbx::Request r{ydbx::RequestKind::Subscribe};
    r.datastore = "main";
    r.path = "/z";
    r.keep = true;
    auto id = p.start(r);
    for (bool synced = false; !synced;)
        for (const auto &event : p.poll(std::chrono::milliseconds(5000)))
            synced |= event.kind == ydbx::Kind::Synced && event.sub == id;
    CHECK(!p.local("main", "/z").yaml);

    p.unsubscribe(sub);
    THROWS(p.local("main", "/x"), ydbx::Invalid, "");
    return 0;
}
