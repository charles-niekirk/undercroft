//! Ofcom's coverage payload, and what the cache keeps of it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use undercroft_upstream::UpstreamError;

/// Ofcom's `Superfast` threshold, in Mbit/s download.
pub const SUPERFAST_MBIT: u32 = 30;
/// Ofcom's `Ultrafast` threshold, in Mbit/s download.
pub const ULTRAFAST_MBIT: u32 = 300;
/// Gigabit-capable, in Mbit/s download.
pub const GIGABIT_MBIT: u32 = 1_000;

/// What Ofcom's API sends for a postcode: one row per UPRN.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct RawCoverage {
    availability: Vec<Value>,
    /// The number of rows Ofcom says it listed.
    count: Option<u64>,
}

/// One UPRN's row. Speeds are in Mbit/s; Ofcom writes `-1` for "no such
/// service predicted".
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawRow {
    #[serde(rename = "UPRN")]
    uprn: u64,
    #[serde(default)]
    max_bb_predicted_down: Option<i64>,
    #[serde(default)]
    max_bb_predicted_up: Option<i64>,
    #[serde(default)]
    max_sfbb_predicted_down: Option<i64>,
    #[serde(default)]
    max_sfbb_predicted_up: Option<i64>,
    #[serde(default)]
    max_ufbb_predicted_down: Option<i64>,
    #[serde(default)]
    max_ufbb_predicted_up: Option<i64>,
    #[serde(default)]
    max_predicted_down: Option<i64>,
    #[serde(default)]
    max_predicted_up: Option<i64>,
}

/// The predicted speeds of one service tier, in Mbit/s. `None` is "no
/// prediction", which Ofcom writes as `-1`; it is not "slow".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speeds {
    pub down: Option<u32>,
    pub up: Option<u32>,
}

impl Speeds {
    fn new(down: Option<i64>, up: Option<i64>) -> Self {
        let read = |v: Option<i64>| v.filter(|v| *v > 0).and_then(|v| u32::try_from(v).ok());
        Self {
            down: read(down),
            up: read(up),
        }
    }
}

/// How fast the best predicted service is, by Ofcom's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    /// Ofcom predicts no speed at all for the address. This is not a
    /// finding that there is no broadband.
    NoPrediction,
    /// Below `Superfast` (under 30 Mbit/s).
    Basic,
    /// 30 Mbit/s or more.
    Superfast,
    /// 300 Mbit/s or more.
    Ultrafast,
}

impl Tier {
    /// The tier a download speed falls in.
    pub fn of(down: Option<u32>) -> Self {
        match down {
            None => Self::NoPrediction,
            Some(d) if d >= ULTRAFAST_MBIT => Self::Ultrafast,
            Some(d) if d >= SUPERFAST_MBIT => Self::Superfast,
            Some(_) => Self::Basic,
        }
    }

    /// Ofcom's own word for it, which its terms say must not be altered.
    /// `None` for [`NoPrediction`](Self::NoPrediction).
    pub const fn descriptor(self) -> Option<&'static str> {
        match self {
            Self::NoPrediction => None,
            Self::Basic => Some("Basic"),
            Self::Superfast => Some("Superfast"),
            Self::Ultrafast => Some("Ultrafast"),
        }
    }
}

/// One UPRN's predicted broadband. Nothing else of Ofcom's row is kept: not
/// the address, which is not needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub uprn: u64,
    pub basic: Speeds,
    pub superfast: Speeds,
    pub ultrafast: Speeds,
    /// Ofcom's own "maximum predicted" (the best of the three).
    pub overall: Speeds,
}

impl Row {
    /// The best predicted download speed, in Mbit/s, across every field Ofcom
    /// gives (so that one inconsistent field cannot hide a faster service).
    pub fn best_down(&self) -> Option<u32> {
        [
            self.basic.down,
            self.superfast.down,
            self.ultrafast.down,
            self.overall.down,
        ]
        .into_iter()
        .flatten()
        .max()
    }

    /// The best predicted upload speed, in Mbit/s.
    pub fn best_up(&self) -> Option<u32> {
        [
            self.basic.up,
            self.superfast.up,
            self.ultrafast.up,
            self.overall.up,
        ]
        .into_iter()
        .flatten()
        .max()
    }

    pub fn tier(&self) -> Tier {
        Tier::of(self.best_down())
    }
}

/// A postcode's rows, as the cache keeps them. An empty `rows` is Ofcom's
/// "post code not found" (or a postcode with no rows): never a finding that
/// the postcode has broadband.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub rows: Vec<Row>,
    /// Rows that could not be read, skipped so that one odd row does not hide
    /// the others. They are counted so that no summary reads as complete.
    pub skipped: u32,
}

impl RawCoverage {
    /// The rows, or an error if Ofcom's own count does not match its list or
    /// no row at all can be read.
    pub(super) fn into_coverage(self) -> Result<Coverage, UpstreamError> {
        let listed = self.availability.len();
        if let Some(count) = self.count
            && count != listed as u64
        {
            return Err(UpstreamError::decode(format!(
                "Ofcom counted {count} rows but listed {listed}"
            )));
        }
        let mut rows = Vec::with_capacity(listed);
        let mut skipped = 0_u32;
        for (index, value) in self.availability.iter().enumerate() {
            match RawRow::deserialize(value) {
                Ok(raw) if raw.uprn > 0 => rows.push(Row {
                    uprn: raw.uprn,
                    basic: Speeds::new(raw.max_bb_predicted_down, raw.max_bb_predicted_up),
                    superfast: Speeds::new(raw.max_sfbb_predicted_down, raw.max_sfbb_predicted_up),
                    ultrafast: Speeds::new(raw.max_ufbb_predicted_down, raw.max_ufbb_predicted_up),
                    overall: Speeds::new(raw.max_predicted_down, raw.max_predicted_up),
                }),
                _ => {
                    skipped += 1;
                    // Not the row, nor the error's text: they can quote an address.
                    tracing::warn!(index, "skipped an Ofcom row that could not be read");
                }
            }
        }
        if rows.is_empty() && skipped > 0 {
            return Err(UpstreamError::decode(format!(
                "none of the {skipped} Ofcom rows could be read"
            )));
        }
        Ok(Coverage { rows, skipped })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<Coverage, UpstreamError> {
        serde_json::from_str::<RawCoverage>(json)
            .unwrap()
            .into_coverage()
    }

    #[test]
    fn a_row_keeps_speeds_and_reads_minus_one_as_no_prediction() {
        let coverage = parse(
            r#"{"PostCode":"ZZ11ZZ","Count":1,"Availability":[{"UPRN":999000000001,
            "AddressShortDescription":"1, MADE UP ROAD","PostCode":"ZZ11ZZ",
            "MaxBbPredictedDown":19,"MaxBbPredictedUp":1,
            "MaxSfbbPredictedDown":-1,"MaxSfbbPredictedUp":-1,
            "MaxUfbbPredictedDown":1800,"MaxUfbbPredictedUp":220,
            "MaxPredictedDown":1800,"MaxPredictedUp":220}]}"#,
        )
        .unwrap();
        let row = coverage.rows[0];
        assert_eq!(row.uprn, 999_000_000_001);
        assert_eq!(
            row.basic,
            Speeds {
                down: Some(19),
                up: Some(1)
            }
        );
        assert_eq!(row.superfast, Speeds::default());
        assert_eq!(row.best_down(), Some(1800));
        assert_eq!(row.best_up(), Some(220));
        assert_eq!(row.tier(), Tier::Ultrafast);
        // The address is not kept, even in what the cache serialises.
        assert!(
            !serde_json::to_string(&coverage)
                .unwrap()
                .contains("MADE UP")
        );
    }

    #[test]
    fn the_best_of_every_field_counts() {
        // Only the summary field says superfast: do not read the row as basic.
        let coverage =
            parse(r#"{"Availability":[{"UPRN":1,"MaxBbPredictedDown":10,"MaxPredictedDown":80}]}"#)
                .unwrap();
        assert_eq!(coverage.rows[0].tier(), Tier::Superfast);
    }

    #[test]
    fn missing_or_negative_speeds_are_no_prediction_not_basic() {
        let coverage = parse(
            r#"{"Availability":[{"UPRN":1,"MaxBbPredictedDown":-1,"MaxSfbbPredictedDown":-1},
            {"UPRN":2}]}"#,
        )
        .unwrap();
        for row in &coverage.rows {
            assert_eq!(row.best_down(), None);
            assert_eq!(row.tier(), Tier::NoPrediction);
        }
    }

    #[test]
    fn tiers_follow_ofcoms_thresholds() {
        assert_eq!(Tier::of(None), Tier::NoPrediction);
        assert_eq!(Tier::of(Some(1)), Tier::Basic);
        assert_eq!(Tier::of(Some(29)), Tier::Basic);
        assert_eq!(Tier::of(Some(30)), Tier::Superfast);
        assert_eq!(Tier::of(Some(299)), Tier::Superfast);
        assert_eq!(Tier::of(Some(300)), Tier::Ultrafast);
        assert!(Tier::Ultrafast > Tier::Superfast && Tier::Superfast > Tier::Basic);
        assert!(Tier::Basic > Tier::NoPrediction);
    }

    #[test]
    fn unreadable_rows_are_skipped_and_counted() {
        let coverage = parse(
            r#"{"Count":3,"Availability":[{"UPRN":1,"MaxPredictedDown":50},
            {"UPRN":"x"},{"UPRN":0}]}"#,
        )
        .unwrap();
        assert_eq!(coverage.rows.len(), 1);
        assert_eq!(coverage.skipped, 2);
    }

    #[test]
    fn nothing_readable_is_an_error_not_an_empty_postcode() {
        assert!(parse(r#"{"Availability":[{"UPRN":"x"}]}"#).is_err());
        // Whereas an empty list is just empty.
        assert!(
            parse(r#"{"Count":0,"Availability":[]}"#)
                .unwrap()
                .rows
                .is_empty()
        );
    }

    #[test]
    fn a_count_that_disagrees_with_the_rows_is_an_error() {
        assert!(parse(r#"{"Count":2,"Availability":[{"UPRN":1}]}"#).is_err());
    }
}
