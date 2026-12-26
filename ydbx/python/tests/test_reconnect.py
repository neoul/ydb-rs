"""A peer that connects again (docs/reconnect-design.md)."""
import time

import ydbx
from hub import HubTest, answer_get, give_data


class ReconnectTest(HubTest):
    def wait(self, p, kind, never=None):
        """Poll until an event of `kind` comes. An event of kind `never` before it is an
        error. Each `get` gets the data that the peer held as its answer."""
        deadline = time.monotonic() + 15
        # the events that came with an event that the test took
        kept = self.__dict__.setdefault("kept", {}).setdefault(id(p), [])
        while time.monotonic() < deadline:
            kept.extend(p.poll(0.05) if not kept else ())
            while kept:
                e = kept.pop(0)
                try:
                    answer_get(p, e)
                except ydbx.NotConnected:
                    pass  # the test stopped the hub that asked
                if e.kind == kind:
                    return e
                self.assertNotEqual(e.kind, never)
        self.fail(f"no event of kind {kind}")

    def test_a_call_without_an_answer_is_cancelled_before_the_loss_is_told(self):
        p, ui = self.peer("p", reconnect=True), self.peer("ui")
        p.register("main", "/x", owner=True, handles=["call"])
        ui.start("call", "main", "/x", timeout=60)
        call = self.wait(p, "call")
        self.stop_hub()
        self.assertEqual(self.wait(p, "cancelled", never="lost").id, call.id)
        self.wait(p, "lost")
        with self.assertRaises(ydbx.NotConnected):
            p.respond(call)

    def test_a_peer_connects_again_and_keeps_its_data(self):
        p = self.peer("p", reconnect=True)
        self.assertTrue(p.connected)
        p.register("main", "/x", owner=True, handles=["call"])
        give_data(p)
        p.register("main", "/x/**", subscriber=True)
        p.merge("main", "/x/if[name=e0]/mtu", "1500")
        self.stop_hub()
        self.wait(p, "lost")
        self.assertFalse(p.connected)
        # a write of data that the peer holds goes into the local data
        p.merge("main", "/x/if[name=e0]/mtu", "9000")
        self.assertIn("9000", p.read("main", "/x/if[name=e0]/mtu").yaml)
        with self.assertRaises(ydbx.NotConnected):
            p.get("main", "/x")
        with self.assertRaises(ydbx.NotConnected):
            p.merge("main", "/y", "1")
        self.start_hub()
        # the new hub asks for the data, and the event has what the peer held
        asked = self.wait(p, "get")
        self.assertEqual((asked.datastore, asked.path), ("main", "/x"))
        self.assertIn("mtu: 9000", asked.yaml)
        self.wait(p, "connected")
        self.assertTrue(p.connected)
        self.assertTrue(p.id)
        self.assertIn("9000", p.get("main", "/x/if[name=e0]/mtu").yaml)

    def test_an_owner_that_gives_no_data_after_it_connected_again_has_none(self):
        p = self.peer("p", reconnect=True)
        p.register("main", "/x", owner=True)
        give_data(p)
        # the peer holds the data of a subscription that it keeps
        p.register("main", "/x/**", subscriber=True)
        p.merge("main", "/x/v", "1")
        self.stop_hub()
        self.start_hub()
        # the peer does not write the data that it held to the new hub
        asked = None
        deadline = time.monotonic() + 15
        while asked is None and time.monotonic() < deadline:
            asked = next((e for e in p.poll(0.05) if e.kind == "get"), None)
        self.assertIn("v: 1", asked.yaml)
        p.respond(asked)
        self.assertIsNone(self.wait(p, "load_result").code)
        self.assertIsNone(p.get("main", "/x").yaml)

    def test_a_registration_that_is_not_restored_gives_restore_failed(self):
        p = self.peer("p", reconnect=True)
        gone = p.register("shared", "/z", owner=True)
        give_data(p)
        p.register("main", "/x", owner=True)
        give_data(p)
        self.stop_hub()
        self.wait(p, "lost")
        # the new hub has no datastore `shared`
        self.start_hub(shared=False)
        failed = self.wait(p, "restore_failed", never="connected")
        self.assertEqual(failed.failures, [ydbx.RestoreFailure(
            gone, "shared", "/z", "bad_value", failed.failures[0].message)])
        self.assertTrue(failed.failures[0].message)
        # the connection works, and the other registration is there
        self.assertTrue(p.connected)
        p.merge("main", "/x/v", "1")
        with self.assertRaises(ydbx.Remote):
            p.merge("shared", "/z/v", "1")
        # a restore without a failure gives "connected" with no failures
        self.stop_hub()
        self.wait(p, "lost")
        self.start_hub()
        self.assertEqual(self.wait(p, "connected", never="restore_failed").failures, [])

    def test_the_peer_of_a_group_that_connects_first_is_active(self):
        primary = self.peer("primary", reconnect=True)
        backup = self.peer("backup", reconnect=True)
        primary.register("main", "/x", owner=True, priority=10, group="x")
        give_data(primary)
        backup.register("main", "/x", owner=True, priority=5, group="x")
        # the second owner learns that it waits
        told = self.wait(backup, "owner")
        self.assertEqual((told.state, told.datastore, told.path), ("waiting", "main", "/x"))
        self.stop_hub()
        self.wait(primary, "lost")
        self.wait(backup, "lost")
        self.start_hub()
        # the backup connects first, so it is the owner at the new hub
        self.wait(backup, "connected")
        self.assertEqual(self.wait(primary, "owner").state, "waiting")
        self.wait(primary, "connected")
        backup.merge("main", "/x/v", "2")
        backup.close()
        self.assertEqual(self.wait(primary, "owner").state, "first")
        primary.merge("main", "/x/v", "1")

    def test_a_peer_without_the_option_ends_with_its_connection(self):
        p = self.peer("p")
        self.assertTrue(p.connected)
        self.stop_hub()
        with self.assertRaises(ydbx.NotConnected):
            for _ in range(400):
                self.assertFalse(any(e.kind == "lost" for e in p.poll(0.05)))
        self.assertFalse(p.connected)
        self.start_hub()
        with self.assertRaises(ydbx.NotConnected):
            p.get("main", "/x")
