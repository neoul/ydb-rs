"""A peer that connects again (docs/reconnect-design.md)."""
import time

import ydbx
from hub import HubTest


class ReconnectTest(HubTest):
    def wait(self, p, kind, never=None):
        """Poll until an event of `kind` comes. An event of kind `never` before it is an
        error."""
        deadline = time.monotonic() + 15
        # the events that came with an event that the test took
        kept = self.__dict__.setdefault("kept", {}).setdefault(id(p), [])
        while time.monotonic() < deadline:
            kept.extend(p.poll(0.05) if not kept else ())
            while kept:
                e = kept.pop(0)
                if e.kind == kind:
                    return e
                self.assertNotEqual(e.kind, never)
        self.fail(f"no event of kind {kind}")

    def test_a_call_without_an_answer_is_cancelled_before_the_loss_is_told(self):
        p, ui = self.peer("p", reconnect=True), self.peer("ui")
        p.claim("main", "/x")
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
        p.claim("main", "/x")
        p.subscribe("main", "/x/**", local=True)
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
        self.wait(p, "connected")
        self.assertTrue(p.connected)
        self.assertTrue(p.id)
        self.assertIn("9000", p.get("main", "/x/if[name=e0]/mtu").yaml)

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
