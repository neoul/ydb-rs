import assert from "node:assert/strict";
import { test } from "node:test";

import { Peer, YdbxError, type Change } from "../src/index.ts";
import { Hub } from "./hub.ts";

// `promise` fails with a YdbxError of this kind and, if given, this code.
export async function refused(promise: Promise<unknown>, kind: string, code?: string): Promise<YdbxError> {
  let found: YdbxError | undefined;
  await assert.rejects(promise, (error: unknown) => {
    assert.ok(error instanceof YdbxError, String(error));
    assert.equal(error.kind, kind, error.message);
    if (code !== undefined) assert.equal(error.code, code, error.message);
    found = error;
    return true;
  });
  return found!;
}

test("connect", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "node", { leaseMs: 2000 });
  assert.match(p.id, /^node\./);
  assert.ok(p.hubId);
  assert.equal(p.leaseMs, 2000);
  await refused(Peer.connect("nowhere://x", "node"), "invalid");
  await assert.rejects(Peer.connect("unix-abstract://ydbx-node-no-hub", "node"), YdbxError);
  await refused(Peer.connect(hub.addr, "a\0b"), "invalid");
  await refused(Peer.connect(hub.addr, "node", { leaseMs: -1 }), "invalid");
});

test("a full send queue", async (t) => {
  const hub = await Hub.start(t);
  const p = await Peer.connect(hub.addr, "node-small", { sendQueue: 4096 });
  t.after(() => p.close());
  await p.register("main", "/q", { owner: true, handles: ["call"] });
  await refused(p.merge("main", "/q/v", "v".repeat(8192)), "queue_full");
  await p.merge("main", "/q/v", "small");
  await refused(Peer.connect(hub.addr, "node", { sendQueue: -1 }), "invalid");
});

test("a closed peer refuses", async (t) => {
  const p = await (await Hub.start(t)).peer(t, "node");
  await p.close();
  await p.close();
  await refused(p.get("main", "/"), "invalid");
  await refused(p.lock("shared"), "invalid");
  assert.equal(await p.nextEvent(), null);
});

test("datastores and peers", async (t) => {
  const p = await (await Hub.start(t)).peer(t, "node");
  const stores = await p.datastores();
  assert.equal(stores.length, 4);
  assert.equal(stores[0].name, "main");
  assert.equal(stores[0].schema, null);
  assert.equal(stores[3].commitTo, "running");
  const peers = await p.listPeers("node");
  assert.equal(peers.length, 1);
  assert.equal(peers[0].id, p.id);
  assert.ok(peers[0].info.pid);
  assert.deepEqual(peers[0].registrations, []);
  assert.deepEqual(await p.listPeers("nobody"), []);
  await refused(p.listPeers("a\0b"), "invalid");
});

test("register, merge and get", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "node");
  // A path without an owner is open. The path of an owner that did not give its data is
  // closed for the other peers.
  const holder = await hub.peer(t, "holder");
  await holder.register("main", "/held", { owner: true });
  const error = await refused(p.merge("main", "/held", "1"), "remote", "owner_lost");
  assert.match(error.message, /\/held/);
  // the flag changes nothing at an open path
  await p.merge("main", "/open", "1", { ignoreNotOwner: true });
  assert.equal((await p.get("main", "/held")).yaml, null);
  await refused(p.remove("main", "/held"), "remote", "owner_lost");
  await refused(p.register("main", "/x", { owner: true, onLost: "other" as never }), "invalid");
  const own = await p.register("main", "/x", { owner: true, handles: ["call"] });
  assert.deepEqual((await p.listPeers("node"))[0].registrations, [
    { reg: own, datastore: "main", paths: ["/x"], subscriber: true, owner: true, handles: ["call"], priority: 0, refreshMs: 0 },
  ]);
  await p.merge("main", "/x/y", "text with 한글");
  const content = await p.get("main", "/x/y");
  assert.match(content.yaml!, /text with 한글/);
  assert.ok(content.version);
  assert.deepEqual(content.stale, []);
  assert.equal((await p.get("main", "/x/none")).yaml, null);
  await refused(p.get("nothing", "/x"), "remote", "bad_value");
  await refused(p.merge("main", "/x", "["), "invalid");
  await refused(p.merge("main", "/x", "a\0b"), "invalid");
  await p.unregister(own);
  await refused(p.unregister(own), "remote", "bad_value");
});

test("edit, delete and remove", async (t) => {
  const p = await (await Hub.start(t)).peer(t, "node");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  await p.merge("main", "/x/y", "1");
  const { version } = await p.get("main", "/x");
  const changes: Change[] = [{ op: "merge", path: "/x/a", yaml: "1" }, { op: "remove", path: "/x/y" }];
  await p.edit("main", changes, { ifVersion: version });
  const error = await refused(p.edit("main", changes, { ifVersion: version }), "remote", "version_mismatch");
  assert.equal(error.errorTag, "operation-failed");
  await refused(p.edit("main", [{ op: "create", path: "/x/a", yaml: "1" }]), "remote", "exists");
  // "none" changes nothing, and the node must exist (RFC 6241 §7.2)
  await p.edit("main", [{ op: "none", path: "/x/a" }]);
  await refused(p.edit("main", [{ op: "none", path: "/x/none" }]), "remote", "missing");
  await refused(p.edit("main", [{ op: "other" as never, path: "/x" }]), "invalid");
  await p.delete("main", "/x/a");
  await refused(p.delete("main", "/x/a"), "remote", "missing");
  await p.remove("main", "/x/a");
});

test("lock and candidate", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const q = await hub.peer(t, "q");
  await p.lock("shared");
  await refused(q.lock("shared"), "remote", "lock_denied");
  await p.unlock("shared");
  await refused(p.unlock("shared"), "remote", "lock_denied");

  await p.merge("candidate", "/sys/host", "a");
  await p.validate("candidate");
  await p.commit("candidate");
  assert.match((await p.get("running", "/sys/host")).yaml!, /^a/);
  await p.merge("candidate", "/sys/host", "b");
  await p.discard("candidate");
  assert.match((await p.get("candidate", "/sys/host")).yaml!, /^a/);
  await refused(p.commit("main"), "remote", "bad_value");
  await refused(p.discard("main"), "remote", "bad_value");
  await refused(p.validate("main"), "remote", "bad_value");
});

test("calls without await run in order", async (t) => {
  const p = await (await Hub.start(t)).peer(t, "node");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  const results = await Promise.allSettled(
    Array.from({ length: 40 }, (_, i) => (i % 2 ? p.delete("main", "/x/none") : p.merge("main", "/x/y", `${i}`))),
  );
  for (const [i, result] of results.entries()) {
    if (i % 2) assert.equal(result.status === "rejected" && result.reason.code, "missing");
    else assert.equal(result.status, "fulfilled");
  }
  assert.match((await p.get("main", "/x/y")).yaml!, /^38/);
});
