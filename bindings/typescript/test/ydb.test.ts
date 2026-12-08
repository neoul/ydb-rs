// Run: YDB_LIBRARY=.../libydb.so node --test test/ydb.test.ts
import { test } from "node:test";
import assert from "node:assert/strict";
import { Ydb, YdbError, WALK_VALUE_ONLY, version, type Change } from "../src/index.ts";

test("read and write", () => {
  const db = new Ydb("ts-test");
  assert.match(version(), /^\d+\.\d+/);
  db.write("system:\n  hostname: box\n  fan:\n    - {admin: true, speed: 100}\n");
  assert.equal(db.get("/system/fan/0/speed"), "100");
  db.set(".system.fan[+]", { admin: false, speed: 50 });
  assert.equal(db.get(".system.fan[1].admin"), "false");
  assert.equal(db.set(".system.fan[].speed", 70), 2);
  assert.deepEqual(db.toObject(".system.fan"), [
    { admin: "true", speed: "70" },
    { admin: "false", speed: "70" },
  ]);
  assert.equal(db.writePath('.system.mode = "auto"'), 1);
  assert.ok(db.exists(".system.mode"));
  assert.equal(db.remove(".system.mode"), 1);
  assert.equal(db.get(".nope"), undefined);
  assert.deepEqual(db.query('.system.fan[] | select(.admin == "false") | .speed'), [
    { path: ".system.fan[1].speed", value: "70" },
  ]);
  assert.ok(db.walk("/", WALK_VALUE_ONLY).some(([p]) => p === ".system.hostname"));
  assert.match(db.dump() ?? "", /hostname: box/);
  assert.throws(() => db.set(".a[", "x"), (e: unknown) => e instanceof YdbError && e.code === 3);
  db.close();
  assert.throws(() => db.get("/"), YdbError);
});

test("hooks", () => {
  const db = new Ydb("ts-hooks");
  const seen: Change[] = [];
  const id = db.onWrite(".cfg", (ch) => seen.push(ch));
  db.write("cfg:\n  level: 1\n");
  db.set(".cfg.level", 2);
  assert.deepEqual(
    seen.map((s) => `${s.op} ${s.path} ${s.newValue}`),
    ["c .cfg null", "c .cfg.level 1", "r .cfg.level 2"],
  );
  db.removeHook(id);
  let n = 0;
  db.onRead("/stats", () => `rx: ${++n}\n`);
  assert.equal(db.get("/stats/rx"), "1");
  assert.equal(db.get(".stats.rx"), "2");
  db.close();
});

test("pub/sub in one process", () => {
  const addr = `uss://ydb-ts-test-${process.pid}`;
  const pub = new Ydb("ts-pub");
  const sub = new Ydb("ts-sub");
  pub.write("cfg:\n  level: 1\n");
  pub.connect(addr, "pub");
  sub.connect(addr, "sub:w");
  for (let i = 0; i < 200 && sub.get(".cfg.level") === undefined; i++) {
    pub.serve(5);
    sub.serve(5);
  }
  assert.equal(sub.get(".cfg.level"), "1");
  sub.set(".cfg.fromSub", "yes");
  for (let i = 0; i < 200 && pub.get(".cfg.fromSub") === undefined; i++) {
    sub.serve(5);
    pub.serve(5);
  }
  assert.equal(pub.get(".cfg.fromSub"), "yes");
  assert.ok(sub.connected);
  sub.close();
  pub.close();
});

test("YANG keyed list", () => {
  const db = new Ydb("ts-yang");
  db.defineList(".routing.route", ["prefix", "next-hop"]);
  db.set('.routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.1].metric', 10);
  db.write("routing:\n  route:\n    - {prefix: 10.0.0.0/8, next-hop: 192.0.2.1, metric: 20}\n");
  assert.equal(db.get("/routing/route[prefix=10.0.0.0/8][next-hop=192.0.2.1]/metric"), "20");
  assert.deepEqual(db.query(".routing.route[]").map((m) => m.path), [
    ".routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.1]",
  ]);
  assert.throws(() => db.remove(".routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.1].prefix"), (e: unknown) => e instanceof YdbError && e.code === 13);
  db.close();
});

test("YANG modules", () => {
  const dir = new URL("../../../ydb/tests/yang/", import.meta.url).pathname;
  const db = new Ydb("ts-schema");
  db.addYangPath(dir);
  db.loadYang(dir + "ietf-ip@2018-02-22.yang");
  db.loadYang(dir + "iana-if-type@2026-10-23.yang");
  db.write("interfaces:\n  interface:\n    - {name: eth0, type: iana-if-type:ethernetCsmacd}\n");
  assert.equal(db.get("/interfaces/interface[name=eth0]/enabled"), "true");
  assert.throws(() => db.set(".interfaces.interface[name=eth0].type", "nope"), (e: unknown) => e instanceof YdbError && e.code === 13);
  assert.deepEqual(db.validate(), []);
  assert.match(db.schemaTree() ?? "", /interface\* \[name\]/);
  db.close();
});
