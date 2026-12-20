"""A peer of the ydb hub, on `libydbx` (docs/ffi-design.md).

The library is the file of the environment variable `YDBX_LIBRARY`, or the one that the
system finds. Data is YAML text. One thread uses a `Peer` at a time.

    with ydbx.Peer("unix-abstract://yhub", "app") as peer:
        peer.claim("main", "/x")
        peer.merge("main", "/x/y", "1")
        print(peer.get("main", "/x").yaml)
"""

import ctypes
import time
from dataclasses import dataclass
from typing import Dict, List, Optional

from . import _abi
from ._abi import lib

__all__ = ["Peer", "Change", "Content", "Event", "Reply", "Datastore", "PeerSummary", "YdbxError",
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


def _peers(found):
    return [
        PeerSummary(
            _text(p.id), _text(p.name), [_text(r) for r in p.roles[:p.role_count]],
            _text(p.transport),
            {_text(i.name): _text(i.value) for i in p.info[:p.info_count]})
        for p in found.items[:found.count]
    ]


# in the order of `ydbx_event_kind`
_KINDS = ["change", "event", "stale", "synced", "call", "cancelled", "error", "reply",
          "lost", "connected", "owner", "refresh"]
# in the order of `ydbx_request_kind`
_REQUESTS = ["claim", "unclaim", "lock", "unlock", "commit", "discard", "validate", "edit",
             "event", "subscribe", "unsubscribe", "get", "call", "list_peers"]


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
class Event:
    """What arrived. `kind` says which fields are set (`ydbx_event_kind` of `ydbx.h`).
    `sender` is the `from` of a call."""

    kind: str
    sub: int = 0
    id: int = 0
    timeout_ms: int = 0
    sender: Optional[str] = None
    datastore: Optional[str] = None
    path: Optional[str] = None
    yaml: Optional[str] = None
    code: Optional[str] = None
    message: Optional[str] = None
    reply: Optional[Reply] = None
    owner: bool = False
    more: bool = False


@dataclass
class Datastore:
    name: str
    write_permission: str
    schema: Optional[str]
    content: str
    config_from: Optional[str]
    message_defaults: str
    commit_to: Optional[str]


@dataclass
class PeerSummary:
    id: str
    name: str
    roles: List[str]
    transport: str
    info: Dict[str, str]


class Peer:
    """A connection to the hub. Close it, or use it as a context manager."""

    def __init__(self, addr, name="python", *, provider=True, consumer=True, lease_ms=0,
                 connect_timeout=5.0, max_frame=0, reconnect=False, send_queue=0):
        """With `reconnect`, the peer connects again after the connection is lost. It
        claims and subscribes again, and writes the data of its claims again from its
        local data. `poll` gives the events "lost" and "connected". `send_queue` is the
        most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit
        raises `QueueFull`."""
        self._peer = None
        name_bytes = _bytes(name)  # alive until the call returns
        options = _abi.ydbx_options(
            name_bytes, provider, consumer, lease_ms, _milliseconds(connect_timeout),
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

    def claim(self, datastore, path, priority=0, on_lost="stale", preempt=True):
        """Own the data under `path`. With `preempt=False`, the claim that the peer makes
        again after a loss does not take the path from an owner that is alive. An event
        of kind `"owner"` tells the state. A hub that started a short time ago follows
        the priority (`YDBX_NO_PREEMPT` of `ydbx.h`)."""
        self._call(lib.ydbx_claim, _bytes(datastore), _bytes(path), priority,
                   _index(_ON_LOST, on_lost, "on_lost"), 0 if preempt else _abi.NO_PREEMPT)

    def claim_refresh(self, datastore, path, priority=0, on_lost="stale", preempt=True,
                      every=1.0):
        """`claim`, and a get of the data asks this peer for fresh data first, at most
        once in `every` seconds. An event of kind `"refresh"` asks: write the data, then
        answer with `respond(event)` or `respond_error` (docs/pull-read-design.md)."""
        self._call(lib.ydbx_claim_refresh, _bytes(datastore), _bytes(path), priority,
                   _index(_ON_LOST, on_lost, "on_lost"), 0 if preempt else _abi.NO_PREEMPT,
                   _milliseconds(every))

    def unclaim(self, datastore, path):
        self._call(lib.ydbx_unclaim, _bytes(datastore), _bytes(path))

    def lock(self, datastore):
        self._call(lib.ydbx_lock, _bytes(datastore))

    def unlock(self, datastore):
        self._call(lib.ydbx_unlock, _bytes(datastore))

    def commit(self, candidate):
        self._call(lib.ydbx_commit, _bytes(candidate))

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

    def edit(self, datastore, changes, if_version=None, ignore_not_owner=False):
        """All `changes` apply, or none. With `if_version`, only at that version."""
        array = _changes(changes)
        self._call(lib.ydbx_edit, _bytes(datastore), array, len(changes),
                   _bytes(if_version),
                   _abi.IGNORE_NOT_OWNER if ignore_not_owner else 0)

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

    def subscribe(self, datastore, pattern, initial=True, local=False):
        """With `initial`, the content of now comes first. With `local`, the peer also
        keeps what the pattern matches, for `read()`. The content of now always comes
        first then."""
        flags = (0 if initial else _abi.NO_INITIAL) | (_abi.LOCAL if local else 0)
        sub = ctypes.c_uint64()
        self._call(lib.ydbx_subscribe, _bytes(datastore), _bytes(pattern), flags,
                   ctypes.byref(sub))
        return sub.value

    def read(self, datastore, path):
        """The data that the peer keeps at `path`. No message goes to the hub. It is
        `Invalid` if no local subscription has the path."""
        return self._result(lib.ydbx_read, _abi.ydbx_content, lib.ydbx_content_free,
                            _content, _bytes(datastore), _bytes(path))

    def unsubscribe(self, sub):
        self._call(lib.ydbx_unsubscribe, sub)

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

    def respond(self, call, yaml=None):
        self._call(lib.ydbx_respond, _bytes(call.sender), call.id, _bytes(yaml))

    def respond_error(self, call, code, message):
        self._call(lib.ydbx_respond_error, _bytes(call.sender), call.id, _bytes(code),
                   _bytes(message))

    def start(self, kind, datastore=None, path=None, *, yaml=None, name=None,
              priority=0, on_lost="stale", changes=(), if_version=None,
              ignore_not_owner=False, initial=True, local=False, sub=0, timeout=5.0,
              preempt=True, refresh=None):
        """Send a request and return its id at once. `kind` is the name of a method
        (`"get"`, `"call"`, ...), and `path` is the pattern of `"subscribe"`. The reply
        is an event of kind `"reply"` from `poll()`."""
        number = _index(_REQUESTS, kind, "request")
        array = _changes(changes)
        request = _abi.ydbx_request()
        lib.ydbx_request_init(ctypes.byref(request), number)
        request.datastore = _bytes(datastore)
        request.path = _bytes(path)
        request.yaml = _bytes(yaml)
        request.name = _bytes(name)
        request.priority = priority
        request.on_lost = _index(_ON_LOST, on_lost, "on_lost")
        request.changes = array
        request.change_count = len(changes)
        request.if_version = _bytes(if_version)
        request.flags = ((_abi.IGNORE_NOT_OWNER if ignore_not_owner else 0)
                         | (_abi.LOCAL if local else 0)
                         | (0 if initial else _abi.NO_INITIAL)
                         | (0 if preempt else _abi.NO_PREEMPT))
        request.sub = sub
        request.timeout_ms = _milliseconds(timeout)
        if refresh is not None and refresh <= 0:
            raise Invalid("refresh must be more than 0, or None for no refresh")
        request.refresh_ms = 0 if refresh is None else max(1, _milliseconds(refresh))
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
            Event(_KINDS[e.kind], e.sub, e.id, e.timeout_ms, _text(getattr(e, "from")),
                  _text(e.datastore), _text(e.path), _text(e.yaml), _text(e.code),
                  _text(e.message), Peer._reply(e.reply), bool(e.owner), bool(e.more))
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
