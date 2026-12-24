"""The owners of a path examine and apply a change before the datastore has it
(docs/transaction-design.md)."""

import threading
import time
import unittest

import ydbx
from hub import HubTest, keep_data


class Owner:
    """An owner of a path in `running` in its own thread, and what it got. One path has the
    owners of one group only, so each owner of a test has a path of its own."""

    def __init__(self, test, name, handles=(), priority=0, path="/sys", more_paths=(),
                 local=True):
        self.peer = test.peer(name)
        self.reg = self.peer.register("running", path, owner=True, handles=handles,
                                      priority=priority, more_paths=more_paths,
                                      local=local)
        # the paths are open for the other peers after the answer to the load
        keep_data(self.peer, "running")
        self.refuse, self.slow, self.stop = False, 0.0, False
        # the events, and the trees of each one: `None` if the peer has none
        self.got, self.trees = [], []
        self.thread = threading.Thread(target=self.run)
        self.thread.start()
        test.addCleanup(self.close)

    def close(self):
        self.stop = True
        self.thread.join()

    def end(self):
        """End the registration, so that a different owner can have its paths. The paths
        of an owner that goes without this stay closed."""
        self.close()
        self.peer.unregister(self.reg)

    def run(self):
        while not self.stop:
            for e in self.peer.poll(0.02):
                if e.kind not in ("check", "apply"):
                    continue
                time.sleep(self.slow)
                try:
                    self.trees.append(self.peer.trees(e))
                except ydbx.Invalid:
                    self.trees.append(None)
                if self.refuse:
                    self.peer.respond_error(e, "invalid", "no such host")
                else:
                    self.peer.respond(e)
                self.got.append(e)

    def count(self, kind):
        return len([e for e in self.got if e.kind == kind])

    def wait(self, kind, want):
        deadline = time.monotonic() + 5
        while self.count(kind) < want and time.monotonic() < deadline:
            time.sleep(0.01)
        return self.count(kind) == want


class ApplyTest(HubTest):
    def host(self, ui):
        return ui.get("running", "/sys/host").yaml.strip()

    def test_an_applier_gets_the_differences_and_the_two_trees_of_its_path(self):
        ui = self.peer("ui")
        a = Owner(self, "a")
        ui.merge("running", "/sys/host", "r1")
        e = a.got[-1]
        self.assertEqual((e.kind, e.reg, e.datastore, e.path), ("apply", a.reg, "running", "/sys"))
        self.assertTrue(e.timeout_ms > 0 and e.sender)
        # the path had no data before, and the tree starts at the root
        self.assertEqual(a.trees[-1], ydbx.Trees(None, "sys:\n  host: r1\n"))
        self.assertFalse(e.back)
        # an event that has its answer has no trees
        with self.assertRaises(ydbx.Invalid):
            a.peer.trees(e)
        self.assertEqual(len(e.changes), 1)
        d = e.changes[0]
        self.assertIsInstance(d, ydbx.Delta)
        self.assertEqual((d.op, d.path, d.old, d.new.strip()),
                         ("created", "/s:sys/host", None, "r1"))
        ui.merge("running", "/sys/host", "r2")
        d = a.got[-1].changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new.strip()), ("modified", "r1", "r2"))
        self.assertEqual(a.trees[-1], ydbx.Trees("sys:\n  host: r1\n", "sys:\n  host: r2\n"))
        ui.remove("running", "/sys/host")
        d = a.got[-1].changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new), ("deleted", "r2", None))
        # and it has none after
        self.assertEqual(a.trees[-1], ydbx.Trees("sys:\n  host: r2\n", None))

    def test_an_owner_without_the_data_of_its_path_gets_no_trees(self):
        ui = self.peer("ui")
        a = Owner(self, "a", local=False)
        ui.merge("running", "/sys/host", "r1")
        self.assertEqual(len(a.got[-1].changes), 1)
        self.assertEqual(a.trees, [None])

    def test_an_error_of_an_applier_is_the_error_of_the_edit_and_the_others_take_it_back(self):
        ui = self.peer("ui")
        a = Owner(self, "a", path="/sys/host")
        b = Owner(self, "b", priority=-1, path="/sys/note")
        ui.merge("running", "/sys", "{host: r2, note: n2}")
        b.refuse = True
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys", "{host: r3, note: n3}")
        self.assertEqual(raised.exception.code, "invalid")
        self.assertIn("no such host", raised.exception.message)
        # a second apply, with the differences and the two trees the other way
        self.assertTrue(a.wait("apply", 3))
        first, e = a.got[-2], a.got[-1]
        self.assertEqual((first.back, e.back), (False, True))
        self.assertEqual((a.trees[-1].old, a.trees[-1].new), (a.trees[-2].new, a.trees[-2].old))
        self.assertEqual(a.trees[-1], ydbx.Trees("sys:\n  host: r3\n", "sys:\n  host: r2\n"))
        d = e.changes[0]
        self.assertEqual((d.op, d.old.strip(), d.new.strip()), ("modified", "r3", "r2"))
        self.assertEqual(b.count("apply"), 2)
        self.assertEqual(self.host(ui), "r2")

    def test_an_owner_with_paths_gets_only_the_nodes_that_change(self):
        ui = self.peer("ui")
        two = Owner(self, "two", path="/sys/host", more_paths=["/sys/note"])
        ui.merge("running", "/sys", "{host: r1, note: n1}")
        self.assertTrue(two.wait("apply", 1))
        nodes = [(c.path, c.old, c.new.strip()) for c in two.got[-1].changes]
        self.assertEqual(nodes, [("/s:sys/host", None, "r1"), ("/s:sys/note", None, "n1")])
        ui.merge("running", "/sys/note", "n2")
        self.assertTrue(two.wait("apply", 2))
        nodes = [(c.path, c.old.strip(), c.new.strip()) for c in two.got[-1].changes]
        self.assertEqual(nodes, [("/s:sys/note", "n1", "n2")])
        # a pattern
        two.end()
        each = Owner(self, "each", path="/sys/*")
        ui.merge("running", "/sys", "{host: r3, note: n3}")
        self.assertTrue(each.wait("apply", 1))
        nodes = [(c.path, c.old.strip(), c.new.strip()) for c in each.got[-1].changes]
        self.assertEqual(nodes, [("/s:sys/host", "r1", "r3"), ("/s:sys/note", "n2", "n3")])
        # two paths that can match one node
        with self.assertRaises(ydbx.Remote) as raised:
            ui.register("running", "/sys/host", owner=True, more_paths=["/sys"])
        self.assertEqual(raised.exception.code, "bad_value")

    def test_an_owner_that_examines_ends_the_edit_before_an_apply(self):
        ui = self.peer("ui")
        a = Owner(self, "a", path="/sys/host")
        c = Owner(self, "c", ["check"], path="/sys/note")
        c.refuse = True
        both = "{host: r1, note: n1}"
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys", both)
        self.assertEqual(raised.exception.code, "invalid")
        self.assertEqual((c.count("check"), a.count("apply")), (1, 0))
        c.refuse = False
        ui.merge("running", "/sys", both)
        # each owner applies, also one that names only the check
        self.assertTrue(c.wait("apply", 1))
        self.assertEqual((c.count("check"), c.count("apply"), a.count("apply")), (2, 1, 1))
        # each owner gets the data of its own path
        self.assertEqual(c.got[-1].kind, "apply")
        self.assertEqual(c.trees[-1], ydbx.Trees(None, "sys:\n  note: n1\n"))
        self.assertEqual(a.trees[-1], ydbx.Trees(None, "sys:\n  host: r1\n"))

    def test_an_edit_and_a_commit_take_the_time_that_the_owners_have(self):
        ui = self.peer("ui")
        a = Owner(self, "a")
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

    def test_a_change_goes_to_the_owner_only_after_it_gave_its_data(self):
        ui, p = self.peer("ui"), self.peer("p")
        p.register("running", "/sys", owner=True)
        # the owner did not answer its load: the path is closed for the other peers
        with self.assertRaises(ydbx.Remote) as raised:
            ui.merge("running", "/sys/host", "r1")
        self.assertEqual(raised.exception.code, "owner_lost")
        # the owner itself can write
        p.merge("running", "/sys/host", "r0")
        keep_data(p, "running")
        self.assertEqual(self.host(ui), "r0")
        # the path is open now, and the owner that does not answer the apply is slow
        with self.assertRaises(ydbx.Remote) as raised:
            ui.edit("running", [ydbx.Change("merge", "/sys/host", "r1")], timeout=0.2)
        self.assertEqual(raised.exception.code, "timeout")
        self.assertEqual(self.host(ui), "r0")

    def test_an_owner_that_applies_has_a_path_of_the_schema_and_known_handles(self):
        ui = self.peer("ui")
        with self.assertRaises(ydbx.Remote) as raised:
            ui.register("running", "/nothing", owner=True)
        self.assertEqual(raised.exception.code, "bad_value")
        # each owner applies: the event has no handle
        for name in ("revert", "apply"):
            with self.assertRaises(ydbx.Invalid):
                ui.register("running", "/sys", owner=True, handles=[name])
        ui.register("running", "/sys", owner=True, handles=["check"])


if __name__ == "__main__":
    unittest.main()
