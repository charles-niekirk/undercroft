//! From the counted months to the `crime.street` card.
//!
//! One card per report. With the police archive loaded, the property's
//! neighbourhood (its LSOA) is compared with every other in England and
//! Wales: `AMBER` in the top tenth, or when its crimes rose by more than a
//! quarter on the year before; `INFO` otherwise. Without a comparison (no
//! archive, no LSOA) the card is `INFO` and says why it is not rated.

use std::collections::BTreeMap;
use std::fmt::Write;

use geo::Point;
use serde_json::{Map, Value, json};
use undercroft_core::{
    CatchCard, Category, MatchType, OPEN_DATA_CAVEAT, Precision, Rating, SourceRef,
};
use undercroft_engine::{ReportContext, Retrieval};
use undercroft_geo::{grid::grid_key, measure::geodesic_distance_metres};

use super::model::{ArchiveView, Crimes, LsoaBaseline, MonthTally, YearMonth};
use super::{CARD_TITLE, CRIME_CARD, MONTHS, RADIUS_METRES};

/// What a count of crimes around a point is, and is not.
pub const AREA_CAVEAT: &str = "This counts crimes the police recorded within about a mile of \
     the middle of the 250 m grid square the property is in, not at the property itself, and \
     busy town centres, shops and stations raise it. Locations are rounded to the nearest \
     street, and not every crime is reported or recorded.";

/// Why the card has no severity: no archive to compare with.
pub const UNRATED_CAVEAT: &str = "Shown for context, not rated: the police archive Undercroft \
     compares neighbourhoods with is not loaded here, so it cannot say whether this count is \
     high or low.";

/// Why the card has no severity: no neighbourhood to compare.
pub const NO_BASELINE_CAVEAT: &str = "Shown for context, not rated: Undercroft has no police \
     figures for the property's neighbourhood (LSOA) to compare with others, so it cannot say \
     whether crime here is high or low. That is a gap in the data, not a sign of little crime.";

/// What it means when the property's neighbourhood has no usable police data.
pub const UNCOVERED_CAVEAT: &str = "Some police forces publish no street-level crime, or leave \
     whole months out: Greater Manchester Police publishes none at all. Where that is so, the \
     counts here are missing, not zero, and the area cannot be compared with others.";

/// How the card is rated, when it is.
pub const BASELINE_CAVEAT: &str = "Rated against other neighbourhoods: AMBER when the \
     property's neighbourhood (its LSOA, a small area of about 1,500 people) is in the top tenth \
     of England and Wales for crimes recorded in the police archive's latest 12 months, or when \
     they rose by more than a quarter on the 12 months before. Neighbourhoods are ranked only \
     where the police data is complete, and a town centre, shops or a station raise a \
     neighbourhood's count.";

/// The fewest crimes in the year before for a rise to be judged: below it a
/// handful of crimes is a large percentage.
pub const MIN_TREND_BASE: i32 = 50;

/// Outcomes that are still in progress. A crime with one of these has no
/// result yet, so it counts neither for nor against "no further action".
const IN_PROGRESS: [&str; 2] = ["Under investigation", "Awaiting court outcome"];

/// Outcomes that say nothing about how the case went: the force did not (or
/// could not) send the result. They count neither for nor against "no further
/// action", and the card reports how many there were, so that a share of the
/// known outcomes is never presented as a share of all.
const UNKNOWN: [&str; 2] = ["Status update unavailable", "Court result unavailable"];

/// Whether an outcome is one of the [`UNKNOWN`] ones, or reads like one the
/// police have added since ("… unavailable").
fn is_unknown(outcome: &str) -> bool {
    UNKNOWN.contains(&outcome) || outcome.to_ascii_lowercase().contains("unavailable")
}

/// Outcomes that end a case with no action against anyone. data.police.uk has
/// no category with this name; these are the ones that mean it.
const NO_FURTHER_ACTION: [&str; 5] = [
    "Investigation complete; no suspect identified",
    "Unable to prosecute suspect",
    "Formal action is not in the public interest",
    "Further action is not in the public interest",
    "Further investigation is not in the public interest",
];

pub fn classify(
    ctx: &ReportContext,
    crimes: &Crimes,
    retrieval: &Retrieval,
    source: &SourceRef,
) -> Vec<CatchCard> {
    let stats = Stats::of(crimes);
    let provenance = retrieval
        .provenance(source.clone(), MatchType::AreaStatistic)
        .with_data_as_of(crimes.latest.first_day());
    let view = crimes.archive.as_ref();
    let baseline = view.and_then(|view| view.baseline.as_ref());
    let judgement = baseline.map(Judgement::of);
    let rating = if judgement.is_some_and(|j| j.high || j.rising) {
        Rating::Amber
    } else {
        Rating::Info
    };

    let uncovered = view.is_some_and(|view| view.uncovered);
    let mut text = match view.filter(|view| view.uncovered) {
        // Never a count as the headline where the data is missing.
        Some(view) => uncovered_summary(ctx, view, &stats),
        None => summary(ctx, crimes, &stats),
    };
    if let (Some(baseline), Some(judgement)) = (baseline, judgement)
        && !uncovered
    {
        text.push(' ');
        text.push_str(&neighbourhood(baseline, judgement));
    }
    let mut details = details(ctx, crimes, &stats);
    if let Some(view) = view {
        details.insert("archive".to_owned(), archive_details(view));
        details.insert(
            "neighbourhood".to_owned(),
            baseline
                .zip(judgement)
                .map_or(Value::Null, |(b, j)| neighbourhood_details(b, j)),
        );
    }
    let mut card = CatchCard::rated(
        CRIME_CARD,
        Category::Neighbourhood,
        rating,
        provenance,
        CARD_TITLE,
        text,
    )
    .with_details(details)
    .with_caveat(AREA_CAVEAT);
    card = rating_caveats(card, view, baseline);

    if stats.total == 0 {
        // Nothing recorded is not nothing happening.
        card = card.with_caveat(OPEN_DATA_CAVEAT);
    }
    if let Some(view) = view {
        card = archive_caveats(card, crimes, view);
    }
    let mut quiet = Stats::empty_months(crimes);
    // A month already named as a gap is not named twice.
    quiet.retain(|month| view.is_none_or(|view| !view.gaps.contains(month)));
    if stats.total > 0 && !quiet.is_empty() {
        card = card.with_caveat(format!(
            "{} {} no crimes at all, while other months had some. That can mean the force did \
             not publish that month rather than a quiet one, so the total may be too low.",
            list(&quiet),
            if quiet.len() == 1 { "shows" } else { "show" },
        ));
    }
    if !crimes.missing.is_empty() {
        card = card.with_caveat(format!(
            "{} of {MONTHS} months could not be fetched in time ({}), so the total covers only \
             {} months and is lower than a full year's. The months that were fetched are kept: \
             ask again shortly to fill in the rest.",
            crimes.missing.len(),
            list(&crimes.missing),
            crimes.months.len(),
        ));
    }
    if !crimes.unpublished.is_empty() {
        card = card.with_caveat(format!(
            "{} {} not published by data.police.uk, so the total covers {} of the last {MONTHS} \
             months and is lower than a full year's.",
            list(&crimes.unpublished),
            if crimes.unpublished.len() == 1 {
                "is"
            } else {
                "are"
            },
            crimes.months.len(),
        ));
    }
    if ctx.precision == Precision::PostcodeCentroidOnly {
        card = card.with_caveat(
            "This uses the centre of the postcode, not the property. A property elsewhere in \
             the postcode will see a different area.",
        );
    }
    vec![card]
}

/// How the card is rated, or why it is not.
fn rating_caveats(
    card: CatchCard,
    view: Option<&ArchiveView>,
    baseline: Option<&LsoaBaseline>,
) -> CatchCard {
    match (view, baseline) {
        (None, _) => card.with_caveat(UNRATED_CAVEAT),
        (Some(_), None) => card.with_caveat(NO_BASELINE_CAVEAT),
        (Some(_), Some(baseline)) => {
            let card = card.with_caveat(BASELINE_CAVEAT);
            if baseline.recent_gaps.is_empty() && !baseline.previous_gaps.is_empty() {
                card.with_caveat(format!(
                    "The change on the year before is not judged: the police data for the \
                     neighbourhood's area has gaps in {}.",
                    list(&months_of(&baseline.previous_gaps)),
                ))
            } else {
                card
            }
        }
    }
}

/// The headline for a neighbourhood with no usable police data: what is
/// missing first, and any count only as what it is.
fn uncovered_summary(ctx: &ReportContext, view: &ArchiveView, stats: &Stats) -> String {
    let code = ctx.lsoa21.as_deref().unwrap_or("unknown");
    let mut text = format!(
        "There is no usable police data for this property's neighbourhood (LSOA {code}) in the \
         {MONTHS} months to {}: its police force published no street-level crime for it, or \
         far fewer than usual. Crime here is missing from the data, not zero.",
        view.through.label(),
    );
    if stats.total == 0 {
        text.push_str(
            " Nothing is recorded within about a mile (1.6 km) because nothing was published, \
             not because nothing happened.",
        );
    } else {
        let _ = write!(
            text,
            " The {} {} recorded within about a mile (1.6 km) come only from areas whose data \
             was published, so {} not the area's full count.",
            stats.total,
            if stats.total == 1 { "crime" } else { "crimes" },
            if stats.total == 1 {
                "it is"
            } else {
                "they are"
            },
        );
    }
    text
}

/// What the archive's caveats say about the window.
fn archive_caveats(mut card: CatchCard, crimes: &Crimes, view: &ArchiveView) -> CatchCard {
    if view.uncovered {
        card = card.with_caveat(UNCOVERED_CAVEAT);
    }
    // Months newer than the archive came from the API, one cell at a time:
    // nothing says whether a force was late with them.
    let newer: Vec<YearMonth> = crimes
        .months
        .iter()
        .map(|month| month.month)
        .filter(|month| *month > view.through)
        .collect();
    if !newer.is_empty() {
        card = card.with_caveat(format!(
            "{} {} from data.police.uk's API, newer than its bulk archive: {} not checked for \
             police forces that published late or not at all, so the total may be too low. The \
             neighbourhood is compared over the archive's {MONTHS} months to {}.",
            list(&newer),
            if newer.len() == 1 { "comes" } else { "come" },
            if newer.len() == 1 {
                "it is"
            } else {
                "they are"
            },
            view.through.label(),
        ));
    }
    if !view.gaps.is_empty() {
        card = card.with_caveat(format!(
            "In {} the police published well under their usual number of crimes for part of \
             this area, or none, so the total for the area is too low.",
            list(&view.gaps),
        ));
    }
    if !view.not_counted.is_empty() {
        card = card.with_caveat(format!(
            "data.police.uk also has {}, but {} could not be counted in time, so this covers the \
             {MONTHS} months to {} from its bulk archive.",
            list(&view.not_counted),
            if view.not_counted.len() == 1 {
                "it"
            } else {
                "they"
            },
            view.through.label(),
        ));
    }
    if view.newer_unknown {
        card = card.with_caveat(format!(
            "data.police.uk could not be asked for months newer than its bulk archive's ({}), so \
             any it has are not counted.",
            view.through.label(),
        ));
    }
    card
}

/// How a neighbourhood compares.
#[derive(Debug, Clone, Copy)]
struct Judgement {
    /// In the national top tenth. A count with gaps is a lower bound, so it
    /// can be high but never low.
    high: bool,
    /// Up by more than a quarter, both years complete, on a base of at least
    /// [`MIN_TREND_BASE`].
    rising: bool,
    /// The change on the year before, in whole per cent, when it is judged:
    /// both years complete, on a base of at least [`MIN_TREND_BASE`].
    change_percent: Option<i64>,
}

impl Judgement {
    fn of(baseline: &LsoaBaseline) -> Self {
        let judged = baseline.recent_gaps.is_empty()
            && baseline.previous_gaps.is_empty()
            && baseline.previous >= MIN_TREND_BASE;
        let (recent, previous) = (i64::from(baseline.recent), i64::from(baseline.previous));
        Self {
            high: baseline
                .top_decile_from
                .is_some_and(|from| baseline.recent >= from),
            rising: judged && recent * 4 > previous * 5,
            change_percent: judged
                .then(|| ((recent - previous) * 200 + previous).div_euclid(2 * previous)),
        }
    }
}

/// The summary's sentence about the neighbourhood.
fn neighbourhood(baseline: &LsoaBaseline, judgement: Judgement) -> String {
    let to = YearMonth::of(baseline.recent_to).label();
    let code = &baseline.lsoa21;
    let recent = baseline.recent;
    let Some(percentile) = baseline.percentile else {
        let gaps = baseline.recent_gaps.len();
        return if judgement.high {
            format!(
                "Its neighbourhood (LSOA {code}) had at least {recent} crimes in the {MONTHS} \
                 months to {to}, already in the top tenth of England and Wales, although the \
                 police published well under their usual number for its area in {gaps} of those \
                 months."
            )
        } else {
            format!(
                "Its neighbourhood (LSOA {code}) had at least {recent} crimes in the {MONTHS} \
                 months to {to}, but the police published well under their usual number for its \
                 area in {gaps} of those months, so it is not ranked against other \
                 neighbourhoods."
            )
        };
    };
    let mut text = format!(
        "Its neighbourhood (LSOA {code}) had {recent} crimes in the {MONTHS} months to {to}, more \
         than in {percentile}% of neighbourhoods in England and Wales."
    );
    match judgement.change_percent {
        Some(0) => text.push_str(" That is the same as the year before."),
        Some(change) => {
            let _ = write!(
                text,
                " That is {} {}% on the year before ({}).",
                if change > 0 { "up" } else { "down" },
                change.abs(),
                baseline.previous,
            );
        }
        None => {}
    }
    text
}

fn neighbourhood_details(baseline: &LsoaBaseline, judgement: Judgement) -> Value {
    let mut reasons = Vec::new();
    if judgement.high {
        reasons.push("top_decile");
    }
    if judgement.rising {
        reasons.push("rising");
    }
    json!({
        "lsoa21": baseline.lsoa21,
        "force": baseline.force,
        "district": baseline.district,
        "period": {
            "from": YearMonth::of(baseline.recent_from),
            "to": YearMonth::of(baseline.recent_to),
        },
        "recent": baseline.recent,
        "previous": baseline.previous,
        "change_percent": judgement.change_percent,
        "percentile": baseline.percentile,
        "compared": baseline.compared,
        "top_decile_from": baseline.top_decile_from,
        "recent_gaps": months_of(&baseline.recent_gaps),
        "previous_gaps": months_of(&baseline.previous_gaps),
        "amber_because": reasons,
    })
}

fn archive_details(view: &ArchiveView) -> Value {
    json!({
        "through": view.through,
        "months_not_counted": view.not_counted,
        "newer_unknown": view.newer_unknown,
        "months_with_gaps": view.gaps,
        "neighbourhood_uncovered": view.uncovered,
    })
}

fn months_of(dates: &[time::Date]) -> Vec<YearMonth> {
    dates.iter().copied().map(YearMonth::of).collect()
}

/// Everything counted from the months.
struct Stats {
    total: u32,
    /// Busiest first; ties in category order.
    by_category: Vec<(String, u32)>,
    with_outcome: u32,
    /// Outcomes that say nothing: see [`UNKNOWN`].
    unknown: u32,
    /// Outcomes that are a result (not in progress, not unknown).
    concluded: u32,
    no_further_action: u32,
}

impl Stats {
    fn of(crimes: &Crimes) -> Self {
        let mut by_category: BTreeMap<&str, u32> = BTreeMap::new();
        let (mut total, mut with_outcome, mut unknown, mut concluded, mut no_further_action) =
            (0, 0, 0, 0, 0);
        for tally in crimes.months.iter().flat_map(|m| &m.tallies) {
            total += tally.count;
            *by_category.entry(&tally.category).or_default() += tally.count;
            let Some(outcome) = tally.outcome.as_deref() else {
                continue;
            };
            with_outcome += tally.count;
            if IN_PROGRESS.contains(&outcome) {
                continue;
            }
            if is_unknown(outcome) {
                unknown += tally.count;
                continue;
            }
            concluded += tally.count;
            if NO_FURTHER_ACTION.contains(&outcome) {
                no_further_action += tally.count;
            }
        }
        let mut by_category: Vec<(String, u32)> = by_category
            .into_iter()
            .map(|(category, count)| (category.to_owned(), count))
            .collect();
        by_category.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
        Self {
            total,
            by_category,
            with_outcome,
            unknown,
            concluded,
            no_further_action,
        }
    }

    /// The share of cases with a known result that ended with no further
    /// action. Cases still in progress and cases whose outcome is not known
    /// are in neither number.
    fn no_further_action_share(&self) -> Option<f64> {
        (self.concluded > 0).then(|| f64::from(self.no_further_action) / f64::from(self.concluded))
    }

    /// Months with no crimes at all.
    fn empty_months(crimes: &Crimes) -> Vec<YearMonth> {
        crimes
            .months
            .iter()
            .filter(|m| m.total() == 0)
            .map(|m| m.month)
            .collect()
    }
}

fn summary(ctx: &ReportContext, crimes: &Crimes, stats: &Stats) -> String {
    let place = match ctx.precision {
        Precision::BuildingUprn => "this property".to_owned(),
        Precision::PostcodeCentroidOnly => {
            format!("the centre of {}", ctx.query.postcode.as_str())
        }
    };
    let months = crimes.months.len();
    let complete = months == MONTHS;
    let period = if complete {
        format!("the {MONTHS} months to {}", crimes.latest.label())
    } else {
        // Never reads as a year: it says how many months it is.
        format!(
            "{months} of the {MONTHS} months to {}",
            crimes.latest.label()
        )
    };
    let noun = if stats.total == 1 { "crime" } else { "crimes" };
    let mut text = format!(
        "{} {noun} recorded by the police in the area around {place} (within about a mile, \
         1.6 km, of the middle of its 250 m grid square) in {period}.",
        stats.total
    );
    if !complete {
        text.push_str(" This is less than a full year's total.");
    }
    if let Some((category, count)) = stats.by_category.first() {
        let _ = write!(
            text,
            " Most common: {} ({count}).",
            label(category).to_lowercase()
        );
    }
    text
}

fn details(ctx: &ReportContext, crimes: &Crimes, stats: &Stats) -> Map<String, Value> {
    let by_month: Vec<Value> = crimes
        .months
        .iter()
        .map(|m: &MonthTally| json!({ "month": m.month, "count": m.total() }))
        .collect();
    let by_category: Vec<Value> = stats
        .by_category
        .iter()
        .map(|(category, count)| json!({ "category": category, "label": label(category), "count": count }))
        .collect();
    let first = crimes.months.first().map_or(crimes.latest, |m| m.month);
    let Value::Object(mut details) = json!({
        "total": stats.total,
        "period": {
            "from": first,
            "to": crimes.latest,
            "months_covered": crimes.months.len(),
            "months_expected": MONTHS,
            "months_unpublished": crimes.unpublished,
            "months_missing": crimes.missing,
        },
        "by_category": by_category,
        "by_month": by_month,
        "outcomes": {
            "recorded": stats.with_outcome,
            "concluded": stats.concluded,
            "unknown": stats.unknown,
            "no_further_action": stats.no_further_action,
            "no_further_action_share": stats.no_further_action_share(),
        },
    }) else {
        unreachable!("json! of an object is an object")
    };
    details.insert("area".to_owned(), area(ctx));
    details
}

/// The area the count is for, said exactly: a circle of the API's radius
/// around the centre of the property's 250 m grid cell.
fn area(ctx: &ReportContext) -> Value {
    let point = Point::new(
        ctx.coordinates.wgs84.longitude,
        ctx.coordinates.wgs84.latitude,
    );
    let Ok(cell) = grid_key(point) else {
        return json!({ "radius_metres": RADIUS_METRES });
    };
    let centre = cell.centre();
    json!({
        "radius_metres": RADIUS_METRES,
        "grid_cell": cell.to_string(),
        "centre": { "latitude": centre.y(), "longitude": centre.x() },
        "centre_offset_metres": geodesic_distance_metres(point, centre).round(),
    })
}

/// "Oct 2025", "Oct 2025 and Nov 2025", "Oct 2025, Nov 2025 and Dec 2025".
fn list(months: &[YearMonth]) -> String {
    let labels: Vec<String> = months.iter().map(|m| m.label()).collect();
    match labels.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// A category's name in the words of data.police.uk's own site. A category it
/// has added since is shown by its slug.
fn label(category: &str) -> String {
    match category {
        "anti-social-behaviour" => "Anti-social behaviour",
        "bicycle-theft" => "Bicycle theft",
        "burglary" => "Burglary",
        "criminal-damage-arson" => "Criminal damage and arson",
        "drugs" => "Drugs",
        "other-theft" => "Other theft",
        "possession-of-weapons" => "Possession of weapons",
        "public-order" => "Public order",
        "robbery" => "Robbery",
        "shoplifting" => "Shoplifting",
        "theft-from-the-person" => "Theft from the person",
        "vehicle-crime" => "Vehicle crime",
        "violent-crime" => "Violence and sexual offences",
        "other-crime" => "Other crime",
        other => other,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        Coordinates, Country, Freshness, ReportQuery, Severity, SourceId, Wgs84,
    };

    use super::super::model::Tally;
    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "BA1 1LN".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.3811,
                    longitude: -2.359,
                },
                bng: None,
            },
            Country::England,
        )
    }

    fn source() -> SourceRef {
        super::super::source_ref()
    }

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-08 10:00 UTC),
            freshness: Freshness::Live,
            data_as_of: None,
        }
    }

    fn tally(category: &str, outcome: Option<&str>, count: u32) -> Tally {
        Tally {
            category: category.into(),
            outcome: outcome.map(Into::into),
            count,
        }
    }

    /// Twelve months to Sep 2026, each with `per_month` burglaries.
    fn year(per_month: u32) -> Crimes {
        let mut months = Vec::new();
        let mut current: YearMonth = "2026-09".parse().unwrap();
        for _ in 0..MONTHS {
            let tallies = if per_month == 0 {
                Vec::new()
            } else {
                vec![tally("burglary", None, per_month)]
            };
            months.push(MonthTally {
                month: current,
                tallies,
            });
            current = current.previous();
        }
        months.reverse();
        Crimes {
            latest: "2026-09".parse().unwrap(),
            months,
            unpublished: Vec::new(),
            missing: Vec::new(),
            archive: None,
        }
    }

    fn card(ctx: &ReportContext, crimes: &Crimes) -> CatchCard {
        let mut cards = classify(ctx, crimes, &retrieval(), &source());
        assert_eq!(cards.len(), 1);
        cards.remove(0)
    }

    #[test]
    fn a_year_of_crimes_is_info_with_totals_and_trend() {
        let card = card(&ctx(Precision::BuildingUprn), &year(10));
        assert_eq!(card.id().as_str(), "crime.street");
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(
            card.summary(),
            "120 crimes recorded by the police in the area around this property (within about a \
             mile, 1.6 km, of the middle of its 250 m grid square) in the 12 months to Sep \
             2026. Most common: burglary (120)."
        );
        let details = card.details().unwrap();
        assert_eq!(details["total"], 120);
        assert_eq!(details["period"]["from"], "2025-10");
        assert_eq!(details["period"]["to"], "2026-09");
        assert_eq!(details["period"]["months_covered"], 12);
        let trend = details["by_month"].as_array().unwrap();
        assert_eq!(trend.len(), 12);
        assert_eq!(trend[0], json!({ "month": "2025-10", "count": 10 }));
        assert_eq!(trend[11], json!({ "month": "2026-09", "count": 10 }));
        assert_eq!(
            details["by_category"][0],
            json!({ "category": "burglary", "label": "Burglary", "count": 120 })
        );
        assert!(!card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
    }

    #[test]
    fn provenance_is_an_area_statistic_dated_to_the_latest_month() {
        let card = card(&ctx(Precision::BuildingUprn), &year(1));
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::AreaStatistic);
        assert_eq!(provenance.source.id, SourceId::PoliceUk);
        assert_eq!(provenance.data_as_of.unwrap().to_string(), "2026-09-01");
        assert_eq!(provenance.distance_metres, None);
        let area = &card.details().unwrap()["area"];
        assert_eq!(area["radius_metres"], 1609);
        assert!(area["grid_cell"].as_str().unwrap().starts_with("g250v1:"));
        // Within half a cell diagonal of the cell's centre.
        assert!(area["centre_offset_metres"].as_f64().unwrap() < 180.0);
    }

    #[test]
    fn zero_crimes_is_info_with_the_open_data_caveat() {
        let card = card(&ctx(Precision::BuildingUprn), &year(0));
        assert_eq!(card.severity(), Severity::Info);
        assert!(card.summary().starts_with("0 crimes recorded"));
        assert!(card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));
        // All twelve months empty is one finding, not twelve suspicious gaps.
        assert!(!card.caveats().iter().any(|c| c.contains("did not publish")));
    }

    #[test]
    fn an_empty_month_among_busy_ones_is_flagged_as_possibly_unpublished() {
        let mut crimes = year(10);
        crimes.months[3].tallies.clear();
        crimes.months[4].tallies.clear();
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        let caveat = card
            .caveats()
            .iter()
            .find(|c| c.contains("did not publish"))
            .expect("a caveat about the empty months");
        assert!(
            caveat.starts_with("Jan 2026 and Feb 2026 show no crimes"),
            "{caveat}"
        );
        assert!(caveat.contains("may be too low"));
    }

    #[test]
    fn unpublished_months_are_named_and_the_period_is_not_called_a_year() {
        let mut crimes = year(10);
        let absent = crimes.months.remove(0);
        crimes.unpublished.push(absent.month);
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(
            card.summary()
                .contains("in 11 of the 12 months to Sep 2026."),
            "{}",
            card.summary()
        );
        assert!(card.summary().contains("less than a full year's total"));
        assert_eq!(card.details().unwrap()["period"]["months_covered"], 11);
        assert_eq!(
            card.details().unwrap()["period"]["months_unpublished"],
            json!(["2025-10"])
        );
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.starts_with("Oct 2025 is not published")
                    && c.contains("11 of the last 12"))
        );
    }

    #[test]
    fn months_that_could_not_be_fetched_in_time_are_named_and_not_a_year() {
        let mut crimes = year(10);
        let late: Vec<YearMonth> = crimes.months.drain(..5).map(|m| m.month).collect();
        crimes.missing = late;
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(
            card.summary()
                .contains("in 7 of the 12 months to Sep 2026."),
            "{}",
            card.summary()
        );
        assert!(card.summary().contains("less than a full year's total"));
        assert!(!card.summary().contains("in the 12 months"));
        let details = card.details().unwrap();
        assert_eq!(details["total"], 70);
        assert_eq!(details["period"]["months_covered"], 7);
        assert_eq!(
            details["period"]["months_missing"],
            json!(["2025-10", "2025-11", "2025-12", "2026-01", "2026-02"])
        );
        let caveat = card
            .caveats()
            .iter()
            .find(|c| c.contains("could not be fetched in time"))
            .expect("a caveat about the missing months");
        assert!(
            caveat.starts_with("5 of 12 months could not be fetched in time")
                && caveat.contains("covers only 7 months"),
            "{caveat}"
        );
    }

    #[test]
    fn a_postcode_centroid_says_so() {
        let card = card(&ctx(Precision::PostcodeCentroidOnly), &year(10));
        assert!(card.summary().contains("around the centre of BA1 1LN"));
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("centre of the postcode"))
        );
    }

    #[test]
    fn a_single_crime_reads_as_one() {
        let mut crimes = year(0);
        crimes.months[11].tallies = vec![tally("drugs", None, 1)];
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(
            card.summary().starts_with("1 crime recorded"),
            "{}",
            card.summary()
        );
        assert!(card.summary().ends_with("Most common: drugs (1)."));
    }

    #[test]
    fn categories_are_listed_busiest_first_with_police_wording() {
        let mut crimes = year(0);
        crimes.months[11].tallies = vec![
            tally("shoplifting", None, 5),
            tally("violent-crime", Some("Under investigation"), 3),
            tally("violent-crime", None, 4),
            tally("new-category", None, 1),
        ];
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        let labels: Vec<&str> = card.details().unwrap()["by_category"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            [
                "Violence and sexual offences",
                "Shoplifting",
                "new-category"
            ]
        );
    }

    #[test]
    fn no_further_action_is_a_share_of_cases_with_a_known_result_only() {
        let mut crimes = year(0);
        crimes.months[11].tallies = vec![
            tally("burglary", Some("Under investigation"), 50),
            tally("burglary", Some("Awaiting court outcome"), 10),
            tally("burglary", Some("Status update unavailable"), 40),
            tally("burglary", Some("Court result unavailable"), 5),
            tally(
                "burglary",
                Some("Investigation complete; no suspect identified"),
                6,
            ),
            tally("burglary", Some("Unable to prosecute suspect"), 2),
            tally("burglary", Some("Offender given a caution"), 2),
            tally("anti-social-behaviour", None, 30),
        ];
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        let outcomes = &card.details().unwrap()["outcomes"];
        assert_eq!(outcomes["recorded"], 115);
        // Unknown outcomes are in neither the numerator nor the denominator,
        // and are reported, so 8 of 10 known results, not 8 of 55.
        assert_eq!(outcomes["unknown"], 45);
        assert_eq!(outcomes["concluded"], 10);
        assert_eq!(outcomes["no_further_action"], 8);
        assert_eq!(outcomes["no_further_action_share"], 0.8);
    }

    #[test]
    fn an_outcome_the_police_add_that_reads_as_unavailable_is_unknown() {
        let mut crimes = year(0);
        crimes.months[11].tallies = vec![
            tally("burglary", Some("Appeal result unavailable"), 9),
            tally("burglary", Some("Unable to prosecute suspect"), 1),
        ];
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        let outcomes = &card.details().unwrap()["outcomes"];
        assert_eq!(outcomes["unknown"], 9);
        assert_eq!(outcomes["no_further_action_share"], 1.0);
    }

    #[test]
    fn no_concluded_cases_means_no_share_not_zero() {
        let mut crimes = year(0);
        crimes.months[11].tallies = vec![tally("burglary", Some("Under investigation"), 4)];
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(card.details().unwrap()["outcomes"]["no_further_action_share"].is_null());
    }

    #[test]
    fn without_the_archive_the_card_says_it_is_not_rated() {
        let card = card(&ctx(Precision::BuildingUprn), &year(10));
        assert_eq!(card.severity(), Severity::Info);
        assert!(card.caveats().contains(&UNRATED_CAVEAT.to_owned()));
        assert!(card.details().unwrap().get("neighbourhood").is_none());
    }

    // --- against the archive's baselines ---------------------------------------

    /// A complete LSOA with `recent` crimes this year and `previous` the year
    /// before, at `percentile`, where the top tenth starts at 300.
    fn lsoa(recent: i32, previous: i32, percentile: i32) -> LsoaBaseline {
        LsoaBaseline {
            lsoa21: "E01014370".into(),
            force: "avon-and-somerset".into(),
            district: "Bath and North East Somerset".into(),
            recent,
            previous,
            recent_gaps: Vec::new(),
            previous_gaps: Vec::new(),
            recent_from: time::macros::date!(2025 - 11 - 01),
            recent_to: time::macros::date!(2026 - 10 - 01),
            percentile: Some(percentile),
            compared: 30_000,
            top_decile_from: Some(300),
        }
    }

    fn with(baseline: Option<LsoaBaseline>) -> Crimes {
        let mut crimes = year(10);
        crimes.archive = Some(ArchiveView {
            through: "2026-09".parse().unwrap(),
            not_counted: Vec::new(),
            newer_unknown: false,
            gaps: Vec::new(),
            baseline,
            uncovered: false,
        });
        crimes
    }

    fn rated(baseline: LsoaBaseline) -> CatchCard {
        card(&ctx(Precision::BuildingUprn), &with(Some(baseline)))
    }

    #[test]
    fn the_national_top_tenth_is_amber() {
        let card = rated(lsoa(400, 390, 95));
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.summary().ends_with(
                "Its neighbourhood (LSOA E01014370) had 400 crimes in the 12 months to Oct 2026, \
                 more than in 95% of neighbourhoods in England and Wales. That is up 3% on the \
                 year before (390)."
            ),
            "{}",
            card.summary()
        );
        let details = card.details().unwrap();
        assert_eq!(
            details["neighbourhood"]["amber_because"],
            json!(["top_decile"])
        );
        assert_eq!(details["neighbourhood"]["change_percent"], 3);
        assert!(card.caveats().contains(&BASELINE_CAVEAT.to_owned()));
        assert!(!card.caveats().contains(&UNRATED_CAVEAT.to_owned()));
    }

    #[test]
    fn below_the_top_tenth_and_steady_is_info_never_green() {
        let card = rated(lsoa(299, 290, 89));
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(
            card.details().unwrap()["neighbourhood"]["amber_because"],
            json!([])
        );
    }

    #[test]
    fn a_rise_of_more_than_a_quarter_is_amber() {
        let card = rated(lsoa(126, 100, 50));
        assert_eq!(card.severity(), Severity::Amber);
        assert!(card.summary().contains("up 26% on the year before (100)"));
        assert_eq!(
            card.details().unwrap()["neighbourhood"]["amber_because"],
            json!(["rising"])
        );
        // A quarter exactly is not more than a quarter.
        assert_eq!(rated(lsoa(125, 100, 50)).severity(), Severity::Info);
        // A small base is not judged, or even quoted: 40 to 60 is noise, not
        // a trend.
        let small = rated(lsoa(60, 40, 20));
        assert_eq!(small.severity(), Severity::Info);
        assert!(
            !small.summary().contains("year before"),
            "{}",
            small.summary()
        );
        assert!(small.details().unwrap()["neighbourhood"]["change_percent"].is_null());
        // A fall reads as one.
        assert!(rated(lsoa(80, 100, 40)).summary().contains("down 20%"));
    }

    #[test]
    fn a_gap_this_year_is_never_read_as_low() {
        let mut baseline = lsoa(120, 300, 0);
        baseline.percentile = None;
        baseline.recent_gaps = vec![time::macros::date!(2026 - 03 - 01)];
        let card = rated(baseline.clone());
        assert_eq!(card.severity(), Severity::Info);
        assert!(
            card.summary().ends_with(
                "Its neighbourhood (LSOA E01014370) had at least 120 crimes in the 12 months to \
                 Oct 2026, but the police published well under their usual number for its area \
                 in 1 of those months, so it is not ranked against other neighbourhoods."
            ),
            "{}",
            card.summary()
        );
        // And no trend is judged across it, even a fall.
        assert!(card.details().unwrap()["neighbourhood"]["change_percent"].is_null());

        // A lower bound already in the top tenth is amber all the same.
        baseline.recent = 310;
        let card = rated(baseline);
        assert_eq!(card.severity(), Severity::Amber);
        assert!(card.summary().contains("already in the top tenth"));
    }

    #[test]
    fn a_gap_last_year_stops_only_the_trend() {
        let mut baseline = lsoa(200, 100, 70);
        baseline.previous_gaps = vec![time::macros::date!(2025 - 01 - 01)];
        let card = rated(baseline);
        // Doubled, but last year's count is too low to trust.
        assert_eq!(card.severity(), Severity::Info);
        assert!(card.summary().contains("more than in 70%"));
        assert!(card.caveats().iter().any(
            |c| c.contains("change on the year before is not judged") && c.contains("Jan 2025")
        ));
    }

    #[test]
    fn no_lsoa_in_the_archive_is_info_and_says_why() {
        let card = card(&ctx(Precision::BuildingUprn), &with(None));
        assert_eq!(card.severity(), Severity::Info);
        assert!(card.caveats().contains(&NO_BASELINE_CAVEAT.to_owned()));
        assert!(card.details().unwrap()["neighbourhood"].is_null());
    }

    /// Greater Manchester: the force publishes nothing, so the property's
    /// LSOA has no archive row and the circle may hold no crimes at all.
    fn uncovered(per_month: u32) -> Crimes {
        let mut crimes = year(per_month);
        crimes.archive = Some(ArchiveView {
            through: "2026-09".parse().unwrap(),
            not_counted: Vec::new(),
            newer_unknown: false,
            gaps: Vec::new(),
            baseline: None,
            uncovered: true,
        });
        crimes
    }

    fn in_bolton() -> ReportContext {
        let mut ctx = ctx(Precision::BuildingUprn);
        ctx.lsoa21 = Some("E01004909".into());
        ctx
    }

    #[test]
    fn a_neighbourhood_with_no_police_data_never_reads_as_zero_crime() {
        let card = card(&in_bolton(), &uncovered(0));
        assert_eq!(card.severity(), Severity::Info);
        assert!(!card.summary().contains("0 crimes"), "{}", card.summary());
        assert_eq!(
            card.summary(),
            "There is no usable police data for this property's neighbourhood (LSOA E01004909) \
             in the 12 months to Sep 2026: its police force published no street-level crime for \
             it, or far fewer than usual. Crime here is missing from the data, not zero. Nothing \
             is recorded within about a mile (1.6 km) because nothing was published, not \
             because nothing happened."
        );
        assert!(card.caveats().contains(&UNCOVERED_CAVEAT.to_owned()));
        assert!(card.caveats().contains(&NO_BASELINE_CAVEAT.to_owned()));
        assert!(!NO_BASELINE_CAVEAT.contains("with crimes"));
        assert_eq!(
            card.details().unwrap()["archive"]["neighbourhood_uncovered"],
            true
        );
    }

    #[test]
    fn stray_crimes_around_an_uncovered_neighbourhood_are_not_a_total() {
        let card = card(&in_bolton(), &uncovered(4));
        assert!(
            card.summary().ends_with(
                "The 48 crimes recorded within about a mile (1.6 km) come only from areas whose \
                 data was published, so they are not the area's full count."
            ),
            "{}",
            card.summary()
        );
        assert!(!card.summary().starts_with("48 crimes"));
    }

    #[test]
    fn months_from_the_api_are_named_as_unchecked() {
        let mut crimes = with(Some(lsoa(100, 100, 50)));
        crimes.archive.as_mut().unwrap().through = "2026-08".parse().unwrap();
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(
            card.caveats().iter().any(|c| c
                == "Sep 2026 comes from data.police.uk's API, newer than its bulk archive: it is \
                    not checked for police forces that published late or not at all, so the \
                    total may be too low. The neighbourhood is compared over the archive's 12 \
                    months to Aug 2026."),
            "{:#?}",
            card.caveats()
        );
        // Without newer months there is no such caveat.
        let card = card_for_archive_only();
        assert!(
            !card
                .caveats()
                .iter()
                .any(|c| c.contains("newer than its bulk archive"))
        );
    }

    fn card_for_archive_only() -> CatchCard {
        card(
            &ctx(Precision::BuildingUprn),
            &with(Some(lsoa(100, 100, 50))),
        )
    }

    #[test]
    fn gap_months_in_the_area_are_named_once() {
        let mut crimes = with(None);
        let view = crimes.archive.as_mut().unwrap();
        view.gaps = vec!["2026-01".parse().unwrap()];
        crimes.months[3].tallies.clear();
        let card = card(&ctx(Precision::BuildingUprn), &crimes);
        assert!(card.caveats().iter().any(|c| {
            c.starts_with("In Jan 2026 the police published well under their usual number")
        }));
        // Not named again as a quiet month.
        assert!(!card.caveats().iter().any(|c| c.contains("did not publish")));
    }
}
