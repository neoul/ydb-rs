# Design: XPath for YANG `when` and `must`

Status: approved approach (A, three steps), 2026-12-09. **Step 1 done** (`ydb/src/xpath/`, 66 unit tests). **Step 2 done** (`schema/xtree.rs`, 38 tests in `ydb/tests/schema_xpath.rs`): `when`/`must` kept as `SNode.whens`/`musts`, data seen as an XPath tree, the 7 functions of RFC 7950 §10, `SchemaSet::xpath`. **Step 3 done** (`schema/xtree.rs` `v_xpath`/`exempt`, `ydb/tests/schema_constraints.rs`, 25 tests): `must` and `when` in `validate()`, the §8.1 exemption. Sources read: XPath 1.0 §2-4
(`standards/xpath-1.0.html`), RFC 7950 §6.4, §7.5.3, §7.21.5, §8, §10. Not read: XPath 1.0 §5
(data model), RFC 7950 §7.15-7.16 (action and notification context), §9.9 (leafref), §7.17.

## Why

`when` and `must` are parsed and then dropped: `SNode.when` is a flag and `must` a count.
So a `when` that is false does not remove data, a `must` is never checked, and
`mandatory` has an interim exemption (README, 미완료 항목). RFC 7950 §8.1 requires:
no node with a false `when`; every `must` true; `mandatory` and `min-elements` enforced
unless the node or an ancestor has a false `when` or `if-feature`.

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

- a step on a large list is slow, and a `must` that goes above a list costs N times N (see
  "Cost of a step on a large list")

Updated 2026-12-09, after step 3. The three steps are done; what follows is not.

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
- **`error-app-tag` of `must` (§7.5.4.2):** only `error-message` is kept
  (`Condition.message`); `error-app-tag` is not read or stored, so `validate()` cannot
  report it with an issue. `error-message` and `error-app-tag` of the `when` statement do
  not exist (§13: `when` has only `description` and `reference`).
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
  and §7.16.2 are not read); nothing ties an action's invocation to `Yangdb`; no CLI,
  C/C++, Python or TypeScript binding; `when` on `rpc`/`action`/`notification` themselves
  (§7.21.5 allows none) is not looked at.
- **Done (2026-12-10) §8.2, §8.3.2 edit semantics:** `Yangdb` (not `Ydb::write`, which
  stays a plain merge) settles each modification after it is applied (`store.rs`, `settle`),
  using `SchemaSet::nodes_with_false_when` and `SchemaSet::case_conflicts`: data the request
  wrote under a false `when` is refused (`Error::Validation`, text names `unknown-element`);
  a node whose `when` the request made false is deleted (reported as a `Delete` change);
  creating data in one case of a choice deletes the data of the other cases. Limits: a node
  that already had a false `when` before the request is left to validation; several cases
  that the same request wrote stay an error; error tags are text, not
  `Error::error_tag()` values; `unknown-element` for data under a node with a false
  `if-feature` (§8.3.1) is not checked here; `Ydb::set`/`write` called directly do not settle.
- **Done (2026-12-10):** the `when` of an `augment`, `uses`, `choice` or `case` is evaluated
  with the nodes that statement adds removed from the tree (§7.21.5): a `Condition` has an
  `id`, the copies on the added nodes keep it, and `visible()` hides a node that has the id
  of the `when` being evaluated, or sits below one. Limits: a grouping that is used more
  than once keeps one id per `uses` written in it, so the instances added at another place
  by the same `uses` statement are hidden too; only the `when` is affected, not `must`.
- **Approximations:** unions are not looked into by `derived-from`,
  `enum-value`, `deref`; leafref `path` prefixes use the expression module's prefixes,
  then the global prefix table, not those of the module defining the typedef;
  `re-match` converts the XSD regex to Rust regex and fails on what it cannot convert.
- **Cost:** each `when`/`must` finds its context node and builds children again;
  validation is quadratic in the number of nodes with conditions on large data.
- **Related, not started:** evaluate leafref `path` with this engine (`current()`,
  predicates, namespaces) instead of comparing local names; README lists namespace-aware
  `leafref`.
- **User-visible gaps:** `SchemaSet::xpath` is Rust-only; no CLI option and no
  C/C++/Python/TypeScript binding.

## Cost of a step on a large list

Analyzed on 2026-12-13. `DNode::children` (`ydb/src/schema/xtree.rs`) makes an object for each
data child of a node, and for each entry of a list below it. Nothing keeps the result. A step
of a path and `DNode::find` call it, and then they keep the one child that they want. So one
step costs the number of all children, about 0.27 µs for each (10,000 entries: 2.8 ms).

- A `call`, `event` or reply on a list entry looks for its parent two times (5.2 ms at 10,000
  entries, also with no `must`).
- A `must` on each entry of a list that goes above the list, for example `/c/limit` or
  `../../limit`, costs N times N. This is the check of a `full` datastore and of `validate`.

One leaf changed in a `full` hub datastore (release build):

| N entries | no `must` | `must . <= ../top` | `must . <= /c/limit` |
|---|---|---|---|
| 100 | 0.23 ms | 0.32 ms | 2.5 ms |
| 1,000 | 1.9 ms | 3.0 ms | 0.30 s |
| 4,000 | 6.9 ms | 13 ms | 4.2 s |

The hub handles one message at a time, so all other requests wait for that time.

A fix, not built:

1. A step by name makes only the children with that name. The entries of other lists are not
   made. The order of nodes in a result must stay as it is.
2. `find` takes the one entry that its segment names.
3. Later: an index by key for a predicate such as `port[name=current()]`. Without it, such a
   predicate still costs the length of the list.

Not measured: `when`, and `Yangdb` with the same `must`. The growth of the first load with
4,000 entries is also more than linear without a `must`; it was not analyzed.

