// Callbacks: serve() calls the function of a request for each event of the request
// (docs/callback-design.md). One thread serves both peers, as an event loop does.
#include <ctime>
#include <memory>

#include "check.hpp"

using ydbx::Event;
using ydbx::Kind;
using ydbx::Peer;
using ydbx::Request;
using ydbx::RequestKind;

// What a callback saw.
struct Seen {
    int replies = 0, changes = 0, synced = 0, calls = 0, gets = 0, loaded = 0, cancelled = 0;
    bool ok = false;
    std::string code, yaml, path;
    std::uint64_t id = 0;
    std::size_t unrefreshed = 0;
    bool respond = false;
    const Peer *peer = nullptr;
};

static ydbx::Callback note(Seen &s) {
    return [&s](Peer &peer, const Event &e) {
        s.peer = &peer;
        switch (e.kind) {
        case Kind::Reply:
            s.replies++;
            s.id = e.id;
            s.ok = e.reply->ok();
            s.code = e.reply->error ? e.reply->error->code : "";
            s.yaml = e.reply->content ? e.reply->content->yaml.value_or("")
                                      : e.reply->yaml.value_or("");
            s.unrefreshed = e.reply->content ? e.reply->content->unrefreshed.size() : 0;
            break;
        case Kind::Change:
            s.changes++;
            s.yaml = e.yaml.value_or("");
            s.path = e.path;
            break;
        case Kind::Synced: s.synced++; break;
        case Kind::Call:
        case Kind::Get:
            (e.kind == Kind::Call ? s.calls : s.gets)++;
            s.path = e.path;
            if (s.respond)
                peer.respond(e, std::string("done: 1"));
            break;
        case Kind::LoadResult: s.loaded++; break;
        case Kind::Cancelled: s.cancelled++; break;
        default: break;
        }
    };
}

static Request on(RequestKind kind, const std::string &path) {
    Request r{kind};
    r.datastore = "main";
    r.path = path;
    return r;
}

// A request that registers at `path`.
static Request reg(const ydbx::Registration &registration, const std::string &path) {
    Request r = on(RequestKind::Register, path);
    r.registration = registration;
    return r;
}

// Serve the peers, as a loop does, until `done` is true, or 5 s.
template <class F> static void serve_until(const std::vector<Peer *> &peers, F done) {
    const std::time_t end = std::time(nullptr) + 5;
    while (!done()) {
        CHECK(std::time(nullptr) < end);
        std::vector<pollfd> f;
        for (Peer *p : peers)
            f.push_back({p->fd(), POLLIN, 0});
        poll(f.data(), f.size(), 50);
        for (Peer *p : peers)
            p->serve();
    }
}

static void wait_readable(Peer &p) {
    pollfd f{p.fd(), POLLIN, 0};
    CHECK(poll(&f, 1, 5000) == 1);
    usleep(200000); // the other replies arrive too
}

int main() {
    Hub hub("callbacks");
    Peer p(hub.addr, "cpp-cb-p");
    Peer ui(hub.addr, "cpp-cb-ui");
    auto both = [&] { return std::vector<Peer *>{&p, &ui}; };

    // a reply goes to the callback of its request
    Seen get, all;
    ui.set_callback(note(all));
    const std::uint64_t id = ui.start(on(RequestKind::Get, "/x"), note(get));
    serve_until(both(), [&] { return get.replies == 1; });
    CHECK(get.id == id && get.ok && get.peer == &ui && all.replies == 0);

    // a reply of a request without a callback goes to the callback of the peer
    ui.start(on(RequestKind::Get, "/x"));
    serve_until(both(), [&] { return all.replies == 1; });
    // an empty function is no callback
    ui.start(on(RequestKind::Get, "/x"), ydbx::Callback());
    serve_until(both(), [&] { return all.replies == 2; });

    // without a callback of the peer, serve() drops the event
    ui.set_callback({});
    ui.start(on(RequestKind::Get, "/x"));
    for (const std::time_t end = std::time(nullptr) + 5; ui.serve() == 0;)
        CHECK(std::time(nullptr) < end);
    CHECK(all.replies == 2);

    // subscriptions: the reply, synced and the changes. Both subscriptions get a change.
    Seen sub, wide, bad;
    p.register_("main", "/x", as_owner());
    ui.start(reg(as_subscriber(), "/x/**"), note(sub));
    ui.start(reg(as_subscriber(), "/**"), note(wide));
    serve_until(both(), [&] { return sub.synced == 1 && wide.synced == 1; });
    CHECK(sub.replies == 1 && sub.ok);
    p.merge("main", "/x/y", "7");
    serve_until(both(), [&] { return sub.changes == 1 && wide.changes == 1; });
    CHECK(sub.path == "/x/y" && sub.yaml.find('7') != std::string::npos);
    ui.start(reg(as_subscriber(true, false), "bad"), note(bad));
    serve_until(both(), [&] { return bad.replies == 1; });
    CHECK(!bad.ok && bad.code == "bad_value");

    // an owner gets the calls at its path and below, and answers in the callback. The
    // longer path wins.
    Seen svc, deep, call;
    svc.respond = deep.respond = true;
    p.start(reg(as_owner(), "/svc"), note(svc));
    p.start(reg(as_owner(), "/svc/deep"), note(deep));
    serve_until(both(), [&] { return svc.replies == 1 && deep.replies == 1; });
    ui.start(on(RequestKind::Call, "/svc/reset"), note(call));
    serve_until(both(), [&] { return call.replies == 1; });
    CHECK(svc.calls == 1 && svc.path == "/svc/reset");
    CHECK(call.ok && call.yaml.find("done") != std::string::npos);
    ui.start(on(RequestKind::Call, "/svc/deep/x"), note(call));
    serve_until(both(), [&] { return call.replies == 2; });
    CHECK(deep.calls == 1 && svc.calls == 1);

    // a call that the owner does not answer in time: the owner gets Cancelled
    svc.respond = false;
    Request slow = on(RequestKind::Call, "/svc/slow");
    slow.timeout = std::chrono::milliseconds(200);
    ui.start(slow, note(call));
    serve_until(both(), [&] { return svc.cancelled == 1 && call.replies == 3; });
    CHECK(svc.calls == 2 && call.code == "timeout");

    // an owner with `refresh` gets an event for its first data, and one for a read
    Seen stats, read;
    stats.respond = true;
    Request fresh = reg(as_refresher(std::chrono::milliseconds(1)), "/stats");
    p.start(fresh, note(stats));
    serve_until(both(), [&] { return stats.loaded == 1; });
    ui.start(on(RequestKind::Get, "/stats"), note(read));
    serve_until(both(), [&] { return read.replies == 1; });
    CHECK(stats.gets == 2 && read.ok && read.unrefreshed == 0);

    // a call that no callback gets: the answer is no_handler at once
    Seen orphan;
    p.register_("main", "/bare", as_owner());
    ui.start(on(RequestKind::Call, "/bare"), note(orphan));
    serve_until(both(), [&] { return orphan.replies == 1; });
    CHECK(!orphan.ok && orphan.code == "no_handler");

    // a callback cannot call a blocking function, serve() or poll(). start() works.
    int refused = 0;
    ui.start(on(RequestKind::Get, "/x"), [&](Peer &peer, const Event &) {
        THROWS(peer.get("main", "/x"), ydbx::InCallback, "");
        THROWS(peer.merge("main", "/x", "1"), ydbx::InCallback, "");
        THROWS(peer.register_("main", "/x", as_subscriber()), ydbx::InCallback, "");
        THROWS(peer.serve(), ydbx::InCallback, "");
        THROWS(peer.poll(), ydbx::InCallback, "");
        peer.start(on(RequestKind::Get, "/x"));
        refused++;
    });
    serve_until(both(), [&] { return refused == 1; });
    usleep(200000);
    ui.serve(); // the reply of the request of the callback

    // serve(max) takes at most `max` events. The fd stays readable for the rest.
    Seen some;
    for (int k = 0; k < 3; k++)
        ui.start(on(RequestKind::Get, "/x"), note(some));
    wait_readable(ui);
    CHECK(ui.serve(1) == 1 && some.replies == 1);
    pollfd f{ui.fd(), POLLIN, 0};
    CHECK(poll(&f, 1, 0) == 1);
    serve_until(both(), [&] { return some.replies == 3; });

    // an exception of a callback comes out of serve(). The other events of that serve()
    // get no callback. The next serve() works.
    int after = 0;
    for (int k = 0; k < 2; k++)
        ui.start(on(RequestKind::Get, "/x"), [&](Peer &, const Event &) {
            after++;
            throw std::runtime_error("boom");
        });
    wait_readable(ui);
    bool thrown = false;
    try {
        ui.serve();
    } catch (const std::runtime_error &e) {
        thrown = std::string(e.what()) == "boom";
    }
    CHECK(thrown && after == 1);
    Seen next;
    ui.start(on(RequestKind::Get, "/x"), note(next));
    serve_until(both(), [&] { return next.replies == 1; });

    // the functions go when nothing can call them any more
    auto token = [](std::weak_ptr<int> &w) {
        auto t = std::make_shared<int>(0);
        w = t;
        return [t](Peer &, const Event &) { (*t)++; };
    };
    std::weak_ptr<int> once, kept, gone;
    ui.start(on(RequestKind::Get, "/x"), token(once));
    CHECK(!once.expired());
    serve_until(both(), [&] { return once.expired(); }); // after its reply
    const std::uint64_t watch = ui.start(reg(as_subscriber(), "/x/**"), token(kept));
    ui.start(reg(as_subscriber(true, false), "bad"), token(gone));
    serve_until(both(), [&] { return gone.expired(); }); // after a failed reply
    wait_readable(ui);
    ui.serve();
    CHECK(!kept.expired()); // a subscription stays after its reply
    ui.unregister(watch);
    CHECK(kept.expired());
    Request stop = on(RequestKind::Unregister, "");
    stop.reg = ui.start(reg(as_subscriber(), "/x/**"), token(kept));
    ui.start(stop);
    serve_until(both(), [&] { return kept.expired(); }); // after the unregister
    const std::uint64_t own = p.start(reg(as_owner(), "/own"), token(kept));
    wait_readable(p);
    p.serve();
    CHECK(!kept.expired()); // an owner stays after its reply
    p.unregister(own);
    CHECK(kept.expired());
    // the reply of an unregister without a callback goes to the Callback of the peer
    Seen mine;
    p.set_callback(note(mine));
    Request end = on(RequestKind::Unregister, "");
    end.reg = p.start(reg(as_owner(), "/own"), token(kept));
    p.start(end);
    serve_until(both(), [&] { return kept.expired(); }); // after the unregister
    CHECK(mine.replies == 1 && mine.ok);
    p.set_callback({});
    ui.set_callback(token(kept));
    ui.set_callback(token(gone));
    CHECK(kept.expired() && !gone.expired()); // the function of the peer is replaced
    ui.set_callback({});
    CHECK(gone.expired());

    // poll() gives the events instead of the callbacks, and also lets the functions go
    ui.start(on(RequestKind::Get, "/x"), token(once));
    for (const std::time_t end = std::time(nullptr) + 5; !once.expired();) {
        CHECK(std::time(nullptr) < end);
        for (const Event &e : ui.poll(std::chrono::milliseconds(50)))
            CHECK(e.kind == Kind::Reply);
    }

    // a peer that was moved from: the callback gets the new Peer
    Peer moved = std::move(ui);
    Seen after_move;
    moved.start(on(RequestKind::Get, "/x"), note(after_move));
    Peer again = std::move(moved);
    serve_until({&p, &again}, [&] { return after_move.replies == 1; });
    CHECK(after_move.peer == &again);

    // a callback can destroy its Peer: it closes when serve() returns, and the other
    // events get no callback
    auto owned = std::make_unique<Peer>(std::move(again));
    int closing = 0;
    std::weak_ptr<int> held;
    auto t = std::make_shared<int>(0);
    held = t;
    for (int k = 0; k < 2; k++)
        owned->start(on(RequestKind::Get, "/x"), [&, t](Peer &, const Event &) {
            if (closing++ == 0)
                owned.reset();
        });
    t.reset();
    wait_readable(*owned);
    owned->serve();
    CHECK(!owned && closing == 1 && held.expired());
    return 0;
}
