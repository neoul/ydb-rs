"""Python interface of YAML DataBlock (ctypes binding to libydb.so).

    from ydb import Ydb

    db = Ydb("system")
    db.write("system:\\n  hostname: box\\n")
    db[".system.fan[0].speed"] = 100          # yq path (slash paths work too)
    db.get("/system/fan/0/speed")             # -> "100"
    db.to_python(".system")                   # -> {"fan": [{"speed": "100"}], ...}
    db.on_write(".system", lambda c: print(c))

The library is looked up in $YDB_LIBRARY, next to this package, then on the
system library path.
"""

from __future__ import annotations

import ctypes
import ctypes.util
import json
import os
from dataclasses import dataclass
from typing import Any, Callable, Iterator, Optional

__all__ = ["Ydb", "YdbError", "Change", "WALK_LEAF_ONLY", "WALK_VALUE_ONLY", "WALK_LEAF_FIRST"]

WALK_LEAF_ONLY = 1
WALK_VALUE_ONLY = 2
WALK_LEAF_FIRST = 4

_ERRORS = {
    1: "invalid argument", 2: "YAML error", 3: "path error", 4: "not found", 5: "type error",
    6: "I/O error", 7: "timeout", 8: "not connected", 9: "connection error", 10: "protocol error",
    11: "busy (re-entrant call)", 12: "internal error", 13: "invalid data",
    14: "YANG schema error", 15: "YANG module not found", 16: "path does not match the data",
}


class YdbError(Exception):
    """A libydb call failed. `code` is the ydb_res value."""

    def __init__(self, code: int, message: str):
        super().__init__(f"{message or _ERRORS.get(code, 'error')} (code {code})")
        self.code = code


@dataclass(frozen=True)
class Change:
    """One node-level change passed to write hooks."""

    op: str  # 'c' create, 'r' replace, 'd' delete
    path: str  # yq form, e.g. ".system.fan[0].speed"
    old: Optional[str]  # None for containers / creates
    new: Optional[str]  # None for containers / deletes

    def __str__(self) -> str:
        if self.op == "r":
            return f"r {self.path} = {self.new} (was {self.old})"
        if self.op == "c" and self.new is not None:
            return f"c {self.path} = {self.new}"
        return f"{self.op} {self.path}"


def _find_library() -> str:
    env = os.environ.get("YDB_LIBRARY")
    if env:
        return env
    here = os.path.dirname(os.path.abspath(__file__))
    for name in ("libydb.so", "libydb.so.0"):
        p = os.path.join(here, name)
        if os.path.exists(p):
            return p
    found = ctypes.util.find_library("ydb")
    return found or "libydb.so"


_lib = ctypes.CDLL(_find_library())

_c = ctypes.c_char_p
_p = ctypes.c_void_p
_i = ctypes.c_int
_sz = ctypes.POINTER(ctypes.c_size_t)

WRITE_HOOK = ctypes.CFUNCTYPE(None, _p, ctypes.c_char, _c, _c, _c)
READ_HOOK = ctypes.CFUNCTYPE(None, _p, _c, _p)
WALK_CB = ctypes.CFUNCTYPE(_i, _p, _c, _c)


def _fn(name: str, res, *args):
    f = getattr(_lib, name)
    f.restype = res
    f.argtypes = list(args)
    return f


_version = _fn("ydb_version", _c)
_last_error = _fn("ydb_last_error", _c)
_open = _fn("ydb_open", _p, _c)
_close = _fn("ydb_close", None, _p)
_id = _fn("ydb_id", _c, _p)
_set_id = _fn("ydb_set_id", _i, _p, _c)
_free = _fn("ydb_free", None, _p)
_write = _fn("ydb_write", _i, _p, _c)
_delete = _fn("ydb_delete", _i, _p, _c)
_load = _fn("ydb_load", _i, _p, _c)
_path_write = _fn("ydb_path_write", _i, _p, _c, _sz)
_set = _fn("ydb_set", _i, _p, _c, _c, _sz)
_write_at = _fn("ydb_write_at", _i, _p, _c, _c)
_write_json = _fn("ydb_write_json", _i, _p, _c, _c)
_remove = _fn("ydb_remove", _i, _p, _c, _sz)
_define_list = _fn("ydb_define_list", _i, _p, _c, _c, _i)
_define_leaf_list = _fn("ydb_define_leaf_list", _i, _p, _c, _i)
_load_yang = _fn("ydb_load_yang", _i, _p, _c)
_add_yang_path = _fn("ydb_add_yang_path", _i, _p, _c)
_set_strict = _fn("ydb_set_strict", _i, _p, _i)
_set_lenient_schema = _fn("ydb_set_lenient_schema", _i, _p, _i)
_validate = _fn("ydb_validate", _p, _p)
_schema_tree = _fn("ydb_schema_tree", _p, _p)
_clear = _fn("ydb_clear", _i, _p)
_get = _fn("ydb_get", _p, _p, _c)
_exists = _fn("ydb_exists", _i, _p, _c)
_dump = _fn("ydb_dump", _p, _p, _c)
_get_json = _fn("ydb_get_json", _p, _p, _c)
_query = _fn("ydb_query", _p, _p, _c)
_walk = _fn("ydb_walk", _i, _p, _c, _i, WALK_CB, _p)
_on_write = _fn("ydb_on_write", ctypes.c_uint64, _p, _c, WRITE_HOOK, _p)
_on_read = _fn("ydb_on_read", ctypes.c_uint64, _p, _c, READ_HOOK, _p)
_buf_write = _fn("ydb_buf_write", None, _p, _c)
_remove_hook = _fn("ydb_remove_hook", _i, _p, ctypes.c_uint64)
_connect = _fn("ydb_connect", _i, _p, _c, _c)
_disconnect = _fn("ydb_disconnect", _i, _p, _c)
_is_connected = _fn("ydb_is_connected", _i, _p)
_serve = _fn("ydb_serve", _i, _p, _i)
_fd = _fn("ydb_fd", _i, _p)
_flush = _fn("ydb_flush", _i, _p)
_sync = _fn("ydb_sync", _i, _p, _c)
_set_timeout = _fn("ydb_set_timeout", _i, _p, _i)
_whisper_write = _fn("ydb_whisper_write", _i, _p, _c)
_whisper_delete = _fn("ydb_whisper_delete", _i, _p, _c)


def _b(s: str) -> bytes:
    return s.encode("utf-8")


def _s(b: Optional[bytes]) -> Optional[str]:
    return None if b is None else b.decode("utf-8")


def _err() -> str:
    return _s(_last_error()) or ""


def _check(code: int) -> None:
    if code != 0:
        raise YdbError(code, _err())


def _take(ptr: Optional[int]) -> Optional[str]:
    if not ptr:
        return None
    try:
        return ctypes.string_at(ptr).decode("utf-8")
    finally:
        _free(ptr)


def _text(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if value is None:
        return ""
    return str(value)


def version() -> str:
    """Version of the loaded libydb."""
    return _s(_version()) or ""


class Ydb:
    """A YAML DataBlock instance.

    Paths are slash paths (``/a/b/0``) or yq-style expressions (``.a.b[0]``,
    ``.list[]``, ``..name``, ``.ifs[] | select(.name == "eth0")``).
    """

    def __init__(self, name: str = "ydb"):
        self._h = _open(_b(name))
        if not self._h:
            raise YdbError(1, _err())
        self._callbacks: dict[int, Any] = {}

    # -- lifecycle --------------------------------------------------------
    def close(self) -> None:
        if self._h:
            _close(self._h)
            self._h = None
            self._callbacks.clear()

    def __enter__(self) -> "Ydb":
        return self

    def __exit__(self, *exc) -> None:
        self.close()

    def __del__(self) -> None:
        try:
            self.close()
        except Exception:
            pass

    def _db(self):
        if not self._h:
            raise YdbError(1, "the Ydb instance is closed")
        return self._h

    @property
    def id(self) -> str:
        return _s(_id(self._db())) or ""

    @id.setter
    def id(self, value: str) -> None:
        _check(_set_id(self._db(), _b(value)))

    # -- writing ----------------------------------------------------------
    def write(self, yaml: str) -> None:
        """Merge YAML (``!ydb!delete`` removes a node)."""
        _check(_write(self._db(), _b(yaml)))

    def delete(self, yaml: str) -> None:
        """Delete what the YAML describes."""
        _check(_delete(self._db(), _b(yaml)))

    def load(self, file: str) -> None:
        _check(_load(self._db(), _b(os.fspath(file))))

    def write_path(self, assignment: str) -> int:
        """``/a/b=1`` or ``.a.b = 1`` (``.list[+] = {k: v}`` appends a map)."""
        n = ctypes.c_size_t(0)
        _check(_path_write(self._db(), _b(assignment), ctypes.byref(n)))
        return n.value

    def set(self, path: str, value: Any) -> int:
        """Set ``path`` to ``value``. dicts and lists are merged as a subtree;
        other values are stored as text. Returns the number of nodes written."""
        if isinstance(value, (dict, list, tuple)):
            _check(_write_json(self._db(), _b(path), _b(json.dumps(value))))
            return 1
        n = ctypes.c_size_t(0)
        _check(_set(self._db(), _b(path), _b(_text(value)), ctypes.byref(n)))
        return n.value

    def write_at(self, path: str, yaml: str) -> None:
        _check(_write_at(self._db(), _b(path), _b(yaml)))

    def define_list(self, path: str, keys, user_ordered: bool = False) -> None:
        """YANG: declare a keyed list at ``path``; ``keys`` is ``"name"`` or
        ``["prefix", "next-hop"]`` (key statement order). Entries are then
        merged by key and addressed as ``path[name=eth0]``."""
        ks = keys if isinstance(keys, str) else " ".join(keys)
        _check(_define_list(self._db(), _b(path), _b(ks), int(user_ordered)))

    def define_leaf_list(self, path: str, user_ordered: bool = False) -> None:
        """YANG: declare a leaf-list (unique values) at ``path``."""
        _check(_define_leaf_list(self._db(), _b(path), int(user_ordered)))

    def load_yang(self, file: str) -> None:
        """Load a YANG module; from now on writes are checked against it."""
        _check(_load_yang(self._db(), _b(os.fspath(file))))

    def add_yang_path(self, directory: str) -> None:
        _check(_add_yang_path(self._db(), _b(os.fspath(directory))))

    def set_strict(self, strict: bool) -> None:
        """Strict (default): reject data the modules do not define."""
        _check(_set_strict(self._db(), int(strict)))

    def set_lenient_schema(self, lenient: bool) -> None:
        """Default (False): load_yang fails (code 14) on an unresolved reference.
        True: the module loads anyway. Call before load_yang."""
        _check(_set_lenient_schema(self._db(), int(lenient)))

    def validate(self) -> list[tuple[str, str]]:
        """Whole-tree check: ``[(path, message), ...]``, empty when valid."""
        return [(i["path"], i["message"]) for i in json.loads(_take(_validate(self._db())) or "[]")]

    def schema_tree(self) -> Optional[str]:
        return _take(_schema_tree(self._db()))

    def remove(self, path: str) -> int:
        """Delete node(s) at ``path``; returns how many existed."""
        n = ctypes.c_size_t(0)
        _check(_remove(self._db(), _b(path), ctypes.byref(n)))
        return n.value

    def clear(self) -> None:
        _check(_clear(self._db()))

    # -- reading ----------------------------------------------------------
    def get(self, path: str, default: Optional[str] = None) -> Optional[str]:
        """The scalar at ``path`` (first match), or ``default``."""
        v = _take(_get(self._db(), _b(path)))
        return default if v is None else v

    def exists(self, path: str) -> bool:
        return bool(_exists(self._db(), _b(path)))

    def dump(self, path: str = "/") -> Optional[str]:
        """YAML of the subtree at ``path``."""
        return _take(_dump(self._db(), _b(path)))

    def to_python(self, path: str = "/") -> Any:
        """The subtree as dicts/lists/strings (None if missing)."""
        s = _take(_get_json(self._db(), _b(path)))
        return None if s is None else json.loads(s)

    def query(self, expr: str) -> list[tuple[str, Any]]:
        """Every match of an expression as ``(path, value)``."""
        s = _take(_query(self._db(), _b(expr)))
        if s is None:
            raise YdbError(3, _err())
        return [(m["path"], m["value"]) for m in json.loads(s)]

    def walk(self, path: str = "/", flags: int = 0) -> list[tuple[str, Optional[str]]]:
        """Descendants of ``path`` as ``(path, value)``; value is None for containers."""
        out: list[tuple[str, Optional[str]]] = []

        @WALK_CB
        def cb(_u, p, v):
            out.append((_s(p) or "", _s(v)))
            return 0

        _check(_walk(self._db(), _b(path), flags, cb, None))
        return out

    def __getitem__(self, path: str) -> str:
        v = self.get(path)
        if v is None:
            raise KeyError(path)
        return v

    def __setitem__(self, path: str, value: Any) -> None:
        self.set(path, value)

    def __delitem__(self, path: str) -> None:
        if self.remove(path) == 0:
            raise KeyError(path)

    def __contains__(self, path: str) -> bool:
        return self.exists(path)

    def __iter__(self) -> Iterator[tuple[str, Optional[str]]]:
        return iter(self.walk("/", WALK_VALUE_ONLY))

    def __str__(self) -> str:
        return self.dump("/") or ""

    # -- hooks (callbacks must not call back into this instance) ----------
    def on_write(self, path: str, fn: Callable[[Change], None]) -> int:
        """Call ``fn(Change)`` for every change at or below ``path``."""

        @WRITE_HOOK
        def hook(_u, op, p, old, new):
            fn(Change(op.decode(), _s(p) or "", _s(old), _s(new)))

        hid = _on_write(self._db(), _b(path), hook, None)
        if not hid:
            raise YdbError(1, _err())
        self._callbacks[hid] = hook
        return hid

    def on_read(self, path: str, fn: Callable[[str], Optional[str]]) -> int:
        """Before data at/around ``path`` is read, call ``fn(read_path)``; a
        returned YAML string (relative to ``path``) is merged first."""

        @READ_HOOK
        def hook(_u, p, out):
            y = fn(_s(p) or "")
            if y:
                _buf_write(out, _b(y))

        hid = _on_read(self._db(), _b(path), hook, None)
        if not hid:
            raise YdbError(1, _err())
        self._callbacks[hid] = hook
        return hid

    def remove_hook(self, hook_id: int) -> None:
        _check(_remove_hook(self._db(), hook_id))
        self._callbacks.pop(hook_id, None)

    # -- IPC --------------------------------------------------------------
    def connect(self, addr: str, flags: str = "sub") -> None:
        """``addr``: ``us:///path``, ``uss://name`` or ``tcp://host:port``;
        ``flags``: ``pub`` or ``sub`` plus ``:w`` / ``u`` / ``s``."""
        _check(_connect(self._db(), _b(addr), _b(flags)))

    def disconnect(self, addr: str) -> None:
        _check(_disconnect(self._db(), _b(addr)))

    @property
    def connected(self) -> bool:
        return bool(_is_connected(self._db()))

    def serve(self, timeout: Optional[float] = None) -> None:
        """Process IPC traffic, waiting up to ``timeout`` seconds (None: forever)."""
        ms = -1 if timeout is None else int(timeout * 1000)
        _check(_serve(self._db(), ms))

    def fileno(self) -> int:
        """Descriptor for select()/selectors: readable when serve() has work."""
        return _fd(self._db())

    def flush(self) -> None:
        _check(_flush(self._db()))

    def sync(self, path: str = "/") -> None:
        _check(_sync(self._db(), _b(path)))

    def set_timeout(self, seconds: float) -> None:
        _check(_set_timeout(self._db(), int(seconds * 1000)))

    def whisper_write(self, assignment: str) -> None:
        _check(_whisper_write(self._db(), _b(assignment)))

    def whisper_delete(self, path: str) -> None:
        _check(_whisper_delete(self._db(), _b(path)))
