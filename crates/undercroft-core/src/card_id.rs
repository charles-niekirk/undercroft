//! Stable card identifiers.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A card's stable identifier, `<source>.<topic>[.<qualifier>]`, e.g.
/// `planning.conservation-area`, `planning.listed-building.nearby` or `flood.zone`.
///
/// Each segment is lowercase letters, digits and single inner hyphens.
///
/// An id is part of the API contract: it is unique within a report and stable
/// across releases. Clients use it as a list key, to replace a card when the stream
/// updates it (an `UNAVAILABLE` card keeps the id of the card it stands in for), and
/// to look up icons and translations. Renaming one is a breaking change.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(try_from = "String")]
#[schema(
    value_type = String,
    pattern = r"^[a-z0-9]+(-[a-z0-9]+)*(\.[a-z0-9]+(-[a-z0-9]+)*){1,2}$",
    example = "planning.conservation-area"
)]
pub struct CardId(Cow<'static, str>);

/// The input is not a card id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a valid card id (expected `<source>.<topic>[.<qualifier>]` in [a-z0-9-])")]
pub struct InvalidCardId;

impl CardId {
    /// A card id from a literal, checked at compile time when used in a `const`:
    ///
    /// ```
    /// use undercroft_core::CardId;
    ///
    /// const CONSERVATION_AREA: CardId = CardId::from_static("planning.conservation-area");
    /// assert_eq!(CONSERVATION_AREA.as_str(), "planning.conservation-area");
    /// ```
    ///
    /// # Panics
    ///
    /// If `id` is not a valid card id.
    pub const fn from_static(id: &'static str) -> Self {
        assert!(is_valid(id.as_bytes()), "not a valid card id");
        Self(Cow::Borrowed(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Two or three dot-separated segments, each `[a-z0-9]+(-[a-z0-9]+)*`.
const fn is_valid(id: &[u8]) -> bool {
    let mut segments = 1;
    let mut i = 0;
    // The previous byte, or b'.' at the start of a segment.
    let mut prev = b'.';
    while i < id.len() {
        let b = id[i];
        match b {
            b'a'..=b'z' | b'0'..=b'9' => {}
            // Not at the start of a segment, nor after another hyphen.
            b'-' if prev != b'.' && prev != b'-' => {}
            // Not at the start, nor after a hyphen or an empty segment.
            b'.' if prev != b'.' && prev != b'-' => segments += 1,
            _ => return false,
        }
        prev = b;
        i += 1;
    }
    prev != b'.' && prev != b'-' && (segments == 2 || segments == 3)
}

impl FromStr for CardId {
    type Err = InvalidCardId;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        if is_valid(id.as_bytes()) {
            Ok(Self(Cow::Owned(id.to_owned())))
        } else {
            Err(InvalidCardId)
        }
    }
}

impl TryFrom<String> for CardId {
    type Error = InvalidCardId;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if is_valid(id.as_bytes()) {
            Ok(Self(Cow::Owned(id)))
        } else {
            Err(InvalidCardId)
        }
    }
}

impl fmt::Display for CardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_two_or_three_segments() {
        for id in [
            "planning.conservation-area",
            "planning.listed-building.nearby",
            "flood.zone",
            "flood.surface-water",
            "crime.street",
            "epc.rating",
            "imd2025.decile",
        ] {
            assert_eq!(
                id.parse::<CardId>().map(|id| id.to_string()).as_deref(),
                Ok(id)
            );
        }
    }

    #[test]
    fn rejects_other_shapes() {
        for id in [
            "",
            "planning",
            "a.b.c.d",
            ".planning.zone",
            "planning.zone.",
            "planning..zone",
            "Planning.zone",
            "planning.flood_zone",
            "planning.-zone",
            "planning.zone-",
            "planning.flood--zone",
            "planning.zone-.x",
            "planning zone.x",
            "planning.zoné",
        ] {
            assert_eq!(id.parse::<CardId>(), Err(InvalidCardId), "{id:?}");
        }
    }

    #[test]
    fn static_and_parsed_ids_are_equal() {
        const ID: CardId = CardId::from_static("flood.zone");
        assert_eq!(ID, "flood.zone".parse().unwrap());
    }

    #[test]
    fn serde_is_a_plain_validated_string() {
        let id = CardId::from_static("crime.street");
        assert_eq!(serde_json::to_string(&id).unwrap(), r#""crime.street""#);
        assert_eq!(
            serde_json::from_str::<CardId>(r#""crime.street""#).unwrap(),
            id
        );
        assert!(serde_json::from_str::<CardId>(r#""crime""#).is_err());
    }
}
