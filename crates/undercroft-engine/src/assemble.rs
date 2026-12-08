//! Turning each source's cards into one report: ordering, de-duplication,
//! summary counts and attributions.

use std::collections::HashSet;

use time::OffsetDateTime;
use undercroft_core::{Attribution, CardId, CatchCard, Jurisdiction, PropertyReport, Summary};

use crate::ReportContext;

/// A card and the registered source that produced it.
#[derive(Debug, Clone)]
pub(crate) struct SourcedCard {
    /// The source's index in registration order.
    pub(crate) source: usize,
    /// Whether the source covers the report's country. A source that does
    /// not contributes only its `OUT_OF_JURISDICTION` stand-in.
    pub(crate) in_jurisdiction: bool,
    pub(crate) card: CatchCard,
}

/// Builds the report from every source's cards. `attributions(i)` gives the
/// attributions of registered source `i`.
pub(crate) fn assemble<'a>(
    ctx: ReportContext,
    jurisdiction: Jurisdiction,
    cards: Vec<SourcedCard>,
    attributions: impl Fn(usize) -> &'a [Attribution],
    generated_at: OffsetDateTime,
) -> PropertyReport {
    let cards = order(drop_shadowed(cards));
    let attributions = collect_attributions(&ctx.attributions, &cards, attributions);
    let cards: Vec<CatchCard> = cards.into_iter().map(|sourced| sourced.card).collect();
    PropertyReport {
        query: ctx.query,
        generated_at,
        precision: ctx.precision,
        precision_note: ctx.precision_note,
        coordinates: ctx.coordinates,
        jurisdiction,
        summary: Summary::from_cards(&cards),
        cards,
        attributions,
    }
}

/// Drops the out-of-jurisdiction stand-ins that another source answers for.
///
/// Sources for different nations may share a stand-in id (EA, NRW and SEPA all
/// stand in for `flood.zone`), so a client gets one flood-zone card whatever
/// the country. In a Welsh report the EA and SEPA stand-ins say "does not
/// cover Wales" while NRW answers, or fails, for the same id. An
/// out-of-jurisdiction card is therefore dropped, silently, when a source
/// that covers the country has a card with its id. When none does, exactly
/// one is kept: the earliest-registered source's.
///
/// Cards from sources that cover the country are left alone; real
/// duplicates among them are [`order`]'s concern.
pub(crate) fn drop_shadowed(cards: Vec<SourcedCard>) -> Vec<SourcedCard> {
    let answered: HashSet<CardId> = cards
        .iter()
        .filter(|sourced| sourced.in_jurisdiction)
        .map(|sourced| sourced.card.id().clone())
        .collect();
    let mut shown: HashSet<CardId> = HashSet::new();
    cards
        .into_iter()
        .filter(|sourced| {
            sourced.in_jurisdiction
                || (!answered.contains(sourced.card.id())
                    && shown.insert(sourced.card.id().clone()))
        })
        .collect()
}

/// Orders cards `RED` first and `UNAVAILABLE` last, then by id, and keeps one
/// card per id.
///
/// Card ids must be unique within a report. When two cards share one, which
/// is a bug in a source, the more severe card is kept, so a duplicate can
/// never hide a catch behind a `CLEAR`; between equally severe cards the one
/// from the earlier-registered source wins. The dropped card is logged as an
/// error. The report itself still completes: one source's bug must not cost
/// the buyer every other card.
///
/// `cards` must be in source registration order, so the result does not
/// depend on which source finished first.
pub(crate) fn order(mut cards: Vec<SourcedCard>) -> Vec<SourcedCard> {
    // Both sorts are stable: equal keys keep registration order.
    cards.sort_by(|a, b| (a.card.id(), a.card.severity()).cmp(&(b.card.id(), b.card.severity())));
    let mut kept: Vec<SourcedCard> = Vec::with_capacity(cards.len());
    for sourced in cards {
        let card = &sourced.card;
        if let Some(SourcedCard { card: first, .. }) = kept.last()
            && first.id() == card.id()
        {
            tracing::error!(
                card = card.id().as_str(),
                kept_source = %first.source().id,
                kept_severity = ?first.severity(),
                dropped_source = %card.source().id,
                dropped_severity = ?card.severity(),
                "duplicate card id in a report; dropping the less severe card",
            );
            continue;
        }
        kept.push(sourced);
    }
    kept.sort_by(|a, b| (a.card.severity(), a.card.id()).cmp(&(b.card.severity(), b.card.id())));
    kept
}

/// The geocoder's attributions, then those of every source with at least one
/// rated card in the report, in registration order, without repeats.
fn collect_attributions<'a>(
    geocoder: &[Attribution],
    cards: &[SourcedCard],
    by_source: impl Fn(usize) -> &'a [Attribution],
) -> Vec<Attribution> {
    let mut used: Vec<usize> = cards
        .iter()
        .filter(|sourced| sourced.card.provenance().is_some())
        .map(|sourced| sourced.source)
        .collect();
    used.sort_unstable();
    used.dedup();

    let mut attributions: Vec<Attribution> = Vec::new();
    let mut add = |attribution: &Attribution| {
        if !attributions.contains(attribution) {
            attributions.push(attribution.clone());
        }
    };
    geocoder.iter().for_each(&mut add);
    used.into_iter().flat_map(by_source).for_each(&mut add);
    attributions
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        CardId, Category, Coordinates, Country, MatchType, OGL_V3, Precision, PrecisionFallback,
        PrecisionNote, Provenance, Rating, ReportQuery, Severity, SourceId, SourceRef,
        UnavailableReason, Wgs84,
    };

    use super::*;

    fn source(id: SourceId) -> SourceRef {
        SourceRef::new(id, "dataset", "https://example.org/", OGL_V3)
    }

    fn rated(id: &'static str, source_id: SourceId, rating: Rating) -> CatchCard {
        CatchCard::rated(
            CardId::from_static(id),
            Category::FloodRisk,
            rating,
            Provenance::new(
                source(source_id),
                MatchType::ContainedInPolygon,
                datetime!(2026-12-07 09:30 UTC),
            ),
            id,
            "",
        )
    }

    fn unavailable(id: &'static str, source_id: SourceId) -> CatchCard {
        CatchCard::unavailable(
            CardId::from_static(id),
            Category::FloodRisk,
            UnavailableReason::Timeout,
            source(source_id),
            id,
            "",
        )
    }

    fn ids(cards: &[SourcedCard]) -> Vec<(&str, Severity)> {
        cards
            .iter()
            .map(|sourced| (sourced.card.id().as_str(), sourced.card.severity()))
            .collect()
    }

    /// A card from source `source`, which covers the report's country.
    fn from(source: usize, card: CatchCard) -> SourcedCard {
        SourcedCard {
            source,
            in_jurisdiction: true,
            card,
        }
    }

    /// The out-of-jurisdiction stand-in of source `source`.
    fn foreign(index: usize, id: &'static str, source_id: SourceId) -> SourcedCard {
        SourcedCard {
            source: index,
            in_jurisdiction: false,
            card: CatchCard::unavailable(
                CardId::from_static(id),
                Category::FloodRisk,
                UnavailableReason::OutOfJurisdiction,
                source(source_id),
                id,
                "",
            ),
        }
    }

    fn attribution(text: &str) -> Attribution {
        Attribution {
            text: text.to_owned(),
            url: None,
        }
    }

    fn context() -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "BA1 1LN".parse().unwrap(),
                uprn: None,
            },
            Precision::PostcodeCentroidOnly,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.38,
                    longitude: -2.36,
                },
                bng: None,
            },
            Country::England,
        )
    }

    #[test]
    fn orders_red_first_and_unavailable_last_then_by_id() {
        let cards = vec![
            from(0, unavailable("crime.street", SourceId::PoliceUk)),
            from(
                1,
                rated("planning.listed", SourceId::PlanningData, Rating::Clear),
            ),
            from(
                1,
                rated("planning.article-4", SourceId::PlanningData, Rating::Red),
            ),
            from(2, rated("flood.zone", SourceId::EaFloodRisk, Rating::Amber)),
            from(
                2,
                rated("flood.surface", SourceId::EaFloodRisk, Rating::Red),
            ),
            from(
                3,
                rated("deprivation.imd", SourceId::Deprivation, Rating::Info),
            ),
        ];
        assert_eq!(
            ids(&order(cards)),
            [
                ("flood.surface", Severity::Red),
                ("planning.article-4", Severity::Red),
                ("flood.zone", Severity::Amber),
                ("deprivation.imd", Severity::Info),
                ("planning.listed", Severity::Clear),
                ("crime.street", Severity::Unavailable),
            ]
        );
    }

    #[test]
    fn a_duplicate_id_keeps_the_most_severe_card() {
        let cards = vec![
            from(0, rated("flood.zone", SourceId::EaFloodRisk, Rating::Clear)),
            from(1, unavailable("flood.zone", SourceId::NrwFlood)),
            from(2, rated("flood.zone", SourceId::SepaFlood, Rating::Red)),
            from(3, rated("crime.street", SourceId::PoliceUk, Rating::Info)),
        ];
        let ordered = order(cards);
        assert_eq!(
            ids(&ordered),
            [
                ("flood.zone", Severity::Red),
                ("crime.street", Severity::Info)
            ]
        );
        assert_eq!(ordered[0].source, 2);
    }

    #[test]
    fn equally_severe_duplicates_keep_the_earlier_source() {
        let cards = vec![
            from(0, rated("flood.zone", SourceId::EaFloodRisk, Rating::Amber)),
            from(1, rated("flood.zone", SourceId::NrwFlood, Rating::Amber)),
        ];
        let ordered = order(cards);
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].card.source().id, SourceId::EaFloodRisk);
    }

    #[test]
    fn a_covering_source_silently_shadows_foreign_stand_ins() {
        // Wales: NRW timed out; EA and SEPA do not cover Wales.
        let cards = vec![
            foreign(0, "flood.zone", SourceId::EaFloodRisk),
            from(1, unavailable("flood.zone", SourceId::NrwFlood)),
            foreign(2, "flood.zone", SourceId::SepaFlood),
            from(3, rated("crime.street", SourceId::PoliceUk, Rating::Info)),
        ];
        let kept = drop_shadowed(cards);
        let sources: Vec<_> = kept.iter().map(|sourced| sourced.source).collect();
        assert_eq!(sources, [1, 3]);
        assert_eq!(
            kept[0].card.unavailable_reason(),
            Some(UnavailableReason::Timeout)
        );
    }

    #[test]
    fn with_no_covering_source_one_foreign_stand_in_is_kept() {
        // Northern Ireland: none of the three covers it.
        let cards = vec![
            foreign(0, "flood.zone", SourceId::EaFloodRisk),
            foreign(1, "flood.zone", SourceId::NrwFlood),
            foreign(2, "flood.zone", SourceId::SepaFlood),
            foreign(3, "planning.constraints", SourceId::PlanningData),
        ];
        let kept = drop_shadowed(cards);
        let sources: Vec<_> = kept.iter().map(|sourced| sourced.source).collect();
        assert_eq!(sources, [0, 3]);
    }

    #[test]
    fn a_covering_source_with_another_id_does_not_shadow() {
        let cards = vec![
            foreign(0, "flood.zone", SourceId::EaFloodRisk),
            from(1, rated("flood.surface", SourceId::NrwFlood, Rating::Clear)),
        ];
        assert_eq!(drop_shadowed(cards).len(), 2);
    }

    #[test]
    fn attributions_come_from_sources_with_rated_cards_without_repeats() {
        let ogl = attribution("Contains public sector information licensed under the OGL v3.0.");
        let os = attribution("Contains OS data © Crown copyright and database right 2026");
        let police = attribution("data.police.uk");
        let by_source = [
            vec![ogl.clone()],                 // 0: rated
            vec![attribution("never shown")],  // 1: unavailable only
            vec![police.clone(), ogl.clone()], // 2: rated
        ];
        let mut ctx = context();
        ctx.attributions = vec![os.clone(), ogl.clone()];
        let cards = vec![
            from(2, rated("crime.street", SourceId::PoliceUk, Rating::Amber)),
            from(1, unavailable("epc.rating", SourceId::Epc)),
            from(0, rated("flood.zone", SourceId::EaFloodRisk, Rating::Clear)),
        ];

        let report = assemble(
            ctx,
            Jurisdiction {
                country: Country::England,
                unsupported_sources: Vec::new(),
                banner_message: None,
            },
            cards,
            |i| &by_source[i],
            datetime!(2026-12-07 09:30 UTC),
        );

        assert_eq!(report.attributions, [os, ogl, police]);
        assert_eq!(
            report.summary,
            Summary {
                red: 0,
                amber: 1,
                info: 0,
                clear: 1,
                unavailable: 1,
            }
        );
        assert_eq!(report.cards.len(), 3);
    }

    #[test]
    fn the_precision_note_is_carried_into_the_report() {
        let note = PrecisionNote {
            reason: PrecisionFallback::UprnNotFound,
            message: "no point".to_owned(),
        };
        let mut ctx = context();
        ctx.precision_note = Some(note.clone());
        let jurisdiction = Jurisdiction {
            country: Country::England,
            unsupported_sources: Vec::new(),
            banner_message: None,
        };

        let report = assemble(
            ctx,
            jurisdiction,
            Vec::new(),
            |_| &[],
            datetime!(2026-12-07 09:30 UTC),
        );
        assert_eq!(report.precision_note, Some(note));
    }
}
