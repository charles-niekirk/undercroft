//! Building precision: moving a report from its postcode's centre to the
//! building a requested UPRN names, when that can be trusted.
//!
//! The postcode decides what a report is about, so a UPRN only moves the
//! report when the ONS UPRN Directory (ONSUD) places it in that postcode and
//! OS Open UPRN has its point. Anything else falls back to the postcode's
//! centre with a [`PrecisionNote`] saying why. In particular a UPRN that
//! ONSUD puts in another postcode is never used: it would move a report
//! headed with one postcode to a building somewhere else.
//!
//! That case is a fallback, not a `422`, because ONSUD lags: its postcodes
//! come from an earlier Code-Point Open release, so a building whose postcode
//! changed, or that is new, can be listed under its old postcode or none. A
//! `422` would refuse a correct request on stale data; the note tells the
//! client what happened, and the precision says what the report is.

use std::time::Duration;

use sqlx::PgPool;
use undercroft_core::{
    Attribution, Coordinates, Country, Precision, PrecisionFallback, PrecisionNote, Uprn,
};
use undercroft_engine::ReportContext;
use undercroft_ingest::{LookupError, PostcodeUprn, loaded_dataset, postcode_uprns, uprn_point};
use undercroft_sources::postcodes::is_lsoa21_code;
use undercroft_upstream::{ErrorChain, Instant};

/// The datasets building precision reads, as `datasets` names them.
pub(crate) const DATASETS: [&str; 2] = ["os-open-uprn", "onsud"];

/// How long the UPRN lookups may take before the report goes ahead at the
/// postcode's centre. They are indexed lookups; this only bounds a database
/// that has gone away (the pool's own acquire timeout is far longer).
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);

/// What the UPRN datasets say about a requested UPRN.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Found {
    /// ONSUD places it in the postcode, and OS Open UPRN has its point.
    Building {
        coordinates: Coordinates,
        lsoa21: Option<String>,
    },
    /// ONSUD places it in the postcode, but OS Open UPRN has no point for it.
    NoPoint,
    /// ONSUD does not place it in the postcode, but OS Open UPRN knows it.
    ElsewhereOrUnlisted,
    /// Neither dataset knows it.
    Unknown,
    /// The datasets could not be read: not loaded (or loaded without the
    /// `datasets` row their attributions come from), or no database.
    Unreadable,
    /// The database failed or was too slow. The next request may do better.
    Failed,
}

/// The context `ctx` becomes for `found`. Without a UPRN in the request it
/// is unchanged.
pub(crate) fn locate(
    mut ctx: ReportContext,
    found: Found,
    attributions: Vec<Attribution>,
) -> ReportContext {
    let Some(uprn) = ctx.query.uprn else {
        return ctx;
    };
    let postcode = ctx.query.postcode.as_str().to_owned();
    let fallback = |reason, message: String| PrecisionNote { reason, message };
    let note = match found {
        Found::Building {
            coordinates,
            lsoa21,
        } => {
            ctx.precision = Precision::BuildingUprn;
            ctx.coordinates = coordinates;
            ctx.uprn = Some(uprn);
            // A postcode can straddle LSOAs; the building's is exact.
            if let Some(code) = lsoa21.filter(|code| is_lsoa21_code(code)) {
                ctx.lsoa21 = Some(code);
            }
            ctx.attributions.extend(attributions);
            ctx.precision_note = None;
            return ctx;
        }
        Found::NoPoint | Found::Unknown => fallback(
            PrecisionFallback::UprnNotFound,
            format!(
                "OS Open UPRN has no point for UPRN {uprn}, so this report is for the centre \
                 of {postcode}."
            ),
        ),
        Found::ElsewhereOrUnlisted => fallback(
            PrecisionFallback::UprnNotInPostcode,
            format!(
                "The ONS UPRN Directory does not list UPRN {uprn} in {postcode}, so this report \
                 is for the centre of {postcode}, not for a building that may be elsewhere."
            ),
        ),
        Found::Unreadable | Found::Failed => fallback(
            PrecisionFallback::UprnLookupUnavailable,
            format!(
                "UPRN {uprn} could not be checked against the UPRN datasets just now, so this \
                 report is for the centre of {postcode}."
            ),
        ),
    };
    ctx.precision_note = Some(note);
    ctx
}

/// The note for a UPRN outside Great Britain, which OS Open UPRN does not
/// cover.
fn outside_great_britain(ctx: &mut ReportContext) {
    ctx.precision_note = Some(PrecisionNote {
        reason: PrecisionFallback::OutsideGreatBritain,
        message: format!(
            "Building points (OS Open UPRN) cover Great Britain only, so this report is for \
             the centre of {}.",
            ctx.query.postcode
        ),
    });
}

/// `ctx` moved to the building its query's UPRN names, if the datasets in
/// `pool` place it in the postcode; otherwise at the postcode's centre with
/// a note. Also says whether the lookup failed in a way the next request may
/// put right, in which case the report should not be cached: the database
/// failed or was slow, or the datasets are not loaded yet (a load can land
/// at any time). Without a database at all nothing changes until a restart,
/// which empties the report cache anyway.
pub(crate) async fn resolve(
    pool: Option<&PgPool>,
    mut ctx: ReportContext,
    deadline: Instant,
) -> (ReportContext, bool) {
    let Some(uprn) = ctx.query.uprn else {
        return (ctx, false);
    };
    if ctx.country == Country::NorthernIreland {
        outside_great_britain(&mut ctx);
        return (ctx, false);
    }
    let Some(pool) = pool else {
        return (locate(ctx, Found::Unreadable, Vec::new()), false);
    };
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(LOOKUP_TIMEOUT);
    let postcode = ctx.query.postcode.clone();
    let looked_up = tokio::time::timeout(wait, async {
        let found = find(pool, &postcode, uprn).await?;
        let attributions = match found {
            Found::Building { .. } => attributions(pool).await?,
            _ => Vec::new(),
        };
        Ok::<_, LookupError>((found, attributions))
    })
    .await;
    let (found, attributions) = match looked_up {
        Ok(Ok(answer)) => answer,
        Ok(Err(LookupError::NotLoaded { table })) => {
            tracing::warn!(%table, "a UPRN was requested but the UPRN datasets are not loaded");
            return (locate(ctx, Found::Unreadable, Vec::new()), true);
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %ErrorChain(&err), "the UPRN lookup failed");
            (Found::Failed, Vec::new())
        }
        Err(_) => {
            tracing::warn!(?wait, "the UPRN lookup did not answer in time");
            (Found::Failed, Vec::new())
        }
    };
    let transient = found == Found::Failed;
    (locate(ctx, found, attributions), transient)
}

/// What the datasets say about `uprn` in `postcode`.
async fn find(
    pool: &PgPool,
    postcode: &undercroft_core::Postcode,
    uprn: Uprn,
) -> Result<Found, LookupError> {
    let in_postcode: Option<PostcodeUprn> = postcode_uprns(pool, postcode)
        .await?
        .into_iter()
        .find(|listed| listed.uprn == uprn);
    Ok(match in_postcode {
        Some(PostcodeUprn {
            coordinates: Some(coordinates),
            lsoa21,
            ..
        }) => Found::Building {
            coordinates,
            lsoa21,
        },
        Some(_) => Found::NoPoint,
        None => match uprn_point(pool, uprn).await? {
            Some(_) => Found::ElsewhereOrUnlisted,
            None => Found::Unknown,
        },
    })
}

/// The attributions OS Open UPRN and ONSUD require, as their loads recorded
/// them (with the release's year).
///
/// A dataset without its `datasets` row counts as not loaded: its data must
/// not be used without the attribution its licence requires.
pub(crate) async fn attributions(pool: &PgPool) -> Result<Vec<Attribution>, LookupError> {
    let mut found = Vec::new();
    for name in DATASETS {
        match loaded_dataset(pool, name).await {
            Ok(Some(dataset)) => found.push(Attribution {
                text: dataset.attribution,
                url: Some(OGL.to_owned()),
            }),
            Ok(None) => {
                return Err(LookupError::NotLoaded {
                    table: format!("datasets ({name})"),
                });
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(found)
}

const OGL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

#[cfg(test)]
mod tests {
    use undercroft_core::{Bng, ReportQuery, Wgs84};

    use super::*;

    const CENTRE: Coordinates = Coordinates {
        wgs84: Wgs84 {
            latitude: 51.381_15,
            longitude: -2.357_863,
        },
        bng: Some(Bng {
            easting: 375_191.0,
            northing: 164_739.0,
        }),
    };
    const BUILDING: Coordinates = Coordinates {
        wgs84: Wgs84 {
            latitude: 51.381_6,
            longitude: -2.358_2,
        },
        bng: Some(Bng {
            easting: 375_168.12,
            northing: 164_789.54,
        }),
    };

    fn ctx(uprn: Option<u64>) -> ReportContext {
        let mut ctx = ReportContext::new(
            ReportQuery {
                postcode: "BA1 1LN".parse().unwrap(),
                uprn: uprn.map(|u| Uprn::new(u).unwrap()),
            },
            Precision::PostcodeCentroidOnly,
            CENTRE,
            Country::England,
        );
        ctx.lsoa21 = Some("E01014370".to_owned());
        ctx
    }

    fn os() -> Attribution {
        Attribution {
            text: "Contains OS data".to_owned(),
            url: None,
        }
    }

    #[test]
    fn a_building_in_the_postcode_moves_the_report_to_it() {
        let found = Found::Building {
            coordinates: BUILDING,
            lsoa21: Some("E01014371".to_owned()),
        };
        let ctx = locate(ctx(Some(100_012_345)), found, vec![os()]);

        assert_eq!(ctx.precision, Precision::BuildingUprn);
        assert_eq!(ctx.coordinates, BUILDING);
        assert_eq!(ctx.uprn, Some(Uprn::new(100_012_345).unwrap()));
        assert_eq!(ctx.lsoa21.as_deref(), Some("E01014371"));
        assert_eq!(ctx.attributions, [os()]);
        assert_eq!(ctx.precision_note, None);
    }

    #[test]
    fn a_data_zone_does_not_replace_the_lsoa() {
        let found = Found::Building {
            coordinates: BUILDING,
            lsoa21: Some("S01008653".to_owned()),
        };
        let ctx = locate(ctx(Some(1)), found, Vec::new());
        assert_eq!(ctx.lsoa21.as_deref(), Some("E01014370"));
    }

    #[test]
    fn every_other_answer_stays_at_the_centre_with_its_reason() {
        for (found, reason) in [
            (Found::NoPoint, PrecisionFallback::UprnNotFound),
            (Found::Unknown, PrecisionFallback::UprnNotFound),
            (
                Found::ElsewhereOrUnlisted,
                PrecisionFallback::UprnNotInPostcode,
            ),
            (Found::Unreadable, PrecisionFallback::UprnLookupUnavailable),
            (Found::Failed, PrecisionFallback::UprnLookupUnavailable),
        ] {
            let ctx = locate(ctx(Some(100_012_345)), found.clone(), vec![os()]);

            assert_eq!(ctx.precision, Precision::PostcodeCentroidOnly, "{found:?}");
            assert_eq!(ctx.coordinates, CENTRE, "{found:?}");
            assert_eq!(ctx.uprn, None, "{found:?}");
            assert!(ctx.attributions.is_empty(), "{found:?}");
            let note = ctx.precision_note.unwrap();
            assert_eq!(note.reason, reason);
            assert!(note.message.contains("100012345"), "{}", note.message);
            assert!(
                note.message.contains("centre of BA1 1LN"),
                "{}",
                note.message
            );
        }
    }

    #[test]
    fn without_a_uprn_nothing_changes() {
        let found = Found::Building {
            coordinates: BUILDING,
            lsoa21: None,
        };
        assert_eq!(locate(ctx(None), found, vec![os()]), ctx(None));
    }

    #[tokio::test]
    async fn northern_ireland_is_outside_great_britain_without_a_lookup() {
        let mut belfast = ctx(Some(1));
        belfast.country = Country::NorthernIreland;
        let (ctx, transient) = resolve(None, belfast, Instant::now()).await;

        assert!(!transient);
        assert_eq!(ctx.precision, Precision::PostcodeCentroidOnly);
        assert_eq!(
            ctx.precision_note.unwrap().reason,
            PrecisionFallback::OutsideGreatBritain
        );
    }

    #[tokio::test]
    async fn without_a_database_the_uprn_cannot_be_checked() {
        let (ctx, transient) = resolve(None, ctx(Some(1)), Instant::now()).await;

        assert!(!transient);
        assert_eq!(
            ctx.precision_note.unwrap().reason,
            PrecisionFallback::UprnLookupUnavailable
        );
    }
}
