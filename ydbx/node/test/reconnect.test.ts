// A peer that connects again (docs/reconnect-design.md).
import assert from "node:assert/strict";
import { test } from "node:test";

import { refused } from "./data.test.ts";
import { Hub, next } from "./hub.ts";

test("a peer connects again and keeps its data", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p", { reconnect: true });
  assert.equal(p.connected, true);
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  await p.register("main", "/x/**", { subscriber: true });
  await p.merge("main", "/x/if[name=e0]/mtu", "1500");

  hub.kill();
  await next(p, "lost");
  assert.equal(p.connected, false);
  // a write of data that the peer holds goes into the local data
  await p.merge("main", "/x/if[name=e0]/mtu", "9000");
  assert.match((await p.read("main", "/x/if[name=e0]/mtu")).yaml!, /9000/);
  await refused(p.get("main", "/x"), "not_connected");
  await refused(p.merge("main", "/y", "1"), "not_connected");

  await hub.again();
  await next(p, "connected");
  assert.equal(p.connected, true);
  assert.notEqual(p.id, "");
  assert.match((await p.get("main", "/x/if[name=e0]/mtu")).yaml!, /9000/);
});

test("a registration that is not restored gives restore_failed", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p", { reconnect: true });
  const gone = await p.register("shared", "/z", { owner: true });
  await p.register("main", "/x", { owner: true });
  hub.kill();
  await next(p, "lost");
  // the new hub has no datastore `shared`
  await hub.again(false);
  let failed = await p.nextEvent({ signal: AbortSignal.timeout(10_000) });
  while (failed !== null && failed.kind !== "restore_failed") {
    assert.notEqual(failed.kind, "connected");
    failed = await p.nextEvent({ signal: AbortSignal.timeout(10_000) });
  }
  assert.equal(failed!.failures.length, 1);
  const f = failed!.failures[0]!;
  assert.deepEqual(
    { ...f, message: "" },
    { part: "registration", reg: gone, datastore: "shared", path: "/z", code: "bad_value", message: "" },
  );
  assert.notEqual(f.message, "");
  // the connection works, and the other registration is there
  assert.equal(p.connected, true);
  await p.merge("main", "/x/v", "1");
  await refused(p.merge("shared", "/z/v", "1"), "remote", "bad_value");
  // a restore without a failure gives "connected" with no failures
  hub.kill();
  await next(p, "lost");
  await hub.again();
  assert.deepEqual((await next(p, "connected")).failures, []);
});

test("a peer without the option ends with its connection", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  assert.equal(p.connected, true);
  hub.kill();
  for (;;) {
    const event = await p.nextEvent({ signal: AbortSignal.timeout(10_000) });
    if (event === null) break;
    assert.notEqual(event.kind, "lost");
  }
  assert.equal(p.connected, false);
  await hub.again();
  await refused(p.get("main", "/x"), "not_connected");
});

test("a call without an answer is cancelled before the loss is told", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p", { reconnect: true });
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  const reply = ui.call("main", "/x", "q", { timeoutMs: 60_000 });
  reply.catch(() => {});
  const call = await next(p, "call");
  hub.kill();
  for (;;) {
    const event = await p.nextEvent({ signal: AbortSignal.timeout(10_000) });
    assert.notEqual(event?.kind, "lost");
    if (event?.kind === "cancelled") {
      assert.equal(event.id, call.id);
      break;
    }
  }
  await next(p, "lost");
  await assert.rejects(reply);
});

test("an owner behind another one learns its state", async (t) => {
  const hub = await Hub.start(t);
  const first = await hub.peer(t, "first");
  const second = await hub.peer(t, "second");
  await first.register("main", "/x", { owner: true, priority: 10, group: "x" });
  await second.register("main", "/x", { owner: true, priority: 5, group: "x" });
  const told = await next(second, "owner");
  assert.deepEqual([told.state, told.datastore, told.path], ["waiting", "main", "/x"]);
  await refused(second.merge("main", "/x/v", "1"), "remote", "not_owner");
  await first.close();
  assert.equal((await next(second, "owner")).state, "first");
  await second.merge("main", "/x/v", "1");
});
