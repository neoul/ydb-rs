"""An owner gives its data when the hub asks with `load` (docs/owner-load-design.md)."""

import time
import unittest

import ydbx
from hub import HubTest, give_load


class LoadTest(HubTest):
    def load(self, name, path, yaml):
        """An owner of `path` that answers its `load` with `yaml`. The result is the event
        `"loaded"`."""
        p = self.peer(name)
        # each owner gets `load`: the registration names no handle for it
        reg = p.register("running", path, owner=True)
        asked = self.wait(p, "load")
        self.assertEqual((asked.reg, asked.datastore, asked.path), (reg, "running", path))
        self.assertTrue(asked.sender and asked.timeout_ms > 0 and asked.yaml is None)
        p.respond(asked, yaml)
        told = self.wait(p, "loaded")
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
        told = self.load("load", "/sys/host", "sys: {host: r1}")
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
        give_load(p, "sys: {host: r1}")
        self.assertEqual(ui.get("running", "/sys").yaml, "host: r1\nnote: n0\n")
        p.unregister(p.list_peers("p")[0].registrations[0].reg)
        # an answer without data deletes the data of the paths
        q = self.peer("q")
        q.register("running", "/sys/host", owner=True)
        give_load(q)
        self.assertEqual(ui.get("running", "/sys").yaml, "note: n0\n")

    def test_an_error_answer_keeps_the_path_closed(self):
        p, ui = self.peer("p"), self.peer("ui")
        p.register("running", "/sys/host", owner=True)
        p.respond_error(self.wait(p, "load"), "denied", "no data now")
        told = self.wait(p, "loaded")
        self.assertEqual(told.code, "denied")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/host", "r1")
        self.assertEqual(raised.exception.code, "owner_lost")

    def test_a_peer_of_a_group_that_waits_gets_no_load(self):
        a, b = self.peer("a"), self.peer("b")
        first = a.register("running", "/sys/host", owner=True, group="g")
        give_load(a, "sys: {host: r1}")
        second = b.register("running", "/sys/host", owner=True, group="g")
        seen = []
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline:
            seen += b.poll(0.05)
        self.assertEqual([(e.kind, e.state) for e in seen], [("owner", "waiting")])
        # it gets the load when it becomes the active peer of its group
        a.unregister(first)
        asked = self.wait(b, "load")
        self.assertEqual((asked.reg, asked.path, asked.yaml), (second, "/sys/host", None))
        b.respond(asked, "sys: {host: r2}")
        self.assertIsNone(self.wait(b, "loaded").code)
        self.assertIn("r2", b.get("running", "/sys/host").yaml)

    def test_a_handle_that_the_package_does_not_know_is_an_error(self):
        p = self.peer("p")
        # the event `load` has no handle
        for name in ("loads", "load"):
            with self.assertRaises(ydbx.Invalid):
                p.register("running", "/sys", owner=True, handles=[name])


if __name__ == "__main__":
    unittest.main()
