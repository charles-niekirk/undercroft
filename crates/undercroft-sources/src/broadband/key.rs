//! The Ofcom subscription key, which must never reach a log, a fixture or a
//! response.

use std::fmt;

/// Ofcom's API subscription key (`UNDERCROFT_OFCOM_KEY`), sent in the
/// `Ocp-Apim-Subscription-Key` header.
///
/// Its [`Debug`](fmt::Debug) output hides the value, so a config struct that
/// holds one is safe to log. It has no `Display` and no `Serialize`. Read it
/// with [`expose`](Self::expose), which only the client does.
#[derive(Clone, PartialEq, Eq)]
pub struct OfcomKey(String);

/// A key is empty or cannot be sent in a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a usable subscription key (expected visible characters without spaces)")]
pub struct InvalidKey;

impl OfcomKey {
    /// Wraps a key, trimming surrounding whitespace. Rejects an empty one,
    /// and one with characters a header cannot carry.
    pub fn new(key: &str) -> Result<Self, InvalidKey> {
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(InvalidKey);
        }
        Ok(Self(key.to_owned()))
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OfcomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OfcomKey(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_key() {
        let key = OfcomKey::new("  s3cr3t-value \n").unwrap();
        assert_eq!(key.expose(), "s3cr3t-value");
        assert_eq!(format!("{key:?}"), "OfcomKey(<redacted>)");
        assert!(!format!("{:#?}", Some(&key)).contains("s3cr3t"));
    }

    #[test]
    fn unusable_keys_are_rejected() {
        for bad in ["", "   ", "two words", "tab\tinside", "caf\u{e9}"] {
            assert_eq!(OfcomKey::new(bad), Err(InvalidKey), "{bad:?}");
        }
    }
}
