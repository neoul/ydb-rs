// A peer that connects again (docs/reconnect-design.md).
import assert from "node:assert/strict";
import { test } from "node:test";

import { refused } from "./data.test.ts";
import type { Event } from "../src/index.ts";
import { Hub, giveData, next, restored } from "./hub.ts";

test("a peer connects again and keeps its data", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p", { reconnect: true });
  assert.equal(p.connected, true);
  const own = await p.register("main", "/x", { owner: true, handles: ["call"] });
  // the load of a new registration has no data of the peer
  await giveData(p);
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
  // The peer does not write its data to the new hub. The hub asks for it, and the load
  // has the data that the peer held.
  const loads: Event[] = [];
  await restored(p, loads);
  assert.equal(loads.length, 1);
  assert.deepEqual([loads[0]!.reg, loads[0]!.datastore, loads[0]!.path], [own, "main", "/x"]);
  assert.match(loads[0]!.yaml!, /mtu: 9000/);
  assert.equal((await next(p, "load_result")).code, "");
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
  const failed = await restored(p);
  assert.equal(failed.kind, "restore_failed");
  assert.equal(failed.failures.length, 1);
  const f = failed.failures[0]!;
  // a failure is a registration that the hub refused
  assert.deepEqual(
    { ...f, message: "" },
    { reg: gone, datastore: "shared", path: "/z", code: "bad_value", message: "" },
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
  const again = await restored(p);
  assert.deepEqual([again.kind, again.failures], ["connected", []]);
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
  // the first owner did not give its data, so the path is closed for the peer that waits
  await refused(second.merge("main", "/x/v", "1"), "remote", "owner_lost");
  await first.close();
  assert.equal((await next(second, "owner")).state, "first");
  await second.merge("main", "/x/v", "1");
});
