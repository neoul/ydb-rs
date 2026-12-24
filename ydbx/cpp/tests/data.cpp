#include <algorithm>
#include <type_traits>
#include <utility>

#include "check.hpp"

static_assert(!std::is_copy_constructible_v<ydbx::Peer>);
static_assert(std::is_nothrow_move_constructible_v<ydbx::Peer>);

int main() {
    Hub hub("data");

    THROWS(ydbx::Peer("nowhere://x", "c"), ydbx::Invalid, "");
    THROWS(ydbx::Peer("unix-abstract://ydbx-cpp-no-hub", "c"), ydbx::Error, "");

    ydbx::Options options;
    options.lease = std::chrono::milliseconds(2000);
    ydbx::Peer p(hub.addr, "cpp", options);
    CHECK(p.id().rfind("cpp.", 0) == 0 && !p.hub_id().empty());
    CHECK(p.lease().count() == 2000 && p.fd() >= 0);

    auto stores = p.datastores();
    CHECK(stores.size() == 4 && stores[0].name == "main" && !stores[0].schema);
    CHECK(stores[3].commit_to == std::optional<std::string>("running"));
    auto peers = p.list_peers("cpp");
    CHECK(peers.size() == 1 && peers[0].id == p.id());
    CHECK(peers[0].info.count("pid") == 1 && peers[0].registrations.empty());
    CHECK(p.list_peers("nobody").empty());

    // A path without an owner is open. The path of an owner that did not give its data is
    // closed for the other peers.
    ydbx::Peer holder(hub.addr, "holder");
    holder.register_("main", "/held", as_owner());
    THROWS(p.merge("main", "/held", "1"), ydbx::Remote, "owner_lost");
    // the flag changes nothing at an open path
    p.merge("main", "/open", "1", true);
    CHECK(!p.get("main", "/held").yaml);
    const auto own = p.register_("main", "/x", as_owner());
    const auto regs = p.list_peers("cpp")[0].registrations;
    CHECK(regs.size() == 1 && regs[0].reg == own && regs[0].datastore == "main");
    CHECK(regs[0].paths == std::vector<std::string>{"/x"} && regs[0].owner && regs[0].subscriber);
    CHECK(regs[0].handle_call && !regs[0].handle_check && regs[0].priority == 0);
    p.merge("main", "/x/y", "text with spaces");
    auto content = p.get("main", "/x/y");
    CHECK(content.yaml && content.yaml->find("text with spaces") != std::string::npos);
    CHECK(content.stale.empty() && !content.version.empty());
    CHECK(!p.get("main", "/x/none").yaml);
    THROWS(p.get("nothing", "/x"), ydbx::Remote, "bad_value");
    THROWS(p.merge("main", "/x", "["), ydbx::Invalid, "");
    THROWS(p.merge("main", "/x", std::string("a\0b", 3)), ydbx::Invalid, "");

    const std::string version = p.get("main", "/x").version;
    const std::vector<ydbx::Change> changes = {
        {ydbx::Op::Merge, "/x/a", "1"}, {ydbx::Op::Remove, "/x/y", std::nullopt}};
    p.edit("main", changes, version);
    try {
        p.edit("main", changes, version);
        CHECK(false);
    } catch (const ydbx::Remote &e) {
        CHECK(e.code == "version_mismatch" && e.error_tag == "operation-failed");
        CHECK(std::string(e.what()).find("version_mismatch") != std::string::npos);
    }
    THROWS(p.edit("main", {{ydbx::Op::Create, "/x/a", "1"}}), ydbx::Remote, "exists");
    // `None` changes nothing, and the node must exist (RFC 6241 §7.2)
    p.edit("main", {{ydbx::Op::None, "/x/a", std::nullopt}});
    THROWS(p.edit("main", {{ydbx::Op::None, "/x/none", std::nullopt}}), ydbx::Remote, "missing");
    p.erase("main", "/x/a");
    THROWS(p.erase("main", "/x/a"), ydbx::Remote, "missing");
    p.remove("main", "/x/a");
    // the path of the owner that did not give its data is closed for a delete also
    THROWS(p.remove("main", "/held"), ydbx::Remote, "owner_lost");
    p.unregister(own);
    THROWS(p.unregister(own), ydbx::Remote, "bad_value");

    ydbx::Peer q(hub.addr, "other");
    p.lock("shared");
    THROWS(q.lock("shared"), ydbx::Remote, "lock_denied");
    p.unlock("shared");
    THROWS(p.unlock("shared"), ydbx::Remote, "lock_denied");

    p.merge("candidate", "/sys/host", "a");
    p.validate("candidate");
    p.commit("candidate");
    CHECK(p.get("running", "/sys/host").yaml->rfind("a", 0) == 0);
    p.merge("candidate", "/sys/host", "b");
    p.discard("candidate");
    CHECK(p.get("candidate", "/sys/host").yaml->rfind("a", 0) == 0);
    THROWS(p.commit("main"), ydbx::Remote, "bad_value");
    THROWS(p.discard("main"), ydbx::Remote, "bad_value");
    THROWS(p.validate("main"), ydbx::Remote, "bad_value");

    // a peer that was moved from refuses
    ydbx::Peer moved = std::move(q);
    CHECK(!moved.id().empty());
    THROWS(q.lock("shared"), ydbx::Invalid, "");
    THROWS(q.id(), ydbx::Invalid, "");
    // a request that does not fit in the send queue: QueueFull, and the peer stays connected
    ydbx::Options small;
    small.send_queue = 4096;
    ydbx::Peer full(hub.addr, "cpp-small", small);
    full.register_("main", "/q", as_owner());
    THROWS(full.merge("main", "/q/v", std::string(8192, 'v')), ydbx::QueueFull, "");
    CHECK(full.connected());
    full.merge("main", "/q/v", "small");
    static_assert(std::is_base_of_v<ydbx::Error, ydbx::InCallback>);

    return 0;
}
