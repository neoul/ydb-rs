export type OnLost = "remove" | "stale" | "keep";
export type Op = "merge" | "replace" | "create" | "delete" | "remove";
// "lost" and "connected" come only with the option `reconnect`. "owner" tells the state of
// a claim of the peer. "refresh" asks for fresh data: write it, then respond
// (docs/pull-read-design.md).
export type Kind =
  | "change" | "event" | "stale" | "synced" | "call" | "cancelled" | "error" | "lost" | "connected"
  | "owner" | "refresh";
export type ErrorKind = "remote" | "timeout" | "not_connected" | "invalid" | "failed" | "panic";

// The values of ydbx.h are the positions in these lists.
export const ON_LOST: readonly OnLost[] = ["remove", "stale", "keep"];
export const OPS: readonly Op[] = ["merge", "replace", "create", "delete", "remove"];
// null: the reply to a request, which is no event
export const KINDS: readonly (Kind | null)[] = [
  "change", "event", "stale", "synced", "call", "cancelled", "error", null, "lost", "connected",
  "owner", "refresh",
];
// ydbx_request_kind
export const REQUESTS: readonly string[] = [
  "claim", "unclaim", "lock", "unlock", "commit", "discard", "validate", "edit", "sendEvent",
  "subscribe", "unsubscribe", "get", "call", "peers",
];
export const ERROR_KINDS: readonly ErrorKind[] = ["remote", "timeout", "not_connected", "invalid", "failed", "panic"];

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
