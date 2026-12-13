"""The structs that the package declares are those of `ydbx.h`."""

import ctypes
import os
import subprocess
import tempfile
import unittest

from ydbx import _abi
from hub import ROOT


class AbiTest(unittest.TestCase):
    def test_sizes_and_offsets_are_those_of_c(self):
        lines, expected = [], []
        for struct in _abi.STRUCTS:
            name = struct.__name__
            lines.append(f'printf("{name} %zu\\n", sizeof({name}));')
            expected.append(f"{name} {ctypes.sizeof(struct)}")
            for field, _ in struct._fields_:
                lines.append(f'printf("{name}.{field} %zu\\n", offsetof({name}, {field}));')
                expected.append(f"{name}.{field} {getattr(struct, field).offset}")
        program = ("#include <stdio.h>\n#include \"ydbx.h\"\nint main(void) {\n"
                   + "\n".join(lines) + "\nreturn 0; }\n")
        with tempfile.TemporaryDirectory() as d:
            source, out = os.path.join(d, "sizes.c"), os.path.join(d, "sizes")
            with open(source, "w", encoding="utf-8") as f:
                f.write(program)
            subprocess.run([os.environ.get("CC", "cc"), "-I", str(ROOT / "include"),
                            source, "-o", out], check=True)
            got = subprocess.run([out], capture_output=True, text=True, check=True)
        self.assertEqual(got.stdout.splitlines(), expected)

    def test_the_library_has_the_version_of_the_package(self):
        self.assertEqual(_abi.lib.ydbx_abi_version(), _abi.ABI_VERSION)


if __name__ == "__main__":
    unittest.main()
