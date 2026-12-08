// C++ example and smoke test for ydb.hpp.
#include <cassert>
#include <chrono>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <string>
#include <unistd.h>
#include "ydb.hpp"

using namespace std::chrono_literals;

int main() {
    ydb::DataBlock db("cpp-example");
    db.write("system:\n  hostname: my-machine\n  fan:\n    - {admin: true, speed: 100}\n");

    int changes = 0;
    auto hook = db.on_write(".system", [&](const ydb::Change& c) {
        ++changes;
        std::cout << "  hook: " << static_cast<char>(c.op) << ' ' << c.path << " = "
                  << c.new_value.value_or("-") << '\n';
    });

    db.set(".system.fan[+].speed", "50");
    assert(db.get(".system.fan[1].speed") == "50");
    assert(db.set(".system.fan[].speed", "70") == 2);
    assert(db.get_or(".nope", "default") == "default");
    assert(changes >= 3);
    db.remove_hook(hook);

    int rx = 0;
    db.on_read("/stats", [&](const std::string&) { return "rx: " + std::to_string(++rx) + "\n"; });
    assert(db.get("/stats/rx") == "1");

    try {
        db.set(".bad[", "x");
        assert(false);
    } catch (const ydb::Error& e) {
        assert(e.code() == YDB_E_PATH);
        std::cout << "  expected error: " << e.what() << '\n';
    }

    db.walk("/system", ydb::WalkFlags::ValueOnly, [](const std::string& p, const std::optional<std::string>& v) {
        std::cout << "  " << p << " = " << v.value_or("") << '\n';
        return true;
    });
    std::cout << "  query: " << db.query("..speed") << '\n';

    // YANG keyed list.
    db.define_list(".interfaces.interface", "name");
    db.set("/interfaces/interface[name=eth0]/mtu", "1500");
    db.write("interfaces:\n  interface:\n    - {name: eth0, enabled: true}\n");
    assert(db.get(".interfaces.interface[name=eth0].mtu") == "1500");
    try {
        db.set(".interfaces.interface[name=eth0].name", "eth9");
        assert(false);
    } catch (const ydb::Error& e) {
        assert(e.code() == YDB_E_INVALID);
    }

    // YANG module: writes are checked against ietf-interfaces.
    {
        ydb::DataBlock y("cpp-yang");
        const std::string dir = YANG_DIR;
        y.add_yang_path(dir);
        y.load_yang(dir + "/ietf-interfaces@2018-02-20.yang");
        y.set("/interfaces/interface[name=eth0]/description", "uplink");
        assert(y.get(".interfaces.interface[name=eth0].enabled") == "true");
        try {
            y.set(".interfaces.interface[name=eth0].enabled", "maybe");
            assert(false);
        } catch (const ydb::Error& e) {
            assert(e.code() == YDB_E_INVALID);
        }
        assert(y.validate().find("type") != std::string::npos); // mandatory `type` is missing
    }

    // Error codes: path vs data mismatch, YANG schema and module errors.
    {
        auto code_of = [](auto&& fn) {
            try {
                fn();
            } catch (const ydb::Error& e) {
                return static_cast<int>(e.code());
            }
            return 0;
        };
        auto module = [](const std::string& name, const std::string& text) {
            auto dir = std::filesystem::temp_directory_path() / ("ydb-cpp-" + std::to_string(getpid()));
            std::filesystem::create_directories(dir);
            auto path = (dir / (name + ".yang")).string();
            std::ofstream(path) << text;
            return path;
        };
        ydb::DataBlock p("cpp-paths");
        p.write("a: [1, 2]\n");
        assert(code_of([&] { p.set(".a[", "1"); }) == YDB_E_PATH);
        assert(code_of([&] { p.set(".a.x", "1"); }) == YDB_E_PATH_MISMATCH);

        ydb::DataBlock y("cpp-codes");
        assert(code_of([&] { y.load_yang(module("bad", "module bad {")); }) == YDB_E_SCHEMA);
        const auto imp = module("m", "module m { namespace \"urn:m\"; prefix m; import no-such-module { prefix x; } }");
        assert(code_of([&] { y.load_yang(imp); }) == YDB_E_MODULE_NOT_FOUND);
        const auto ug = module("ug", "module ug { namespace \"urn:ug\"; prefix ug; container c { uses nope; } }");
        assert(code_of([&] { y.load_yang(ug); }) == YDB_E_SCHEMA);
        y.set_lenient_schema(true);
        y.load_yang(ug);
    }

    // IPC with a writable subscriber.
    std::string addr = "uss://ydb-cpp-example-" + std::to_string(getpid());
    ydb::DataBlock sub("cpp-sub");
    db.connect(addr, "pub");
    sub.connect(addr, "sub:w");
    for (int i = 0; i < 100 && !sub.exists("/system/hostname"); i++) {
        db.serve(5ms);
        sub.serve(5ms);
    }
    sub.set(".from-sub", "hello");
    for (int i = 0; i < 100 && !db.exists(".from-sub"); i++) {
        sub.serve(5ms);
        db.serve(5ms);
    }
    assert(db.get(".from-sub") == "hello");

    ydb::DataBlock moved = std::move(sub); // handles and hooks move safely
    assert(moved.is_connected());
    std::cout << *db.dump() << "C++ example OK\n";
    return 0;
}
