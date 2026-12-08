//! Cutting recorded fixtures down to what a scenario's reports read.
//!
//! - **Areas are clipped** to a box around each of the scenario's postcodes.
//!   EA flood maps come as national tiles and warning areas as whole river
//!   catchments, megabytes each; inside the box, containment and distances
//!   are unchanged. The flood maps are only tested for containing the point,
//!   so their box is [small](NEAR_METRES); flood warning areas also give the
//!   distance to one nearby, so theirs is [wide](WIDE_METRES). An area with
//!   nothing in any box shrinks to a speck at its first vertex, which is
//!   outside every box.
//! - **data.police.uk months** keep [`MAX_CRIMES`] crimes, picked evenly
//!   through the month's list (which runs category by category), each with
//!   only what is counted: its category, month and outcome. The list of months keeps
//!   only the months, not the forces beside each.
//! - **Number arrays** (coordinates, bboxes) are written on one line.
//!
//! Recording replays the trimmed fixtures and checks the cards against the
//! recorded ones, so a trim that changed an outcome fails there.

use std::fmt::Write as _;

use geo::{BooleanOps as _, Coord, Geometry, LineString, MultiPolygon, Point, Polygon, Rect};
use serde_json::{Value, json};
use undercroft_geo::convert::{from_geojson, to_geojson};

/// At most this many crimes are kept for a month. A busy mile has thousands,
/// and the contract snapshots need the card's shape, not the real totals.
pub const MAX_CRIMES: usize = 25;

/// Half the side of the box kept around each postcode for the EA flood
/// maps, which are only tested for containing the point.
pub const NEAR_METRES: f64 = 25.0;

/// Half the side of the box kept around each postcode for anything else.
/// Wider than any distance a card reports from a boundary it is outside.
pub const WIDE_METRES: f64 = 2_000.0;

const METRES_PER_DEGREE: f64 = 111_320.0;

/// The boxes around a scenario's postcodes that areas are clipped to.
#[derive(Debug)]
pub struct Boxes {
    near: MultiPolygon<f64>,
    wide: MultiPolygon<f64>,
}

impl Boxes {
    pub fn around(points: &[Point<f64>]) -> Self {
        Self {
            near: boxes(points, NEAR_METRES),
            wide: boxes(points, WIDE_METRES),
        }
    }
}

fn boxes(points: &[Point<f64>], half_side_metres: f64) -> MultiPolygon<f64> {
    let half_lat = half_side_metres / METRES_PER_DEGREE;
    points
        .iter()
        .map(|point| {
            let half_lon = half_lat / point.y().to_radians().cos();
            Rect::new(
                Coord {
                    x: point.x() - half_lon,
                    y: point.y() - half_lat,
                },
                Coord {
                    x: point.x() + half_lon,
                    y: point.y() + half_lat,
                },
            )
            .to_polygon()
        })
        .fold(MultiPolygon::new(Vec::new()), |all, one| all.union(&one))
}

/// The postcode's point, if `fixture` is a postcodes.io lookup that found one.
pub fn postcode_point(fixture: &Value) -> Option<Point<f64>> {
    let result = &fixture["response"]["body"]["json"]["result"];
    Some(Point::new(
        result["longitude"].as_f64()?,
        result["latitude"].as_f64()?,
    ))
}

/// Trims one fixture in place.
pub fn trim(fixture: &mut Value, boxes: &Boxes) {
    let url = fixture["request"]["url"].as_str().unwrap_or_default();
    let police = url.contains("data.police.uk/api/crimes-street/");
    let dates = url.contains("data.police.uk/api/crimes-street-dates");
    let boxes = if url.contains("environment.data.gov.uk/geoservices/") {
        &boxes.near
    } else {
        &boxes.wide
    };
    let body = &mut fixture["response"]["body"]["json"];
    if police && let Some(crimes) = body.as_array_mut() {
        let all = crimes.len();
        *crimes = (0..all.min(MAX_CRIMES))
            .map(|i| counted(&crimes[i * all / all.min(MAX_CRIMES)]))
            .collect();
    }
    if dates && let Some(months) = body.as_array_mut() {
        for month in months {
            *month = json!({ "date": month["date"] });
        }
    }
    clip(body, boxes);
}

fn counted(crime: &Value) -> Value {
    let outcome = match crime["outcome_status"].get("category") {
        Some(category) => json!({ "category": category }),
        None => Value::Null,
    };
    json!({
        "category": crime["category"],
        "month": crime["month"],
        "outcome_status": outcome,
    })
}

/// Clips every GeoJSON polygon or multipolygon in `value` to `boxes`.
fn clip(value: &mut Value, boxes: &MultiPolygon<f64>) {
    match value {
        Value::Object(fields) => {
            let is_area = matches!(
                fields.get("type").and_then(Value::as_str),
                Some("Polygon" | "MultiPolygon")
            ) && fields.contains_key("coordinates");
            if is_area {
                if let Ok(geometry) = from_geojson(value) {
                    *value = to_geojson(&Geometry::MultiPolygon(clipped(&geometry, boxes)));
                }
                return;
            }
            for field in fields.values_mut() {
                clip(field, boxes);
            }
        }
        Value::Array(items) => {
            for item in items {
                clip(item, boxes);
            }
        }
        _ => {}
    }
}

fn clipped(geometry: &Geometry<f64>, boxes: &MultiPolygon<f64>) -> MultiPolygon<f64> {
    let inside = match geometry {
        Geometry::Polygon(polygon) => polygon.intersection(boxes),
        Geometry::MultiPolygon(multi) => multi.intersection(boxes),
        _ => unreachable!("only areas are clipped"),
    };
    if !inside.0.is_empty() {
        return inside;
    }
    let first = match geometry {
        Geometry::Polygon(polygon) => polygon.exterior().0.first(),
        Geometry::MultiPolygon(multi) => multi.0.first().and_then(|p| p.exterior().0.first()),
        _ => None,
    };
    let Some(&at) = first else {
        return inside;
    };
    let step = 1e-5;
    MultiPolygon::new(vec![Polygon::new(
        LineString::from(vec![
            at,
            Coord {
                x: at.x + step,
                y: at.y,
            },
            Coord {
                x: at.x,
                y: at.y + step,
            },
            at,
        ]),
        Vec::new(),
    )])
}

/// `value` as indented JSON, like `serde_json::to_string_pretty`, but with
/// arrays of numbers on one line.
pub fn to_pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out.push('\n');
    out
}

fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    let pad = |depth: usize| "  ".repeat(depth);
    match value {
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) if items.iter().all(Value::is_number) => {
            let numbers: Vec<String> = items.iter().map(Value::to_string).collect();
            let _ = write!(out, "[{}]", numbers.join(", "));
        }
        Value::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                write_pretty(item, depth + 1, out);
                out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(depth));
            out.push(']');
        }
        Value::Object(fields) if fields.is_empty() => out.push_str("{}"),
        Value::Object(fields) => {
            out.push_str("{\n");
            for (i, (key, field)) in fields.iter().enumerate() {
                let _ = write!(out, "{}{}: ", pad(depth + 1), Value::from(key.as_str()));
                write_pretty(field, depth + 1, out);
                out.push_str(if i + 1 < fields.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(depth));
            out.push('}');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use undercroft_geo::measure::contains_point;

    use super::*;

    fn bath() -> Point<f64> {
        Point::new(-2.357_863, 51.381_15)
    }

    fn crime(n: usize) -> Value {
        json!({
            "category": format!("category-{n}"),
            "location": { "latitude": "51.38", "street": { "id": n, "name": "On or near X" } },
            "month": "2026-09",
            "outcome_status": { "category": "Under investigation", "date": "2026-09" },
            "persistent_id": "abc",
        })
    }

    fn fixture(url: &str, body: &Value) -> Value {
        json!({ "request": { "url": url }, "response": { "status": 200, "body": { "json": body } } })
    }

    #[test]
    fn police_months_keep_a_few_crimes_from_across_the_month_and_only_what_is_counted() {
        let mut month = fixture(
            "https://data.police.uk/api/crimes-street/all-crime?date=2026-09",
            &(0..100).map(crime).collect(),
        );

        trim(&mut month, &Boxes::around(&[bath()]));

        let crimes = month["response"]["body"]["json"].as_array().unwrap();
        assert_eq!(crimes.len(), MAX_CRIMES);
        assert_eq!(crimes[1]["category"], "category-4");
        assert_eq!(
            crimes[0],
            json!({
                "category": "category-0",
                "month": "2026-09",
                "outcome_status": { "category": "Under investigation" },
            })
        );
    }

    #[test]
    fn the_month_list_keeps_every_month_and_only_its_date() {
        let mut dates = fixture(
            "https://data.police.uk/api/crimes-street-dates",
            &(1..=40)
                .map(|n| json!({ "date": n, "stop-and-search": ["avon-and-somerset"] }))
                .collect(),
        );

        trim(&mut dates, &Boxes::around(&[bath()]));

        let months = dates["response"]["body"]["json"].as_array().unwrap();
        assert_eq!(months.len(), 40);
        assert_eq!(months[0], json!({ "date": 1 }));
    }

    #[test]
    fn areas_are_clipped_around_the_postcodes_and_keep_what_they_contain() {
        // A square a degree wide around Bath, and one far away in Kent.
        let square = |x: f64, y: f64| {
            json!({ "type": "Polygon", "coordinates": [[
                [x - 0.5, y - 0.5], [x + 0.5, y - 0.5], [x + 0.5, y + 0.5], [x - 0.5, y + 0.5], [x - 0.5, y - 0.5]
            ]] })
        };
        let mut areas = fixture(
            "https://environment.data.gov.uk/x",
            &json!({ "features": [
                { "geometry": square(-2.36, 51.38), "properties": { "name": "around" } },
                { "geometry": square(1.0, 51.2), "properties": { "name": "away" } },
            ] }),
        );

        trim(&mut areas, &Boxes::around(&[bath()]));

        let features = &areas["response"]["body"]["json"]["features"];
        let around = from_geojson(&features[0]["geometry"]).unwrap();
        let away = from_geojson(&features[1]["geometry"]).unwrap();
        assert!(contains_point(&around, bath()));
        assert!(!contains_point(&away, bath()));
        assert_eq!(features[0]["properties"]["name"], "around");
        let size = |geometry: &Geometry<f64>| match geometry {
            Geometry::MultiPolygon(multi) => multi.0[0].exterior().0.len(),
            _ => 0,
        };
        assert!(size(&around) <= 5 && size(&away) == 4, "{features:#}");
    }

    #[test]
    fn number_arrays_are_written_on_one_line() {
        let value = json!({ "bbox": [1, 2.5], "list": [{ "a": [] }], "empty": {} });

        assert_eq!(
            to_pretty(&value),
            "{\n  \"bbox\": [1, 2.5],\n  \"empty\": {},\n  \"list\": [\n    {\n      \"a\": []\n    }\n  ]\n}\n"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&to_pretty(&value)).unwrap(),
            value
        );
    }
}
