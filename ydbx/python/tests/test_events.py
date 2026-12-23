import select
import subprocess
import sys
import threading
import time
import unittest

import ydbx
from hub import ROOT, HubTest


class EventTest(HubTest):
    def next(self, peer, kind):
        """Wait on the fd, as an event loop does, until an event of `kind` arrives."""
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            select.select([peer], [], [], 0.1)
            for event in peer.poll():
                if event.kind == kind:
                    return event
        self.fail(f"no `{kind}` event")

    def test_subscribe(self):
        p, ui = self.peer("p"), self.peer("ui")
        p.register("main", "/x", owner=True, handles=["call"])
        with self.assertRaises(ydbx.Remote):
            ui.register("main", "bad", subscriber=True, local=False)
        sub = ui.register("main", "/x/**", subscriber=True)
        self.assertEqual(self.next(ui, "synced").reg, sub)
        self.assertEqual(select.select([ui], [], [], 0.1)[0], [])
        p.merge("main", "/x/y", "1")
        e = self.next(ui, "change")
        self.assertEqual((e.reg, e.path, e.yaml.strip()), (sub, "/x/y", "1"))
        p.delete("main", "/x/y")
        self.assertIsNone(self.next(ui, "change").yaml)
        p.event("main", "/x", "alarm")
        self.assertIn("alarm", self.next(ui, "event").yaml)
        with self.assertRaises(ydbx.Remote):
            ui.event("main", "/x", "alarm")
        p.merge("main", "/x/s", "1")
        p.close()
        self.assertIn("/x", self.next(ui, "stale").path)
        self.assertTrue(ui.get("main", "/x/s").stale)
        ui.unregister(sub)
        with self.assertRaises(ydbx.Remote):
            ui.unregister(sub)

    def test_a_change_that_is_larger_than_a_message_comes_in_parts(self):
        p, small = self.peer("p"), self.peer("small", max_frame=1024)
        p.register("main", "/x", owner=True, handles=["call"])
        sub = small.register("main", "/x/**", subscriber=True, initial=False)
        yaml = "{" + ", ".join(f"k{i}: v{i:040d}" for i in range(40)) + "}"
        p.merge("main", "/x/big", yaml)
        # some parts can come in one poll
        parts = []
        deadline = time.monotonic() + 10
        while (not parts or parts[-1].more) and time.monotonic() < deadline:
            select.select([small], [], [], 0.1)
            parts.extend(small.poll())
        self.assertEqual({e.kind for e in parts}, {"change"})
        self.assertGreater(len(parts), 1)
        self.assertEqual({e.reg for e in parts}, {sub})
        self.assertEqual([e.more for e in parts], [True] * (len(parts) - 1) + [False])
        # the parts have all the values
        self.assertEqual(sum(e.yaml.count(": v") for e in parts), 40)
        # a small change is whole
        p.merge("main", "/x/big/k0", "1")
        self.assertFalse(self.next(small, "change").more)

    def test_poll_waits_no_longer_than_the_timeout(self):
        p = self.peer("p")
        start = time.monotonic()
        self.assertEqual(p.poll(0.5), [])
        self.assertTrue(0.4 < time.monotonic() - start < 2)
        with self.assertRaises(ValueError):
            p.poll(-1)

    def test_a_get_asks_the_provider_for_fresh_data(self):
        p, ui = self.peer("p"), self.peer("ui")
        # an owner that gives fresh data states the time
        with self.assertRaises(ydbx.Remote):
            p.register("main", "/stats", owner=True, handles=["refresh"])
        # a time is only for an owner that gives fresh data
        with self.assertRaises(ydbx.Remote):
            p.register("main", "/stats", owner=True, refresh=0.005)
        p.register("main", "/stats", owner=True, handles=["refresh"], refresh=0.001)
        # a negative time is refused, not a very long one
        with self.assertRaises(ydbx.Invalid):
            p.start("register", "main", "/neg", owner=True, handles=["refresh"], refresh=-1)

        def provide():
            for answer in ("fresh", "refuse"):
                e = self.next(p, "refresh")
                self.assertEqual((e.datastore, e.path, e.yaml), ("main", "/stats", None))
                if answer == "fresh":
                    p.merge("main", "/stats", "rx: 5")
                    p.respond(e)
                else:
                    p.respond_error(e, "denied", "no counters")

        t = threading.Thread(target=provide)
        t.start()
        c = ui.get("main", "/stats")
        self.assertEqual((c.yaml.strip(), c.unrefreshed), ("rx: 5", []))
        time.sleep(0.15)
        c = ui.get("main", "/stats", timeout=2.0)
        self.assertEqual((c.yaml.strip(), c.unrefreshed), ("rx: 5", ["/stats"]))
        t.join()
        with self.assertRaises(ydbx.Remote):
            ui.get("main", "/stats", timeout=0)
        id = p.start("register", "main", "/other", owner=True, handles=["refresh"],
                     refresh=1.0)
        reply = self.next(p, "reply")
        self.assertEqual((reply.id, reply.reply.error), (id, None))

    def test_call(self):
        p, ui = self.peer("p"), self.peer("ui")
        p.register("main", "/x", owner=True, handles=["call"])
        seen = []

        def serve():
            for _ in range(2):
                call = self.next(p, "call")
                seen.append(call)
                if "no" in (call.yaml or ""):
                    with self.assertRaises(ydbx.Invalid):
                        p.respond_error(call, "nonsense", "no")
                    p.respond_error(call, "denied", "not today")
                else:
                    p.respond(call, "done")

        thread = threading.Thread(target=serve)
        thread.start()
        self.assertEqual(ui.call("main", "/x", "yes").strip(), "done")
        with self.assertRaises(ydbx.Remote) as caught:
            ui.call("main", "/x", "no")
        self.assertEqual(caught.exception.code, "denied")
        thread.join()
        self.assertEqual((seen[0].path, seen[0].datastore), ("/x", "main"))
        self.assertTrue(seen[0].sender and seen[0].timeout_ms > 0)
        with self.assertRaises(ydbx.Remote) as caught:
            ui.call("main", "/nobody")
        self.assertEqual(caught.exception.code, "no_owner")
        # a call that nobody answers in time: the provider learns that it is cancelled
        with self.assertRaises(ydbx.Remote) as caught:
            ui.call("main", "/x", timeout=0.2)
        self.assertEqual(caught.exception.code, "timeout")
        self.next(p, "cancelled")
        with self.assertRaises(ydbx.Invalid):
            p.respond(ydbx.Event("synced"))

    def test_a_hub_that_goes_away(self):
        p = self.peer("p")
        self.stop_hub()
        with self.assertRaises(ydbx.NotConnected):
            p.merge("main", "/x", "1")
        with self.assertRaises(ydbx.NotConnected):
            p.poll()


class ExampleTest(HubTest):
    """The examples of Python and of C work with each other."""

    def run_pair(self, provider, consumer):
        serving = subprocess.Popen(provider + [self.addr], stdout=subprocess.PIPE, text=True)
        self.addCleanup(serving.stdout.close)
        try:
            self.assertEqual(serving.stdout.readline(), "ready\n")
            done = subprocess.run(consumer + [self.addr], capture_output=True, text=True,
                                  timeout=30)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(done.stdout.splitlines(),
                             ["level before: 1", "reply: done", "change: /demo/level = 5"])
            self.stop_hub()
            self.assertEqual(serving.wait(timeout=10), 1)
        finally:
            serving.kill()
            serving.wait()

    def python(self, name):
        return [sys.executable, str(ROOT / "python" / "examples" / name)]

    def test_python_with_python(self):
        self.run_pair(self.python("provider.py"), self.python("consumer.py"))

    def test_c_provider_and_python_consumer(self):
        self.run_pair([self.compile(ROOT / "examples" / "provider.c")],
                      self.python("consumer.py"))

    def test_python_provider_and_c_consumer(self):
        self.run_pair(self.python("provider.py"),
                      [self.compile(ROOT / "examples" / "consumer.c")])

    def test_asyncio_consumer(self):
        self.run_pair(self.python("provider.py"), self.python("asyncio_consumer.py"))

    def test_asyncio_consumer_without_a_hub_fails(self):
        self.stop_hub()
        done = subprocess.run(self.python("asyncio_consumer.py") + [self.addr],
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 1)
        self.assertIn("Connection refused", done.stderr)


if __name__ == "__main__":
    unittest.main()
