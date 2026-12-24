"""A real `yhub` for the tests, and the C compiler."""

import os
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

import ydbx

ROOT = Path(__file__).resolve().parents[2]

MODULE = """module s { namespace "urn:s"; prefix s;
  container sys { leaf host { type string; } leaf note { type string; } } }
"""


class HubTest(unittest.TestCase):
    """Each test has its own hub with `main`, `shared`, `running` and `candidate`."""

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="ydbx-py-")
        self.addCleanup(shutil.rmtree, self.dir)
        self.module = os.path.join(self.dir, "s.yang")
        with open(self.module, "w", encoding="utf-8") as f:
            f.write(MODULE)
        self.addr = f"unix-abstract://{os.path.basename(self.dir)}"
        self.addCleanup(self.stop_hub)
        self.start_hub()

    def start_hub(self, shared=True):
        """Start the hub at the address of the test. It has no data. Without `shared`, it
        has no datastore `shared`."""
        module = self.module
        schema = "schema=s,content=config"
        self.hub = subprocess.Popen(
            [os.environ["YHUB"], "-l", self.addr, "--schema", f"s={module}",
             "-D", "main", *(["-D", "shared"] if shared else []),
             "-D", f"running:{schema}",
             "-D", f"candidate:{schema},commit_to=running"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 5
        while True:
            try:
                ydbx.Peer(self.addr, "probe").close()
                return
            except ydbx.YdbxError:
                if time.monotonic() > deadline:
                    raise

    def stop_hub(self):
        if self.hub.poll() is None:
            self.hub.kill()
            self.hub.wait()

    def peer(self, name, **options):
        p = ydbx.Peer(self.addr, name, **options)
        self.addCleanup(p.close)
        return p

    def compile(self, source):
        """A C program of `source`, linked with the library under test."""
        out = os.path.join(self.dir, Path(source).stem)
        library = os.environ["YDBX_LIBRARY"]
        subprocess.run(
            [os.environ.get("CC", "cc"), "-std=c11", "-D_DEFAULT_SOURCE",
             "-I", str(ROOT / "include"), "-o", out, str(source), library,
             f"-Wl,-rpath,{os.path.dirname(library)}"],
            check=True,
        )
        return out
