import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { test, type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

import { Peer } from "../src/index.ts";
import { refused } from "./data.test.ts";
import { Hub, next, own, quiet } from "./hub.ts";

test("subscribe", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  await refused(ui.register("main", "bad", { subscriber: true, local: false }), "remote", "bad_value");
  const sub = await ui.register("main", "/x/**", { subscriber: true });
  assert.equal((await next(ui, "synced")).reg, sub);
  await quiet(ui);
  await p.merge("main", "/x/y", "1");
  const change = await next(ui, "change");
  assert.equal(change.reg, sub);
  assert.equal(change.path, "/x/y");
  assert.match(change.yaml!, /^1/);
  await p.delete("main", "/x/y");
  assert.equal((await next(ui, "change")).yaml, null);
  await p.sendEvent("main", "/x", "alarm");
  assert.match((await next(ui, "event")).yaml!, /alarm/);
  await refused(ui.sendEvent("main", "/x", "alarm"), "remote", "not_owner");
  await p.merge("main", "/x/s", "1");
  await p.close();
  assert.match((await next(ui, "stale")).path, /\/x/);
  assert.equal((await ui.get("main", "/x/s")).stale.length, 1);
  await ui.unregister(sub);
  await refused(ui.unregister(sub), "remote", "bad_value");
});

test("a change that is larger than a message comes in parts", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const small = await hub.peer(t, "small", { maxFrame: 1024 });
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  const sub = await small.register("main", "/x/**", { subscriber: true });
  await next(small, "synced");
  const members = Array.from({ length: 40 }, (_, i) => `k${i}: v${String(i).padStart(40, "0")}`);
  await p.merge("main", "/x/big", `{${members.join(", ")}}`);
  const parts = [await next(small, "change")];
  while (parts.at(-1)!.more) parts.push(await next(small, "change"));
  assert.ok(parts.length > 1);
  assert.deepEqual(
    parts.map((e) => e.more),
    parts.map((_, i) => i < parts.length - 1),
  );
  assert.ok(parts.every((e) => e.reg === sub));
  // the parts have all the values
  assert.equal(parts.reduce((n, e) => n + e.yaml!.split(": v").length - 1, 0), 40);
  // a small change is whole
  await p.merge("main", "/x/big/k0", "1");
  assert.equal((await next(small, "change")).more, false);
});

test("for await ends when the peer closes", async (t) => {
  const p = await (await Hub.start(t)).peer(t, "p");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  await p.register("main", "/x/**", { subscriber: true, initial: false });
  await p.merge("main", "/x/y", "1");
  const kinds: string[] = [];
  for await (const event of p.events()) {
    kinds.push(event.kind);
    if (event.kind === "change") void p.close();
  }
  assert.ok(kinds.includes("change"), `${kinds}`);
});

async function owner(t: TestContext): Promise<{ p: Peer; ui: Peer }> {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  // with the answer to its load, no event waits at the owner
  await own(p, "main", "/x", { handles: ["call"] });
  return { p, ui };
}

test("call and respond", async (t) => {
  const { p, ui } = await owner(t);
  const reply = ui.call("main", "/x", "yes");
  const call = await next(p, "call");
  assert.equal(call.path, "/x");
  assert.equal(call.datastore, "main");
  assert.ok(call.from);
  assert.equal(call.timeoutMs, 5000);
  await p.respond(call, "done");
  assert.match((await reply)!, /^done/);

  const denied = ui.call("main", "/x", "no");
  const second = await next(p, "call");
  await refused(p.respondError(second, "nonsense", "no"), "invalid");
  await p.respondError(second, "denied", "not today");
  await refused(denied, "remote", "denied");

  await refused(ui.call("main", "/nobody"), "remote", "no_owner");
  await refused(ui.call("main", "/x", null, { timeoutMs: 200 }), "remote", "timeout");
  await next(p, "cancelled");
  await refused(ui.call("main", "/x", null, { timeoutMs: -1 }), "invalid");
  await refused(p.respond({ kind: "synced", sub: 1 } as never), "invalid");
});

test("a get asks the provider for fresh data", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  const ui = await hub.peer(t, "ui");
  // an owner that gives fresh data states the time
  await refused(p.register("main", "/stats", { owner: true, handles: ["refresh"] }), "remote", "bad_value");
  // a time is only for an owner that gives fresh data
  await refused(p.register("main", "/stats", { owner: true, refreshMs: 5 }), "remote", "bad_value");
  await p.register("main", "/stats", { owner: true, handles: ["refresh"], refreshMs: 1 });
  const fresh = ui.get("main", "/stats");
  const asked = await next(p, "refresh");
  assert.equal(asked.path, "/stats");
  assert.equal(asked.datastore, "main");
  assert.equal(asked.yaml, null);
  await p.merge("main", "/stats", "rx: 5");
  await p.respond(asked);
  const got = await fresh;
  assert.match(got.yaml!, /rx: 5/);
  assert.deepEqual(got.unrefreshed, []);
  await sleep(150);
  const old = ui.get("main", "/stats", { timeoutMs: 2000 });
  await p.respondError(await next(p, "refresh"), "denied", "no counters");
  assert.deepEqual((await old).unrefreshed, ["/stats"]);
  await refused(ui.get("main", "/stats", { timeoutMs: 0 }), "invalid");
});

test("the event loop runs while a call waits", async (t) => {
  const { ui } = await owner(t);
  let ticks = 0;
  const timer = setInterval(() => ticks++, 20);
  await refused(ui.call("main", "/x", null, { timeoutMs: 500 }), "remote", "timeout");
  clearInterval(timer);
  assert.ok(ticks >= 10, `${ticks}`);
});

test("an aborted signal sends nothing", async (t) => {
  const { p, ui } = await owner(t);
  await assert.rejects(ui.call("main", "/x", "q", { signal: AbortSignal.abort() }), { name: "AbortError" });
  await quiet(p);
});

test("abort ends a call that was sent", async (t) => {
  const { p, ui } = await owner(t);
  const abort = new AbortController();
  const reply = ui.call("main", "/x", "q", { signal: abort.signal });
  const call = await next(p, "call");
  abort.abort();
  await assert.rejects(reply, { name: "AbortError" });
  assert.equal((await next(p, "cancelled")).id, call.id);
});

test("calls of one peer run at once", async (t) => {
  const { p, ui } = await owner(t);
  const first = ui.call("main", "/x", "1");
  const call = await next(p, "call");
  await ui.get("main", "/x");
  const second = ui.call("main", "/x", "2");
  await p.respond(await next(p, "call"), "two");
  assert.match((await second)!, /^two/);
  await p.respond(call, "one");
  assert.match((await first)!, /^one/);
});

test("close waits for the replies", async (t) => {
  const { p, ui } = await owner(t);
  const reply = ui.call("main", "/x", "q");
  const merge = ui.merge("shared", "/s", "1");
  const closed = ui.close();
  await p.respond(await next(p, "call"), "done");
  assert.match((await reply)!, /^done/);
  await merge.catch((error) => assert.equal(error.kind, "remote"));
  await closed;
  await refused(ui.get("main", "/x"), "invalid");
});

test("a quiet peer keeps its lease", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "quiet", { leaseMs: 1000 });
  await p.register("main", "/x", { owner: true, handles: ["call"], onLost: "remove" });
  await p.merge("main", "/x", "1");
  // a main thread that is busy does not stop the heartbeat
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 2500);
  assert.notEqual((await (await hub.peer(t, "ui")).get("main", "/x")).yaml, null);
});

test("a hub that goes away", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  assert.equal(p.error, null);
  hub.stop();
  assert.equal(await p.nextEvent({ signal: AbortSignal.timeout(5000) }), null);
  const lost = (): string | undefined => p.error?.kind;
  assert.equal(lost(), "not_connected");
  await refused(p.merge("main", "/x", "1"), "not_connected");
});

const src = resolve(import.meta.dirname, "../src/index.ts");

// A program that does not close its peer can still end.
for (const [name, end, code] of [
  ["process.exit", "process.exit(0)", 0],
  ["an error that nothing catches", "throw new Error('boom')", 1],
  ["close", "await p.close()", 0],
] as const) {
  test(`a program ends with ${name}`, async (t) => {
    const hub = await Hub.start(t);
    const program = `import { Peer } from ${JSON.stringify(src)};
      const p = await Peer.connect(${JSON.stringify(hub.addr)}, "p");
      ${end};`;
    const result = spawnSync(process.execPath, ["--input-type=module", "-e", program], { timeout: 10_000 });
    assert.equal(result.status, code, String(result.stderr));
  });
}

// The examples of Node and of C work with each other.
test("examples", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "ydbx-node-c-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const node = (name: string) => [process.execPath, resolve(import.meta.dirname, `../examples/${name}.ts`)];
  const c = (name: string) => {
    const out = join(dir, name);
    const root = resolve(import.meta.dirname, "../..");
    const lib = resolve(process.env.YDBX_LIBRARY!, "..");
    const built = spawnSync("cc", ["-std=c11", "-D_DEFAULT_SOURCE", `-I${root}/include`, "-o", out,
      `${root}/examples/${name}.c`, `-L${lib}`, `-Wl,-rpath,${lib}`, "-lydbx"]);
    assert.equal(built.status, 0, String(built.stderr));
    return [out];
  };
  const pairs = [
    [node("provider"), node("consumer")],
    [node("provider"), c("consumer")],
    [c("provider"), node("consumer")],
  ];
  for (const [[provider, ...providerArgs], [consumer, ...consumerArgs]] of pairs) {
    const hub = await Hub.start(t);
    const serving = spawn(provider, [...providerArgs, hub.addr], { stdio: ["ignore", "pipe", "ignore"] });
    t.after(() => serving.kill("SIGKILL"));
    const [line] = await once(createInterface({ input: serving.stdout }), "line");
    assert.equal(line, "ready");
    const result = spawnSync(consumer, [...consumerArgs, hub.addr], { timeout: 20_000 });
    assert.equal(String(result.stdout), "level before: 1\nreply: done\nchange: /demo/level = 5\n", String(result.stderr));
    // a provider whose hub is gone ends with a failure
    const exited = once(serving, "exit");
    hub.stop();
    assert.equal((await exited)[0], 1);
  }
});

test("a program ends while a call waits", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "owner");
  await p.register("main", "/x", { owner: true, handles: ["call"] });
  const program = `import { Peer } from ${JSON.stringify(src)};
    const p = await Peer.connect(${JSON.stringify(hub.addr)}, "caller");
    p.call("main", "/x", "q", { timeoutMs: 2000 }).catch(() => {});
    setTimeout(() => process.exit(0), 300);`;
  const result = spawnSync(process.execPath, ["--input-type=module", "-e", program], { timeout: 10_000 });
  assert.equal(result.status, 0, `${result.signal} ${result.stderr}`);
});

test("a thread of the program with an open peer can be terminated", async (t) => {
  const hub = await Hub.start(t);
  const thread = `const { parentPort } = require("node:worker_threads");
    import(${JSON.stringify(src)}).then(async ({ Peer }) => {
      await Peer.connect(${JSON.stringify(hub.addr)}, "p");
      parentPort.postMessage("open");
    });`;
  const program = `import { Worker } from "node:worker_threads";
    const w = new Worker(${JSON.stringify(thread)}, { eval: true, execArgv: [] });
    w.on("message", async () => { await w.terminate(); console.log("terminated"); });`;
  const result = spawnSync(process.execPath, ["--input-type=module", "-e", program], { timeout: 10_000 });
  assert.equal(result.status, 0, `${result.signal} ${result.stderr}`);
  assert.equal(String(result.stdout), "terminated\n");
});

// The local data of a peer (docs/local-data-design.md).
test("local data", async (t) => {
  const hub = await Hub.start(t);
  const p = await hub.peer(t, "p");
  await p.register("main", "/x", { owner: true, handles: ["call"], local: false });
  await p.merge("main", "/x/if[name=e0]/mtu", "1500");
  await refused(p.read("main", "/x"), "invalid");
  // without `local`, the peer keeps nothing
  const plain = await p.register("main", "/x/**", { subscriber: true, local: false });
  await refused(p.read("main", "/x"), "invalid");
  await p.unregister(plain);
  const sub = await p.register("main", "/x/**", { subscriber: true });
  // the data is there when the edit returns
  await p.merge("main", "/x", "if: [{name: e0, up: true}, {name: e1}]");
  const e0 = await p.read("main", "/x/if[name=e0]");
  assert.match(e0.yaml!, /mtu: 1500/);
  assert.match(e0.yaml!, /up:/);
  assert.deepEqual(e0.stale, []);
  assert.equal((await p.read("main", "/x")).yaml, (await p.get("main", "/x")).yaml);
  assert.equal((await p.read("main", "/x/none")).yaml, null);
  await refused(p.register("main", "y", { subscriber: true }), "invalid");
  // a second registration can have the same data
  const second = await p.register("main", "/x/if", { subscriber: true });
  await p.unregister(second);
  await refused(p.register("nothing", "/y", { subscriber: true }), "remote", "bad_value");
  for (const path of ["/y", "/x/*", "x"]) {
    await refused(p.read("main", path), "invalid");
  }
  await p.unregister(sub);
  await refused(p.read("main", "/x"), "invalid");
});
