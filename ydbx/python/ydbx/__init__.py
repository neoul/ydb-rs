"""A peer of the ydb hub, on `libydbx` (docs/ffi-design.md).

The library is the file of the environment variable `YDBX_LIBRARY`, or the one that the
system finds. Data is YAML text. One thread uses a `Peer` at a time.

    with ydbx.Peer("unix-abstract://yhub", "app") as peer:
        peer.register("main", "/x", owner=True)
        peer.merge("main", "/x/y", "1")
        print(peer.get("main", "/x").yaml)
"""

import ctypes
import time
from dataclasses import dataclass, field
from typing import Dict, List, Optional

from . import _abi
from ._abi import lib

__all__ = ["Peer", "Change", "Content", "Delta", "Trees", "Event", "RestoreFailure", "Reply", "Datastore", "PeerSummary", "RegistrationSummary", "YdbxError",
           "Remote", "Timeout", "NotConnected", "Invalid", "Failed", "Panic", "InCallback",
           "QueueFull"]


class YdbxError(Exception):
    """A failure. `code` and the error fields are set for what the hub refused."""

    def __init__(self, message, code=None, error_tag=None, error_app_tag=None,
                 error_path=None):
        super().__init__(f"{message} ({code})" if code else message)
        self.message = message
        self.code = code
        self.error_tag = error_tag
        self.error_app_tag = error_app_tag
        self.error_path = error_path


class Remote(YdbxError):
    """The hub or another peer refused (docs/errors.md)."""


class Timeout(YdbxError):
    """No answer in time."""


class NotConnected(YdbxError):
    """The connection is lost, or there is none."""


class Invalid(YdbxError):
    """An argument is not usable."""


class Failed(YdbxError):
    """Another failure."""


class Panic(YdbxError):
    """An error in the library. The peer is not usable after it."""


class InCallback(YdbxError):
    """A callback of `ydbx_serve` cannot call the function. The package does not use
    callbacks, so it gets this only from the C library."""


class QueueFull(YdbxError):
    """The send queue of the peer is full. The connection is there: try again later."""


# in the order of `ydbx_status`, from 1
_ERRORS = [Remote, Timeout, NotConnected, Invalid, Failed, Panic, InCallback, QueueFull]


def _text(pointer):
    return None if pointer is None else pointer.decode("utf-8")


def _error(error):
    """The exception of a `ydbx_error`."""
    return _ERRORS[error.status - 1](
        _text(error.message), _text(error.code), _text(error.error_tag),
        _text(error.error_app_tag), _text(error.error_path))


def _check(status):
    if status != 0:
        raise _error(lib.ydbx_last_error().contents)


def _bytes(value):
    """A string for C. `None` stays `None`: the library refuses it where it needs one."""
    if value is None:
        return None
    if not isinstance(value, str):
        raise TypeError(f"a str is needed, not {type(value).__name__}")
    if "\0" in value:
        raise Invalid("a string for the library cannot hold a zero byte")
    return value.encode("utf-8")


def _milliseconds(seconds):
    if seconds < 0:
        raise ValueError("a time cannot be negative")
    return int(seconds * 1000)


def _limit(seconds):
    """The time that the owners have for a change, for the library. `None` is 0, which is
    the time of the hub."""
    if seconds is None:
        return 0
    if seconds <= 0:
        raise Invalid("timeout must be more than 0")
    return max(1, int(seconds * 1000))


@dataclass
class Change:
    """One change of an `edit`: merge, replace, create, delete, remove or none.

    `none` changes nothing, and the node must exist (RFC 6241 §7.2)."""

    op: str
    path: str
    yaml: Optional[str] = None


_OPS = ["merge", "replace", "create", "delete", "remove", "none"]
_ON_LOST = ["remove", "stale", "keep"]


def _index(names, value, what):
    if value not in names:
        raise Invalid(f"unknown {what} `{value}`")
    return names.index(value)


@dataclass
class Content:
    yaml: Optional[str]
    stale: List[str]
    version: str
    # the paths whose owner gave no fresh data for this get (docs/pull-read-design.md)
    unrefreshed: List[str]


def _content(found):
    return Content(_text(found.yaml), [_text(s) for s in found.stale[:found.stale_count]],
                   _text(found.version),
                   [_text(s) for s in found.unrefreshed[:found.unrefreshed_count]])


def _registration_summary(r):
    return RegistrationSummary(
        r.reg, _text(r.datastore), [_text(t) for t in r.paths[:r.path_count]],
        bool(r.roles & _abi.ROLE_SUBSCRIBER), bool(r.roles & _abi.ROLE_OWNER),
        [name for name, bit in _HANDLES.items() if r.handles & bit], r.priority,
        r.refresh_ms / 1000 if r.refresh_ms else None)


def _peers(found):
    return [
        PeerSummary(
            _text(p.id), _text(p.name), _text(p.transport),
            {_text(i.name): _text(i.value) for i in p.info[:p.info_count]},
            [_registration_summary(r) for r in p.registrations[:p.registration_count]])
        for p in found.items[:found.count]
    ]


# in the order of `ydbx_event_kind`
_KINDS = ["change", "event", "stale", "synced", "call", "cancelled", "error", "reply",
          "lost", "connected", "owner", "get", "check", "apply", "restore_failed",
          "loaded"]
# in the order of `ydbx_delta_op`
_DELTA_OPS = ["created", "modified", "deleted"]
# in the order of `ydbx_request_kind`
_REQUESTS = ["register", "unregister", "lock", "unlock", "commit", "discard", "validate",
             "edit", "event", "get", "call", "list_peers"]
# in the order of `ydbx_owner_state`
_OWNER_STATES = [None, "waiting", "first"]  # by ydbx_owner_state. 0 is no state.
# Each owner gets the events "get" and "apply". They have no name here.
_HANDLES = {"call": _abi.HANDLE_CALL, "check": _abi.HANDLE_CHECK}


def _registration(subscriber, owner, handles, priority, on_lost, refresh, initial,
                  local, more_paths=(), group=None):
    """The `ydbx_registration` of the arguments of `Peer.register`."""
    if on_lost not in _ON_LOST:
        raise Invalid(f"on_lost is one of {_ON_LOST}, not {on_lost!r}")
    bits = 0
    for name in handles:
        if name not in _HANDLES:
            raise Invalid(f"a handle is one of {sorted(_HANDLES)}, not {name!r}")
        bits |= _HANDLES[name]
    if refresh is not None and refresh < 0:
        raise Invalid("refresh cannot be negative")
    if isinstance(more_paths, (str, bytes)):
        raise Invalid("more_paths is a list of paths, not one text")
    registration = _abi.ydbx_registration(
        (_abi.ROLE_SUBSCRIBER if subscriber else 0) | (_abi.ROLE_OWNER if owner else 0),
        bits, priority, _bytes(on_lost),
        (0 if local else _abi.REG_NO_LOCAL) | (0 if initial else _abi.REG_NO_INITIAL),
        # a time below 1 ms is 1 ms, and not 0, which is no time
        0 if not refresh else max(1, _milliseconds(refresh)))
    paths = [_bytes(p) for p in more_paths]
    if paths:
        # the registration keeps the array, and the array keeps the texts
        registration.more_paths = (ctypes.c_char_p * len(paths))(*paths)
        registration.more_path_count = len(paths)
    if group is not None:
        registration.group = _bytes(group)
    return registration


def _changes(changes):
    return (_abi.ydbx_change * len(changes))(*(
        _abi.ydbx_change(_index(_OPS, c.op, "edit operation"), _bytes(c.path),
                         _bytes(c.yaml))
        for c in changes))


@dataclass
class Reply:
    """The reply to a request of `Peer.start`. `error` is `None` when it did what it
    says. `content` is of `get`, `yaml` of `call`, `peers` of `list_peers`."""

    error: Optional[YdbxError] = None
    content: Optional["Content"] = None
    yaml: Optional[str] = None
    peers: Optional[List["PeerSummary"]] = None


@dataclass
class Trees:
    """The data of the paths of a registration before (`old`) and after (`new`) a change
    that its owner examines or applies, each as one tree from the root, as YAML. `None` is
    no data. `Peer.trees` gives it."""

    old: Optional[str] = None
    new: Optional[str] = None


@dataclass
class Delta:
    """One entry of a change that an owner examines or applies: a leaf, an entry of a
    leaf-list or of a list, or a container with presence. `op` is `"created"`,
    `"modified"` or `"deleted"`. `old` is the value before the change (`None` for
    `"created"`), and `new` the value after it (`None` for `"deleted"`)."""

    op: str
    path: str
    old: Optional[str] = None
    new: Optional[str] = None


@dataclass
class RestoreFailure:
    """A registration that is not restored after the peer connected again
    (docs/reconnect-design.md). The hub refused it, and the peer does not have it now.
    `reg`, `datastore` and `path` are those of the registration. `code` is the error code
    of the hub, or `"timeout"`."""

    reg: int
    datastore: str
    path: str
    code: str
    message: str


@dataclass
class Event:
    """What arrived. `kind` says which fields are set (`ydbx_event_kind` of `ydbx.h`).
    `sender` is the `from` of a call. `reg` is the number of the registration. `state` is
    of `"owner"`: `"first"` or `"waiting"`.

    `"check"` and `"apply"` are a change of another peer at the path of an owner, before
    the datastore has it (docs/transaction-design.md). Each owner gets `"apply"`. An owner
    with the handle `"check"` gets `"check"` first. `changes` are the differences of the nodes that
    the paths of the registration match. Before the answer, `Peer.trees(event)` gives the
    data of the paths before and after the change. Answer with `Peer.respond(event)` or
    `Peer.respond_error`. If a change fails at another owner, a second `"apply"` has
    `back` and each difference the other way.

    After `"lost"`, a peer with `reconnect` gives `"connected"` when it has its state of
    before the loss again. If a part of the state is not restored, it gives
    `"restore_failed"` with `failures`, and no `"connected"`. The connection works then,
    and the program decides what to do.

    `"get"` asks an owner for its data of now at `paths`. Answer with
    `Peer.respond(event, yaml)` and one tree from the root, without `yaml` if the owner
    has no data, or with `Peer.respond_error`.

    With `initial`, the hub asks for the first data of the registration
    (docs/owner-load-design.md). Each owner gets it after `register`, and when it becomes
    the active peer of its group. The answer replaces the data of the hub at the paths.
    Until the hub has the answer, the paths are closed for the other peers. After the peer
    connected again, `yaml` of the event is the data that the peer held at the paths before
    the loss, or `None`. A program without another record of its data gives it back.
    Without `initial`, another peer reads the path. Only an owner with `refresh` gets it
    (docs/pull-read-design.md).

    `"loaded"` is the result of a `"get"` with `initial` in the hub: `code` and `message`
    are `None` if the hub has the data, and `warnings` is what the check of the whole
    datastore found. With a `code`, the paths stay closed for a change of another peer."""

    kind: str
    reg: int = 0
    id: int = 0
    timeout_ms: int = 0
    sender: Optional[str] = None
    datastore: Optional[str] = None
    path: Optional[str] = None
    yaml: Optional[str] = None
    code: Optional[str] = None
    message: Optional[str] = None
    reply: Optional[Reply] = None
    state: Optional[str] = None
    more: bool = False
    changes: List[Delta] = field(default_factory=list)
    back: bool = False
    failures: List[RestoreFailure] = field(default_factory=list)
    warnings: List[str] = field(default_factory=list)
    initial: bool = False
    paths: List[str] = field(default_factory=list)


@dataclass
class Datastore:
    name: str
    schema: Optional[str]
    content: str
    config_from: Optional[str]
    message_defaults: str
    commit_to: Optional[str]


@dataclass
class RegistrationSummary:
    """One registration of a peer, as `Peer.list_peers` gives it. `refresh` is the least
    time in seconds between two reads that ask the owner, or `None`."""
    reg: int
    datastore: str
    paths: List[str]
    subscriber: bool
    owner: bool
    handles: List[str]
    priority: int
    refresh: Optional[float] = None


@dataclass
class PeerSummary:
    id: str
    name: str
    transport: str
    info: Dict[str, str]
    registrations: List[RegistrationSummary]


class Peer:
    """A connection to the hub. Close it, or use it as a context manager."""

    def __init__(self, addr, name="python", *, lease_ms=0,
                 connect_timeout=5.0, max_frame=0, reconnect=False, send_queue=0):
        """With `reconnect`, the peer connects again after the connection is lost. It
        registers again. The hub asks each owner for its data with the event "get",
        which has the data that the peer held (docs/owner-load-design.md). `poll` gives the
        events "lost" and "connected". `send_queue` is the most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit
        raises `QueueFull`."""
        self._peer = None
        name_bytes = _bytes(name)  # alive until the call returns
        options = _abi.ydbx_options(
            name_bytes, lease_ms, _milliseconds(connect_timeout),
            max_frame, reconnect, send_queue)
        peer = ctypes.c_void_p()
        _check(lib.ydbx_connect(_bytes(addr), ctypes.byref(options), ctypes.byref(peer)))
        self._peer = peer

    def close(self):
        peer, self._peer = self._peer, None
        if peer:
            lib.ydbx_close(peer)

    def __enter__(self):
        return self

    def __exit__(self, *exception):
        self.close()

    def __del__(self):
        self.close()

    def _open(self):
        if not self._peer:
            raise Invalid("the peer is closed")
        return self._peer

    @property
    def connected(self):
        """True if the peer has a connection and its state is there. With `reconnect` it
        is false between the events "lost" and "connected"."""
        return bool(lib.ydbx_connected(self._open()))

    @property
    def id(self):
        return _text(lib.ydbx_id(self._open()))

    @property
    def hub_id(self):
        return _text(lib.ydbx_hub_id(self._open()))

    @property
    def lease_ms(self):
        return lib.ydbx_lease_ms(self._open())

    def fileno(self):
        """The fd for `select` or `asyncio`. When it is readable, call `poll()`."""
        return lib.ydbx_fd(self._open())

    def _call(self, function, *args):
        _check(function(self._open(), *args))

    def _result(self, function, kind, free, convert, *args):
        out = ctypes.POINTER(kind)()
        self._call(function, *args, ctypes.byref(out))
        try:
            return convert(out.contents)
        finally:
            free(out)

    def datastores(self):
        def convert(found):
            return [Datastore(*(_text(getattr(d, f)) for f, _ in d._fields_))
                    for d in found.items[:found.count]]

        return self._result(lib.ydbx_get_datastores, _abi.ydbx_datastores,
                            lib.ydbx_datastores_free, convert)

    def list_peers(self, name=None):
        return self._result(lib.ydbx_list_peers, _abi.ydbx_peers, lib.ydbx_peers_free,
                            _peers, _bytes(name))

    def register(self, datastore, path, *, subscriber=False, owner=False, handles=(),
                 priority=0, on_lost="stale", refresh=None, initial=True,
                 local=True, more_paths=(), group=None):
        """Say what the peer does at `path` (docs/register-design.md). The number that
        comes back tags the events of the registration, and `unregister` takes it.

        With `owner`, the peer writes the data at `path` and below it. `handles` lists the
        requests that the owner answers: `"call"` and `"check"`. Each owner also
        answers the events `"get"` and `"apply"`, which have no handle. With `refresh`, a
        read of another peer asks the owner for its data of now with an event of the kind
        `"get"`, at most once in `refresh` seconds.
        `on_lost` says what the hub does with the data of a lost owner. An event of kind
        `"owner"` tells the state of the owner.

        An owner can have `more_paths`, and `[key=*]` and `*` in a path. It owns the nodes
        that its paths match, and for a change it gets only those that change.

        The owners with the same `group` are copies of one program. One path has the
        owners of one group only. The peer of a group that came first is active, and the
        others wait. Without `group`, the peer is a group of its own.

        With `subscriber`, the peer gets what changes at `path` and at each path of
        `more_paths`. Each of them can be a pattern. With `initial`, the content of now comes first. With `local` and `initial`, the
        peer also keeps what the pattern matches, for `read()`."""
        registration = _registration(subscriber, owner, handles, priority, on_lost,
                                     refresh, initial, local, more_paths, group)
        reg = ctypes.c_uint64()
        self._call(lib.ydbx_register, _bytes(datastore), _bytes(path),
                   ctypes.byref(registration), ctypes.byref(reg))
        return reg.value

    def unregister(self, reg):
        """End a registration. What happens to the data of an owner is its `on_lost`."""
        self._call(lib.ydbx_unregister, reg)

    def lock(self, datastore):
        self._call(lib.ydbx_lock, _bytes(datastore))

    def unlock(self, datastore):
        self._call(lib.ydbx_unlock, _bytes(datastore))

    def commit(self, candidate, timeout=None):
        """Put the content of `candidate` in its target. With `timeout`, the owners have
        that number of seconds to examine and to apply the change (docs/transaction-design.md).
        `None` is the time of the hub."""
        self._call(lib.ydbx_commit_within, _bytes(candidate), _limit(timeout))

    def discard(self, candidate):
        self._call(lib.ydbx_discard, _bytes(candidate))

    def validate(self, datastore):
        self._call(lib.ydbx_validate, _bytes(datastore))

    def merge(self, datastore, path, yaml, ignore_not_owner=False):
        self._call(lib.ydbx_merge, _bytes(datastore), _bytes(path), _bytes(yaml),
                   _abi.IGNORE_NOT_OWNER if ignore_not_owner else 0)

    def delete(self, datastore, path):
        self._call(lib.ydbx_delete, _bytes(datastore), _bytes(path))

    def remove(self, datastore, path):
        self._call(lib.ydbx_remove, _bytes(datastore), _bytes(path))

    def edit(self, datastore, changes, if_version=None, ignore_not_owner=False,
             timeout=None):
        """All `changes` apply, or none. With `if_version`, only at that version. With
        `timeout`, the owners have that number of seconds to examine and to apply the
        change (docs/transaction-design.md). `None` is the time of the hub."""
        array = _changes(changes)
        self._call(lib.ydbx_edit_within, _bytes(datastore), array, len(changes),
                   _bytes(if_version),
                   _abi.IGNORE_NOT_OWNER if ignore_not_owner else 0, _limit(timeout))

    def get(self, datastore, path, timeout=None):
        """The content at `path`. The hub waits up to `timeout` seconds (default 5) for
        fresh data from the owners. `Content.unrefreshed` names the paths without it."""
        if timeout is None:
            return self._result(lib.ydbx_get, _abi.ydbx_content, lib.ydbx_content_free,
                                _content, _bytes(datastore), _bytes(path))
        return self._result(lib.ydbx_get_within, _abi.ydbx_content, lib.ydbx_content_free,
                            _content, _bytes(datastore), _bytes(path),
                            _milliseconds(timeout))

    def event(self, datastore, path, yaml):
        self._call(lib.ydbx_event_send, _bytes(datastore), _bytes(path), _bytes(yaml))

    def read(self, datastore, path):
        """The data that the peer keeps at `path`. No message goes to the hub. It is
        `Invalid` if no local registration has the path."""
        return self._result(lib.ydbx_read, _abi.ydbx_content, lib.ydbx_content_free,
                            _content, _bytes(datastore), _bytes(path))

    def call(self, datastore, path, yaml=None, timeout=5.0):
        """Ask the owner of `path`. The reply is YAML text, or `None`."""
        reply = ctypes.c_void_p()
        self._call(lib.ydbx_call, _bytes(datastore), _bytes(path), _bytes(yaml),
                   _milliseconds(timeout), ctypes.byref(reply))
        if not reply:
            return None
        try:
            return _text(ctypes.string_at(reply))
        finally:
            lib.ydbx_string_free(reply)

    def trees(self, event):
        """The data of the paths of the registration before and after the change of
        `event`, which is a `"check"` or an `"apply"`: each is one tree from the root with
        all the nodes of the paths, also those that stay. The peer makes them from the
        data that the registration keeps. It is `Invalid` if the registration keeps no
        data (`local=False`), or if the event has its answer."""
        return self._result(lib.ydbx_change_trees, _abi.ydbx_trees, lib.ydbx_trees_free,
                            lambda t: Trees(_text(t.old_yaml), _text(t.new_yaml)),
                            _bytes(event.sender), event.id)

    def respond(self, call, yaml=None):
        self._call(lib.ydbx_respond, _bytes(call.sender), call.id, _bytes(yaml))

    def respond_error(self, call, code, message):
        self._call(lib.ydbx_respond_error, _bytes(call.sender), call.id, _bytes(code),
                   _bytes(message))

    def start(self, kind, datastore=None, path=None, *, yaml=None, name=None,
              subscriber=False, owner=False, handles=(), priority=0, on_lost="stale",
              changes=(), if_version=None, ignore_not_owner=False, initial=True,
              local=True, reg=0, timeout=None, refresh=None, more_paths=(),
              group=None):
        """Send a request and return its id at once. `kind` is the name of a method
        (`"get"`, `"call"`, `"register"`, ...). The reply is an event of kind `"reply"`
        from `poll()`. The id of a `"register"` request is the number of the
        registration, and `"unregister"` takes it as `reg`. `timeout` is a number of
        seconds. Without it, a `"get"` and a `"call"` have 5 s, and the owners have the
        time of the hub for an `"edit"` and a `"commit"`."""
        number = _index(_REQUESTS, kind, "request")
        array = _changes(changes)
        request = _abi.ydbx_request()
        lib.ydbx_request_init(ctypes.byref(request), number)
        request.datastore = _bytes(datastore)
        request.path = _bytes(path)
        request.yaml = _bytes(yaml)
        request.name = _bytes(name)
        if kind == "register":
            registration = _registration(subscriber, owner, handles, priority, on_lost,
                                         refresh, initial, local, more_paths, group)
            request.registration = ctypes.pointer(registration)
        request.changes = array
        request.change_count = len(changes)
        request.if_version = _bytes(if_version)
        request.flags = _abi.IGNORE_NOT_OWNER if ignore_not_owner else 0
        request.reg = reg
        if timeout is not None:
            request.timeout_ms = _milliseconds(timeout)
        id = ctypes.c_uint64()
        self._call(lib.ydbx_start, ctypes.byref(request), ctypes.byref(id))
        return id.value

    def cancel(self, id):
        """Drop a call that waits for its reply, and tell the hub."""
        self._call(lib.ydbx_cancel, id)

    def poll(self, timeout=0.0):
        """What arrived that no call was waiting for. Wait up to `timeout` seconds."""
        deadline = time.monotonic() + _milliseconds(timeout) / 1000
        while True:
            # in slices, so Python can handle Ctrl-C during a long wait
            left = max(0.0, deadline - time.monotonic())
            events = self._result(lib.ydbx_poll, _abi.ydbx_events, lib.ydbx_events_free,
                                  self._events, int(min(left, 0.2) * 1000))
            if events or left <= 0:
                return events

    @staticmethod
    def _events(found):
        return [
            Event(_KINDS[e.kind], e.reg, e.id, e.timeout_ms, _text(getattr(e, "from")),
                  _text(e.datastore), _text(e.path), _text(e.yaml), _text(e.code),
                  _text(e.message), Peer._reply(e.reply),
                  _OWNER_STATES[e.state],
                  bool(e.more),
                  [Delta(_DELTA_OPS[d.op], _text(d.path), _text(d.old_yaml),
                         _text(d.new_yaml)) for d in e.deltas[:e.delta_count]],
                  bool(e.back),
                  [RestoreFailure(f.reg, _text(f.datastore), _text(f.path),
                                  _text(f.code), _text(f.message))
                   for f in e.failures[:e.failure_count]],
                  [_text(w) for w in e.warnings[:e.warning_count]],
                  bool(e.initial),
                  [_text(w) for w in e.paths[:e.path_count]])
            for e in found.items[:found.count]
        ]

    @staticmethod
    def _reply(pointer):
        if not pointer:
            return None
        r = ctypes.cast(pointer, ctypes.POINTER(_abi.ydbx_reply)).contents
        return Reply(
            _error(r.error.contents) if r.status else None,
            _content(r.content.contents) if r.content else None,
            _text(r.yaml),
            _peers(r.peers.contents) if r.peers else None)
