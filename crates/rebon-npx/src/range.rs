//! Versions and npm version ranges, for the one question the installer cannot
//! answer without a network: which of the versions already on disk does a
//! range or tag want.
//!
//! This is `node-semver`'s grammar for what packages ask of `npx` — `^`, `~`,
//! comparators, `x` ranges, hyphen ranges, `||`, and its rule that a
//! prerelease only satisfies a range that names a prerelease of the same
//! `major.minor.patch`. Build metadata (`+…`) is read and does not count, as
//! in semver.

use std::cmp::Ordering;

/// One dot-separated piece of a prerelease.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ident {
    Number(u64),
    Text(String),
}

impl Ord for Ident {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Ident::Number(a), Ident::Number(b)) => a.cmp(b),
            (Ident::Text(a), Ident::Text(b)) => a.cmp(b),
            // Numbers rank below text.
            (Ident::Number(_), Ident::Text(_)) => Ordering::Less,
            (Ident::Text(_), Ident::Number(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for Ident {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A full version: `1.2.3`, `1.2.3-beta.1`, `1.2.3+build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<Ident>,
}

impl Version {
    /// Reads a version as semver writes it; `None` for anything else
    /// (`v1.2.3`, `1.2`, `1.02.3` and `latest` included).
    pub fn parse(text: &str) -> Option<Version> {
        let without_build = text.split_once('+').map_or(text, |(version, _)| version);
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(pre) => idents(pre)?,
            None => Vec::new(),
        };
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    fn at(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            pre: Vec::new(),
        }
    }

    /// The lowest prerelease of this version: what sits just below it, which
    /// is how `<2.0.0` is written so that `2.0.0-rc.1` is outside it.
    fn lowest_prerelease(mut self) -> Version {
        self.pre = vec![Ident::Number(0)];
        self
    }

    fn same_release(&self, other: &Version) -> bool {
        (self.major, self.minor, self.patch) == (other.major, other.minor, other.patch)
    }
}

/// A number with no sign and no leading zero.
fn number(text: &str) -> Option<u64> {
    if text.is_empty()
        || !text.bytes().all(|b| b.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok()
}

fn idents(text: &str) -> Option<Vec<Ident>> {
    text.split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                None
            } else if part.bytes().all(|b| b.is_ascii_digit()) {
                number(part).map(Ident::Number)
            } else {
                Some(Ident::Text(part.to_string()))
            }
        })
        .collect()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                // A release outranks any prerelease of it.
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Comparator {
    op: Op,
    version: Version,
}

impl Comparator {
    fn new(op: Op, version: Version) -> Self {
        Self { op, version }
    }

    fn admits(&self, version: &Version) -> bool {
        let order = version.cmp(&self.version);
        match self.op {
            Op::Lt => order == Ordering::Less,
            Op::Le => order != Ordering::Greater,
            Op::Gt => order == Ordering::Greater,
            Op::Ge => order != Ordering::Less,
            Op::Eq => order == Ordering::Equal,
        }
    }
}

/// `>=0.0.0`: every release.
fn any() -> Vec<Comparator> {
    vec![Comparator::new(Op::Ge, Version::at(0, 0, 0))]
}

/// What nothing satisfies: below every version there is.
fn nothing() -> Vec<Comparator> {
    vec![Comparator::new(
        Op::Lt,
        Version::at(0, 0, 0).lowest_prerelease(),
    )]
}

/// A version as a range writes it: pieces may be missing or `x`.
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Vec<Ident>,
}

impl Partial {
    fn parse(text: &str) -> Option<Partial> {
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let without_build = text.split_once('+').map_or(text, |(version, _)| version);
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let piece = |part: Option<&str>| -> Option<Option<u64>> {
            match part {
                None | Some("x" | "X" | "*") => Some(None),
                Some(part) => number(part).map(Some),
            }
        };
        let major = piece(parts.next())?;
        let minor = piece(parts.next())?;
        let patch = piece(parts.next())?;
        if parts.next().is_some() {
            return None;
        }
        // A wildcard hides everything after it: `1.x.3` is `1.x`.
        let (minor, patch) = match (major, minor) {
            (None, _) => (None, None),
            (Some(_), None) => (None, None),
            (Some(_), Some(_)) => (minor, patch),
        };
        let pre = match pre {
            Some(pre) if patch.is_some() => idents(pre)?,
            Some(_) => return None,
            None => Vec::new(),
        };
        Some(Partial {
            major,
            minor,
            patch,
            pre,
        })
    }

    fn lower(&self) -> Version {
        Version {
            major: self.major.unwrap_or(0),
            minor: self.minor.unwrap_or(0),
            patch: self.patch.unwrap_or(0),
            pre: self.pre.clone(),
        }
    }

    /// The first version beyond everything this partial names: `1.2` → `1.3.0`,
    /// `1` → `2.0.0`. `None` when it names a single version or all of them.
    fn next_release(&self) -> Option<Version> {
        match (self.major, self.minor, self.patch) {
            (Some(major), None, _) => Some(Version::at(major + 1, 0, 0)),
            (Some(major), Some(minor), None) => Some(Version::at(major, minor + 1, 0)),
            _ => None,
        }
    }

    fn is_full(&self) -> bool {
        self.patch.is_some()
    }

    fn is_any(&self) -> bool {
        self.major.is_none()
    }
}

/// `[op]partial` as the comparators it means.
fn comparators(token: &str) -> Option<Vec<Comparator>> {
    const OPERATORS: [&str; 8] = [">=", "<=", "~>", "^", "~", ">", "<", "="];
    let (operator, rest) = OPERATORS
        .iter()
        .find_map(|operator| token.strip_prefix(operator).map(|rest| (*operator, rest)))
        .unwrap_or(("", token));
    let partial = Partial::parse(rest)?;
    Some(match operator {
        "" | "=" => {
            if partial.is_any() {
                any()
            } else if partial.is_full() {
                vec![Comparator::new(Op::Eq, partial.lower())]
            } else {
                between(&partial)
            }
        }
        ">" => {
            if partial.is_any() {
                nothing()
            } else if partial.is_full() {
                vec![Comparator::new(Op::Gt, partial.lower())]
            } else {
                let next = partial.next_release()?;
                vec![Comparator::new(Op::Ge, next)]
            }
        }
        ">=" => {
            if partial.is_any() {
                any()
            } else {
                vec![Comparator::new(Op::Ge, partial.lower())]
            }
        }
        "<" => {
            if partial.is_any() {
                nothing()
            } else if partial.is_full() {
                vec![Comparator::new(Op::Lt, partial.lower())]
            } else {
                vec![Comparator::new(Op::Lt, partial.lower().lowest_prerelease())]
            }
        }
        "<=" => {
            if partial.is_any() {
                any()
            } else if partial.is_full() {
                vec![Comparator::new(Op::Le, partial.lower())]
            } else {
                let next = partial.next_release()?;
                vec![Comparator::new(Op::Lt, next.lowest_prerelease())]
            }
        }
        "^" => {
            if partial.is_any() {
                any()
            } else {
                let upper = caret_upper(&partial)?;
                vec![
                    Comparator::new(Op::Ge, partial.lower()),
                    Comparator::new(Op::Lt, upper.lowest_prerelease()),
                ]
            }
        }
        // "~" and "~>"
        _ => {
            if partial.is_any() {
                any()
            } else {
                let upper = match partial.minor {
                    None => Version::at(partial.major? + 1, 0, 0),
                    Some(minor) => Version::at(partial.major?, minor + 1, 0),
                };
                vec![
                    Comparator::new(Op::Ge, partial.lower()),
                    Comparator::new(Op::Lt, upper.lowest_prerelease()),
                ]
            }
        }
    })
}

/// `1.2` and `1.x` as `>=1.2.0 <1.3.0-0`.
fn between(partial: &Partial) -> Vec<Comparator> {
    let mut set = vec![Comparator::new(Op::Ge, partial.lower())];
    if let Some(next) = partial.next_release() {
        set.push(Comparator::new(Op::Lt, next.lowest_prerelease()));
    }
    set
}

/// Where `^` stops: the next version that changes the leftmost non-zero piece.
fn caret_upper(partial: &Partial) -> Option<Version> {
    let major = partial.major?;
    Some(if major > 0 {
        Version::at(major + 1, 0, 0)
    } else {
        match (partial.minor, partial.patch) {
            (None, _) => Version::at(1, 0, 0),
            (Some(minor), _) if minor > 0 => Version::at(0, minor + 1, 0),
            (Some(_), None) => Version::at(0, 1, 0),
            (Some(minor), Some(patch)) => Version::at(0, minor, patch + 1),
        }
    })
}

/// `A - B`: from A up to and including B, where a partial B means up to the
/// end of what it names.
fn hyphen(from: &str, to: &str) -> Option<Vec<Comparator>> {
    let from = Partial::parse(from)?;
    let to = Partial::parse(to)?;
    let mut set = Vec::new();
    if !from.is_any() {
        set.push(Comparator::new(Op::Ge, from.lower()));
    }
    if !to.is_any() {
        match to.next_release() {
            Some(next) => set.push(Comparator::new(Op::Lt, next.lowest_prerelease())),
            None => set.push(Comparator::new(Op::Le, to.lower())),
        }
    }
    if set.is_empty() {
        set = any();
    }
    Some(set)
}

/// A range: alternatives (`||`) of comparators that must all hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    alternatives: Vec<Vec<Comparator>>,
}

impl Range {
    /// Reads a range; `None` when `text` is not one (a dist-tag such as
    /// `latest` is not).
    pub fn parse(text: &str) -> Option<Range> {
        let alternatives = text
            .split("||")
            .map(|alternative| Self::alternative(alternative.trim()))
            .collect::<Option<Vec<_>>>()?;
        Some(Range { alternatives })
    }

    fn alternative(text: &str) -> Option<Vec<Comparator>> {
        let tokens: Vec<&str> = text.split_whitespace().collect();
        match tokens.as_slice() {
            [] => return Some(any()),
            [from, "-", to] => return hyphen(from, to),
            _ => {}
        }
        // `>= 1.2.3` is `>=1.2.3`: an operator on its own joins what follows.
        let mut joined: Vec<String> = Vec::new();
        let mut pending = String::new();
        for token in tokens {
            let is_operator = token
                .chars()
                .all(|c| matches!(c, '<' | '>' | '=' | '~' | '^'));
            if is_operator {
                pending.push_str(token);
            } else {
                joined.push(format!("{pending}{token}"));
                pending.clear();
            }
        }
        if !pending.is_empty() {
            return None;
        }
        let mut set = Vec::new();
        for token in joined {
            set.extend(comparators(&token)?);
        }
        Some(set)
    }

    pub fn satisfies(&self, version: &Version) -> bool {
        self.alternatives.iter().any(|set| {
            set.iter().all(|comparator| comparator.admits(version))
                // A prerelease is only wanted by a range that names one of
                // the same `major.minor.patch`.
                && (!version.is_prerelease()
                    || set.iter().any(|comparator| {
                        comparator.version.is_prerelease()
                            && comparator.version.same_release(version)
                    }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("{text} is a version"))
    }

    fn admits(range: &str, version: &str) -> bool {
        Range::parse(range)
            .unwrap_or_else(|| panic!("{range} is a range"))
            .satisfies(&v(version))
    }

    #[test]
    fn versions_are_strict_semver_and_build_metadata_is_ignored() {
        for text in [
            "0.0.0",
            "1.2.3",
            "10.20.30",
            "1.2.3-beta.1",
            "1.2.3+b",
            "1.2.3-rc.1+b.2",
        ] {
            assert!(Version::parse(text).is_some(), "{text}");
        }
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "=1.2.3",
            "01.2.3",
            "1.2.3-",
            "latest",
            "^1.2.3",
            "1.x.3",
            "1.2.3-a..b",
        ] {
            assert!(Version::parse(text).is_none(), "{text:?}");
        }
        assert_eq!(v("1.2.3+a"), v("1.2.3+b"));
    }

    #[test]
    fn versions_order_as_semver_does() {
        let order = [
            "0.9.9",
            "1.0.0-0",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0",
            "2.0.0",
            "10.0.0",
        ];
        for pair in order.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn caret_and_tilde_stop_where_npm_stops_them() {
        for (range, yes, no) in [
            ("^1.2.3", "1.9.0", "2.0.0"),
            ("^1.2.3", "1.2.3", "1.2.2"),
            ("^0.2.3", "0.2.9", "0.3.0"),
            ("^0.0.3", "0.0.3", "0.0.4"),
            ("^0.0", "0.0.9", "0.1.0"),
            ("^0", "0.9.9", "1.0.0"),
            ("^1.x", "1.5.0", "2.0.0"),
            ("~1.2.3", "1.2.9", "1.3.0"),
            ("~1.2", "1.2.0", "1.3.0"),
            ("~1", "1.9.9", "2.0.0"),
            ("~>1.2.3", "1.2.4", "1.3.0"),
        ] {
            assert!(admits(range, yes), "{range} admits {yes}");
            assert!(!admits(range, no), "{range} refuses {no}");
        }
    }

    #[test]
    fn comparators_x_ranges_and_hyphens() {
        for (range, yes, no) in [
            (">=1.2.0 <2.0.0", "1.9.9", "2.0.0"),
            (">= 1.2.0 < 2.0.0", "1.2.0", "1.1.9"),
            (">1.2.3", "1.2.4", "1.2.3"),
            (">1.2", "1.3.0", "1.2.9"),
            (">1", "2.0.0", "1.9.9"),
            ("<=1.2", "1.2.9", "1.3.0"),
            ("<1.2", "1.1.9", "1.2.0"),
            ("<=1.2.3", "1.2.3", "1.2.4"),
            ("1.2.3", "1.2.3", "1.2.4"),
            ("=1.2.3", "1.2.3", "1.2.4"),
            ("1.2", "1.2.7", "1.3.0"),
            ("1.x", "1.0.0", "2.0.0"),
            ("1", "1.4.4", "2.0.0"),
            ("*", "99.0.0", "0.0.0-rc.1"),
            ("", "1.0.0", "1.0.0-rc.1"),
            ("x", "3.0.0", "3.0.0-rc.1"),
            ("1.2.3 - 2.3.4", "2.3.4", "2.3.5"),
            ("1.2 - 2.3", "2.3.9", "2.4.0"),
            ("1.2.3 - 2", "2.9.9", "3.0.0"),
            ("^1.2.0 || ^3.0.0", "3.4.0", "2.0.0"),
            ("<1.0.0 || >=2.0.0", "0.5.0", "1.5.0"),
        ] {
            assert!(admits(range, yes), "{range} admits {yes}");
            assert!(!admits(range, no), "{range} refuses {no}");
        }
        assert!(!admits(">*", "1.0.0"));
        assert!(!admits("<*", "1.0.0"));
    }

    #[test]
    fn a_prerelease_satisfies_only_a_range_that_names_one_of_its_release() {
        assert!(!admits("^1.2.3", "1.5.0-beta.1"));
        assert!(!admits("*", "1.0.0-beta"));
        assert!(!admits("^1.2.3", "2.0.0-rc.1"));
        assert!(admits("^1.2.3-beta.1", "1.2.3-beta.2"));
        assert!(!admits("^1.2.3-beta.1", "1.3.0-beta.2"));
        assert!(admits(">=1.2.3-0 <1.3.0", "1.2.3-alpha"));
    }

    #[test]
    fn a_tag_and_a_malformed_range_are_not_ranges() {
        for text in [
            "latest", "next", "beta", "^", ">=", "1.2.3 -", "1.2.3.4", "^^1", "a.b.c",
        ] {
            assert!(Range::parse(text).is_none(), "{text:?}");
        }
    }
}
