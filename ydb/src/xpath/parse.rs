//! XPath 1.0 grammar rules [1]-[27] (§2, §3) as a recursive-descent parser. The
//! abbreviations of §2.5 are expanded while parsing.

use super::lex::Tok;
use super::{err, XPathError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    Itself,
}

impl Axis {
    fn from_name(n: &str) -> Option<Axis> {
        Some(match n {
            "ancestor" => Axis::Ancestor,
            "ancestor-or-self" => Axis::AncestorOrSelf,
            "attribute" => Axis::Attribute,
            "child" => Axis::Child,
            "descendant" => Axis::Descendant,
            "descendant-or-self" => Axis::DescendantOrSelf,
            "following" => Axis::Following,
            "following-sibling" => Axis::FollowingSibling,
            "namespace" => Axis::Namespace,
            "parent" => Axis::Parent,
            "preceding" => Axis::Preceding,
            "preceding-sibling" => Axis::PrecedingSibling,
            "self" => Axis::Itself,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) enum Test {
    /// `*`
    Any,
    /// `prefix:*`
    NsAny(String),
    /// `name` or `prefix:name`
    Name(Option<String>, String),
    /// `text()`, `comment()`, `processing-instruction()`: YANG data has none.
    NoNodes,
    /// `node()`
    Node,
}

#[derive(Clone, Debug)]
pub(super) struct Step {
    pub axis: Axis,
    pub test: Test,
    pub preds: Vec<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cmp {
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone, Debug)]
pub(super) enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Cmp(Cmp, Box<Expr>, Box<Expr>),
    Arith(Arith, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Union(Box<Expr>, Box<Expr>),
    /// A location path.
    Path {
        absolute: bool,
        steps: Vec<Step>,
    },
    /// `FilterExpr Predicate*`
    Filter(Box<Expr>, Vec<Expr>),
    /// `FilterExpr '/' RelativeLocationPath`
    PathFrom(Box<Expr>, Vec<Step>),
    Literal(String),
    Number(f64),
    Var(String),
    Call(String, Vec<Expr>),
}

pub(super) fn parse(toks: Vec<Tok>) -> Result<Expr, XPathError> {
    let mut p = Parser { toks, pos: 0 };
    let e = p.or()?;
    match p.peek() {
        None => Ok(e),
        Some(t) => err(format!("unexpected `{}`", show(t))),
    }
}

fn show(t: &Tok) -> String {
    match t {
        Tok::Name(n) | Tok::OpName(n) | Tok::Var(n) => n.clone(),
        Tok::Literal(s) => format!("\"{s}\""),
        Tok::Number(n) => n.to_string(),
        other => format!("{other:?}"),
    }
}

const NODE_TYPES: &[&str] = &["comment", "text", "processing-instruction", "node"];

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.toks.get(self.pos + n)
    }

    fn bump(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, t: &Tok, what: &str) -> Result<(), XPathError> {
        if self.eat(t) {
            Ok(())
        } else {
            err(format!("expected {what}"))
        }
    }

    fn eat_op(&mut self, name: &str) -> bool {
        if matches!(self.peek(), Some(Tok::OpName(n)) if n == name) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    // [21] OrExpr
    fn or(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.and()?;
        while self.eat_op("or") {
            e = Expr::Or(Box::new(e), Box::new(self.and()?));
        }
        Ok(e)
    }

    // [22] AndExpr
    fn and(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.equality()?;
        while self.eat_op("and") {
            e = Expr::And(Box::new(e), Box::new(self.equality()?));
        }
        Ok(e)
    }

    // [23] EqualityExpr
    fn equality(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.relational()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Eq) => Cmp::Eq,
                Some(Tok::Neq) => Cmp::Neq,
                _ => return Ok(e),
            };
            self.pos += 1;
            e = Expr::Cmp(op, Box::new(e), Box::new(self.relational()?));
        }
    }

    // [24] RelationalExpr
    fn relational(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.additive()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Lt) => Cmp::Lt,
                Some(Tok::Le) => Cmp::Le,
                Some(Tok::Gt) => Cmp::Gt,
                Some(Tok::Ge) => Cmp::Ge,
                _ => return Ok(e),
            };
            self.pos += 1;
            e = Expr::Cmp(op, Box::new(e), Box::new(self.additive()?));
        }
    }

    // [25] AdditiveExpr
    fn additive(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Plus) => Arith::Add,
                Some(Tok::Minus) => Arith::Sub,
                _ => return Ok(e),
            };
            self.pos += 1;
            e = Expr::Arith(op, Box::new(e), Box::new(self.multiplicative()?));
        }
    }

    // [26] MultiplicativeExpr
    fn multiplicative(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Multiply) => Arith::Mul,
                Some(Tok::OpName(n)) if n == "div" => Arith::Div,
                Some(Tok::OpName(n)) if n == "mod" => Arith::Mod,
                _ => return Ok(e),
            };
            self.pos += 1;
            e = Expr::Arith(op, Box::new(e), Box::new(self.unary()?));
        }
    }

    // [27] UnaryExpr
    fn unary(&mut self) -> Result<Expr, XPathError> {
        if self.eat(&Tok::Minus) {
            return Ok(Expr::Neg(Box::new(self.unary()?)));
        }
        self.union()
    }

    // [18] UnionExpr
    fn union(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.path_expr()?;
        while self.eat(&Tok::Pipe) {
            e = Expr::Union(Box::new(e), Box::new(self.path_expr()?));
        }
        Ok(e)
    }

    fn is_function_call(&self) -> bool {
        matches!(self.peek(), Some(Tok::Name(n)) if !NODE_TYPES.contains(&n.as_str()))
            && self.peek_at(1) == Some(&Tok::LParen)
    }

    // [19] PathExpr
    fn path_expr(&mut self) -> Result<Expr, XPathError> {
        match self.peek() {
            Some(Tok::Slash | Tok::SlashSlash) => self.absolute_path(),
            Some(Tok::Literal(_) | Tok::Number(_) | Tok::LParen | Tok::Var(_)) => self.filter(),
            _ if self.is_function_call() => self.filter(),
            Some(_) => {
                let steps = self.relative_steps()?;
                Ok(Expr::Path {
                    absolute: false,
                    steps,
                })
            }
            None => err("unexpected end of expression"),
        }
    }

    fn starts_step(&self) -> bool {
        matches!(
            self.peek(),
            Some(Tok::Name(_) | Tok::Star | Tok::Dot | Tok::DotDot | Tok::At)
        )
    }

    // [2] AbsoluteLocationPath, [10]
    fn absolute_path(&mut self) -> Result<Expr, XPathError> {
        let mut steps = Vec::new();
        if self.eat(&Tok::SlashSlash) {
            steps.push(descendant_or_self());
            steps.extend(self.relative_steps()?);
        } else {
            self.pos += 1; // '/'
            if self.starts_step() {
                steps = self.relative_steps()?;
            }
        }
        Ok(Expr::Path {
            absolute: true,
            steps,
        })
    }

    // [3] RelativeLocationPath, [11]
    fn relative_steps(&mut self) -> Result<Vec<Step>, XPathError> {
        let mut steps = vec![self.step()?];
        loop {
            let double = if self.eat(&Tok::Slash) {
                false
            } else if self.eat(&Tok::SlashSlash) {
                true
            } else {
                return Ok(steps);
            };
            if double {
                steps.push(descendant_or_self());
            }
            steps.push(self.step()?);
        }
    }

    // [4] Step, [12] AbbreviatedStep
    fn step(&mut self) -> Result<Step, XPathError> {
        if self.eat(&Tok::Dot) {
            return Ok(Step {
                axis: Axis::Itself,
                test: Test::Node,
                preds: vec![],
            });
        }
        if self.eat(&Tok::DotDot) {
            return Ok(Step {
                axis: Axis::Parent,
                test: Test::Node,
                preds: vec![],
            });
        }
        let axis = if self.eat(&Tok::At) {
            Axis::Attribute
        } else if matches!(self.peek(), Some(Tok::Name(_)))
            && self.peek_at(1) == Some(&Tok::ColonColon)
        {
            let Some(Tok::Name(n)) = self.bump() else {
                unreachable!()
            };
            self.pos += 1; // '::'
            match Axis::from_name(&n) {
                Some(a) => a,
                None => return err(format!("unknown axis `{n}`")),
            }
        } else {
            Axis::Child
        };
        let test = self.node_test()?;
        let mut preds = Vec::new();
        while self.eat(&Tok::LBracket) {
            preds.push(self.or()?);
            self.expect(&Tok::RBracket, "`]`")?;
        }
        Ok(Step { axis, test, preds })
    }

    // [7] NodeTest
    fn node_test(&mut self) -> Result<Test, XPathError> {
        match self.bump() {
            Some(Tok::Star) => Ok(Test::Any),
            Some(Tok::Name(n)) => {
                if self.peek() == Some(&Tok::LParen) && NODE_TYPES.contains(&n.as_str()) {
                    self.pos += 1;
                    if n == "processing-instruction" {
                        if let Some(Tok::Literal(_)) = self.peek() {
                            self.pos += 1;
                        }
                    }
                    self.expect(&Tok::RParen, "`)`")?;
                    return Ok(if n == "node" {
                        Test::Node
                    } else {
                        Test::NoNodes
                    });
                }
                Ok(match n.split_once(':') {
                    Some((p, "*")) => Test::NsAny(p.to_owned()),
                    Some((p, l)) => Test::Name(Some(p.to_owned()), l.to_owned()),
                    None => Test::Name(None, n),
                })
            }
            Some(t) => err(format!("expected a node test, found `{}`", show(&t))),
            None => err("expected a node test"),
        }
    }

    // [20] FilterExpr and the `/` forms of [19]
    fn filter(&mut self) -> Result<Expr, XPathError> {
        let mut e = self.primary()?;
        let mut preds = Vec::new();
        while self.eat(&Tok::LBracket) {
            preds.push(self.or()?);
            self.expect(&Tok::RBracket, "`]`")?;
        }
        if !preds.is_empty() {
            e = Expr::Filter(Box::new(e), preds);
        }
        if self.eat(&Tok::Slash) {
            let steps = self.relative_steps()?;
            e = Expr::PathFrom(Box::new(e), steps);
        } else if self.eat(&Tok::SlashSlash) {
            let mut steps = vec![descendant_or_self()];
            steps.extend(self.relative_steps()?);
            e = Expr::PathFrom(Box::new(e), steps);
        }
        Ok(e)
    }

    // [15] PrimaryExpr
    fn primary(&mut self) -> Result<Expr, XPathError> {
        match self.bump() {
            Some(Tok::Literal(s)) => Ok(Expr::Literal(s)),
            Some(Tok::Number(n)) => Ok(Expr::Number(n)),
            Some(Tok::Var(v)) => Ok(Expr::Var(v)),
            Some(Tok::LParen) => {
                let e = self.or()?;
                self.expect(&Tok::RParen, "`)`")?;
                Ok(e)
            }
            Some(Tok::Name(n)) => {
                self.expect(&Tok::LParen, "`(`")?;
                let mut args = Vec::new();
                if !self.eat(&Tok::RParen) {
                    loop {
                        args.push(self.or()?);
                        if self.eat(&Tok::RParen) {
                            break;
                        }
                        self.expect(&Tok::Comma, "`,` or `)`")?;
                    }
                }
                Ok(Expr::Call(n, args))
            }
            Some(t) => err(format!("unexpected `{}`", show(&t))),
            None => err("unexpected end of expression"),
        }
    }
}

fn descendant_or_self() -> Step {
    Step {
        axis: Axis::DescendantOrSelf,
        test: Test::Node,
        preds: vec![],
    }
}
