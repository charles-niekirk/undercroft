//! Ofcom Connected Nations broadband coverage (UK).

mod client;
mod key;
mod model;

pub use client::{DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT};
pub use key::{InvalidKey, OfcomKey};
pub use model::{Coverage, GIGABIT_MBIT, Row, SUPERFAST_MBIT, Speeds, Tier, ULTRAFAST_MBIT};

/// The environment variable holding the Ofcom subscription key.
pub const KEY_ENV: &str = "UNDERCROFT_OFCOM_KEY";
