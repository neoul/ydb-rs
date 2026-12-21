#include <deque>
#include <map>

#include "check.hpp"

// Wait on the fd until an event of `kind` (and of `id`, if not 0) arrives.
static ydbx::Event next(ydbx::Peer &peer, ydbx::Kind kind, std::uint64_t id = 0) {
    static std::map<ydbx::Peer *, std::deque<ydbx::Event>> kept;
    auto &queue = kept[&peer];
    for (int i = 0; i < 100; i++) {
        for (auto it = queue.begin(); it != queue.end(); ++it) {
            if (it->kind == kind && (id == 0 || it->id == id)) {
                ydbx::Event found = *it;
                queue.erase(it);
                return found;
            }
        }
        pollfd fd{peer.fd(), POLLIN, 0};
        CHECK(poll(&fd, 1, 100) >= 0);
        for (auto &event : peer.poll())
            queue.push_back(std::move(event));
    }
    std::fprintf(stderr, "no event of kind %d\n", static_cast<int>(kind));
    std::exit(1);
}

static ydbx::Reply reply(ydbx::Peer &peer, std::uint64_t id) {
    auto event = next(peer, ydbx::Kind::Reply, id);
    CHECK(event.reply);
    return *event.reply;
}

static ydbx::Request request(ydbx::RequestKind kind, std::string datastore = "",
                             std::string path = "") {
    ydbx::Request r{kind};
    r.datastore = std::move(datastore);
    r.path = std::move(path);
    return r;
}

int main() {
    using K = ydbx::RequestKind;
    Hub hub("nonblocking");
    ydbx::Peer p(hub.addr, "p");
    ydbx::Peer ui(hub.addr, "ui");

    auto own = request(K::Register, "main", "/x");
    own.registration = as_owner();
    CHECK(reply(p, p.start(own)).ok());
    auto edit = request(K::Edit, "main");
    edit.changes = {{ydbx::Op::Merge, "/x/y", "1"}};
    CHECK(reply(p, p.start(edit)).ok());

    auto got = reply(p, p.start(request(K::Get, "main", "/x/y")));
    CHECK(got.ok() && got.content && got.content->yaml->rfind("1", 0) == 0);
    auto find = request(K::ListPeers);
    find.name = "ui";
    auto found = reply(p, p.start(find));
    CHECK(found.ok() && found.peers.size() == 1 && found.peers[0].id == ui.id());

    auto refused = reply(p, p.start(request(K::Commit, "main")));
    CHECK(!refused.ok() && refused.error && refused.error->code == "bad_value");
    CHECK(refused.error->status == YDBX_REMOTE);

    auto call = request(K::Call, "main", "/x");
    call.yaml = "a";
    const auto first = ui.start(call);
    const auto second = ui.start(call);
    auto one = next(p, ydbx::Kind::Call);
    auto two = next(p, ydbx::Kind::Call);
    p.respond(two, "B");
    CHECK(reply(ui, second).yaml->rfind("B", 0) == 0);
    p.respond(one);
    CHECK(!reply(ui, first).yaml);

    const auto id = ui.start(call);
    next(p, ydbx::Kind::Call);
    ui.cancel(id);
    CHECK(next(p, ydbx::Kind::Cancelled).id == id);
    ui.cancel(id);

    const auto read = ui.start(request(K::Get, "main", "/x"));
    THROWS(ui.cancel(read), ydbx::Invalid, "");
    CHECK(reply(ui, read).ok());
    THROWS(p.start(request(K::Get, std::string("a\0b", 3), "/x")), ydbx::Invalid, "");
    auto bad = request(K::Event, "main", "/x");
    bad.yaml = "[";
    THROWS(p.start(bad), ydbx::Invalid, "");
    return 0;
}
