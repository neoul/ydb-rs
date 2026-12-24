"""The local data of a peer (docs/local-data-design.md)."""
import unittest

import ydbx
from hub import HubTest


class LocalTest(HubTest):
    def setUp(self):
        super().setUp()
        self.p = self.peer("p")
        # an owner without the copy of its data: the tests are about a subscription
        self.p.register("main", "/x", owner=True, handles=["call"], local=False)
        self.p.merge("main", "/x/if[name=e0]/mtu", "1500")

    def test_a_kept_subscription_holds_the_data_of_the_hub(self):
        p = self.p
        # without `local`, the peer keeps nothing
        plain = p.register("main", "/x/**", subscriber=True, local=False)
        with self.assertRaises(ydbx.Invalid):
            p.read("main", "/x")
        p.unregister(plain)
        sub = p.register("main", "/x/**", subscriber=True)
        self.assertTrue(p.read("main", "/x/if[name=e0]/mtu").yaml.startswith("1500"))
        # the data is there when the edit returns
        p.merge("main", "/x", "if: [{name: e0, up: true}, {name: e1}]")
        e0 = p.read("main", "/x/if[name=e0]")
        self.assertIn("mtu: 1500", e0.yaml)
        self.assertIn("up:", e0.yaml)
        self.assertEqual(e0.stale, [])
        self.assertEqual(p.read("main", "/x").yaml, p.get("main", "/x").yaml)
        self.assertIsNone(p.read("main", "/x/none").yaml)
        p.remove("main", "/x/if[name=e1]")
        self.assertIsNone(p.read("main", "/x/if[name=e1]").yaml)
        p.unregister(sub)
        with self.assertRaises(ydbx.Invalid):
            p.read("main", "/x")

    def test_a_request_that_does_not_block_keeps_data(self):
        p = self.p
        id = p.start("register", "main", "/x", subscriber=True)
        synced = False
        while not synced:
            synced = any(e.kind == "synced" and e.reg == id for e in p.poll(5))
        self.assertIn("e0", p.read("main", "/x").yaml)

    def test_what_cannot_be_kept_or_read_is_refused(self):
        p = self.p
        with self.assertRaises(ydbx.Invalid):
            p.read("main", "/x")
        p.register("main", "/x/**", subscriber=True)
        with self.assertRaises(ydbx.Invalid):
            p.register("main", "y", subscriber=True)
        # a second registration can have the same data
        second = p.register("main", "/x/if", subscriber=True)
        p.unregister(second)
        with self.assertRaises(ydbx.Remote) as refused:
            p.register("nothing", "/y", subscriber=True)
        self.assertEqual(refused.exception.code, "bad_value")
        for path in ("/y", "/x/*", "x"):
            with self.assertRaises(ydbx.Invalid):
                p.read("main", path)


if __name__ == "__main__":
    unittest.main()
