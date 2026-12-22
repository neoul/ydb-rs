// The owners of a path examine and apply a change before the datastore has it
// (docs/transaction-design.md).
import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

import { type Event, type Handle, Peer } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub } from "./hub.ts";

// An owner of /sys in `running` that answers its checks and applies. It keeps what it got.
class Owner {
  peer!: Peer;
  reg = 0;
  refuse = false;
  slowMs = 0;
  got: Event[] = [];

  static async start(t: TestContext, hub: Hub, name: string, handles: Handle[], priority = 0): Promise<Owner> {
    const owner = new Owner();
    owner.peer = await hub.peer(t, name);
    owner.reg = await owner.peer.register("running", "/sys", { owner: true, handles, priority });
    void owner.#serve();
    return owner;
  }

  async #serve(): Promise<void> {
    for await (const e of this.peer.events()) {
      if (e.kind !== "check" && e.kind !== "apply") continue;
      if (this.slowMs > 0) await sleep(this.slowMs);
      if (this.refuse && !e.revert) await this.peer.respondError(e, "invalid", "no such host");
      else await this.peer.respond(e);
      this.got.push(e);
    }
  }

  count(kind: Event["kind"], revert = false): number {
    return this.got.filter((e) => e.kind === kind && e.revert === revert).length;
  }

  get last(): Event {
    return this.got.at(-1)!;
  }
}

async function host(ui: Peer): Promise<string> {
  return ((await ui.get("running", "/sys/host")).yaml ?? "").trim();
}

test("an applier gets the entries of a change", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", ["apply"]);
  await ui.merge("running", "/sys/host", "r1");
  const e = a.last;
  assert.deepEqual([e.kind, e.reg, e.datastore, e.revert], ["apply", a.reg, "running", false]);
  assert.ok(e.txn > 0 && e.timeoutMs > 0 && e.from !== "");
  assert.equal(e.changes.length, 1);
  let d = e.changes[0]!;
  assert.deepEqual([d.op, d.path, d.old, d.new!.trim()], ["created", "/s:sys/host", null, "r1"]);
  await ui.merge("running", "/sys/host", "r2");
  d = a.last.changes[0]!;
  assert.deepEqual([d.op, d.old!.trim(), d.new!.trim()], ["modified", "r1", "r2"]);
  assert.ok(a.last.txn > e.txn);
  await ui.remove("running", "/sys/host");
  d = a.last.changes[0]!;
  assert.deepEqual([d.op, d.old!.trim(), d.new], ["deleted", "r2", null]);
});

test("an error of an applier is the error of the edit, and the others revert", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", ["apply"]);
  const b = await Owner.start(t, hub, "b", ["apply"], -1);
  await ui.merge("running", "/sys/host", "r2");
  b.refuse = true;
  await assert.rejects(ui.merge("running", "/sys/host", "r3"), (error: any) => {
    assert.equal(error.code, "invalid");
    assert.match(error.message, /no such host/);
    return true;
  });
  for (let k = 0; k < 500 && a.count("apply", true) < 1; k++) await sleep(10);
  assert.equal(a.count("apply", true), 1);
  const d = a.last.changes[0]!;
  assert.deepEqual([a.last.revert, d.op, d.old!.trim(), d.new!.trim()], [true, "modified", "r3", "r2"]);
  assert.equal(b.count("apply", true), 0);
  assert.equal(await host(ui), "r2");
});

test("an owner that examines ends the edit before an apply", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", ["apply"]);
  const c = await Owner.start(t, hub, "c", ["check"]);
  c.refuse = true;
  await refused(ui.merge("running", "/sys/host", "r1"), "remote", "invalid");
  assert.deepEqual([c.count("check"), a.count("apply")], [1, 0]);
  c.refuse = false;
  await ui.merge("running", "/sys/host", "r1");
  assert.deepEqual([c.count("check"), c.count("apply"), a.count("apply")], [2, 0, 1]);
  assert.equal(c.last.txn, a.last.txn);
});

test("an edit and a commit take the time that the owners have", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", ["apply"]);
  a.slowMs = 500;
  await refused(ui.merge("running", "/sys/host", "r1", { timeoutMs: 100 }), "remote", "timeout");
  await sleep(1000);
  await ui.edit("running", [{ op: "merge", path: "/sys/host", yaml: "r1" }], { timeoutMs: 5000 });
  assert.equal(await host(ui), "r1");
  await refused(ui.merge("running", "/sys/host", "r1", { timeoutMs: 60001 }), "remote", "bad_value");
  await refused(ui.merge("running", "/sys/host", "r1", { timeoutMs: 0 }), "invalid");
  await ui.merge("candidate", "/sys/host", "r2");
  await refused(ui.commit("candidate", { timeoutMs: 100 }), "remote", "timeout");
  await sleep(1000);
  await ui.commit("candidate", { timeoutMs: 5000 });
  assert.equal(await host(ui), "r2");
  await refused(ui.commit("candidate", { timeoutMs: 0.5 }), "invalid");
  a.slowMs = 0;
  // without a time, the owners have the time of the hub
  await ui.merge("candidate", "/sys/host", "r3");
  await ui.commit("candidate");
  assert.equal(await host(ui), "r3");
});

test("check and apply are handles of a datastore that each peer writes", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  await refused(ui.register("main", "/sys", { owner: true, handles: ["apply"] }), "remote", "bad_value");
  await refused(ui.register("running", "/sys", { owner: true, handles: ["revert" as never] }), "invalid");
  await ui.register("running", "/sys", { owner: true, handles: ["check", "apply"] });
  // only a call, a refresh, a check and an apply have an answer
  await refused(ui.respond({ kind: "synced" } as Event), "invalid");
  await refused(ui.respondError({ kind: "change" } as Event, "invalid", "no"), "invalid");
});
