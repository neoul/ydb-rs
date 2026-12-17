# YANG 1.0 / 1.1 vs. ydb-rs

RFC 6020 (YANG 1.0) → RFC 7950 (YANG 1.1). This document lists every change
RFC 7950 §1.1 ("Summary of Changes from RFC 6020") and compares each with what
ydb-rs does. Local copies of the RFCs are in
[`standards/`](standards/README.md).

**How the facts were established.** The 35 changes come from `standards/rfc7950.txt` §1.1,
read in full. The tests of the version rules are in `ydb/tests/schema_rules.rs`. Not read for
this document: RFC 7950 §7.2 to §9.6 beyond §9.9.2 and §6.4.1, and RFC 6020 in full.

## Summary

`yang-version` is read (`ModuleInfo.version`). A rule of the version that a module breaks is a
`Conformance` warning: a strict load fails, and `set_lenient_schema(true)` keeps the warning
and loads. "Remaining work" lists what is partial or missing.

## The 35 changes

Letters follow the order in RFC 7950 §1.1. Section numbers are the ones the RFC gives.

### Changes that are not backward compatible with YANG 1

| | RFC 7950 says | ydb-rs | Evidence |
|---|---|---|---|
| a | Escape rules in double-quoted strings changed; sequences now illegal must be rewritten (§6.1.3) | A `Conformance` warning in a 1.1 module. A 1.0 module keeps the two characters of an unknown escape. |
| b | An unquoted string cannot contain `'` or `"` (§6.1.3) | A `Conformance` warning in a 1.1 module |
| c | `when` and `if-feature` are illegal on list keys | Checked, also on a key leaf of a grouping that the list uses, and `when` on that `uses` (§7.8.2, §7.20.2, §7.21.5). Only the groupings of the same module are followed. |
| d | Legal characters in a module defined (§6) | A `Conformance` warning in a 1.1 module |
| e | Noncharacters are illegal in type `string` | A 1.1 `string` leaf refuses noncharacters in data |

### Additional changes

| | RFC 7950 says | ydb-rs |
|---|---|---|
| f | Version is now `1.1` instead of `1` | Supported. Only `1` and `1.1` are accepted. |
| g | `yang-version` is mandatory in 1.1 | Supported. A 1.1 construct in a module without `yang-version 1.1` is reported. |
| h | `if-feature` takes a boolean expression over feature names | Supported (`set_features`) |
| i | `if-feature` allowed in `bit`, `enum`, `identity` | Supported |
| j | `if-feature` allowed in `refine` | Supported. It adds to the `if-feature` of the target node (§7.13.2). |
| k | `choice` as a shorthand `case` (§7.9.2) | Supported |
| l | `modifier` in `pattern` (§9.4.6) | Supported (`invert-match`) |
| m | `must` allowed in `input`, `output`, `notification` | Supported. `SchemaSet` checks `must` in the messages of operations ([call-event-design.md](call-event-design.md)). |
| n | `require-instance` allowed in leafref | Supported |
| o | `description` and `reference` allowed in `import`, `include` | Supported |
| p | Imports of multiple revisions of a module | Not implemented. Modules are keyed by name only. An import of a revision that is not the loaded one gives the warning `RevisionNotLoaded`. |
| q | `augment` may add conditionally mandatory nodes (§7.17) | Supported. `validate()` uses `when` for the RFC 7950 §8.1 exemption. |
| r | New XPath functions (§10) | Supported (`SchemaSet::xpath`) |
| s | XPath context tree clarified (§6.4.1) | Supported ([xpath-design.md](xpath-design.md)) |
| t | String value of identityref in XPath (§9.10) | Supported ([xpath-design.md](xpath-design.md)) |
| u | Unprefixed names in leafrefs in typedefs (§6.4.1, §9.9.2) | Supported. An unprefixed name is in the module of the leaf. A prefix names a module through the imports of the module that the typedef is in (`ydb/tests/leafref_paths.rs`). |
| v | Identities from multiple bases (§7.18, §9.10) | Supported. Several `base` statements in an `identity` or an `identityref` are reported in a 1.0 module (RFC 6020 §9.10.2). |
| w | Enumerations and bits can be subtyped (§9.6, §9.7) | Partial. A derived `enum` or `bit` list must be a subset of the base. The check compares names, not `value`. |
| x | Leaf-lists can have defaults (§7.7.2) | Supported |
| y | Non-unique values allowed in non-configuration leaf-lists (§7.7) | Not implemented. A leaf-list is stored as a set without duplicates. |
| z | Case-sensitive grammar (RFC 7405) | Supported |
| aa | Module advertisement changed (§5.6.4) | N/A (NETCONF server behaviour) |
| bb | Submodule scoping: a submodule sees all submodules of its module without `include` | Supported. Includes are followed transitively. |
| cc | New statement `action` | Supported |
| dd | Notifications tied to data nodes | Supported |
| ee | New statement `anydata` (§7.10) | Supported |
| ff | `empty` and `leafref` allowed in unions | Reported in a 1.0 module |
| gg | `empty` allowed in a key | Reported in a 1.0 module |
| hh | Identifiers may start with `xml` | Supported. The `xml` prefix is illegal in 1.0, in each argument that RFC 6020 §12 calls an identifier or a prefix: also `module`, `prefix`, `bit` and `argument`. |

### NETCONF mapping

| | RFC 7950 says | Status |
|---|---|---|
| ii | A server advertises 1.1 modules via `ietf-yang-library` (RFC 7895) instead of listing capabilities in `<hello>` | N/A |

## Coexistence rules (RFC 7950 §12)

The include and import rules of §12 are checked (`ydb/tests/schema_rules.rs`). `yang-version`
absent or `1` means YANG 1 (§7.1.2).

## Notes

**What aa and ii are.** RFC 7950 §5.6.4: a NETCONF server announces the modules it
implements through the YANG module `ietf-yang-library`. ydb-rs is not a NETCONF server.

**One revision per module.** RFC 7950 §5.6.5: a server MUST NOT implement more than one
revision of a module. This agrees with ydb-rs keying implemented modules by name. It does not
excuse change p, which is about import by revision.

## Remaining work

- p: import of multiple revisions of a module. A module that imports a revision gets the
  revision that was loaded first, with the warning `RevisionNotLoaded`. RFC 7950 §5.6.5
  allows one implemented revision, but more than one revision of a module that is only
  imported (RFC 8525 `import-only-module`).
- j, w: see the table.
- c: a key leaf in a grouping of another module (`uses p:g`) is not checked.
- y: non-unique values in non-configuration leaf-lists.
- How RFC 8528 (schema mount) fits the one-revision rule of §5.6.5 was not read in detail.
