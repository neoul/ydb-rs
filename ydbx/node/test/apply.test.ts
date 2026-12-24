// The owners of a path examine and apply a change before the datastore has it
// (docs/transaction-design.md).
import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

import { type Event, type Handle, Peer, type Trees } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub, keepLoad } from "./hub.ts";

// An owner of a path in `running` that answers its checks and applies. It keeps what it got.
// Its data is what the hub has, so its paths are open for the other peers.
// One path has the owners of one group only, so each owner of a test has a path of its own.
class Owner {
  peer!: Peer;
  reg = 0;
  refuse = false;
  slowMs = 0;
  got: Event[] = [];
  // the trees of each event: null if the peer has none
  trees: (Trees | null)[] = [];

  static async start(
    t: TestContext,
    hub: Hub,
    name: string,
    handles: Handle[] = [],
    priority = 0,
    path = "/sys",
    morePaths: string[] = [],
    local = true,
  ): Promise<Owner> {
    const owner = new Owner();
    owner.peer = await hub.peer(t, name);
    owner.reg = await owner.peer.register("running", path, {
      owner: true,
      handles,
      priority,
      morePaths,
      local,
    });
    await keepLoad(owner.peer, "running");
    void owner.#serve();
    return owner;
  }

  async #serve(): Promise<void> {
    for await (const e of this.peer.events()) {
      if (e.kind !== "check" && e.kind !== "apply") continue;
      if (this.slowMs > 0) await sleep(this.slowMs);
      this.trees.push(await this.peer.trees(e).catch(() => null));
      // before the answer: the request of the client ends when the hub has the answer
      this.got.push(e);
      if (this.refuse) await this.peer.respondError(e, "invalid", "no such host");
      else await this.peer.respond(e);
    }
  }

  count(kind: Event["kind"]): number {
    return this.got.filter((e) => e.kind === kind).length;
  }

  get last(): Event {
    return this.got.at(-1)!;
  }

  get lastTrees(): Trees {
    return this.trees.at(-1)!;
  }
}

async function host(ui: Peer): Promise<string> {
  return ((await ui.get("running", "/sys/host")).yaml ?? "").trim();
}

test("an applier gets the differences and the two trees of its path", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", []);
  await ui.merge("running", "/sys/host", "r1");
  const e = a.last;
  assert.deepEqual([e.kind, e.reg, e.datastore, e.path], ["apply", a.reg, "running", "/sys"]);
  assert.ok(e.timeoutMs > 0 && e.from !== "");
  // the path had no data before, and the tree starts at the root
  assert.deepEqual(a.lastTrees, { old: null, new: "sys:\n  host: r1\n" });
  assert.equal(e.back, false);
  // an event that has its answer has no trees, and only a check and an apply have them
  await refused(a.peer.trees(e), "invalid");
  await refused(a.peer.trees({ kind: "call" } as Event), "invalid");
  assert.equal(e.changes.length, 1);
  let d = e.changes[0]!;
  assert.deepEqual([d.op, d.path, d.old, d.new!.trim()], ["created", "/s:sys/host", null, "r1"]);
  await ui.merge("running", "/sys/host", "r2");
  d = a.last.changes[0]!;
  assert.deepEqual([d.op, d.old!.trim(), d.new!.trim()], ["modified", "r1", "r2"]);
  assert.deepEqual(a.lastTrees, { old: "sys:\n  host: r1\n", new: "sys:\n  host: r2\n" });
  await ui.remove("running", "/sys/host");
  d = a.last.changes[0]!;
  assert.deepEqual([d.op, d.old!.trim(), d.new], ["deleted", "r2", null]);
  // and it has none after
  assert.deepEqual(a.lastTrees, { old: "sys:\n  host: r2\n", new: null });
});

test("an owner without the data of its path gets no trees", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", [], 0, "/sys", [], false);
  await ui.merge("running", "/sys/host", "r1");
  assert.equal(a.last.changes.length, 1);
  assert.deepEqual(a.trees, [null]);
});

test("an error of an applier is the error of the edit, and the others take it back", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", [], 0, "/sys/host");
  const b = await Owner.start(t, hub, "b", [], -1, "/sys/note");
  await ui.merge("running", "/sys", "{host: r2, note: n2}");
  b.refuse = true;
  await assert.rejects(ui.merge("running", "/sys", "{host: r3, note: n3}"), (error: any) => {
    assert.equal(error.code, "invalid");
    assert.match(error.message, /no such host/);
    return true;
  });
  // a second apply, with the differences and the two trees the other way
  for (let k = 0; k < 500 && a.count("apply") < 3; k++) await sleep(10);
  assert.equal(a.count("apply"), 3);
  assert.equal(a.last.back, true);
  assert.deepEqual(a.lastTrees, { old: "sys:\n  host: r3\n", new: "sys:\n  host: r2\n" });
  const d = a.last.changes[0]!;
  assert.deepEqual([d.op, d.old!.trim(), d.new!.trim()], ["modified", "r3", "r2"]);
  assert.equal(b.count("apply"), 2);
  assert.equal(await host(ui), "r2");
});

test("an owner with paths gets only the nodes that change", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const two = await Owner.start(t, hub, "two", [], 0, "/sys/host", ["/sys/note"]);
  await ui.merge("running", "/sys", "{host: r1, note: n1}");
  assert.deepEqual(
    two.last.changes.map((c) => [c.path, c.old, c.new!.trim()]),
    [
      ["/s:sys/host", null, "r1"],
      ["/s:sys/note", null, "n1"],
    ],
  );
  await ui.merge("running", "/sys/note", "n2");
  assert.equal(two.count("apply"), 2);
  assert.deepEqual(
    two.last.changes.map((c) => [c.path, c.old!.trim(), c.new!.trim()]),
    [["/s:sys/note", "n1", "n2"]],
  );
  // a pattern
  await two.peer.unregister(two.reg);
  const each = await Owner.start(t, hub, "each", [], 0, "/sys/*");
  await ui.merge("running", "/sys", "{host: r3, note: n3}");
  assert.deepEqual(
    each.last.changes.map((c) => [c.path, c.old!.trim(), c.new!.trim()]),
    [
      ["/s:sys/host", "r1", "r3"],
      ["/s:sys/note", "n2", "n3"],
    ],
  );
  // two paths that can match one node
  await refused(
    ui.register("running", "/sys/host", { owner: true, morePaths: ["/sys"] }),
    "remote",
    "bad_value",
  );
});

test("an owner that examines ends the edit before an apply", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", [], 0, "/sys/host");
  const c = await Owner.start(t, hub, "c", ["check"], 0, "/sys/note");
  c.refuse = true;
  const both = "{host: r1, note: n1}";
  await refused(ui.merge("running", "/sys", both), "remote", "invalid");
  assert.deepEqual([c.count("check"), a.count("apply")], [1, 0]);
  c.refuse = false;
  await ui.merge("running", "/sys", both);
  // each owner applies, also one that names only the check
  assert.deepEqual([c.count("check"), c.count("apply"), a.count("apply")], [2, 1, 1]);
  // each owner gets the data of its own path
  assert.deepEqual(c.lastTrees, { old: null, new: "sys:\n  note: n1\n" });
  assert.deepEqual(a.lastTrees, { old: null, new: "sys:\n  host: r1\n" });
});

test("an edit and a commit take the time that the owners have", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  const a = await Owner.start(t, hub, "a", []);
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

test("an owner that applies has a path of the schema and known handles", async (t) => {
  const hub = await Hub.start(t);
  const ui = await hub.peer(t, "ui");
  await refused(ui.register("running", "/nothing", { owner: true }), "remote", "bad_value");
  await refused(ui.register("running", "/sys", { owner: true, handles: ["revert" as never] }), "invalid");
  // each owner applies: "apply" is not a handle
  await refused(ui.register("running", "/sys", { owner: true, handles: ["apply" as never] }), "invalid");
  await ui.register("running", "/sys", { owner: true, handles: ["check"] });
  // only a call, a refresh, a check, an apply and a load have an answer
  await refused(ui.respond({ kind: "synced" } as Event), "invalid");
  await refused(ui.respondError({ kind: "change" } as Event, "invalid", "no"), "invalid");
});
