//! Strict SemVer 2.0.0 parser and ordering for release version comparison.

use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreId::Numeric(a), PreId::Numeric(b)) => a.cmp(b),
            (PreId::Numeric(_), PreId::AlphaNum(_)) => Ordering::Less,
            (PreId::AlphaNum(_), PreId::Numeric(_)) => Ordering::Greater,
            (PreId::AlphaNum(a), PreId::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PreId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreId::Numeric(n) => write!(f, "{n}"),
            PreId::AlphaNum(s) => f.write_str(s),
        }
    }
}

/// Strict SemVer 2.0.0 version (ignoring `+build` metadata in equality and ordering).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<PreId>,
}

impl SemVer {
    /// Parses a SemVer 2.0.0 version string, stripping a single optional leading `v` or `V`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = strip_leading_v(raw.trim());
        let (without_build, build) = match s.split_once('+') {
            Some((a, b)) => (a, Some(b)),
            None => (s, None),
        };
        if let Some(build) = build
            && (build.is_empty()
                || build.split('.').any(|id| {
                    id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }))
        {
            return None;
        }
        let (core, pre_str) = match without_build.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (without_build, None),
        };
        let mut core_parts = core.split('.');
        let major = parse_numeric_id(core_parts.next()?)?;
        let minor = parse_numeric_id(core_parts.next()?)?;
        let patch = parse_numeric_id(core_parts.next()?)?;
        if core_parts.next().is_some() {
            return None;
        }
        let mut pre = Vec::new();
        if let Some(pre_str) = pre_str {
            if pre_str.is_empty() {
                return None;
            }
            for id in pre_str.split('.') {
                if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return None;
                }
                if id.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Numeric(parse_numeric_id(id)?));
                } else {
                    pre.push(PreId::AlphaNum(id.to_string()));
                }
            }
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// Returns the dot-joined prerelease label (e.g. `rc.11`), or `None` for stable versions.
    pub fn prerelease_label(&self) -> Option<String> {
        if self.pre.is_empty() {
            return None;
        }
        Some(
            self.pre
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("."),
        )
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // Release > prerelease.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let ord = a.cmp(b);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (i, id) in self.pre.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{id}")?;
            }
        }
        Ok(())
    }
}

fn parse_numeric_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Strips a single leading `v` or `V` prefix.
pub fn strip_leading_v(s: &str) -> &str {
    s.strip_prefix('v')
        .or_else(|| s.strip_prefix('V'))
        .unwrap_or(s)
}

/// Returns the version string without a leading `v`/`V`.
pub fn normalize_version(s: &str) -> String {
    strip_leading_v(s.trim()).to_string()
}

/// True when both parse as SemVer 2.0.0 and `candidate > current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (SemVer::parse(candidate), SemVer::parse(current)) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

/// True when `a` and `b` represent the same version (SemVer equality when both parse,
/// otherwise case-sensitive equality after stripping a leading `v`/`V`).
pub fn same_version(a: &str, b: &str) -> bool {
    match (SemVer::parse(a), SemVer::parse(b)) {
        (Some(va), Some(vb)) => va == vb,
        _ => normalize_version(a) == normalize_version(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_versions_and_strips_v() {
        assert_eq!(
            SemVer::parse("v0.2.7").unwrap().to_string(),
            "0.2.7".to_string()
        );
        assert_eq!(
            SemVer::parse("V1.2.3-rc.10+build.42").unwrap().to_string(),
            "1.2.3-rc.10".to_string()
        );
        assert!(SemVer::parse("0.2.7-dev").unwrap().is_prerelease());
        assert!(!SemVer::parse("0.2.7").unwrap().is_prerelease());
        assert_eq!(
            SemVer::parse("V1.2.3-rc.10+build.42")
                .unwrap()
                .prerelease_label()
                .as_deref(),
            Some("rc.10")
        );
        assert_eq!(SemVer::parse("0.2.7").unwrap().prerelease_label(), None);
    }

    #[test]
    fn rejects_invalid_versions() {
        for bad in [
            "",
            "v",
            "0.2",
            "0.2.7.1",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-rc..1",
            "1.2.3-rc.01",
            "1.2.3+",
            "1.2.3+build..1",
            "1.2.3-rc_1",
            "vv1.2.3",
            "1.2.x",
        ] {
            assert!(SemVer::parse(bad).is_none(), "should reject {bad:?}");
        }
    }

    #[test]
    fn prerelease_and_release_ordering() {
        let ordered = [
            "0.2.6",
            "0.2.7-alpha",
            "0.2.7-alpha.1",
            "0.2.7-alpha.beta",
            "0.2.7-beta",
            "0.2.7-beta.2",
            "0.2.7-beta.11",
            "0.2.7-dev",
            "0.2.7-rc.1",
            "0.2.7-rc.2",
            "0.2.7-rc.10",
            "0.2.7",
            "0.2.8-rc.1",
            "0.3.0",
            "1.0.0",
        ];
        for pair in ordered.windows(2) {
            let a = SemVer::parse(pair[0]).unwrap();
            let b = SemVer::parse(pair[1]).unwrap();
            assert!(a < b, "expected {} < {}", pair[0], pair[1]);
            assert!(is_newer(pair[1], pair[0]));
            assert!(!is_newer(pair[0], pair[1]));
        }
    }

    #[test]
    fn numeric_precedes_alphanumeric_and_build_is_ignored() {
        let a = SemVer::parse("1.0.0-1").unwrap();
        let b = SemVer::parse("1.0.0-alpha").unwrap();
        assert!(a < b);

        let c = SemVer::parse("v0.2.7+sha.abc123").unwrap();
        let d = SemVer::parse("0.2.7+sha.def456").unwrap();
        assert_eq!(c, d);
        assert_eq!(c.cmp(&d), Ordering::Equal);
        assert!(same_version("v0.2.7+1", "0.2.7+2"));
        assert!(!is_newer("v0.2.7+2", "0.2.7+1"));
    }
}
