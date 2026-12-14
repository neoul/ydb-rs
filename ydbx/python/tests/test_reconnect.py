"""A peer that connects again (docs/reconnect-design.md)."""
import time

import ydbx
from hub import HubTest


class ReconnectTest(HubTest):
    def wait(self, p, kind):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if any(e.kind == kind for e in p.poll(0.05)):
                return
        self.fail(f"no event of kind {kind}")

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
