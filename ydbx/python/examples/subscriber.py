"""A subscriber of the data of owner.py: it reads, subscribes, calls and shows the
change.

    YDBX_LIBRARY=.../libydbx.so PYTHONPATH=ydbx/python \\
        python3 ydbx/python/examples/subscriber.py [hub address]
"""

import sys

import ydbx


def main(addr):
    with ydbx.Peer(addr, "subscriber") as peer:
        level = peer.get("main", "/demo/level").yaml
        if level:
            print(f"level before: {level.strip()}")
        peer.register("main", "/demo/**", subscriber=True, initial=False)
        reply = peer.call("main", "/demo", "5")
        if reply:
            print(f"reply: {reply.strip()}")
        for event in peer.poll(5):
            if event.kind == "change" and event.yaml:
                print(f"change: {event.path} = {event.yaml.strip()}")
                return 0
        return 1


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else "unix-abstract://yhub"))
    except ydbx.YdbxError as error:
        sys.exit(str(error))
