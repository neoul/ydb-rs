"""Build `libydbx` and `yhub`, then run the tests of the Python package."""

import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def build():
    """The paths of `libydbx.so` and `yhub`, as Cargo names them."""
    done = subprocess.run(
        ["cargo", "build", "-p", "ydbx", "-p", "ydb", "--lib", "--bin", "yhub",
         "--message-format=json-render-diagnostics"],
        cwd=HERE.parents[1], stdout=subprocess.PIPE, text=True, check=True,
    )
    library = hub = None
    for line in done.stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        for name in message["filenames"]:
            if name.endswith("libydbx.so"):
                library = name
        if message["target"]["name"] == "yhub" and message.get("executable"):
            hub = message["executable"]
    if not library or not hub:
        sys.exit("run_tests: Cargo did not name libydbx.so and yhub")
    return library, hub


def main():
    library, hub = build()
    path = os.pathsep.join(filter(None, [str(HERE), os.environ.get("PYTHONPATH")]))
    env = dict(os.environ, YDBX_LIBRARY=library, YHUB=hub, PYTHONPATH=path)
    command = [sys.executable, "-m", "unittest", "discover", "-s", str(HERE / "tests")]
    sys.exit(subprocess.run(command, env=env).returncode)


if __name__ == "__main__":
    main()
