// The local data of a peer (docs/local-data-design.md).
#include "check.hpp"

int main() {
    Hub hub("local");
    ydbx::Peer p(hub.addr, "p");
    // an owner without the copy of its data: the tests are about a subscription
    auto own = as_owner();
    own.local = false;
    p.register_("main", "/x", own);
    p.merge("main", "/x/if[name=e0]/mtu", "1500");

    THROWS(p.read("main", "/x"), ydbx::Invalid, "");
    // without `local`, the peer keeps nothing
    const auto plain = p.register_("main", "/x/**", as_subscriber(true, false));
    THROWS(p.read("main", "/x"), ydbx::Invalid, "");
    p.unregister(plain);
    auto sub = p.register_("main", "/x/**", as_subscriber());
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

    THROWS(p.register_("main", "y", as_subscriber()), ydbx::Invalid, "");
    // a second registration can have the same data
    const auto second = p.register_("main", "/x/if", as_subscriber());
    p.unregister(second);
    CHECK(p.read("main", "/x/if[name=e0]/mtu").yaml->rfind("1500", 0) == 0);
    THROWS(p.register_("nothing", "/y", as_subscriber()), ydbx::Remote, "bad_value");
    THROWS(p.read("main", "/y"), ydbx::Invalid, "");
    THROWS(p.read("main", "/x/*"), ydbx::Invalid, "");

    // a request that does not block keeps data too
    ydbx::Request r{ydbx::RequestKind::Register};
    r.datastore = "main";
    r.path = "/z";
    r.registration = as_subscriber();
    auto id = p.start(r);
    for (bool synced = false; !synced;)
        for (const auto &event : p.poll(std::chrono::milliseconds(5000)))
            synced |= event.kind == ydbx::Kind::Synced && event.reg == id;
    CHECK(!p.read("main", "/z").yaml);

    p.unregister(sub);
    THROWS(p.read("main", "/x"), ydbx::Invalid, "");
    return 0;
}
