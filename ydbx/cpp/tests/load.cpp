// An owner gives its data when the hub asks with `get` (docs/owner-load-design.md).
#include "check.hpp"

// Poll until an event of `kind` comes.
static ydbx::Event wait_for(ydbx::Peer &p, ydbx::Kind kind) {
    for (int tries = 0; tries < 400; tries++)
        for (auto &event : p.poll(std::chrono::milliseconds(50)))
            if (event.kind == kind)
                return event;
    CHECK(!"the event came");
    std::exit(1);
}

// An owner of `path` that answers its `get` with `yaml`. The result is the event Loaded.
static ydbx::Event load(ydbx::Peer &p, const std::string &path,
                        const std::optional<std::string> &yaml) {
    auto owner = ydbx::Registration::as_owner();
    // each owner gets `get`: the registration names no handle for it
    const std::uint64_t reg = p.register_("running", path, owner);
    const auto asked = wait_for(p, ydbx::Kind::Get);
    CHECK(asked.reg == reg && asked.datastore == "running" && asked.path == path);
    CHECK(!asked.from.empty() && asked.timeout.count() > 0 && !asked.yaml);
    CHECK(asked.initial && asked.paths == std::vector<std::string>{path});
    p.respond(asked, yaml);
    const auto told = wait_for(p, ydbx::Kind::LoadResult);
    CHECK(told.reg == reg && told.datastore == "running");
    return told;
}

int main() {
    Hub hub("get");
    ydbx::Peer ui(hub.addr, "ui");

    // the hub has the data of the owner after its answer
    ydbx::Peer a(hub.addr, "a");
    const auto good = load(a, "/sys/host", "sys: {host: r1}");
    CHECK(good.code.empty() && good.message.empty() && good.warnings.empty());
    CHECK(ui.get("running", "/sys/host").yaml->find("r1") != std::string::npos);
    // the answer replaces the data of the hub at the path: an answer without data deletes it
    const auto none = load(a, "/sys/note", std::nullopt);
    CHECK(none.code.empty());
    CHECK(!ui.get("running", "/sys/note").yaml);
    a.unregister(none.reg);

    // data that the schema refuses: the hub tells the error, and the path stays closed
    ydbx::Peer b(hub.addr, "b");
    const auto bad = load(b, "/sys/note", "sys: {note: [1, 2]}");
    CHECK(bad.code == "invalid" && !bad.message.empty());
    THROWS(ui.merge("running", "/sys/note", "n1"), ydbx::Remote, "owner_lost");
    return 0;
}
