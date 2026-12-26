// The C ABI of libydbx (ydbx/include/ydbx.h) for koffi.
import koffi from "koffi";
import type * as Koffi from "koffi";

export { koffi };

export const ABI_VERSION = 17;

const ydbx_options = koffi.struct("ydbx_options", {
  name: "str",
  lease_ms: "uint64_t",
  connect_timeout_ms: "uint32_t",
  max_frame: "size_t",
  reconnect: "int",
  send_queue: "size_t",
});
const ydbx_error = koffi.struct("ydbx_error", {
  status: "int",
  code: "str",
  message: "str",
  error_tag: "str",
  error_app_tag: "str",
  error_path: "str",
});
const ydbx_edit_entry = koffi.struct("ydbx_edit_entry", { op: "int", path: "str", yaml: "str" });
const ydbx_content = koffi.struct("ydbx_content", {
  yaml: "str",
  stale: "void *",
  stale_count: "size_t",
  version: "str",
  unrefreshed: "void *",
  unrefreshed_count: "size_t",
});
const ydbx_delta = koffi.struct("ydbx_delta", {
  op: "int",
  path: "str",
  old_yaml: "str",
  new_yaml: "str",
});
const ydbx_trees = koffi.struct("ydbx_trees", {
  old_yaml: "str",
  new_yaml: "str",
});
const ydbx_restore_failure = koffi.struct("ydbx_restore_failure", {
  reg: "uint64_t",
  datastore: "str",
  path: "str",
  code: "str",
  message: "str",
});
const ydbx_event = koffi.struct("ydbx_event", {
  kind: "int",
  reg: "uint64_t",
  id: "uint64_t",
  timeout_ms: "uint64_t",
  from: "str",
  datastore: "str",
  path: "str",
  yaml: "str",
  code: "str",
  message: "str",
  reply: "void *",
  state: "int",
  more: "int",
  deltas: "void *",
  delta_count: "size_t",
  back: "int",
  failures: "void *",
  failure_count: "size_t",
  warnings: "void *",
  warning_count: "size_t",
  initial: "int",
  paths: "void *",
  path_count: "size_t",
});
const ydbx_registration = koffi.struct("ydbx_registration", {
  roles: "uint32_t",
  handles: "uint32_t",
  priority: "int64_t",
  on_lost: "str",
  flags: "uint32_t",
  refresh_ms: "uint64_t",
  more_paths: "const char **",
  more_path_count: "size_t",
  group: "str",
});
const ydbx_request = koffi.struct("ydbx_request", {
  kind: "int",
  datastore: "str",
  path: "str",
  yaml: "str",
  name: "str",
  registration: "ydbx_registration *",
  edits: "ydbx_edit_entry *",
  edit_count: "size_t",
  if_version: "str",
  flags: "uint",
  reg: "uint64_t",
  timeout_ms: "uint64_t",
  // the callback of ydbx_serve: the package does not use it
  callback: "void *",
  arg: "void *",
});
const ydbx_reply = koffi.struct("ydbx_reply", {
  status: "int",
  answer: "int",
  error: "void *",
  content: "void *",
  yaml: "str",
  peers: "void *",
});
// ydbx_events, ydbx_datastores and ydbx_peers
const list = (name: string) => koffi.struct(name, { items: "void *", count: "size_t" });
const ydbx_datastore = koffi.struct("ydbx_datastore", {
  name: "str",
  schema: "str",
  content: "str",
  config_from: "str",
  message_defaults: "str",
  commit_to: "str",
});
const ydbx_pair = koffi.struct("ydbx_pair", { name: "str", value: "str" });
const ydbx_registration_summary = koffi.struct("ydbx_registration_summary", {
  reg: "uint64_t",
  datastore: "str",
  paths: "void *",
  path_count: "size_t",
  roles: "uint32_t",
  handles: "uint32_t",
  priority: "int64_t",
  refresh_ms: "uint64_t",
});
const ydbx_peer_summary = koffi.struct("ydbx_peer_summary", {
  id: "str",
  name: "str",
  transport: "str",
  info: "void *",
  info_count: "size_t",
  registrations: "void *",
  registration_count: "size_t",
});

export const STRUCTS = {
  ydbx_registration,
  ydbx_request,
  ydbx_reply,
  ydbx_options,
  ydbx_error,
  ydbx_edit_entry,
  ydbx_content,
  ydbx_delta,
  ydbx_trees,
  ydbx_restore_failure,
  ydbx_event,
  ydbx_events: list("ydbx_events"),
  ydbx_datastore,
  ydbx_datastores: list("ydbx_datastores"),
  ydbx_pair,
  ydbx_registration_summary,
  ydbx_peer_summary,
  ydbx_peers: list("ydbx_peers"),
};

// The items of a C array. `items` can be any pointer when `count` is 0.
export function array(items: unknown, type: string | Koffi.TypeObject, count: number | bigint): any[] {
  return Number(count) === 0 ? [] : koffi.decode(items, koffi.array(type, Number(count), "Array"));
}

export function load() {
  const lib = koffi.load(process.env.YDBX_LIBRARY || "libydbx.so");
  koffi.opaque("ydbx_peer");
  const f = (declaration: string): ((...args: any[]) => any) => lib.func(declaration);
  const version = f("uint32_t ydbx_abi_version()")();
  if (version !== ABI_VERSION) {
    throw new Error(`libydbx has ABI version ${version}, this package needs ${ABI_VERSION}`);
  }
  return {
    lastError: f("ydbx_error *ydbx_last_error()"),
    connect: f("int ydbx_connect(str addr, const ydbx_options *opts, _Out_ ydbx_peer **out)"),
    close: f("void ydbx_close(ydbx_peer *peer)"),
    id: f("str ydbx_id(const ydbx_peer *peer)"),
    hubId: f("str ydbx_hub_id(const ydbx_peer *peer)"),
    leaseMs: f("uint64_t ydbx_lease_ms(const ydbx_peer *peer)"),
    getDatastores: f("int ydbx_get_datastores(ydbx_peer *peer, _Out_ ydbx_datastores **out)"),
    datastoresFree: f("void ydbx_datastores_free(ydbx_datastores *list)"),
    respond: f("int ydbx_respond(ydbx_peer *peer, str from, uint64_t id, str yaml)"),
    respondError: f("int ydbx_respond_error(ydbx_peer *peer, str from, uint64_t id, str code, str message)"),
    fd: f("int ydbx_fd(const ydbx_peer *peer)"),
    connected: f("int ydbx_connected(const ydbx_peer *peer)"),
    poll: f("int ydbx_poll(ydbx_peer *peer, uint32_t timeout_ms, _Out_ ydbx_events **out)"),
    eventsFree: f("void ydbx_events_free(ydbx_events *events)"),
    start: f("int ydbx_start(ydbx_peer *peer, const ydbx_request *request, _Out_ uint64_t *id)"),
    cancel: f("int ydbx_cancel(ydbx_peer *peer, uint64_t id)"),
    read: f("int ydbx_read(ydbx_peer *peer, str datastore, str path, _Out_ ydbx_content **out)"),
    contentFree: f("void ydbx_content_free(ydbx_content *content)"),
    changeTrees: f("int ydbx_change_trees(ydbx_peer *peer, str from, uint64_t id, _Out_ ydbx_trees **out)"),
    treesFree: f("void ydbx_trees_free(ydbx_trees *trees)"),
  };
}
