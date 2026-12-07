//! Unique Property Reference Numbers.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use utoipa::ToSchema;

/// A Unique Property Reference Number: a positive integer of up to 12 digits.
///
/// In JSON it is a string of digits without leading zeros, e.g. `"100120991537"`,
/// because it is an identifier rather than a quantity. Deserialising also accepts a
/// JSON integer, and leading zeros as the EPC register writes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, ToSchema)]
#[schema(value_type = String, pattern = "^[1-9][0-9]{0,11}$", example = "100120991537")]
pub struct Uprn(u64);

/// The input is not a UPRN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a valid UPRN (expected 1 to 12 digits, not all zero)")]
pub struct InvalidUprn;

impl Uprn {
    /// The largest UPRN, 12 nines.
    pub const MAX: u64 = 999_999_999_999;

    /// Wraps a UPRN, rejecting 0 and anything over 12 digits.
    pub const fn new(value: u64) -> Result<Self, InvalidUprn> {
        if value == 0 || value > Self::MAX {
            Err(InvalidUprn)
        } else {
            Ok(Self(value))
        }
    }

    /// The UPRN as an integer.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The UPRN zero-padded to 12 digits, as the EPC register expects it.
    pub fn zero_padded(self) -> String {
        format!("{:012}", self.0)
    }
}

impl FromStr for Uprn {
    type Err = InvalidUprn;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        if input.is_empty() || input.len() > 12 || !input.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidUprn);
        }
        Self::new(input.parse().map_err(|_| InvalidUprn)?)
    }
}

impl TryFrom<u64> for Uprn {
    type Error = InvalidUprn;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for Uprn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for Uprn {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Uprn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UprnVisitor;

        impl Visitor<'_> for UprnVisitor {
            type Value = Uprn;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a UPRN as a string of 1 to 12 digits, or an integer")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Uprn, E> {
                v.parse().map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Uprn, E> {
                Uprn::new(v).map_err(E::custom)
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Uprn, E> {
                u64::try_from(v)
                    .map_err(|_| E::custom(InvalidUprn))
                    .and_then(|v| self.visit_u64(v))
            }
        }

        deserializer.deserialize_any(UprnVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_digits_and_padding() {
        assert_eq!("100120991537".parse(), Ok(Uprn(100_120_991_537)));
        assert_eq!("000000012345".parse(), Ok(Uprn(12_345)));
        assert_eq!(" 7 ".parse(), Ok(Uprn(7)));
    }

    #[test]
    fn rejects_non_uprns() {
        for input in [
            "",
            "0",
            "000000000000",
            "1000000000000",
            "12a",
            "-1",
            "+1",
            "1 2",
        ] {
            assert_eq!(input.parse::<Uprn>(), Err(InvalidUprn), "{input:?}");
        }
        assert_eq!(Uprn::new(Uprn::MAX + 1), Err(InvalidUprn));
    }

    #[test]
    fn zero_pads_to_twelve_digits() {
        assert_eq!(Uprn(12_345).zero_padded(), "000000012345");
        assert_eq!(Uprn(Uprn::MAX).zero_padded(), "999999999999");
    }

    #[test]
    fn serialises_as_a_string_and_accepts_integers() {
        assert_eq!(serde_json::to_string(&Uprn(12_345)).unwrap(), r#""12345""#);
        assert_eq!(
            serde_json::from_str::<Uprn>(r#""000000012345""#).unwrap(),
            Uprn(12_345)
        );
        assert_eq!(serde_json::from_str::<Uprn>("12345").unwrap(), Uprn(12_345));
        assert!(serde_json::from_str::<Uprn>("0").is_err());
        assert!(serde_json::from_str::<Uprn>("-5").is_err());
        assert!(serde_json::from_str::<Uprn>("1.5").is_err());
    }
}
