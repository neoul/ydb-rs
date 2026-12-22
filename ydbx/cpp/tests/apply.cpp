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

// An owner of /sys in `running` in its own thread, and what it got last.
struct Owner {
    Peer peer;
    std::uint64_t reg = 0;
    std::atomic<bool> stop{false}, refuse{false};
    std::atomic<int> slow_ms{0}, checks{0}, applies{0};
    Event last;
    std::thread thread;

    Owner(const std::string &addr, const char *name, bool check, bool apply,
          std::int64_t priority = 0)
        : peer(addr, name) {
        auto r = ydbx::Registration::as_owner(priority);
        r.handle_check = check;
        r.handle_apply = apply;
        reg = peer.register_("running", "/sys", r);
        thread = std::thread([this] { run(); });
    }
    ~Owner() {
        stop = true;
        thread.join();
    }
    void run() {
        while (!stop) {
            for (const Event &e : peer.poll(milliseconds(20))) {
                if (e.kind != Kind::Check && e.kind != Kind::Apply)
                    continue;
                CHECK(e.reg == reg && e.datastore == "running" && e.timeout.count() > 0);
                CHECK(!e.deltas.empty() && !e.from.empty() && e.path == "/sys");
                CHECK(e.old_yaml || e.new_yaml);
                last = e;
                usleep(slow_ms * 1000);
                if (refuse)
                    peer.respond_error(e, "invalid", "no such host");
                else
                    peer.respond(e);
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
    CHECK(ydbx_abi_version() == 11);
    Hub hub("apply");
    Peer ui(hub.addr, "cpp-ui");

    // An applier gets the content of its path before and after a change, and their
    // differences. The edit waits for its answer.
    Owner a(hub.addr, "cpp-apply", false, true);
    ui.merge("running", "/sys/host", "r1");
    CHECK(a.applies == 1 && a.last.deltas.size() == 1);
    Delta d = a.last.deltas[0];
    CHECK(d.op == DeltaOp::Created && d.path == "/s:sys/host");
    CHECK(!d.old_yaml && d.new_yaml && d.new_yaml->find("r1") != std::string::npos);
    // the path had no content before
    CHECK(!a.last.old_yaml && a.last.new_yaml->find("host: r1") != std::string::npos);
    ui.merge("running", "/sys/host", "r2");
    d = a.last.deltas[0];
    CHECK(a.applies == 2 && d.op == DeltaOp::Modified);
    CHECK(d.old_yaml->find("r1") != std::string::npos);
    CHECK(a.last.old_yaml->find("host: r1") != std::string::npos);
    CHECK(a.last.new_yaml->find("host: r2") != std::string::npos);
    ui.remove("running", "/sys/host");
    d = a.last.deltas[0];
    CHECK(a.applies == 3 && d.op == DeltaOp::Deleted && d.old_yaml && !d.new_yaml);
    // and it has none after
    CHECK(a.last.old_yaml && !a.last.new_yaml);
    ui.merge("running", "/sys/host", "r2");

    // An error of an applier is the error of the edit. The applier that applied before it
    // gets a second apply, with the two contents the other way.
    {
        Owner b(hub.addr, "cpp-refuse", false, true, -1);
        b.refuse = true;
        try {
            ui.merge("running", "/sys/host", "r3");
            CHECK(false);
        } catch (const ydbx::Remote &e) {
            CHECK(e.code == "invalid");
            CHECK(std::string(e.what()).find("no such host") != std::string::npos);
        }
        wait_for(a.applies, 6);
        d = a.last.deltas[0];
        CHECK(d.op == DeltaOp::Modified);
        CHECK(d.old_yaml->find("r3") != std::string::npos);
        CHECK(d.new_yaml->find("r2") != std::string::npos);
        CHECK(a.last.old_yaml->find("host: r3") != std::string::npos);
        CHECK(a.last.new_yaml->find("host: r2") != std::string::npos);
        CHECK(b.applies == 1 && host_is(ui, "r2"));
    }

    // an owner that examines: its error ends the edit before an apply
    {
        Owner c(hub.addr, "cpp-check", true, false);
        c.refuse = true;
        THROWS(ui.merge("running", "/sys/host", "r4"), ydbx::Remote, "invalid");
        CHECK(c.checks == 1 && a.applies == 6);
        c.refuse = false;
        ui.merge("running", "/sys/host", "r4");
        CHECK(c.checks == 2 && c.applies == 0 && a.applies == 7);
        CHECK(c.last.new_yaml == a.last.new_yaml && c.last.old_yaml == a.last.old_yaml);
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

    // `apply` is for a datastore that each peer writes, with a schema
    auto applier = ydbx::Registration::as_owner();
    applier.handle_apply = true;
    THROWS(ui.register_("main", "/sys", applier), ydbx::Remote, "bad_value");

    // An apply goes to the Callback of its registration. Without a Callback, the answer is
    // no_handler at once.
    {
        Peer n(hub.addr, "cpp-callback");
        std::atomic<bool> stop{false};
        std::atomic<int> got{0};
        Request reg{RequestKind::Register};
        reg.datastore = "running";
        reg.path = "/sys";
        reg.registration = applier;
        reg.registration.priority = 5;
        std::atomic<bool> answer{true};
        n.start(reg, [&](Peer &p, const Event &e) {
            if (e.kind != Kind::Apply)
                return;
            got++;
            if (answer)
                p.respond(e);
        });
        std::thread serving([&] {
            while (!stop) {
                n.serve();
                usleep(10 * 1000);
            }
        });
        ui.merge("running", "/sys/host", "r8");
        CHECK(got == 1 && host_is(ui, "r8"));
        stop = true;
        serving.join();
    }
    {
        Peer n(hub.addr, "cpp-nobody");
        std::atomic<bool> stop{false};
        applier.priority = 5;
        n.register_("running", "/sys", applier);
        std::thread serving([&] {
            while (!stop) {
                n.serve();
                usleep(10 * 1000);
            }
        });
        THROWS(ui.merge("running", "/sys/host", "r9"), ydbx::Remote, "no_handler");
        CHECK(host_is(ui, "r8"));
        stop = true;
        serving.join();
    }
    return 0;
}
