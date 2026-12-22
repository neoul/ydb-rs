"""The owners of a path examine and apply a change before the datastore has it
(docs/transaction-design.md)."""

import threading
import time
import unittest

import ydbx
from hub import HubTest


class Owner:
    """An owner of /sys in `running` in its own thread, and what it got."""

    def __init__(self, test, name, handles, priority=0):
        self.peer = test.peer(name)
        self.reg = self.peer.register("running", "/sys", owner=True, handles=handles,
                                      priority=priority)
        self.refuse, self.slow, self.stop = False, 0.0, False
        self.got = []
        self.thread = threading.Thread(target=self.run)
        self.thread.start()
        test.addCleanup(self.close)

    def close(self):
        self.stop = True
        self.thread.join()

    def run(self):
        while not self.stop:
            for e in self.peer.poll(0.02):
                if e.kind not in ("check", "apply"):
                    continue
                time.sleep(self.slow)
                if self.refuse and not e.revert:
                    self.peer.respond_error(e, "invalid", "no such host")
                else:
                    self.peer.respond(e)
                self.got.append(e)

    def count(self, kind, revert=False):
        return len([e for e in self.got if e.kind == kind and e.revert == revert])

    def wait(self, kind, revert, want):
        deadline = time.monotonic() + 5
        while self.count(kind, revert) < want and time.monotonic() < deadline:
            time.sleep(0.01)
        return self.count(kind, revert) == want


class ApplyTest(HubTest):
    def host(self, ui):
        return ui.get("running", "/sys/host").yaml.strip()

    def test_an_applier_gets_the_entries_of_a_change(self):
        ui = self.peer("ui")
        a = Owner(self, "a", ["apply"])
        ui.merge("running", "/sys/host", "r1")
        e = a.got[-1]
        self.assertEqual((e.kind, e.reg, e.datastore, e.revert), ("apply", a.reg, "running", False))
        self.assertTrue(e.txn > 0 and e.timeout_ms > 0 and e.sender)
        self.assertEqual(len(e.changes), 1)
        d = e.changes[0]
        self.assertIsInstance(d, ydbx.Delta)
        self.assertEqual((d.op, d.path, d.old, d.new.strip()),
                         ("created", "/s:sys/host", None, "r1"))
        ui.merge("running", "/sys/host", "r2")
        d = a.got[-1].changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new.strip()), ("modified", "r1", "r2"))
        self.assertGreater(a.got[-1].txn, e.txn)
        ui.remove("running", "/sys/host")
        d = a.got[-1].changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new), ("deleted", "r2", None))

    def test_an_error_of_an_applier_is_the_error_of_the_edit_and_the_others_revert(self):
        ui = self.peer("ui")
        a = Owner(self, "a", ["apply"])
        b = Owner(self, "b", ["apply"], priority=-1)
        ui.merge("running", "/sys/host", "r2")
        b.refuse = True
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/host", "r3")
        self.assertEqual(raised.exception.code, "invalid")
        self.assertIn("no such host", raised.exception.message)
        self.assertTrue(a.wait("apply", True, 1))
        e = a.got[-1]
        self.assertTrue(e.revert)
        d = e.changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new.strip()), ("modified", "r3", "r2"))
        self.assertEqual(b.count("apply", True), 0)
        self.assertEqual(self.host(ui), "r2")

    def test_an_owner_that_examines_ends_the_edit_before_an_apply(self):
        ui = self.peer("ui")
        a = Owner(self, "a", ["apply"])
        c = Owner(self, "c", ["check"])
        c.refuse = True
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/host", "r1")
        self.assertEqual(raised.exception.code, "invalid")
        self.assertEqual((c.count("check"), a.count("apply")), (1, 0))
        c.refuse = False
        ui.merge("running", "/sys/host", "r1")
        self.assertEqual((c.count("check"), c.count("apply"), a.count("apply")), (2, 0, 1))
        self.assertEqual(c.got[-1].txn, a.got[-1].txn)
        self.assertFalse(c.got[-1].revert)

    def test_an_edit_and_a_commit_take_the_time_that_the_owners_have(self):
        ui = self.peer("ui")
        a = Owner(self, "a", ["apply"])
        change = [ydbx.Change("merge", "/sys/host", "r1")]
        a.slow = 0.5
        with self.assertRaises(ydbx.Remote) as raised:
            ui.edit("running", change, timeout=0.1)
        self.assertEqual(raised.exception.code, "timeout")
        time.sleep(1)
        ui.edit("running", change, timeout=5)
        self.assertEqual(self.host(ui), "r1")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.edit("running", change, timeout=60.001)
        self.assertEqual(raised.exception.code, "bad_value")
        with self.assertRaises(ydbx.Invalid):
            ui.edit("running", change, timeout=0)
        ui.merge("candidate", "/sys/host", "r2")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.commit("candidate", timeout=0.1)
        self.assertEqual(raised.exception.code, "timeout")
        time.sleep(1)
        ui.commit("candidate", timeout=5)
        self.assertEqual(self.host(ui), "r2")
        with self.assertRaises(ydbx.Invalid):
            ui.commit("candidate", timeout=0)
        a.slow = 0

        # a request that does not block uses the time of the hub, or its own
        def reply(id):
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                for e in ui.poll(0.05):
                    if e.kind == "reply" and e.id == id:
                        return e.reply
            self.fail("no reply")

        change = [ydbx.Change("merge", "/sys/host", "r3")]
        self.assertIsNone(reply(ui.start("edit", "running", changes=change)).error)
        self.assertEqual(self.host(ui), "r3")
        r = reply(ui.start("edit", "running", changes=change, timeout=60.001))
        self.assertEqual(r.error.code, "bad_value")
        ui.merge("candidate", "/sys/host", "r4")
        r = reply(ui.start("commit", "candidate", timeout=60.001))
        self.assertEqual(r.error.code, "bad_value")
        self.assertIsNone(reply(ui.start("commit", "candidate")).error)

    def test_check_and_apply_are_handles_of_a_datastore_that_each_peer_writes(self):
        ui = self.peer("ui")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.register("main", "/sys", owner=True, handles=["apply"])
        self.assertEqual(raised.exception.code, "bad_value")
        with self.assertRaises(ydbx.Invalid):
            ui.register("running", "/sys", owner=True, handles=["revert"])
        ui.register("running", "/sys", owner=True, handles=["check", "apply"])


if __name__ == "__main__":
    unittest.main()
