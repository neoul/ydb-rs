"""An owner gives its data when the hub asks with `load` (docs/owner-load-design.md)."""

import time
import unittest

import ydbx
from hub import HubTest


class LoadTest(HubTest):
    def load(self, name, path, yaml):
        """An owner of `path` that answers its `load` with `yaml`. The result is the event
        `"loaded"`."""
        p = self.peer(name)
        reg = p.register("running", path, owner=True, handles=["apply", "load"])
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

    def test_a_handle_that_the_package_does_not_know_is_an_error(self):
        p = self.peer("p")
        with self.assertRaises(ydbx.Invalid):
            p.register("running", "/sys", owner=True, handles=["loads"])


if __name__ == "__main__":
    unittest.main()
