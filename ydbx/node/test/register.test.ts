// register and unregister: what a peer does at a path (docs/register-design.md).
import assert from "node:assert/strict";
import { test } from "node:test";

import { Peer } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub, next } from "./hub.ts";

test("an owner and a subscriber", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  const own = await p.register("main", "/x", { owner: true, handles: ["call"], onLost: "remove" });
  assert.notEqual(own, 0);
  const watch = await ui.register("main", "/x/**", { subscriber: true, initial: false });
  await p.merge("main", "/x/y", "1");
  const change = await next(ui, "change");
  assert.deepEqual([change.reg, change.path], [watch, "/x/y"]);
  // the owner did not give its data, so its path is closed for the other peers
  await refused(ui.merge("main", "/x/y", "2"), "remote", "owner_lost");
  await p.unregister(own);
  await refused(p.unregister(own), "remote", "bad_value");
  await refused(p.sendEvent("main", "/x", "alarm"), "remote", "not_owner");
  await ui.unregister(watch);
  await refused(ui.unregister(watch), "remote", "bad_value");
});

test("a call goes only to an owner that handles calls", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/quiet", { owner: true });
  await refused(ui.call("main", "/quiet/reset"), "remote", "no_owner");
  const own = await p.register("main", "/x", { owner: true, handles: ["call"] });
  const reply = ui.call("main", "/x/reset");
  const call = await next(p, "call");
  assert.equal(call.path, "/x/reset");
  // the call names the registration of the owner
  assert.equal(call.reg, own);
  await p.respond(call, "done: 1");
  assert.match((await reply)!, /done/);
});

test("the two roles in one registration", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const reg = await p.register("main", "/both", { subscriber: true, owner: true });
  assert.equal((await next(p, "synced")).reg, reg);
  await p.merge("main", "/both/z", "1");
  assert.equal((await next(p, "change")).reg, reg);
  await p.unregister(reg);
  await refused(p.sendEvent("main", "/both", "alarm"), "remote", "not_owner");
});

test("a registration that cannot be", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  await refused(p.register("main", "/a", {}), "invalid"); // no role
  await refused(p.register("main", "/a", { owner: true, handles: ["revert" as never] }), "invalid");
  await refused(p.register("main", "/a", { owner: true, onLost: "forget" as never }), "invalid");
  await refused(p.register("main", "/a", { owner: true, priority: 1.5 }), "invalid");
  await refused(p.register("main", "/a", { owner: true, handles: ["refresh"], refreshMs: -1 }), "invalid");
  // the hub refuses what a role cannot have
  await refused(p.register("main", "/a", { subscriber: true, handles: ["call"] }), "remote", "bad_value");
  await refused(p.register("main", "/a", { owner: true, refreshMs: 5 }), "remote", "bad_value");
  // nothing stays of them
  await p.register("main", "/a", { owner: true });
});

test("the old functions are gone", () => {
  for (const name of ["claim", "unclaim", "subscribe", "unsubscribe"]) {
    assert.equal(name in Peer.prototype, false, name);
  }
});

test("a registration with local data returns when the data is complete", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const reg = await p.register("main", "/empty/**", { subscriber: true });
  // the event that ends the first content is there before the result
  let got: any = null;
  void p.nextEvent().then((event) => (got = event));
  for (let i = 0; i < 10; i++) await Promise.resolve();
  assert.deepEqual([got?.kind, got?.reg], ["synced", reg]);
  assert.equal((await p.read("main", "/empty")).yaml, null);
});
