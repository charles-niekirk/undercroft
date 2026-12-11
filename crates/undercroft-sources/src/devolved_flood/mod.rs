//! What the two devolved flood sources (NRW for Wales, SEPA for Scotland) have
//! in common: a likelihood band per mapped layer, how the layers of one hazard
//! are combined, and the cards.
//!
//! Both agencies publish each hazard (rivers, the sea, surface water) as a
//! polygon layer per likelihood band, and both are read at the property's
//! point. The cards use the same ids as the Environment Agency's long-term
//! flood cards (`flood.rivers-sea`, `flood.surface-water`), so a client reads
//! one shape whatever the country, and the same severity mapping: high
//! likelihood is `RED`, medium `AMBER`, and low or unmapped `CLEAR` (with the
//! open-data caveat).
//!
//! A hazard can need several reads (NRW's rivers and sea layers are separate;
//! SEPA has three layers per hazard). Those are combined here by
//! [`combine`], so one layer failing can never turn the hazard `CLEAR`.

mod classify;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use undercroft_core::Freshness;
use undercroft_engine::{Retrieval, SourceError};

pub use classify::{Agency, Findings, ZONE, cards};

/// A likelihood band, lowest first. The agencies' own words are `High`,
/// `Medium` and `Low`; what each means in annual chance differs by agency (and
/// by hazard for NRW), so the chance is kept in [`Agency::chance`], not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Band {
    Low,
    Medium,
    High,
}

impl Band {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    /// `High`, `Medium`, `Low`, in any case.
    pub fn parse_word(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

/// A mapped source of flooding. SEPA's coastal layers are [`Layer::Sea`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Layer {
    Rivers,
    Sea,
    SurfaceWater,
}

impl Layer {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rivers => "rivers",
            Self::Sea => "the sea",
            Self::SurfaceWater => "surface water",
        }
    }

    pub const fn hazard(self) -> Hazard {
        match self {
            Self::Rivers | Self::Sea => Hazard::RiversAndSea,
            Self::SurfaceWater => Hazard::SurfaceWater,
        }
    }
}

/// What one card is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hazard {
    RiversAndSea,
    SurfaceWater,
}

/// A mapped polygon that holds the point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandMatch {
    pub band: Band,
    pub layer: Layer,
    /// The agency's own model or map reference (NRW's `mm_id`, SEPA's
    /// `REFERENCE`), for tracing a card back to the map.
    pub reference: Option<String>,
}

/// One hazard's answer: every layer that was read, with how it was read.
#[derive(Debug, Clone)]
pub struct Read {
    pub matches: Vec<BandMatch>,
    pub retrieval: Retrieval,
    /// Layers of this hazard that could not be read. Only ever non-empty when
    /// a layer that was read already puts the point in a `Medium` or `High`
    /// band: the card then keeps that rating and says what is unchecked,
    /// because the answer cannot be reassuring and must not be hidden.
    pub unchecked: Vec<Layer>,
}

/// One layer's matches, with how they were retrieved.
pub type LayerRead = Result<(Vec<BandMatch>, Retrieval), SourceError>;

/// The hazard's answer from its layers' reads.
///
/// - Every layer read: the matches of all of them.
/// - Some failed, but one that was read is `Medium` or `High`: those matches,
///   with the failed layers in [`Read::unchecked`]. The failed layer might be
///   worse, but a known `AMBER` or `RED` is more useful than `UNAVAILABLE`,
///   and it is not reassuring.
/// - Some failed and nothing worse than `Low` was found: the first error, so
///   the card is `UNAVAILABLE`. A failed read is never `CLEAR`.
pub fn combine(layers: Vec<(Layer, LayerRead)>) -> Result<Read, SourceError> {
    let mut matches = Vec::new();
    let mut unchecked = Vec::new();
    let mut first_error = None;
    let mut retrieval: Option<Retrieval> = None;
    for (layer, read) in layers {
        match read {
            Ok((found, seen)) => {
                matches.extend(found);
                retrieval = Some(retrieval.map_or(seen, |so_far| merge(so_far, seen)));
            }
            Err(err) => {
                if !unchecked.contains(&layer) {
                    unchecked.push(layer);
                }
                first_error.get_or_insert(err);
            }
        }
    }
    let worst = matches.iter().map(|m| m.band).max();
    match (retrieval, first_error) {
        (Some(retrieval), None) => Ok(Read {
            matches,
            retrieval,
            unchecked,
        }),
        (Some(retrieval), Some(_)) if worst >= Some(Band::Medium) => Ok(Read {
            matches,
            retrieval,
            unchecked,
        }),
        (_, Some(err)) => Err(err),
        // No layers at all: a source bug, never a clear.
        (None, None) => Err(SourceError::from(
            undercroft_upstream::UpstreamError::decode("no flood layers were asked"),
        )),
    }
}

/// The more conservative account of two retrievals: the earlier time, the
/// stalest freshness and the earlier data date.
fn merge(a: Retrieval, b: Retrieval) -> Retrieval {
    let rank = |f: Freshness| match f {
        Freshness::Live => 0,
        Freshness::Cached => 1,
        Freshness::Stale => 2,
    };
    Retrieval {
        retrieved_at: a.retrieved_at.min(b.retrieved_at),
        freshness: if rank(a.freshness) >= rank(b.freshness) {
            a.freshness
        } else {
            b.freshness
        },
        data_as_of: match (a.data_as_of, b.data_as_of) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        },
    }
}

/// Sorted, de-duplicated strings.
fn distinct<'a>(values: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    values.collect()
}
