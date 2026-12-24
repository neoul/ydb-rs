// A peer of the ydb hub for Node, with koffi on libydbx (docs/ffi-design.md).
//
// Set YDBX_LIBRARY to the file of libydbx, or put it in the search path of the system.
// Data is YAML text. A failure is a YdbxError.
//
// Each peer has a worker thread that owns it, so no function blocks the event loop. The
// worker sends the requests of a peer in order and does not wait for one reply before the
// next request. An open peer keeps the process alive: close it.
import { once } from "node:events";
import { Worker } from "node:worker_threads";

import type {
  Change, Content, Datastore, EditOptions, ErrorKind, Event, Failure, Options, PeerSummary,
  Registration, Trees,
} from "./types.ts";
import { closePipe, openPipe, wake, type Pipe } from "./wake.ts";

export type * from "./types.ts";

export class YdbxError extends Error {
  kind: ErrorKind;
  code: string;
  errorTag: string;
  errorAppTag: string;
  errorPath: string;

  constructor(failure: Failure) {
    super(failure.code ? `${failure.message} (${failure.code})` : failure.message);
    this.name = "YdbxError";
    this.kind = failure.kind;
    this.code = failure.code;
    this.errorTag = failure.errorTag;
    this.errorAppTag = failure.errorAppTag;
    this.errorPath = failure.errorPath;
  }
}

function refuse(kind: ErrorKind, message: string): YdbxError {
  return new YdbxError({ kind, message, code: "", errorTag: "", errorAppTag: "", errorPath: "" });
}

interface Job {
  resolve: (value: any) => void;
  reject: (error: unknown) => void;
}

interface Waiter {
  resolve: (event: Event | null) => void;
}

// The kinds of event that have an answer.
const ANSWERED: readonly Event["kind"][] = ["call", "refresh", "check", "apply", "load"];
const NOT_ANSWERED = "the event is not a call, a refresh, a check, an apply or a load";

export class Peer {
  id = "";
  hubId = "";
  leaseMs = 0;
  // why the connection is lost, or null
  error: YdbxError | null = null;

  #worker: Worker;
  #pipe: Pipe;
  #jobs = new Map<number, Job>(); // the requests that have no reply yet
  #seq = 0;
  #inbox: Event[] = [];
  #waiters: Waiter[] = [];
  #closing: Promise<void> | null = null;
  #dead = false;
  #connected = true;

  // True if the peer has a connection and its state is there. With the option
  // `reconnect` it is false between the events "lost" and "connected".
  get connected(): boolean {
    return this.#connected && !this.#dead && this.#closing === null;
  }

  private constructor(worker: Worker, pipe: Pipe) {
    this.#worker = worker;
    this.#pipe = pipe;
  }

  static async connect(addr: string, name: string, options: Options = {}): Promise<Peer> {
    const pipe = openPipe();
    const worker = new Worker(new URL("./worker.ts", import.meta.url), {
      workerData: { addr, name, options, pipe },
      // the flags of the program are not for the worker: `--input-type` stops its start
      execArgv: [],
    });
    // an error of the worker itself, for example no libydbx, rejects here
    let first: any;
    try {
      [first] = await once(worker, "message");
      if (first.type === "failed") {
        await once(worker, "exit");
        throw new YdbxError(first.failure);
      }
    } catch (error) {
      closePipe(pipe);
      throw error;
    }
    const peer = new Peer(worker, pipe);
    peer.id = first.id;
    peer.hubId = first.hubId;
    peer.leaseMs = first.leaseMs;
    worker.on("message", (message) => peer.#receive(message));
    worker.on("error", (error) => peer.#die(error));
    worker.on("exit", () => peer.#die(refuse("failed", "the thread of the peer ended")));
    return peer;
  }

  #receive(message: any): void {
    if (message.type === "events") {
      for (const event of message.events as Event[]) {
        if (event.kind === "lost") this.#connected = false;
        // the connection works after a restore with a failure too
        else if (event.kind === "connected" || event.kind === "restore_failed") this.#connected = true;
        const waiter = this.#waiters.shift();
        if (waiter) waiter.resolve(event);
        else this.#inbox.push(event);
      }
    } else if (message.type === "ids") {
      this.id = message.id;
      this.hubId = message.hubId;
      this.leaseMs = message.leaseMs;
    } else if (message.type === "lost") {
      this.#connected = false;
      this.error = new YdbxError(message.failure);
      this.#end();
    } else {
      const job = this.#jobs.get(message.seq);
      this.#jobs.delete(message.seq);
      if (message.type === "error") job?.reject(new YdbxError(message.failure));
      else job?.resolve(message.value);
    }
  }

  #die(error: unknown): void {
    if (this.#dead) return;
    this.#dead = true;
    for (const job of this.#jobs.values()) job.reject(error);
    this.#jobs.clear();
    this.#end();
    closePipe(this.#pipe);
  }

  // No more events come.
  #end(): void {
    for (const waiter of this.#waiters.splice(0)) waiter.resolve(null);
  }

  #post(seq: number, op: string, args: unknown[]): void {
    this.#worker.postMessage({ seq, op, args });
    wake(this.#pipe);
  }

  // Send a request to the worker. A signal ends it.
  #send(op: string, args: unknown[], signal?: AbortSignal): Promise<any> {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) return reject(signal.reason);
      const seq = ++this.#seq;
      const abort = () => {
        this.#jobs.delete(seq);
        this.#post(++this.#seq, "cancel", [seq]);
        reject(signal!.reason);
      };
      const done = () => signal?.removeEventListener("abort", abort);
      signal?.addEventListener("abort", abort, { once: true });
      this.#jobs.set(seq, {
        resolve: (value) => (done(), resolve(value)),
        reject: (error) => (done(), reject(error)),
      });
      this.#post(seq, op, args);
    });
  }

  #do(op: string, args: unknown[], signal?: AbortSignal): Promise<any> {
    if (this.#closing || this.#dead) return Promise.reject(refuse("invalid", "the peer is closed"));
    return this.#send(op, args, signal);
  }

  // Wait for the replies of the requests that were sent, then close the connection. A second call does nothing.
  close(): Promise<void> {
    if (!this.#closing) {
      const exited = this.#dead ? Promise.resolve([]) : once(this.#worker, "exit");
      this.#closing = this.#dead ? Promise.resolve() : this.#send("close", []).then(() => exited).then(() => {});
      this.#inbox = [];
      this.#end();
    }
    return this.#closing;
  }

  // The next event, or null when the peer is closed or the connection is lost.
  nextEvent(options: { signal?: AbortSignal } = {}): Promise<Event | null> {
    const { signal } = options;
    return new Promise((resolve, reject) => {
      if (signal?.aborted) return reject(signal.reason);
      const event = this.#inbox.shift();
      if (event) return resolve(event);
      if (this.#closing || this.#dead || this.error) return resolve(null);
      const abort = () => {
        this.#waiters.splice(this.#waiters.indexOf(waiter), 1);
        reject(signal!.reason);
      };
      const waiter: Waiter = {
        resolve: (found) => {
          signal?.removeEventListener("abort", abort);
          resolve(found);
        },
      };
      signal?.addEventListener("abort", abort, { once: true });
      this.#waiters.push(waiter);
    });
  }

  // What arrives without a call, in order. Events that are not read stay in memory.
  async *events(): AsyncGenerator<Event, void, void> {
    for (let event; (event = await this.nextEvent()); ) yield event;
  }

  // Say what the peer does at `path` (docs/register-design.md). The number that comes back
  // tags the events of the registration, and unregister() takes it. With `owner`, the peer
  // writes the data at `path` and below it. With `subscriber`, the peer gets what changes
  // at `path`, which can be a pattern. The data that the peer keeps is complete when the
  // promise resolves.
  register(datastore: string, path: string, registration: Registration): Promise<number> {
    return this.#do("register", [datastore, path, registration]);
  }
  // End a registration. What happens to the data of an owner is its `onLost`.
  unregister(reg: number): Promise<void> {
    return this.#do("unregister", [reg]);
  }
  lock(datastore: string): Promise<void> {
    return this.#do("lock", [datastore]);
  }
  unlock(datastore: string): Promise<void> {
    return this.#do("unlock", [datastore]);
  }
  // With `timeoutMs` (1 or more), the owners have that time to examine and to apply the
  // change (docs/transaction-design.md). Without it, they have the time of the hub.
  commit(candidate: string, options: { timeoutMs?: number } = {}): Promise<void> {
    const { timeoutMs } = options;
    if (timeoutMs !== undefined && !(timeoutMs >= 1)) {
      return Promise.reject(refuse("invalid", "timeoutMs must be 1 or more"));
    }
    return this.#do("commit", [candidate, timeoutMs ?? 0]);
  }
  discard(candidate: string): Promise<void> {
    return this.#do("discard", [candidate]);
  }
  validate(datastore: string): Promise<void> {
    return this.#do("validate", [datastore]);
  }

  merge(datastore: string, path: string, yaml: string, options: EditOptions = {}): Promise<void> {
    return this.edit(datastore, [{ op: "merge", path, yaml }], options);
  }
  delete(datastore: string, path: string): Promise<void> {
    return this.#do("delete", [datastore, path]);
  }
  remove(datastore: string, path: string): Promise<void> {
    return this.#do("remove", [datastore, path]);
  }
  // All changes apply, or none.
  edit(datastore: string, changes: Change[], options: EditOptions = {}): Promise<void> {
    const { timeoutMs } = options;
    if (timeoutMs !== undefined && !(timeoutMs >= 1)) {
      return Promise.reject(refuse("invalid", "timeoutMs must be 1 or more"));
    }
    return this.#do("edit", [datastore, changes, options]);
  }

  // The hub waits up to `timeoutMs` (1 or more, default 5000) for fresh data from the
  // owners. `unrefreshed` of the content names the paths without it.
  get(datastore: string, path: string, options: { timeoutMs?: number } = {}): Promise<Content> {
    const { timeoutMs } = options;
    if (timeoutMs !== undefined && !(timeoutMs >= 1)) {
      return Promise.reject(refuse("invalid", "timeoutMs must be 1 or more"));
    }
    return this.#do("get", [datastore, path, timeoutMs ?? 0]);
  }
  datastores(): Promise<Datastore[]> {
    return this.#do("datastores", []);
  }
  listPeers(name?: string): Promise<PeerSummary[]> {
    return this.#do("listPeers", [name]);
  }

  sendEvent(datastore: string, path: string, yaml: string): Promise<void> {
    return this.#do("sendEvent", [datastore, path, yaml]);
  }
  // The data that the peer keeps at `path`. No message goes to the hub.
  // It is refused as `invalid` if no local registration has the path.
  read(datastore: string, path: string): Promise<Content> {
    return this.#do("read", [datastore, path]);
  }

  // Ask the owner of `path`. The reply is YAML text, or null. A signal ends the call:
  // the peer cancels it, and the hub tells the owner.
  call(
    datastore: string,
    path: string,
    yaml: string | null = null,
    options: { timeoutMs?: number; signal?: AbortSignal } = {},
  ): Promise<string | null> {
    return this.#do("call", [datastore, path, yaml, options.timeoutMs ?? 5000], options.signal);
  }
  // The data of the paths of the registration before and after the change of `event`,
  // which is of the kind "check" or "apply": each is one tree from the root with all the
  // nodes of the paths, also those that stay. The peer makes them from the data that the
  // registration keeps. It is refused as `invalid` if the registration keeps no data
  // (`local: false`), or if the event has its answer.
  trees(event: Event): Promise<Trees> {
    if (event.kind !== "check" && event.kind !== "apply") {
      return Promise.reject(refuse("invalid", "the event is not a check or an apply"));
    }
    return this.#do("trees", [event.from, event.id]);
  }
  // Answer an event of the kind "call", "refresh", "check", "apply" or "load".
  respond(call: Event, yaml: string | null = null): Promise<void> {
    if (!ANSWERED.includes(call.kind)) {
      return Promise.reject(refuse("invalid", NOT_ANSWERED));
    }
    return this.#do("respond", [call.from, call.id, yaml]);
  }
  respondError(call: Event, code: string, message: string): Promise<void> {
    if (!ANSWERED.includes(call.kind)) {
      return Promise.reject(refuse("invalid", NOT_ANSWERED));
    }
    return this.#do("respondError", [call.from, call.id, code, message]);
  }
}

