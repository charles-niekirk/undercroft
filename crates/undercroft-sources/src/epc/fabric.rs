//! Reading the certificate's free-text descriptions of the building's fabric
//! and heating.
//!
//! The register sends each element as a sentence the assessor's software
//! composed: `Solid brick, as built, no insulation (assumed)`, `Pitched, 100 mm
//! loft insulation`, `Boiler and radiators, mains gas`. Some certificates
//! carry other wording (`Average thermal transmittance 0.18 W/m²K`, new-build
//! SAP certificates), some are in Welsh, and the wording has changed between
//! schema versions. So every reader here is **conservative in one direction
//! only**: a description is read as a fact only when its words say exactly
//! that, and anything else, including a description that says two things at
//! once, is `Unknown`. `Unknown` is never treated as "fine" by the cards that
//! use it (see [`classify`](super::classify)): it is reported as "could not
//! tell".
//!
//! Matching is on whole lower-cased words and short phrases, never on
//! substrings, so `uninsulated` is not read as containing `insulated`.

/// The words of a description, lower-cased, with punctuation as a separator.
fn words(description: &str) -> Vec<String> {
    description
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether `phrase`'s words appear next to each other, in order.
fn has_phrase(words: &[String], phrase: &str) -> bool {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    words
        .windows(wanted.len())
        .any(|window| window.iter().zip(&wanted).all(|(a, b)| a == b))
}

fn has_word(words: &[String], word: &str) -> bool {
    words.iter().any(|w| w == word)
}

/// Exactly one of `candidates` matched: that one. None or several: `None`,
/// which callers read as "could not tell". A description that says both
/// `no insulation` and `insulated` is not trusted either way.
fn only<T: Copy>(candidates: &[(T, bool)]) -> Option<T> {
    let mut hits = candidates.iter().filter(|(_, hit)| *hit).map(|(t, _)| *t);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

// -- Insulation, shared by walls and roofs ----------------------------------

/// What a description says about insulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insulation {
    /// `no insulation`, `uninsulated`.
    None,
    /// `partial insulation`, `limited insulation`.
    Limited,
    /// `insulated`, `internal insulation`, `filled cavity`, `100 mm loft
    /// insulation` and the like.
    Present,
    /// The description does not say, or contradicts itself.
    Unknown,
}

impl Insulation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Limited => "limited",
            Self::Present => "present",
            Self::Unknown => "unknown",
        }
    }
}

fn insulation(words: &[String]) -> Insulation {
    // "0 mm loft insulation" is no insulation.
    let zero = thickness_mm(words) == Some(0);
    let none = has_phrase(words, "no insulation")
        || has_word(words, "uninsulated")
        || has_phrase(words, "without insulation")
        || zero;
    let limited = has_phrase(words, "partial insulation")
        || has_phrase(words, "limited insulation")
        || has_phrase(words, "partially insulated")
        || has_phrase(words, "partly insulated");
    let present = !zero
        && !limited
        && (has_word(words, "insulated")
            || has_phrase(words, "internal insulation")
            || has_phrase(words, "external insulation")
            || has_phrase(words, "filled cavity")
            || has_phrase(words, "loft insulation")
            || (has_word(words, "insulation") && !none && has_word(words, "mm")));
    only(&[
        (Insulation::None, none),
        (Insulation::Limited, limited),
        (Insulation::Present, present),
    ])
    .unwrap_or(Insulation::Unknown)
}

/// `Pitched, 100 mm loft insulation`: the thickness, if it is stated.
fn thickness_mm(words: &[String]) -> Option<u16> {
    let at = words.iter().position(|w| w == "mm")?;
    words.get(at.checked_sub(1)?)?.parse().ok()
}

// -- Walls ------------------------------------------------------------------

/// How a wall is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Construction {
    /// Solid brick, stone (granite, whinstone, sandstone, limestone) or cob:
    /// no cavity to fill, so insulation means insulating the wall itself.
    Solid,
    Cavity,
    TimberFrame,
    SystemBuilt,
    /// Not one of the above, or the description names several.
    Unknown,
}

impl Construction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Cavity => "cavity",
            Self::TimberFrame => "timber_frame",
            Self::SystemBuilt => "system_built",
            Self::Unknown => "unknown",
        }
    }
}

/// One wall, as the assessor described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wall {
    pub description: String,
    pub construction: Construction,
    pub insulation: Insulation,
    /// The assessor assumed it (from the property's age) rather than saw it.
    pub assumed: bool,
}

/// Reads one wall description.
pub fn wall(description: &str) -> Wall {
    let words = words(description);
    let solid = [
        "solid",
        "granite",
        "whinstone",
        "sandstone",
        "limestone",
        "cob",
    ]
    .iter()
    .any(|w| has_word(&words, w));
    let construction = only(&[
        (Construction::Solid, solid),
        (Construction::Cavity, has_word(&words, "cavity")),
        (
            Construction::TimberFrame,
            has_phrase(&words, "timber frame"),
        ),
        (
            Construction::SystemBuilt,
            has_phrase(&words, "system built"),
        ),
    ])
    .unwrap_or(Construction::Unknown);
    Wall {
        description: description.to_owned(),
        construction,
        insulation: insulation(&words),
        assumed: has_word(&words, "assumed"),
    }
}

/// What the walls say about uninsulated solid walls, the finding that the
/// solid-wall card rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolidWalls {
    /// At least one solid wall with no insulation.
    Uninsulated,
    /// No solid wall is described as uninsulated, but something could not be
    /// read: no walls at all, a construction we do not know, or a solid wall
    /// whose insulation is not stated. **Not** a negative.
    CannotTell,
    /// Every solid wall is partly insulated at best.
    PartlyInsulated,
    /// Every solid wall is insulated.
    Insulated,
    /// Every wall is read, and none is solid.
    NoneSolid,
}

impl SolidWalls {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Uninsulated => "uninsulated",
            Self::CannotTell => "cannot_tell",
            Self::PartlyInsulated => "partly_insulated",
            Self::Insulated => "insulated",
            Self::NoneSolid => "none_solid",
        }
    }
}

/// The verdict for a certificate's walls. Uninsulated solid walls win over
/// everything: one such wall is a finding however the others read.
pub fn solid_walls(walls: &[Wall]) -> SolidWalls {
    if walls
        .iter()
        .any(|w| w.construction == Construction::Solid && w.insulation == Insulation::None)
    {
        return SolidWalls::Uninsulated;
    }
    let unreadable = walls.is_empty()
        || walls.iter().any(|w| {
            w.construction == Construction::Unknown
                || (w.construction == Construction::Solid && w.insulation == Insulation::Unknown)
        });
    if unreadable {
        return SolidWalls::CannotTell;
    }
    let solid: Vec<&Wall> = walls
        .iter()
        .filter(|w| w.construction == Construction::Solid)
        .collect();
    if solid.is_empty() {
        SolidWalls::NoneSolid
    } else if solid.iter().all(|w| w.insulation == Insulation::Present) {
        SolidWalls::Insulated
    } else {
        SolidWalls::PartlyInsulated
    }
}

// -- Roofs ------------------------------------------------------------------

/// One roof, as the assessor described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roof {
    pub description: String,
    /// [`Unknown`](Insulation::Unknown) for a roof with another dwelling
    /// above: there is nothing to insulate, which
    /// [`Roof::other_dwelling_above`] says.
    pub insulation: Insulation,
    pub thickness_mm: Option<u16>,
    /// `(another dwelling above)` or `(other premises above)`.
    pub other_dwelling_above: bool,
    pub assumed: bool,
}

pub fn roof(description: &str) -> Roof {
    let words = words(description);
    let above = has_phrase(&words, "another dwelling above")
        || has_phrase(&words, "other premises above")
        || has_phrase(&words, "same dwelling above");
    Roof {
        description: description.to_owned(),
        insulation: if above {
            Insulation::Unknown
        } else {
            insulation(&words)
        },
        thickness_mm: thickness_mm(&words),
        other_dwelling_above: above,
        assumed: has_word(&words, "assumed"),
    }
}

// -- Glazing ----------------------------------------------------------------

/// What the window description says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glazing {
    Single,
    /// `partial`, `some` or `mostly` double glazed.
    Partial,
    /// Double, triple, secondary or high-performance glazing throughout.
    Multiple,
    Unknown,
}

impl Glazing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Partial => "partial_multiple",
            Self::Multiple => "multiple",
            Self::Unknown => "unknown",
        }
    }
}

pub fn glazing(description: &str) -> Glazing {
    let words = words(description);
    let partial = ["partial", "some", "mostly"]
        .iter()
        .any(|w| has_word(&words, w));
    let multiple = ["double", "triple", "secondary", "multiple"]
        .iter()
        .any(|w| has_word(&words, w))
        || has_phrase(&words, "high performance glazing");
    let single = has_word(&words, "single");
    // "Single glazed" next to "double" is a mixed window set, not a clean
    // read either way; "partial double glazing" is not "double glazing".
    only(&[
        (Glazing::Single, single && !multiple),
        (Glazing::Partial, partial && multiple && !single),
        (Glazing::Multiple, multiple && !partial && !single),
    ])
    .unwrap_or(Glazing::Unknown)
}

// -- Heating ----------------------------------------------------------------

/// The fuel of a main heating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fuel {
    MainsGas,
    Electricity,
    Oil,
    Lpg,
    /// Coal, anthracite, smokeless fuel, wood logs, pellets, chips, biomass.
    Solid,
    /// A community scheme: the fuel is the scheme's.
    Community,
    /// Not stated, or the description names several fuels.
    Unknown,
}

impl Fuel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MainsGas => "mains_gas",
            Self::Electricity => "electricity",
            Self::Oil => "oil",
            Self::Lpg => "lpg",
            Self::Solid => "solid_fuel",
            Self::Community => "community",
            Self::Unknown => "unknown",
        }
    }
}

/// One main heating system, as the assessor described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heating {
    pub description: String,
    pub fuel: Fuel,
    pub assumed: bool,
}

pub fn heating(description: &str) -> Heating {
    let words = words(description);
    let any = |list: &[&str]| list.iter().any(|w| has_word(&words, w));
    let fuel = only(&[
        (Fuel::MainsGas, has_phrase(&words, "mains gas")),
        (Fuel::Electricity, any(&["electric", "electricity"])),
        (Fuel::Oil, has_word(&words, "oil")),
        (Fuel::Lpg, has_word(&words, "lpg")),
        (
            Fuel::Solid,
            any(&[
                "coal",
                "anthracite",
                "smokeless",
                "wood",
                "pellets",
                "chips",
                "biomass",
                "mineral",
            ]),
        ),
        (Fuel::Community, has_word(&words, "community")),
    ])
    .unwrap_or(Fuel::Unknown);
    Heating {
        description: description.to_owned(),
        fuel,
        assumed: has_word(&words, "assumed"),
    }
}

// -- Floor area -------------------------------------------------------------

/// The total floor area in square metres, if the certificate states a usable
/// one: finite and above zero. (Some old certificates have none.)
pub fn floor_area(square_metres: Option<f64>) -> Option<f64> {
    square_metres.filter(|area| area.is_finite() && *area > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walls(descriptions: &[&str]) -> Vec<Wall> {
        descriptions.iter().map(|d| wall(d)).collect()
    }

    #[test]
    fn walls_are_read_from_the_registers_wording() {
        let w = wall("Solid brick, as built, no insulation (assumed)");
        assert_eq!(
            (w.construction, w.insulation, w.assumed),
            (Construction::Solid, Insulation::None, true)
        );
        let w = wall("Cavity wall, as built, insulated (assumed)");
        assert_eq!(
            (w.construction, w.insulation),
            (Construction::Cavity, Insulation::Present)
        );
        let w = wall("Cavity wall, filled cavity");
        assert_eq!(
            (w.construction, w.insulation, w.assumed),
            (Construction::Cavity, Insulation::Present, false)
        );
        let w = wall("Sandstone, with internal insulation");
        assert_eq!(
            (w.construction, w.insulation),
            (Construction::Solid, Insulation::Present)
        );
        let w = wall("Granite or whinstone, as built, no insulation (assumed)");
        assert_eq!(
            (w.construction, w.insulation),
            (Construction::Solid, Insulation::None)
        );
        let w = wall("Timber frame, as built, partial insulation (assumed)");
        assert_eq!(
            (w.construction, w.insulation),
            (Construction::TimberFrame, Insulation::Limited)
        );
        let w = wall("System built, as built, no insulation (assumed)");
        assert_eq!(w.construction, Construction::SystemBuilt);
        for text in [
            "Solid brick, partially insulated",
            "Solid brick, partly insulated",
            "Solid brick, as built, partial insulation (assumed)",
        ] {
            assert_eq!(wall(text).insulation, Insulation::Limited, "{text}");
        }
        let w = wall("SOLID BRICK, WITH EXTERNAL INSULATION");
        assert_eq!(
            (w.construction, w.insulation),
            (Construction::Solid, Insulation::Present)
        );
    }

    #[test]
    fn uninsulated_is_not_read_as_insulated() {
        let w = wall("Solid brick, uninsulated");
        assert_eq!(w.insulation, Insulation::None);
        let w = wall("Solid brick, without insulation");
        assert_eq!(w.insulation, Insulation::None);
    }

    #[test]
    fn what_cannot_be_read_is_unknown_not_a_negative() {
        // Welsh, a U-value only, a solid wall that does not say, and
        // contradictions.
        for text in [
            "Briciau solet, fel yr adeiladwyd, dim inswleiddio (rhagdybiaeth)",
            "Average thermal transmittance 0.18 W/m²K",
            "",
            "Park home wall, as built",
        ] {
            let w = wall(text);
            assert_eq!(w.construction, Construction::Unknown, "{text}");
            assert_eq!(w.insulation, Insulation::Unknown, "{text}");
        }
        assert_eq!(
            wall("Solid brick, as built").insulation,
            Insulation::Unknown
        );
        let both = wall("Solid brick, no insulation, insulated");
        assert_eq!(both.insulation, Insulation::Unknown);
        let two = wall("Solid brick, cavity wall, no insulation");
        assert_eq!(two.construction, Construction::Unknown);
    }

    #[test]
    fn the_solid_wall_verdict_never_turns_unreadable_into_none_solid() {
        use SolidWalls::*;
        let verdict = |d: &[&str]| solid_walls(&walls(d));
        assert_eq!(
            verdict(&["Solid brick, as built, no insulation (assumed)"]),
            Uninsulated
        );
        // One bad wall among readable ones.
        assert_eq!(
            verdict(&[
                "Cavity wall, filled cavity",
                "Solid brick, as built, no insulation (assumed)"
            ]),
            Uninsulated
        );
        assert_eq!(verdict(&[]), CannotTell);
        assert_eq!(
            verdict(&[
                "Cavity wall, filled cavity",
                "Average thermal transmittance 0.3 W/m²K"
            ]),
            CannotTell
        );
        assert_eq!(verdict(&["Solid brick, as built"]), CannotTell);
        assert_eq!(
            verdict(&["Cavity wall, as built, insulated (assumed)"]),
            NoneSolid
        );
        assert_eq!(
            verdict(&["Solid brick, with internal insulation"]),
            Insulated
        );
        assert_eq!(
            verdict(&[
                "Solid brick, with internal insulation",
                "Sandstone, as built, partial insulation (assumed)"
            ]),
            PartlyInsulated
        );
    }

    #[test]
    fn roofs() {
        let r = roof("Pitched, 100 mm loft insulation");
        assert_eq!(
            (r.insulation, r.thickness_mm),
            (Insulation::Present, Some(100))
        );
        let r = roof("Pitched, 270 mm loft insulation");
        assert_eq!(r.thickness_mm, Some(270));
        let r = roof("Pitched, no insulation (assumed)");
        assert_eq!((r.insulation, r.assumed), (Insulation::None, true));
        let r = roof("Flat, limited insulation");
        assert_eq!(r.insulation, Insulation::Limited);
        let r = roof("Roof room(s), insulated (assumed)");
        assert_eq!(r.insulation, Insulation::Present);
        let r = roof("(another dwelling above)");
        assert!(r.other_dwelling_above);
        assert_eq!(r.insulation, Insulation::Unknown);
        assert_eq!(
            roof("Average thermal transmittance 0.12 W/m²K").insulation,
            Insulation::Unknown
        );
        assert_eq!(roof("Pitched").insulation, Insulation::Unknown);
        // No loft insulation at all is not insulation.
        let r = roof("Pitched, 0 mm loft insulation");
        assert_eq!((r.insulation, r.thickness_mm), (Insulation::None, Some(0)));
        assert_eq!(
            roof("Pitched, 12 mm loft insulation").insulation,
            Insulation::Present
        );
    }

    #[test]
    fn glazing_descriptions() {
        assert_eq!(glazing("Fully double glazed"), Glazing::Multiple);
        assert_eq!(glazing("Full secondary glazing"), Glazing::Multiple);
        assert_eq!(glazing("High performance glazing"), Glazing::Multiple);
        assert_eq!(glazing("Triple glazed"), Glazing::Multiple);
        assert_eq!(glazing("Single glazed"), Glazing::Single);
        assert_eq!(glazing("Partial double glazing"), Glazing::Partial);
        assert_eq!(glazing("Mostly double glazing"), Glazing::Partial);
        assert_eq!(glazing("Some double glazing"), Glazing::Partial);
        // Mixed or unreadable.
        assert_eq!(glazing("Single and double glazed"), Glazing::Unknown);
        assert_eq!(glazing("Gwydrau dwbl llawn"), Glazing::Unknown);
        assert_eq!(glazing(""), Glazing::Unknown);
    }

    #[test]
    fn heating_fuels() {
        let fuel = |d: &str| heating(d).fuel;
        assert_eq!(fuel("Boiler and radiators, mains gas"), Fuel::MainsGas);
        assert_eq!(fuel("Boiler and radiators, electric"), Fuel::Electricity);
        assert_eq!(fuel("Electric storage heaters"), Fuel::Electricity);
        assert_eq!(
            fuel("Air source heat pump, radiators, electric"),
            Fuel::Electricity
        );
        assert_eq!(fuel("Boiler and radiators, oil"), Fuel::Oil);
        assert_eq!(fuel("Boiler and radiators, LPG"), Fuel::Lpg);
        assert_eq!(
            fuel("Room heaters, dual fuel (mineral and wood)"),
            Fuel::Solid
        );
        assert_eq!(fuel("Boiler and radiators, anthracite"), Fuel::Solid);
        assert_eq!(fuel("Community scheme"), Fuel::Community);
        // Not stated, two fuels, or another language.
        assert_eq!(fuel("Boiler and radiators"), Fuel::Unknown);
        assert_eq!(
            fuel("Boiler and radiators, mains gas, electric"),
            Fuel::Unknown
        );
        assert_eq!(
            fuel("Boeler a rheiddiaduron, nwy prif gyflenwad"),
            Fuel::Unknown
        );
        assert!(heating("No system present: electric heaters assumed").assumed);
    }

    #[test]
    fn floor_area_needs_a_usable_number() {
        assert_eq!(floor_area(Some(88.4)), Some(88.4));
        for bad in [
            Some(0.0),
            Some(-3.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            None,
        ] {
            assert_eq!(floor_area(bad), None);
        }
    }
}
