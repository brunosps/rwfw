//! npm version ranges, as a `package.json` writes them (`^3.3.0`, `>= 3`, `1.2 - 2`, `^1 || ^2`):
//! enough to tell whether a range accepts a version.
//!
//! The grammar is npm's, not Cargo's: `1.2` is `1.2.x` here, where Cargo reads `^1.2`. Whatever
//! this does not read (a git URL, `npm:`, `workspace:`, a tag) is no range, and the caller treats
//! it as accepting only the version it already has.

use semver::{BuildMetadata, Prerelease, Version};

/// Comparator sets joined by `||`: a version that passes every comparator of one set passes.
#[derive(Debug, Clone, PartialEq)]
pub struct Range(Vec<Vec<Comparator>>);

#[derive(Debug, Clone, PartialEq)]
struct Comparator {
    op: Op,
    version: Version,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

impl Comparator {
    fn test(&self, version: &Version) -> bool {
        match self.op {
            Op::Lt => version < &self.version,
            Op::Le => version <= &self.version,
            Op::Gt => version > &self.version,
            Op::Ge => version >= &self.version,
            Op::Eq => version == &self.version,
        }
    }
}

impl Range {
    pub fn parse(text: &str) -> Option<Self> {
        text.split("||")
            .map(|set| comparator_set(set.trim()))
            .collect::<Option<Vec<_>>>()
            .map(Self)
    }

    pub fn accepts(&self, version: &Version) -> bool {
        self.0.iter().any(|set| test_set(set, version))
    }
}

/// A version as jsDelivr and the lock write it (`3.3.2`, `4.0.0-beta.1`), without build metadata,
/// which npm does not order by.
pub fn version(text: &str) -> Option<Version> {
    let mut version = Version::parse(text.trim().trim_start_matches(['v', 'V'])).ok()?;
    version.build = BuildMetadata::EMPTY;
    Some(version)
}

/// npm's rule for pre-releases: one passes only when a comparator of the set names a pre-release
/// of the same `major.minor.patch`.
fn test_set(set: &[Comparator], version: &Version) -> bool {
    if !set.iter().all(|comparator| comparator.test(version)) {
        return false;
    }
    version.pre.is_empty()
        || set.iter().any(|comparator| {
            !comparator.version.pre.is_empty()
                && comparator.version.major == version.major
                && comparator.version.minor == version.minor
                && comparator.version.patch == version.patch
        })
}

fn comparator_set(text: &str) -> Option<Vec<Comparator>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if let [from, "-", to] = words[..] {
        return hyphen(partial(from)?, partial(to)?);
    }
    // `>= 3` and `~ 1.2` are `>=3` and `~1.2`.
    let mut tokens: Vec<String> = Vec::new();
    let mut pending = String::new();
    for word in words {
        if OPERATORS.contains(&word) {
            if !pending.is_empty() {
                return None;
            }
            pending = word.to_string();
        } else {
            tokens.push(std::mem::take(&mut pending) + word);
        }
    }
    if !pending.is_empty() {
        return None;
    }
    let mut set = Vec::new();
    for token in tokens {
        set.extend(comparators(&token)?);
    }
    Some(set)
}

const OPERATORS: [&str; 8] = [">=", "<=", ">", "<", "=", "~>", "~", "^"];

/// A version with parts left out or written as `x`, `X` or `*`.
#[derive(Debug, Clone, PartialEq)]
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Prerelease,
}

fn partial(text: &str) -> Option<Partial> {
    let text = text.trim_start_matches(['v', 'V', '=']);
    let text = text.split_once('+').map_or(text, |(version, _)| version);
    let (numbers, pre) = match text.split_once('-') {
        Some((numbers, pre)) => (numbers, Prerelease::new(pre).ok()?),
        None => (text, Prerelease::EMPTY),
    };
    let mut parts = numbers.split('.');
    let mut next = |wild: &mut bool| -> Option<Option<u64>> {
        match parts.next() {
            None => {
                *wild = true;
                Some(None)
            }
            Some("x" | "X" | "*") => {
                *wild = true;
                Some(None)
            }
            Some(_) if *wild => Some(None),
            Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                Some(Some(digits.parse().ok()?))
            }
            Some(_) => None,
        }
    };
    let mut wild = false;
    let major = next(&mut wild)?;
    let minor = next(&mut wild)?;
    let patch = next(&mut wild)?;
    if parts.next().is_some() || (patch.is_none() && !pre.is_empty()) {
        return None;
    }
    Some(Partial {
        major,
        minor,
        patch,
        pre,
    })
}

fn at(major: u64, minor: u64, patch: u64, pre: Prerelease) -> Version {
    Version {
        major,
        minor,
        patch,
        pre,
        build: BuildMetadata::EMPTY,
    }
}

/// `X.Y.Z-0`: below every pre-release of `X.Y.Z`, the bound that keeps them out.
fn below(major: u64, minor: u64, patch: u64) -> Version {
    at(
        major,
        minor,
        patch,
        Prerelease::new("0").expect("0 is a pre-release"),
    )
}

fn compare(op: Op, version: Version) -> Comparator {
    Comparator { op, version }
}

/// The comparators one token stands for.
fn comparators(token: &str) -> Option<Vec<Comparator>> {
    let op = OPERATORS
        .iter()
        .find(|op| token.starts_with(**op))
        .copied()
        .unwrap_or("");
    let version = partial(&token[op.len()..])?;
    let Partial {
        major,
        minor,
        patch,
        pre,
    } = version;
    let Some(major) = major else {
        // `*`, `>=*`: any version; `>*`, `<*`: none.
        return Some(match op {
            ">" | "<" => vec![compare(Op::Lt, below(0, 0, 0))],
            _ => Vec::new(),
        });
    };
    let next_major = || major.checked_add(1);
    Some(match (op, minor, patch) {
        ("" | "=", None, _) | ("~" | "~>" | "^", None, _) => vec![
            compare(Op::Ge, at(major, 0, 0, Prerelease::EMPTY)),
            compare(Op::Lt, below(next_major()?, 0, 0)),
        ],
        ("" | "=" | "~" | "~>", Some(minor), None) => vec![
            compare(Op::Ge, at(major, minor, 0, Prerelease::EMPTY)),
            compare(Op::Lt, below(major, minor.checked_add(1)?, 0)),
        ],
        ("" | "=", Some(minor), Some(patch)) => {
            vec![compare(Op::Eq, at(major, minor, patch, pre))]
        }
        ("~" | "~>", Some(minor), Some(patch)) => vec![
            compare(Op::Ge, at(major, minor, patch, pre)),
            compare(Op::Lt, below(major, minor.checked_add(1)?, 0)),
        ],
        ("^", Some(minor), None) => vec![
            compare(Op::Ge, at(major, minor, 0, Prerelease::EMPTY)),
            if major == 0 {
                compare(Op::Lt, below(0, minor.checked_add(1)?, 0))
            } else {
                compare(Op::Lt, below(next_major()?, 0, 0))
            },
        ],
        ("^", Some(minor), Some(patch)) => vec![
            compare(Op::Ge, at(major, minor, patch, pre)),
            if major != 0 {
                compare(Op::Lt, below(next_major()?, 0, 0))
            } else if minor != 0 {
                compare(Op::Lt, below(0, minor.checked_add(1)?, 0))
            } else {
                compare(Op::Lt, below(0, 0, patch.checked_add(1)?))
            },
        ],
        (">" | ">=" | "<" | "<=", Some(minor), Some(patch)) => {
            let op = match op {
                ">" => Op::Gt,
                ">=" => Op::Ge,
                "<" => Op::Lt,
                _ => Op::Le,
            };
            vec![compare(op, at(major, minor, patch, pre))]
        }
        // A partial version after a comparison fills in with zeros, rounding the way npm does:
        // `>1.2` is `>=1.3.0`, `<=1.2` is `<1.3.0-0`.
        (">", Some(minor), None) => {
            vec![compare(
                Op::Ge,
                at(major, minor.checked_add(1)?, 0, Prerelease::EMPTY),
            )]
        }
        (">", None, _) => vec![compare(Op::Ge, at(next_major()?, 0, 0, Prerelease::EMPTY))],
        (">=", minor, _) => vec![compare(
            Op::Ge,
            at(major, minor.unwrap_or(0), 0, Prerelease::EMPTY),
        )],
        ("<", minor, _) => vec![compare(Op::Lt, below(major, minor.unwrap_or(0), 0))],
        ("<=", Some(minor), None) => {
            vec![compare(Op::Lt, below(major, minor.checked_add(1)?, 0))]
        }
        ("<=", None, _) => vec![compare(Op::Lt, below(next_major()?, 0, 0))],
        _ => return None,
    })
}

/// `1.2.3 - 2.3.4`: from the first, at least, to the second, at most; a partial end takes all of
/// its versions (`1.2 - 2` is `>=1.2.0 <3.0.0-0`).
fn hyphen(from: Partial, to: Partial) -> Option<Vec<Comparator>> {
    let mut set = Vec::new();
    if let Some(major) = from.major {
        set.push(compare(
            Op::Ge,
            at(
                major,
                from.minor.unwrap_or(0),
                from.patch.unwrap_or(0),
                if from.patch.is_some() {
                    from.pre
                } else {
                    Prerelease::EMPTY
                },
            ),
        ));
    }
    match (to.major, to.minor, to.patch) {
        (None, _, _) => {}
        (Some(major), None, _) => set.push(compare(Op::Lt, below(major.checked_add(1)?, 0, 0))),
        (Some(major), Some(minor), None) => {
            set.push(compare(Op::Lt, below(major, minor.checked_add(1)?, 0)))
        }
        (Some(major), Some(minor), Some(patch)) => {
            set.push(compare(Op::Le, at(major, minor, patch, to.pre)))
        }
    }
    Some(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(range: &str, v: &str) -> bool {
        Range::parse(range)
            .unwrap_or_else(|| panic!("{range} does not read"))
            .accepts(&version(v).unwrap())
    }

    #[test]
    fn npm_ranges_accept_what_npm_accepts() {
        // (range, accepted, refused): checked against node-semver's `satisfies`.
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                "^3.3.0",
                &["3.3.0", "3.3.2", "3.9.0"],
                &["3.2.9", "4.0.0", "4.0.0-0", "3.4.0-beta"],
            ),
            ("^0.3.0", &["0.3.0", "0.3.5"], &["0.4.0", "0.2.9"]),
            ("^0.0.3", &["0.0.3"], &["0.0.4", "0.0.2"]),
            ("^0.0", &["0.0.0", "0.0.9"], &["0.1.0"]),
            ("^0.x", &["0.0.1", "0.9.9"], &["1.0.0"]),
            ("^1.2.x", &["1.2.0", "1.9.0"], &["2.0.0", "1.1.9"]),
            ("^1", &["1.0.0", "1.9.9"], &["2.0.0", "0.9.0"]),
            ("~1.2.3", &["1.2.3", "1.2.9"], &["1.3.0", "1.2.2"]),
            ("~1.2", &["1.2.0", "1.2.9"], &["1.3.0"]),
            ("~1", &["1.0.0", "1.9.9"], &["2.0.0"]),
            ("~>1.2", &["1.2.5"], &["1.3.0"]),
            ("~ 1.2", &["1.2.5"], &["1.3.0"]),
            (
                ">= 3",
                &["3.0.0", "3.2.2", "9.0.0"],
                &["2.9.9", "4.0.0-beta"],
            ),
            (">=3", &["3.0.0"], &["2.0.0"]),
            (">1", &["2.0.0"], &["1.9.9", "1.0.0"]),
            (">1.2", &["1.3.0"], &["1.2.9"]),
            (">1.2.3", &["1.2.4"], &["1.2.3"]),
            ("<1.2", &["1.1.9"], &["1.2.0", "1.2.0-beta"]),
            ("<=1.2", &["1.2.9"], &["1.3.0"]),
            ("<=1", &["1.9.9"], &["2.0.0"]),
            ("<=1.2.3", &["1.2.3"], &["1.2.4"]),
            ("1.2.3", &["1.2.3"], &["1.2.4", "1.2.2"]),
            ("=1.2.3", &["1.2.3"], &["1.2.4"]),
            ("v1.2.3", &["1.2.3"], &["1.2.4"]),
            ("1.2", &["1.2.0", "1.2.9"], &["1.3.0", "1.1.0"]),
            ("1", &["1.0.0", "1.9.9"], &["2.0.0"]),
            ("1.x", &["1.5.0"], &["2.0.0"]),
            ("1.2.*", &["1.2.7"], &["1.3.0"]),
            ("*", &["0.0.1", "9.9.9"], &["1.0.0-beta"]),
            ("x", &["1.0.0"], &[]),
            ("", &["1.0.0"], &["1.0.0-rc.1"]),
            ("1.2 - 2.3.4", &["1.2.0", "2.3.4"], &["1.1.9", "2.3.5"]),
            ("1.2.3 - 2", &["2.9.9"], &["3.0.0", "1.2.2"]),
            ("1.2.3 - 2.3", &["2.3.9"], &["2.4.0"]),
            (">=1.0.0 <2.0.0", &["1.5.0"], &["2.0.0", "0.9.0"]),
            ("^1 || ^2", &["1.0.0", "2.5.0"], &["3.0.0"]),
            ("^1.0.0 || >=3 <4", &["3.5.0"], &["2.0.0"]),
            (
                "^1.2.3-beta.2",
                &["1.2.3-beta.2", "1.2.3-beta.3", "1.2.3", "1.5.0"],
                &["1.2.3-beta.1", "1.2.4-beta.1", "2.0.0"],
            ),
            (
                ">=4.0.0-rc.1",
                &["4.0.0-rc.2", "4.0.0", "5.0.0"],
                &["4.0.0-beta", "5.0.0-rc.1"],
            ),
            ("1.2.3+build", &["1.2.3"], &[]),
            (">*", &[], &["1.0.0"]),
        ];
        for (range, accepted, refused) in cases {
            for v in *accepted {
                assert!(accepts(range, v), "{range} should accept {v}");
            }
            for v in *refused {
                assert!(!accepts(range, v), "{range} should refuse {v}");
            }
        }
    }

    #[test]
    fn what_is_not_a_range_does_not_read() {
        for text in [
            "latest",
            "next",
            "github:lit/lit",
            "git+https://github.com/lit/lit.git",
            "https://example.com/x.tgz",
            "file:../x",
            "npm:lit-html@^3",
            "workspace:*",
            "link:../x",
            "1.2.3.4",
            ">=",
            "^",
            "1.2.3 -",
            "1.x-beta",
            "a.b.c",
        ] {
            assert_eq!(Range::parse(text), None, "{text}");
        }
    }

    #[test]
    fn versions_ignore_build_metadata() {
        assert_eq!(version("1.2.3+abc"), version("1.2.3"));
        assert_eq!(version("v1.2.3"), version("1.2.3"));
        assert!(version("3.3.1") < version("3.3.2"));
        assert!(version("3.3.2-0") < version("3.3.2"));
        assert_eq!(version("4.4"), None);
    }
}
