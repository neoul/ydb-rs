// An owner gives its data when the hub asks with "get" (docs/owner-load-design.md).
import assert from "node:assert/strict";
import { test } from "node:test";

import type { Event, Peer } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub, giveData, next, quiet } from "./hub.ts";

// An owner of `path` that answers its "get" with `yaml`. The result is the event "load_result".
// Each owner gets "get": the registration names no handle for it.
async function load(p: Peer, path: string, yaml: string | null): Promise<Event> {
  const reg = await p.register("running", path, { owner: true });
  const asked = await next(p, "get");
  assert.deepEqual([asked.reg, asked.datastore, asked.path, asked.yaml], [reg, "running", path, null]);
  assert.deepEqual([asked.initial, asked.paths], [true, [path]]);
  assert.ok(asked.from !== "" && asked.timeoutMs > 0);
  await p.respond(asked, yaml);
  const told = await next(p, "load_result");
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
  // the summary of the peer has no handle for it
  const peers = await ui.listPeers("p");
  assert.deepEqual(peers[0]!.registrations[0]!.handles, []);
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

test("the path of an owner is closed for the other peers until its answer to load", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true });
  const asked = await next(p, "get");
  const error = await refused(ui.merge("main", "/x/v", "1"), "remote", "owner_lost");
  assert.match(error.message, /\/x\/v/);
  // the owner itself can write
  await p.merge("main", "/x/old", "1");
  // the answer replaces the data of the hub at the path
  await p.respond(asked, "x: {v: 2}");
  assert.equal((await next(p, "load_result")).code, "");
  assert.equal((await ui.get("main", "/x")).yaml, "v: 2\n");
  // the path is open: the change of another peer goes to the owner as "apply"
  const change = ui.merge("main", "/x/v", "3");
  const apply = await next(p, "apply");
  assert.deepEqual([apply.datastore, apply.changes.length], ["main", 1]);
  await p.respond(apply);
  await change;
  assert.equal((await ui.get("main", "/x/v")).yaml, "3\n");
});

test("an answer to load without data deletes the data of the path", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await ui.merge("main", "/x/v", "1");
  await ui.merge("main", "/other", "1");
  await p.register("main", "/x", { owner: true });
  await giveData(p);
  assert.equal((await ui.get("main", "/x")).yaml, null);
  assert.equal((await ui.get("main", "/other")).yaml, "1\n");
});

test("an error answer to load is told, and the path stays closed", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true });
  await p.respondError(await next(p, "get"), "denied", "no data yet");
  assert.notEqual((await next(p, "load_result")).code, "");
  await refused(ui.merge("main", "/x/v", "1"), "remote", "owner_lost");
});

test("a change at the path of an owner has the answer of the owner to apply", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true });
  await giveData(p);
  const denied = ui.merge("main", "/x/v", "1");
  denied.catch(() => {});
  await p.respondError(await next(p, "apply"), "denied", "not today");
  await refused(denied, "remote", "denied");
  // an owner that does not answer
  await refused(ui.merge("main", "/x/v", "1", { timeoutMs: 200 }), "remote", "timeout");
  assert.equal((await ui.get("main", "/x")).yaml, null);
});

test("an owner that closes without unregister keeps its path closed", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const q = await hub.peer(t, "q");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true });
  await giveData(p);
  const reg = await q.register("main", "/y", { owner: true });
  await giveData(q);
  await p.close();
  await refused(ui.merge("main", "/x/v", "1"), "remote", "owner_lost");
  // an owner that ends its registration opens the path
  await q.unregister(reg);
  await ui.merge("main", "/y/v", "1");
});

test("a peer of a group that waits gets no load", async (t) => {
  const hub = await Hub.start(t);
  const first = await hub.peer(t, "first");
  const second = await hub.peer(t, "second");
  await first.register("main", "/x", { owner: true, priority: 10, group: "x" });
  await giveData(first, "x: {v: 1}");
  await second.register("main", "/x", { owner: true, priority: 5, group: "x" });
  assert.equal((await next(second, "owner")).state, "waiting");
  await quiet(second);
  // it gets the load when it becomes the active peer of its group
  await first.close();
  const asked = await next(second, "get");
  assert.equal(asked.path, "/x");
  await second.respond(asked, "x: {v: 2}");
  assert.equal((await next(second, "load_result")).code, "");
  assert.equal((await second.get("main", "/x/v")).yaml, "2\n");
});

test("a handle that the package does not know is an error", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  // @ts-expect-error: each owner gets "get", and it is not a handle
  await refused(p.register("running", "/sys", { owner: true, handles: ["get"] }), "invalid");
});
