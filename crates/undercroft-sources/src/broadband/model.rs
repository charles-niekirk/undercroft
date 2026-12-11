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

/// A JSON number, or a string holding one, as a float. Ofcom documents integers,
/// but a row must not be lost because a field arrives as `0.5` or `"80"`.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// One speed field of a row, in Mbit/s. Absent, `null`, `-1` and anything not
/// above zero are "no prediction" (`Ok(None)`); a positive speed is floored
/// to whole Mbit/s, so that a boundary is never crossed by rounding up (29.9
/// is not Superfast), but never below 1, so that a slow prediction is not
/// read as none. `Err` if the field holds something that is not a number.
fn speed(row: &Value, name: &str) -> Result<Option<u32>, ()> {
    let Some(value) = row.get(name).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let v = number(value).ok_or(())?;
    if v.is_nan() || v <= 0.0 {
        return Ok(None);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(Some((v.floor().min(f64::from(u32::MAX)) as u32).max(1)))
}

/// A row's UPRN: a positive integer, as a JSON number or a numeric string.
fn uprn(row: &Value) -> Option<u64> {
    match row.get("UPRN")? {
        Value::Number(n) => n.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|u| *u > 0)
}

fn read_row(value: &Value) -> Option<Row> {
    let tier = |down: &str, up: &str| -> Result<Speeds, ()> {
        Ok(Speeds {
            down: speed(value, down)?,
            up: speed(value, up)?,
        })
    };
    Some(Row {
        uprn: uprn(value)?,
        basic: tier("MaxBbPredictedDown", "MaxBbPredictedUp").ok()?,
        superfast: tier("MaxSfbbPredictedDown", "MaxSfbbPredictedUp").ok()?,
        ultrafast: tier("MaxUfbbPredictedDown", "MaxUfbbPredictedUp").ok()?,
        overall: tier("MaxPredictedDown", "MaxPredictedUp").ok()?,
    })
}

/// The predicted speeds of one service tier, in Mbit/s. `None` is "no
/// prediction", which Ofcom writes as `-1`; it is not "slow".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speeds {
    pub down: Option<u32>,
    pub up: Option<u32>,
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
    /// Set when Ofcom counted more rows than it sent (a capped or paged
    /// listing, which has not been seen): the rows received, and how many it
    /// counted. A summary of them is not the whole postcode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted: Option<u64>,
}

impl RawCoverage {
    /// The rows, or an error if Ofcom's own count is lower than the rows it
    /// sent, if no row at all can be read, or if it counted rows but sent
    /// none. A count higher than the rows sent is kept as
    /// [`Coverage::counted`]: those rows are real, and the summary says that
    /// it is not complete.
    pub(super) fn into_coverage(self) -> Result<Coverage, UpstreamError> {
        let listed = self.availability.len();
        let mut counted = None;
        if let Some(count) = self.count {
            match count.cmp(&(listed as u64)) {
                std::cmp::Ordering::Less => {
                    return Err(UpstreamError::decode(format!(
                        "Ofcom counted {count} rows but listed {listed}"
                    )));
                }
                std::cmp::Ordering::Greater if listed == 0 => {
                    return Err(UpstreamError::decode(format!(
                        "Ofcom counted {count} rows but listed none"
                    )));
                }
                std::cmp::Ordering::Greater => counted = Some(count),
                std::cmp::Ordering::Equal => {}
            }
        }
        let mut rows = Vec::with_capacity(listed);
        let mut skipped = 0_u32;
        for (index, value) in self.availability.iter().enumerate() {
            if let Some(row) = read_row(value) {
                rows.push(row);
            } else {
                skipped += 1;
                // Not the row: it can quote an address.
                tracing::warn!(index, "skipped an Ofcom row that could not be read");
            }
        }
        if rows.is_empty() && skipped > 0 {
            return Err(UpstreamError::decode(format!(
                "none of the {skipped} Ofcom rows could be read"
            )));
        }
        Ok(Coverage {
            rows,
            skipped,
            counted,
        })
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
        assert_eq!(parse(r#"{"Count":0,"Availability":[]}"#).unwrap().rows, []);
    }

    #[test]
    fn a_count_below_the_rows_is_an_error_and_above_them_is_a_truncated_listing() {
        assert!(parse(r#"{"Count":1,"Availability":[{"UPRN":1},{"UPRN":2}]}"#).is_err());
        // Counted but none sent: nothing to summarise.
        assert!(parse(r#"{"Count":3,"Availability":[]}"#).is_err());
        let coverage = parse(r#"{"Count":5,"Availability":[{"UPRN":1},{"UPRN":2}]}"#).unwrap();
        assert_eq!(coverage.rows.len(), 2);
        assert_eq!(coverage.counted, Some(5));
        let whole = parse(r#"{"Count":2,"Availability":[{"UPRN":1},{"UPRN":2}]}"#).unwrap();
        assert_eq!(whole.counted, None);
    }

    #[test]
    fn a_fractional_string_or_odd_number_is_still_a_row() {
        // A 0.5 Mbit/s row next to a fast one must not vanish.
        let coverage = parse(
            r#"{"Count":4,"Availability":[
            {"UPRN":1,"MaxBbPredictedDown":0.5,"MaxPredictedDown":0.5},
            {"UPRN":"2","MaxBbPredictedDown":"29.9","MaxPredictedDown":"29.9"},
            {"UPRN":3,"MaxSfbbPredictedDown":"80","MaxPredictedDown":80.0},
            {"UPRN":4,"MaxPredictedDown":1800.7,"MaxBbPredictedDown":null}]}"#,
        )
        .unwrap();
        assert_eq!(coverage.skipped, 0);
        let downs: Vec<_> = coverage.rows.iter().map(Row::best_down).collect();
        // Floored, never below 1 and never over a boundary.
        assert_eq!(downs, [Some(1), Some(29), Some(80), Some(1800)]);
        let tiers: Vec<_> = coverage.rows.iter().map(Row::tier).collect();
        assert_eq!(
            tiers,
            [Tier::Basic, Tier::Basic, Tier::Superfast, Tier::Ultrafast]
        );
        assert_eq!(coverage.rows[1].uprn, 2);
    }

    #[test]
    fn a_field_that_is_not_a_number_skips_the_row_and_counts_it() {
        let coverage = parse(
            r#"{"Availability":[{"UPRN":1,"MaxPredictedDown":1800},
            {"UPRN":2,"MaxPredictedDown":"fast"},
            {"UPRN":"x","MaxPredictedDown":10}]}"#,
        )
        .unwrap();
        assert_eq!(coverage.rows.len(), 1);
        assert_eq!(coverage.skipped, 2);
    }
}
