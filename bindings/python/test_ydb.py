"""Tests for the Python binding. Run: YDB_LIBRARY=.../libydb.so python3 -m unittest test_ydb"""

import os
import tempfile
import threading
import time
import unittest

from ydb import WALK_VALUE_ONLY, Change, Ydb, YdbError


class Basics(unittest.TestCase):
    def setUp(self):
        self.db = Ydb("py-test")
        self.db.write("system:\n  hostname: box\n  fan:\n    - {admin: true, speed: 100}\n")

    def tearDown(self):
        self.db.close()

    def test_read_write(self):
        db = self.db
        self.assertEqual(db.get("/system/fan/0/speed"), "100")
        self.assertEqual(db[".system.hostname"], "box")
        db[".system.fan[+]"] = {"admin": False, "speed": 50}
        self.assertEqual(db.get(".system.fan[1].admin"), "false")
        self.assertEqual(db.set(".system.fan[].speed", 70), 2)
        self.assertEqual(db.to_python(".system.fan"), [{"admin": "true", "speed": "70"}, {"admin": "false", "speed": "70"}])
        self.assertEqual(db.write_path(".system.mode = auto"), 1)
        self.assertIn(".system.mode", db)
        del db[".system.mode"]
        self.assertNotIn("/system/mode", db)
        with self.assertRaises(KeyError):
            db[".nope"]
        self.assertIsNone(db.get(".nope"))
        self.assertEqual(db.get(".nope", "dflt"), "dflt")

    def test_query_walk_dump(self):
        db = self.db
        db.write_path('.system.fan[+] = {admin: false, speed: 30}')
        hits = db.query('.system.fan[] | select(.admin == "false") | .speed')
        self.assertEqual(hits, [(".system.fan[1].speed", "30")])
        paths = [p for p, _ in db.walk("/system", WALK_VALUE_ONLY)]
        self.assertIn(".system.fan[1].admin", paths)
        self.assertIn("hostname: box", db.dump())
        self.assertEqual(dict(db)[".system.hostname"], "box")

    def test_errors(self):
        with self.assertRaises(YdbError) as e:
            self.db.set(".a[", "x")
        self.assertEqual(e.exception.code, 3)
        with self.assertRaises(YdbError):
            self.db.write("a: [1\n")

    def test_hooks(self):
        db = self.db
        seen: list[Change] = []
        hid = db.on_write(".system.fan", seen.append)
        db.set(".system.fan[0].speed", 120)
        db.remove(".system.fan[0]")
        self.assertEqual(str(seen[0]), "r .system.fan[0].speed = 120 (was 100)")
        self.assertEqual([c.op for c in seen[1:]], ["d", "d", "d"])
        db.remove_hook(hid)

        count = {"n": 0}

        def stats(path):
            count["n"] += 1
            return f"rx: {count['n']}\n"

        db.on_read("/stats", stats)
        self.assertEqual(db.get("/stats/rx"), "1")
        self.assertEqual(db.get(".stats.rx"), "2")


class Yang(unittest.TestCase):
    def test_keyed_list(self):
        with Ydb("py-yang") as db:
            db.define_list(".interfaces.interface", "name")
            db.set(".interfaces.interface[+]", {"name": "eth1", "mtu": 1500})  # dict entry, merged by key
            db.set("/interfaces/interface[name=eth0]/mtu", 9000)
            db.set(".interfaces.interface", [{"name": "eth1", "enabled": True}])
            self.assertEqual(db.get(".interfaces.interface[name=eth1].mtu"), "1500")
            self.assertEqual([e["name"] for e in db.to_python(".interfaces.interface")], ["eth0", "eth1"])
            with self.assertRaises(YdbError) as e:
                db.set(".interfaces.interface[name=eth0].name", "x")
            self.assertEqual(e.exception.code, 13)
            db.define_leaf_list(".dns")
            db.write("dns: [a, b, a]\n")
            self.assertEqual(db.to_python(".dns"), ["a", "b"])
            db.write("t: !yang!uint8 7\n")
            with self.assertRaises(YdbError):
                db.set(".t", 300)


YANG_DIR = os.path.join(os.path.dirname(__file__), "..", "..", "ydb", "tests", "yang")


class YangModules(unittest.TestCase):
    def test_ietf_interfaces(self):
        with Ydb("py-schema") as db:
            db.add_yang_path(YANG_DIR)
            db.load_yang(os.path.join(YANG_DIR, "ietf-ip@2018-02-22.yang"))
            db.load_yang(os.path.join(YANG_DIR, "iana-if-type@2026-10-23.yang"))
            db.set("/interfaces/interface[name=eth0]/type", "iana-if-type:ethernetCsmacd")
            db.set(".interfaces.interface[name=eth0].ipv4.mtu", 1500)
            self.assertEqual(db.get(".interfaces.interface[name=eth0].enabled"), "true")  # default
            with self.assertRaises(YdbError) as e:
                db.set(".interfaces.interface[name=eth0].ipv4.mtu", 10)
            self.assertEqual(e.exception.code, 13)
            self.assertIn("+--rw interface* [name]", db.schema_tree())
            self.assertEqual(db.validate(), [])


class ErrorCodes(unittest.TestCase):
    """Codes 14, 15, 16 and the strict / lenient schema switch."""

    UNKNOWN_GROUPING = 'module ug { namespace "urn:ug"; prefix ug; container c { uses nope; } }'

    def module(self, name, text):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        path = os.path.join(d.name, name + ".yang")
        with open(path, "w") as f:
            f.write(text)
        return path

    def code_of(self, fn):
        with self.assertRaises(YdbError) as e:
            fn()
        return e.exception.code

    def test_schema_errors(self):
        with Ydb("py-codes") as db:
            self.assertEqual(self.code_of(lambda: db.load_yang(self.module("bad", "module bad {"))), 14)
            imp = 'module m { namespace "urn:m"; prefix m; import no-such-module { prefix x; } }'
            self.assertEqual(self.code_of(lambda: db.load_yang(self.module("m", imp))), 15)
            ug = self.module("ug", self.UNKNOWN_GROUPING)
            self.assertEqual(self.code_of(lambda: db.load_yang(ug)), 14)  # strict by default
            db.set_lenient_schema(True)
            self.assertEqual(db.load_yang(ug), None)

    def test_path_errors(self):
        with Ydb("py-paths") as db:
            db.write("a: [1, 2]\n")
            self.assertEqual(self.code_of(lambda: db.set(".a[", "1")), 3)  # malformed path
            self.assertEqual(self.code_of(lambda: db.set(".a.x", "1")), 16)  # does not fit the data
            self.assertEqual(self.code_of(lambda: db.set(".a[9]", "1")), 16)


class Ipc(unittest.TestCase):
    def test_pub_sub(self):
        addr = f"uss://ydb-py-test-{os.getpid()}"
        pub = Ydb("py-pub")
        pub.write("cfg:\n  level: 1\n")
        pub.connect(addr, "pub")
        stop = threading.Event()

        def loop():
            while not stop.is_set():
                pub.serve(0.01)

        t = threading.Thread(target=loop)
        t.start()
        try:
            sub = Ydb("py-sub")
            sub.connect(addr, "sub:w")
            sub.sync("/")
            self.assertEqual(sub.get(".cfg.level"), "1")
            self.assertTrue(sub.connected)
            self.assertGreaterEqual(sub.fileno(), 0)
            sub.set(".cfg.from_sub", "yes")
            sub.flush()
            deadline = time.time() + 3
            while pub.get(".cfg.from_sub") is None and time.time() < deadline:
                time.sleep(0.01)
            self.assertEqual(pub.get(".cfg.from_sub"), "yes")
            sub.close()
        finally:
            stop.set()
            t.join()
            pub.close()


if __name__ == "__main__":
    unittest.main()
