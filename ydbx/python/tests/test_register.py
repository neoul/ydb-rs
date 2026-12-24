"""`register` and `unregister`: what a peer does at a path (docs/register-design.md)."""

import time
import unittest

import ydbx
from hub import HubTest, give_load


class RegisterTest(HubTest):
    def next(self, peer, kind):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            for event in peer.poll(0.1):
                if event.kind == kind:
                    return event
        self.fail(f"no `{kind}` event")

    def refused(self, error, code, function, *args, **kwargs):
        with self.assertRaises(error) as raised:
            function(*args, **kwargs)
        if code:
            self.assertEqual(raised.exception.code, code)

    def test_an_owner_and_a_subscriber(self):
        p, ui = self.peer("p"), self.peer("ui")
        own = p.register("main", "/x", owner=True, handles=["call"], on_lost="remove")
        self.assertNotEqual(own, 0)
        watch = ui.register("main", "/x/**", subscriber=True, initial=False)
        p.merge("main", "/x/y", "1")
        e = self.next(ui, "change")
        self.assertEqual((e.reg, e.path), (watch, "/x/y"))
        # the owner did not give its data, so its path is closed for the other peers
        self.refused(ydbx.Remote, "owner_lost", ui.merge, "main", "/x/y", "2")
        # After the load, a change of another peer goes to the owner. The load replaces
        # the data of the path.
        give_load(p, "x: {y: 1}")
        asked = ui.start("edit", "main", changes=[ydbx.Change("merge", "/x/y", "2")])
        apply = self.next(p, "apply")
        self.assertEqual((apply.reg, apply.path), (own, "/x"))
        p.respond_error(apply, "denied", "not today")
        done = self.next(ui, "reply")
        self.assertEqual((done.id, done.reply.error.code), (asked, "denied"))
        self.assertEqual(ui.get("main", "/x/y").yaml.strip(), "1")
        asked = ui.start("edit", "main", changes=[ydbx.Change("merge", "/x/y", "3")])
        p.respond(self.next(p, "apply"))
        done = self.next(ui, "reply")
        self.assertEqual((done.id, done.reply.error), (asked, None))
        self.assertEqual(ui.get("main", "/x/y").yaml.strip(), "3")
        p.unregister(own)
        self.refused(ydbx.Remote, "bad_value", p.unregister, own)
        self.refused(ydbx.Remote, "not_owner", p.event, "main", "/x", "alarm")
        ui.unregister(watch)
        self.refused(ydbx.Remote, "bad_value", ui.unregister, watch)

    def test_a_call_goes_only_to_an_owner_that_handles_calls(self):
        p, ui = self.peer("p"), self.peer("ui")
        p.register("main", "/quiet", owner=True)
        self.refused(ydbx.Remote, "no_owner", ui.call, "main", "/quiet/reset")
        own = p.register("main", "/x", owner=True, handles=["call"])
        asked = ui.start("call", "main", "/x/reset")
        call = self.next(p, "call")
        self.assertEqual(call.path, "/x/reset")
        # the call names the registration of the owner
        self.assertEqual(call.reg, own)
        p.respond(call, "done: 1")
        done = self.next(ui, "reply")
        self.assertEqual((done.id, done.reply.error), (asked, None))

    def test_the_two_roles_in_one_request(self):
        p = self.peer("p")
        reg = p.start("register", "main", "/both", subscriber=True, owner=True)
        seen = []
        while not any(e.kind == "synced" for e in seen):
            seen += p.poll(5)
        self.assertEqual([(e.kind, e.reg) for e in seen if e.kind == "synced"],
                         [("synced", reg)])
        self.assertEqual([(e.id, e.reply.error) for e in seen if e.kind == "reply"],
                         [(reg, None)])
        p.merge("main", "/both/z", "1")
        self.assertEqual(self.next(p, "change").reg, reg)
        ended = p.start("unregister", reg=reg)
        done = self.next(p, "reply")
        self.assertEqual((done.id, done.reply.error), (ended, None))
        self.refused(ydbx.Remote, "not_owner", p.event, "main", "/both", "alarm")

    def test_a_registration_that_cannot_be(self):
        p = self.peer("p")
        self.refused(ydbx.Invalid, None, p.register, "main", "/a")  # no role
        self.refused(ydbx.Invalid, None, p.start, "register", "main", "/a")
        # the events "apply" and "load" have no handle
        for name in ("revert", "apply", "load"):
            self.refused(ydbx.Invalid, None, p.register, "main", "/a", owner=True,
                         handles=[name])
        self.refused(ydbx.Invalid, None, p.register, "main", "/a", owner=True,
                     on_lost="forget")
        self.refused(ydbx.Invalid, None, p.register, "main", "/a", owner=True,
                     handles=["refresh"], refresh=-1)
        # the hub refuses what a role cannot have
        self.refused(ydbx.Remote, "bad_value", p.register, "main", "/a", subscriber=True,
                     handles=["call"])
        self.refused(ydbx.Remote, "bad_value", p.register, "main", "/a", owner=True,
                     refresh=0.005)
        # nothing stays of them
        p.register("main", "/a", owner=True)

    def test_the_old_functions_are_gone(self):
        for name in ("claim", "claim_refresh", "unclaim", "subscribe", "unsubscribe"):
            self.assertFalse(hasattr(ydbx.Peer, name), name)


if __name__ == "__main__":
    unittest.main()
