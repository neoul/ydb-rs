/*
 * A subscriber of the data of owner.cpp: it reads, subscribes, calls and shows the change.
 *
 *   c++ -std=c++17 -Iydbx/include -o subscriber ydbx/cpp/examples/subscriber.cpp \
 *       -Ltarget/debug -lydbx -Wl,-rpath,$PWD/target/debug
 *   ./subscriber [hub address]
 */
#include <iostream>

#include "ydbx.hpp"

// The text of a YAML scalar, without the end of line.
static std::string line(const std::string &yaml) { return yaml.substr(0, yaml.find('\n')); }

int main(int argc, char **argv) try {
    ydbx::Peer peer(argc > 1 ? argv[1] : "unix-abstract://yhub", "subscriber");
    if (auto level = peer.get("main", "/demo/level").yaml)
        std::cout << "level before: " << line(*level) << '\n';
    auto subscriber = ydbx::Registration::as_subscriber();
    subscriber.initial = false;
    peer.register_("main", "/demo/**", subscriber);
    if (auto reply = peer.call("main", "/demo", "5"))
        std::cout << "reply: " << line(*reply) << '\n';
    for (const ydbx::Event &event : peer.poll(std::chrono::seconds(5))) {
        if (event.kind == ydbx::Kind::Change && event.yaml) {
            std::cout << "change: " << event.path << " = " << line(*event.yaml) << '\n';
            return 0;
        }
    }
    return 1;
} catch (const ydbx::Error &error) {
    std::cerr << error.what() << '\n';
    return 1;
}
