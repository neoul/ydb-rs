# YANG 1.0 / 1.1 vs. ydb-rs

RFC 6020 (YANG 1.0) → RFC 7950 (YANG 1.1). This document lists every change
RFC 7950 §1.1 ("Summary of Changes from RFC 6020") and compares each with what
ydb-rs does today. Analysis date: 2026-12-08. The analysis describes the state before `yang-version` handling; see [Status after version rules](#status-after-version-rules). Local copies of the RFCs are in
[`standards/`](standards/README.md).

**How the facts were established**

- The 35 changes come from the primary text (`standards/rfc7950.txt` §1.1), read in full.
- "Code" means the source was read (file named). "Experiment" means it was run (see
  [Experiments](#experiments)). Entries with neither are marked **unchecked**.
- Not read: RFC 7950 §7.2–9.6 beyond §9.9.2 and §6.4.1, and RFC 6020 in full.
  Details inside those sections (for example exact range rules) are not covered here.

## Summary

ydb-rs **does not distinguish YANG versions**. `yang-version` is never read, so every
module is compiled as the union of 1.0 and 1.1 features. Most 1.1 *features* work;
the 1.1 *rules* (what became illegal, what became mandatory) are not enforced.

| Status | Count | Items |
|---|---|---|
| Supported | 11 | k l n o v x z cc dd ee hh |
| Partial or approximate | 3 | u w bb |
| Not implemented / ignored | 9 | f g h i j m p r y |
| Wrong result (bug) | 1 | q |
| 1.1 incompatible changes not enforced (b: only the 1.1 rule applies) | 5 | a b c d e |
| Unchecked | 2 | ff gg |
| Not applicable | 4 | s t aa ii |

## The 35 changes

Letters follow the order in RFC 7950 §1.1. Section numbers are the ones the RFC gives.

### Changes that are not backward compatible with YANG 1

| | RFC 7950 says | ydb-rs | Evidence |
|---|---|---|---|
| a | Escape rules in double-quoted strings changed; sequences now illegal must be rewritten (§6.1.3) | **Not enforced.** An unknown escape such as `\q` is kept as the two characters `\q`, for any version | Code: `parse.rs` `double_quoted`. Experiment 1 |
| b | An unquoted string cannot contain `'` or `"` (§6.1.3) | The 1.1 rule only: the lexer stops at a quote. A 1.0 module that has a quote inside an unquoted string fails with a syntax error | Code: `parse.rs` `unquoted` |
| c | `when` and `if-feature` are illegal on list keys | **Not checked** | Code: `compile.rs` reads `when` only as a flag |
| d | Legal characters in a module defined (§6) | **Not checked** | Code |
| e | Noncharacters are illegal in type `string` | **Not checked** | Code |

### Additional changes

| | RFC 7950 says | Status | ydb-rs |
|---|---|---|---|
| f | Version is now `1.1` instead of `1` | Not implemented | `yang-version` is not read. `yang-version 9.9;` loads without complaint (Experiment 2) |
| g | `yang-version` is mandatory in 1.1 | Not implemented | Not enforced |
| h | `if-feature` takes a boolean expression over feature names | Ignored | Every feature counts as on; `feature` statements are not read |
| i | `if-feature` allowed in `bit`, `enum`, `identity` | Ignored | as h |
| j | `if-feature` allowed in `refine` | Ignored | as h |
| k | `choice` as a shorthand `case` (§7.9.2) | Supported | Code: `compile.rs` `case_or_shorthand` |
| l | `modifier` in `pattern` (§9.4.6) | Supported | `invert-match` |
| m | `must` allowed in `input`, `output`, `notification` | Ignored | `must` is only counted, never evaluated, anywhere |
| n | `require-instance` allowed in leafref | Supported | Code: `data.rs` `collect_leafrefs` |
| o | `description` and `reference` allowed in `import`, `include` | Supported | The parser treats all statements alike and ignores these |
| p | Imports of multiple revisions of a module | **Not implemented, silent** | Modules are keyed by name only. A module that imports `b@2019` gets `b@2015` if that was loaded first, without any message (Experiment 4). RFC 7950 §5.6.5 still says a server implements one revision per module; the problem is typedefs and groupings taken from the wrong revision |
| q | `augment` may add conditionally mandatory nodes (§7.17) | **Bug** | `validate()` reports `mandatory leaf is missing` although the augment's `when` is false (Experiment 3). `when` is not evaluated, `mandatory` is checked anyway |
| r | New XPath functions (§10) | Not implemented | No XPath engine |
| s | XPath context tree clarified (§6.4.1) | N/A | No XPath evaluation |
| t | String value of identityref in XPath (§9.10) | N/A | No XPath evaluation |
| u | Unprefixed names in leafrefs in typedefs (§6.4.1, §9.9.2) | Approximate | `leafref_names()` drops all prefixes and predicates and compares local names. The context node is the leaf that uses the typedef, as §9.9.2 requires, but namespaces are ignored, so two modules with the same local node name can be confused (inferred from the code; not reproduced) |
| v | Identities from multiple bases (§7.18, §9.10) | Supported | Code: `compile.rs`; README |
| w | Enumerations and bits can be subtyped (§9.6, §9.7) | Partial | A derived type's `enum`/`bit` list replaces the base list; ydb does not check that it is a subset of the base |
| x | Leaf-lists can have defaults (§7.7.2) | Supported | Code: `SKind::LeafList.defaults` |
| y | Non-unique values allowed in non-configuration leaf-lists (§7.7) | Not implemented | A leaf-list is stored as a set without duplicates (README) |
| z | Case-sensitive grammar (RFC 7405) | Supported | Keywords compare exactly |
| aa | Module advertisement changed (§5.6.4) | N/A | NETCONF-server behaviour. See [Notes](#notes) |
| bb | Submodule scoping: a submodule sees all submodules of its module without `include` | Partial | All submodules included by the module share one top-level scope, which gives the 1.1 behaviour. `compile.rs` `module_stmts` follows only the module's own `include`s, so a submodule included only by another submodule is probably not compiled (from the code; not tested) |
| cc | New statement `action` | Supported | Experiment 1 |
| dd | Notifications tied to data nodes | Supported | Code: `compile.rs` `children` |
| ee | New statement `anydata` (§7.10) | Supported | Experiment 1 |
| ff | `empty` and `leafref` allowed in unions | Unchecked | Union members are checked generically; nothing excludes them |
| gg | `empty` allowed in a key | Unchecked | |
| hh | Identifiers may start with `xml` | Supported | No such restriction |

### NETCONF mapping

| | RFC 7950 says | Status |
|---|---|---|
| ii | A server advertises 1.1 modules via `ietf-yang-library` (RFC 7895) instead of listing capabilities in `<hello>` | N/A |

## Coexistence rules (RFC 7950 §12)

None of these is checked, because the version is not read:

- A 1.1 module must not include a 1.0 submodule, and a 1.0 module must not include a 1.1 submodule.
- A 1.0 module or submodule must not import a 1.1 module **by revision**.
- A 1.1 module may import a 1.0 module by revision.
- `yang-version` absent or `1` means YANG 1 (§7.1.2). Handling of any other value is out of scope of RFC 7950.

## Experiments

Run with `ydb -y FILE -t` (tree) or `-V` (validate); `-Y DIR` adds a search path.

**1. A `yang-version 1` module using 1.1-only statements, and an escape 1.1 forbids.**
Loads, and `action` and `anydata` appear in the tree.

```yang
module e1 { yang-version 1; namespace "urn:e1"; prefix e1;
  container c { action a { input { leaf x { type string; } } } anydata blob;
    leaf d { type string; description "bad \q escape"; } } }
```

**2. `yang-version 9.9;`** loads and prints the tree.

**3. Conditionally mandatory augment (change q).** Data `c: {kind: y}` makes the
condition false, so `extra` must not be required. ydb reports `.c.extra: mandatory
leaf is missing`.

```yang
module e3 { yang-version 1.1; namespace "urn:e3"; prefix e3;
  container c { leaf kind { type string; } }
  augment "/c" { when "../kind = 'x'"; leaf extra { type string; mandatory true; } } }
```

**4. Two revisions of one module (change p).** `a` imports `b` revision 2015-01-01
(leaf `old`), `c` imports `b` revision 2019-01-01 (leaf `new`), files `b@2015-01-01.yang`
and `b@2019-01-01.yang` in one search directory. `ydb -Y DIR -y a.yang -y c.yang -t`
prints only `b` with `old`: the 2019 revision `c` asked for is not used and nothing says so.

## Notes

**What aa and ii are.** RFC 7950 §5.6.4: a NETCONF server announces the modules it
implements through the YANG module `ietf-yang-library` (list `/modules-state/module`), and
sends the capability `urn:ietf:params:netconf:capability:yang-library:1.0?revision=<date>&module-set-id=<id>`
in `<hello>`. A client caches the module list and refreshes it when `module-set-id` changes.
ydb-rs is not a NETCONF server, so there is nothing to implement. The *idea* (publish which
modules, revisions and features a schema has, as data) matters for schema mount, below.

**One revision per module.** RFC 7950 §5.6.5: a server MUST NOT implement more than one
revision of a module. This agrees with ydb-rs keying modules by name for *implemented*
modules. It does not excuse change p, which is about import by revision.

## Implications for the next steps

1. **Version handling** is small: read `yang-version` (absent or `1` → 1.0, `1.1` → 1.1,
   anything else → error), then report 1.1-only statements in a 1.0 module, a 1.1 module
   without `yang-version 1.1`, and the §12 rules. The warning classes added in
   `schema/mod.rs` (`WarningClass`) are the place to put them. **Open decision:** warning
   or error for a 1.0 module that uses 1.1 statements.
2. **`if-feature`** (h, i, j) is medium: needs `feature` statements, a set of enabled
   features, and an expression parser.
3. **XPath** (`when`, `must`; m, r, s, t, and the fix for q) is a separate, large project.
   Until it exists, q can be contained by not checking `mandatory` under a node that has a
   `when`, at the cost of missing real violations. Which is better is a policy decision.
4. **Multiple revisions** (p) and **schema mount** belong together. RFC 8528 (`standards/rfc8528.txt`)
   defines a mount point whose schema is given by an `ietf-yang-library` instance, in one of
   two ways: `inline` (each instance of the mount point may have its own schema) or
   `shared-schema` (all instances use the same schema, plus `parent-reference` XPath
   expressions whose result is visible to XPath evaluation inside the mounted schema, but
   not as data). The mounted schema is decided at run time: every instance of a mount point
   in the operational state must contain a copy of the YANG library data that defines it
   (RFC 8528 §3.3). "The same schema attached at several paths" is the `shared-schema` case. How RFC 8528 reconciles this with the
   one-revision rule of §5.6.5 has not been read in detail yet.

## Status after version rules

`yang-version` is now read (`ModuleInfo.version`). Violations are `Conformance` warnings: a
strict load fails, `set_lenient_schema(true)` keeps the warning and loads. Done, with tests in
`ydb/tests/schema_rules.rs`: f (value `1`/`1.1` only), g (a 1.1 construct in a module without
`yang-version 1.1` is reported), and in a 1.0 module the 1.1-only statements for changes i, j,
h (expressions), k, l, m, n, o, v, x, cc, dd, ee and hh (the `xml` prefix is illegal in 1.0),
c (only the 1.1 rule: `when` and `if-feature` on a list key), and the §12 include/import rules.
Also done: w (a derived `enum`/`bit` list must be a subset of the base, and exists only in 1.1; names only, not `value`), ff and gg (reported in a 1.0 module; found through typedefs too), and bb (a submodule included only by another submodule was dropped from the module; fixed, `module_stmts` follows includes transitively).
Lexer rules are done too: a, b, d (reported in a 1.1 module only; the lexer accepts both rule sets and keeps notes per source) and e (a 1.1 `string` leaf rejects noncharacters in data). Whitespace is now trimmed before escapes are substituted, as §6.1.3 says; before, an escaped newline on one line made the following spaces look like indentation.
`if-feature` (h, i, j) is implemented: boolean expressions, a feature's own `if-feature`, `set_features`; `if-feature` in `refine` is reported and not applied. Still open: everything under "Implications" 3-4 (XPath, multiple revisions) and the CLI/FFI side of features.

## Status after XPath

q is fixed: `validate()` evaluates `when` and applies the RFC 7950 §8.1 exemption, so an augment's mandatory leaf is required only while its `when` is true. r is done: the seven functions of §10 exist (`SchemaSet::xpath`). `must` and `when` are evaluated in data nodes. Still open: m (`must` in `input`, `output`, `notification`; operations are not validated), s and t partly (context tree and identityref string value are implemented, see `xpath-design.md`), and the items listed in its "Remaining work".
