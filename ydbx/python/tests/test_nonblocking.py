import select
import time
import unittest

import ydbx
from hub import HubTest


class NonblockingTest(HubTest):
    def setUp(self):
        super().setUp()
        self.p, self.ui = self.peer("p"), self.peer("ui")
        self.kept = {}

    def next(self, peer, kind, id=None):
        """Wait on the fd until an event of `kind` (and of `id`) arrives."""
        kept = self.kept.setdefault(peer, [])
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            for event in kept:
                if event.kind == kind and id in (None, event.id):
                    kept.remove(event)
                    return event
            select.select([peer], [], [], 0.1)
            kept.extend(peer.poll())
        self.fail(f"no `{kind}` event")

    def reply(self, peer, id):
        return self.next(peer, "reply", id).reply

    def test_each_request_gets_its_answer(self):
        p, ui = self.p, self.ui

        def done(kind, *args, **more):
            reply = self.reply(p, p.start(kind, *args, **more))
            self.assertIsNone(reply.error, kind)
            return reply

        own = p.start("register", "main", "/x", owner=True, handles=["call"])
        self.assertIsNone(self.reply(p, own).error)
        done("edit", "main", changes=[ydbx.Change("merge", "/x/y", "1")])
        done("event", "main", "/x", yaml="alarm")
        done("lock", "shared")
        done("unlock", "shared")
        done("validate", "candidate")
        done("commit", "candidate")
        done("discard", "candidate")
        self.assertEqual(done("get", "main", "/x/y").content.yaml.strip(), "1")
        self.assertEqual([s.id for s in done("list_peers", name="ui").peers], [ui.id])
        sub = ui.start("register", "main", "/x/**", subscriber=True)
        self.assertIsNone(self.reply(ui, sub).error)
        self.assertEqual(self.next(ui, "synced").reg, sub)
        self.assertIsNone(self.reply(ui, ui.start("unregister", reg=sub)).error)
        done("unregister", reg=own)

        error = self.reply(p, p.start("unlock", "shared")).error
        self.assertIsInstance(error, ydbx.Remote)
        self.assertEqual(error.code, "lock_denied")

    def test_a_registration_that_starts_has_more_paths_and_a_group(self):
        p, ui = self.p, self.ui
        own = p.start("register", "main", "/m", owner=True, more_paths=["/n"], group="g")
        self.assertIsNone(self.reply(p, own).error)
        # the second path is of `p`, and the second peer of the group waits
        self.assertIsNone(self.reply(p, p.start(
            "edit", "main", changes=[ydbx.Change("merge", "/n/y", "1")])).error)
        again = ui.start("register", "main", "/n", owner=True, group="g")
        self.assertEqual(self.next(ui, "owner").state, "waiting")
        self.assertIsNone(self.reply(ui, again).error)
        # a group without a name is refused
        error = self.reply(ui, ui.start("register", "main", "/o", owner=True, group="")).error
        self.assertIsInstance(error, ydbx.Remote)
        self.assertEqual(error.code, "bad_value")

    def test_calls_run_at_once_and_can_be_cancelled(self):
        p, ui = self.p, self.ui
        p.register("main", "/x", owner=True, handles=["call"])
        first = ui.start("call", "main", "/x", yaml="a")
        second = ui.start("call", "main", "/x", yaml="b")
        one, two = self.next(p, "call"), self.next(p, "call")
        p.respond(two, "B")
        self.assertEqual(self.reply(ui, second).yaml.strip(), "B")
        p.respond(one)
        self.assertIsNone(self.reply(ui, first).yaml)

        id = ui.start("call", "main", "/x")
        self.next(p, "call")
        ui.cancel(id)
        self.assertEqual(self.next(p, "cancelled").id, id)
        ui.cancel(id)
        error = self.reply(ui, ui.start("call", "main", "/x", timeout=0.2)).error
        self.assertIsInstance(error, (ydbx.Remote, ydbx.Timeout))

    def test_what_cannot_be_sent_is_refused_at_once(self):
        ui = self.ui
        with self.assertRaises(ydbx.Invalid):
            ui.start("nonsense")
        with self.assertRaises(ydbx.Invalid):
            ui.start("get", path="/x")
        with self.assertRaises(ydbx.Invalid):
            ui.start("register", "main", "/x", owner=True, on_lost="nonsense")
        id = ui.start("get", "main", "/x")
        with self.assertRaises(ydbx.Invalid):
            ui.cancel(id)
        self.assertIsNone(self.reply(ui, id).error)
        ui.close()
        with self.assertRaises(ydbx.Invalid):
            ui.start("get", "main", "/x")
        with self.assertRaises(ydbx.Invalid):
            ui.cancel(id)


if __name__ == "__main__":
    unittest.main()
