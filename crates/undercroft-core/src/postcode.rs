//! UK postcodes.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A UK postcode with a valid shape, normalised to upper case with a single space
/// before the inward code, e.g. `BA1 1LN` or `SW1A 2AA`.
///
/// Parsing ignores case and whitespace. It checks the shape only, the same shape
/// postcodes.io accepts (`[A-Z]{1,2}[0-9][A-Z0-9]? [0-9][A-Z]{2}`); whether the
/// postcode exists is for the geocoder to say.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(try_from = "String")]
#[schema(
    value_type = String,
    pattern = "^[A-Z]{1,2}[0-9][A-Z0-9]? [0-9][A-Z]{2}$",
    example = "BA1 1LN"
)]
pub struct Postcode(String);

/// The input is not a UK postcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a valid UK postcode")]
pub struct InvalidPostcode;

impl Postcode {
    /// The normalised postcode, e.g. `BA1 1LN`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The outward code (area and district), e.g. `BA1`.
    pub fn outward(&self) -> &str {
        &self.0[..self.0.len() - 4]
    }

    /// The inward code (sector and unit), e.g. `1LN`.
    pub fn inward(&self) -> &str {
        &self.0[self.0.len() - 3..]
    }
}

impl FromStr for Postcode {
    type Err = InvalidPostcode;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let compact: Vec<u8> = input
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .map(|b| b.to_ascii_uppercase())
            .collect();
        if !(5..=7).contains(&compact.len()) {
            return Err(InvalidPostcode);
        }
        let (outward, inward) = compact.split_at(compact.len() - 3);
        if !is_outward(outward) || !is_inward(inward) {
            return Err(InvalidPostcode);
        }
        let normalised = outward.iter().chain(b" ").chain(inward);
        Ok(Self(normalised.map(|&b| char::from(b)).collect()))
    }
}

/// `[A-Z]{1,2}[0-9][A-Z0-9]?`
fn is_outward(code: &[u8]) -> bool {
    let letters = code.iter().take_while(|b| b.is_ascii_uppercase()).count();
    if !(1..=2).contains(&letters) {
        return false;
    }
    match &code[letters..] {
        [digit] => digit.is_ascii_digit(),
        [digit, last] => {
            digit.is_ascii_digit() && (last.is_ascii_digit() || last.is_ascii_uppercase())
        }
        _ => false,
    }
}

/// `[0-9][A-Z]{2}`
fn is_inward(code: &[u8]) -> bool {
    matches!(code, [digit, a, b]
        if digit.is_ascii_digit() && a.is_ascii_uppercase() && b.is_ascii_uppercase())
}

impl TryFrom<String> for Postcode {
    type Error = InvalidPostcode;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl fmt::Display for Postcode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<String, InvalidPostcode> {
        input.parse::<Postcode>().map(|p| p.to_string())
    }

    #[test]
    fn normalises_every_outward_shape() {
        for (input, expected) in [
            ("M1 1AE", "M1 1AE"),        // A9
            ("b33 8th", "B33 8TH"),      // A99
            ("CR2 6XH", "CR2 6XH"),      // AA9
            ("dn551pt", "DN55 1PT"),     // AA99
            ("W1A 0AX", "W1A 0AX"),      // A9A
            (" ec1a  1bb ", "EC1A 1BB"), // AA9A
            ("SW1A\t2AA", "SW1A 2AA"),   // any whitespace
            ("B A 1 1 L N", "BA1 1LN"),  // stray spaces
        ] {
            assert_eq!(parse(input).as_deref(), Ok(expected), "{input:?}");
        }
    }

    #[test]
    fn rejects_bad_shapes() {
        for input in [
            "",
            "BA1",
            "1LN",
            "BA1 1L",
            "BA1 LLN",
            "ABC1 1LN",
            "1A1 1LN",
            "BA 1LN",
            "BA1A1 1LN",
            "BA1-1LN",
            "BÄ1 1LN",
            "SW1A 2AAA",
        ] {
            assert_eq!(parse(input), Err(InvalidPostcode), "{input:?}");
        }
    }

    #[test]
    fn splits_outward_and_inward() {
        let postcode: Postcode = "sw1a2aa".parse().unwrap();
        assert_eq!(postcode.outward(), "SW1A");
        assert_eq!(postcode.inward(), "2AA");
    }

    #[test]
    fn serde_round_trips_and_validates() {
        let postcode: Postcode = serde_json::from_str(r#""ba11ln""#).unwrap();
        assert_eq!(serde_json::to_string(&postcode).unwrap(), r#""BA1 1LN""#);
        assert!(serde_json::from_str::<Postcode>(r#""nope""#).is_err());
    }
}
