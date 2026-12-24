// A real `yhub` for each test.
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import type { TestContext } from "node:test";

import { Peer, type Event, type Options, type Registration } from "../src/index.ts";

const MODULE = `module s { namespace "urn:s"; prefix s;
  container sys { leaf host { type string; } leaf note { type string; } } }
`;

let hubs = 0;

export class Hub {
  addr = `unix-abstract://ydbx-node-${process.pid}-${++hubs}`;
  #child!: ChildProcess;
  #dir = mkdtempSync(join(tmpdir(), "ydbx-node-"));

  private constructor() {
    this.#spawn();
  }

  #spawn(shared = true): void {
    const module = join(this.#dir, "s.yang");
    writeFileSync(module, MODULE);
    const config = "schema=s,content=config";
    this.#child = spawn(
      process.env.YHUB!,
      ["-l", this.addr, "--schema", `s=${module}`, "-D", "main", ...(shared ? ["-D", "shared"] : []),
        "-D", `running:${config}`, "-D", `candidate:${config},commit_to=running`],
      { stdio: "ignore" },
    );
  }

  // The hub and every peer of it end with the test.
  static async start(t: TestContext): Promise<Hub> {
    const hub = new Hub();
    t.after(() => hub.stop());
    await hub.#ready();
    return hub;
  }

  async #ready(): Promise<void> {
    for (let i = 0; ; i++) {
      try {
        await (await Peer.connect(this.addr, "probe")).close();
        return;
      } catch (error) {
        if (i > 500) throw error;
        await sleep(10);
      }
    }
  }

  // End the hub. `again` starts a new one at the same address.
  kill(): void {
    this.#child.kill("SIGKILL");
  }

  // Start the hub again at its address. It has no data.
  // Without `shared`, the new hub has no datastore `shared`.
  async again(shared = true): Promise<void> {
    this.#spawn(shared);
    await this.#ready();
  }

  async peer(t: TestContext, name: string, options?: Options): Promise<Peer> {
    const peer = await Peer.connect(this.addr, name, options);
    t.after(() => peer.close());
    return peer;
  }

  stop(): void {
    this.#child.kill("SIGKILL");
    rmSync(this.#dir, { recursive: true, force: true });
  }
}

// The next event of `kind`. Others are dropped.
export async function next<K extends Event["kind"]>(peer: Peer, kind: K): Promise<Event & { kind: K }> {
  const signal = AbortSignal.timeout(10_000);
  for (;;) {
    const event = await peer.nextEvent({ signal });
    if (event === null) throw new Error(`closed before an event of kind ${kind}`);
    if (event.kind === kind) return event as Event & { kind: K };
  }
}

export async function quiet(peer: Peer): Promise<void> {
  try {
    const event = await peer.nextEvent({ signal: AbortSignal.timeout(100) });
    throw new Error(`an event: ${JSON.stringify(event)}`);
  } catch (error) {
    if ((error as Error).name !== "TimeoutError") throw error;
  }
}

// Answer the "load" of the hub for a new owner registration of `peer` with `yaml` (null:
// the owner has no data), and wait for the result. After it, the paths of the registration
// are open for the other peers (docs/owner-load-design.md). The other events of that time
// are dropped.
export async function giveLoad(peer: Peer, yaml: string | null = null): Promise<void> {
  await peer.respond(await next(peer, "load"), yaml);
  const told = await next(peer, "loaded");
  if (told.code !== "") throw new Error(`the load failed: ${told.message} (${told.code})`);
}

// giveLoad() for an owner whose data is what the hub has in `datastore` now.
export async function keepLoad(peer: Peer, datastore: string): Promise<void> {
  await giveLoad(peer, (await peer.get(datastore, "/")).yaml);
}

// Register an owner without data at `path`, and answer its "load". The result is the
// number of the registration.
export async function own(
  peer: Peer,
  datastore: string,
  path: string,
  registration: Registration = {},
): Promise<number> {
  const reg = await peer.register(datastore, path, { ...registration, owner: true });
  await giveLoad(peer);
  return reg;
}

// The result of a restore after "lost": the first event of the kind "connected" or
// "restore_failed". The peer answers each "load" before it with the data that it held
// before the loss. `loads` gets these events.
export async function restored(peer: Peer, loads: Event[] = []): Promise<Event> {
  const signal = AbortSignal.timeout(10_000);
  for (;;) {
    const event = await peer.nextEvent({ signal });
    if (event === null) throw new Error("closed before the result of the restore");
    if (event.kind === "load") {
      loads.push(event);
      await peer.respond(event, event.yaml);
    }
    if (event.kind === "connected" || event.kind === "restore_failed") return event;
  }
}
