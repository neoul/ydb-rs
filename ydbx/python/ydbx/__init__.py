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

__all__ = ["Peer", "Change", "Content", "Event", "Datastore", "PeerSummary", "YdbxError",
           "Remote", "Timeout", "NotConnected", "Invalid", "Failed", "Panic"]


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


# in the order of `ydbx_status`, from 1
_ERRORS = [Remote, Timeout, NotConnected, Invalid, Failed, Panic]


def _text(pointer):
    return None if pointer is None else pointer.decode("utf-8")


def _check(status):
    if status == 0:
        return
    error = lib.ydbx_last_error().contents
    raise _ERRORS[status - 1](
        _text(error.message), _text(error.code), _text(error.error_tag),
        _text(error.error_app_tag), _text(error.error_path))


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
    """One change of an `edit`: merge, replace, create, delete or remove."""

    op: str
    path: str
    yaml: Optional[str] = None


_OPS = ["merge", "replace", "create", "delete", "remove"]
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


# in the order of `ydbx_event_kind`
_KINDS = ["change", "event", "stale", "synced", "call", "cancelled", "error"]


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
                 connect_timeout=5.0, max_frame=0):
        self._peer = None
        name_bytes = _bytes(name)  # alive until the call returns
        options = _abi.ydbx_options(
            name_bytes, provider, consumer, lease_ms, _milliseconds(connect_timeout),
            max_frame)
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

    def peers(self, name=None):
        def convert(found):
            return [
                PeerSummary(
                    _text(p.id), _text(p.name), [_text(r) for r in p.roles[:p.role_count]],
                    _text(p.transport),
                    {_text(i.name): _text(i.value) for i in p.info[:p.info_count]})
                for p in found.items[:found.count]
            ]

        return self._result(lib.ydbx_list_peers, _abi.ydbx_peers, lib.ydbx_peers_free,
                            convert, _bytes(name))

    def claim(self, datastore, path, priority=0, on_lost="stale"):
        self._call(lib.ydbx_claim, _bytes(datastore), _bytes(path), priority,
                   _index(_ON_LOST, on_lost, "on_lost"))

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
        array = (_abi.ydbx_change * len(changes))(*(
            _abi.ydbx_change(_index(_OPS, c.op, "edit operation"), _bytes(c.path),
                             _bytes(c.yaml))
            for c in changes))
        self._call(lib.ydbx_edit, _bytes(datastore), array, len(changes),
                   _bytes(if_version),
                   _abi.IGNORE_NOT_OWNER if ignore_not_owner else 0)

    def get(self, datastore, path):
        def convert(found):
            return Content(_text(found.yaml),
                           [_text(s) for s in found.stale[:found.stale_count]],
                           _text(found.version))

        return self._result(lib.ydbx_get, _abi.ydbx_content, lib.ydbx_content_free,
                            convert, _bytes(datastore), _bytes(path))

    def event(self, datastore, path, yaml):
        self._call(lib.ydbx_event_send, _bytes(datastore), _bytes(path), _bytes(yaml))

    def subscribe(self, datastore, pattern, initial=True):
        sub = ctypes.c_uint64()
        self._call(lib.ydbx_subscribe, _bytes(datastore), _bytes(pattern), initial,
                   ctypes.byref(sub))
        return sub.value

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
                  _text(e.message))
            for e in found.items[:found.count]
        ]
