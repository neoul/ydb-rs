import unittest

import ydbx
from hub import HubTest


class DataTest(HubTest):
    def refused(self, kind, code, function, *args, **kwargs):
        with self.assertRaises(kind) as caught:
            function(*args, **kwargs)
        self.assertEqual(caught.exception.code, code, caught.exception)
        return caught.exception

    def test_connect(self):
        p = self.peer("py", lease_ms=2000)
        self.assertTrue(p.id.startswith("py."))
        self.assertTrue(p.hub_id)
        self.assertEqual(p.lease_ms, 2000)
        self.assertGreaterEqual(p.fileno(), 0)
        with self.assertRaises(ydbx.Invalid):
            ydbx.Peer("nowhere://x")
        with self.assertRaises(ydbx.YdbxError):
            ydbx.Peer("unix-abstract://ydbx-py-no-hub", connect_timeout=0.2)
        with self.assertRaises(ydbx.YdbxError):
            ydbx.Peer(self.addr, max_frame=1 << 40)

    def test_a_full_send_queue(self):
        p = self.peer("py-small", send_queue=4096)
        p.register("main", "/q", owner=True, handles=["call"])
        with self.assertRaises(ydbx.QueueFull):
            p.merge("main", "/q/v", "v" * 8192)
        self.assertTrue(p.connected)
        p.merge("main", "/q/v", "small")
        self.assertTrue(issubclass(ydbx.InCallback, ydbx.YdbxError))

    def test_a_closed_peer_refuses(self):
        with ydbx.Peer(self.addr, "py") as p:
            pass
        p.close()
        with self.assertRaises(ydbx.Invalid):
            p.get("main", "/")
        with self.assertRaises(ydbx.Invalid):
            p.fileno()

    def test_datastores_and_peers(self):
        p = self.peer("py")
        stores = p.datastores()
        self.assertEqual([d.name for d in stores], ["main", "shared", "running", "candidate"])
        self.assertIsNone(stores[0].schema)
        self.assertEqual(stores[3].commit_to, "running")
        (me,) = p.list_peers("py")
        self.assertEqual(me.id, p.id)
        self.assertIn("pid", me.info)
        self.assertEqual(me.registrations, [])
        self.assertEqual(p.list_peers("nobody"), [])
        with self.assertRaises(ydbx.Invalid):
            p.list_peers("a\0b")

    def test_merge_get_and_claim(self):
        p = self.peer("py")
        # A path without an owner is open. The path of an owner that did not give its
        # data is closed for the other peers.
        holder = self.peer("holder")
        holder.register("main", "/held", owner=True)
        e = self.refused(ydbx.Remote, "owner_lost", p.merge, "main", "/held", "1")
        self.assertIn("/held", e.message)
        # the flag changes nothing at an open path
        p.merge("main", "/open", "1", ignore_not_owner=True)
        self.assertEqual(p.get("main", "/open").yaml.strip(), "1")
        self.assertIsNone(p.get("main", "/held").yaml)
        self.refused(ydbx.Remote, "owner_lost", p.remove, "main", "/held")
        with self.assertRaises(ydbx.Invalid):
            p.register("main", "/x", owner=True, on_lost="forget")
        own = p.register("main", "/x", owner=True, handles=["call"])
        (me,) = p.list_peers("py")
        self.assertEqual(me.registrations, [ydbx.RegistrationSummary(
            own, "main", ["/x"], True, True, ["call"], 0)])
        p.merge("main", "/x/y", "text with 한글")
        content = p.get("main", "/x/y")
        self.assertIn("text with 한글", content.yaml)
        self.assertEqual(content.stale, [])
        self.assertTrue(content.version)
        self.assertIsNone(p.get("main", "/x/none").yaml)
        self.refused(ydbx.Remote, "bad_value", p.get, "nothing", "/x")
        with self.assertRaises(ydbx.Invalid):
            p.merge("main", "/x", "[")
        # a zero byte would cut the text in C
        with self.assertRaises(ydbx.Invalid):
            p.merge("main", "/x", "a\0b")
        with self.assertRaises(ydbx.Invalid):
            p.merge("main", None, "1")
        with self.assertRaises(TypeError):
            p.merge("main", "/x", 1)
        p.unregister(own)
        self.refused(ydbx.Remote, "bad_value", p.unregister, own)

    def test_edit_delete_and_remove(self):
        p = self.peer("py")
        p.register("main", "/x", owner=True, handles=["call"])
        p.merge("main", "/x/y", "1")
        version = p.get("main", "/x").version
        changes = [ydbx.Change("merge", "/x/a", "1"), ydbx.Change("remove", "/x/y")]
        p.edit("main", changes, if_version=version)
        e = self.refused(ydbx.Remote, "version_mismatch", p.edit, "main", changes,
                         if_version=version)
        self.assertEqual(e.error_tag, "operation-failed")
        self.refused(ydbx.Remote, "exists", p.edit, "main",
                     [ydbx.Change("create", "/x/a", "1")])
        # `none` changes nothing, and the node must exist (RFC 6241 §7.2)
        p.edit("main", [ydbx.Change("none", "/x/a")])
        self.refused(ydbx.Remote, "missing", p.edit, "main",
                     [ydbx.Change("none", "/x/none")])
        with self.assertRaises(ydbx.Invalid):
            p.edit("main", [ydbx.Change("insert", "/x/a", "1")])
        p.delete("main", "/x/a")
        e = self.refused(ydbx.Remote, "missing", p.delete, "main", "/x/a")
        self.assertEqual(e.error_tag, "data-missing")
        p.remove("main", "/x/a")

    def test_lock(self):
        p, q = self.peer("p"), self.peer("q")
        p.lock("shared")
        self.refused(ydbx.Remote, "lock_denied", q.lock, "shared")
        p.unlock("shared")
        self.refused(ydbx.Remote, "lock_denied", p.unlock, "shared")

    def test_candidate(self):
        p = self.peer("py")
        p.merge("candidate", "/sys/host", "a")
        p.validate("candidate")
        p.commit("candidate")
        self.assertEqual(p.get("running", "/sys/host").yaml.strip(), "a")
        p.merge("candidate", "/sys/host", "b")
        p.discard("candidate")
        self.assertEqual(p.get("candidate", "/sys/host").yaml.strip(), "a")
        for f in (p.commit, p.discard, p.validate):
            self.refused(ydbx.Remote, "bad_value", f, "main")


if __name__ == "__main__":
    unittest.main()
