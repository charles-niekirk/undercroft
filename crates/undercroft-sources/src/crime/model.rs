//! The payloads: the months data.police.uk has, the raw crimes of one month,
//! and the compact tally that is cached in place of those crimes.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::{Date, Month};

pub use super::archive::LsoaBaseline;

/// A calendar month, as data.police.uk names them: `2026-09`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct YearMonth {
    year: i32,
    month: Month,
}

/// A month that is not `YYYY-MM`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a YYYY-MM month: {0:?}")]
pub struct ParseMonthError(String);

impl YearMonth {
    pub fn new(year: i32, month: Month) -> Self {
        Self { year, month }
    }

    /// The month before this one.
    #[must_use]
    pub fn previous(self) -> Self {
        match self.month {
            Month::January => Self::new(self.year - 1, Month::December),
            month => Self::new(self.year, month.previous()),
        }
    }

    /// The month after this one.
    #[must_use]
    pub fn next(self) -> Self {
        match self.month {
            Month::December => Self::new(self.year + 1, Month::January),
            month => Self::new(self.year, month.next()),
        }
    }

    /// The month `date` is in.
    pub fn of(date: Date) -> Self {
        Self::new(date.year(), date.month())
    }

    /// Its first day, the way a card gives a month as its data date.
    pub fn first_day(self) -> Date {
        Date::from_calendar_date(self.year, self.month, 1)
            .expect("the first day of a month in a four-digit year is a date")
    }

    /// The month's short name and year, e.g. `Sep 2026`.
    pub fn label(self) -> String {
        let name = self.month.to_string();
        format!("{} {}", &name[..3], self.year)
    }
}

impl fmt::Display for YearMonth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, u8::from(self.month))
    }
}

impl FromStr for YearMonth {
    type Err = ParseMonthError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || ParseMonthError(s.to_owned());
        let (year, month) = s.split_once('-').ok_or_else(bad)?;
        // Exactly `YYYY-MM`: no signs, no padding variants.
        if year.len() != 4
            || month.len() != 2
            || !s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        {
            return Err(bad());
        }
        let year: i32 = year.parse().map_err(|_| bad())?;
        let month: u8 = month.parse().map_err(|_| bad())?;
        Ok(Self::new(year, Month::try_from(month).map_err(|_| bad())?))
    }
}

impl Serialize for YearMonth {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for YearMonth {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// One entry of `crimes-street-dates`. The forces' lists beside the date are
/// about stop and search, so they are ignored.
#[derive(Debug, Deserialize)]
pub(super) struct DateEntry {
    pub date: YearMonth,
}

/// One crime of `crimes-street/all-crime`. Only what is counted is read; any
/// other field is ignored. A crime without a category or month is not
/// something to guess at, so those are required.
#[derive(Debug, Deserialize)]
pub(super) struct Crime {
    pub category: String,
    pub month: YearMonth,
    #[serde(default)]
    pub outcome_status: Option<OutcomeStatus>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OutcomeStatus {
    pub category: String,
}

/// data.police.uk answers a query for more than this many crimes with a 503
/// and an empty body (documented for polygons; seen there). A response this
/// large is refused too, in case a cap ever truncates silently instead.
pub(super) const CRIME_LIMIT: usize = 10_000;

/// A month's crimes, counted by category and outcome. This, not the crimes, is
/// what is cached: a busy cell has thousands of crimes a month.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthTally {
    pub month: YearMonth,
    /// Sorted by category, then outcome, so equal data serialises equally.
    pub tallies: Vec<Tally>,
}

/// How many crimes of one category had one outcome (`None`: no outcome
/// recorded, e.g. anti-social behaviour, which never has one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    pub category: String,
    #[serde(default)]
    pub outcome: Option<String>,
    pub count: u32,
}

/// Why a month's crimes could not be counted.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(super) enum TallyError {
    /// The response held a crime from another month: the answer is not the one
    /// asked for, so it must not be added to the trend.
    #[error("asked for {asked} but the response has a crime from {found}")]
    WrongMonth { asked: YearMonth, found: YearMonth },
    /// At the limit the response may have been cut short.
    #[error("{count} crimes is the upstream's limit, so the month may be incomplete")]
    AtLimit { count: usize },
}

impl MonthTally {
    pub(super) fn count(month: YearMonth, crimes: &[Crime]) -> Result<Self, TallyError> {
        if crimes.len() >= CRIME_LIMIT {
            return Err(TallyError::AtLimit {
                count: crimes.len(),
            });
        }
        let mut counts: BTreeMap<(&str, Option<&str>), u32> = BTreeMap::new();
        for crime in crimes {
            if crime.month != month {
                return Err(TallyError::WrongMonth {
                    asked: month,
                    found: crime.month,
                });
            }
            let outcome = crime.outcome_status.as_ref().map(|o| o.category.as_str());
            *counts.entry((&crime.category, outcome)).or_default() += 1;
        }
        Ok(Self {
            month,
            tallies: counts
                .into_iter()
                .map(|((category, outcome), count)| Tally {
                    category: category.to_owned(),
                    outcome: outcome.map(str::to_owned),
                    count,
                })
                .collect(),
        })
    }

    pub fn total(&self) -> u32 {
        self.tallies.iter().map(|t| t.count).sum()
    }
}

/// The months a report covers and what each held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crimes {
    /// The window's last month: the most recent month data.police.uk has, or
    /// the archive's newest when a newer one could not be counted.
    pub latest: YearMonth,
    /// Oldest first. Every month here was fetched and counted, and always
    /// includes `latest`. A month that was not is in one of the lists below,
    /// never counted as zero.
    pub months: Vec<MonthTally>,
    /// Months inside the window that the upstream does not have. Oldest first.
    pub unpublished: Vec<YearMonth>,
    /// Months the upstream has but that could not be fetched before the
    /// deadline, or that our own rate limit held back. Oldest first. They stay
    /// out of the total, and the card says so.
    pub missing: Vec<YearMonth>,
    /// Where the months came from, and what the archive adds.
    pub archive: Option<ArchiveView>,
}

/// What the bulk archive adds to a report that reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveView {
    /// Months up to and including this one came from the archive; any after
    /// it, from the API.
    pub through: YearMonth,
    /// Months data.police.uk has after the archive's that could not be
    /// counted (or were not listed), so the window ends at `through`
    /// instead. Oldest first.
    pub not_counted: Vec<YearMonth>,
    /// The API could not be asked which months it has, so any newer than the
    /// archive's are not counted.
    pub newer_unknown: bool,
    /// Months in the window when a force policing the circle published well
    /// under its usual number of crimes. Oldest first.
    pub gaps: Vec<YearMonth>,
    /// The property's LSOA as the archive ranks it, if it has one there.
    pub baseline: Option<LsoaBaseline>,
    /// The property's LSOA is in England or Wales, but the archive has no
    /// usable crime for it in its latest 12 months: no crime at all (Greater
    /// Manchester Police publishes none), or a gap in every month. Its crime
    /// is missing from the data, so no count is shown as if it were whole.
    pub uncovered: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crime(category: &str, month: &str, outcome: Option<&str>) -> Crime {
        Crime {
            category: category.into(),
            month: month.parse().unwrap(),
            outcome_status: outcome.map(|c| OutcomeStatus { category: c.into() }),
        }
    }

    #[test]
    fn months_parse_print_and_step_back() {
        let month: YearMonth = "2026-01".parse().unwrap();
        assert_eq!(month.to_string(), "2026-01");
        assert_eq!(month.previous().to_string(), "2025-12");
        assert_eq!(month.previous().previous().to_string(), "2025-11");
        assert_eq!(month.first_day().to_string(), "2026-01-01");
        assert_eq!(month.label(), "Jan 2026");
        assert!(month > month.previous());
        for bad in [
            "2026-13", "2026-00", "2026-9", "26-09", "2026/09", "+026-09", "",
        ] {
            assert!(bad.parse::<YearMonth>().is_err(), "{bad}");
        }
    }

    #[test]
    fn months_round_trip_through_json() {
        let json = serde_json::to_string(&"2025-10".parse::<YearMonth>().unwrap()).unwrap();
        assert_eq!(json, r#""2025-10""#);
        assert!(serde_json::from_str::<YearMonth>(r#""2025-10-01""#).is_err());
    }

    #[test]
    fn crimes_are_counted_by_category_and_outcome() {
        let month = "2026-09".parse().unwrap();
        let crimes = [
            crime("burglary", "2026-09", Some("Under investigation")),
            crime("burglary", "2026-09", Some("Under investigation")),
            crime("burglary", "2026-09", None),
            crime("drugs", "2026-09", Some("Local resolution")),
        ];
        let tally = MonthTally::count(month, &crimes).unwrap();
        assert_eq!(tally.total(), 4);
        assert_eq!(tally.tallies.len(), 3);
        assert_eq!(MonthTally::count(month, &[]).unwrap().total(), 0);
    }

    #[test]
    fn a_crime_from_another_month_is_refused() {
        let month = "2026-09".parse().unwrap();
        let crimes = [
            crime("burglary", "2026-09", None),
            crime("burglary", "2026-08", None),
        ];
        assert_eq!(
            MonthTally::count(month, &crimes),
            Err(TallyError::WrongMonth {
                asked: month,
                found: "2026-08".parse().unwrap(),
            })
        );
    }

    #[test]
    fn a_month_at_the_upstream_limit_is_refused() {
        let month = "2026-09".parse().unwrap();
        let crimes: Vec<Crime> = (0..CRIME_LIMIT)
            .map(|_| crime("burglary", "2026-09", None))
            .collect();
        assert_eq!(
            MonthTally::count(month, &crimes),
            Err(TallyError::AtLimit { count: CRIME_LIMIT })
        );
        assert!(MonthTally::count(month, &crimes[1..]).is_ok());
    }

    #[test]
    fn a_crime_without_a_category_or_month_is_a_decode_error() {
        assert!(serde_json::from_str::<Crime>(r#"{"month":"2026-09"}"#).is_err());
        assert!(serde_json::from_str::<Crime>(r#"{"category":"drugs"}"#).is_err());
        let crime: Crime = serde_json::from_str(
            r#"{"category":"drugs","month":"2026-09","outcome_status":null,"new_field":1}"#,
        )
        .unwrap();
        assert!(crime.outcome_status.is_none());
    }
}
