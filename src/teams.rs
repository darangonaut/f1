//! Team colours for the season strip and result swatches.
//!
//! Keyed by Jolpica `constructor_id`. Engine-suffixed historic ids
//! (`lotus-climax`, `brabham-repco`, `cooper-maserati`…) fall back to the
//! chassis name before the dash. Unknown teams get a neutral grey.

const COLOURS: &[(&str, &str)] = &[
    // current grid
    ("mercedes", "#00A19C"),
    ("ferrari", "#DC0000"),
    ("mclaren", "#FF8000"),
    ("red_bull", "#2B4FD8"),
    ("williams", "#64C4FF"),
    ("aston_martin", "#00594F"),
    ("alpine", "#0093CC"),
    ("haas", "#9EA3A8"),
    ("rb", "#6692FF"),
    ("audi", "#8A1D2C"),
    ("sauber", "#52E252"),
    ("cadillac", "#3A3A3A"),
    // recent history
    ("alphatauri", "#20394C"),
    ("toro_rosso", "#1E3D8F"),
    ("racing_point", "#F596C8"),
    ("force_india", "#F596C8"),
    ("alfa", "#9B1B30"),
    ("renault", "#FFD100"),
    ("lotus_f1", "#B8A15A"),
    ("brawn", "#B8E000"),
    ("bmw_sauber", "#4F7CAC"),
    ("toyota", "#E4572E"),
    ("honda", "#B5B5B5"),
    ("jordan", "#F5C400"),
    ("stewart", "#E8E8E8"),
    ("benetton", "#19A974"),
    ("ligier", "#3D7DD8"),
    ("tyrrell", "#1A3C8F"),
    // classic era
    ("team_lotus", "#1F6B3A"),
    ("lotus", "#1F6B3A"),
    ("brabham", "#7D8FA8"),
    ("brm", "#4A5A2E"),
    ("cooper", "#2E5E3E"),
    ("vanwall", "#1E5A3A"),
    ("matra", "#1C4FA0"),
    ("maserati", "#C0392B"),
    ("march", "#E67E22"),
    ("wolf", "#5C4033"),
    ("watson", "#8E8E8E"),
    ("shadow", "#2C2C2C"),
    ("hesketh", "#D8D8D8"),
    ("penske", "#C0392B"),
    ("porsche", "#A89B6C"),
    ("eagle", "#1F3A93"),
];

pub const NEUTRAL: &str = "#B0B4B9";

pub fn colour(constructor_id: &str) -> &'static str {
    let id = constructor_id.trim();
    let lookup = |key: &str| COLOURS.iter().find(|(k, _)| *k == key).map(|(_, c)| *c);
    lookup(id)
        .or_else(|| id.split('-').next().and_then(lookup))
        .unwrap_or(NEUTRAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_suffix_falls_back_to_chassis() {
        assert_eq!(colour("lotus-climax"), colour("lotus"));
        assert_eq!(colour("brabham-repco"), colour("brabham"));
        assert_eq!(colour("mercedes"), "#00A19C");
        assert_eq!(colour("kurtis_kraft"), NEUTRAL);
        assert_eq!(colour(""), NEUTRAL);
    }
}
