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
        peer.merge("main", "/demo", "{level: 1}")
        print("ready", flush=True)
        loop = asyncio.get_running_loop()
        lost = loop.create_future()

        def on_readable():
            try:
                for event in peer.poll():
                    if event.kind != "call":
                        continue
                    if event.yaml:
                        peer.merge("main", "/demo/level", event.yaml)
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
