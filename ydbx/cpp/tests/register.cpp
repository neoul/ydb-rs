// register_() and unregister(): what a peer does at a path (docs/register-design.md).
#include "check.hpp"

static ydbx::Event next(ydbx::Peer &peer, ydbx::Kind kind) {
    for (int i = 0; i < 100; i++) {
        for (auto &event : peer.poll(std::chrono::milliseconds(100))) {
            if (event.kind == kind)
                return event;
        }
    }
    std::fprintf(stderr, "no event of kind %d\n", static_cast<int>(kind));
    std::exit(1);
}

// What the Callback of a registration saw.
struct Seen {
    int replies = 0, changes = 0, synced = 0, calls = 0, other = 0;
    std::uint64_t reg = 0; // of the last change or synced
};

// Serve the two peers until `count` is `want`.
static void serve(ydbx::Peer &a, ydbx::Peer &b, const int &count, int want) {
    for (int i = 0; i < 500 && count < want; i++) {
        pollfd fds[2] = {{a.fd(), POLLIN, 0}, {b.fd(), POLLIN, 0}};
        poll(fds, 2, 10);
        a.serve();
        b.serve();
    }
    CHECK(count == want);
}

int main() {
    Hub hub("register");
    ydbx::Peer p(hub.addr, "owner");
    ydbx::Peer ui(hub.addr, "ui");

    // an owner, and a subscriber that gets what the owner writes
    auto owner = ydbx::Registration::as_owner();
    owner.handle_call = true;
    owner.on_lost = ydbx::OnLost::Remove;
    const auto own = p.register_("main", "/x", owner);
    CHECK(own != 0);
    auto subscriber = ydbx::Registration::as_subscriber();
    subscriber.initial = false;
    const auto watch = ui.register_("main", "/x/**", subscriber);
    p.merge("main", "/x/y", "1");
    auto e = next(ui, ydbx::Kind::Change);
    CHECK(e.reg == watch && e.path == "/x/y");
    // only an event of the kind Owner has a state
    CHECK(e.state == ydbx::OwnerState::None);
    // the owner did not give its data, so its path is closed for the other peers
    THROWS(ui.merge("main", "/x/y", "2"), ydbx::Remote, "owner_lost");

    // a call goes only to an owner that handles calls
    p.register_("main", "/quiet", ydbx::Registration::as_owner());
    THROWS(ui.call("main", "/quiet/reset"), ydbx::Remote, "no_owner");
    ydbx::Request call{ydbx::RequestKind::Call};
    call.datastore = "main";
    call.path = "/x/reset";
    const auto asked = ui.start(call);
    e = next(p, ydbx::Kind::Call);
    // the call names the registration of the owner
    CHECK(e.reg == own && e.path == "/x/reset");
    p.respond(e, "done: 1");
    e = next(ui, ydbx::Kind::Reply);
    CHECK(e.id == asked && e.reply && e.reply->ok());

    // the two roles in one request: its Callback gets each event of the registration
    Seen s;
    ydbx::Request both{ydbx::RequestKind::Register};
    both.datastore = "main";
    both.path = "/both";
    both.registration = ydbx::Registration::as_owner();
    both.registration.subscriber = true;
    both.registration.handle_call = true;
    const auto reg = p.start(both, [&s](ydbx::Peer &peer, const ydbx::Event &event) {
        switch (event.kind) {
        case ydbx::Kind::Reply:
            CHECK(event.reply && event.reply->ok());
            s.replies++;
            break;
        case ydbx::Kind::Change:
            s.changes++;
            s.reg = event.reg;
            break;
        case ydbx::Kind::Synced:
            s.synced++;
            s.reg = event.reg;
            break;
        case ydbx::Kind::Call:
            s.calls++;
            peer.respond(event, "done: 1");
            break;
        case ydbx::Kind::Get:
            // each owner gives its data: this one has none
            peer.respond(event);
            break;
        case ydbx::Kind::LoadResult:
            CHECK(event.code.empty());
            break;
        default: s.other++;
        }
    });
    serve(p, ui, s.synced, 1);
    CHECK(s.replies == 1 && s.reg == reg);
    ydbx::Request edit{ydbx::RequestKind::Edit};
    edit.datastore = "main";
    edit.edits = {{ydbx::Op::Merge, "/both/z", "1"}};
    p.start(edit);
    serve(p, ui, s.changes, 1);
    CHECK(s.reg == reg);
    call.path = "/both/reset";
    ui.start(call);
    serve(p, ui, s.calls, 1);
    CHECK(s.other == 0);

    // a call at an owner without a callback does not go to the callback of an owner above it
    auto below = ydbx::Registration::as_owner();
    below.handle_call = true;
    const auto deep = p.register_("main", "/both/deep", below);
    int rest = 0;
    p.set_callback([&rest](ydbx::Peer &peer, const ydbx::Event &event) {
        if (event.kind == ydbx::Kind::Call) {
            rest++;
            peer.respond(event, "done: 1");
        }
    });
    call.path = "/both/deep/reset";
    ui.start(call);
    serve(p, ui, rest, 1);
    CHECK(s.calls == 1);
    p.set_callback({});
    p.unregister(deep);

    // unregister ends the two roles
    ydbx::Request end{ydbx::RequestKind::Unregister};
    end.reg = reg;
    const auto ended = p.start(end);
    for (bool done = false; !done;) {
        for (auto &event : p.poll(std::chrono::milliseconds(100)))
            done |= event.kind == ydbx::Kind::Reply && event.id == ended;
    }
    THROWS(p.event("main", "/both", "alarm"), ydbx::Remote, "not_owner");
    p.unregister(own);
    THROWS(p.unregister(own), ydbx::Remote, "bad_value");
    THROWS(p.event("main", "/x", "alarm"), ydbx::Remote, "not_owner");
    ui.unregister(watch);
    THROWS(ui.unregister(watch), ydbx::Remote, "bad_value");

    // a registration that the library cannot use
    THROWS(p.register_("main", "/a", ydbx::Registration{}), ydbx::Invalid, "");
    ydbx::Request none{ydbx::RequestKind::Register};
    none.datastore = "main";
    none.path = "/a";
    THROWS(p.start(none), ydbx::Invalid, "");
    // the hub refuses what a role cannot have
    auto bad = ydbx::Registration::as_subscriber();
    bad.handle_call = true;
    THROWS(p.register_("main", "/a", bad), ydbx::Remote, "bad_value");
    // nothing stays of them
    p.register_("main", "/a", ydbx::Registration::as_owner());

    // the library that the program loads has the ABI version of the header
    ydbx::detail::check_abi(YDBX_ABI_VERSION, YDBX_ABI_VERSION);
    THROWS(ydbx::detail::check_abi(YDBX_ABI_VERSION + 1, YDBX_ABI_VERSION), ydbx::Failed, "");
    return 0;
}
