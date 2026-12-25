//! Turns parsed modules into a schema tree: resolves imports and includes,
//! typedef chains, groupings (`uses`, `refine`, `augment` inside `uses`),
//! module-level `augment`, `choice`/`case`, identities, `config`
//! inheritance and `deviate not-supported`.
//!
//! `if-feature` is evaluated against the features the caller chose (all on by
//! default); a node whose condition is false is left out. `when` and `must`
//! are parsed here and kept on the node; `validate()` evaluates them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::parse::Stmt;
use super::types::{ErrorText, QName, Type};
use super::{
    Condition, FeatureInfo, ModuleInfo, SKind, SNode, Source, Status, Warning, WarningKind,
    YangVersion,
};
use crate::yang::LeafType;

type FrameId = usize;
type DefId = usize;

struct Frame {
    module: String,
    /// The module or submodule whose text the frame is in: its prefixes apply.
    source: String,
    typedefs: HashMap<String, DefId>,
    groupings: HashMap<String, DefId>,
    parent: Option<FrameId>,
}

/// A typedef or grouping. Borrows the statement from the module sources, so
/// expanding a grouping with `uses` never copies its definition.
struct Def<'a> {
    stmt: &'a Stmt,
    frame: FrameId,
}

struct ModCtx {
    /// prefix → module name (own prefix included), of the module and all its submodules.
    imports: HashMap<String, String>,
    /// The prefixes of each source (module or submodule): RFC 7950 7.1.4 scopes a prefix
    /// to the module or submodule that imports.
    scopes: HashMap<String, HashMap<String, String>>,
    /// The frame of the module.
    top: FrameId,
    /// The frame of each source. Each has the typedefs and groupings of all sources.
    tops: HashMap<String, FrameId>,
}

pub(crate) struct Output {
    pub features: Vec<FeatureInfo>,
    pub modules: Vec<ModuleInfo>,
    pub roots: Vec<SNode>,
    pub ops: Vec<SNode>,
    pub annotations: Vec<super::Annotation>,
    pub structures: Vec<super::Structure>,
    pub identities: HashMap<QName, Vec<QName>>,
    pub prefixes: HashMap<String, String>,
    pub warnings: Vec<Warning>,
}

struct Compiler<'a> {
    sources: &'a BTreeMap<String, Source>,
    frames: Vec<Frame>,
    defs: Vec<Def<'a>>,
    mods: HashMap<String, ModCtx>,
    warnings: Vec<Warning>,
    depth: usize,
    /// Groupings being expanded right now, to catch a grouping that uses itself.
    expanding: Vec<DefId>,
    /// Features the caller switched on, per module. A module that is not here
    /// has all its features on.
    chosen: &'a BTreeMap<String, BTreeSet<String>>,
    /// Memo of `feature_on`; `None` while a feature is being evaluated.
    feature_memo: HashMap<QName, Option<bool>>,
    /// Every `if-feature` holds. Set only to find a refine target that a feature
    /// left out (`Compiler::left_out_by_feature`).
    all_features: bool,
}

const DATA_DEFS: &[&str] = &[
    "container",
    "leaf",
    "leaf-list",
    "list",
    "choice",
    "anydata",
    "anyxml",
    "uses",
];

/// `type string;`, the type of a leaf that declares none.
fn string_type(line: usize) -> Stmt {
    Stmt {
        keyword: "type".into(),
        arg: Some("string".into()),
        subs: vec![],
        line,
    }
}

fn split_prefix(name: &str) -> (Option<&str>, &str) {
    match name.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, name),
    }
}

fn local(name: &str) -> &str {
    split_prefix(name).1
}

/// Steps of a schema node identifier (`/a:b/a:c` or `b/c`), without prefixes.
/// Set `config` of `nodes` and their descendants to true: a structure ignores
/// `config` (RFC 8791 §4, RFC 8040 §8).
fn config_true(nodes: &mut [SNode]) {
    for n in nodes {
        n.config = true;
        n.own_config = Some(true);
        config_true(&mut n.children);
    }
}

fn schema_path(id: &str) -> Vec<String> {
    id.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| local(s.trim()).to_owned())
        .collect()
}

/// Find a node by schema node identifier (choice, case, input and output
/// names included) among `nodes`.
pub(crate) fn find_schema_mut<'n>(
    nodes: &'n mut [SNode],
    path: &[String],
) -> Option<&'n mut SNode> {
    let (first, rest) = path.split_first()?;
    let n = nodes.iter_mut().find(|n| &n.name == first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        find_schema_mut(&mut n.children, rest)
    }
}

/// Set `config` of `t`. `config false` makes the whole subtree state data (RFC 7950
/// §7.21.1). `config true` gives the subtree back the `config` of each node: a
/// child with no `config` statement of its own follows its parent again, and a
/// child with `config false` of its own stays state data.
fn set_config(t: &mut SNode, config: bool) {
    t.own_config = Some(config);
    apply_config(t, true);
}

/// The `config` that applies to `t` under a parent with `parent`, and below it.
fn apply_config(t: &mut SNode, parent: bool) {
    t.config = parent && t.own_config != Some(false);
    for c in &mut t.children {
        apply_config(c, t.config);
    }
}

fn not_for(kw: &str, t: &SNode) -> String {
    format!("`{kw}` does not apply to `{}`", t.name)
}

/// A `deviate` of a property with one value. `add` needs no value (if `on_add`),
/// `replace` needs one (if `on_replace`), and `delete` needs the same value.
fn one(
    how: &str,
    cur: &mut Option<String>,
    arg: &str,
    (on_add, on_replace): (bool, bool),
) -> Result<(), String> {
    match how {
        "add" if on_add && cur.is_some() => {
            Err("the target has it, so `add` is not allowed".into())
        }
        "replace" if on_replace && cur.is_none() => {
            Err("the target does not have it, so `replace` is not allowed".into())
        }
        "delete" if cur.as_deref() != Some(arg) => Err(format!(
            "the target has {}, not `{arg}`",
            match cur {
                Some(v) => format!("`{v}`"),
                None => "none".to_owned(),
            }
        )),
        "delete" => {
            *cur = None;
            Ok(())
        }
        _ => {
            *cur = Some(arg.to_owned());
            Ok(())
        }
    }
}

/// A `deviate` of a property with several values (RFC 7950 §7.20.3.2). The first
/// value of a `replace` clears the old ones.
fn many<'k, T: PartialEq>(
    how: &str,
    set: &mut Vec<T>,
    v: T,
    cleared: &mut Vec<&'k str>,
    kw: &'k str,
) -> Result<(), String> {
    many_by(how, set, v, cleared, kw, |a, b| a == b)
}

fn many_by<'k, T>(
    how: &str,
    set: &mut Vec<T>,
    v: T,
    cleared: &mut Vec<&'k str>,
    kw: &'k str,
    same: impl Fn(&T, &T) -> bool,
) -> Result<(), String> {
    match how {
        "delete" => match set.iter().position(|x| same(x, &v)) {
            Some(p) => {
                set.remove(p);
                Ok(())
            }
            None => Err("the target does not have this value".into()),
        },
        "replace" => {
            if !cleared.contains(&kw) {
                if set.is_empty() {
                    return Err("the target does not have it, so `replace` is not allowed".into());
                }
                set.clear();
                cleared.push(kw);
            }
            set.push(v);
            Ok(())
        }
        _ => {
            set.push(v);
            Ok(())
        }
    }
}

/// Remove the node at `path` among `nodes`, if it is there.
fn remove_schema(nodes: &mut Vec<SNode>, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        nodes.retain(|n| &n.name != first);
    } else if let Some(n) = nodes.iter_mut().find(|n| &n.name == first) {
        remove_schema(&mut n.children, rest);
    }
}

fn find_schema<'n>(nodes: &'n [SNode], path: &[String]) -> Option<&'n SNode> {
    let (first, rest) = path.split_first()?;
    let n = nodes.iter().find(|n| &n.name == first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        find_schema(&n.children, rest)
    }
}

impl<'a> Compiler<'a> {
    fn warn(&mut self, kind: WarningKind, module: &str, line: usize, message: String) {
        self.warnings.push(Warning {
            kind,
            module: module.to_owned(),
            line,
            message,
        });
    }

    /// The module statement plus the bodies of its included submodules.
    fn module_stmts(&self, name: &str) -> Vec<&'a Stmt> {
        let mut out: Vec<&'a Stmt> = Vec::new();
        let mut seen: Vec<&str> = vec![name];
        let mut todo = vec![name];
        // The module first, then every submodule it reaches through `include`,
        // directly or through other submodules, each once.
        while let Some(n) = todo.pop() {
            if let Some(src) = self.sources.get(n) {
                out.push(&src.stmt);
                for inc in src.stmt.subs_with("include") {
                    if !seen.contains(&inc.arg()) {
                        seen.push(inc.arg());
                        todo.push(inc.arg());
                    }
                }
            }
        }
        out
    }

    fn new_frame(&mut self, module: &str, parent: Option<FrameId>, stmts: &[&'a Stmt]) -> FrameId {
        let id = self.frames.len();
        let source = match parent {
            Some(p) => self.frames[p].source.clone(),
            None => stmts.first().map_or(module, |s| s.arg()).to_owned(),
        };
        self.frames.push(Frame {
            module: module.to_owned(),
            source,
            typedefs: HashMap::new(),
            groupings: HashMap::new(),
            parent,
        });
        for st in stmts {
            for s in &st.subs {
                let is_typedef = s.keyword == "typedef";
                if is_typedef || s.keyword == "grouping" {
                    let d = self.defs.len();
                    self.defs.push(Def { stmt: s, frame: id });
                    let f = &mut self.frames[id];
                    let map = if is_typedef {
                        &mut f.typedefs
                    } else {
                        &mut f.groupings
                    };
                    map.insert(s.arg().to_owned(), d);
                }
            }
        }
        id
    }

    /// Frame for the body of `stmt` if it defines typedefs or groupings.
    fn local_frame(&mut self, stmt: &'a Stmt, frame: FrameId) -> FrameId {
        if stmt
            .subs
            .iter()
            .any(|s| s.keyword == "typedef" || s.keyword == "grouping")
        {
            let module = self.frames[frame].module.clone();
            self.new_frame(&module, Some(frame), &[stmt])
        } else {
            frame
        }
    }

    fn module_of_prefix(&self, frame: FrameId, prefix: &str) -> Option<String> {
        self.prefixes_for(frame).get(prefix).cloned()
    }

    /// The prefixes of the source of `frame`.
    fn prefixes_for(&self, frame: FrameId) -> HashMap<String, String> {
        let f = &self.frames[frame];
        self.mods
            .get(&f.module)
            .map(|c| c.scopes.get(&f.source).unwrap_or(&c.imports).clone())
            .unwrap_or_default()
    }

    /// The frame of the top level of `source`, a module or a submodule of `module`.
    fn top_for(&self, module: &str, source: &str) -> FrameId {
        let c = &self.mods[module];
        c.tops.get(source).copied().unwrap_or(c.top)
    }

    fn lookup(&self, frame: FrameId, name: &str, typedef: bool) -> Option<DefId> {
        let (pfx, l) = split_prefix(name);
        let own = &self.frames[frame].module;
        let target = match pfx {
            Some(p) => self.module_of_prefix(frame, p)?,
            None => own.clone(),
        };
        if &target == own {
            let mut f = Some(frame);
            while let Some(id) = f {
                let fr = &self.frames[id];
                let map = if typedef { &fr.typedefs } else { &fr.groupings };
                if let Some(d) = map.get(l) {
                    return Some(*d);
                }
                f = fr.parent;
            }
            None
        } else {
            let top = self.mods.get(&target)?.top;
            let fr = &self.frames[top];
            (if typedef { &fr.typedefs } else { &fr.groupings })
                .get(l)
                .copied()
        }
    }

    fn qname(&self, frame: FrameId, name: &str) -> QName {
        let (pfx, l) = split_prefix(name);
        let module = match pfx {
            Some(p) => self
                .module_of_prefix(frame, p)
                .unwrap_or_else(|| p.to_owned()),
            None => self.frames[frame].module.clone(),
        };
        (module, l.to_owned())
    }

    /// Resolve a `type` statement; also returns a default inherited from a typedef.
    fn resolve_type(
        &mut self,
        ts: &Stmt,
        frame: FrameId,
        leaf_module: &str,
    ) -> (Type, Option<String>) {
        let name = ts.arg().to_owned();
        let (pfx, l) = split_prefix(&name);
        let mut default = None;
        let mut ty = match (pfx, LeafType::from_name(l)) {
            (None, Some(b)) => Type::builtin(b, leaf_module),
            _ => match self.lookup(frame, &name, true) {
                Some(d) if self.depth < 64 => {
                    let (st, dframe) = (self.defs[d].stmt, self.defs[d].frame);
                    self.depth += 1;
                    let fallback;
                    let inner = match st.sub("type") {
                        Some(t) => t,
                        None => {
                            fallback = string_type(st.line);
                            &fallback
                        }
                    };
                    let (mut t, d2) = self.resolve_type(inner, dframe, leaf_module);
                    self.depth -= 1;
                    default = st.sub_arg("default").map(str::to_owned).or(d2);
                    t.name = name.clone();
                    t
                }
                _ => {
                    let m = self.frames[frame].module.clone();
                    self.warn(
                        WarningKind::UnknownType,
                        &m,
                        ts.line,
                        format!("unknown type `{name}`; treated as string"),
                    );
                    let mut t = Type::builtin(LeafType::String, leaf_module);
                    t.name = name.clone();
                    t
                }
            },
        };
        let module = self.frames[frame].module.clone();
        let base_enums = ty.enums.clone();
        let base_values: Vec<(String, i64)> = base_enums
            .iter()
            .flatten()
            .cloned()
            .zip(ty.enum_values.iter().copied())
            .collect();
        let mut enum_values: Vec<i64> = Vec::new();
        let base_bits = ty.bits.clone();
        let base_positions: Vec<(String, u32)> = base_bits
            .iter()
            .flatten()
            .cloned()
            .zip(ty.bit_positions.iter().copied())
            .collect();
        let mut bit_positions: Vec<u32> = Vec::new();
        let mut enums = Vec::new();
        let mut bits = Vec::new();
        // fraction-digits first: decimal64 range bounds depend on it.
        if let Some(fd) = ts.sub_arg("fraction-digits") {
            ty.fraction_digits = fd.parse().ok();
        }
        for s in &ts.subs {
            let r: Result<(), String> = match s.keyword.as_str() {
                "range" => ty
                    .add_range(s.arg())
                    .map(|()| ty.set_error_text("range", error_text(s))),
                "length" => ty
                    .add_length(s.arg())
                    .map(|()| ty.set_error_text("length", error_text(s))),
                "pattern" => {
                    let invert = s.sub_arg("modifier") == Some("invert-match");
                    if let Some(w) = ty.add_pattern(s.arg(), invert) {
                        self.warn(WarningKind::PatternNotEnforced, &module, s.line, w);
                    }
                    ty.set_error_text("pattern", error_text(s));
                    Ok(())
                }
                "enum" => {
                    if self.conditions_hold(s, frame) {
                        // RFC 7950 §9.6.4.2: an explicit `value`, else one more than
                        // the largest so far (0 for the first); a derived type keeps
                        // the value its base gave the name.
                        let name = s.arg().to_owned();
                        let v = match s.sub_arg("value").and_then(|v| v.parse::<i64>().ok()) {
                            Some(v) => v,
                            None => match base_values.iter().find(|(n, _)| *n == name) {
                                Some((_, v)) => *v,
                                None => enum_values.iter().max().map_or(0, |m| m + 1),
                            },
                        };
                        enums.push(name);
                        enum_values.push(v);
                    }
                    Ok(())
                }
                "bit" => {
                    if self.conditions_hold(s, frame) {
                        // RFC 7950 §9.7.4.2: an explicit `position`, else one more
                        // than the highest so far (0 for the first); a derived type
                        // keeps the position its base gave the name.
                        let name = s.arg().to_owned();
                        let p = match s.sub_arg("position").and_then(|v| v.parse::<u32>().ok()) {
                            Some(p) => p,
                            None => match base_positions.iter().find(|(n, _)| *n == name) {
                                Some((_, p)) => *p,
                                None => bit_positions.iter().max().map_or(0, |m| m + 1),
                            },
                        };
                        bits.push(name);
                        bit_positions.push(p);
                    }
                    Ok(())
                }
                "base" => {
                    let q = self.qname(frame, s.arg());
                    ty.bases.push(q);
                    Ok(())
                }
                "path" => {
                    ty.path = Some(s.arg().to_owned());
                    ty.path_expr = self.path_expr(s, frame, &module);
                    Ok(())
                }
                "require-instance" => {
                    ty.require_instance = s.arg() == "true";
                    Ok(())
                }
                "type" => {
                    let (m, _) = self.resolve_type(s, frame, leaf_module);
                    if matches!(m.base, LeafType::Empty | LeafType::Leafref) && self.is_v1(&module)
                    {
                        self.warn(
                            WarningKind::Yang11InYang10,
                            &module,
                            s.line,
                            format!(
                                "`{}` as a union member is YANG 1.1, but this source is YANG 1.0 (declare `yang-version 1.1;`)",
                                s.arg()
                            ),
                        );
                    }
                    ty.union.push(m);
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(e) = r {
                self.warn(WarningKind::InvalidRestriction, &module, s.line, e);
            }
        }
        ty.reject_noncharacters = !self.is_v1(leaf_module);
        self.check_subtype(ts, &module, "enum", &base_enums, &enums);
        self.check_subtype(ts, &module, "bit", &base_bits, &bits);
        if !enums.is_empty() {
            ty.enums = Some(enums);
            ty.enum_values = enum_values;
        }
        if !bits.is_empty() {
            ty.bits = Some(bits);
            ty.bit_positions = bit_positions;
        }
        (ty, default)
    }

    /// Whether `module` is written in YANG 1.0.
    fn is_v1(&self, module: &str) -> bool {
        self.sources
            .get(module)
            .is_none_or(|s| super::version::version_of(&s.stmt) == YangVersion::V1)
    }

    /// `enum`/`bit` restrictions of a derived type (RFC 7950 §9.6, §9.7): they
    /// exist only in YANG 1.1 and must name a subset of the base type's.
    fn check_subtype(
        &mut self,
        ts: &Stmt,
        module: &str,
        what: &str,
        base: &Option<Vec<String>>,
        derived: &[String],
    ) {
        let Some(base) = base else { return };
        if derived.is_empty() {
            return;
        }
        if self.is_v1(module) {
            self.warn(
                WarningKind::Yang11InYang10,
                module,
                ts.line,
                format!("restricting a `{what}` list in a derived type is YANG 1.1, but this source is YANG 1.0 (declare `yang-version 1.1;`)"),
            );
        }
        for d in derived {
            if !base.contains(d) {
                self.warn(
                    WarningKind::EnumNotSubset,
                    module,
                    ts.line,
                    format!(
                        "{what} `{d}` is not in the base type; a derived type may only restrict"
                    ),
                );
            }
        }
    }

    /// Whether `path` is a node of grouping `d` when every feature is on. The
    /// expansion is made again with every `if-feature` true, and its warnings are
    /// dropped (the first expansion gave them).
    fn left_out_by_feature(&mut self, d: DefId, ns: &str, config: bool, path: &[String]) -> bool {
        let (gstmt, gframe) = (self.defs[d].stmt, self.defs[d].frame);
        let (warnings, all) = (self.warnings.len(), self.all_features);
        self.all_features = true;
        self.depth += 1;
        self.expanding.push(d);
        let mut full = Vec::new();
        self.children(gstmt, gframe, ns, config, &mut full);
        self.expanding.pop();
        self.depth -= 1;
        self.all_features = all;
        self.warnings.truncate(warnings);
        find_schema(&full, path).is_some()
    }

    /// Apply one `deviate add`, `replace` or `delete` to its target `t` (RFC 7950
    /// §7.20.3.2). `frame` is the top frame of `module`, the module with the deviation:
    /// its prefixes resolve a `type` and a `must`. A substatement that breaks a rule is
    /// reported and changes nothing.
    fn deviate(&mut self, t: &mut SNode, dv: &'a Stmt, frame: FrameId, module: &str) {
        let how = dv.arg();
        if !matches!(how, "add" | "replace" | "delete") {
            let m = format!("`deviate {how}` is not one of not-supported, add, replace, delete");
            self.warn(WarningKind::InvalidDeviate, module, dv.line, m);
            return;
        }
        // `must`, `unique` and the defaults of a leaf-list have several values. A
        // `replace` of one of them gives the new set.
        let musts = self.conds(dv, frame, "must", false);
        let mut cleared: Vec<&str> = Vec::new();
        for (s, i) in dv.subs.iter().zip(0..) {
            let (kw, arg) = (s.keyword.as_str(), s.arg());
            // The grammar of RFC 7950 §14 gives each form its own
            // substatements: `add` has no `type`, `replace` has no `must` or
            // `unique`, and `delete` has only `units`, `must`, `unique` and
            // `default`. A combination outside it changes nothing.
            let allowed = match how {
                "add" => matches!(
                    kw,
                    "units"
                        | "must"
                        | "unique"
                        | "default"
                        | "config"
                        | "mandatory"
                        | "min-elements"
                        | "max-elements"
                ),
                "replace" => matches!(
                    kw,
                    "type"
                        | "units"
                        | "default"
                        | "config"
                        | "mandatory"
                        | "min-elements"
                        | "max-elements"
                ),
                _ => matches!(kw, "units" | "must" | "unique" | "default"),
            };
            if !allowed && !kw.contains(':') {
                let m = format!(
                    "`deviate {how} {{ {kw} {arg}; }}` of `{}`: \
                     `{kw}` is not a substatement of `deviate {how}`",
                    t.name
                );
                self.warn(WarningKind::InvalidDeviate, module, s.line, m);
                continue;
            }
            let r = match kw {
                "config" => match how {
                    "delete" => Err("`config` cannot be deleted".to_owned()),
                    _ => {
                        set_config(t, arg != "false");
                        Ok(())
                    }
                },
                "type" => match (&mut t.kind, how) {
                    (SKind::Leaf { .. } | SKind::LeafList { .. }, "add") => {
                        Err("the target has a `type`, so `add` is not allowed".to_owned())
                    }
                    (SKind::Leaf { .. } | SKind::LeafList { .. }, "delete") => {
                        Err("`type` cannot be deleted".to_owned())
                    }
                    (SKind::Leaf { .. } | SKind::LeafList { .. }, _) => {
                        let (ty, _) = self.resolve_type(s, frame, &t.module);
                        match &mut t.kind {
                            SKind::Leaf { ty: old, .. } | SKind::LeafList { ty: old, .. } => {
                                *old = ty
                            }
                            _ => unreachable!(),
                        }
                        Ok(())
                    }
                    _ => Err(not_for(kw, t)),
                },
                "default" => match &mut t.kind {
                    // A default can come from the typedef, so `add` does not check
                    // that the leaf has none.
                    SKind::Leaf { default, .. } => one(how, default, arg, (false, true)),
                    SKind::Choice { default, .. } => one(how, default, arg, (true, true)),
                    SKind::LeafList { defaults, .. } => {
                        many(how, defaults, arg.to_owned(), &mut cleared, kw)
                    }
                    _ => Err(not_for(kw, t)),
                },
                "mandatory" => match &mut t.kind {
                    SKind::Leaf { mandatory, .. } | SKind::Choice { mandatory, .. } => {
                        let mut cur = mandatory.then(|| "true".to_owned());
                        // `mandatory false` can be written, so `replace` does not check.
                        let r = one(how, &mut cur, arg, (true, false));
                        if r.is_ok() {
                            *mandatory = cur.as_deref() == Some("true");
                        }
                        r
                    }
                    _ => Err(not_for(kw, t)),
                },
                "min-elements" | "max-elements" => match &mut t.kind {
                    SKind::List { min, max, .. } | SKind::LeafList { min, max, .. } => {
                        let mut cur = if kw == "min-elements" {
                            (*min > 0).then(|| min.to_string())
                        } else {
                            max.map(|m| m.to_string())
                        };
                        let r = one(how, &mut cur, arg, (true, false));
                        if r.is_ok() {
                            let v = cur.as_deref();
                            if kw == "min-elements" {
                                *min = v.and_then(|v| v.parse().ok()).unwrap_or(0);
                            } else {
                                *max = v.and_then(|v| v.parse().ok());
                            }
                        }
                        r
                    }
                    _ => Err(not_for(kw, t)),
                },
                "unique" => match &mut t.kind {
                    SKind::List { unique, .. } => {
                        let u: Vec<String> = arg
                            .split_whitespace()
                            .map(|p| p.split('/').map(local).collect::<Vec<_>>().join("/"))
                            .collect();
                        many(how, unique, u, &mut cleared, kw)
                    }
                    _ => Err(not_for(kw, t)),
                },
                "must" => {
                    if !t.is_data() {
                        Err(not_for(kw, t))
                    } else {
                        let n = dv.subs[..i].iter().filter(|x| x.keyword == "must").count();
                        match musts.get(n) {
                            Some(m) => {
                                let r = many_by(
                                    how,
                                    &mut t.musts,
                                    m.clone(),
                                    &mut cleared,
                                    kw,
                                    |a, b| a.source == b.source,
                                );
                                t.must = t.musts.len();
                                r
                            }
                            None => Ok(()), // reported by `conds`
                        }
                    }
                }
                "units" | "description" | "reference" => Ok(()), // not kept
                k if k.contains(':') => {
                    let m = format!("extension `{k}` in `deviate {how}` is ignored");
                    self.warn(WarningKind::DeviationIgnored, module, s.line, m);
                    Ok(())
                }
                k => Err(format!("`{k}` cannot be deviated")),
            };
            if let Err(e) = r {
                self.warn(
                    WarningKind::InvalidDeviate,
                    module,
                    s.line,
                    format!("`deviate {how} {{ {kw} {arg}; }}` of `{}`: {e}", t.name),
                );
            }
        }
    }

    /// The structure that the extension statement `s` of `module` defines. Its nodes
    /// take the namespace of `module`, and `config` is ignored (RFC 8791 §4). In a
    /// `rc:yang-data`, `if-feature` is ignored too, and it gives exactly one container
    /// (RFC 8040 §8).
    fn structure(
        &mut self,
        s: &'a Stmt,
        frame: FrameId,
        module: &str,
        kind: super::StructureKind,
    ) -> super::Structure {
        use super::StructureKind as K;
        let saved = self.all_features;
        self.all_features |= kind == K::YangData;
        let mut nodes = Vec::new();
        self.children(s, frame, module, true, &mut nodes);
        self.all_features = saved;
        config_true(&mut nodes);
        let ext = s.keyword.as_str();
        if kind == K::YangData
            && !(nodes.len() == 1 && matches!(nodes[0].kind, SKind::Container { .. }))
        {
            let m = format!(
                "`{ext} {}` gives {} node(s); it must give exactly one container (RFC 8040 §8)",
                s.arg(),
                nodes.len()
            );
            self.warn(WarningKind::InvalidStructure, module, s.line, m);
        }
        if kind == K::Structure && s.sub("must").is_some() {
            let m = format!("the `must` of `{ext} {}` is not checked", s.arg());
            self.warn(WarningKind::StructureMustNotEnforced, module, s.line, m);
        }
        let identity_modules = (kind == K::YangData).then(|| {
            let mut ms: BTreeSet<String> = self
                .mods
                .get(module)
                .map(|c| c.imports.values().cloned().collect())
                .unwrap_or_default();
            ms.insert(module.to_owned());
            ms
        });
        super::Structure {
            module: module.to_owned(),
            name: s.arg().to_owned(),
            kind,
            nodes,
            status: Status::parse(s.sub_arg("status").unwrap_or("current")),
            description: s.sub_arg("description").map(str::to_owned),
            identity_modules,
            line: s.line,
        }
    }

    /// Apply each `sx:augment-structure` (RFC 8791 §4). The first step of its path
    /// names the structure, the rest a node in it. An augment into nodes that another
    /// augment adds waits for that augment.
    fn augment_structures(
        &mut self,
        structures: &mut [super::Structure],
        mut augments: Vec<(&'a Stmt, FrameId, String)>,
    ) {
        loop {
            let mut progress = false;
            let mut left = Vec::new();
            for (a, frame, ns) in augments {
                let steps: Vec<&str> = a.arg().split('/').filter(|s| !s.is_empty()).collect();
                // RFC 8791 §4: the target is a structure. An `rc:yang-data`
                // (RFC 8040 §8) of the same name is not one, and augmenting
                // it could give it a second top-level container.
                let yang_data = steps.split_first().is_some_and(|(first, _)| {
                    let (px, name) = split_prefix(first.trim());
                    let module = match px {
                        Some(px) => self.module_of_prefix(frame, px),
                        None => Some(ns.clone()),
                    };
                    module.is_some_and(|module| {
                        let named = |kind| {
                            structures
                                .iter()
                                .any(|t| t.module == module && t.name == name && t.kind == kind)
                        };
                        named(super::StructureKind::YangData)
                            && !named(super::StructureKind::Structure)
                    })
                });
                if yang_data {
                    let m = format!(
                        "augment-structure target `{}` is an `rc:yang-data`, \
                         not a structure (RFC 8791 §4)",
                        a.arg()
                    );
                    self.warn(WarningKind::InvalidStructure, &ns, a.line, m);
                    progress = true;
                    continue;
                }
                let target = steps.split_first().and_then(|(first, rest)| {
                    let (px, name) = split_prefix(first.trim());
                    let module = match px {
                        Some(px) => self.module_of_prefix(frame, px)?,
                        None => ns.clone(),
                    };
                    let i = structures
                        .iter()
                        .position(|t| t.module == module && t.name == name)?;
                    let rest: Vec<String> =
                        rest.iter().map(|s| local(s.trim()).to_owned()).collect();
                    if rest.is_empty() {
                        return Some((i, rest, false));
                    }
                    let t = find_schema(&structures[i].nodes, &rest)?;
                    Some((i, rest, matches!(t.kind, SKind::Choice { .. })))
                });
                let Some((i, rest, choice)) = target else {
                    left.push((a, frame, ns));
                    continue;
                };
                let mut add = Vec::new();
                self.augment_body(a, frame, &ns, true, choice, &mut add);
                config_true(&mut add);
                let t = &mut structures[i];
                match find_schema_mut(&mut t.nodes, &rest) {
                    Some(n) => n.children.extend(add),
                    None => t.nodes.extend(add),
                }
                progress = true;
            }
            augments = left;
            if !progress || augments.is_empty() {
                break;
            }
        }
        for (a, _, ns) in &augments {
            let m = format!("augment-structure target `{}` not found", a.arg());
            self.warn(WarningKind::AugmentTargetNotFound, ns, a.line, m);
        }
    }

    /// A structure shares the identifier namespace of the top-level nodes of its
    /// module (RFC 8791 §2, RFC 7950 §6.2.1).
    fn check_structure_names(
        &mut self,
        structures: &[super::Structure],
        roots: &[SNode],
        ops: &[SNode],
    ) {
        for (i, t) in structures.iter().enumerate() {
            let twice = structures[..i]
                .iter()
                .any(|o| o.module == t.module && o.name == t.name);
            let node = roots
                .iter()
                .chain(ops)
                .any(|n| n.module == t.module && n.name == t.name);
            if twice || node {
                let what = if twice {
                    "another structure"
                } else {
                    "a top-level node"
                };
                let m = format!(
                    "structure `{}` has the name of {what} of module `{}` (RFC 8791 §2)",
                    t.name, t.module
                );
                self.warn(WarningKind::InvalidStructure, &t.module, t.line, m);
            }
        }
    }

    /// The annotation that `md:annotation` `s` of `module` defines (RFC 7952 §3), or
    /// `None` if its `if-feature` is false. Its `type` is mandatory.
    fn annotation(
        &mut self,
        s: &'a Stmt,
        frame: FrameId,
        module: &str,
    ) -> Option<super::Annotation> {
        if !self.conditions_hold(s, frame) {
            return None;
        }
        let Some(ts) = s.sub("type") else {
            let m = format!("`md:annotation {}` has no `type`", s.arg());
            self.warn(WarningKind::UnknownType, module, s.line, m);
            return None;
        };
        let (ty, _) = self.resolve_type(ts, frame, module);
        Some(super::Annotation {
            module: module.to_owned(),
            name: s.arg().to_owned(),
            ty,
            status: Status::parse(s.sub_arg("status").unwrap_or("current")),
            description: s.sub_arg("description").map(str::to_owned),
        })
    }

    /// Whether every `if-feature` of `s` holds.
    fn conditions_hold(&mut self, s: &Stmt, frame: FrameId) -> bool {
        if self.all_features {
            return true;
        }
        let mut ok = true;
        for f in s.subs_with("if-feature") {
            // Evaluate all of them, so every unknown feature is reported.
            ok &= self.eval_if_feature(f, frame);
        }
        ok
    }

    /// Evaluate one `if-feature` expression (RFC 7950 §7.20.2): `not` binds
    /// tighter than `and`, which binds tighter than `or`.
    fn eval_if_feature(&mut self, f: &Stmt, frame: FrameId) -> bool {
        let module = self.frames[frame].module.clone();
        let mut toks = Vec::new();
        let mut word = String::new();
        for ch in f.arg().chars() {
            if ch.is_whitespace() || ch == '(' || ch == ')' {
                if !word.is_empty() {
                    toks.push(std::mem::take(&mut word));
                }
                if ch != ' ' && !ch.is_whitespace() {
                    toks.push(ch.to_string());
                }
            } else {
                word.push(ch);
            }
        }
        if !word.is_empty() {
            toks.push(word);
        }
        let mut pos = 0;
        let r = self.iff_or(&toks, &mut pos, frame, f.line);
        match r {
            Ok(v) if pos == toks.len() => v,
            Ok(_) | Err(_) => {
                self.warn(
                    WarningKind::InvalidIfFeature,
                    &module,
                    f.line,
                    format!("cannot parse the if-feature expression `{}`", f.arg()),
                );
                true
            }
        }
    }

    fn iff_or(
        &mut self,
        t: &[String],
        p: &mut usize,
        frame: FrameId,
        line: usize,
    ) -> Result<bool, ()> {
        let mut v = self.iff_and(t, p, frame, line)?;
        while t.get(*p).is_some_and(|x| x == "or") {
            *p += 1;
            let r = self.iff_and(t, p, frame, line)?;
            v |= r;
        }
        Ok(v)
    }

    fn iff_and(
        &mut self,
        t: &[String],
        p: &mut usize,
        frame: FrameId,
        line: usize,
    ) -> Result<bool, ()> {
        let mut v = self.iff_not(t, p, frame, line)?;
        while t.get(*p).is_some_and(|x| x == "and") {
            *p += 1;
            let r = self.iff_not(t, p, frame, line)?;
            v &= r;
        }
        Ok(v)
    }

    fn iff_not(
        &mut self,
        t: &[String],
        p: &mut usize,
        frame: FrameId,
        line: usize,
    ) -> Result<bool, ()> {
        let tok = t.get(*p).ok_or(())?.clone();
        *p += 1;
        match tok.as_str() {
            "not" => Ok(!self.iff_not(t, p, frame, line)?),
            "(" => {
                let v = self.iff_or(t, p, frame, line)?;
                if t.get(*p).is_some_and(|x| x == ")") {
                    *p += 1;
                    Ok(v)
                } else {
                    Err(())
                }
            }
            ")" | "and" | "or" => Err(()),
            name => {
                let (pfx, l) = split_prefix(name);
                let module = match pfx {
                    Some(px) => self
                        .module_of_prefix(frame, px)
                        .unwrap_or_else(|| px.to_owned()),
                    None => self.frames[frame].module.clone(),
                };
                match self.feature_on(&module, l) {
                    Some(v) => Ok(v),
                    None => {
                        let here = self.frames[frame].module.clone();
                        self.warn(
                            WarningKind::UnknownFeature,
                            &here,
                            line,
                            format!("unknown feature `{name}`"),
                        );
                        Ok(false)
                    }
                }
            }
        }
    }

    /// Whether feature `name` of `module` is on; `None` if there is no such feature.
    /// A feature is on if the caller chose it (or chose nothing for the module)
    /// and its own `if-feature` conditions hold.
    fn feature_on(&mut self, module: &str, name: &str) -> Option<bool> {
        let key = (module.to_owned(), name.to_owned());
        if let Some(m) = self.feature_memo.get(&key) {
            return Some(m.unwrap_or(false)); // a feature that needs itself is off
        }
        let stmts = self.module_stmts(module);
        let (st, f) = stmts
            .iter()
            .flat_map(|st| st.subs_with("feature").map(move |f| (*st, f)))
            .find(|(_, f)| f.arg() == name)?;
        self.feature_memo.insert(key.clone(), None);
        let chosen = self.chosen.get(module).is_none_or(|set| set.contains(name));
        let top = self
            .mods
            .contains_key(module)
            .then(|| self.top_for(module, st.arg()));
        let holds = match top {
            Some(top) => self.conditions_hold(f, top),
            None => true,
        };
        let on = chosen && holds;
        self.feature_memo.insert(key, Some(on));
        Some(on)
    }

    fn children(
        &mut self,
        stmt: &'a Stmt,
        frame: FrameId,
        ns: &str,
        config: bool,
        out: &mut Vec<SNode>,
    ) {
        let frame = self.local_frame(stmt, frame);
        for s in &stmt.subs {
            if DATA_DEFS.contains(&s.keyword.as_str())
                || matches!(s.keyword.as_str(), "action" | "notification")
            {
                self.node(s, frame, ns, config, out);
            }
        }
    }

    fn base_node(&self, s: &Stmt, ns: &str, kind: SKind, config: bool) -> SNode {
        let own_config = match s.sub_arg("config") {
            Some("false") => Some(false),
            Some("true") => Some(true),
            _ => None,
        };
        let config = config && own_config != Some(false);
        SNode {
            name: s.arg().to_owned(),
            module: ns.to_owned(),
            kind,
            config,
            own_config,
            children: Vec::new(),
            when: s.sub("when").is_some(),
            must: s.subs_with("must").count(),
            whens: Vec::new(),
            musts: Vec::new(),
            description: s.sub_arg("description").map(str::to_owned),
            status: Status::parse(s.sub_arg("status").unwrap_or("current")),
        }
    }

    fn min_max(s: &Stmt) -> (u64, Option<u64>) {
        let min = s
            .sub_arg("min-elements")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let max = s.sub_arg("max-elements").and_then(|v| v.parse().ok());
        (min, max)
    }

    /// The leafref `path` statement `s` of a type written in `module`, parsed as XPath
    /// with the prefixes of `module` (RFC 7950 §9.9.2, §6.4.1). One that does not parse
    /// is reported, and its instances are not checked.
    fn path_expr(&mut self, s: &Stmt, frame: FrameId, module: &str) -> Option<Arc<Condition>> {
        match crate::xpath::Xpath::parse(s.arg()) {
            Ok(expr) => Some(Arc::new(Condition {
                source: s.arg().to_owned(),
                module: module.to_owned(),
                prefixes: Arc::new(self.prefixes_for(frame)),
                on_parent: false,
                message: None,
                app_tag: None,
                expr,
                id: super::next_condition_id(),
            })),
            Err(e) => {
                self.warn(
                    WarningKind::InvalidXPath,
                    module,
                    s.line,
                    format!("`path \"{}\"`: {e}", s.arg()),
                );
                None
            }
        }
    }

    /// The `when` or `must` statements (`kw`) of `s`, parsed. One that does not
    /// parse is reported and dropped.
    fn conds(&mut self, s: &Stmt, frame: FrameId, kw: &str, on_parent: bool) -> Vec<Condition> {
        let module = self.frames[frame].module.clone();
        let prefixes = Arc::new(self.prefixes_for(frame));
        let mut out = Vec::new();
        for w in s.subs_with(kw) {
            match crate::xpath::Xpath::parse(w.arg()) {
                Ok(expr) => out.push(Condition {
                    source: w.arg().to_owned(),
                    module: module.clone(),
                    prefixes: prefixes.clone(),
                    on_parent,
                    message: w.sub_arg("error-message").map(str::to_owned),
                    app_tag: w.sub_arg("error-app-tag").map(str::to_owned),
                    expr,
                    id: super::next_condition_id(),
                }),
                Err(e) => self.warn(
                    WarningKind::InvalidXPath,
                    &module,
                    w.line,
                    format!("`{kw} \"{}\"`: {e}", w.arg()),
                ),
            }
        }
        out
    }

    fn node(&mut self, s: &'a Stmt, frame: FrameId, ns: &str, config: bool, out: &mut Vec<SNode>) {
        let start = out.len();
        self.node_inner(s, frame, ns, config, out);
        // `uses` adds the nodes of a grouping; its `when` is handled in `uses`.
        if out.len() > start && s.keyword != "uses" {
            // `when` of a choice names the parent data node as context (§7.21.5).
            let on_parent = s.keyword == "choice";
            let whens = self.conds(s, frame, "when", on_parent);
            let musts = self.conds(s, frame, "must", false);
            let n = &mut out[start];
            n.whens = whens;
            n.musts = musts;
        }
    }

    fn node_inner(
        &mut self,
        s: &'a Stmt,
        frame: FrameId,
        ns: &str,
        config: bool,
        out: &mut Vec<SNode>,
    ) {
        if !self.conditions_hold(s, frame) {
            return;
        }
        let user_ordered = s.sub_arg("ordered-by") == Some("user");
        match s.keyword.as_str() {
            "container" => {
                let mut n = self.base_node(
                    s,
                    ns,
                    SKind::Container {
                        presence: s.sub("presence").is_some(),
                    },
                    config,
                );
                self.children(s, frame, ns, n.config, &mut n.children);
                out.push(n);
            }
            "list" => {
                let keys: Vec<String> = s
                    .sub_arg("key")
                    .unwrap_or("")
                    .split_whitespace()
                    .map(|k| local(k).to_owned())
                    .collect();
                let unique = s
                    .subs_with("unique")
                    .map(|u| {
                        u.arg()
                            .split_whitespace()
                            .map(|p| p.split('/').map(local).collect::<Vec<_>>().join("/"))
                            .collect()
                    })
                    .collect();
                let (min, max) = Self::min_max(s);
                let mut n = self.base_node(
                    s,
                    ns,
                    SKind::List {
                        keys,
                        user_ordered,
                        min,
                        max,
                        unique,
                    },
                    config,
                );
                self.children(s, frame, ns, n.config, &mut n.children);
                let module = self.frames[frame].module.clone();
                if self.is_v1(&module) {
                    if let SKind::List { keys, .. } = &n.kind {
                        let empty_key = keys.iter().find(|k| {
                            n.children.iter().any(|c| {
                                &c.name == *k
                                    && matches!(&c.kind, SKind::Leaf { ty, .. } if ty.base == LeafType::Empty)
                            })
                        });
                        if let Some(k) = empty_key {
                            self.warn(
                                WarningKind::Yang11InYang10,
                                &module,
                                s.line,
                                format!("`empty` key leaf `{k}` is YANG 1.1, but this source is YANG 1.0 (declare `yang-version 1.1;`)"),
                            );
                        }
                    }
                }
                out.push(n);
            }
            "leaf" | "leaf-list" => {
                let frame2 = self.local_frame(s, frame);
                let fallback;
                let ts = match s.sub("type") {
                    Some(t) => t,
                    None => {
                        fallback = string_type(s.line);
                        &fallback
                    }
                };
                let (ty, tdefault) = self.resolve_type(ts, frame2, ns);
                let kind = if s.keyword == "leaf" {
                    SKind::Leaf {
                        ty,
                        default: s.sub_arg("default").map(str::to_owned).or(tdefault),
                        mandatory: s.sub_arg("mandatory") == Some("true"),
                    }
                } else {
                    let (min, max) = Self::min_max(s);
                    let mut defaults: Vec<String> =
                        s.subs_with("default").map(|d| d.arg().to_owned()).collect();
                    if defaults.is_empty() {
                        defaults.extend(tdefault);
                    }
                    let module = self.frames[frame].module.clone();
                    SKind::LeafList {
                        ty,
                        user_ordered,
                        yang_1_1: !self.is_v1(&module),
                        min,
                        max,
                        defaults,
                    }
                };
                out.push(self.base_node(s, ns, kind, config));
            }
            "choice" => {
                let kind = SKind::Choice {
                    default: s.sub_arg("default").map(str::to_owned),
                    mandatory: s.sub_arg("mandatory") == Some("true"),
                };
                let mut n = self.base_node(s, ns, kind, config);
                let frame2 = self.local_frame(s, frame);
                for c in &s.subs {
                    self.case_or_shorthand(c, frame2, ns, n.config, &mut n.children);
                }
                out.push(n);
            }
            "anydata" | "anyxml" => out.push(self.base_node(s, ns, SKind::Anydata, config)),
            "uses" => self.uses(s, frame, ns, config, out),
            "action" | "rpc" => {
                let mut n = self.base_node(
                    s,
                    ns,
                    if s.keyword == "rpc" {
                        SKind::Rpc
                    } else {
                        SKind::Action
                    },
                    true,
                );
                let frame2 = self.local_frame(s, frame);
                // Every rpc/action has input and output, written or not (augments target them).
                for (kw, kind) in [("input", SKind::Input), ("output", SKind::Output)] {
                    let io = s.sub(kw);
                    let empty;
                    let mut c = match io {
                        Some(io) => self.base_node(io, ns, kind, kw == "input"),
                        None => {
                            empty = Stmt {
                                keyword: kw.into(),
                                arg: None,
                                subs: vec![],
                                line: s.line,
                            };
                            self.base_node(&empty, ns, kind, kw == "input")
                        }
                    };
                    c.name = kw.to_owned();
                    if let Some(io) = io {
                        self.children(io, frame2, ns, kw == "input", &mut c.children);
                        c.musts = self.conds(io, frame2, "must", false);
                    }
                    n.children.push(c);
                }
                out.push(n);
            }
            "notification" => {
                let mut n = self.base_node(s, ns, SKind::Notification, false);
                self.children(s, frame, ns, false, &mut n.children);
                out.push(n);
            }
            _ => {}
        }
    }

    fn case_or_shorthand(
        &mut self,
        c: &'a Stmt,
        frame: FrameId,
        ns: &str,
        config: bool,
        out: &mut Vec<SNode>,
    ) {
        if c.keyword == "case" {
            if !self.conditions_hold(c, frame) {
                return;
            }
            let mut case = self.base_node(c, ns, SKind::Case, config);
            case.whens = self.conds(c, frame, "when", true);
            self.children(c, frame, ns, config, &mut case.children);
            out.push(case);
        } else if DATA_DEFS.contains(&c.keyword.as_str()) {
            let mut nodes = Vec::new();
            self.node(c, frame, ns, config, &mut nodes);
            for n in nodes {
                if matches!(n.kind, SKind::Case) {
                    out.push(n);
                    continue;
                }
                // Shorthand: an implicit case with the node's name.
                let mut case = SNode {
                    name: n.name.clone(),
                    module: ns.to_owned(),
                    kind: SKind::Case,
                    config,
                    own_config: None,
                    children: vec![],
                    when: false,
                    must: 0,
                    whens: Vec::new(),
                    musts: Vec::new(),
                    description: None,
                    status: n.status,
                };
                case.children.push(n);
                out.push(case);
            }
        }
    }

    fn uses(&mut self, s: &'a Stmt, frame: FrameId, ns: &str, config: bool, out: &mut Vec<SNode>) {
        let module = self.frames[frame].module.clone();
        let Some(d) = self.lookup(frame, s.arg(), false) else {
            self.warn(
                WarningKind::UnknownGrouping,
                &module,
                s.line,
                format!("unknown grouping `{}`", s.arg()),
            );
            return;
        };
        // RFC 7950 forbids a grouping that uses itself, directly or through
        // others. Stop at the first repeat: a depth limit alone overflows the
        // stack, and `uses g; uses g;` inside `g` would expand 2^depth times.
        if self.expanding.contains(&d) {
            self.warn(
                WarningKind::RecursiveGrouping,
                &module,
                s.line,
                format!("grouping `{}` uses itself", s.arg()),
            );
            return;
        }
        if self.depth > 64 {
            self.warn(
                WarningKind::GroupingTooDeep,
                &module,
                s.line,
                format!("grouping `{}` nests too deeply", s.arg()),
            );
            return;
        }
        let (gstmt, gframe) = (self.defs[d].stmt, self.defs[d].frame);
        self.depth += 1;
        self.expanding.push(d);
        let mut nodes = Vec::new();
        self.children(gstmt, gframe, ns, config, &mut nodes);
        self.expanding.pop();
        self.depth -= 1;
        for r in s.subs_with("refine") {
            let path = schema_path(r.arg());
            let musts = self.conds(r, frame, "must", false);
            match find_schema_mut(&mut nodes, &path) {
                Some(t) => {
                    refine(t, r);
                    t.musts.extend(musts);
                }
                // The target is in the grouping, but an `if-feature` that is false
                // left it out (RFC 7950 §7.13.2: the target is a node of the grouping).
                None if self.left_out_by_feature(d, ns, config, &path) => {}
                None => self.warn(
                    WarningKind::RefineTargetNotFound,
                    &module,
                    r.line,
                    format!("refine target `{}` not found", r.arg()),
                ),
            }
        }
        // An `if-feature` of a refine adds to those of its target (RFC 7950 §7.13.2).
        // This runs after every other refinement, so a refine below a target that
        // goes is not reported as a missing target.
        for r in s.subs_with("refine") {
            if r.sub("if-feature").is_some() && !self.conditions_hold(r, frame) {
                remove_schema(&mut nodes, &schema_path(r.arg()));
            }
        }
        for a in s.subs_with("augment") {
            if !self.conditions_hold(a, frame) {
                continue;
            }
            let path = schema_path(a.arg());
            let Some(target) = find_schema(&nodes, &path) else {
                self.warn(
                    WarningKind::AugmentTargetNotFound,
                    &module,
                    a.line,
                    format!("augment target `{}` not found in grouping", a.arg()),
                );
                continue;
            };
            let (tconfig, is_choice) = (target.config, matches!(target.kind, SKind::Choice { .. }));
            let mut add = Vec::new();
            self.augment_body(a, frame, ns, tconfig, is_choice, &mut add);
            if let Some(t) = find_schema_mut(&mut nodes, &path) {
                t.children.extend(add);
            }
        }
        // A `when` on the `uses` conditions every node it adds.
        if s.sub("when").is_some() {
            let whens = self.conds(s, frame, "when", true);
            for n in &mut nodes {
                n.when = true;
                n.whens.extend(whens.iter().cloned());
            }
        }
        out.extend(nodes);
    }

    fn augment_body(
        &mut self,
        a: &'a Stmt,
        frame: FrameId,
        ns: &str,
        config: bool,
        choice: bool,
        out: &mut Vec<SNode>,
    ) {
        let frame = self.local_frame(a, frame);
        let start = out.len();
        for s in &a.subs {
            if choice {
                self.case_or_shorthand(s, frame, ns, config, out);
            } else if s.keyword == "case" {
                // Augmenting a choice from a path that ends at a case is not valid; ignore.
            } else if DATA_DEFS.contains(&s.keyword.as_str())
                || matches!(s.keyword.as_str(), "action" | "notification")
            {
                self.node(s, frame, ns, config, out);
            }
        }
        // A `when` on the augment conditions every node it adds.
        if a.sub("when").is_some() {
            let whens = self.conds(a, frame, "when", true);
            for n in &mut out[start..] {
                n.when = true;
                n.whens.extend(whens.iter().cloned());
            }
        }
    }
}

fn refine(t: &mut SNode, r: &Stmt) {
    if let Some(c) = r.sub_arg("config") {
        set_config(t, c != "false");
    }
    if let Some(d) = r.sub_arg("description") {
        t.description = Some(d.to_owned());
    }
    t.must += r.subs_with("must").count();
    let (min, max) = Compiler::min_max(r);
    match &mut t.kind {
        SKind::Leaf {
            default, mandatory, ..
        } => {
            if let Some(d) = r.sub_arg("default") {
                *default = Some(d.to_owned());
            }
            if let Some(m) = r.sub_arg("mandatory") {
                *mandatory = m == "true";
            }
        }
        SKind::Choice { default, mandatory } => {
            if let Some(d) = r.sub_arg("default") {
                *default = Some(d.to_owned());
            }
            if let Some(m) = r.sub_arg("mandatory") {
                *mandatory = m == "true";
            }
        }
        SKind::Container { presence } => {
            if r.sub("presence").is_some() {
                *presence = true;
            }
        }
        SKind::List { min: a, max: b, .. } => {
            if r.sub("min-elements").is_some() {
                *a = min;
            }
            if r.sub("max-elements").is_some() {
                *b = max;
            }
        }
        SKind::LeafList {
            min: a,
            max: b,
            defaults,
            ..
        } => {
            if r.sub("min-elements").is_some() {
                *a = min;
            }
            if r.sub("max-elements").is_some() {
                *b = max;
            }
            let d: Vec<String> = r.subs_with("default").map(|d| d.arg().to_owned()).collect();
            if !d.is_empty() {
                *defaults = d;
            }
        }
        _ => {}
    }
}

/// Compile every module in `sources` (submodules are folded into their modules).
pub(crate) fn compile(
    sources: &BTreeMap<String, Source>,
    chosen: &BTreeMap<String, BTreeSet<String>>,
) -> Output {
    let mut c = Compiler {
        sources,
        frames: Vec::new(),
        defs: Vec::new(),
        mods: HashMap::new(),
        warnings: Vec::new(),
        depth: 0,
        expanding: Vec::new(),
        chosen,
        feature_memo: HashMap::new(),
        all_features: false,
    };
    let mut modules = Vec::new();
    let mut prefixes = HashMap::new();

    // Frames and prefix tables first: groupings and typedefs may be used across modules.
    let names: Vec<String> = sources
        .iter()
        .filter(|(_, s)| s.stmt.keyword == "module")
        .map(|(n, _)| n.clone())
        .collect();
    for name in &names {
        let stmts = c.module_stmts(name);
        let m = stmts[0];
        let prefix = m.sub_arg("prefix").unwrap_or(name).to_owned();
        let mut imports = HashMap::new();
        let mut scopes = HashMap::new();
        for st in &stmts {
            let own = match st.sub("belongs-to") {
                Some(b) => b.sub_arg("prefix").unwrap_or(&prefix),
                None => prefix.as_str(),
            };
            let mut scope = HashMap::from([(own.to_owned(), name.clone())]);
            for i in st.subs_with("import") {
                scope.insert(
                    i.sub_arg("prefix").unwrap_or(i.arg()).to_owned(),
                    i.arg().to_owned(),
                );
            }
            imports.extend(scope.clone());
            scopes.insert(st.arg().to_owned(), scope);
        }
        // a frame for each source, and each sees the typedefs and groupings of all
        let tops: HashMap<String, FrameId> = stmts
            .iter()
            .map(|st| (st.arg().to_owned(), c.new_frame(name, None, &[*st])))
            .collect();
        let (mut typedefs, mut groupings) = (HashMap::new(), HashMap::new());
        for st in stmts.iter().rev() {
            let f = &c.frames[tops[st.arg()]];
            typedefs.extend(f.typedefs.clone());
            groupings.extend(f.groupings.clone());
        }
        for f in tops.values() {
            c.frames[*f].typedefs = typedefs.clone();
            c.frames[*f].groupings = groupings.clone();
        }
        let top = tops[m.arg()];
        c.mods.insert(
            name.clone(),
            ModCtx {
                imports,
                scopes,
                top,
                tops,
            },
        );
        prefixes.insert(prefix.clone(), name.clone());
        let src = &sources[name];
        let mut version = YangVersion::V1;
        for st in &stmts {
            if let Some(v) = st.sub("yang-version") {
                match YangVersion::parse(v.arg()) {
                    Some(parsed) => {
                        if std::ptr::eq(*st, m) {
                            version = parsed;
                        }
                    }
                    None => c.warn(
                        WarningKind::InvalidYangVersion,
                        name,
                        v.line,
                        format!(
                            "yang-version `{}` is not `1` or `1.1`; read as YANG 1.0",
                            v.arg()
                        ),
                    ),
                }
            }
        }
        modules.push(ModuleInfo {
            version,
            name: name.clone(),
            prefix,
            namespace: m.sub_arg("namespace").unwrap_or("").to_owned(),
            revision: stmts
                .iter()
                .flat_map(|s| s.subs_with("revision"))
                .map(|r| r.arg().to_owned())
                .max(),
            file: src.file.clone(),
            submodules: {
                let mut subs: Vec<(String, Option<String>)> = stmts[1..]
                    .iter()
                    .map(|st| {
                        let rev = st.subs_with("revision").map(Stmt::arg).max();
                        (st.arg().to_owned(), rev.map(str::to_owned))
                    })
                    .collect();
                subs.sort();
                subs
            },
            deviations: Vec::new(),
            implemented: false,
        });
    }

    // The modules that deviate each module (RFC 8525 §3): the module of the first node of
    // the target, by the prefixes of the source that has the `deviation`.
    let mut deviators: HashMap<String, BTreeSet<String>> = HashMap::new();
    for name in &names {
        for st in c.module_stmts(name) {
            for d in st.subs_with("deviation") {
                let first = d
                    .arg()
                    .trim_start_matches('/')
                    .split('/')
                    .next()
                    .unwrap_or("");
                let Some((prefix, _)) = first.split_once(':') else {
                    continue;
                };
                let target = c.mods[name]
                    .scopes
                    .get(st.arg())
                    .and_then(|scope| scope.get(prefix));
                if let Some(target) = target.filter(|t| *t != name) {
                    deviators
                        .entry(target.clone())
                        .or_default()
                        .insert(name.clone());
                }
            }
        }
    }
    for m in &mut modules {
        if let Some(by) = deviators.remove(&m.name) {
            m.deviations = by.into_iter().collect();
        }
    }

    // Identities.
    let mut identities: HashMap<QName, Vec<QName>> = HashMap::new();
    for name in &names {
        for st in c.module_stmts(name) {
            let top = c.top_for(name, st.arg());
            for i in st.subs_with("identity") {
                if !c.conditions_hold(i, top) {
                    continue;
                }
                let bases = i.subs_with("base").map(|b| c.qname(top, b.arg())).collect();
                identities.insert((name.clone(), i.arg().to_owned()), bases);
            }
        }
    }

    // Data trees.
    let mut roots = Vec::new();
    let mut ops = Vec::new();
    let mut augments = Vec::new();
    let mut deviations = Vec::new();
    let mut annotations = Vec::new();
    let mut structures = Vec::new();
    let mut sx_augments = Vec::new();
    for name in &names {
        for st in c.module_stmts(name) {
            let top = c.top_for(name, st.arg());
            for s in &st.subs {
                if let Some((px, kw)) = s.keyword.split_once(':') {
                    use super::StructureKind as K;
                    match (c.module_of_prefix(top, px).as_deref(), kw) {
                        (Some("ietf-yang-metadata"), "annotation") => {
                            if let Some(a) = c.annotation(s, top, name) {
                                annotations.push(a);
                            }
                            continue;
                        }
                        (Some("ietf-yang-structure-ext"), "structure") => {
                            structures.push(c.structure(s, top, name, K::Structure));
                            continue;
                        }
                        (Some("ietf-restconf"), "yang-data") => {
                            structures.push(c.structure(s, top, name, K::YangData));
                            continue;
                        }
                        (Some("ietf-yang-structure-ext"), "augment-structure") => {
                            sx_augments.push((s, top, name.clone()));
                            continue;
                        }
                        _ => {}
                    }
                }
                match s.keyword.as_str() {
                    "rpc" | "notification" => c.node(s, top, name, true, &mut ops),
                    "augment" => {
                        if c.conditions_hold(s, top) {
                            augments.push((s, top, name.clone()))
                        }
                    }
                    "deviation" => deviations.push((s, top, name.clone())),
                    k if DATA_DEFS.contains(&k) => c.node(s, top, name, true, &mut roots),
                    _ => {}
                }
            }
        }
    }

    // Module-level augments, repeated until no more targets appear.
    loop {
        let mut progress = false;
        let mut left = Vec::new();
        for (a, frame, ns) in augments {
            let path = schema_path(a.arg());
            let target = find_schema(&roots, &path).or_else(|| find_schema(&ops, &path));
            match target {
                Some(t) => {
                    let (tconfig, is_choice) = (t.config, matches!(t.kind, SKind::Choice { .. }));
                    let mut add = Vec::new();
                    c.augment_body(a, frame, &ns, tconfig, is_choice, &mut add);
                    let t = match find_schema_mut(&mut roots, &path) {
                        Some(t) => t,
                        None => find_schema_mut(&mut ops, &path).unwrap(),
                    };
                    t.children.extend(add);
                    progress = true;
                }
                None => left.push((a, frame, ns)),
            }
        }
        augments = left;
        if !progress || augments.is_empty() {
            break;
        }
    }
    for (a, _, ns) in &augments {
        c.warn(
            WarningKind::AugmentTargetNotFound,
            ns,
            a.line,
            format!("augment target `{}` not found", a.arg()),
        );
    }

    // Deviations (RFC 7950 §7.20.3.2).
    for (d, frame, ns) in deviations {
        let path = schema_path(d.arg());
        if !d.subs_with("deviate").any(|x| x.arg() == "not-supported") {
            let target = match find_schema_mut(&mut roots, &path) {
                Some(t) => Some(t),
                None => find_schema_mut(&mut ops, &path),
            };
            let Some(t) = target else {
                c.warn(
                    WarningKind::DeviationTargetNotFound,
                    &ns,
                    d.line,
                    format!("deviation target `{}` not found", d.arg()),
                );
                continue;
            };
            for dv in d.subs_with("deviate") {
                c.deviate(t, dv, frame, &ns);
            }
            continue;
        }
        {
            let (parent, last) = path.split_at(path.len().saturating_sub(1));
            let siblings = if parent.is_empty() {
                Some(&mut roots)
            } else {
                find_schema_mut(&mut roots, parent).map(|p| &mut p.children)
            };
            match (siblings, last.first()) {
                (Some(sib), Some(l)) => sib.retain(|n| &n.name != l),
                _ => c.warn(
                    WarningKind::DeviationTargetNotFound,
                    &ns,
                    d.line,
                    format!("deviation target `{}` not found", d.arg()),
                ),
            }
        }
    }

    // RFC 7950 7.21.1: no node below a node with `config false` has `config true`. A
    // `refine` or a deviation can give `config true` below it: the parent wins.
    for r in &mut roots {
        apply_config(r, true);
    }

    let mut features = Vec::new();
    for name in &names {
        let stmts = c.module_stmts(name);
        for f in stmts.iter().flat_map(|st| st.subs_with("feature")) {
            let enabled = c.feature_on(name, f.arg()).unwrap_or(false);
            features.push(FeatureInfo {
                module: name.clone(),
                name: f.arg().to_owned(),
                enabled,
            });
        }
    }

    let circular = circular_leafrefs(&roots);
    c.augment_structures(&mut structures, sx_augments);
    c.check_structure_names(&structures, &roots, &ops);
    structures.sort_by(|a: &super::Structure, b| (&a.module, &a.name).cmp(&(&b.module, &b.name)));
    annotations.sort_by(|a: &super::Annotation, b| (&a.module, &a.name).cmp(&(&b.module, &b.name)));
    Output {
        features,
        modules,
        roots,
        ops,
        annotations,
        structures,
        identities,
        prefixes,
        warnings: {
            let mut w = c.warnings;
            w.extend(super::version::check(sources));
            w.extend(super::status::check(sources));
            w.extend(circular);
            w
        },
    }
}

/// The leaves of the data tree with the names from the root, in the order of the tree.
fn leaves<'a>(
    nodes: &'a [SNode],
    names: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, &'a SNode)>,
) {
    for n in nodes {
        let data = n.is_data();
        if data {
            names.push(n.name.clone());
        }
        match &n.kind {
            SKind::Leaf { .. } | SKind::LeafList { .. } => out.push((names.clone(), n)),
            SKind::Container { .. } | SKind::List { .. } | SKind::Choice { .. } | SKind::Case => {
                leaves(&n.children, names, out)
            }
            _ => {}
        }
        if data {
            names.pop();
        }
    }
}

/// The leafref types of a type: itself, or the members of a union.
fn leafref_paths<'a>(ty: &'a Type, out: &mut Vec<&'a Type>) {
    if ty.base == LeafType::Leafref && ty.path.is_some() {
        out.push(ty);
    }
    for member in &ty.union {
        leafref_paths(member, out);
    }
}

/// `names` without the module of each name, as the paths of [`leaves`] are.
fn unqualified(names: &[String]) -> Vec<String> {
    let local = |n: &String| n.rsplit_once(':').map_or(n.clone(), |(_, l)| l.to_owned());
    names.iter().map(local).collect()
}

/// "There MUST NOT be any circular chains of leafrefs" (RFC 7950 §9.9). One warning for
/// each leaf that is in such a chain.
fn circular_leafrefs(roots: &[SNode]) -> Vec<Warning> {
    let mut all = Vec::new();
    leaves(roots, &mut Vec::new(), &mut all);
    // the leaves that the leafrefs of each leaf point to
    let mut to: HashMap<&[String], Vec<Vec<String>>> = HashMap::new();
    for (names, node) in &all {
        let (SKind::Leaf { ty, .. } | SKind::LeafList { ty, .. }) = &node.kind else {
            continue;
        };
        let mut paths = Vec::new();
        leafref_paths(ty, &mut paths);
        if !paths.is_empty() {
            let targets = paths.iter().filter_map(|t| super::leafref_names(t, names));
            to.insert(names, targets.map(|t| unqualified(&t)).collect());
        }
    }
    let mut out = Vec::new();
    for (names, node) in &all {
        if !to.contains_key(names.as_slice()) {
            continue;
        }
        // each leaf that the chains from this leaf come to
        let mut seen: Vec<&[String]> = Vec::new();
        let mut next: Vec<&[String]> = vec![names];
        let mut circular = false;
        while let Some(at) = next.pop() {
            for target in to.get(at).into_iter().flatten() {
                if target == names {
                    circular = true;
                } else if !seen.contains(&target.as_slice()) {
                    seen.push(target);
                    next.push(target);
                }
            }
        }
        if circular {
            out.push(Warning {
                kind: WarningKind::CircularLeafref,
                module: node.module.clone(),
                line: 0,
                message: format!(
                    "the leafref of `/{}` is in a circular chain of leafrefs",
                    names.join("/")
                ),
            });
        }
    }
    out
}

/// The `error-message` and `error-app-tag` of a restriction statement.
fn error_text(s: &Stmt) -> ErrorText {
    ErrorText {
        message: s.sub_arg("error-message").map(str::to_owned),
        app_tag: s.sub_arg("error-app-tag").map(str::to_owned),
    }
}
