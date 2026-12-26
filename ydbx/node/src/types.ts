export type OnLost = "remove" | "stale" | "keep";
// A request that an owner answers if its registration names it: an event of the kind "call"
// or "check". With "check", the owner examines a change of another peer at its
// path before each owner applies it (docs/transaction-design.md). Each owner answers two
// more events, and they have no name here: "get" and "apply" (docs/owner-load-design.md).
export type Handle = "call" | "check";
// The state of an owner at its path: it waits behind another owner, or it is the first.
export type OwnerState = "waiting" | "first";

// What a peer does at a path: the argument of register() (docs/register-design.md). Set
// `subscriber`, `owner`, or the two.
export interface Registration {
  // The peer gets what changes at the path, which can be a pattern.
  subscriber?: boolean;
  // The peer writes the data at the path and below it. It gets the event "get" after the
  // registration, and its paths are closed for the other peers until the hub has the
  // answer. Then it gets each change of another peer at its paths as the event "apply".
  owner?: boolean;
  // The requests that an owner answers in addition to "get" and "apply".
  handles?: Handle[];
  // Of the owners of a path, the higher priority owns the data. Default 0.
  priority?: number;
  // What the hub does with the data of a lost owner. Default "stale".
  onLost?: OnLost;
  // An owner: a read of another peer asks for the data of now with the event "get", at most
  // once in this time (docs/pull-read-design.md). Without it, the hub does not ask at a read.
  refreshMs?: number;
  // More paths of the registration. An owner can also have `[key=*]` and `*` in a path. It
  // owns the nodes that its paths match, and for a change it gets only those that change
  // (docs/register-design.md). A subscriber gets the changes of each path.
  morePaths?: string[];
  // An owner: the peers with the same group are copies of one program. One path has the
  // owners of one group only. Without it, the peer is a group of its own.
  group?: string;
  // A subscriber: the content of now comes first, then "synced". Default true.
  initial?: boolean;
  // A subscriber with `initial`: the peer keeps what the pattern matches, for read().
  // Default true.
  local?: boolean;
}
/** "none" changes nothing, and the node must exist (RFC 6241 §7.2). */
export type Op = "merge" | "replace" | "create" | "delete" | "remove" | "none";
// "lost" and "connected" come only with the option `reconnect`. "owner" tells the state of
// an owner registration of the peer. "check" and "apply" are a change of another peer at the path
// of an owner, before the datastore has it: examine it or apply it, then respond
// (docs/transaction-design.md). Each owner gets "apply". Only an owner with the handle
// "check" gets "check".
// "get" asks an owner for its data of now at `paths`. Respond with one tree from the root as
// YAML, or without it if the owner has no data. With `initial`, the hub asks for the first
// data of the registration: after register(), and when the owner becomes the active peer of
// its group. The data replaces what the hub has at the paths, and "load_result" is the result in
// the hub (docs/owner-load-design.md). Without `initial`, another peer reads the path. Only
// an owner with `refreshMs` gets it (docs/pull-read-design.md).
export type Kind =
  | "change" | "event" | "stale" | "synced" | "call" | "cancelled" | "error" | "lost" | "connected"
  | "owner" | "get" | "check" | "apply" | "restore_failed" | "load_result";
export type DeltaOp = "created" | "modified" | "deleted";
// "in_callback" comes only from the C library: the package does not use callbacks.
// "queue_full": the send queue of the peer is full. The connection is there: try again later.
export type ErrorKind =
  | "remote" | "timeout" | "not_connected" | "invalid" | "failed" | "panic" | "in_callback"
  | "queue_full";

// The values of ydbx.h are the positions in these lists.
export const ON_LOST: readonly OnLost[] = ["remove", "stale", "keep"];
// ydbx_owner_state
// By ydbx_owner_state. 0 is no state.
export const OWNER_STATES: readonly (OwnerState | null)[] = [null, "waiting", "first"];
// YDBX_HANDLE_CALL and YDBX_HANDLE_CHECK
export const HANDLES: Readonly<Record<Handle, number>> = { call: 1, check: 2 };
export const DELTA_OPS: readonly DeltaOp[] = ["created", "modified", "deleted"];
export const OPS: readonly Op[] = ["merge", "replace", "create", "delete", "remove", "none"];
// null: the reply to a request, which is no event
export const KINDS: readonly (Kind | null)[] = [
  "change", "event", "stale", "synced", "call", "cancelled", "error", null, "lost", "connected",
  "owner", "get", "check", "apply", "restore_failed", "load_result",
];
// ydbx_request_kind
export const REQUESTS: readonly string[] = [
  "register", "unregister", "lock", "unlock", "commit", "discard", "validate", "edit",
  "sendEvent", "get", "call", "listPeers",
];
export const ERROR_KINDS: readonly ErrorKind[] = [
  "remote", "timeout", "not_connected", "invalid", "failed", "panic", "in_callback", "queue_full",
];

export interface Options {
  leaseMs?: number; // 0: the hub decides
  connectTimeoutMs?: number; // 0: 5000
  maxFrame?: number; // 0: 16 MiB
  // The peer connects again after the connection is lost, and it registers again. The
  // events "lost" and "connected" tell it. The peer does not write the data of its owners
  // again. The hub asks for it with the event "get", and `yaml` of that event is the data
  // that the peer held before the loss (docs/owner-load-design.md).
  reconnect?: boolean;
  // The most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit is
  // refused with "queue_full".
  sendQueue?: number;
}

export interface EditOptions {
  ifVersion?: string;
  ignoreNotOwner?: boolean;
  // The time that the owners have to examine and to apply the change, 1 or more
  // (docs/transaction-design.md). Without it, they have the time of the hub.
  timeoutMs?: number;
}

// One entry of a change that an owner examines or applies: a leaf, an entry of a leaf-list
// or of a list, or a container with presence.
export interface Delta {
  op: DeltaOp;
  path: string; // the full path of the entry
  old: string | null; // the value before the change. null for "created"
  new: string | null; // the value after the change. null for "deleted"
}

// The data of the paths of a registration before and after a change that its owner
// examines or applies, each as one tree from the root, as YAML. null is no data.
// `Peer.trees` gives it.
export interface Trees {
  old: string | null;
  new: string | null;
}

export interface Edit {
  op: Op;
  path: string;
  yaml?: string | null; // none for delete and remove
}

export interface Content {
  yaml: string | null; // null: nothing at the path
  stale: string[];
  version: string;
  // the paths whose owner gave no fresh data for this get (docs/pull-read-design.md)
  unrefreshed: string[];
}

// A registration that is not restored after the peer connected again: the hub refused it.
// The peer does not have it now (docs/reconnect-design.md).
export interface RestoreFailure {
  reg: number; // the number of the registration
  datastore: string; // of the registration
  path: string;
  code: string; // the error code of the hub, or "timeout"
  message: string;
}

// What arrived without a call. `kind` says which members are set (ydbx_event_kind of
// ydbx.h). A member that is not set is "", 0 or null.
export interface Event {
  kind: Kind;
  reg: number; // the number of the registration
  id: number;
  timeoutMs: number;
  from: string;
  datastore: string;
  path: string;
  // of the kind "get": after the peer connected again, the data that the peer held at the
  // paths before the loss, with the tags of its lists. null if there is none. A program
  // without another record of its data gives it back with respond().
  yaml: string | null;
  code: string;
  message: string;
  state: OwnerState | null; // of the kind "owner", for `path` in `datastore`
  // of the kind "change": `yaml` is a part of a change that is too large for one message,
  // and the next part comes after it. The change is complete with the first event that
  // has false here.
  more: boolean;
  // of the kinds "check" and "apply": the differences of the nodes that the paths of the
  // registration match. Before the answer, `Peer.trees` gives the data of the paths before
  // and after the change. If a change fails at another owner, a second "apply" has `back`
  // and each difference the other way.
  changes: Delta[];
  back: boolean;
  // of the kind "restore_failed": the registrations that are not restored. After "lost", a
  // peer with `reconnect` gives "connected" when it has its registrations of before the
  // loss again. If the hub refused one, it gives "restore_failed" and no "connected". The
  // connection works then, and the program decides what to do.
  failures: RestoreFailure[];
  // of the kind "load_result": `code` and `message` are empty if the hub has the data. With a
  // code, the paths of the registration stay closed for a change of another peer.
  // `warnings` is what the check of the whole datastore found with the data.
  warnings: string[];
  // of the kind "get": true if the hub asks for the first data of the registration, and the
  // paths that the hub asks for.
  initial: boolean;
  paths: string[];
}

export interface Datastore {
  name: string;
  schema: string | null;
  content: string;
  configFrom: string | null;
  messageDefaults: string;
  commitTo: string | null;
}

// One registration of a peer, as `listPeers` gives it.
export interface RegistrationSummary {
  reg: number;
  datastore: string;
  paths: string[]; // one path, or the paths of an owner with more than one
  subscriber: boolean;
  owner: boolean;
  handles: Handle[]; // the requests that the owner answers
  priority: number; // of the owner. 0 without the role owner
  refreshMs: number; // the least time between two reads that ask the owner. 0: none asks it
}

export interface PeerSummary {
  id: string;
  name: string;
  transport: string;
  info: Record<string, string>;
  registrations: RegistrationSummary[];
}

// A failure as plain data, to cross the threads.
export interface Failure {
  kind: ErrorKind;
  message: string;
  code: string;
  errorTag: string;
  errorAppTag: string;
  errorPath: string;
}
