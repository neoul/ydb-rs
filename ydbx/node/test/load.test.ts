// An owner gives its data when the hub asks with "load" (docs/owner-load-design.md).
import assert from "node:assert/strict";
import { test } from "node:test";

import type { Event, Peer } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub, next } from "./hub.ts";

// An owner of `path` that answers its "load" with `yaml`. The result is the event "loaded".
async function load(p: Peer, path: string, yaml: string | null): Promise<Event> {
  const reg = await p.register("running", path, { owner: true, handles: ["apply", "load"] });
  const asked = await next(p, "load");
  assert.deepEqual([asked.reg, asked.datastore, asked.path, asked.yaml], [reg, "running", path, null]);
  assert.ok(asked.from !== "" && asked.timeoutMs > 0);
  await p.respond(asked, yaml);
  const told = await next(p, "loaded");
  assert.deepEqual([told.reg, told.datastore], [reg, "running"]);
  return told;
}

test("the hub has the data of an owner after its answer to load", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  const told = await load(p, "/sys/host", "sys: {host: r1}");
  assert.deepEqual([told.code, told.message, told.warnings], ["", "", []]);
  assert.match((await ui.get("running", "/sys/host")).yaml!, /r1/);
  // the summary of the peer has the handle
  const peers = await ui.listPeers("p");
  assert.deepEqual(peers[0]!.registrations[0]!.handles, ["apply", "load"]);
});

test("data of a load that the schema refuses is told, and the path stays closed", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  const told = await load(p, "/sys/note", "sys: {note: [1, 2]}");
  assert.equal(told.code, "invalid");
  assert.notEqual(told.message, "");
  await refused(ui.merge("running", "/sys/note", "n1"), "remote", "owner_lost");
});

test("a handle that the package does not know is an error", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  // @ts-expect-error: not a handle
  await refused(p.register("running", "/sys", { owner: true, handles: ["loads"] }), "invalid");
});
