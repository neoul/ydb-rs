"""A provider with `asyncio`. It owns /demo of the datastore `main`, and a call sets
/demo/level. It works with consumer.py and with the C examples.

    cargo build -p ydbx
    YDBX_LIBRARY=.../libydbx.so PYTHONPATH=ydbx/python \\
        python3 ydbx/python/examples/provider.py [hub address]
"""

import asyncio
import sys

import ydbx


async def serve(addr):
    with ydbx.Peer(addr, "provider") as peer:
        # the data goes when this program goes
        peer.register("main", "/demo", owner=True, handles=["call"], on_lost="remove")
        level = "1"
        # The hub asks for the data of /demo with the event "load". The path is closed
        # for the other peers until the hub has the answer (docs/owner-load-design.md).
        loaded = False
        while not loaded:
            for event in peer.poll(1):
                if event.kind == "load":
                    peer.respond(event, f"demo: {{level: {level}}}")
                loaded = loaded or event.kind == "loaded"
        print("ready", flush=True)
        loop = asyncio.get_running_loop()
        lost = loop.create_future()

        def on_readable():
            nonlocal level
            try:
                for event in peer.poll():
                    if event.kind == "load":
                        peer.respond(event, f"demo: {{level: {level}}}")
                    if event.kind != "call":
                        continue
                    if event.yaml:
                        level = event.yaml.strip()
                        peer.merge("main", "/demo/level", level)
                        peer.respond(event, "done")
                    else:
                        peer.respond_error(event, "bad_value", "no level")
            except ydbx.YdbxError as error:
                loop.remove_reader(peer.fileno())
                lost.set_exception(error)

        loop.add_reader(peer.fileno(), on_readable)
        await lost


if __name__ == "__main__":
    try:
        asyncio.run(serve(sys.argv[1] if len(sys.argv) > 1 else "unix-abstract://yhub"))
    except ydbx.YdbxError as error:
        sys.exit(str(error))
