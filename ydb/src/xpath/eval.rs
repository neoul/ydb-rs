//! Evaluation of the expression tree (XPath 1.0 §2, §3).

use super::func;
use super::parse::{Arith, Axis, Cmp, Expr, Step, Test};
use super::{err, Context, Value, XNode, XPathError};

type R<N> = Result<Value<N>, XPathError>;

pub(super) fn eval<N: XNode>(e: &Expr, ctx: &Context<'_, N>) -> R<N> {
    match e {
        Expr::Or(a, b) => {
            // The right operand is not evaluated if the left one is true (§3.4).
            Ok(Value::Bool(
                eval(a, ctx)?.to_bool() || eval(b, ctx)?.to_bool(),
            ))
        }
        Expr::And(a, b) => Ok(Value::Bool(
            eval(a, ctx)?.to_bool() && eval(b, ctx)?.to_bool(),
        )),
        Expr::Cmp(op, a, b) => Ok(Value::Bool(compare(*op, &eval(a, ctx)?, &eval(b, ctx)?))),
        Expr::Arith(op, a, b) => {
            let (x, y) = (eval(a, ctx)?.to_num(), eval(b, ctx)?.to_num());
            Ok(Value::Num(match op {
                Arith::Add => x + y,
                Arith::Sub => x - y,
                Arith::Mul => x * y,
                Arith::Div => x / y,
                Arith::Mod => x % y,
            }))
        }
        Expr::Neg(a) => Ok(Value::Num(-eval(a, ctx)?.to_num())),
        Expr::Union(a, b) => {
            let (x, y) = (
                node_set(eval(a, ctx)?, "`|`")?,
                node_set(eval(b, ctx)?, "`|`")?,
            );
            let mut all = x;
            all.extend(y);
            Ok(Value::NodeSet(normalize(all)))
        }
        Expr::Path { absolute, steps } => {
            let start = if *absolute {
                vec![root_of(&ctx.node)]
            } else {
                vec![ctx.node.clone()]
            };
            Ok(Value::NodeSet(apply_steps(start, steps, ctx)?))
        }
        Expr::Filter(inner, preds) => {
            let nodes = node_set(eval(inner, ctx)?, "a predicate")?;
            // A predicate on a filter expression uses the child axis: document order (§3.3).
            Ok(Value::NodeSet(filter(nodes, preds, ctx)?))
        }
        Expr::PathFrom(inner, steps) => {
            let nodes = node_set(eval(inner, ctx)?, "`/`")?;
            Ok(Value::NodeSet(apply_steps(nodes, steps, ctx)?))
        }
        Expr::Literal(s) => Ok(Value::Str(s.clone())),
        Expr::Number(n) => Ok(Value::Num(*n)),
        Expr::Var(v) => err(format!("variable `${v}` is not bound")),
        Expr::Call(name, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, ctx)?);
            }
            if let Some(r) = func::core(name, &vals, ctx) {
                return r;
            }
            if let Some(lib) = ctx.library {
                if let Some(r) = lib.call(name, &vals, ctx) {
                    return r;
                }
            }
            err(format!("unknown function `{name}`"))
        }
    }
}

fn node_set<N: XNode>(v: Value<N>, what: &str) -> Result<Vec<N>, XPathError> {
    match v {
        Value::NodeSet(n) => Ok(n),
        _ => err(format!("{what} needs a node-set")),
    }
}

fn root_of<N: XNode>(n: &N) -> N {
    let mut cur = n.clone();
    while let Some(p) = cur.parent() {
        cur = p;
    }
    cur
}

/// Document order, no duplicates.
fn normalize<N: XNode>(mut nodes: Vec<N>) -> Vec<N> {
    nodes.sort_by_cached_key(XNode::order);
    nodes.dedup();
    nodes
}

fn apply_steps<N: XNode>(
    start: Vec<N>,
    steps: &[Step],
    ctx: &Context<'_, N>,
) -> Result<Vec<N>, XPathError> {
    let mut cur = start;
    for step in steps {
        let matcher = Matcher::new(&step.test, ctx)?;
        let mut next = Vec::new();
        for n in &cur {
            // a child step by name need not make the other children
            let on_axis = match (step.axis, &matcher) {
                (Axis::Child, Matcher::Name { local, .. }) => n.children_named(local),
                (a, _) => axis(a, n),
            };
            let cand: Vec<N> = on_axis
                .into_iter()
                .filter(|c| matcher.matches(c) && c.visible())
                .collect();
            next.extend(filter(cand, &step.preds, ctx)?);
        }
        cur = normalize(next);
    }
    Ok(cur)
}

/// Apply predicates in turn; positions count in the order of `nodes` (§2.4).
fn filter<N: XNode>(
    mut nodes: Vec<N>,
    preds: &[Expr],
    ctx: &Context<'_, N>,
) -> Result<Vec<N>, XPathError> {
    for p in preds {
        let size = nodes.len();
        let mut keep = Vec::new();
        for (i, n) in nodes.into_iter().enumerate() {
            let pos = i + 1;
            let v = eval(p, &ctx.at(n.clone(), pos, size))?;
            let ok = match v {
                Value::Num(x) => x == pos as f64,
                other => other.to_bool(),
            };
            if ok {
                keep.push(n);
            }
        }
        nodes = keep;
    }
    Ok(nodes)
}

enum Matcher {
    All,
    /// Any element: every node but the root.
    Element,
    Nothing,
    Ns(String),
    Name {
        ns: String,
        local: String,
    },
}

impl Matcher {
    fn new<N: XNode>(t: &Test, ctx: &Context<'_, N>) -> Result<Matcher, XPathError> {
        let resolve = |p: &str| {
            (ctx.prefixes)(p).ok_or_else(|| XPathError(format!("prefix `{p}` is not declared")))
        };
        Ok(match t {
            Test::Node => Matcher::All,
            Test::NoNodes => Matcher::Nothing,
            Test::Any => Matcher::Element,
            Test::NsAny(p) => Matcher::Ns(resolve(p)?),
            Test::Name(Some(p), l) => Matcher::Name {
                ns: resolve(p)?,
                local: l.clone(),
            },
            // An unprefixed name is in the namespace of the context (RFC 7950 §6.4.1).
            Test::Name(None, l) => Matcher::Name {
                ns: ctx.default_ns.clone().unwrap_or_default(),
                local: l.clone(),
            },
        })
    }

    fn matches<N: XNode>(&self, n: &N) -> bool {
        match self {
            Matcher::Nothing => false,
            Matcher::All => true,
            Matcher::Element => n.name().is_some(),
            Matcher::Ns(ns) => n.name().is_some_and(|(x, _)| x == *ns),
            Matcher::Name { ns, local } => n.name().is_some_and(|(x, l)| x == *ns && l == *local),
        }
    }
}

/// The nodes on `a` from `n`, in axis order: document order for forward axes,
/// reverse document order for reverse axes (§2.4).
fn axis<N: XNode>(a: Axis, n: &N) -> Vec<N> {
    match a {
        Axis::Child => n.children(),
        Axis::Descendant => descendants(n),
        Axis::DescendantOrSelf => {
            let mut v = vec![n.clone()];
            v.extend(descendants(n));
            v
        }
        Axis::Parent => n.parent().into_iter().collect(),
        Axis::Ancestor => ancestors(n),
        Axis::AncestorOrSelf => {
            let mut v = vec![n.clone()];
            v.extend(ancestors(n));
            v
        }
        Axis::Itself => vec![n.clone()],
        Axis::FollowingSibling => siblings(n).1,
        Axis::PrecedingSibling => {
            let mut v = siblings(n).0;
            v.reverse();
            v
        }
        Axis::Following => {
            let mut out = Vec::new();
            let mut cur = n.clone();
            loop {
                for s in siblings(&cur).1 {
                    out.push(s.clone());
                    out.extend(descendants(&s));
                }
                match cur.parent() {
                    Some(p) => cur = p,
                    None => return out,
                }
            }
        }
        Axis::Preceding => {
            let mut out = Vec::new();
            let mut cur = n.clone();
            loop {
                let mut before = siblings(&cur).0;
                before.reverse();
                for s in before {
                    let mut sub = vec![s.clone()];
                    sub.extend(descendants(&s));
                    sub.reverse();
                    out.extend(sub);
                }
                match cur.parent() {
                    Some(p) => cur = p,
                    None => return out,
                }
            }
        }
        // YANG data has no attributes and no namespace nodes.
        Axis::Attribute | Axis::Namespace => Vec::new(),
    }
}

fn descendants<N: XNode>(n: &N) -> Vec<N> {
    let mut out = Vec::new();
    for c in n.children() {
        out.push(c.clone());
        out.extend(descendants(&c));
    }
    out
}

fn ancestors<N: XNode>(n: &N) -> Vec<N> {
    let mut out = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        cur = p.parent();
        out.push(p);
    }
    out
}

/// Siblings before and after `n`, each in document order.
fn siblings<N: XNode>(n: &N) -> (Vec<N>, Vec<N>) {
    let Some(p) = n.parent() else {
        return (Vec::new(), Vec::new());
    };
    let all = p.children();
    match all.iter().position(|c| c == n) {
        Some(i) => (all[..i].to_vec(), all[i + 1..].to_vec()),
        None => (Vec::new(), Vec::new()),
    }
}

// --- comparisons (§3.4) -----------------------------------------------------

enum Prim {
    Bool(bool),
    Num(f64),
    Str(String),
}

fn compare<N: XNode>(op: Cmp, a: &Value<N>, b: &Value<N>) -> bool {
    use Value::NodeSet;
    match (a, b) {
        (NodeSet(x), NodeSet(y)) => x.iter().any(|m| {
            y.iter().any(|n| {
                prim_cmp(
                    op,
                    &Prim::Str(m.string_value()),
                    &Prim::Str(n.string_value()),
                )
            })
        }),
        (NodeSet(x), other) => node_vs_prim(op, x, other, true),
        (other, NodeSet(y)) => node_vs_prim(op, y, other, false),
        _ => prim_cmp(op, &prim(a), &prim(b)),
    }
}

fn prim<N: XNode>(v: &Value<N>) -> Prim {
    match v {
        Value::Bool(b) => Prim::Bool(*b),
        Value::Num(n) => Prim::Num(*n),
        Value::Str(s) => Prim::Str(s.clone()),
        Value::NodeSet(_) => Prim::Bool(v.to_bool()),
    }
}

fn node_vs_prim<N: XNode>(op: Cmp, nodes: &[N], other: &Value<N>, nodes_left: bool) -> bool {
    let o = prim(other);
    if let Prim::Bool(b) = o {
        // A node-set compared with a boolean is converted to a boolean first.
        let ns = Prim::Bool(!nodes.is_empty());
        return if nodes_left {
            prim_cmp(op, &ns, &Prim::Bool(b))
        } else {
            prim_cmp(op, &Prim::Bool(b), &ns)
        };
    }
    nodes.iter().any(|n| {
        let np = match o {
            Prim::Num(_) => Prim::Num(func::string_to_number(&n.string_value())),
            _ => Prim::Str(n.string_value()),
        };
        let o2 = match &o {
            Prim::Num(x) => Prim::Num(*x),
            Prim::Str(s) => Prim::Str(s.clone()),
            Prim::Bool(x) => Prim::Bool(*x),
        };
        if nodes_left {
            prim_cmp(op, &np, &o2)
        } else {
            prim_cmp(op, &o2, &np)
        }
    })
}

fn to_num(p: &Prim) -> f64 {
    match p {
        Prim::Bool(b) => f64::from(u8::from(*b)),
        Prim::Num(n) => *n,
        Prim::Str(s) => func::string_to_number(s),
    }
}

fn to_bool(p: &Prim) -> bool {
    match p {
        Prim::Bool(b) => *b,
        Prim::Num(n) => *n != 0.0 && !n.is_nan(),
        Prim::Str(s) => !s.is_empty(),
    }
}

fn prim_cmp(op: Cmp, a: &Prim, b: &Prim) -> bool {
    if matches!(op, Cmp::Eq | Cmp::Neq) {
        let eq = if matches!(a, Prim::Bool(_)) || matches!(b, Prim::Bool(_)) {
            to_bool(a) == to_bool(b)
        } else if matches!(a, Prim::Num(_)) || matches!(b, Prim::Num(_)) {
            to_num(a) == to_num(b)
        } else {
            match (a, b) {
                (Prim::Str(x), Prim::Str(y)) => x == y,
                _ => false,
            }
        };
        return if op == Cmp::Eq { eq } else { !eq };
    }
    let (x, y) = (to_num(a), to_num(b));
    match op {
        Cmp::Lt => x < y,
        Cmp::Le => x <= y,
        Cmp::Gt => x > y,
        Cmp::Ge => x >= y,
        Cmp::Eq | Cmp::Neq => unreachable!(),
    }
}
