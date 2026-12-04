//! Theme presets, palette validation and colour remapping.
//!
//! Ported from `src/theme.py`.  The Python module owns 20 verified 6-digit hex
//! palettes; this module keeps the same names, order and values so settings
//! written by either implementation stay interchangeable.

use std::collections::HashMap;

use regex::Regex;

/// Default palette name (`DEFAULT_THEME` in the Python source).
pub const DEFAULT_THEME: &str = "Тёмная классика";

/// All 20 themes, in the exact insertion order of Python's `THEMES` dict.
pub const THEME_NAMES: [&str; 20] = [
    "Тёмная классика",
    "Тёмно-синяя",
    "Графит",
    "Светлая",
    "Серый металл",
    "Мятная",
    "Океан",
    "Фиолетовая",
    "Огненная",
    "Янтарь",
    "Монохром",
    "Высокий контраст",
    "Северное сияние",
    "Космос",
    "Пустыня",
    "Лес",
    "Неон",
    "Розовый закат",
    "Стальной",
    "Белый неон",
];

/// Keys that make up a complete palette (`PALETTE_KEYS` in Python).
pub const PALETTE_KEYS: [&str; 14] = [
    "BG",
    "SIDE",
    "SURFACE",
    "SURFACE_HI",
    "BORDER",
    "TEXT",
    "MUTED",
    "FAINT",
    "ACCENT",
    "ACCENT_SOFT",
    "SUCCESS",
    "WARN",
    "DANGER",
    "CYAN",
];

type PaletteValues = [(&'static str, &'static str); 14];

fn from_values(values: PaletteValues) -> HashMap<String, String> {
    values
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

/// Built-in palette for one known theme; unknown names get the default.
fn builtin_palette(name: &str) -> HashMap<String, String> {
    let values: PaletteValues = match name {
        "Тёмная классика" => [
            ("BG", "#07070B"),
            ("SIDE", "#0C0C12"),
            ("SURFACE", "#12121A"),
            ("SURFACE_HI", "#1A1A26"),
            ("BORDER", "#26263A"),
            ("TEXT", "#F5F5FA"),
            ("MUTED", "#9A9AB0"),
            ("FAINT", "#60607A"),
            ("ACCENT", "#8B7BFF"),
            ("ACCENT_SOFT", "#3D3578"),
            ("SUCCESS", "#34E0A8"),
            ("WARN", "#FFC94D"),
            ("DANGER", "#FF7A95"),
            ("CYAN", "#5CE0F0"),
        ],
        "Тёмно-синяя" => [
            ("BG", "#070B14"),
            ("SIDE", "#0B1220"),
            ("SURFACE", "#101A2C"),
            ("SURFACE_HI", "#172641"),
            ("BORDER", "#22365A"),
            ("TEXT", "#EAF2FF"),
            ("MUTED", "#91A7C8"),
            ("FAINT", "#5D7396"),
            ("ACCENT", "#4F8DF7"),
            ("ACCENT_SOFT", "#1E3B70"),
            ("SUCCESS", "#35D0A5"),
            ("WARN", "#F7C35B"),
            ("DANGER", "#FF7A90"),
            ("CYAN", "#56D3F5"),
        ],
        "Графит" => [
            ("BG", "#101012"),
            ("SIDE", "#17171A"),
            ("SURFACE", "#1E1E22"),
            ("SURFACE_HI", "#28282E"),
            ("BORDER", "#383840"),
            ("TEXT", "#EFEFF2"),
            ("MUTED", "#9A9AA5"),
            ("FAINT", "#6A6A74"),
            ("ACCENT", "#A0A0AD"),
            ("ACCENT_SOFT", "#44444E"),
            ("SUCCESS", "#69C9A8"),
            ("WARN", "#D8B46A"),
            ("DANGER", "#E0828F"),
            ("CYAN", "#88B7C8"),
        ],
        "Светлая" => [
            ("BG", "#F4F5F8"),
            ("SIDE", "#ECEEF3"),
            ("SURFACE", "#FFFFFF"),
            ("SURFACE_HI", "#F0F1F6"),
            ("BORDER", "#D5D8E2"),
            ("TEXT", "#171925"),
            ("MUTED", "#5E6474"),
            ("FAINT", "#949AAB"),
            ("ACCENT", "#5A50D8"),
            ("ACCENT_SOFT", "#D9D5FB"),
            ("SUCCESS", "#128A67"),
            ("WARN", "#B87608"),
            ("DANGER", "#C63653"),
            ("CYAN", "#1B7FA3"),
        ],
        "Серый металл" => [
            ("BG", "#E4E6EA"),
            ("SIDE", "#D7D9DF"),
            ("SURFACE", "#F7F8FA"),
            ("SURFACE_HI", "#E9EBF0"),
            ("BORDER", "#BFC3CD"),
            ("TEXT", "#20232B"),
            ("MUTED", "#606675"),
            ("FAINT", "#969BA8"),
            ("ACCENT", "#52607A"),
            ("ACCENT_SOFT", "#CFD5E2"),
            ("SUCCESS", "#18775F"),
            ("WARN", "#A16812"),
            ("DANGER", "#B24457"),
            ("CYAN", "#31778F"),
        ],
        "Мятная" => [
            ("BG", "#081413"),
            ("SIDE", "#0C1D1B"),
            ("SURFACE", "#102724"),
            ("SURFACE_HI", "#173530"),
            ("BORDER", "#245047"),
            ("TEXT", "#E8FFF9"),
            ("MUTED", "#8FBDB0"),
            ("FAINT", "#5A857A"),
            ("ACCENT", "#2DD4A0"),
            ("ACCENT_SOFT", "#174A3B"),
            ("SUCCESS", "#5BE6B0"),
            ("WARN", "#EBC56A"),
            ("DANGER", "#FF8098"),
            ("CYAN", "#54D8E8"),
        ],
        "Океан" => [
            ("BG", "#06131C"),
            ("SIDE", "#0A1D2A"),
            ("SURFACE", "#0E2738"),
            ("SURFACE_HI", "#15364B"),
            ("BORDER", "#20506B"),
            ("TEXT", "#E8F7FF"),
            ("MUTED", "#8FB7CC"),
            ("FAINT", "#5C849B"),
            ("ACCENT", "#22B8CF"),
            ("ACCENT_SOFT", "#155A68"),
            ("SUCCESS", "#3FD3A4"),
            ("WARN", "#F0C55E"),
            ("DANGER", "#FF7791"),
            ("CYAN", "#6EE7F5"),
        ],
        "Фиолетовая" => [
            ("BG", "#0D0816"),
            ("SIDE", "#150D22"),
            ("SURFACE", "#1C1130"),
            ("SURFACE_HI", "#291B42"),
            ("BORDER", "#3B285C"),
            ("TEXT", "#F6EEFF"),
            ("MUTED", "#B199CC"),
            ("FAINT", "#7E67A0"),
            ("ACCENT", "#A069F6"),
            ("ACCENT_SOFT", "#3E2568"),
            ("SUCCESS", "#43CEA4"),
            ("WARN", "#F3C15A"),
            ("DANGER", "#FF7896"),
            ("CYAN", "#5FC8F0"),
        ],
        "Огненная" => [
            ("BG", "#160B0B"),
            ("SIDE", "#220F0F"),
            ("SURFACE", "#2E1515"),
            ("SURFACE_HI", "#3E1E1E"),
            ("BORDER", "#5A2B2B"),
            ("TEXT", "#FFF1EE"),
            ("MUTED", "#C79A94"),
            ("FAINT", "#906A66"),
            ("ACCENT", "#FF6B57"),
            ("ACCENT_SOFT", "#6B2A24"),
            ("SUCCESS", "#63CFA2"),
            ("WARN", "#FFC95E"),
            ("DANGER", "#FF5C7A"),
            ("CYAN", "#62C3D8"),
        ],
        "Янтарь" => [
            ("BG", "#14100A"),
            ("SIDE", "#1D170E"),
            ("SURFACE", "#282013"),
            ("SURFACE_HI", "#372B1A"),
            ("BORDER", "#503D24"),
            ("TEXT", "#FFF6E4"),
            ("MUTED", "#C6AE86"),
            ("FAINT", "#8E7857"),
            ("ACCENT", "#F0A93B"),
            ("ACCENT_SOFT", "#6A4818"),
            ("SUCCESS", "#5BC49B"),
            ("WARN", "#FFD166"),
            ("DANGER", "#F27482"),
            ("CYAN", "#64BDD4"),
        ],
        "Монохром" => [
            ("BG", "#0A0A0A"),
            ("SIDE", "#111111"),
            ("SURFACE", "#181818"),
            ("SURFACE_HI", "#222222"),
            ("BORDER", "#333333"),
            ("TEXT", "#FFFFFF"),
            ("MUTED", "#AAAAAA"),
            ("FAINT", "#777777"),
            ("ACCENT", "#FFFFFF"),
            ("ACCENT_SOFT", "#444444"),
            ("SUCCESS", "#CCCCCC"),
            ("WARN", "#EEEEEE"),
            ("DANGER", "#999999"),
            ("CYAN", "#DDDDDD"),
        ],
        "Высокий контраст" => [
            ("BG", "#000000"),
            ("SIDE", "#050505"),
            ("SURFACE", "#0A0A0A"),
            ("SURFACE_HI", "#161616"),
            ("BORDER", "#FFFF00"),
            ("TEXT", "#FFFFFF"),
            ("MUTED", "#E0E0E0"),
            ("FAINT", "#B0B0B0"),
            ("ACCENT", "#FFFF00"),
            ("ACCENT_SOFT", "#5A5A00"),
            ("SUCCESS", "#00FF88"),
            ("WARN", "#FFCC00"),
            ("DANGER", "#FF4D6D"),
            ("CYAN", "#00E5FF"),
        ],
        "Северное сияние" => [
            ("BG", "#050D12"),
            ("SIDE", "#0A1820"),
            ("SURFACE", "#0F2530"),
            ("SURFACE_HI", "#163545"),
            ("BORDER", "#245869"),
            ("TEXT", "#E9FDFF"),
            ("MUTED", "#8FBCC9"),
            ("FAINT", "#5A8796"),
            ("ACCENT", "#35E0C8"),
            ("ACCENT_SOFT", "#145B56"),
            ("SUCCESS", "#41D69E"),
            ("WARN", "#F2C25E"),
            ("DANGER", "#FF7B93"),
            ("CYAN", "#54E0FF"),
        ],
        "Космос" => [
            ("BG", "#080611"),
            ("SIDE", "#100C1F"),
            ("SURFACE", "#181230"),
            ("SURFACE_HI", "#241B44"),
            ("BORDER", "#37295D"),
            ("TEXT", "#F3EDFF"),
            ("MUTED", "#A99BC8"),
            ("FAINT", "#75679A"),
            ("ACCENT", "#7C5CFF"),
            ("ACCENT_SOFT", "#34246B"),
            ("SUCCESS", "#43D6AE"),
            ("WARN", "#F3BE63"),
            ("DANGER", "#FF759B"),
            ("CYAN", "#62C8FF"),
        ],
        "Пустыня" => [
            ("BG", "#14100B"),
            ("SIDE", "#1E1710"),
            ("SURFACE", "#2A2016"),
            ("SURFACE_HI", "#382B1D"),
            ("BORDER", "#533E28"),
            ("TEXT", "#FFF6E8"),
            ("MUTED", "#CDB593"),
            ("FAINT", "#92795A"),
            ("ACCENT", "#E0A55A"),
            ("ACCENT_SOFT", "#68461F"),
            ("SUCCESS", "#6EC59A"),
            ("WARN", "#FFD07A"),
            ("DANGER", "#F4807E"),
            ("CYAN", "#6DBFC9"),
        ],
        "Лес" => [
            ("BG", "#080F0B"),
            ("SIDE", "#0E1A12"),
            ("SURFACE", "#14261A"),
            ("SURFACE_HI", "#1D3524"),
            ("BORDER", "#2C5036"),
            ("TEXT", "#EDFFF0"),
            ("MUTED", "#96BD9E"),
            ("FAINT", "#61856A"),
            ("ACCENT", "#67D58A"),
            ("ACCENT_SOFT", "#1C5632"),
            ("SUCCESS", "#59E0A1"),
            ("WARN", "#E7C569"),
            ("DANGER", "#FF8195"),
            ("CYAN", "#68D5D0"),
        ],
        "Неон" => [
            ("BG", "#0A0710"),
            ("SIDE", "#110B1B"),
            ("SURFACE", "#191028"),
            ("SURFACE_HI", "#25183B"),
            ("BORDER", "#3A2559"),
            ("TEXT", "#FFF0FF"),
            ("MUTED", "#C4A5D6"),
            ("FAINT", "#8B6FA3"),
            ("ACCENT", "#FF4FD8"),
            ("ACCENT_SOFT", "#702060"),
            ("SUCCESS", "#4FE0B0"),
            ("WARN", "#FFD15C"),
            ("DANGER", "#FF5B7D"),
            ("CYAN", "#54E5FF"),
        ],
        "Розовый закат" => [
            ("BG", "#150C12"),
            ("SIDE", "#201019"),
            ("SURFACE", "#2C1622"),
            ("SURFACE_HI", "#3C1E2E"),
            ("BORDER", "#5A2D43"),
            ("TEXT", "#FFF1F6"),
            ("MUTED", "#D3A7BB"),
            ("FAINT", "#9A7186"),
            ("ACCENT", "#FF8FA8"),
            ("ACCENT_SOFT", "#743349"),
            ("SUCCESS", "#66CBA1"),
            ("WARN", "#FFC978"),
            ("DANGER", "#FF6B7E"),
            ("CYAN", "#7CC9DF"),
        ],
        "Стальной" => [
            ("BG", "#0B0E12"),
            ("SIDE", "#11161C"),
            ("SURFACE", "#182028"),
            ("SURFACE_HI", "#222D38"),
            ("BORDER", "#33424F"),
            ("TEXT", "#EDF3F8"),
            ("MUTED", "#97A9B7"),
            ("FAINT", "#697B89"),
            ("ACCENT", "#8FB8D6"),
            ("ACCENT_SOFT", "#324C61"),
            ("SUCCESS", "#58C6A2"),
            ("WARN", "#E8BC6C"),
            ("DANGER", "#E87E8D"),
            ("CYAN", "#7BD2E8"),
        ],
        "Белый неон" => [
            ("BG", "#F7F8FC"),
            ("SIDE", "#EFF1F8"),
            ("SURFACE", "#FFFFFF"),
            ("SURFACE_HI", "#F1F3FA"),
            ("BORDER", "#D7DBEA"),
            ("TEXT", "#16182A"),
            ("MUTED", "#5D6478"),
            ("FAINT", "#959BAD"),
            ("ACCENT", "#4F46E5"),
            ("ACCENT_SOFT", "#DCD9FA"),
            ("SUCCESS", "#128A67"),
            ("WARN", "#B27608"),
            ("DANGER", "#C83A55"),
            ("CYAN", "#167C9E"),
        ],
        _ => return builtin_palette(DEFAULT_THEME),
    };
    from_values(values)
}

/// Return a verified palette: unknown names fall back to the default and only
/// valid `#rrggbb` custom values are installed (trimmed, like Python).
pub fn normalize_palette(
    name: &str,
    custom: Option<&HashMap<String, String>>,
) -> HashMap<String, String> {
    let mut palette = builtin_palette(name);
    let hex = Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap();
    if let Some(custom) = custom {
        for key in PALETTE_KEYS {
            if let Some(value) = custom.get(key) {
                let trimmed = value.trim();
                if hex.is_match(trimmed) {
                    palette.insert(key.to_string(), trimmed.to_string());
                }
            }
        }
    }
    palette
}

/// Map every changed old colour literal to its new value (`color_mapping`).
pub fn color_mapping(
    old: &HashMap<String, String>,
    new: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut mapping = HashMap::new();
    for key in PALETTE_KEYS {
        let before = old.get(key).map(String::as_str).unwrap_or("");
        let after = new.get(key).map(String::as_str).unwrap_or("");
        if before.to_lowercase() != after.to_lowercase() {
            mapping.insert(before.to_lowercase(), after.to_string());
        }
    }
    mapping
}

fn rgb(color: &str) -> Option<(u8, u8, u8)> {
    let hex = color.trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    Some((
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
    ))
}

/// Python's `round()` is half-to-even; `f64::round` is half-away-from-zero.
fn py_round(value: f64) -> i64 {
    let floor = value.floor();
    let diff = value - floor;
    if diff > 0.5 {
        floor as i64 + 1
    } else if diff < 0.5 {
        floor as i64
    } else if (floor as i64) % 2 == 0 {
        floor as i64
    } else {
        floor as i64 + 1
    }
}

/// Blend two `#rrggbb` colours exactly like `main.mix` in the Python app.
pub fn mix(a: &str, b: &str, t: f64) -> Option<String> {
    let (ra, ga, ba) = rgb(a)?;
    let (rb, gb, bb) = rgb(b)?;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        py_round(ra as f64 + (rb as f64 - ra as f64) * t),
        py_round(ga as f64 + (gb as f64 - ga as f64) * t),
        py_round(ba as f64 + (bb as f64 - ba as f64) * t),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twenty_theme_names_match_python_order() {
        assert_eq!(THEME_NAMES.len(), 20);
        assert_eq!(THEME_NAMES[0], DEFAULT_THEME);
        assert_eq!(THEME_NAMES[19], "Белый неон");
        let mut unique: HashMap<&str, ()> = HashMap::new();
        for name in THEME_NAMES {
            assert!(unique.insert(name, ()).is_none(), "duplicate theme {name}");
        }
    }

    #[test]
    fn every_palette_has_all_required_keys() {
        let hex = Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap();
        for name in THEME_NAMES {
            let palette = normalize_palette(name, None);
            assert_eq!(palette.len(), PALETTE_KEYS.len(), "palette {name}");
            for key in PALETTE_KEYS {
                let value = palette
                    .get(key)
                    .unwrap_or_else(|| panic!("{name}/{key} missing"));
                assert!(hex.is_match(value), "{name}/{key}={value}");
            }
        }
    }

    #[test]
    fn unknown_name_falls_back_to_default_palette() {
        assert_eq!(
            normalize_palette("_no_such_theme_", None),
            normalize_palette(DEFAULT_THEME, None)
        );
        assert_eq!(
            normalize_palette("", None)["ACCENT"],
            normalize_palette(DEFAULT_THEME, None)["ACCENT"]
        );
    }

    #[test]
    fn custom_palette_only_accepts_trimmed_valid_hex() {
        let mut custom = HashMap::new();
        custom.insert("BG".to_string(), "  #123abc  ".to_string());
        custom.insert("TEXT".to_string(), "#12345".to_string());
        custom.insert("ACCENT".to_string(), "red".to_string());
        let palette = normalize_palette(DEFAULT_THEME, Some(&custom));
        assert_eq!(palette["BG"], "#123abc");
        assert_ne!(palette["TEXT"], "#12345");
        assert_ne!(palette["ACCENT"], "red");
        assert_eq!(palette.len(), PALETTE_KEYS.len());
    }

    #[test]
    fn color_mapping_is_reversible_on_changed_keys() {
        let old = normalize_palette("Тёмная классика", None);
        let new = normalize_palette("Тёмно-синяя", None);
        let mapping = color_mapping(&old, &new);
        assert!(!mapping.is_empty());
        for key in PALETTE_KEYS {
            let before = old[key].to_lowercase();
            let after = &new[key];
            if before != after.to_lowercase() {
                assert_eq!(
                    mapping.get(&before).map(String::as_str),
                    Some(after.as_str()),
                    "mapping for key {key}",
                );
            }
        }
        // Unchanged palettes produce no mapping at all.
        assert!(color_mapping(&old, &old).is_empty());
    }

    #[test]
    fn mix_matches_python_half_even_rounding() {
        assert_eq!(mix("#000000", "#ffffff", 0.5).as_deref(), Some("#808080"));
        assert_eq!(mix("#000000", "#ffffff", 0.25).as_deref(), Some("#404040"));
        assert_eq!(mix("#ff0000", "#0000ff", 0.5).as_deref(), Some("#800080"));
        assert_eq!(mix("oops", "#ffffff", 0.5), None);
    }
}
