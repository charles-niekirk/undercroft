//! Which flood areas to test the point against, and the test.
//!
//! Both are pure, so they are unit-tested without HTTP. `fetch` does the
//! fetching in between.

use std::collections::HashSet;

use geo::Point;
use serde_json::Value;
use time::OffsetDateTime;
use undercroft_geo::{convert, measure};

use super::model::{Area, Boundary, Warning};

/// The most boundaries fetched for one report. London's 2 km has about a dozen
/// areas; the cap bounds the work where a coast or an estuary has many more.
pub const MAX_BOUNDARIES: usize = 20;

/// A flood area to test the point against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub notation: String,
    pub label: String,
    /// A warning or alert is in force for it.
    pub active: bool,
}

/// The areas to test, most important first: those with a warning or alert in
/// force (they decide the card's severity), then the others nearest first.
/// Each area appears once.
pub fn candidates(point: Point<f64>, warnings: &[Warning], areas: &[Area]) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    let mut active: Vec<&Warning> = warnings.iter().filter(|w| w.is_active()).collect();
    active.sort_by_key(|w| w.level);
    for warning in active {
        if seen.insert(warning.area.as_str()) {
            let label = areas
                .iter()
                .find(|a| a.notation == warning.area)
                .map(|a| a.label.clone())
                .or_else(|| warning.description.clone())
                .unwrap_or_else(|| warning.area.clone());
            out.push(Candidate {
                notation: warning.area.clone(),
                label,
                active: true,
            });
        }
    }

    let mut rest: Vec<&Area> = areas
        .iter()
        .filter(|a| !seen.contains(a.notation.as_str()))
        .collect();
    // Areas without a centre sort last; ties keep the EA's order.
    rest.sort_by(|a, b| distance_to_centre(point, a).total_cmp(&distance_to_centre(point, b)));
    for area in rest {
        if seen.insert(area.notation.as_str()) {
            out.push(Candidate {
                notation: area.notation.clone(),
                label: area.label.clone(),
                active: false,
            });
        }
    }
    out
}

fn distance_to_centre(point: Point<f64>, area: &Area) -> f64 {
    match (area.lat, area.long) {
        (Some(lat), Some(long)) => measure::geodesic_distance_metres(point, Point::new(long, lat)),
        _ => f64::INFINITY,
    }
}

/// Where the point stands against one area.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// The point is inside the area's boundary.
    Inside { geometry: Value },
    /// It is not. For an area with a warning in force, how far away the area
    /// is.
    Outside { distance_metres: Option<f64> },
    /// The boundary could not be fetched or used, so nothing is known.
    Unchecked,
}

/// A candidate with its result.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub notation: String,
    pub label: String,
    pub active: bool,
    pub status: Status,
}

impl Checked {
    pub fn new(candidate: Candidate, status: Status) -> Self {
        Self {
            notation: candidate.notation,
            label: candidate.label,
            active: candidate.active,
            status,
        }
    }
}

/// Tests `point` against `boundary`. A boundary that does not read as a
/// geometry (it was checked when it was fetched, but the cache may hold
/// anything) is `Unchecked`, never "outside".
pub fn test(boundary: &Boundary, point: Point<f64>, active: bool) -> Status {
    let Ok(geometry) = convert::from_geojson(&boundary.geometry) else {
        return Status::Unchecked;
    };
    if measure::contains_point(&geometry, point) {
        return Status::Inside {
            geometry: boundary.geometry.clone(),
        };
    }
    Status::Outside {
        distance_metres: active
            .then(|| measure::distance_metres(point, &geometry).ok())
            .flatten(),
    }
}

/// What `fetch` hands to `classify`.
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    /// When the warnings list was fetched from the EA.
    pub warnings_as_of: OffsetDateTime,
    /// Every warning within 5 km, in force or not.
    pub warnings: Vec<Warning>,
    /// The areas tested, with the result for each.
    pub areas: Vec<Checked>,
    /// [`Payload::shown_area`]'s boundary, simplified to fit on the card.
    pub display: Option<Value>,
    /// Whether the list of nearby areas, or a boundary tested, was served
    /// stale because the EA could not be reached to refresh it.
    pub areas_stale: bool,
}

impl Payload {
    /// The area the card is about: the one for the most severe warning in
    /// force that covers the point, else the first area containing it.
    pub fn shown_area(&self) -> Option<&Checked> {
        self.covering().first().map(|&(_, area)| area).or_else(|| {
            self.areas
                .iter()
                .find(|a| matches!(a.status, Status::Inside { .. }))
        })
    }

    /// The most severe level (lowest number) among the warnings in force whose
    /// area could not be tested, if any.
    pub fn most_severe_unchecked(&self) -> Option<u8> {
        self.warnings
            .iter()
            .filter(|w| w.is_active())
            .filter(|w| {
                self.areas
                    .iter()
                    .any(|a| a.notation == w.area && matches!(a.status, Status::Unchecked))
            })
            .map(|w| w.level)
            .min()
    }

    /// Whether the card cannot honestly be rated: a warning in force whose
    /// area could not be tested is more severe than the worst one known to
    /// cover the point (or none is known to). It may cover the property, and
    /// then the property is under it, not under the lesser one. Flood
    /// warning areas usually sit inside the larger alert areas, so a severe
    /// warning on a small area is exactly the one that is likely to be
    /// untested behind an alert that is.
    pub fn is_outranked_by_unchecked(&self) -> bool {
        let Some(unchecked) = self.most_severe_unchecked() else {
            return false;
        };
        self.covering()
            .first()
            .is_none_or(|(worst, _)| unchecked < worst.level)
    }

    /// The warnings in force whose area contains the point, most severe
    /// first, each with its area's boundary.
    pub fn covering(&self) -> Vec<(&Warning, &Checked)> {
        let mut covering: Vec<_> = self
            .warnings
            .iter()
            .filter(|w| w.is_active())
            .filter_map(|w| {
                let area = self.areas.iter().find(|a| a.notation == w.area)?;
                matches!(area.status, Status::Inside { .. }).then_some((w, area))
            })
            .collect();
        covering.sort_by_key(|(w, _)| w.level);
        covering
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn warning(area: &str, level: u8) -> Warning {
        Warning {
            area: area.to_owned(),
            description: Some(format!("{area} description")),
            level,
            severity: None,
            message: None,
            is_tidal: None,
            time_raised: None,
            time_severity_changed: None,
            time_message_changed: None,
        }
    }

    fn area(notation: &str, lat: f64, long: f64) -> Area {
        Area {
            notation: notation.to_owned(),
            label: format!("{notation} label"),
            lat: Some(lat),
            long: Some(long),
        }
    }

    const POINT: (f64, f64) = (-1.5, 51.5);

    #[test]
    fn active_areas_come_first_most_severe_first_then_the_nearest() {
        let point = Point::new(POINT.0, POINT.1);
        let warnings = [
            warning("withdrawn", 4),
            warning("alert", 3),
            warning("warning", 2),
            warning("alert", 3),
            warning("far-active", 1),
        ];
        let areas = [
            area("far", 52.5, -1.5),
            area("near", 51.51, -1.5),
            area("alert", 51.4, -1.5),
            area("withdrawn", 51.52, -1.5),
            Area {
                notation: "no-centre".to_owned(),
                label: "x".to_owned(),
                lat: None,
                long: None,
            },
        ];
        let order: Vec<_> = candidates(point, &warnings, &areas)
            .into_iter()
            .map(|c| (c.notation, c.active))
            .collect();
        let expected = [
            ("far-active", true),
            ("warning", true),
            ("alert", true),
            ("near", false),
            ("withdrawn", false),
            ("far", false),
            ("no-centre", false),
        ];
        assert_eq!(
            order,
            expected.map(|(n, a)| (n.to_owned(), a)),
            "withdrawn warnings are not active, and every area appears once"
        );
    }

    #[test]
    fn an_active_area_takes_its_label_from_the_area_list_then_the_warning() {
        let point = Point::new(POINT.0, POINT.1);
        let found = candidates(
            point,
            &[warning("a", 3), warning("b", 3)],
            &[area("a", 51.5, -1.5)],
        );
        assert_eq!(found[0].label, "a label");
        assert_eq!(found[1].label, "b description");
    }

    fn square() -> Boundary {
        Boundary {
            geometry: json!({
                "type": "MultiPolygon",
                "coordinates": [[[[-2.0, 51.0], [-1.0, 51.0], [-1.0, 52.0], [-2.0, 52.0], [-2.0, 51.0]]]]
            }),
        }
    }

    #[test]
    fn inside_outside_and_unusable() {
        let inside = test(&square(), Point::new(-1.5, 51.5), true);
        assert!(matches!(inside, Status::Inside { .. }));

        let outside = test(&square(), Point::new(-0.5, 51.5), true);
        let Status::Outside {
            distance_metres: Some(d),
        } = outside
        else {
            panic!("{outside:?}");
        };
        assert!((d - 34_600.0).abs() < 500.0, "{d}");
        // The distance is only worked out for areas with a warning in force.
        assert_eq!(
            test(&square(), Point::new(-0.5, 51.5), false),
            Status::Outside {
                distance_metres: None
            }
        );

        let broken = Boundary {
            geometry: json!({ "type": "Polygon", "coordinates": "x" }),
        };
        assert_eq!(
            test(&broken, Point::new(-1.5, 51.5), true),
            Status::Unchecked
        );
    }

    fn checked(notation: &str, status: Status) -> Checked {
        Checked {
            notation: notation.to_owned(),
            label: notation.to_owned(),
            active: true,
            status,
        }
    }

    fn inside_status() -> Status {
        Status::Inside {
            geometry: json!({ "type": "MultiPolygon", "coordinates": [] }),
        }
    }

    fn payload(warnings: Vec<Warning>, areas: Vec<Checked>) -> Payload {
        Payload {
            warnings_as_of: time::macros::datetime!(2026-12-07 12:00 UTC),
            warnings,
            areas,
            display: None,
            areas_stale: false,
        }
    }

    #[test]
    fn a_more_severe_unchecked_warning_outranks_a_covering_alert() {
        // A flood warning on a small area (level 2) inside the alert area that
        // covers the point (level 3), and the small area's boundary failed.
        let outranked = payload(
            vec![warning("fw", 2), warning("wa", 3)],
            vec![
                checked("fw", Status::Unchecked),
                checked("wa", inside_status()),
            ],
        );
        assert!(outranked.is_outranked_by_unchecked());
        assert_eq!(outranked.most_severe_unchecked(), Some(2));
    }

    #[test]
    fn an_unchecked_warning_no_more_severe_than_the_covering_one_does_not() {
        for unchecked_level in [2, 3] {
            let safe = payload(
                vec![warning("a", 2), warning("b", unchecked_level)],
                vec![
                    checked("a", inside_status()),
                    checked("b", Status::Unchecked),
                ],
            );
            assert!(!safe.is_outranked_by_unchecked(), "level {unchecked_level}");
        }
    }

    #[test]
    fn an_unchecked_warning_with_nothing_covering_outranks_nothing_known() {
        let none = payload(vec![warning("b", 3)], vec![checked("b", Status::Unchecked)]);
        assert!(none.is_outranked_by_unchecked());
        // Unchecked areas without a warning in force do not count.
        let inactive = payload(vec![warning("b", 4)], vec![checked("b", Status::Unchecked)]);
        assert!(!inactive.is_outranked_by_unchecked());
    }

    #[test]
    fn a_hole_is_outside() {
        let holed = Boundary {
            geometry: json!({
                "type": "MultiPolygon",
                "coordinates": [[
                    [[-2.0, 51.0], [-1.0, 51.0], [-1.0, 52.0], [-2.0, 52.0], [-2.0, 51.0]],
                    [[-1.6, 51.4], [-1.4, 51.4], [-1.4, 51.6], [-1.6, 51.6], [-1.6, 51.4]]
                ]]
            }),
        };
        assert!(matches!(
            test(&holed, Point::new(-1.5, 51.5), false),
            Status::Outside { .. }
        ));
    }
}
