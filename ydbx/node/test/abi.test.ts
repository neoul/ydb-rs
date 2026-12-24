// The structures of abi.ts have the layout of ydbx.h.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";

import { koffi, STRUCTS } from "../src/abi.ts";

test("struct layout", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "ydbx-node-abi-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const lines: string[] = [];
  const found: string[] = [];
  for (const [name, type] of Object.entries(STRUCTS)) {
    lines.push(`printf("${name} %zu\\n", sizeof(${name}));`);
    found.push(`${name} ${koffi.sizeof(type)}`);
    for (const field of Object.keys(type.members!)) {
      lines.push(`printf("${name}.${field} %zu\\n", offsetof(${name}, ${field}));`);
      found.push(`${name}.${field} ${koffi.offsetof(type, field)}`);
    }
  }
  const source = join(dir, "abi.c");
  writeFileSync(source, `#include <stdio.h>\n#include "ydbx.h"\nint main(void) { ${lines.join("\n")} return 0; }\n`);
  const program = join(dir, "abi");
  const include = resolve(import.meta.dirname, "../../include");
  const built = spawnSync("cc", [`-I${include}`, "-o", program, source]);
  assert.equal(built.status, 0, String(built.stderr));
  assert.equal(Object.keys(STRUCTS).length, 18);
  assert.deepEqual(String(spawnSync(program).stdout).trim().split("\n"), found);
});
