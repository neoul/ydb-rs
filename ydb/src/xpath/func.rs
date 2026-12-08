//! The XPath 1.0 core function library (§4) and the conversions it defines.

use super::{err, Context, Value, XNode, XPathError};

type R<N> = Result<Value<N>, XPathError>;

/// Number to string as `string()` converts it (§4.2).
pub(super) fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else if n == 0.0 {
        "0".into()
    } else {
        // Rust prints the shortest decimal that identifies the double, without
        // an exponent, and without a decimal point for an integer.
        format!("{n}")
    }
}

/// String to number as `number()` converts it (§4.4): optional whitespace, an
/// optional minus sign, a Number (digits with an optional fraction), whitespace.
pub(super) fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let body = t.strip_prefix('-').unwrap_or(t);
    let mut parts = body.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |x: &str| x.chars().all(|c| c.is_ascii_digit());
    let ok = match frac {
        None => !int.is_empty() && digits(int),
        Some(f) => digits(int) && digits(f) && !(int.is_empty() && f.is_empty()),
    };
    if !ok {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `round()` (§4.4): ties go toward positive infinity; -0.5..0 gives negative zero.
fn round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        x
    } else if (-0.5..0.0).contains(&x) {
        -0.0
    } else {
        (x + 0.5).floor()
    }
}

fn arity(name: &str, got: usize, min: usize, max: usize) -> Result<(), XPathError> {
    if got < min || got > max {
        let want = if min == max {
            format!("{min}")
        } else if max == usize::MAX {
            format!("at least {min}")
        } else {
            format!("{min} to {max}")
        };
        return err(format!("{name}() takes {want} argument(s), got {got}"));
    }
    Ok(())
}

fn nodes<'v, N: XNode>(name: &str, v: &'v Value<N>) -> Result<&'v [N], XPathError> {
    match v {
        Value::NodeSet(n) => Ok(n),
        _ => err(format!("{name}() needs a node-set")),
    }
}

/// The string of the optional argument, or of the context node.
fn string_arg<N: XNode>(args: &[Value<N>], ctx: &Context<'_, N>) -> String {
    match args.first() {
        Some(v) => v.to_str(),
        None => ctx.node.string_value(),
    }
}

/// The node `local-name()`, `namespace-uri()` and `name()` look at.
fn name_arg<N: XNode>(
    fname: &str,
    args: &[Value<N>],
    ctx: &Context<'_, N>,
) -> Result<Option<N>, XPathError> {
    match args.first() {
        None => Ok(Some(ctx.node.clone())),
        Some(v) => Ok(nodes(fname, v)?.first().cloned()),
    }
}

/// Call core function `name`; `None` if there is no such core function.
pub(super) fn core<N: XNode>(name: &str, args: &[Value<N>], ctx: &Context<'_, N>) -> Option<R<N>> {
    let n = args.len();
    let r: R<N> = (|| {
        Ok(match name {
            "last" => {
                arity(name, n, 0, 0)?;
                Value::Num(ctx.size as f64)
            }
            "position" => {
                arity(name, n, 0, 0)?;
                Value::Num(ctx.position as f64)
            }
            "count" => {
                arity(name, n, 1, 1)?;
                Value::Num(nodes(name, &args[0])?.len() as f64)
            }
            "id" => {
                arity(name, n, 1, 1)?;
                Value::NodeSet(Vec::new())
            }
            "local-name" => {
                arity(name, n, 0, 1)?;
                Value::Str(
                    name_arg(name, args, ctx)?
                        .and_then(|x| x.name())
                        .map(|(_, l)| l)
                        .unwrap_or_default(),
                )
            }
            "namespace-uri" => {
                arity(name, n, 0, 1)?;
                Value::Str(
                    name_arg(name, args, ctx)?
                        .and_then(|x| x.name())
                        .map(|(ns, _)| ns)
                        .unwrap_or_default(),
                )
            }
            "name" => {
                arity(name, n, 0, 1)?;
                Value::Str(
                    name_arg(name, args, ctx)?
                        .and_then(|x| x.name())
                        .map(|(ns, l)| {
                            if ns.is_empty() {
                                l
                            } else {
                                format!("{ns}:{l}")
                            }
                        })
                        .unwrap_or_default(),
                )
            }
            "string" => {
                arity(name, n, 0, 1)?;
                Value::Str(string_arg(args, ctx))
            }
            "concat" => {
                arity(name, n, 2, usize::MAX)?;
                Value::Str(args.iter().map(Value::to_str).collect())
            }
            "starts-with" => {
                arity(name, n, 2, 2)?;
                Value::Bool(args[0].to_str().starts_with(&args[1].to_str()))
            }
            "contains" => {
                arity(name, n, 2, 2)?;
                Value::Bool(args[0].to_str().contains(&args[1].to_str()))
            }
            "substring-before" => {
                arity(name, n, 2, 2)?;
                let (s, t) = (args[0].to_str(), args[1].to_str());
                Value::Str(s.find(&t).map(|i| s[..i].to_owned()).unwrap_or_default())
            }
            "substring-after" => {
                arity(name, n, 2, 2)?;
                let (s, t) = (args[0].to_str(), args[1].to_str());
                Value::Str(
                    s.find(&t)
                        .map(|i| s[i + t.len()..].to_owned())
                        .unwrap_or_default(),
                )
            }
            "substring" => {
                arity(name, n, 2, 3)?;
                let start = round(args[1].to_num());
                let end = match args.get(2) {
                    Some(l) => start + round(l.to_num()),
                    None => f64::INFINITY,
                };
                Value::Str(
                    args[0]
                        .to_str()
                        .chars()
                        .enumerate()
                        .filter(|(i, _)| {
                            let p = (*i + 1) as f64;
                            p >= start && p < end
                        })
                        .map(|(_, c)| c)
                        .collect(),
                )
            }
            "string-length" => {
                arity(name, n, 0, 1)?;
                Value::Num(string_arg(args, ctx).chars().count() as f64)
            }
            "normalize-space" => {
                arity(name, n, 0, 1)?;
                let s = string_arg(args, ctx);
                let words: Vec<&str> = s
                    .split([' ', '\t', '\r', '\n'])
                    .filter(|w| !w.is_empty())
                    .collect();
                Value::Str(words.join(" "))
            }
            "translate" => {
                arity(name, n, 3, 3)?;
                let (from, to): (Vec<char>, Vec<char>) = (
                    args[1].to_str().chars().collect(),
                    args[2].to_str().chars().collect(),
                );
                let mut out = String::new();
                for c in args[0].to_str().chars() {
                    match from.iter().position(|f| *f == c) {
                        None => out.push(c),
                        Some(i) => {
                            if let Some(r) = to.get(i) {
                                out.push(*r);
                            }
                        }
                    }
                }
                Value::Str(out)
            }
            "boolean" => {
                arity(name, n, 1, 1)?;
                Value::Bool(args[0].to_bool())
            }
            "not" => {
                arity(name, n, 1, 1)?;
                Value::Bool(!args[0].to_bool())
            }
            "true" => {
                arity(name, n, 0, 0)?;
                Value::Bool(true)
            }
            "false" => {
                arity(name, n, 0, 0)?;
                Value::Bool(false)
            }
            "lang" => {
                arity(name, n, 1, 1)?;
                // No node has an `xml:lang` attribute, so the language is never known.
                Value::Bool(false)
            }
            "number" => {
                arity(name, n, 0, 1)?;
                Value::Num(match args.first() {
                    Some(v) => v.to_num(),
                    None => string_to_number(&ctx.node.string_value()),
                })
            }
            "sum" => {
                arity(name, n, 1, 1)?;
                Value::Num(
                    nodes(name, &args[0])?
                        .iter()
                        .map(|x| string_to_number(&x.string_value()))
                        .sum(),
                )
            }
            "floor" => {
                arity(name, n, 1, 1)?;
                Value::Num(args[0].to_num().floor())
            }
            "ceiling" => {
                arity(name, n, 1, 1)?;
                Value::Num(args[0].to_num().ceil())
            }
            "round" => {
                arity(name, n, 1, 1)?;
                Value::Num(round(args[0].to_num()))
            }
            _ => return Err(XPathError(String::new())),
        })
    })();
    // The empty error above means "not a core function".
    match r {
        Err(XPathError(m)) if m.is_empty() => None,
        other => Some(other),
    }
}
