"""An owner gives its data when the hub asks with `get` (docs/owner-load-design.md)."""

import time
import unittest

import ydbx
from hub import HubTest, give_data


class LoadTest(HubTest):
    def load(self, name, path, yaml):
        """An owner of `path` that answers its `get` with `yaml`. The result is the event
        `"load_result"`."""
        p = self.peer(name)
        # each owner gets `get`: the registration names no handle for it
        reg = p.register("running", path, owner=True)
        asked = self.wait(p, "get")
        self.assertEqual((asked.reg, asked.datastore, asked.path), (reg, "running", path))
        self.assertEqual((asked.initial, asked.paths), (True, [path]))
        self.assertTrue(asked.sender and asked.timeout_ms > 0 and asked.yaml is None)
        p.respond(asked, yaml)
        told = self.wait(p, "load_result")
        self.assertEqual((told.reg, told.datastore), (reg, "running"))
        return told

    def wait(self, p, kind):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            for e in p.poll(0.02):
                if e.kind == kind:
                    return e
        self.fail(f"no event {kind!r}")

    def test_the_hub_has_the_data_of_the_owner_after_its_answer(self):
        told = self.load("p", "/sys/host", "sys: {host: r1}")
        self.assertEqual((told.code, told.message, told.warnings), (None, None, []))
        ui = self.peer("ui")
        self.assertIn("r1", ui.get("running", "/sys/host").yaml)

    def test_data_that_the_schema_refuses_is_told_and_the_path_stays_closed(self):
        told = self.load("bad", "/sys/note", "sys: {note: [1, 2]}")
        self.assertEqual(told.code, "invalid")
        self.assertTrue(told.message)
        ui = self.peer("ui")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/note", "n1")
        self.assertEqual(raised.exception.code, "owner_lost")

    def test_the_answer_replaces_the_data_of_the_hub_at_the_paths(self):
        p, ui = self.peer("p"), self.peer("ui")
        ui.merge("running", "/sys", "{host: r0, note: n0}")
        p.register("running", "/sys/host", owner=True)
        give_data(p, "sys: {host: r1}")
        self.assertEqual(ui.get("running", "/sys").yaml, "host: r1\nnote: n0\n")
        p.unregister(p.list_peers("p")[0].registrations[0].reg)
        # an answer without data deletes the data of the paths
        q = self.peer("q")
        q.register("running", "/sys/host", owner=True)
        give_data(q)
        self.assertEqual(ui.get("running", "/sys").yaml, "note: n0\n")

    def test_an_error_answer_keeps_the_path_closed(self):
        p, ui = self.peer("p"), self.peer("ui")
        p.register("running", "/sys/host", owner=True)
        p.respond_error(self.wait(p, "get"), "denied", "no data now")
        told = self.wait(p, "load_result")
        self.assertEqual(told.code, "denied")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/host", "r1")
        self.assertEqual(raised.exception.code, "owner_lost")

    def test_a_peer_of_a_group_that_waits_gets_no_load(self):
        a, b = self.peer("a"), self.peer("b")
        first = a.register("running", "/sys/host", owner=True, group="g")
        give_data(a, "sys: {host: r1}")
        second = b.register("running", "/sys/host", owner=True, group="g")
        seen = []
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline:
            seen += b.poll(0.05)
        self.assertEqual([(e.kind, e.state) for e in seen], [("owner", "waiting")])
        # it gets the load when it becomes the active peer of its group
        a.unregister(first)
        asked = self.wait(b, "get")
        self.assertEqual((asked.reg, asked.path, asked.yaml), (second, "/sys/host", None))
        b.respond(asked, "sys: {host: r2}")
        self.assertIsNone(self.wait(b, "load_result").code)
        self.assertIn("r2", b.get("running", "/sys/host").yaml)

    def test_a_handle_that_the_package_does_not_know_is_an_error(self):
        p = self.peer("p")
        # the event `get` has no handle
        for name in ("loads", "get", "refresh"):
            with self.assertRaises(ydbx.Invalid):
                p.register("running", "/sys", owner=True, handles=[name])


if __name__ == "__main__":
    unittest.main()
