"""The subscriber of subscriber.py, with `asyncio`: no function waits for the hub
(docs/event-loop.md). It works with owner.py.

    YDBX_LIBRARY=.../libydbx.so PYTHONPATH=ydbx/python \\
        python3 ydbx/python/examples/asyncio_subscriber.py [hub address]
"""

import asyncio
import sys

import ydbx


class Loop:
    """A peer in the event loop. `await request(...)` gives the reply."""

    def __init__(self, peer):
        self.peer = peer
        self.waiting = {}  # id of the request: future
        self.events = asyncio.Queue()
        self.loop = asyncio.get_running_loop()
        # one fd for each peer, and it does not change: add it once
        self.loop.add_reader(peer.fileno(), self.on_readable)

    def close(self):
        self.loop.remove_reader(self.peer.fileno())

    def on_readable(self):
        try:
            events = self.peer.poll()
        except ydbx.YdbxError as error:
            self.close()
            for future in self.waiting.values():
                future.set_exception(error)
            self.waiting.clear()
            return
        for event in events:
            if event.kind != "reply":
                self.events.put_nowait(event)
            elif (future := self.waiting.pop(event.id, None)) and not future.done():
                if event.reply.error:
                    future.set_exception(event.reply.error)
                else:
                    future.set_result(event.reply)

    async def request(self, kind, *args, **more):
        id = self.peer.start(kind, *args, **more)
        self.waiting[id] = future = self.loop.create_future()
        try:
            return await future
        except asyncio.CancelledError:
            self.waiting.pop(id, None)
            if kind == "call":
                self.peer.cancel(id)
            raise


async def main(addr):
    # `Peer` waits for the hub to connect
    with ydbx.Peer(addr, "asyncio") as peer:
        hub = Loop(peer)
        try:
            level = (await hub.request("get", "main", "/demo/level")).content.yaml
            if level:
                print(f"level before: {level.strip()}")
            await hub.request("register", "main", "/demo/**", subscriber=True, initial=False)
            reply = (await hub.request("call", "main", "/demo", yaml="5")).yaml
            if reply:
                print(f"reply: {reply.strip()}")
            while True:
                event = await asyncio.wait_for(hub.events.get(), 5)
                if event.kind == "change" and event.yaml:
                    print(f"change: {event.path} = {event.yaml.strip()}")
                    return
        finally:
            hub.close()


if __name__ == "__main__":
    try:
        asyncio.run(main(sys.argv[1] if len(sys.argv) > 1 else "unix-abstract://yhub"))
    except ydbx.YdbxError as error:
        sys.exit(str(error))
