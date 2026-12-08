# Design: XPath for YANG `when` and `must`

Status: approved approach (A, three steps), 2026-12-09. **Step 1 done** (`ydb/src/xpath/`, 66 unit tests). **Step 2 done** (`schema/xtree.rs`, 38 tests in `ydb/tests/schema_xpath.rs`): `when`/`must` kept as `SNode.whens`/`musts`, data seen as an XPath tree, the 7 functions of RFC 7950 §10, `SchemaSet::xpath`. Step 3 not started. Sources read: XPath 1.0 §2-4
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
  attached at a path (see `plan-yang-datastore.md`) that is the root of that attachment.

## Not covered

`attribute` and `namespace` axes, variables, `id()`, `xml:lang`. XPath 2.0 features. Evaluating
`leafref` paths with the engine (the current name-based check stays for now).

## Tests

Per function and per rule: each core function, each operator and the precedence rules, each
axis, each node test, predicates and position rules, the type conversions, comparisons
involving node-sets, the lexer's disambiguation rules, and syntax and runtime errors. Each has
at least one success and one failure case (AGENTS.md).

## Remaining work

Updated 2026-12-09, after step 2.

- **Step 3 (validation), not started.** Evaluate `must` and `when` in `validate()`;
  a node's own `when` uses the dummy node of RFC 7950 §7.21.5; report data under a
  false `when`; replace the interim mandatory / min-elements / choice exemption in
  `schema/data.rs` by the §8.1 rule; remove the interim `#[allow(dead_code)]` in
  `schema/xtree.rs` and `Condition.expr`.
- **Not read yet:** RFC 7950 §8.1 and §8.3.2 in full (order of `when` evaluation,
  circular dependencies), and the RFC 7950 errata for XPath. RFC 6020 §6.4 (1.0
  differences) is not downloaded.
- **Known approximations:** an augment/uses `when` is evaluated without removing the
  added nodes from the tree (§7.21.5); unions are not looked into by `derived-from`,
  `enum-value`, `deref`; leafref `path` prefixes use the prefixes of the expression's
  module, then the global prefix table, not those of the module defining the typedef;
  `re-match` converts the XSD regex to Rust regex and fails on what it cannot convert.
- **Related, not started:** leafref `path` could be evaluated with this engine
  (`current()`, predicates, namespaces) instead of comparing local names.
- **User-visible gaps:** `xpath` is not exposed in the CLI or FFI; README still lists
  `when`/`must` as not evaluated.
