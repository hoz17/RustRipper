//! Versions of Unity, such as `2021.3.5f1`. Most formats depend on them.

use std::fmt;
use std::str::FromStr;

use crate::Error;

/// The kind of a Unity release, in the order in which they are published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ReleaseKind {
    #[default]
    Alpha,
    Beta,
    China,
    Final,
    Patch,
    Experimental,
}

/// A version of the Unity engine, such as `2022.3.10f1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnityVersion {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub kind: ReleaseKind,
    pub number: u8,
}

impl UnityVersion {
    /// The final release of a version.
    pub const fn new(major: u16, minor: u16, build: u16) -> Self {
        Self { major, minor, build, kind: ReleaseKind::Final, number: 1 }
    }

    /// The first build of a version, before which only older versions come.
    pub const fn first(major: u16, minor: u16) -> Self {
        Self { major, minor, build: 0, kind: ReleaseKind::Alpha, number: 0 }
    }

    pub fn from_bits(bits: u64) -> Self {
        let kind = match (bits >> 8) as u8 {
            0 => ReleaseKind::Alpha,
            1 => ReleaseKind::Beta,
            2 => ReleaseKind::China,
            3 => ReleaseKind::Final,
            4 => ReleaseKind::Patch,
            _ => ReleaseKind::Experimental,
        };
        Self { major: (bits >> 48) as u16, minor: (bits >> 32) as u16, build: (bits >> 16) as u16, kind, number: bits as u8 }
    }

    /// Whether the version was removed from the file, which Unity can do for asset bundles.
    pub fn is_stripped(&self) -> bool {
        self.major == 0
    }

    /// Whether this is the version with these numbers or a newer one.
    pub fn at_least(&self, major: u16, minor: u16) -> bool {
        (self.major, self.minor) >= (major, minor)
    }
}

impl FromStr for UnityVersion {
    type Err = Error;

    /// Parses the start of a text. What follows the version, such as the `c1` of Chinese builds or a hash, is ignored.
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || Error::new(format!("'{text}' is not a Unity version"));
        let mut rest = text;
        let mut number = |separator: bool| -> Option<u16> {
            if separator {
                rest = rest.strip_prefix('.')?;
            }
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            let value = rest[..end].parse().ok()?;
            rest = &rest[end..];
            Some(value)
        };
        let major = number(false).ok_or_else(invalid)?;
        let minor = number(true).ok_or_else(invalid)?;
        let build = number(true).unwrap_or(0);
        let mut version = Self { major, minor, build, kind: ReleaseKind::Final, number: 1 };
        if let Some(letter) = rest.chars().next() {
            version.kind = match letter {
                'a' => ReleaseKind::Alpha,
                'b' => ReleaseKind::Beta,
                'c' => ReleaseKind::China,
                'p' => ReleaseKind::Patch,
                'x' => ReleaseKind::Experimental,
                _ => ReleaseKind::Final,
            };
            let digits = &rest[letter.len_utf8()..];
            let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
            version.number = digits[..end].parse().unwrap_or(1);
        }
        Ok(version)
    }
}

impl fmt::Display for UnityVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let letter = match self.kind {
            ReleaseKind::Alpha => 'a',
            ReleaseKind::Beta => 'b',
            ReleaseKind::China => 'c',
            ReleaseKind::Final => 'f',
            ReleaseKind::Patch => 'p',
            ReleaseKind::Experimental => 'x',
        };
        write!(f, "{}.{}.{}{letter}{}", self.major, self.minor, self.build, self.number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_parsed_and_written() {
        for text in ["2022.3.10f1", "6000.3.16f1", "5.0.0a5", "2019.4.1p3"] {
            assert_eq!(text.parse::<UnityVersion>().unwrap().to_string(), text);
        }
        assert_eq!("2021.3.5f1c1".parse::<UnityVersion>().unwrap().to_string(), "2021.3.5f1");
        assert!("abc".parse::<UnityVersion>().is_err());
    }

    #[test]
    fn versions_are_ordered() {
        let parse = |text: &str| text.parse::<UnityVersion>().unwrap();
        assert!(parse("5.6.0f1") < parse("2017.1.0b1"));
        assert!(parse("2017.1.0b1") < parse("2017.1.0f1"));
        assert!(parse("6000.0.9f1") < parse("6000.0.10a1"));
    }
}
