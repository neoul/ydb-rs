//! Paths and subscription patterns of the hub (docs/ipc-design.md,
//! "Subscriptions"): an absolute path is `/` and segments joined by `/`; a
//! pattern may use `*` (one segment) and `**` (zero or more segments).

/// A segment of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Seg {
    Lit(String),
    One,
    Any,
}

fn segments(s: &str) -> Result<Vec<&str>, String> {
    let rest = s
        .strip_prefix('/')
        .ok_or_else(|| format!("`{s}` is not an absolute path"))?;
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let segs: Vec<&str> = rest.split('/').collect();
    if segs.iter().any(|g| g.is_empty()) {
        return Err(format!("`{s}` has an empty segment"));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(format!("`{s}` has a control character"));
    }
    Ok(segs)
}

/// A concrete path: no wildcards. `/` is the root (no segments).
pub(crate) fn parse_path(s: &str) -> Result<Vec<String>, String> {
    let segs = segments(s)?;
    if let Some(g) = segs.iter().find(|g| **g == "*" || **g == "**") {
        return Err(format!("`{s}`: `{g}` is only allowed in a subscription"));
    }
    Ok(segs.into_iter().map(str::to_owned).collect())
}

/// A subscription pattern.
pub(crate) fn parse_pattern(s: &str) -> Result<Vec<Seg>, String> {
    Ok(segments(s)?
        .into_iter()
        .map(|g| match g {
            "*" => Seg::One,
            "**" => Seg::Any,
            lit => Seg::Lit(lit.to_owned()),
        })
        .collect())
}

/// The text of a path.
pub(crate) fn to_string(path: &[String]) -> String {
    if path.is_empty() {
        "/".into()
    } else {
        format!("/{}", path.join("/"))
    }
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

/// True if `path` is `prefix` or below it.
pub(crate) fn starts_with(path: &[String], prefix: &[String]) -> bool {
    path.len() >= prefix.len() && path[..prefix.len()] == *prefix
}

/// True if a change at `path` can concern a subscriber of `pat`: the path is
/// above a node the pattern matches, on one, or below one.
pub(crate) fn relevant(pat: &[Seg], path: &[String]) -> bool {
    fn go(pat: &[Seg], path: &[String]) -> bool {
        if path.is_empty() || pat.is_empty() {
            return true;
        }
        match &pat[0] {
            Seg::Lit(l) => *l == path[0] && go(&pat[1..], &path[1..]),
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
