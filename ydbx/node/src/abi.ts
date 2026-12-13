// The C ABI of libydbx (ydbx/include/ydbx.h) for koffi.
import koffi from "koffi";
import type * as Koffi from "koffi";

export { koffi };

export const ABI_VERSION = 1;

const ydbx_options = koffi.struct("ydbx_options", {
  name: "str",
  provider: "int",
  consumer: "int",
  lease_ms: "uint64_t",
  connect_timeout_ms: "uint32_t",
  max_frame: "size_t",
});
const ydbx_error = koffi.struct("ydbx_error", {
  status: "int",
  code: "str",
  message: "str",
  error_tag: "str",
  error_app_tag: "str",
  error_path: "str",
});
const ydbx_change = koffi.struct("ydbx_change", { op: "int", path: "str", yaml: "str" });
const ydbx_content = koffi.struct("ydbx_content", {
  yaml: "str",
  stale: "void *",
  stale_count: "size_t",
  version: "str",
});
const ydbx_event = koffi.struct("ydbx_event", {
  kind: "int",
  sub: "uint64_t",
  id: "uint64_t",
  timeout_ms: "uint64_t",
  from: "str",
  datastore: "str",
  path: "str",
  yaml: "str",
  code: "str",
  message: "str",
});
// ydbx_events, ydbx_datastores and ydbx_peers
const list = (name: string) => koffi.struct(name, { items: "void *", count: "size_t" });
const ydbx_datastore = koffi.struct("ydbx_datastore", {
  name: "str",
  write_permission: "str",
  schema: "str",
  content: "str",
  config_from: "str",
  message_defaults: "str",
  commit_to: "str",
});
const ydbx_pair = koffi.struct("ydbx_pair", { name: "str", value: "str" });
const ydbx_peer_summary = koffi.struct("ydbx_peer_summary", {
  id: "str",
  name: "str",
  roles: "void *",
  role_count: "size_t",
  transport: "str",
  info: "void *",
  info_count: "size_t",
});

export const STRUCTS = {
  ydbx_options,
  ydbx_error,
  ydbx_change,
  ydbx_content,
  ydbx_event,
  ydbx_events: list("ydbx_events"),
  ydbx_datastore,
  ydbx_datastores: list("ydbx_datastores"),
  ydbx_pair,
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
    listPeers: f("int ydbx_list_peers(ydbx_peer *peer, str name, _Out_ ydbx_peers **out)"),
    peersFree: f("void ydbx_peers_free(ydbx_peers *list)"),
    claim: f("int ydbx_claim(ydbx_peer *peer, str datastore, str path, int64_t priority, int on_lost)"),
    unclaim: f("int ydbx_unclaim(ydbx_peer *peer, str datastore, str path)"),
    lock: f("int ydbx_lock(ydbx_peer *peer, str datastore)"),
    unlock: f("int ydbx_unlock(ydbx_peer *peer, str datastore)"),
    commit: f("int ydbx_commit(ydbx_peer *peer, str candidate)"),
    discard: f("int ydbx_discard(ydbx_peer *peer, str candidate)"),
    validate: f("int ydbx_validate(ydbx_peer *peer, str datastore)"),
    delete: f("int ydbx_delete(ydbx_peer *peer, str datastore, str path)"),
    remove: f("int ydbx_remove(ydbx_peer *peer, str datastore, str path)"),
    edit: f(
      "int ydbx_edit(ydbx_peer *peer, str datastore, const ydbx_change *changes, size_t count, str if_version, unsigned int flags)",
    ),
    get: f("int ydbx_get(ydbx_peer *peer, str datastore, str path, _Out_ ydbx_content **out)"),
    contentFree: f("void ydbx_content_free(ydbx_content *content)"),
    eventSend: f("int ydbx_event_send(ydbx_peer *peer, str datastore, str path, str yaml)"),
    subscribe: f(
      "int ydbx_subscribe(ydbx_peer *peer, str datastore, str pattern, int initial, _Out_ uint64_t *sub)",
    ),
    unsubscribe: f("int ydbx_unsubscribe(ydbx_peer *peer, uint64_t sub)"),
    call: f(
      "int ydbx_call(ydbx_peer *peer, str datastore, str path, str yaml, uint64_t timeout_ms, _Out_ void **reply)",
    ),
    stringFree: f("void ydbx_string_free(void *text)"),
    respond: f("int ydbx_respond(ydbx_peer *peer, str from, uint64_t id, str yaml)"),
    respondError: f("int ydbx_respond_error(ydbx_peer *peer, str from, uint64_t id, str code, str message)"),
    fd: f("int ydbx_fd(const ydbx_peer *peer)"),
    poll: f("int ydbx_poll(ydbx_peer *peer, uint32_t timeout_ms, _Out_ ydbx_events **out)"),
    eventsFree: f("void ydbx_events_free(ydbx_events *events)"),
  };
}
