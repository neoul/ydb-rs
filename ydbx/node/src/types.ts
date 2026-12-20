export type OnLost = "remove" | "stale" | "keep";
/** "none" changes nothing, and the node must exist (RFC 6241 §7.2). */
export type Op = "merge" | "replace" | "create" | "delete" | "remove" | "none";
// "lost" and "connected" come only with the option `reconnect`. "owner" tells the state of
// a claim of the peer. "refresh" asks for fresh data: write it, then respond
// (docs/pull-read-design.md).
export type Kind =
  | "change" | "event" | "stale" | "synced" | "call" | "cancelled" | "error" | "lost" | "connected"
  | "owner" | "refresh";
// "in_callback" comes only from the C library: the package does not use callbacks.
// "queue_full": the send queue of the peer is full. The connection is there: try again later.
export type ErrorKind =
  | "remote" | "timeout" | "not_connected" | "invalid" | "failed" | "panic" | "in_callback"
  | "queue_full";

// The values of ydbx.h are the positions in these lists.
export const ON_LOST: readonly OnLost[] = ["remove", "stale", "keep"];
export const OPS: readonly Op[] = ["merge", "replace", "create", "delete", "remove", "none"];
// null: the reply to a request, which is no event
export const KINDS: readonly (Kind | null)[] = [
  "change", "event", "stale", "synced", "call", "cancelled", "error", null, "lost", "connected",
  "owner", "refresh",
];
// ydbx_request_kind
export const REQUESTS: readonly string[] = [
  "claim", "unclaim", "lock", "unlock", "commit", "discard", "validate", "edit", "sendEvent",
  "subscribe", "unsubscribe", "get", "call", "listPeers",
];
export const ERROR_KINDS: readonly ErrorKind[] = [
  "remote", "timeout", "not_connected", "invalid", "failed", "panic", "in_callback", "queue_full",
];

export interface Options {
  provider?: boolean; // default true
  consumer?: boolean; // default true
  leaseMs?: number; // 0: the hub decides
  connectTimeoutMs?: number; // 0: 5000
  maxFrame?: number; // 0: 16 MiB
  // The peer connects again after the connection is lost. It claims and subscribes again,
  // and writes the data of its claims again from its local data. The events "lost" and
  // "connected" tell it.
  reconnect?: boolean;
  // The most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit is
  // refused with "queue_full".
  sendQueue?: number;
}

export interface EditOptions {
  ifVersion?: string;
  ignoreNotOwner?: boolean;
}

export interface Change {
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

// What arrived without a call. `kind` says which members are set (ydbx_event_kind of
// ydbx.h). A member that is not set is "", 0 or null.
export interface Event {
  kind: Kind;
  sub: number;
  id: number;
  timeoutMs: number;
  from: string;
  datastore: string;
  path: string;
  yaml: string | null;
  code: string;
  message: string;
  owner: boolean; // of the kind "owner": the peer owns `path` in `datastore`
  // of the kind "change": `yaml` is a part of a change that is too large for one message,
  // and the next part comes after it. The change is complete with the first event that
  // has false here.
  more: boolean;
}

export interface Datastore {
  name: string;
  writePermission: string;
  schema: string | null;
  content: string;
  configFrom: string | null;
  messageDefaults: string;
  commitTo: string | null;
}

export interface PeerSummary {
  id: string;
  name: string;
  roles: string[];
  transport: string;
  info: Record<string, string>;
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
