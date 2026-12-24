// The owners of a path examine and apply a change before the datastore has it
// (docs/transaction-design.md).
#include <atomic>
#include <thread>

#include "check.hpp"

using ydbx::Delta;
using ydbx::DeltaOp;
using ydbx::Event;
using ydbx::Kind;
using ydbx::Peer;
using ydbx::Request;
using ydbx::RequestKind;
using std::chrono::milliseconds;

// An owner of a path in `running` in its own thread, and what it got last. One path has the
// owners of one group only, so each owner of the test has a path of its own.
struct Owner {
    Peer peer;
    std::uint64_t reg = 0;
    std::atomic<bool> stop{false}, refuse{false};
    std::atomic<int> slow_ms{0}, checks{0}, applies{0};
    Event last;
    // the two trees of the last event, or none if the peer has none
    std::optional<ydbx::Trees> trees;
    std::string path = "/sys";
    std::thread thread;

    std::optional<std::string> old_yaml() const { return trees->old_yaml; }
    std::optional<std::string> new_yaml() const { return trees->new_yaml; }

    // Each owner applies. With `check`, it also examines.
    Owner(const std::string &addr, const char *name, bool check, std::int64_t priority = 0, std::string at = "/sys",
          std::vector<std::string> more = {}, bool local = true)
        : peer(addr, name), path(std::move(at)) {
        auto r = ydbx::Registration::as_owner(priority);
        r.local = local;
        r.handle_check = check;
        r.more_paths = std::move(more);
        reg = peer.register_("running", path, r);
        keep_load(peer, "running");
        thread = std::thread([this] { run(); });
    }
    ~Owner() {
        stop = true;
        thread.join();
        // an owner that goes without this is lost, and its path stays closed
        peer.unregister(reg);
    }
    void run() {
        while (!stop) {
            for (const Event &e : peer.poll(milliseconds(20))) {
                if (e.kind != Kind::Check && e.kind != Kind::Apply)
                    continue;
                CHECK(e.reg == reg && e.datastore == "running" && e.timeout.count() > 0);
                CHECK(!e.deltas.empty() && !e.from.empty() && e.path == path);
                try {
                    trees = peer.trees(e);
                    CHECK(trees->old_yaml || trees->new_yaml);
                } catch (const ydbx::Invalid &) {
                    trees.reset();
                }
                last = e;
                usleep(slow_ms * 1000);
                if (refuse)
                    peer.respond_error(e, "invalid", "no such host");
                else
                    peer.respond(e);
                // an event that has its answer has no trees
                THROWS(peer.trees(e), ydbx::Invalid, "");
                (e.kind == Kind::Check ? checks : applies)++;
            }
        }
    }
};

static void wait_for(std::atomic<int> &n, int want) {
    for (int k = 0; k < 500 && n < want; k++)
        usleep(10 * 1000);
    CHECK(n == want);
}

static bool host_is(Peer &ui, const char *want) {
    return ui.get("running", "/sys/host").yaml.value_or("").find(want) != std::string::npos;
}

int main() {
    CHECK(ydbx_abi_version() == 16 && YDBX_ABI_VERSION == 16);
    Hub hub("apply");
    Peer ui(hub.addr, "cpp-ui");

    // An applier gets the differences of a change, and the data of its path before and after
    // it. The edit waits for its answer.
    Owner a(hub.addr, "cpp-apply", false);
    ui.merge("running", "/sys/host", "r1");
    CHECK(a.applies == 1 && a.last.deltas.size() == 1);
    Delta d = a.last.deltas[0];
    CHECK(d.op == DeltaOp::Created && d.path == "/s:sys/host");
    CHECK(!d.old_yaml && d.new_yaml && d.new_yaml->find("r1") != std::string::npos);
    // the path had no data before, and the tree starts at the root
    CHECK(!a.last.back && !a.old_yaml() && *a.new_yaml() == "sys:\n  host: r1\n");
    ui.merge("running", "/sys/host", "r2");
    d = a.last.deltas[0];
    CHECK(a.applies == 2 && d.op == DeltaOp::Modified);
    CHECK(d.old_yaml->find("r1") != std::string::npos);
    CHECK(a.old_yaml()->find("host: r1") != std::string::npos);
    CHECK(a.new_yaml()->find("host: r2") != std::string::npos);
    ui.remove("running", "/sys/host");
    d = a.last.deltas[0];
    CHECK(a.applies == 3 && d.op == DeltaOp::Deleted && d.old_yaml && !d.new_yaml);
    // and it has none after
    CHECK(a.old_yaml() && !a.new_yaml());
    ui.merge("running", "/sys/host", "r2");

    // An error of an applier is the error of the edit. The applier that applied before it
    // gets a second apply, with the differences the other way. The owner of a deeper path
    // gets its part of the change, and the owner above gets all of it.
    {
        Owner b(hub.addr, "cpp-refuse", false, -1, "/sys/note");
        b.refuse = true;
        try {
            ui.merge("running", "/sys", "{host: r3, note: n3}");
            CHECK(false);
        } catch (const ydbx::Remote &e) {
            CHECK(e.code == "invalid");
            CHECK(std::string(e.what()).find("no such host") != std::string::npos);
        }
        wait_for(a.applies, 6);
        // the entries that delete come first: the note goes away, then the host changes
        CHECK(a.last.back && a.last.deltas.size() == 2);
        CHECK(a.last.deltas[0].op == DeltaOp::Deleted);
        d = a.last.deltas[1];
        CHECK(d.op == DeltaOp::Modified && d.path == "/s:sys/host");
        CHECK(d.old_yaml->find("r3") != std::string::npos);
        CHECK(d.new_yaml->find("r2") != std::string::npos);
        CHECK(a.old_yaml()->find("host: r3") != std::string::npos);
        CHECK(a.new_yaml()->find("host: r2") != std::string::npos);
        CHECK(b.applies == 1 && host_is(ui, "r2"));
    }

    // an owner that examines: its error ends the edit before an apply
    {
        Owner c(hub.addr, "cpp-check", true, 0, "/sys/note");
        c.refuse = true;
        THROWS(ui.merge("running", "/sys", "{host: r4, note: n4}"), ydbx::Remote, "invalid");
        CHECK(c.checks == 1 && a.applies == 6);
        c.refuse = false;
        ui.merge("running", "/sys", "{host: r4, note: n4}");
        // each owner applies, also one that names only the check
        CHECK(c.checks == 2 && c.applies == 1 && a.applies == 7);
        // each owner gets the data of its own path, with the part of an owner below
        CHECK(!c.old_yaml() && c.new_yaml()->find("n4") != std::string::npos);
        CHECK(a.new_yaml()->find("host: r4") != std::string::npos);
        CHECK(a.new_yaml()->find("note: n4") != std::string::npos);
    }

    // An owner with more than one path, and with a pattern: it gets only the nodes that its
    // paths match and that change, in one event.
    {
        Owner m(hub.addr, "cpp-paths", false, 0, "/sys/host", {"/sys/note"});
        ui.merge("running", "/sys", "{host: r40, note: n1}");
        CHECK(m.applies == 1 && m.last.deltas.size() == 2);
        CHECK(m.last.deltas[0].path == "/s:sys/host");
        CHECK(m.last.deltas[1].path == "/s:sys/note");
        CHECK(m.last.deltas[1].old_yaml->find("n4") != std::string::npos);
        ui.merge("running", "/sys/host", "r4");
        CHECK(m.applies == 2 && m.last.deltas.size() == 1);
        // two paths that can match one node
        auto bad = ydbx::Registration::as_owner();
        bad.more_paths = {"/sys"};
        THROWS(ui.register_("running", "/sys/host", bad), ydbx::Remote, "bad_value");
    }
    {
        Owner all(hub.addr, "cpp-pattern", false, 0, "/sys/*");
        ui.merge("running", "/sys", "{host: r41, note: n2}");
        CHECK(all.applies == 1 && all.last.deltas.size() == 2);
        ui.merge("running", "/sys/host", "r4");
        CHECK(all.applies == 2 && all.last.deltas.size() == 1);
    }
    // an owner that keeps no data gets the differences and no trees
    {
        Owner plain(hub.addr, "cpp-no-copy", false, 0, "/sys/note", {}, false);
        ui.merge("running", "/sys/note", "n3");
        CHECK(plain.applies == 1 && plain.last.deltas.size() == 1 && !plain.trees);
    }

    // the time that the owners have
    const std::vector<ydbx::Change> change = {{ydbx::Op::Merge, "/sys/host", "r5"}};
    a.slow_ms = 500;
    THROWS(ui.edit("running", change, std::nullopt, false, milliseconds(100)), ydbx::Remote,
           "timeout");
    usleep(1000 * 1000);
    CHECK(host_is(ui, "r4"));
    ui.edit("running", change, std::nullopt, false, milliseconds(5000));
    CHECK(host_is(ui, "r5"));
    THROWS(ui.edit("running", change, std::nullopt, false, milliseconds(60001)), ydbx::Remote,
           "bad_value");
    ui.merge("candidate", "/sys/host", "r6");
    THROWS(ui.commit("candidate", milliseconds(100)), ydbx::Remote, "timeout");
    usleep(1000 * 1000);
    ui.commit("candidate", milliseconds(5000));
    CHECK(host_is(ui, "r6"));
    a.slow_ms = 0;
    // a request that does not block uses the time of the hub, or its own
    Request r{RequestKind::Edit};
    CHECK(!r.timeout);
    r.datastore = "running";
    r.changes = {{ydbx::Op::Merge, "/sys/host", "r7"}};
    std::uint64_t id = ui.start(r);
    auto reply_of = [&ui](std::uint64_t id) {
        for (int k = 0; k < 500; k++)
            for (const Event &e : ui.poll(milliseconds(10)))
                if (e.kind == Kind::Reply && e.id == id)
                    return *e.reply;
        CHECK(false);
        return ydbx::Reply{};
    };
    CHECK(reply_of(id).ok() && host_is(ui, "r7"));
    r.timeout = milliseconds(60001);
    CHECK(reply_of(ui.start(r)).error->code == "bad_value");

    // a path that the schema does not have
    auto applier = ydbx::Registration::as_owner();
    THROWS(ui.register_("running", "/nothing", applier), ydbx::Remote, "bad_value");

    // An apply goes to the Callback of its registration. Without a Callback, the answer is
    // no_handler at once.
    {
        Peer n(hub.addr, "cpp-callback");
        std::atomic<bool> stop{false};
        std::atomic<int> got{0};
        Request reg{RequestKind::Register};
        reg.datastore = "running";
        reg.path = "/sys/note";
        reg.registration = applier;
        reg.registration.priority = 5;
        std::atomic<bool> loaded{false};
        const std::uint64_t own = n.start(reg, [&](Peer &p, const Event &e) {
            if (e.kind == Kind::Load) {
                // this owner has no data: the hub deletes what it has at the path
                p.respond(e);
            } else if (e.kind == Kind::Loaded) {
                CHECK(e.code.empty());
                loaded = true;
            } else if (e.kind == Kind::Apply) {
                got++;
                p.respond(e);
            }
        });
        std::thread serving([&] {
            while (!stop) {
                n.serve();
                usleep(10 * 1000);
            }
        });
        // the path is closed for the other peers until the hub has the answer to the load
        for (int k = 0; k < 500 && !loaded; k++)
            usleep(10 * 1000);
        CHECK(loaded && !ui.get("running", "/sys/note").yaml);
        ui.merge("running", "/sys/note", "n8");
        CHECK(got == 1 && host_is(ui, "r7"));
        stop = true;
        serving.join();
        n.unregister(own);
    }
    {
        Peer n(hub.addr, "cpp-nobody");
        std::atomic<bool> stop{false};
        applier.priority = 5;
        n.register_("running", "/sys/note", applier);
        keep_load(n, "running");
        std::thread serving([&] {
            while (!stop) {
                n.serve();
                usleep(10 * 1000);
            }
        });
        THROWS(ui.merge("running", "/sys/note", "n9"), ydbx::Remote, "no_handler");
        CHECK(host_is(ui, "r7"));
        stop = true;
        serving.join();
    }
    return 0;
}
