# Design: XPath for YANG `when` and `must`

Status: built (`ydb/src/xpath/`, `ydb/src/schema/xtree.rs`). `validate()` checks `must` and
`when`. Sources read: XPath 1.0 §2-4 (`standards/xpath-1.0.html`), RFC 7950 §6.4, §7.5.3,
§7.21.5, §8, §10. Not read: XPath 1.0 §5 (data model), RFC 7950 §7.15-7.16 (action and
notification context), §9.9 (leafref), §7.17.

## Why

RFC 7950 §8.1 requires: no node with a false `when`; every `must` true; `mandatory` and
`min-elements` enforced unless the node or an ancestor has a false `when` or `if-feature`.

## Approach

An XPath 1.0 interpreter written in this crate (`ydb/src/xpath/`), independent of the data
model. It works on any tree that implements a small trait, so it can be tested on a toy tree
and then run on ydb data. RFC 7950 §6.4 does not require an interpreter, only that the
constraints hold; an interpreter keeps every module's expressions working without
special cases. Other approaches considered: an external XPath crate (not evaluated; would
need the data copied into a DOM and could not host the YANG functions and namespace rule
cleanly), and recognizing common patterns by hand (allowed, but incomplete).

## Steps

1. **Engine** (`xpath` module). Lexer (XPath 1.0 §3.7 disambiguation rules), parser for the
   grammar of §2-3 with abbreviations expanded, evaluator, the core function library (§4).
   Tree trait `XNode`; `Context` carries the context node, position, size, `current()` node,
   prefix resolver and default namespace; an extension point for functions.
   Axes: all except `attribute` and `namespace` (YANG data has neither; they select nothing).
   Variables: none bound, a reference is an error (RFC 7950 §6.4.1). `id()` selects nothing
   (YANG has no ID attributes). `lang()` is false (no `xml:lang`).
2. **YANG binding.** `XNode` over ydb data plus schema (list entries as elements named
   after the list, leaf-list values as elements, canonical string values, defaults and
   non-presence containers present, per §6.4.1); the seven functions of RFC 7950 §10;
   compile keeps the `when`/`must` expressions with their module context.
3. **Validation.** `validate()` evaluates `must` for every instance, evaluates `when` and
   reports data under a false `when`, and replaces the interim `mandatory` exemption by the
   §8.1 rule. Context nodes follow §7.5.3 and §7.21.5.

## Decisions (mine unless noted)

- Expressions are parsed when a module is loaded. A syntax error is an `Unresolved`
  warning (strict load fails); RFC 7950 §6.4 requires correct syntax.
- Evaluation happens in `validate()`, not in `write()`: types are checked on write, constraints
  on validate, so a candidate store can hold invalid data until commit (RFC 7950 §8.3.3).
- An error while evaluating (unknown function, wrong argument count or type) makes that
  constraint a violation, with the message.
- Namespaces are module names. An unprefixed name belongs to the namespace of the initial
  context node (RFC 7950 §6.4.1), set once per expression.
- Document order: schema order of children, entries of a list by key order. RFC 7950 §6.4
  leaves it to the implementation and tells modules not to rely on it.
- Numbers are `f64` as in XPath; 64-bit integers lose precision (RFC 7950 §6.4 says so).
- The tree an expression sees is the root of the store the data is in. With a schema
  attached at a path (see `yang-datastore-design.md`) that is the root of that attachment.

## Not covered

`attribute` and `namespace` axes, variables, `id()`, `xml:lang`. XPath 2.0 features. Evaluating
`leafref` paths with the engine (the current name-based check stays for now).

## Tests

Per function and per rule: each core function, each operator and the precedence rules, each
axis, each node test, predicates and position rules, the type conversions, comparisons
involving node-sets, the lexer's disambiguation rules, and syntax and runtime errors. Each has
at least one success and one failure case (AGENTS.md).

## Remaining work

- a predicate on a key (`port[name=current()]`) costs the length of the list (see "Cost of a
  step on a large list")
- **Read in full:** RFC 7950 §8 (§8.1, §8.2, §8.3). **Not read:** the RFC 7950 errata
  for XPath, and RFC 6020 §6.4 (1.0 differences; not downloaded).
- **Done (2026-12-10) `when` order and cycles (§7.21.5):** a node that an expression
  selects is asked `XNode::visible()`; for `DNode` that evaluates its `when` (and those of
  its `choice`/`case`, and its ancestors') first, once, and a node under a false `when` is
  left out of the step's result, for `when` and `must` alike. Reaching a `when` that is
  being evaluated is a cycle: reported as an issue (`Tree::cycles`) naming the nodes, the
  node stays visible. Limits: cycles are found on the data present, not from the schema,
  so a cycle among nodes that have no data goes unreported; instances of the same schema
  node are not looked at while its `when` is evaluated (§7.21.5 replaces all of them by
  the dummy), which also means the cycle test skips them; an expression that cannot be
  evaluated counts as true when ordering (`v_xpath` reports it); `v_xpath` still visits and
  checks `must` below a false `when`.
- **Error fields of `when` (§7.21.5):** `error-message` and `error-app-tag` of the `when` statement do not exist (§13: `when` has only `description` and `reference`).
- **Done (2026-12-10):** `must` of nodes that exist only through a default (leaf or
  leaf-list value with a `default`, non-presence container without data) is checked
  (§7.5.3, §6.4.1, `v_xpath`); a false `when` on such a node (or an ancestor) makes it not
  exist, so it is skipped with what is below it. Tests in `ydb/tests/schema_constraints.rs`.
- **Done (2026-12-10) operations and notifications (§6.4.1, §7.5.3, §8.1):**
  `SchemaSet::validate_input`, `validate_output`, `validate_notification` and the `Ydb`
  methods of the same names (`ydb/tests/schema_operations.rs`, 13 tests) check the
  parameters of an `rpc`, an `action` (below an existing list entry or container) or a
  `notification` (top level or nested): types, `mandatory` (also in output and
  notification content, which are state data), choices, and the `when`/`must` of the
  parameters and the `must` of `input`/`output`/`notification`, with the operation node as
  context and its parameters as its children. The operation instance is an overlay on the
  data tree (`Tree::overlay`), not a copy. Limits: the data tree is the one given, not "all
  state data and running" (§6.4.1 says the accessible tree for an operation is the server's
  state and running); `Ydb::attach`ed schemas are not consulted; no JSON, XML or CBOR
  encoding of operation input, output or notifications (RFC 7951 §5.3, RFC 7950 §7.14.4
  and §7.16.2 are not read); nothing ties an action's invocation to `Yangdb`; no CLI. The hub checks `call` and `event` with these rules
  ([call-event-design.md](call-event-design.md)); `when` on `rpc`/`action`/`notification` themselves
  (§7.21.5 allows none) is not looked at.
- **Done (2026-12-10) §8.2, §8.3.2 edit semantics:** `Yangdb` (not `Ydb::write`, which
  stays a plain merge) settles each modification after it is applied (`yangdb.rs`, `settle`; a `full` hub datastore uses it too),
  using `SchemaSet::nodes_with_false_when` and `SchemaSet::case_conflicts`: data the request
  wrote under a false `when` is refused (`Error::Constraint` with the tag `unknown-element`);
  a node whose `when` the request made false is deleted (reported as a `Delete` change);
  creating data in one case of a choice deletes the data of the other cases. Limits: a node
  that already had a false `when` before the request is left to validation; several cases
  that the same request wrote are left to validation;
  `unknown-element` for data under a node with a false
  `if-feature` (§8.3.1) is not checked here; `Ydb::set`/`write` called directly do not settle.
- **Done (2026-12-10):** the `when` of an `augment`, `uses`, `choice` or `case` is evaluated
  with the nodes that statement adds removed from the tree (§7.21.5): a `Condition` has an
  `id`, the copies on the added nodes keep it, and `visible()` hides a node that has the id
  of the `when` being evaluated, or sits below one. Limits: a grouping that is used more
  than once keeps one id per `uses` written in it, so the instances added at another place
  by the same `uses` statement are hidden too; only the `when` is affected, not `must`.
- **Approximations:** unions are not looked into by `derived-from`,
  `enum-value`, `deref`, and the instance of a leafref in a union is not checked;
  `re-match` converts the XSD regex to Rust regex and fails on what it cannot convert.
- **Cost:** a predicate on a key costs the length of the list. The cost of `when` is not
  measured.
- **Leafref `path` (done 2026-12-16, RFC 7950 §9.9.2, §6.4.1):** the path is parsed when
  the module is loaded, with the prefixes of the module that it is written in (also in a
  typedef). `validate()` and the checks of the parameters of an operation evaluate it with
  the leaf as the context node and `current()`, and look for the value among the nodes that
  it selects. `deref()` evaluates it in the same way. The type of the target (for a write,
  the encodings and the subset of a schema) is found from the path without its predicates:
  a prefix gives the module, and an unprefixed name is in the module of the leaf. Limits: a
  path that does not parse is reported (`InvalidXPath`) and its instances are not checked;
  a value that exists only through a default is not checked; the values are compared as
  text, not in their canonical form (§9.9.5); a predicate on a key costs the length of the
  list (see "Cost"); RFC 7950 §14 `path-arg` is not checked, so a path that is more than
  the subset is evaluated as XPath (`ydb/tests/leafref_paths.rs`).
- **`instance-identifier` (done 2026-12-16, RFC 7950 §9.13, §9.9.3):** a write checks the
  form of the value (rule `instance-identifier` of §14). If `require-instance` is true,
  `validate()` evaluates the value with the root as the context node and reports a value
  that names no node. A prefix is a module name, and a step without a prefix is in the
  module of its parent step (RFC 7951 §6.11). Limits: the rule that a configuration leaf
  names a configuration node (§9.13) is not checked; a member of a `union` is not checked;
  a key predicate is not compared with the keys of the list, so a value that gives only a
  part of the keys can name more than one entry (`ydb/tests/instance_identifier.rs`).
- **User-visible gaps:** `SchemaSet::xpath` is Rust only. There is no CLI option.

## Cost of a step on a large list

Analyzed and fixed on 2026-12-13.

**Cause.** `DNode::children` (`ydb/src/schema/xtree.rs`) made an object for each data child of a
node, and for each entry of a list below it. A step of a path and `DNode::find` called it, and
then kept the one child that they wanted. So one step cost the number of all children, about
0.27 µs for each. A `must` on each entry of a list that goes above the list cost N times N.

**Fix.** A child step by name (`XNode::children_named`) makes only the children of that name.
`find` makes only the list entry that its segment names. The place of a node among its siblings
is the number of its schema node and its place in the list, so it does not depend on which
siblings are made.

One leaf changed in a `full` hub datastore (release build):

| N entries | no `must` | `must . <= ../top` | `must . <= /c/limit`, before | after |
|---|---|---|---|---|
| 100 | 0.20 ms | 0.29 ms | 2.5 ms | 0.30 ms |
| 1,000 | 1.7 ms | 2.6 ms | 0.30 s | 2.7 ms |
| 4,000 | 7.2 ms | 10 ms | 4.2 s | 11 ms |

A `call` on an entry of a list with 10,000 entries: 5.2 ms before and 15 µs after with no
`must`, 8.1 ms before and 46 µs after with `must . <= /ports/limit`.

Still slow: a predicate such as `port[name=current()]` makes all entries of the list and
tests each one. It needs an index by key.

Not measured: `when`, and `Yangdb` with the same `must`. The growth of the first load with
4,000 entries is more than linear without a `must`; it was not analyzed.
