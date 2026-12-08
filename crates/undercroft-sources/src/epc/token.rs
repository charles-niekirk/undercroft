//! The EPC bearer token, which must never reach a log, a fixture or a
//! response.

use std::fmt;

/// The EPC register's bearer token (`UNDERCROFT_EPC_TOKEN`).
///
/// Its [`Debug`](fmt::Debug) output hides the value, so a config struct that
/// holds one is safe to log. It has no `Display` and no `Serialize`. Read it
/// with [`expose`](Self::expose), which only the client does.
#[derive(Clone, PartialEq, Eq)]
pub struct EpcToken(String);

/// A token is empty or cannot be sent in a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a usable bearer token (expected visible characters without spaces)")]
pub struct InvalidToken;

impl EpcToken {
    /// Wraps a token, trimming surrounding whitespace. Rejects an empty one,
    /// and one with characters a header cannot carry.
    pub fn new(token: &str) -> Result<Self, InvalidToken> {
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(InvalidToken);
        }
        Ok(Self(token.to_owned()))
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EpcToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EpcToken(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_token() {
        let token = EpcToken::new("  s3cr3t-value \n").unwrap();
        assert_eq!(token.expose(), "s3cr3t-value");
        assert_eq!(format!("{token:?}"), "EpcToken(<redacted>)");
        assert!(!format!("{:#?}", Some(&token)).contains("s3cr3t"));
    }

    #[test]
    fn unusable_tokens_are_rejected() {
        for bad in ["", "   ", "two words", "tab\tinside", "caf\u{e9}"] {
            assert_eq!(EpcToken::new(bad), Err(InvalidToken), "{bad:?}");
        }
    }
}
