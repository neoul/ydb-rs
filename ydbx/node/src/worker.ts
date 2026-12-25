// The thread that owns one peer. It waits for the fd of the peer and for the requests of
// the main thread, which wakes it with a pipe. A call of libydbx that waits blocks only
// this thread.
import { parentPort, receiveMessageOnPort, workerData } from "node:worker_threads";

import { array, koffi, load } from "./abi.ts";
import {
  DELTA_OPS, ERROR_KINDS, HANDLES, KINDS, ON_LOST, OPS, OWNER_STATES, REQUESTS,
  type Change, type EditOptions, type Event, type Failure, type Options, type Registration,
} from "./types.ts";
import { wait, type Pipe } from "./wake.ts";

const port = parentPort!;

// The longest wait in poll(2). Node can end the thread only between two waits.
const WAIT_MS = 200;

class Refused {
  failure: Failure;
  constructor(failure: Failure) {
    this.failure = failure;
  }
}

function invalid(message: string): Refused {
  return new Refused({ kind: "invalid", message, code: "", errorTag: "", errorAppTag: "", errorPath: "" });
}

// A string for C. A zero byte would cut it.
function text(value: unknown): string {
  if (typeof value !== "string") throw invalid("an argument that must be a string is not one");
  if (value.includes("\0")) throw invalid("a string for the library cannot hold a zero byte");
  return value;
}

const optional = (value: unknown) => (value === null || value === undefined ? null : text(value));

function count(value: unknown): number {
  if (!Number.isSafeInteger(value) || (value as number) < 0) throw invalid("a number must be 0 or more");
  return value as number;
}

function position(list: readonly string[], value: string): number {
  const found = list.indexOf(value);
  if (found < 0) throw invalid(`"${value}" is not one of ${list.join(", ")}`);
  return found;
}

const c = load();

// The error detail is of this thread.
function check(status: number): void {
  if (status !== 0) throw new Refused(failureOf(status, koffi.decode(c.lastError(), "ydbx_error")));
}

function failureOf(status: number, e: any): Failure {
  return {
    kind: ERROR_KINDS[status - 1] ?? "failed",
    message: e.message ?? "",
    code: e.code ?? "",
    errorTag: e.error_tag ?? "",
    errorAppTag: e.error_app_tag ?? "",
    errorPath: e.error_path ?? "",
  };
}

// Call `run` with an out pointer, decode the result and free it.
function result<T>(run: (out: any[]) => number, type: string, free: (p: unknown) => void, map: (value: any) => T): T {
  const out = [null];
  check(run(out));
  try {
    return map(koffi.decode(out[0], type));
  } finally {
    free(out[0]);
  }
}

function connect(): unknown {
  const { addr, name, options } = workerData as { addr: string; name: string; options: Options };
  const out = [null];
  const settings = {
    name: text(name),
    lease_ms: count(options.leaseMs ?? 0),
    connect_timeout_ms: count(options.connectTimeoutMs ?? 0),
    max_frame: count(options.maxFrame ?? 0),
    reconnect: options.reconnect ? 1 : 0,
    send_queue: count(options.sendQueue ?? 0),
  };
  check(c.connect(text(addr), settings, out));
  return out[0];
}

// The arguments of a request, as the members of ydbx_request that are not 0.
function fields(op: string, args: any[]): Record<string, unknown> {
  const [datastore, path] = args;
  switch (op) {
    case "register": {
      const r = (args[2] ?? {}) as Registration;
      const priority = r.priority ?? 0;
      if (!Number.isSafeInteger(priority)) throw invalid("the priority must be an integer");
      let handles = 0;
      for (const handle of r.handles ?? []) {
        if (!Object.hasOwn(HANDLES, handle)) throw invalid(`"${handle}" is not a handle`);
        handles |= HANDLES[handle];
      }
      const onLost = r.onLost ?? "stale";
      position(ON_LOST, onLost);
      if (r.morePaths !== undefined && !Array.isArray(r.morePaths)) {
        throw invalid("morePaths must be a list of paths");
      }
      const morePaths = (r.morePaths ?? []).map(text);
      return {
        datastore: text(datastore),
        path: text(path),
        registration: {
          roles: (r.subscriber ? 1 : 0) | (r.owner ? 2 : 0),
          handles,
          priority,
          on_lost: onLost,
          flags: (r.local === false ? 2 : 0) | (r.initial === false ? 4 : 0),
          refresh_ms: count(r.refreshMs ?? 0),
          more_paths: morePaths.length > 0 ? morePaths : null,
          more_path_count: morePaths.length,
          group: r.group === undefined ? null : text(r.group),
        },
      };
    }
    case "commit":
      return { datastore: text(datastore), timeout_ms: count(args[1] ?? 0) };
    case "lock":
    case "unlock":
    case "discard":
    case "validate":
      return { datastore: text(datastore) };
    case "unregister":
      return { reg: count(args[0]) };
    case "get":
      return { datastore: text(datastore), path: text(path), timeout_ms: count(args[2] ?? 0) };
    case "edit": {
      const [, changes, options] = args as [string, Change[], EditOptions];
      const list = changes.map((change) => ({
        op: position(OPS, change.op),
        path: text(change.path),
        yaml: optional(change.yaml),
      }));
      return {
        datastore: text(datastore),
        changes: list.length > 0 ? list : null,
        change_count: list.length,
        if_version: optional(options.ifVersion),
        flags: options.ignoreNotOwner ? 1 : 0,
        timeout_ms: count(options.timeoutMs ?? 0),
      };
    }
    case "sendEvent":
      return { datastore: text(datastore), path: text(path), yaml: text(args[2]) };
    case "call":
      return { datastore: text(datastore), path: text(path), yaml: optional(args[2]), timeout_ms: count(args[3]) };
    default: // listPeers
      return { name: optional(args[0]) };
  }
}

function request(op: string, args: unknown[]): Record<string, unknown> {
  // delete and remove are edits of one change
  if (op === "delete" || op === "remove") {
    return request("edit", [args[0], [{ op, path: args[1] }], {}]);
  }
  return {
    kind: REQUESTS.indexOf(op),
    datastore: null,
    path: null,
    yaml: null,
    name: null,
    registration: null,
    changes: null,
    change_count: 0,
    if_version: null,
    flags: 0,
    reg: 0,
    timeout_ms: 0,
    callback: null,
    arg: null,
    ...fields(op, args),
  };
}

function contentOf(found: any) {
  return {
    yaml: found.yaml,
    stale: array(found.stale, "str", found.stale_count),
    version: found.version ?? "",
    unrefreshed: array(found.unrefreshed, "str", found.unrefreshed_count),
  };
}

function content(pointer: unknown) {
  return contentOf(koffi.decode(pointer, "ydbx_content"));
}

function peers(pointer: unknown) {
  const found = koffi.decode(pointer, "ydbx_peers");
  return array(found.items, "ydbx_peer_summary", found.count).map((p) => ({
    id: p.id,
    name: p.name,
    transport: p.transport,
    info: Object.fromEntries(array(p.info, "ydbx_pair", p.info_count).map((i) => [i.name, i.value])),
    registrations: array(p.registrations, "ydbx_registration_summary", p.registration_count).map((r) => ({
      reg: Number(r.reg),
      datastore: r.datastore,
      paths: array(r.paths, "str", r.path_count),
      subscriber: (r.roles & 1) !== 0,
      owner: (r.roles & 2) !== 0,
      handles: Object.entries(HANDLES).filter(([, bit]) => (r.handles & bit) !== 0).map(([name]) => name),
      priority: Number(r.priority),
      refreshMs: Number(r.refresh_ms),
    })),
  }));
}

// A request that waits for its reply. `seq` is the number of the main thread.
interface Sent {
  seq: number;
  op: string;
  // A registration with local data: the result waits for the first content.
  local?: boolean;
}

// The registrations with local data that wait for `synced`: the number of the main thread
// by the number of the registration.
const syncing = new Map<number, number>();

function answer(sent: Sent, id: number, reply: any): void {
  const { seq, op } = sent;
  if (reply.status !== 0) {
    port.postMessage({ type: "error", seq, failure: failureOf(reply.status, koffi.decode(reply.error, "ydbx_error")) });
    return;
  }
  let value: unknown;
  if (op === "get") value = content(reply.content);
  else if (op === "call") value = reply.yaml;
  else if (op === "listPeers") value = peers(reply.peers);
  else if (op === "register") value = id;
  if (sent.local) {
    syncing.set(id, seq);
    return;
  }
  port.postMessage({ type: "result", seq, value });
}

// What arrived: the replies go to their requests, the rest are events.
function receive(peer: unknown, sent: Map<number, Sent>): Event[] {
  return result(
    (out) => c.poll(peer, 0, out),
    "ydbx_events",
    c.eventsFree,
    (found) => {
      const list: Event[] = [];
      for (const e of array(found.items, "ydbx_event", found.count)) {
        const id = Number(e.id);
        const kind = KINDS[e.kind];
        if (kind === null || kind === undefined) {
          const waiting = sent.get(id);
          if (waiting) {
            sent.delete(id);
            answer(waiting, id, koffi.decode(e.reply, "ydbx_reply"));
          }
          continue;
        }
        list.push({
          kind,
          reg: Number(e.reg),
          id,
          timeoutMs: Number(e.timeout_ms),
          from: e.from ?? "",
          datastore: e.datastore ?? "",
          path: e.path ?? "",
          yaml: e.yaml,
          code: e.code ?? "",
          message: e.message ?? "",
          state: OWNER_STATES[e.state] ?? null,
          more: e.more !== 0,
          changes: array(e.deltas, "ydbx_delta", e.delta_count).map((d) => ({
            op: DELTA_OPS[d.op]!,
            path: d.path ?? "",
            old: d.old_yaml,
            new: d.new_yaml,
          })),
          back: e.back !== 0,
          failures: array(e.failures, "ydbx_restore_failure", e.failure_count).map((f) => ({
            reg: Number(f.reg),
            datastore: f.datastore ?? "",
            path: f.path ?? "",
            code: f.code ?? "",
            message: f.message ?? "",
          })),
          warnings: array(e.warnings, "str", e.warning_count),
          initial: e.initial !== 0,
          paths: array(e.paths, "str", e.path_count),
        });
      }
      return list;
    },
  );
}

// The functions that answer at once.
function operations(peer: unknown): Record<string, (...args: any[]) => unknown> {
  return {
    datastores: () =>
      result(
        (out) => c.getDatastores(peer, out),
        "ydbx_datastores",
        c.datastoresFree,
        (found) =>
          array(found.items, "ydbx_datastore", found.count).map((d) => ({
            name: d.name,
            schema: d.schema,
            content: d.content,
            configFrom: d.config_from,
            messageDefaults: d.message_defaults,
            commitTo: d.commit_to,
          })),
      ),
    read: (datastore, path) =>
      result((out) => c.read(peer, text(datastore), text(path), out), "ydbx_content", c.contentFree, contentOf),
    trees: (from, id) =>
      result(
        (out) => c.changeTrees(peer, text(from), count(id), out),
        "ydbx_trees",
        c.treesFree,
        (found) => ({ old: found.old_yaml, new: found.new_yaml }),
      ),
    respond: (from, id, yaml) => check(c.respond(peer, text(from), count(id), optional(yaml))),
    respondError: (from, id, code, message) =>
      check(c.respondError(peer, text(from), count(id), text(code), text(message))),
  };
}

function failure(error: unknown): Failure {
  if (error instanceof Refused) return error.failure;
  return { ...invalid(String(error)).failure, kind: "failed" };
}

// This function returns only after `close`. It does not use the event loop of the thread.
function serve(peer: unknown): void {
  const direct = operations(peer);
  const sent = new Map<number, Sent>(); // by the id of the request
  const { pipe } = workerData as { pipe: Pipe };
  let fd: number = c.fd(peer);
  let closing: number | null = null;
  const ids = () => ({ id: c.id(peer), hubId: c.hubId(peer), leaseMs: Number(c.leaseMs(peer)) });
  // send what arrived to the main thread
  const pass = () => {
    if (fd < 0) return;
    try {
      const list = receive(peer, sent);
      // the peer connected again: the hub gave it a new id
      if (list.some((e) => e.kind === "connected" || e.kind === "restore_failed")) port.postMessage({ type: "ids", ...ids() });
      if (list.length > 0) port.postMessage({ type: "events", events: list });
      // The local data of a registration is complete, so its result goes after the events.
      // A lost connection ends the wait: the first content comes after the next connection.
      for (const e of list) {
        const regs = e.kind === "lost" ? [...syncing.keys()] : e.kind === "synced" ? [e.reg] : [];
        for (const reg of regs) {
          const seq = syncing.get(reg);
          if (seq === undefined) continue;
          syncing.delete(reg);
          port.postMessage({ type: "result", seq, value: reg });
        }
      }
    } catch (error) {
      fd = -1; // the connection is lost
      const lost = failure(error);
      for (const { seq } of sent.values()) port.postMessage({ type: "error", seq, failure: lost });
      sent.clear();
      for (const [reg, seq] of syncing) port.postMessage({ type: "result", seq, value: reg });
      syncing.clear();
      port.postMessage({ type: "lost", failure: lost });
    }
  };
  const handle = ({ seq, op, args }: { seq: number; op: string; args: unknown[] }) => {
    if (op === "close") closing = seq;
    else if (op === "cancel") {
      for (const [id, waiting] of sent) {
        if (waiting.seq !== args[0]) continue;
        sent.delete(id);
        c.cancel(peer, id);
      }
    } else if (op in direct) {
      port.postMessage({ type: "result", seq, value: direct[op](...args) });
    } else {
      const id = [0];
      check(c.start(peer, request(op, args), id));
      const r = op === "register" ? ((args[2] ?? {}) as Registration) : null;
      const local = Boolean(r && r.local !== false && r.subscriber && r.initial !== false);
      sent.set(Number(id[0]), { seq, op, local });
    }
  };
  port.postMessage({ type: "connected", ...ids() });
  for (;;) {
    for (let found; (found = receiveMessageOnPort(port)); ) {
      const message = found.message as { seq: number; op: string; args: unknown[] };
      try {
        handle(message);
      } catch (error) {
        port.postMessage({ type: "error", seq: message.seq, failure: failure(error) });
      }
      pass();
    }
    // this also sends the heartbeat that keeps the lease
    pass();
    // close when the requests that were sent have their replies
    if (closing !== null && sent.size === 0) {
      c.close(peer);
      port.postMessage({ type: "result", seq: closing });
      return;
    }
    wait(pipe, fd, WAIT_MS);
  }
}

try {
  serve(connect());
} catch (error) {
  port.postMessage({ type: "failed", failure: failure(error) });
}
