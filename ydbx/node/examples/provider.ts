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
await peer.merge("main", "/demo", "{level: 1}");
console.log("ready");

for await (const event of peer.events()) {
  if (event.kind !== "call") continue;
  if (event.yaml === null) {
    await peer.respondError(event, "bad_value", "no level");
    continue;
  }
  await peer.merge("main", "/demo/level", event.yaml);
  await peer.respond(event, "done");
}
// the events ended: the connection is lost
console.error(peer.error?.message);
process.exitCode = 1;
await peer.close();
