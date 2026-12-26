"""The C ABI of `ydbx/include/ydbx.h`, declared for `ctypes`."""

import ctypes
import ctypes.util
import os
from ctypes import POINTER, c_char_p, c_int, c_size_t, c_uint, c_uint32, c_uint64, c_void_p

ABI_VERSION = 17
IGNORE_NOT_OWNER = 1
ROLE_SUBSCRIBER = 1
ROLE_OWNER = 2
HANDLE_CALL = 1
HANDLE_CHECK = 2
REG_NO_LOCAL = 2
REG_NO_INITIAL = 4


class ydbx_registration(ctypes.Structure):
    _fields_ = [("roles", c_uint32), ("handles", c_uint32), ("priority", ctypes.c_int64),
                ("on_lost", c_char_p), ("flags", c_uint32), ("refresh_ms", c_uint64),
                ("more_paths", POINTER(c_char_p)), ("more_path_count", c_size_t),
                ("group", c_char_p)]


class ydbx_edit_entry(ctypes.Structure):
    _fields_ = [("op", c_int), ("path", c_char_p), ("yaml", c_char_p)]


class ydbx_options(ctypes.Structure):
    _fields_ = [("name", c_char_p),
                ("lease_ms", c_uint64), ("connect_timeout_ms", c_uint32),
                ("max_frame", c_size_t), ("reconnect", c_int),
                ("send_queue", c_size_t)]


class ydbx_error(ctypes.Structure):
    _fields_ = [("status", c_int), ("code", c_char_p), ("message", c_char_p),
                ("error_tag", c_char_p), ("error_app_tag", c_char_p),
                ("error_path", c_char_p)]


class ydbx_content(ctypes.Structure):
    _fields_ = [("yaml", c_char_p), ("stale", POINTER(c_char_p)),
                ("stale_count", c_size_t), ("version", c_char_p),
                ("unrefreshed", POINTER(c_char_p)), ("unrefreshed_count", c_size_t)]


class ydbx_delta(ctypes.Structure):
    _fields_ = [("op", c_int), ("path", c_char_p), ("old_yaml", c_char_p),
                ("new_yaml", c_char_p)]


class ydbx_trees(ctypes.Structure):
    _fields_ = [("old_yaml", c_char_p), ("new_yaml", c_char_p)]


class ydbx_restore_failure(ctypes.Structure):
    _fields_ = [("reg", c_uint64), ("datastore", c_char_p), ("path", c_char_p),
                ("code", c_char_p), ("message", c_char_p)]


class ydbx_event(ctypes.Structure):
    _fields_ = [("kind", c_int), ("reg", c_uint64), ("id", c_uint64),
                ("timeout_ms", c_uint64), ("from", c_char_p), ("datastore", c_char_p),
                ("path", c_char_p), ("yaml", c_char_p), ("code", c_char_p),
                ("message", c_char_p), ("reply", c_void_p), ("state", c_int),
                ("more", c_int),
                ("deltas", POINTER(ydbx_delta)), ("delta_count", c_size_t),
                ("back", c_int),
                ("failures", POINTER(ydbx_restore_failure)), ("failure_count", c_size_t),
                ("warnings", POINTER(c_char_p)), ("warning_count", c_size_t),
                ("initial", c_int), ("paths", POINTER(c_char_p)), ("path_count", c_size_t)]


class ydbx_request(ctypes.Structure):
    _fields_ = [("kind", c_int), ("datastore", c_char_p), ("path", c_char_p),
                ("yaml", c_char_p), ("name", c_char_p),
                ("registration", POINTER(ydbx_registration)),
                ("edits", POINTER(ydbx_edit_entry)),
                ("edit_count", c_size_t), ("if_version", c_char_p), ("flags", c_uint),
                ("reg", c_uint64), ("timeout_ms", c_uint64),
                # the callback of ydbx_serve: the package does not use it
                ("callback", c_void_p), ("arg", c_void_p)]


class ydbx_events(ctypes.Structure):
    _fields_ = [("items", POINTER(ydbx_event)), ("count", c_size_t)]


class ydbx_datastore(ctypes.Structure):
    _fields_ = [("name", c_char_p), ("schema", c_char_p),
                ("content", c_char_p), ("config_from", c_char_p),
                ("message_defaults", c_char_p), ("commit_to", c_char_p)]


class ydbx_datastores(ctypes.Structure):
    _fields_ = [("items", POINTER(ydbx_datastore)), ("count", c_size_t)]


class ydbx_pair(ctypes.Structure):
    _fields_ = [("name", c_char_p), ("value", c_char_p)]


class ydbx_registration_summary(ctypes.Structure):
    _fields_ = [("reg", c_uint64), ("datastore", c_char_p), ("paths", POINTER(c_char_p)),
                ("path_count", c_size_t), ("roles", c_uint32), ("handles", c_uint32),
                ("priority", ctypes.c_int64), ("refresh_ms", c_uint64)]


class ydbx_peer_summary(ctypes.Structure):
    _fields_ = [("id", c_char_p), ("name", c_char_p), ("transport", c_char_p),
                ("info", POINTER(ydbx_pair)), ("info_count", c_size_t),
                ("registrations", POINTER(ydbx_registration_summary)),
                ("registration_count", c_size_t)]


class ydbx_peers(ctypes.Structure):
    _fields_ = [("items", POINTER(ydbx_peer_summary)), ("count", c_size_t)]


class ydbx_reply(ctypes.Structure):
    _fields_ = [("status", c_int), ("answer", c_int), ("error", POINTER(ydbx_error)),
                ("content", POINTER(ydbx_content)), ("yaml", c_char_p),
                ("peers", POINTER(ydbx_peers))]


STRUCTS = [ydbx_registration, ydbx_request, ydbx_reply, ydbx_edit_entry, ydbx_options, ydbx_error, ydbx_content, ydbx_delta, ydbx_trees, ydbx_restore_failure, ydbx_event, ydbx_events,
           ydbx_datastore, ydbx_datastores, ydbx_pair, ydbx_registration_summary,
           ydbx_peer_summary, ydbx_peers]


def _load():
    name = (os.environ.get("YDBX_LIBRARY") or ctypes.util.find_library("ydbx")
            or "libydbx.so")
    library = ctypes.CDLL(name)
    version = library.ydbx_abi_version
    version.restype, version.argtypes = c_uint32, []
    if version() != ABI_VERSION:
        raise ImportError(f"{name} has ABI version {version()}, not {ABI_VERSION}")
    return library


lib = _load()

_P = c_void_p  # ydbx_peer *
_S = c_char_p
_OUT = POINTER


def _declare(name, restype, *argtypes):
    function = getattr(lib, name)
    function.restype, function.argtypes = restype, list(argtypes)


# the functions that return a status
for _name, _args in {
    "ydbx_connect": (_S, POINTER(ydbx_options), _OUT(c_void_p)),
    "ydbx_get_datastores": (_P, _OUT(POINTER(ydbx_datastores))),
    "ydbx_list_peers": (_P, _S, _OUT(POINTER(ydbx_peers))),
    "ydbx_register": (_P, _S, _S, POINTER(ydbx_registration), _OUT(c_uint64)),
    "ydbx_unregister": (_P, c_uint64),
    "ydbx_lock": (_P, _S),
    "ydbx_unlock": (_P, _S),
    "ydbx_commit": (_P, _S),
    "ydbx_commit_within": (_P, _S, c_uint64),
    "ydbx_discard": (_P, _S),
    "ydbx_validate": (_P, _S),
    "ydbx_merge": (_P, _S, _S, _S, c_uint),
    "ydbx_delete": (_P, _S, _S),
    "ydbx_remove": (_P, _S, _S),
    "ydbx_edit": (_P, _S, POINTER(ydbx_edit_entry), c_size_t, _S, c_uint),
    "ydbx_edit_within": (_P, _S, POINTER(ydbx_edit_entry), c_size_t, _S, c_uint, c_uint64),
    "ydbx_get": (_P, _S, _S, _OUT(POINTER(ydbx_content))),
    "ydbx_get_within": (_P, _S, _S, c_uint64, _OUT(POINTER(ydbx_content))),
    "ydbx_event_send": (_P, _S, _S, _S),
    "ydbx_read": (_P, _S, _S, _OUT(POINTER(ydbx_content))),
    "ydbx_call": (_P, _S, _S, _S, c_uint64, _OUT(c_void_p)),
    "ydbx_respond": (_P, _S, c_uint64, _S),
    "ydbx_respond_error": (_P, _S, c_uint64, _S, _S),
    "ydbx_change_trees": (_P, _S, c_uint64, _OUT(POINTER(ydbx_trees))),
    "ydbx_poll": (_P, c_uint32, _OUT(POINTER(ydbx_events))),
    "ydbx_start": (_P, POINTER(ydbx_request), _OUT(c_uint64)),
    "ydbx_cancel": (_P, c_uint64),
}.items():
    _declare(_name, c_int, *_args)

_declare("ydbx_last_error", POINTER(ydbx_error))
_declare("ydbx_connected", c_int, _P)
_declare("ydbx_request_init", None, POINTER(ydbx_request), c_int)
_declare("ydbx_close", None, _P)
_declare("ydbx_id", _S, _P)
_declare("ydbx_hub_id", _S, _P)
_declare("ydbx_lease_ms", c_uint64, _P)
_declare("ydbx_fd", c_int, _P)
_declare("ydbx_content_free", None, POINTER(ydbx_content))
_declare("ydbx_trees_free", None, POINTER(ydbx_trees))
_declare("ydbx_events_free", None, POINTER(ydbx_events))
_declare("ydbx_datastores_free", None, POINTER(ydbx_datastores))
_declare("ydbx_peers_free", None, POINTER(ydbx_peers))
_declare("ydbx_string_free", None, c_void_p)
