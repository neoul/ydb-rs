//! Paths and subscription patterns of the hub (docs/ipc-design.md, "Paths").
//!
//! A path is a list of the levels of the data tree. A predicate is a level of its own:
//! `/if/eth[name=e0]` is `if`, `eth`, `[name=e0]`. Two paths name the same node when
//! their levels are equal by [`same`], not by their text.

use crate::names::local_name;
use std::borrow::Cow;

use crate::path::{Expr, Path, Seg as Member, Step};

/// A segment of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Seg {
    Lit(String),
    One,
    Any,
}

/// Cut `s` at each `/` that is not in `[...]` and has no `\\` before it.
fn cut(s: &str) -> Vec<&str> {
    let (mut parts, mut from) = (Vec::new(), 0);
    let (mut escaped, mut bracket, mut quote) = (false, false, None::<char>);
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if bracket {
            match c {
                '"' | '\'' => quote = Some(c),
                ']' => bracket = false,
                _ => {}
            }
        } else if c == '[' {
            bracket = true;
        } else if c == '/' {
            parts.push(&s[from..i]);
            from = i + 1;
        }
    }
    parts.push(&s[from..]);
    parts
}

/// The byte where the predicates of a segment start.
fn predicates_at(part: &str) -> Option<usize> {
    let mut escaped = false;
    part.char_indices().find_map(|(i, c)| {
        let found = !escaped && c == '[';
        escaped = !escaped && c == '\\';
        found.then_some(i)
    })
}

/// What `[...]` says. `None` if the text is not one predicate step.
pub(super) fn predicate(pred: &str) -> Option<Step> {
    let mut steps = Expr::parse(&format!("x{pred}")).ok()?.steps;
    match (steps.len(), steps.pop()) {
        (2, step @ Some(Step::Keys(_) | Step::Index(_))) => step,
        _ => None,
    }
}

fn segments(s: &str) -> Result<Vec<String>, String> {
    let rest = s
        .strip_prefix('/')
        .ok_or_else(|| format!("`{s}` is not an absolute path"))?;
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(format!("`{s}` has a control character"));
    }
    let mut segs = Vec::new();
    for part in cut(rest) {
        let (name, pred) = part.split_at(predicates_at(part).unwrap_or(part.len()));
        if name.is_empty() {
            return Err(format!("`{s}` has an empty segment"));
        }
        if name.ends_with(char::is_whitespace) {
            return Err(format!("`{s}`: the name `{name}` has a space at its end"));
        }
        segs.push(name.to_owned());
        if !pred.is_empty() {
            predicate(pred).ok_or_else(|| format!("`{s}`: `{pred}` is not a predicate"))?;
            segs.push(pred.to_owned());
        }
    }
    Ok(segs)
}

/// A wildcard in a predicate: `[name=*]`.
fn any_entry(seg: &str) -> bool {
    seg.starts_with('[')
        && matches!(predicate(seg), Some(Step::Keys(kv)) if kv.iter().all(|(_, v)| v.is_none()))
}

/// The entry that a predicate names, as the key of the data tree.
fn entry_id(seg: &str) -> Option<String> {
    if !seg.starts_with('[') {
        return None;
    }
    match predicate(seg)? {
        Step::Index(i) => Some(i.to_string()),
        // a value of a leaf-list is not the key of an entry
        Step::Keys(kv) if kv.iter().any(|(k, _)| k == ".") => {
            let (_, v) = kv.into_iter().next()?;
            Some(format!("\0{}", v?))
        }
        Step::Keys(mut kv) if kv.iter().all(|(_, v)| v.is_some()) => {
            kv.sort();
            let values = kv.iter().filter_map(|(_, v)| v.as_deref());
            Some(crate::yang::entry_key(values))
        }
        _ => None,
    }
}

/// The name that a level says: without the `\\` of an escape. A predicate stays as it is.
fn name_of(level: &str) -> Cow<'_, str> {
    if level.starts_with('[') || !level.contains('\\') {
        return Cow::Borrowed(level);
    }
    let mut name = String::new();
    let mut chars = level.chars();
    while let Some(c) = chars.next() {
        name.push(match c {
            '\\' => chars.next().unwrap_or(c),
            c => c,
        });
    }
    Cow::Owned(name)
}

/// True if two levels of a path name the same node: `[name=e0]` is `e0`, and a name
/// without its module is the name with it (RFC 7951 §4).
pub(crate) fn same(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (x, y) = (entry_id(a), entry_id(b));
    let (a, b) = (&*name_of(a), &*name_of(b));
    match (x, y) {
        (Some(x), Some(y)) => x == y,
        (Some(x), None) => x == b,
        (None, Some(y)) => a == y,
        (None, None) => a == b || local_name(a) == Some(b) || local_name(b) == Some(a),
    }
}

/// A key for a map of levels: two levels that are the same by [`same`] have the same
/// key. Two levels with the same key can be different, so compare them with `same` too.
pub(crate) fn bucket(level: &str) -> String {
    let text = entry_id(level).unwrap_or_else(|| name_of(level).into_owned());
    local_name(&text).unwrap_or(&text).to_owned()
}

/// True if two paths name the same node.
pub(crate) fn same_path(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && starts_with(a, b)
}

/// A concrete path: no wildcards. `/` is the root (no segments).
/// True if the two patterns are the same pattern.
pub(crate) fn same_pattern(a: &[Seg], b: &[Seg]) -> bool {
    let step = |(x, y): (&Seg, &Seg)| match (x, y) {
        (Seg::Lit(x), Seg::Lit(y)) => same(x, y),
        _ => x == y,
    };
    a.len() == b.len() && a.iter().zip(b).all(step)
}

pub(crate) fn parse_path(s: &str) -> Result<Vec<String>, String> {
    let segs = segments(s)?;
    if let Some(g) = segs
        .iter()
        .find(|g| *g == "*" || *g == "**" || any_entry(g))
    {
        return Err(format!("`{s}`: `{g}` is only allowed in a subscription"));
    }
    Ok(segs)
}

/// The most levels of a subscription pattern. A message nests 64 levels at the most
/// (`wire::Limits`), so no data is deeper.
pub(crate) const MAX_LEVELS: usize = 64;

/// A subscription pattern. A run of `**` levels is one `**`: it matches the same paths.
pub(crate) fn parse_pattern(s: &str) -> Result<Vec<Seg>, String> {
    let mut pattern: Vec<Seg> = Vec::new();
    for g in segments(s)? {
        let seg = match g.as_str() {
            "*" => Seg::One,
            "**" => Seg::Any,
            p if any_entry(p) => Seg::One,
            _ => Seg::Lit(g),
        };
        if seg == Seg::Any && pattern.last() == Some(&Seg::Any) {
            continue;
        }
        pattern.push(seg);
        if pattern.len() > MAX_LEVELS {
            return Err(format!(
                "a pattern has {MAX_LEVELS} levels at the most, and this one has more"
            ));
        }
    }
    Ok(pattern)
}

/// If a path can have the name `name`. The hub refuses data with another name, so a path can
/// name each node of a datastore (docs/ipc-design.md).
pub(crate) fn is_name(name: &str) -> bool {
    // the text of a path loses the space at its end
    let end = name.chars().last();
    end.is_some_and(|c| !c.is_whitespace()) && !name.chars().any(char::is_control)
}

/// If a predicate of a path can have the key name `name`.
pub(crate) fn is_key(name: &str) -> bool {
    let read = predicate(&format!("[{name}=x]"));
    // `[.=x]` is a value of a leaf-list
    name != "." && read == Some(Step::Keys(vec![(name.to_owned(), Some("x".into()))]))
}

/// The levels of `at`, a node of a datastore: those of [`parse_path`] for its text.
pub(crate) fn levels_of(at: &Path) -> Vec<String> {
    at.segments().iter().map(level_of).collect()
}

/// The level of one step of a path: `[name=e0]` for an entry, else the name with its escapes.
pub(crate) fn level_of(step: &Member) -> String {
    // a predicate is not the first step of a path
    let text = Path::root().join("x").join(step.clone()).to_slash();
    let level = &text["/x".len()..];
    level.strip_prefix('/').unwrap_or(level).to_owned()
}

/// The text of a path.
pub(crate) fn to_string(path: &[String]) -> String {
    if path.is_empty() {
        return "/".into();
    }
    let mut out = String::new();
    for seg in path {
        if !seg.starts_with('[') {
            out.push('/');
        }
        out.push_str(seg);
    }
    out
}

/// The segments before the first wildcard: the node whose subtree holds
/// everything the pattern can match.
pub(crate) fn literal_prefix(pat: &[Seg]) -> Vec<String> {
    pat.iter()
        .map_while(|s| match s {
            Seg::Lit(l) => Some(l.clone()),
            _ => None,
        })
        .collect()
}

/// True if the path `path` is the path `prefix` or is below it. A path that does not parse
/// is below nothing.
pub(crate) fn below(path: &str, prefix: &str) -> bool {
    match (parse_path(path), parse_path(prefix)) {
        (Ok(path), Ok(prefix)) => starts_with(&path, &prefix),
        _ => false,
    }
}

/// True if `path` is `prefix` or below it.
pub(crate) fn starts_with(path: &[String], prefix: &[String]) -> bool {
    path.len() >= prefix.len() && path.iter().zip(prefix).all(|(a, b)| same(a, b))
}

/// True if `path` is below `above` and is not the same node.
pub(crate) fn deeper(path: &[String], above: &[String]) -> bool {
    path.len() > above.len() && starts_with(path, above)
}

/// True if a change at `path` can concern a subscriber of `pat`: the path is
/// above a node the pattern matches, on one, or below one.
pub(crate) fn relevant(pat: &[Seg], path: &[String]) -> bool {
    fn go(pat: &[Seg], path: &[String]) -> bool {
        if path.is_empty() || pat.is_empty() {
            return true;
        }
        match &pat[0] {
            Seg::Lit(l) => same(l, &path[0]) && go(&pat[1..], &path[1..]),
            Seg::One => go(&pat[1..], &path[1..]),
            Seg::Any => go(&pat[1..], path) || go(pat, &path[1..]),
        }
    }
    go(pat, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    #[test]
    fn a_path_is_deeper_than_a_path_above_it_only() {
        assert!(deeper(&p("/a/b"), &p("/a")));
        assert!(deeper(&p("/a/b[k=1]"), &p("/a/b")));
        assert!(deeper(&p("/a"), &p("/")));
        // the same node, a node above and a node at the side
        assert!(!deeper(&p("/a/b"), &p("/a/b")));
        assert!(!deeper(&p("/a"), &p("/a/b")));
        assert!(!deeper(&p("/a/c"), &p("/a/b")));
    }

    #[test]
    fn paths_are_absolute_without_empty_segments_or_wildcards() {
        assert_eq!(p("/"), Vec::<String>::new());
        assert_eq!(p("/a/b"), ["a", "b"]);
        for bad in ["a/b", "", "/a//b", "/a/", "/a/*", "/**", "/a\u{7}b"] {
            assert!(parse_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(to_string(&p("/a/b")), "/a/b");
        assert_eq!(to_string(&[]), "/");
    }

    #[test]
    fn an_escape_in_a_level_is_not_a_part_of_the_name() {
        for (a, b) in [
            ("/a/x=y", "/a/x\\=y"),
            ("/a/l[k=x/y]", "/a/l/x\\/y"),
            ("/m:a/\\*", "/a/\\*"),
        ] {
            assert!(same_path(&p(a), &p(b)), "{a} {b}");
            let buckets = |t: &str| p(t).iter().map(|l| bucket(l)).collect::<Vec<_>>();
            assert_eq!(buckets(a), buckets(b));
        }
        assert!(!same_path(&p("/a/\\*"), &p("/a/x")));
        // an escape makes a name of a wildcard
        assert_eq!(parse_pattern("/a/\\*").unwrap()[1], Seg::Lit("\\*".into()));
        assert_eq!(parse_pattern("/a/*").unwrap()[1], Seg::One);
    }

    #[test]
    fn a_key_name_is_an_identifier() {
        for good in ["k", "vlan.id", "a-b_c", "d:e", "_x.", "a..b"] {
            assert!(is_key(good), "{good}");
            let at = Path::root()
                .join("a")
                .join(Member::Keys(vec![(good.into(), "1".into())]));
            assert_eq!(parse_path(&at.to_slash()), Ok(levels_of(&at)));
        }
        for bad in [
            "", ".", ".a", "1", "-", "a b", "a=b", "a]", "a,b", "a/b", "*",
        ] {
            assert!(!is_key(bad), "{bad}");
        }
    }

    #[test]
    fn a_node_has_the_levels_of_its_path() {
        assert_eq!(levels_of(&Path::root()), Vec::<String>::new());
        // each name of up to two characters
        let odd = "*+/\\[]=.'\",:0ab \t\n\u{7}\u{7f}\u{a0}é";
        let one = odd.chars().map(String::from);
        let two = one
            .clone()
            .flat_map(|a| odd.chars().map(move |b| format!("{a}{b}")));
        for name in one.chain(two).chain([String::new()]) {
            let a = Path::root().join("a");
            let entry = a.join(Member::Keys(vec![("k".into(), name.clone())]));
            assert_eq!(parse_path(&entry.to_slash()), Ok(levels_of(&entry)));
            let member = a.join(Member::Key(name.clone()));
            let read = parse_path(&member.to_slash());
            assert_eq!(is_name(&name), read.is_ok(), "{name:?} {read:?}");
            if is_name(&name) {
                let levels = levels_of(&member);
                assert_eq!(name_of(&levels[1]), name);
                assert_eq!(Path::parse(&to_string(&levels)).unwrap(), member);
                assert_eq!(read, Ok(levels));
            }
        }
    }

    #[test]
    fn a_predicate_is_a_level_and_a_slash_in_it_does_not_cut() {
        assert_eq!(p("/a/l[k=x/y]/c"), ["a", "l", "[k=x/y]", "c"]);
        assert_eq!(p("/a/l[k='p]/q'][j=1]"), ["a", "l", "[k='p]/q'][j=1]"]);
        assert_eq!(p("/a\\/b"), ["a\\/b"]);
        for text in ["/a/l[k=x/y]/c", "/a/l[k='p]/q'][j=1]", "/s[0]", "/l[.=v]"] {
            assert_eq!(to_string(&p(text)), text);
        }
        for bad in ["/a/l[k=x", "/a/[k=x]", "/a/l[k=x]y", "/a/l[]", "/a/l[k=*]"] {
            assert!(parse_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_pattern("/l[k=*]").unwrap()[1], Seg::One);
    }

    #[test]
    fn levels_are_equal_by_the_node_that_they_name() {
        let eq = |a: &str, b: &str| same_path(&p(a), &p(b));
        for other in ["/a/l/x", "/a/l[k='x']", "/a/l[k=\"x\"]", "/m:a/l[k=x]"] {
            assert!(eq("/a/l[k=x]", other), "{other}");
        }
        assert!(eq("/l[a=1][b=2]", "/l[b=2,a=1]"));
        assert!(eq("/s[0]", "/s/0"));
        assert!(eq("/l[.=v]", "/l[.='v']"));
        assert!(!eq("/l[.=v]", "/l/v"));
        for other in ["/a/l[k=y]", "/a/l/y", "/a/l", "/a/l[.=x]"] {
            assert!(!eq("/a/l[k=x]", other), "{other}");
        }
        assert!(!eq("/m:a", "/n:a"));
        assert!(!eq("/l[a=1][b=2]", "/l[a=2][b=1]"));
    }

    #[test]
    fn patterns_allow_wildcards_and_have_a_literal_prefix() {
        let pat = parse_pattern("/a/*/c/**").unwrap();
        assert_eq!(
            pat,
            [
                Seg::Lit("a".into()),
                Seg::One,
                Seg::Lit("c".into()),
                Seg::Any
            ]
        );
        assert_eq!(literal_prefix(&pat), ["a"]);
        assert_eq!(literal_prefix(&parse_pattern("/a/b").unwrap()), ["a", "b"]);
        assert!(literal_prefix(&parse_pattern("/**").unwrap()).is_empty());
        assert!(parse_pattern("a/*").is_err());
        assert!(parse_pattern("/a//b").is_err());
    }

    #[test]
    fn a_run_of_any_levels_is_one_level() {
        let pat = parse_pattern("/**/**/a/**/**/**").unwrap();
        assert_eq!(pat, [Seg::Any, Seg::Lit("a".into()), Seg::Any]);
        // a long run is one level too, so it is no long pattern
        let long = format!("{}/a", "/**".repeat(2000));
        assert_eq!(parse_pattern(&long).unwrap().len(), 2);
    }

    #[test]
    fn a_pattern_with_too_many_levels_is_refused() {
        let levels = |n: usize| "/a".repeat(n);
        assert_eq!(
            parse_pattern(&levels(MAX_LEVELS)).unwrap().len(),
            MAX_LEVELS
        );
        let e = parse_pattern(&levels(MAX_LEVELS + 1)).unwrap_err();
        assert!(e.contains("64 levels"), "{e}");
        // the levels that stay after the runs of `**` are counted
        let mixed = "/**/a".repeat(MAX_LEVELS / 2);
        assert_eq!(parse_pattern(&mixed).unwrap().len(), MAX_LEVELS);
        assert!(parse_pattern(&format!("{mixed}/b")).is_err());
    }

    #[test]
    fn a_change_is_relevant_above_on_and_below_a_match() {
        let r = |pat: &str, path: &str| relevant(&parse_pattern(pat).unwrap(), &p(path));
        // on and below
        assert!(r("/a/b", "/a/b"));
        assert!(r("/a/b", "/a/b/c/d"));
        // above
        assert!(r("/a/b", "/a"));
        assert!(r("/a/b", "/"));
        assert!(r("/a/*/c", "/a"));
        // `*` is one segment, `**` any number
        assert!(r("/a/*/c", "/a/x/c"));
        assert!(!r("/a/*/c", "/a/x/d"));
        assert!(r("/a/**/c", "/a/x/y/z/c"));
        assert!(r("/a/**/c", "/a/c"));
        assert!(r("/**", "/anything/at/all"));
        // elsewhere
        assert!(!r("/a/b", "/c"));
        assert!(!r("/a/b", "/a/c"));
        assert!(!r("/a/*", "/b/x"));
    }

    #[test]
    fn prefix_test() {
        assert!(starts_with(&p("/a/b"), &p("/a")));
        assert!(starts_with(&p("/a"), &p("/a")));
        assert!(starts_with(&p("/a"), &[]));
        assert!(!starts_with(&p("/a"), &p("/a/b")));
        assert!(!starts_with(&p("/ab"), &p("/a")));
    }
}
