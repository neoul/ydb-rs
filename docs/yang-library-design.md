# The YANG library of the hub

Status: built (2026-12-19). The owner chose approach B on 2026-12-19.

## Intent

A protocol daemon, for example `netconfd`, needs the YANG modules of the datastores of the hub.
It needs their names, revisions and namespaces to write XML. It needs their text to give them
to its clients. NETCONF gives the module list (RFC 8525 §3, RFC 7950 §5.6.4) and the text of
each module (RFC 6022 §3.1).

The hub loads the modules from files (`--schema`,
[schema-datastore-design.md](schema-datastore-design.md)). So the hub is the one source. This
document adds two operations. With them, a peer gets the module list and the text of each
module from the hub.

`netconfd` is the first user. Its design is in
[hub-design.md](https://github.com/neoul/ydb-netconf/blob/main/docs/hub-design.md) of
ydb-netconf. `gnmid` and `restconfd` can use the same operations later.

## Approaches

| | The daemon gets the modules | For | Against |
|---|---|---|---|
| A | from its own files, with the same options as `yhub` | no change of ydb-rs | The files of the daemon and of the hub can differ, and nothing finds it. |
| **B (owner)** | from the hub, with the operations `get_library` and `get_module` | one source. The same list serves NETCONF, gNMI and RESTCONF. | two operations in the hub and in `Peer` |
| C | from the schema subset, with a namespace added ([peer-schema-design.md](peer-schema-design.md)) | a small change | Only a subscription gets a subset. No text, so `<get-schema>` still needs A or B. |
| D (deferred, owner 2026-12-20) | as a compiled `SchemaSet`, sent with serde | The daemon does not compile. | The internal types of ydb-rs become the wire format, so the hub and the daemon need the same ydb-rs. A compiled `Regex` has no serde. A shared part (`Arc`) arrives as separate copies. No text, so `<get-schema>` still needs B. |

B sends the text and each daemon compiles its own `SchemaSet`. The text is the standard form
of YANG, so it does not depend on the version of ydb-rs, and it also answers `<get-schema>`.

[peer-schema-design.md](peer-schema-design.md) does not give YANG to each daemon, because a
daemon that only writes data does not need it. A protocol daemon is different. It must give
the modules to its clients.

## The rules of the standards

- RFC 8525 §2, §3: a datastore has a datastore schema. A schema is a set of modules. Each
  module has a name, a revision if it has one, a namespace, its submodules, its features and
  the modules that deviate it. The modules that are only imported are listed apart. The
  `content-id` changes when the library changes.
- RFC 7950 §5.6.4: a NETCONF server announces the modules that it implements. Its `<hello>`
  has the capability `yang-library` with a `module-set-id`.
- RFC 7950 §5.6.5: a module is implemented if the server implements its data nodes, RPCs,
  actions and notifications. A module that is only imported is not.
- RFC 6022 §2.1.3, §3.1: `<get-schema>` gives the text of a module or of a submodule by its
  identifier and version. The version is the newest revision. An unknown schema gives
  `invalid-value`.

Not read: RFC 8525 §4 (the YANG module) and §5 to §7. RFC 6022 §2.1.1, §2.1.2, §2.1.4, §2.1.5,
§4 and §5 to §9.

## Design

### The operation `get_library`

| `op` | Parameters | `id` | Answer from | `write_permission` |
|---|---|---|---|---|
| `get_library` | none | needed | hub | no datastore |
| `get_module` | `name`, `revision` | needed | hub | no datastore |

```yaml
type: request
id: 3
op: get_library
```

```yaml
type: reply
id: 3
status: ok
payload:
  content_id: 9f2c51e0a1b2c3d4
  schemas:
    - name: device
      modules:
        - name: ietf-interfaces
          revision: 2018-02-20
          namespace: urn:ietf:params:xml:ns:yang:ietf-interfaces
          features: [arbitrary-names, pre-provisioning, if-mib]
        - name: ietf-ip
          revision: 2018-02-22
          namespace: urn:ietf:params:xml:ns:yang:ietf-ip
          features: [ipv4-non-contiguous-netmasks, ipv6-privacy-autoconf]
      import_only:
        - name: ietf-yang-types
          revision: 2013-07-15
          namespace: urn:ietf:params:xml:ns:yang:ietf-yang-types
  datastores:
    - {name: running, schema: device}
    - {name: operational, schema: device}
    - {name: scratch}
```

- `schemas` has one entry for each `--schema NAME`. The name is the name of RFC 8525.
- `modules` lists the modules that the files of `--schema` name. They are implemented
  (RFC 7950 §5.6.5).
- `import_only` lists the modules that the hub loaded only for an `import`.
- A module has `revision` if it has a `revision` statement. It has `submodules` (each with
  `name` and `revision`), `features` and `deviations` if they are not empty. `features` lists
  the features that are on. The hub turns all of them on. `deviations` lists the implemented
  modules that deviate this module. A module of `import_only` has no `features` and no
  `deviations`, as in RFC 8525 §3.
- `datastores` lists each datastore of the hub. A datastore without a schema has no `schema`.
- `content_id` is the digest of the text of `schemas` and `datastores` (FNV-1a, 64 bits, 16
  hexadecimal digits), as the digest of a subset. The schemas of the hub do not change while
  it runs. So the `content_id` changes only at a start with other modules.

### The operation `get_module`

```yaml
type: request
id: 4
op: get_module
name: ietf-interfaces
revision: 2018-02-20
```

```yaml
type: reply
id: 4
status: ok
payload:
  name: ietf-interfaces
  revision: 2018-02-20
  text: |
    module ietf-interfaces {
      ...
```

- `name` is the name of a module or of a submodule of any schema. `revision` can be absent. A
  module without a revision is then found. If two schemas have two revisions of the name, a
  request without `revision` gets `bad_value`.
- `text` is the text of the file that the hub loaded, without a change. The hub keeps the
  text in memory when it loads the file. So the text is the text that the hub compiled, also
  if the file changes later. (My call.)
- If two schemas loaded different texts with the same name and revision, a request for that
  revision gets `bad_value`. None of the texts is the right one for both schemas.
- An unknown name or revision gets the code `bad_value` ([errors.md](errors.md)). Its tag is
  `invalid-value`, as RFC 6022 §3.1 asks.
- The text is a scalar. "Content in parts" ([ipc-design.md](ipc-design.md)) does not split a
  scalar. A module larger than `max_frame` gets an error (see "Remaining work").

### Peer

- `Request::GetLibrary` and `Request::GetModule { name, revision }` for `Peer::start`.
- `Answer::Library(Library)` and `Answer::Module(ModuleText)`.
- `Peer::get_library()` and `Peer::get_module(name, revision)` block, as the other functions with an
  answer.
- `Library { content_id, schemas: Vec<LibrarySchema>, datastores: Vec<LibraryDatastore> }`.
  `LibrarySchema { name, modules: Vec<LibraryModule>, import_only: Vec<LibraryModule> }`.
  `LibraryModule { name, revision, namespace, submodules: Vec<(String, Option<String>)>,
  features: Vec<String>, deviations: Vec<String> }`. `ModuleText { name, revision, text }`.

### SchemaSet

A peer compiles the modules that it got from the hub. It has no files.

- `SchemaSet::add_text(text)` keeps the text of a module or a submodule. `load_module(name)`
  and an `import` or `include` then find it. The order: a given text with the asked revision,
  a file with it, the newest given text, the newest file. A module without the asked revision
  then loads from texts as the hub loaded it from files.
- `SchemaSet::module_texts()` gives the text of each loaded module and submodule. The hub uses
  it for `get_module`.
- `ModuleInfo` gets `submodules`, `deviations` and `implemented`. The hub uses them for
  `get_library`.

### The copy of RFC 6022

`docs/standards/rfc6022.txt` of ydb-rs is a copy of the file of ydb-netconf, byte for byte, with
a row in `docs/standards/README.md`.

### C library and other languages

No change in this step. `ydbx` and the bindings do not get `get_library` and `get_module`.

## Tests

- `get_library`: a hub with two schemas and a datastore without a schema. The answer lists the
  modules, the import-only modules, the features, a submodule and a deviation. The
  `content_id` is the same for the same modules, and changes with other modules.
- `get_module`: the text of a module and of a submodule. A wrong name and a wrong revision get
  `bad_value`. A request without `revision` for a name with two revisions gets `bad_value`.
- `SchemaSet::add_text`: a schema from texts only compiles as from the files. A missing import
  fails with the error of a missing file.
- A peer compiles all modules of `get_library` with `get_module` and `add_text`. Its `SchemaSet`
  writes the same XML as one from the files.

## Remaining work

- O2: a module larger than `max_frame` cannot be sent. The default `max_frame` is 16 MiB.
- O3: `ydbx` and the bindings do not get `get_library` and `get_module`.
- O4: the `location` of RFC 8525 and RFC 6022 is not given. RFC 6022 §2.1.3 makes it an enum
  or a URI. The values of the enum are in RFC 6022 §5, which is not read.
- O5: the hub sends no notification when the library changes. It does not change while the hub
  runs. A new `content_id` comes only after a restart of the hub.
- O6: the sections of RFC 8525 and RFC 6022 in "The rules of the standards" that are not read.
- O7: the module that a `deviation` deviates is the module of the first node of its target
  path. A deviation of a node that an `augment` of another module adds is listed under the
  module of the first node, not under the module of the augment.
