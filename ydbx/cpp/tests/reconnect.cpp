// A peer that connects again (docs/reconnect-design.md).
#include <deque>
#include <map>
#include <memory>

#include "check.hpp"

// Poll until an event of `kind` comes. An event of kind `never` before it is an error.
static ydbx::Event wait_for(ydbx::Peer &p, ydbx::Kind kind, ydbx::Kind never = ydbx::Kind::Error) {
    // the events that came with an event that the test took
    static std::map<ydbx::Peer *, std::deque<ydbx::Event>> all;
    auto &kept = all[&p];
    for (int tries = 0; tries < 400; tries++) {
        if (kept.empty())
            for (auto &event : p.poll(std::chrono::milliseconds(50))) {
                // the program gives back the data that the peer held
                answer_load(p, event);
                kept.push_back(std::move(event));
            }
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
    p.register_("main", "/x", as_owner());
    give_load(p);
    p.register_("main", "/x/**", as_subscriber());
    p.merge("main", "/x/if[name=e0]/mtu", "1500");
    // two owners of one path: the second one learns that it waits
    // the two peers that own /y are copies of one program
    auto copy = as_owner(10);
    copy.group = "y";
    p.register_("main", "/y", copy);
    give_load(p);
    auto backup = std::make_unique<ydbx::Peer>(hub.addr, "backup", options);
    copy.priority = 5;
    backup->register_("main", "/y", copy);
    const auto behind = wait_for(*backup, ydbx::Kind::Owner);
    CHECK(behind.state == ydbx::OwnerState::Waiting && behind.datastore == "main" && behind.path == "/y");
    const std::uint64_t gone = p.register_("shared", "/z", as_owner());
    give_load(p);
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

    // the new hub has no datastore `shared`
    hub.start(false);
    // the backup connects first, so it is the active peer of the group, and the first peer waits
    CHECK(wait_for(*backup, ydbx::Kind::Connected, ydbx::Kind::RestoreFailed).failures.empty());
    CHECK(wait_for(p, ydbx::Kind::Owner).state == ydbx::OwnerState::Waiting);
    // One registration of the first peer is not restored. It gets the list, and no event of
    // the kind Connected. The connection works.
    const auto failed = wait_for(p, ydbx::Kind::RestoreFailed, ydbx::Kind::Connected);
    CHECK(failed.failures.size() == 1);
    const ydbx::RestoreFailure &f = failed.failures[0];
    CHECK(f.reg == gone);
    CHECK(f.datastore == "shared" && f.path == "/z" && f.code == "bad_value" && !f.message.empty());
    CHECK(p.connected());
    THROWS(p.merge("shared", "/z/v", "1"), ydbx::Remote, "bad_value");
    backup->merge("main", "/y/v", "2");
    backup.reset();
    CHECK(wait_for(p, ydbx::Kind::Owner).state == ydbx::OwnerState::First);
    p.merge("main", "/y/v", "1");
    CHECK(p.connected() && !p.id().empty());
    CHECK(p.get("main", "/x/if[name=e0]/mtu").yaml->find("9000") != std::string::npos);
    THROWS(plain.get("main", "/x"), ydbx::NotConnected, "");
    return 0;
}
