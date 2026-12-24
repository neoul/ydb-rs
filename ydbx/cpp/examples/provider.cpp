/*
 * A provider with its own event loop. It owns /demo of the datastore `main`, and a call
 * sets /demo/level. It works with consumer.cpp and with the examples of C and Python.
 *
 *   cargo build -p ydbx
 *   c++ -std=c++17 -Iydbx/include -o provider ydbx/cpp/examples/provider.cpp \
 *       -Ltarget/debug -lydbx -Wl,-rpath,$PWD/target/debug
 *   ./provider [hub address]
 */
#include <iostream>
#include <poll.h>

#include "ydbx.hpp"

int main(int argc, char **argv) try {
    ydbx::Peer peer(argc > 1 ? argv[1] : "unix-abstract://yhub", "provider");
    // the data goes when this program goes
    auto owner = ydbx::Registration::as_owner();
    owner.handle_call = true;
    owner.on_lost = ydbx::OnLost::Remove;
    peer.register_("main", "/demo", owner);
    // The hub asks each owner for its data with a load. The answer is one tree from the
    // root. Until the hub has it, /demo is closed for the other peers.
    for (bool loaded = false; !loaded;) {
        for (const ydbx::Event &event : peer.poll(std::chrono::seconds(1))) {
            if (event.kind == ydbx::Kind::Load)
                peer.respond(event, "demo: {level: 1}");
            else if (event.kind == ydbx::Kind::Loaded)
                loaded = event.code.empty();
        }
    }
    std::cout << "ready" << std::endl;

    for (;;) {
        pollfd fd{peer.fd(), POLLIN, 0};
        if (poll(&fd, 1, -1) < 0) {
            std::perror("poll");
            return 1;
        }
        for (const ydbx::Event &event : peer.poll()) {
            if (event.kind != ydbx::Kind::Call)
                continue;
            if (event.yaml) {
                peer.merge("main", "/demo/level", *event.yaml);
                peer.respond(event, "done");
            } else {
                peer.respond_error(event, "bad_value", "no level");
            }
        }
    }
} catch (const ydbx::Error &error) {
    std::cerr << error.what() << '\n';
    return 1;
}
