// A provider. It owns /demo of the datastore `main`, and a call sets /demo/level. It works
// with the consumer of Node and with the examples of the other languages.
//
//   cargo build -p ydbx
//   cd ydbx/node && npm ci --ignore-scripts
//   YDBX_LIBRARY=$PWD/../../target/debug/libydbx.so node examples/provider.ts [hub address]
import { Peer } from "../src/index.ts";

const peer = await Peer.connect(process.argv[2] ?? "unix-abstract://yhub", "provider");
// the data goes when this program goes
await peer.register("main", "/demo", { owner: true, handles: ["call"], onLost: "remove" });

for await (const event of peer.events()) {
  if (event.kind === "load") {
    // The hub asks each owner for its data. /demo is closed for the other peers until the
    // hub has the answer (docs/owner-load-design.md).
    await peer.respond(event, "demo: {level: 1}");
  } else if (event.kind === "loaded") {
    if (event.code !== "") throw new Error(`${event.message} (${event.code})`);
    console.log("ready");
  } else if (event.kind === "apply") {
    // a change of another peer at /demo: this program has nothing to apply
    await peer.respond(event);
  } else if (event.kind === "call") {
    if (event.yaml === null) {
      await peer.respondError(event, "bad_value", "no level");
      continue;
    }
    await peer.merge("main", "/demo/level", event.yaml);
    await peer.respond(event, "done");
  }
}
// the events ended: the connection is lost
console.error(peer.error?.message);
process.exitCode = 1;
await peer.close();
