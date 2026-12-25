// A subscriber of the data of the owner: it reads, subscribes, calls and shows the change.
//
//   YDBX_LIBRARY=$PWD/../../target/debug/libydbx.so node examples/subscriber.ts [hub address]
import { Peer } from "../src/index.ts";

// The text of a YAML scalar, without the end of line.
const line = (yaml: string) => yaml.split("\n")[0];

const peer = await Peer.connect(process.argv[2] ?? "unix-abstract://yhub", "subscriber");
try {
  const level = await peer.get("main", "/demo/level");
  if (level.yaml !== null) console.log(`level before: ${line(level.yaml)}`);
  await peer.register("main", "/demo/**", { subscriber: true, initial: false });
  const reply = await peer.call("main", "/demo", "5");
  if (reply !== null) console.log(`reply: ${line(reply)}`);
  const signal = AbortSignal.timeout(5000);
  for (;;) {
    const event = await peer.nextEvent({ signal });
    if (event === null) throw new Error(peer.error?.message);
    if (event.kind === "change" && event.yaml !== null) {
      console.log(`change: ${event.path} = ${line(event.yaml)}`);
      break;
    }
  }
} finally {
  await peer.close();
}
