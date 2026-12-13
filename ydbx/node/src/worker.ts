// The thread that owns one peer. It waits for the fd of the peer and for the requests of
// the main thread, which wakes it with a pipe. A call of libydbx that waits blocks only
// this thread.
import { parentPort, receiveMessageOnPort, workerData } from "node:worker_threads";

import { array, koffi, load } from "./abi.ts";
import {
  ERROR_KINDS, KINDS, ON_LOST, OPS,
  type Change, type EditOptions, type Event, type Failure, type Options,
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
  if (status === 0) return;
  const e = koffi.decode(c.lastError(), "ydbx_error");
  throw new Refused({
    kind: ERROR_KINDS[status - 1] ?? "failed",
    message: e.message ?? "",
    code: e.code ?? "",
    errorTag: e.error_tag ?? "",
    errorAppTag: e.error_app_tag ?? "",
    errorPath: e.error_path ?? "",
  });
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
    provider: options.provider === false ? 0 : 1,
    consumer: options.consumer === false ? 0 : 1,
    lease_ms: count(options.leaseMs ?? 0),
    connect_timeout_ms: count(options.connectTimeoutMs ?? 0),
    max_frame: count(options.maxFrame ?? 0),
  };
  check(c.connect(text(addr), settings, out));
  return out[0];
}

function events(peer: unknown): Event[] {
  return result(
    (out) => c.poll(peer, 0, out),
    "ydbx_events",
    c.eventsFree,
    (found) =>
      array(found.items, "ydbx_event", found.count).map((e) => ({
        kind: KINDS[e.kind],
        sub: Number(e.sub),
        id: Number(e.id),
        timeoutMs: Number(e.timeout_ms),
        from: e.from ?? "",
        datastore: e.datastore ?? "",
        path: e.path ?? "",
        yaml: e.yaml,
        code: e.code ?? "",
        message: e.message ?? "",
      })),
  );
}

function operations(peer: unknown): Record<string, (...args: any[]) => unknown> {
  // the functions that take only strings
  const plain = (run: (...args: any[]) => number) => (...args: string[]) => check(run(peer, ...args.map(text)));
  return {
    unclaim: plain(c.unclaim),
    lock: plain(c.lock),
    unlock: plain(c.unlock),
    commit: plain(c.commit),
    discard: plain(c.discard),
    validate: plain(c.validate),
    delete: plain(c.delete),
    remove: plain(c.remove),
    sendEvent: plain(c.eventSend),
    claim: (datastore, path, priority: number, onLost: string) => {
      if (!Number.isSafeInteger(priority)) throw invalid("the priority must be an integer");
      check(c.claim(peer, text(datastore), text(path), priority, position(ON_LOST, onLost)));
    },
    edit: (datastore, changes: Change[], options: EditOptions) => {
      const list = changes.map((change) => ({
        op: position(OPS, change.op),
        path: text(change.path),
        yaml: optional(change.yaml),
      }));
      check(c.edit(peer, text(datastore), list, list.length, optional(options.ifVersion), options.ignoreNotOwner ? 1 : 0));
    },
    get: (datastore, path) =>
      result(
        (out) => c.get(peer, text(datastore), text(path), out),
        "ydbx_content",
        c.contentFree,
        (found) => ({
          yaml: found.yaml,
          stale: array(found.stale, "str", found.stale_count),
          version: found.version ?? "",
        }),
      ),
    datastores: () =>
      result(
        (out) => c.getDatastores(peer, out),
        "ydbx_datastores",
        c.datastoresFree,
        (found) =>
          array(found.items, "ydbx_datastore", found.count).map((d) => ({
            name: d.name,
            writePermission: d.write_permission,
            schema: d.schema,
            content: d.content,
            configFrom: d.config_from,
            messageDefaults: d.message_defaults,
            commitTo: d.commit_to,
          })),
      ),
    peers: (name) =>
      result(
        (out) => c.listPeers(peer, optional(name), out),
        "ydbx_peers",
        c.peersFree,
        (found) =>
          array(found.items, "ydbx_peer_summary", found.count).map((p) => ({
            id: p.id,
            name: p.name,
            roles: array(p.roles, "str", p.role_count),
            transport: p.transport,
            info: Object.fromEntries(array(p.info, "ydbx_pair", p.info_count).map((i) => [i.name, i.value])),
          })),
      ),
    subscribe: (datastore, pattern, initial: boolean) => {
      const sub = [0];
      check(c.subscribe(peer, text(datastore), text(pattern), initial ? 1 : 0, sub));
      return Number(sub[0]);
    },
    unsubscribe: (sub) => check(c.unsubscribe(peer, count(sub))),
    call: (datastore, path, yaml, timeoutMs) => {
      const out = [null];
      check(c.call(peer, text(datastore), text(path), optional(yaml), count(timeoutMs), out));
      if (!out[0]) return null;
      try {
        return koffi.decode.string(out[0]);
      } finally {
        c.stringFree(out[0]);
      }
    },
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
  const run = operations(peer);
  const { pipe } = workerData as { pipe: Pipe };
  let fd: number = c.fd(peer);
  // send what arrived to the main thread
  const receive = () => {
    if (fd < 0) return;
    try {
      const list = events(peer);
      if (list.length > 0) port.postMessage({ type: "events", events: list });
    } catch (error) {
      fd = -1; // the connection is lost
      port.postMessage({ type: "lost", failure: failure(error) });
    }
  };
  port.postMessage({
    type: "connected",
    id: c.id(peer),
    hubId: c.hubId(peer),
    leaseMs: Number(c.leaseMs(peer)),
  });
  for (;;) {
    for (let found; (found = receiveMessageOnPort(port)); ) {
      const { op, args } = found.message as { op: string; args: unknown[] };
      if (op === "close") {
        c.close(peer);
        port.postMessage({ type: "result" });
        return;
      }
      try {
        port.postMessage({ type: "result", value: run[op](...args) });
      } catch (error) {
        port.postMessage({ type: "error", failure: failure(error) });
      }
      receive();
    }
    // this also sends the heartbeat that keeps the lease
    receive();
    wait(pipe, fd, WAIT_MS);
  }
}

try {
  serve(connect());
} catch (error) {
  port.postMessage({ type: "failed", failure: failure(error) });
}
