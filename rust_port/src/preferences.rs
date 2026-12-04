//! Validated preference store, ported from `src/preferences.py`.
//!
//! Every value has a safe default and a strict type/range.  A damaged or
//! hand-edited settings file can never crash the UI: invalid values are
//! silently dropped and unknown keys are discarded.

use std::collections::BTreeMap;

use serde_json::{json, Value};

/// Number of keys in `DEFAULTS` (kept as a compile-time contract).
pub const PREF_COUNT: usize = 58;

/// Integer ranges from Python's `LIMITS`; keys not listed use a wide range.
const LIMITS: [(&str, i64, i64); 11] = [
    ("scroll_step", 24, 240),
    ("scroll_duration", 0, 600),
    ("tooltip_delay", 0, 2000),
    ("backup_retention", 1, 50),
    ("save_age_days", 0, 365),
    ("refresh_interval_s", 15, 900),
    ("recent_limit", 1, 30),
    ("order_history_limit", 1, 100),
    ("log_tail_lines", 10, 500),
    ("mod_scan_debounce_ms", 0, 2000),
    ("toast_ms", 1200, 20000),
];

/// Enum values from Python's `CHOICES`.
const CHOICES: [(&str, &[&str]); 4] = [
    ("mod_sort", &["priority", "name", "category"]),
    ("plugin_sort", &["file", "name"]),
    ("money_format", &["space", "raw"]),
    ("overlay_hotkey", &["F8", "F7", "F6", "F9", "Ctrl+R"]),
];

/// Exact copy of Python's `DEFAULTS` dict.
pub fn defaults() -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("ui_scale".to_string(), json!(1.0)),
        ("hide_glows".to_string(), json!(false)),
        ("instant_buttons".to_string(), json!(false)),
        ("reduce_motion".to_string(), json!(false)),
        ("instant_scroll".to_string(), json!(false)),
        ("scroll_step".to_string(), json!(96)),
        ("scroll_duration".to_string(), json!(240)),
        ("keyboard_shortcuts".to_string(), json!(true)),
        ("always_on_top".to_string(), json!(false)),
        ("remember_geometry".to_string(), json!(true)),
        ("remember_tab".to_string(), json!(false)),
        ("remember_profile".to_string(), json!(false)),
        ("status_clock".to_string(), json!(false)),
        ("show_tips".to_string(), json!(true)),
        ("accent_nav".to_string(), json!(true)),
        ("compact_cards".to_string(), json!(false)),
        ("tooltip_delay".to_string(), json!(400)),
        ("auto_load_save".to_string(), json!(false)),
        ("toast_ms".to_string(), json!(4600)),
        ("toast_top".to_string(), json!(false)),
        ("confirm_edits".to_string(), json!(false)),
        ("backup_retention".to_string(), json!(10)),
        ("log_on_start".to_string(), json!(false)),
        ("version_on_start".to_string(), json!(false)),
        ("game_running_warning".to_string(), json!(true)),
        ("save_age_days".to_string(), json!(0)),
        ("auto_refresh".to_string(), json!(false)),
        ("refresh_interval_s".to_string(), json!(60)),
        ("mod_sort".to_string(), json!("priority")),
        ("mod_active_only".to_string(), json!(false)),
        ("mod_conflicts_only".to_string(), json!(false)),
        ("mod_show_version".to_string(), json!(true)),
        ("plugin_sort".to_string(), json!("file")),
        ("plugin_enabled_first".to_string(), json!(false)),
        ("plugin_show_size".to_string(), json!(true)),
        ("trailer_damaged_only".to_string(), json!(false)),
        ("recent_limit".to_string(), json!(8)),
        ("order_history_limit".to_string(), json!(20)),
        ("money_format".to_string(), json!("space")),
        ("money_quick".to_string(), json!(true)),
        ("skill_presets".to_string(), json!(true)),
        ("graphics_custom".to_string(), json!(true)),
        ("overlay_custom_cities".to_string(), json!(false)),
        ("overlay_history".to_string(), json!(true)),
        ("overlay_hotkey".to_string(), json!("F8")),
        ("order_auto_match".to_string(), json!(true)),
        ("log_tail_lines".to_string(), json!(200)),
        ("mod_scan_debounce_ms".to_string(), json!(320)),
        ("save_cache".to_string(), json!(true)),
        ("catalog_cache".to_string(), json!(true)),
        ("low_memory".to_string(), json!(false)),
        ("copy_diagnostics".to_string(), json!(true)),
        ("backup_browser".to_string(), json!(true)),
        ("profile_backup".to_string(), json!(true)),
        ("config_backup".to_string(), json!(true)),
        ("quick_folders".to_string(), json!(true)),
        ("crash_log_button".to_string(), json!(true)),
        ("sound_notifications".to_string(), json!(false)),
    ])
}

fn limit_for(key: &str) -> (i64, i64) {
    LIMITS
        .iter()
        .find(|(name, _, _)| *name == key)
        .map(|(_, low, high)| (*low, *high))
        .unwrap_or((-1_000_000_000, 1_000_000_000))
}

fn choice_allows(key: &str, value: &str) -> bool {
    match CHOICES.iter().find(|(name, _)| *name == key) {
        Some((_, allowed)) => allowed.contains(&value),
        None => true, // Python: CHOICES.get(key, (value,))
    }
}

/// Return a complete preference map with only verified values.
///
/// Unknown input keys are dropped, exactly like Python's loop over `DEFAULTS`.
pub fn normalize_preferences(input: BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    let base = defaults();
    let mut result = base.clone();
    for (key, default) in &base {
        let Some(value) = input.get(key) else {
            continue;
        };
        if default.is_boolean() {
            if let Value::Bool(flag) = value {
                result.insert(key.clone(), json!(*flag));
            }
        } else if default.is_i64() || default.is_u64() {
            // Python rejects bools (a bool is an int subclass there) and floats.
            if let Some(number) = value.as_i64() {
                let (low, high) = limit_for(key);
                result.insert(key.clone(), json!(number.clamp(low, high)));
            }
        } else if default.is_f64() {
            if let Some(number) = value.as_f64() {
                let (low, high) = if key == "ui_scale" {
                    (0.8, 1.3)
                } else {
                    (0.1, 10.0)
                };
                result.insert(key.clone(), json!(number.clamp(low, high)));
            }
        } else if let Value::String(text) = value {
            if choice_allows(key, text) {
                result.insert(key.clone(), json!(text));
            }
        }
    }
    result
}

/// Safe preference read; never raises for an unknown key or wrong type.
pub fn pref_bool(map: &BTreeMap<String, Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Safe numeric preference read (`as_f64` also accepts integer JSON values).
pub fn pref_f64(map: &BTreeMap<String, Value>, key: &str, default: f64) -> f64 {
    map.get(key).and_then(Value::as_f64).unwrap_or(default)
}

/// Safe string preference read.
pub fn pref_string(map: &BTreeMap<String, Value>, key: &str, default: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_exactly_58_keys() {
        let prefs = defaults();
        assert_eq!(PREF_COUNT, 58);
        assert_eq!(prefs.len(), PREF_COUNT);
        assert_eq!(prefs["ui_scale"], json!(1.0));
        assert_eq!(prefs["toast_ms"], json!(4600));
        assert_eq!(prefs["mod_sort"], json!("priority"));
        assert_eq!(prefs["sound_notifications"], json!(false));
        assert_eq!(prefs["overlay_hotkey"], json!("F8"));
    }

    #[test]
    fn normalize_returns_a_complete_map() {
        let prefs = normalize_preferences(BTreeMap::new());
        assert_eq!(prefs.len(), PREF_COUNT);
        assert_eq!(prefs, defaults());
    }

    #[test]
    fn invalid_ui_scale_is_clamped_like_python() {
        for (raw, expected) in [(5.0, 1.3), (0.1, 0.8), (-4.0, 0.8), (1.05, 1.05)] {
            let mut input = BTreeMap::new();
            input.insert("ui_scale".to_string(), json!(raw));
            let prefs = normalize_preferences(input);
            assert_eq!(pref_f64(&prefs, "ui_scale", 1.0), expected, "raw={raw}");
            assert!(prefs["ui_scale"].is_f64());
        }
        // Booleans are not floats in Python either.
        let mut input = BTreeMap::new();
        input.insert("ui_scale".to_string(), json!(true));
        assert_eq!(
            pref_f64(&normalize_preferences(input), "ui_scale", 1.0),
            1.0
        );
    }

    #[test]
    fn unknown_keys_are_dropped_exactly_as_in_python() {
        let mut input = BTreeMap::new();
        input.insert("totally_unknown".to_string(), json!("keep me"));
        input.insert("hide_glows".to_string(), json!(true));
        let prefs = normalize_preferences(input);
        assert!(!prefs.contains_key("totally_unknown"));
        assert_eq!(prefs.len(), PREF_COUNT);
        assert!(pref_bool(&prefs, "hide_glows", false));
    }

    #[test]
    fn wrong_types_are_rejected_and_ints_are_clamped() {
        let mut input = BTreeMap::new();
        input.insert("hide_glows".to_string(), json!("yes"));
        input.insert("scroll_step".to_string(), json!(12.5));
        input.insert("backup_retention".to_string(), json!(999));
        input.insert("toast_ms".to_string(), json!(5));
        input.insert("mod_sort".to_string(), json!("bogus"));
        let prefs = normalize_preferences(input);
        assert!(!pref_bool(&prefs, "hide_glows", false));
        assert_eq!(prefs["scroll_step"], json!(96));
        assert_eq!(prefs["backup_retention"], json!(50));
        assert_eq!(prefs["toast_ms"], json!(1200));
        assert_eq!(pref_string(&prefs, "mod_sort", "x"), "priority");
    }

    #[test]
    fn booleans_are_not_accepted_as_integers() {
        let mut input = BTreeMap::new();
        input.insert("recent_limit".to_string(), json!(true));
        assert_eq!(normalize_preferences(input)["recent_limit"], json!(8));
    }

    #[test]
    fn enum_choices_and_helpers_behave() {
        let mut input = BTreeMap::new();
        input.insert("mod_sort".to_string(), json!("category"));
        input.insert("money_format".to_string(), json!("raw"));
        input.insert("overlay_hotkey".to_string(), json!("Ctrl+R"));
        let prefs = normalize_preferences(input);
        assert_eq!(pref_string(&prefs, "mod_sort", "x"), "category");
        assert_eq!(pref_string(&prefs, "money_format", "x"), "raw");
        assert_eq!(pref_string(&prefs, "overlay_hotkey", "x"), "Ctrl+R");
        assert!(pref_bool(&prefs, "not_a_key", true));
        assert_eq!(pref_f64(&prefs, "not_a_key", 2.5), 2.5);
        assert_eq!(pref_string(&prefs, "not_a_key", "fallback"), "fallback");
    }
}
