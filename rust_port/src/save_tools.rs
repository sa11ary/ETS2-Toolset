//! Safe, key-based edits for plaintext ETS2/ATS `game.sii`.
//!
//! Faithful port of the pure logic in `src/save_tools.py`: money/XP parsing,
//! level thresholds, skills and the two known crash-risk repairs.  As in the
//! Python original, edits are text-only and never create SII keys.  Unlike the
//! original `_sanitized_number`, empty or malformed money input is a no-op
//! instead of silently writing `0`.

use crate::sii;
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};

const NUMBER: &str = r"-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?";
const MAX_MONEY_AS_F64: f64 = 9_223_372_036_854_775_808.0; // 2^63

pub const MAX_MONEY: i64 = i64::MAX;
pub const MAX_LEVEL: i64 = 151;
pub const MAX_SKILL: i64 = 6;
pub const MAX_ADR: i64 = 7;

/// Truck skill ranks; ADR is a separate 0..7 bit mask.
pub const SKILL_KEYS: [&str; 5] = ["long_dist", "heavy", "fragile", "urgent", "mechanical"];
/// Exact Russian labels from the game skill screen (ADR included).
pub const SKILL_LABELS: [(&str, &str); 6] = [
    ("long_dist", "Дальние дистанции"),
    ("heavy", "Дорогостоящий груз"),
    ("fragile", "Хрупкий груз"),
    ("urgent", "Срочные заказы"),
    ("mechanical", "Эко-вождение"),
    ("adr", "Опасные грузы"),
];

/// Coach/bus skills: a separate table with three ranks each.
pub const BUS_SKILL_KEYS: [&str; 6] = [
    "long_duty",
    "tight_schedule",
    "satisfaction_decrease",
    "low_acceleration",
    "satisfaction_increase",
    "bus_ecodriving",
];
/// SCS never published Russian strings for these in ATS locale.scs.
pub const BUS_SKILL_LABELS: [(&str, &str); 6] = [
    ("long_duty", "Longer Duties"),
    ("tight_schedule", "Demanding Timetables"),
    ("satisfaction_decrease", "Premium Service"),
    ("low_acceleration", "Cushioned Journey"),
    ("satisfaction_increase", "Passenger Favourite"),
    ("bus_ecodriving", "Ecodriving"),
];

/// `level_xp[i]` is XP needed to advance FROM level i+1 TO level i+2.
pub const LEVEL_XP_STEPS: [i64; 30] = [
    200, 500, 700, 900, 1100, 1300, 1500, 1700, 1900, 2100, 2300, 2500, 2700, 2900, 3100, 3300,
    3500, 3700, 4000, 4300, 4600, 4900, 5200, 5500, 5800, 6100, 6400, 6700, 7000, 7300,
];

fn anchored(pattern: &str) -> Regex {
    Regex::new(pattern).expect("hard-coded save regex must compile")
}

pub fn split_lines_keepends(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            lines.push(&text[start..=i]);
            start = i + 1;
            i += 1;
        } else if bytes[i] == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                lines.push(&text[start..=i + 1]);
                start = i + 2;
                i += 2;
            } else {
                lines.push(&text[start..=i]);
                start = i + 1;
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn owned_lines(text: &str) -> Vec<String> {
    split_lines_keepends(text)
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

fn line_content_and_eol(line: &str) -> (&str, &str) {
    if let Some(rest) = line.strip_suffix("\r\n") {
        (rest, "\r\n")
    } else if let Some(rest) = line.strip_suffix('\n') {
        (rest, "\n")
    } else if let Some(rest) = line.strip_suffix('\r') {
        (rest, "\r")
    } else {
        (line, "")
    }
}

/// Python's `int(re.search(r"-?\d+", ...).group(0))` with a default fallback.
fn clean_int(value: &str, default: i64) -> i64 {
    let text = value.trim().replace(',', "").replace('\u{a0}', "");
    anchored(r"-?\d+")
        .find(&text)
        .and_then(|m| m.as_str().parse::<i64>().ok())
        .unwrap_or(default)
}

/// Python's `round()` uses banker's rounding; `f64::round` does not.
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

/// `_sanitized_number`: return a plain SII number or nothing (never `"0"`).
fn sanitized_number(value: &str) -> Option<String> {
    let text = value.trim().replace(',', "").replace('\u{a0}', "");
    if anchored(&format!("^{}$", NUMBER)).is_match(&text) {
        Some(text)
    } else {
        None
    }
}

/// All labels as a lookup table, for UI code that indexes by key.
pub fn skill_labels() -> HashMap<&'static str, &'static str> {
    SKILL_LABELS.iter().copied().collect()
}

/// Bus labels as a lookup table.
pub fn bus_skill_labels() -> HashMap<&'static str, &'static str> {
    BUS_SKILL_LABELS.iter().copied().collect()
}

/// Keys, labels and rank caps for the active career mode.
///
/// Car mode intentionally exposes no editable skill keys.  Unknown modes fall
/// back to the truck table, as in Python.
pub fn skills_for_mode(
    mode: &str,
) -> (
    Vec<&'static str>,
    Vec<(&'static str, &'static str)>,
    Vec<(&'static str, i64)>,
) {
    match mode {
        "bus" => (
            BUS_SKILL_KEYS.to_vec(),
            BUS_SKILL_LABELS.to_vec(),
            BUS_SKILL_KEYS.iter().map(|key| (*key, 3)).collect(),
        ),
        "car" => (Vec::new(), Vec::new(), Vec::new()),
        _ => {
            let mut keys = SKILL_KEYS.to_vec();
            keys.push("adr");
            (
                keys,
                SKILL_LABELS.to_vec(),
                SKILL_KEYS
                    .iter()
                    .map(|key| (*key, MAX_SKILL))
                    .chain(std::iter::once(("adr", MAX_ADR)))
                    .collect(),
            )
        }
    }
}

/// Maximum allowed rank for one skill key.
pub fn skill_cap(key: &str) -> i64 {
    if key == "adr" {
        MAX_ADR
    } else if BUS_SKILL_KEYS.contains(&key) {
        3
    } else {
        MAX_SKILL
    }
}

/// Parse a money field, including colloquial `1кк` / `1kk` amounts.
///
/// Blank, malformed, negative or out-of-range input returns `None` so the UI
/// never turns an empty placeholder into a real `money_account: 0` edit.
pub fn parse_money_input(value: &str) -> Option<i64> {
    let mut text = value.trim().replace('\u{a0}', "").replace(' ', "");
    text = text.replace('\'', "").to_lowercase();
    if text.is_empty() {
        return None;
    }

    let mut multiplier: i64 = 1;
    if ["кк", "kk", "м", "m"]
        .iter()
        .any(|suffix| text.ends_with(suffix))
    {
        multiplier = 1_000_000;
        for suffix in ["кк", "kk", "м", "m"] {
            if text.ends_with(suffix) {
                text.truncate(text.len() - suffix.len());
                break;
            }
        }
    } else if text.ends_with('к') || text.ends_with('k') {
        multiplier = 1_000;
        text.pop();
    }
    if text.is_empty() {
        return None;
    }

    // Comma is a thousands separator only when it precedes exactly 3 digits.
    if anchored(r"^-?\d{1,3}(?:,\d{3})+$").is_match(&text) {
        text = text.replace(',', "");
    } else {
        text = text.replace(',', ".");
    }
    if !anchored(r"^-?\d+(?:\.\d+)?$").is_match(&text) {
        return None;
    }

    // Integer-only input is parsed exactly so i64::MAX itself stays valid;
    // decimal input follows Python's float + round() path.
    if !text.contains('.') {
        let base = text.parse::<i128>().ok()?;
        let amount = base.checked_mul(multiplier as i128)?;
        if amount < 0 || amount > MAX_MONEY as i128 {
            return None;
        }
        return Some(amount as i64);
    }

    let amount = text.parse::<f64>().ok()? * multiplier as f64;
    if amount < 0.0 || !amount.is_finite() || amount >= MAX_MONEY_AS_F64 {
        return None;
    }
    let rounded = py_round(amount);
    if rounded < 0 || rounded > MAX_MONEY {
        return None;
    }
    Some(rounded)
}

/// First `money_account:` scalar in the document, or 0 when absent.
pub fn read_money(text: &str) -> i64 {
    let re = anchored(r"^\s*money_account:\s*(\S+)");
    for line in split_lines_keepends(text) {
        let (content, _eol) = line_content_and_eol(line);
        if let Some(caps) = re.captures(content) {
            return clean_int(&caps[1], 0);
        }
    }
    0
}

/// Replace existing `money_account:` numbers.  Invalid/empty input is a no-op.
pub fn set_money(text: &str, amount: &str) -> (String, usize) {
    let Some(value) = parse_money_input(amount) else {
        return (text.to_string(), 0);
    };
    replace_number_after_key(text, "money_account", &value.to_string())
}

/// Pure calculation behind a quick money button (`add`, `set`, `clear`).
pub fn money_preset(current: i64, mode: &str, amount: i64) -> Option<i64> {
    let mode = mode.trim().to_lowercase();
    if mode == "clear" || (mode != "add" && mode != "set") {
        return None;
    }
    if amount < 0 || amount > MAX_MONEY {
        return None;
    }
    if mode == "set" {
        return Some(amount);
    }
    if current < 0 || current > MAX_MONEY {
        return None;
    }
    Some(current.saturating_add(amount).min(MAX_MONEY))
}

/// Replace existing `experience_points:` numbers (global, like Python).
pub fn set_experience(text: &str, xp: &str) -> (String, usize) {
    let Some(value) = sanitized_number(xp) else {
        return (text.to_string(), 0);
    };
    replace_number_after_key(text, "experience_points", &value)
}

/// Rewrite `key: NUMBER` lines, preserving everything after the number.
fn replace_number_after_key(text: &str, key: &str, value: &str) -> (String, usize) {
    let re = anchored(&format!(
        r"^([ \t]*{}:[ \t]*)({})",
        regex::escape(key),
        NUMBER
    ));
    let mut lines = owned_lines(text);
    let mut changed = 0;
    for line in lines.iter_mut() {
        let (content, eol) = line_content_and_eol(line);
        if let Some(caps) = re.captures(content) {
            let number = caps.get(2).expect("NUMBER group");
            *line = format!(
                "{}{}{}{}",
                &content[..number.start()],
                value,
                &content[number.end()..],
                eol
            );
            changed += 1;
        }
    }
    (lines.concat(), changed)
}

fn is_ascii_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn number_prefix_end(text: &str, start: usize) -> Option<usize> {
    let re = anchored(&format!("^{}", NUMBER));
    re.find(&text[start..])
        .filter(|m| m.start() == 0)
        .map(|m| start + m.end())
}

/// Replace the first `key:` number anywhere, provided it is not part of a
/// longer identifier (Python's `(?<![A-Za-z0-9_])` equivalent).
fn replace_first_key_number(text: &str, key: &str, value: &str) -> (String, usize) {
    let mut lines = owned_lines(text);
    let key_bytes = key.as_bytes();
    for line in lines.iter_mut() {
        let (content, eol) = line_content_and_eol(line);
        let bytes = content.as_bytes();
        let mut i = 0;
        while i + key_bytes.len() <= bytes.len() {
            if &bytes[i..i + key_bytes.len()] == key_bytes
                && (i == 0 || !is_ascii_word(bytes[i - 1]))
                && bytes.get(i + key_bytes.len()) == Some(&b':')
            {
                let mut j = i + key_bytes.len() + 1;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                if let Some(end) = number_prefix_end(content, j) {
                    *line = format!(
                        "{}{}: {}{}{}",
                        &content[..i],
                        key,
                        value,
                        &content[end..],
                        eol
                    );
                    return (lines.concat(), 1);
                }
            }
            i += 1;
        }
    }
    (text.to_string(), 0)
}

/// Player XP lives in the `economy` unit; AI driver XP must be ignored.
pub fn read_player_xp(text: &str) -> i64 {
    let re = anchored(r"^[ \t]*experience_points:[ \t]*(\d+)");
    let units = sii::parse_units(text);
    let lines = split_lines_keepends(text);
    let last = lines.len().saturating_sub(1);

    for unit in &units {
        if unit.unit_type != "economy" {
            continue;
        }
        let end = unit.end.min(last);
        for index in unit.start..=end {
            let (content, _eol) = line_content_and_eol(lines[index]);
            if let Some(caps) = re.captures(content) {
                return caps[1].parse::<i64>().unwrap_or(0);
            }
        }
    }

    // Synthetic saves may have no economy unit.  Even there, never report a
    // hired/AI driver's XP as the player's.
    let driver_ranges: Vec<(usize, usize)> = units
        .iter()
        .filter(|unit| unit.unit_type == "driver" || unit.unit_type == "driver_ai")
        .map(|unit| (unit.start, unit.end.min(last)))
        .collect();
    for (index, line) in lines.iter().enumerate() {
        if driver_ranges
            .iter()
            .any(|(start, end)| index >= *start && index <= *end)
        {
            continue;
        }
        let (content, _eol) = line_content_and_eol(line);
        if let Some(caps) = re.captures(content) {
            return caps[1].parse::<i64>().unwrap_or(0);
        }
    }
    0
}

/// Total XP required to display the requested in-game level.
pub fn xp_for_level(level: i64) -> i64 {
    let target = level.clamp(1, MAX_LEVEL);
    let mut total: i64 = LEVEL_XP_STEPS.iter().take(target as usize).sum();
    if target > LEVEL_XP_STEPS.len() as i64 {
        total += (target - LEVEL_XP_STEPS.len() as i64) * LEVEL_XP_STEPS[LEVEL_XP_STEPS.len() - 1];
    }
    total
}

/// Inverse of `xp_for_level`.
pub fn level_from_xp(xp: i64) -> i64 {
    let value = xp.max(0);
    let mut total = 0_i64;
    for (index, step) in LEVEL_XP_STEPS.iter().enumerate() {
        total += *step;
        if value < total {
            return index as i64;
        }
    }
    let last = LEVEL_XP_STEPS[LEVEL_XP_STEPS.len() - 1];
    (LEVEL_XP_STEPS.len() as i64 + (value - total) / last).min(MAX_LEVEL)
}

/// Set the player's level by writing the exact XP threshold to `economy`.
pub fn set_level(text: &str, level: i64) -> (String, usize) {
    let xp = xp_for_level(level).to_string();
    let re = anchored(&format!(r"^([ \t]*experience_points:[ \t]*)({})", NUMBER));
    let mut lines = owned_lines(text);
    let mut changed = 0;

    for unit in sii::parse_units(text).iter().rev() {
        if unit.unit_type != "economy" {
            continue;
        }
        let end = unit.end.min(lines.len().saturating_sub(1));
        for index in unit.start..=end {
            let (content, eol) = line_content_and_eol(&lines[index]);
            if let Some(caps) = re.captures(content) {
                let number = caps.get(2).expect("NUMBER group");
                lines[index] = format!(
                    "{}{}{}{}",
                    &content[..number.start()],
                    xp,
                    &content[number.end()..],
                    eol
                );
                changed += 1;
            }
        }
    }
    if changed == 0 {
        // Never mass-rewrite fields if the economy unit is missing: those
        // other values usually belong to AI drivers.
        return replace_first_key_number(&lines.concat(), "experience_points", &xp);
    }
    (lines.concat(), changed)
}

/// Replace `key: digits` occurrences in one line with a clamped rank.
fn replace_key_digits_in_line(line: &str, key: &str, value: i64) -> (String, usize) {
    let (content, eol) = line_content_and_eol(line);
    let bytes = content.as_bytes();
    let key_bytes = key.as_bytes();
    let mut out = String::with_capacity(content.len() + 8);
    let mut changed = 0;
    let mut i = 0;
    while i < bytes.len() {
        if i + key_bytes.len() <= bytes.len()
            && &bytes[i..i + key_bytes.len()] == key_bytes
            && (i == 0 || !is_ascii_word(bytes[i - 1]))
            && bytes.get(i + key_bytes.len()) == Some(&b':')
        {
            let mut j = i + key_bytes.len() + 1;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            let digits_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > digits_start {
                out.push_str(&format!("{}: {}", key, value));
                i = j;
                changed += 1;
                continue;
            }
        }
        let ch = content[i..].chars().next().expect("valid UTF-8 slice");
        out.push(ch);
        i += ch.len_utf8();
    }
    (format!("{}{}", out, eol), changed)
}

fn apply_skills_to_lines(
    lines: &mut [String],
    values: &HashMap<String, i64>,
    keys: &[&str],
) -> usize {
    let mut total = 0;
    for line in lines.iter_mut() {
        let (content, eol) = line_content_and_eol(line);
        let mut current = content.to_string();
        for key in keys {
            let Some(&raw) = values.get(*key) else {
                continue;
            };
            let value = raw.clamp(0, skill_cap(key));
            let (edited, count) = replace_key_digits_in_line(&current, key, value);
            current = edited;
            total += count;
        }
        *line = format!("{}{}", current, eol);
    }
    total
}

fn set_skills_impl(
    text: &str,
    values: &HashMap<String, i64>,
    driver_ids: Option<&HashSet<String>>,
    keys: &[&str],
) -> (String, usize) {
    let mut lines = owned_lines(text);
    let mut changed = 0;

    if let Some(wanted) = driver_ids {
        for unit in sii::parse_units(text).iter().rev() {
            if unit.unit_type != "driver" && unit.unit_type != "driver_ai" {
                continue;
            }
            if !wanted.contains(&unit.id) {
                continue;
            }
            let end = unit.end.min(lines.len().saturating_sub(1));
            if end >= unit.start {
                changed += apply_skills_to_lines(&mut lines[unit.start..=end], values, keys);
            }
        }
    } else {
        changed += apply_skills_to_lines(&mut lines, values, keys);
    }
    (lines.concat(), changed)
}

/// Raise only skill keys that already exist in the save; never add new fields.
/// With `driver_ids`, edits are scoped to `driver` / `driver_ai` units only.
pub fn set_skills(
    text: &str,
    values: &HashMap<String, i64>,
    driver_ids: Option<&HashSet<String>>,
) -> (String, usize) {
    let mut keys: Vec<&str> = SKILL_KEYS.to_vec();
    keys.push("adr");
    set_skills_impl(text, values, driver_ids, &keys)
}

/// Same as `set_skills`, but with an explicit key list (e.g. bus skills).
pub fn set_skills_with_keys(
    text: &str,
    values: &HashMap<String, i64>,
    driver_ids: Option<&HashSet<String>>,
    keys: &[&str],
) -> (String, usize) {
    set_skills_impl(text, values, driver_ids, keys)
}

/// True when at least one key already exists as a numeric scalar or indexed
/// SII field (`key: 3` or `key[0]: 3`), never as part of a longer identifier.
pub fn has_skill_keys(content: &str, keys: &[&str]) -> bool {
    keys.iter().any(|key| {
        let escaped = regex::escape(key);
        let re = anchored(&format!(
            r"(?m)(?:^|[^A-Za-z0-9_])(?:{}|{}\[\d+\]):[ \t]*\d+",
            escaped, escaped
        ));
        re.is_match(content)
    })
}

/// Driver ids owned by the player, not by a dealer or recruit unit.
///
/// Only `player`, `garage` and `player_vehicles` units confer ownership.  A
/// save with no such owner unit falls back to every `driver` unit; `driver_ai`
/// units are never included.
pub fn owned_driver_ids(content: &str) -> HashSet<String> {
    let units = sii::parse_units(content);
    let driver_ids: HashSet<String> = units
        .iter()
        .filter(|unit| unit.unit_type == "driver")
        .map(|unit| unit.id.clone())
        .collect();
    let lines = split_lines_keepends(content);
    let last = lines.len().saturating_sub(1);
    let ref_re = anchored(r"(?m)^[ \t]*([A-Za-z_][\w]*)(?:\[\d+\])?:[ \t]*([\w.]+)");
    let mut owned = HashSet::new();
    let mut has_owner_unit = false;

    for unit in &units {
        if !matches!(
            unit.unit_type.as_str(),
            "player" | "garage" | "player_vehicles"
        ) {
            continue;
        }
        has_owner_unit = true;
        let end = unit.end.min(last);
        if end < unit.start {
            continue;
        }
        let block = lines[unit.start..=end].concat();
        for caps in ref_re.captures_iter(&block) {
            if &caps[1] != "drivers" {
                continue;
            }
            let value = &caps[2];
            if value == "null" {
                continue;
            }
            if driver_ids.contains(value) {
                owned.insert(value.to_string());
            }
        }
    }

    if has_owner_unit {
        owned
    } else {
        driver_ids
    }
}

/// Read the player's skills from the `economy` unit, never from a hired driver.
///
/// Python `read_skills()` falls back to a whole-text scan only for synthetic
/// saves without an economy unit.  Missing keys stay at zero.
pub fn read_skills(content: &str, keys: &[&str]) -> BTreeMap<String, i64> {
    let mut result: BTreeMap<String, i64> =
        keys.iter().map(|key| ((*key).to_string(), 0_i64)).collect();
    let lines = sii::lines(content);
    let from_block = |block: &str| -> BTreeMap<String, i64> {
        keys.iter()
            .filter_map(|key| sii::scalar_int(block, key).map(|value| ((*key).to_string(), value)))
            .collect()
    };
    for unit in sii::parse_units(content) {
        if unit.unit_type != "economy" {
            continue;
        }
        let found = from_block(&sii::unit_block(&lines, &unit));
        if !found.is_empty() {
            result.extend(found);
            return result;
        }
    }
    result.extend(from_block(content));
    result
}

/// Default truck-skill key set used by character presets and the report.
pub fn player_skill_keys() -> Vec<&'static str> {
    let mut keys = SKILL_KEYS.to_vec();
    keys.push("adr");
    keys
}

/// Python `character_preset_values`: combine a preset with the save so that
/// level, skills and ADR can only ever be raised.  Targets are clamped before
/// and after merging, exactly like the Python helper.
pub fn character_preset_values(
    content: &str,
    level_target: i64,
    skill_target: Option<&HashMap<String, i64>>,
    adr_target: i64,
) -> (i64, BTreeMap<String, i64>) {
    let keys = player_skill_keys();
    let current_skills = read_skills(content, &keys);
    let level = current_level(content).max(level_target.clamp(1, MAX_LEVEL));
    let mut values = BTreeMap::new();
    for key in SKILL_KEYS {
        let current = current_skills
            .get(key)
            .copied()
            .unwrap_or(0)
            .clamp(0, MAX_SKILL);
        let target = skill_target
            .and_then(|targets| targets.get(key))
            .copied()
            .unwrap_or(0)
            .clamp(0, MAX_SKILL);
        values.insert((*key).to_string(), current.max(target));
    }
    let current_adr = current_skills
        .get("adr")
        .copied()
        .unwrap_or(0)
        .clamp(0, MAX_ADR);
    let target_adr = adr_target.clamp(0, MAX_ADR);
    values.insert("adr".to_string(), current_adr.max(target_adr));
    (level, values)
}

pub fn current_level(text: &str) -> i64 {
    level_from_xp(read_player_xp(text))
}

const IGNORED_CITY_PARTS: [&str; 10] = [
    "company",
    "companies",
    "vehicle",
    "truck",
    "dealer",
    "ets2",
    "ats",
    "road",
    "garage",
    "null",
];

fn safe_token(value: &str) -> bool {
    let value = value.trim().trim_matches('"');
    anchored(r"^[\w.]+$").is_match(value)
}

fn unique_values(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

fn city_names(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    for value in sii::array_values(content, "cities") {
        if safe_token(&value) {
            names.push(value.trim().trim_matches('"').to_string());
        }
    }
    for value in sii::array_values(content, "companies") {
        // Python drops ignored parts *before* taking the last one, so a value
        // like `company.volvo.las_vegas` still yields `las_vegas`.  Rejecting
        // the whole entry because it contains "company" produced only 4 cities
        // instead of ~289 and made "Все города" appear to do nothing.
        let parts: Vec<&str> = value
            .trim()
            .split('.')
            .filter(|part| {
                !part.is_empty() && {
                    let lowered = part.to_lowercase();
                    !IGNORED_CITY_PARTS.contains(&lowered.as_str()) && lowered != "null"
                }
            })
            .collect();
        let keep = parts.last().copied().unwrap_or_default();
        if safe_token(keep) {
            names.push(keep.trim().trim_matches('"').to_string());
        }
    }
    for value in sii::array_values(content, "visited_cities") {
        if safe_token(&value) {
            names.push(value.trim().trim_matches('"').to_string());
        }
    }
    unique_values(names)
}

fn visited_counts(content: &str) -> HashMap<String, i64> {
    let cities = sii::array_values(content, "visited_cities");
    let counts = sii::array_values(content, "visited_cities_count");
    let mut result = HashMap::new();
    for (index, city) in cities.iter().enumerate() {
        let city = city.trim().to_string();
        if city.is_empty() || result.contains_key(&city) {
            continue;
        }
        let value = counts
            .get(index)
            .map(|count| clean_int(count, 1))
            .unwrap_or(1)
            .max(1);
        result.insert(city, value);
    }
    result
}

/// Python `save_tools.unlock_cities`: rewrite the existing visited-city arrays
/// only.  Never introduces a key that is absent from the save.
pub fn unlock_cities(content: &str, enabled: bool) -> (String, usize) {
    if !enabled {
        let empty: [String; 0] = [];
        let (content, a) = sii::replace_array_with_count(content, "visited_cities", &empty);
        let (content, b) = sii::replace_array_with_count(&content, "visited_cities_count", &empty);
        return (content, a + b);
    }
    let names = city_names(content);
    let counts = visited_counts(content);
    let count_values: Vec<String> = names
        .iter()
        .map(|name| counts.get(name).copied().unwrap_or(1).to_string())
        .collect();
    let (content, a) = sii::replace_array_with_count(content, "visited_cities", &names);
    let (content, b) =
        sii::replace_array_with_count(&content, "visited_cities_count", &count_values);
    (content, a + b)
}

/// Open every dealership.  The user wants all of them, not just the cities
/// whose companies happen to be listed in this particular save.
pub fn unlock_dealers(content: &str, enabled: bool) -> (String, usize) {
    let empty: [String; 0] = [];
    let values = if enabled {
        city_names(content)
    } else {
        Vec::new()
    };
    let values = if enabled { &values[..] } else { &empty[..] };
    sii::replace_array_with_count(content, "unlocked_dealers", values)
}

/// Open every recruitment agency — same full city list as dealerships.
pub fn unlock_recruitments(content: &str, enabled: bool) -> (String, usize) {
    let empty: [String; 0] = [];
    let values = if enabled {
        city_names(content)
    } else {
        Vec::new()
    };
    let values = if enabled { &values[..] } else { &empty[..] };
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let existing = if enabled {
        sii::array_values(content, "unlocked_recruitments")
    } else {
        Vec::new()
    };
    for value in values.iter().cloned().chain(existing) {
        let value = value.trim().trim_matches('"').to_string();
        if safe_token(&value) && seen.insert(value.clone()) {
            merged.push(value);
        }
    }
    sii::replace_array_with_count(content, "unlocked_recruitments", &merged)
}

/// Numeric discovery hashes from the `discovered_items` array.
pub fn read_discovered_items(content: &str) -> Vec<String> {
    sii::array_values(content, "discovered_items")
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .collect()
}

/// Python `save_tools.unlock_map`: merge the bundled base map, the save's own
/// hashes and any mod-aware reference into `discovered_items` in that order.
pub fn unlock_map(content: &str, reference_items: &[String], game: &str) -> (String, usize) {
    let (content, a) = unlock_cities(content, true);
    let (content, b) = unlock_dealers(&content, true);
    let (content, c) = unlock_recruitments(&content, true);
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let base = if game.trim().is_empty() {
        Vec::new()
    } else {
        crate::app::full_discovered_ids(game)
    };
    for value in read_discovered_items(&content)
        .into_iter()
        .chain(base)
        .chain(reference_items.iter().cloned())
    {
        if seen.insert(value.clone()) {
            merged.push(value);
        }
    }
    if merged.is_empty() {
        return (content, a + b + c);
    }
    let (content, d) = sii::replace_array_with_count(&content, "discovered_items", &merged);
    (content, a + b + c + d)
}

/// Add the required leading slash to relative accessory definition paths.
pub fn repair_absolute_data_paths(text: &str) -> (String, usize) {
    let re = anchored(r#"^[ \t]*data_path:[ \t]*""#);
    let mut lines = owned_lines(text);
    let mut changed = 0;
    for line in lines.iter_mut() {
        let (content, eol) = line_content_and_eol(line);
        if let Some(matched) = re.find(content) {
            let rest = &content[matched.end()..];
            if rest.starts_with("def/") {
                *line = format!("{}/{}{}", &content[..matched.end()], rest, eol);
                changed += 1;
            }
        }
    }
    (lines.concat(), changed)
}

fn garage_state(block: &str) -> (Option<i64>, i64, i64) {
    let re = anchored(r"^[ \t]*(status|vehicles|drivers):[ \t]*(\d+)[ \t]*$");
    let mut status = None;
    let mut vehicles = 0;
    let mut drivers = 0;
    for line in split_lines_keepends(block) {
        let (content, _eol) = line_content_and_eol(line);
        if let Some(caps) = re.captures(content) {
            let value = caps[2].parse::<i64>().unwrap_or(0);
            match &caps[1] {
                "status" if status.is_none() => status = Some(value),
                "vehicles" if vehicles == 0 => vehicles = value,
                "drivers" if drivers == 0 => drivers = value,
                _ => {}
            }
        }
    }
    (status, vehicles, drivers)
}

fn garage_is_open(block: &str) -> bool {
    let (status, vehicles, _drivers) = garage_state(block);
    matches!(status, Some(2) | Some(3) | Some(6)) || (status == Some(1) && vehicles > 0)
}

fn garage_ids_needing_open(text: &str, placeholders_only: bool) -> HashSet<String> {
    let units = sii::parse_units(text);
    let lines = split_lines_keepends(text);
    let last = lines.len().saturating_sub(1);
    let mut result = HashSet::new();
    for unit in units.iter().filter(|unit| unit.unit_type == "garage") {
        let end = unit.end.min(last);
        if end < unit.start {
            continue;
        }
        let block = lines[unit.start..=end].concat();
        let (status, vehicles, drivers) = garage_state(&block);
        let needs_work = if placeholders_only {
            status == Some(1) && vehicles == 0 && drivers == 0
        } else {
            !garage_is_open(&block)
        };
        if needs_work {
            result.insert(unit.id.clone());
        }
    }
    result
}

/// Replace the first line matching `key: <current>` with the given templates.
fn set_zero_field(lines: &mut Vec<String>, key: &str, current: &str, templates: &[&str]) -> bool {
    // `current` is a regex fragment: `[01]` for status, plain `0` otherwise.
    let re = anchored(&format!(
        r"^([ \t]*){}:[ \t]*{}[ \t]*$",
        regex::escape(key),
        current
    ));
    for index in 0..lines.len() {
        let (content, eol) = line_content_and_eol(&lines[index]);
        let Some(caps) = re.captures(content) else {
            continue;
        };
        let indent = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let replacement: Vec<String> = templates
            .iter()
            .map(|template| format!("{}{}", template.replace("{indent}", indent), eol))
            .collect();
        lines.splice(index..index + 1, replacement);
        return true;
    }
    false
}

fn open_garage_block(block_lines: &[String]) -> (String, usize) {
    let block = block_lines.concat();
    let (status, vehicles, drivers) = garage_state(&block);
    if status != Some(0) && status != Some(1) {
        return (block, 0);
    }
    if vehicles != 0 || drivers != 0 || !block.contains("profit_log:") {
        return (block, 0);
    }
    let mut lines = block_lines.to_vec();
    let status_ok = set_zero_field(&mut lines, "status", "[01]", &["{indent}status: 6"]);
    let vehicles_ok = set_zero_field(
        &mut lines,
        "vehicles",
        "0",
        &["{indent}vehicles: 1", "{indent}vehicles[0]: null"],
    );
    let drivers_ok = set_zero_field(
        &mut lines,
        "drivers",
        "0",
        &["{indent}drivers: 1", "{indent}drivers[0]: null"],
    );
    if status_ok && vehicles_ok && drivers_ok {
        (lines.concat(), 1)
    } else {
        (block, 0)
    }
}

fn open_garages_with_ids(text: &str, ids: &HashSet<String>) -> (String, usize) {
    if ids.is_empty() {
        return (text.to_string(), 0);
    }
    let units = sii::parse_units(text);
    let mut lines = owned_lines(text);
    let mut changed = 0;
    for unit in units.iter().rev() {
        if unit.unit_type != "garage" || !ids.contains(&unit.id) {
            continue;
        }
        let end = unit.end.min(lines.len().saturating_sub(1));
        if end < unit.start {
            continue;
        }
        let (edited, count) = open_garage_block(&lines[unit.start..=end]);
        if count > 0 {
            let replacement = owned_lines(&edited);
            lines.splice(unit.start..=end, replacement);
            changed += count;
        }
    }
    (lines.concat(), changed)
}

/// Python `save_tools.unlock_garages`: open every still-closed garage that has
/// a valid one-slot layout; garages with slots or unknown state stay untouched.
pub fn unlock_garages(text: &str) -> (String, usize) {
    let ids = garage_ids_needing_open(text, false);
    open_garages_with_ids(text, &ids)
}

/// Python `save_tools.garage_unlock_stats`: `(already_open, total_garages)`.
pub fn garage_unlock_stats(text: &str) -> (usize, usize) {
    let units = sii::parse_units(text);
    let lines = split_lines_keepends(text);
    let last = lines.len().saturating_sub(1);
    let mut opened = 0;
    let mut total = 0;
    for unit in units.iter().filter(|unit| unit.unit_type == "garage") {
        total += 1;
        let end = unit.end.min(last);
        if end < unit.start {
            continue;
        }
        if garage_is_open(&lines[unit.start..=end].concat()) {
            opened += 1;
        }
    }
    (opened, total)
}

/// Fix saves written by older builds that set `status: 1` with no slots.
pub fn repair_garage_placeholders(text: &str) -> (String, usize) {
    let ids = garage_ids_needing_open(text, true);
    open_garages_with_ids(text, &ids)
}

/// Repair the two save states known to abort the game's garage menu.
/// Returns `(edited_text, total_fixes)`.
pub fn repair_crash_risks(text: &str) -> (String, usize) {
    let (fixed, paths) = repair_absolute_data_paths(text);
    let (fixed, garages) = repair_garage_placeholders(&fixed);
    (fixed, paths + garages)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_save() -> String {
        "SiiNunit\n{\n\
economy : economy.player {\n\
 money_account: 1000\n\
 experience_points: 500\n\
 long_dist: 1\n\
 heavy: 0\n\
 fragile: 0\n\
 urgent: 0\n\
 mechanical: 0\n\
 adr: 0\n\
}\n\
driver_ai : driver_ai.bot {\n\
 experience_points: 999999\n\
 long_dist: 5\n\
 adr: 7\n\
}\n\
vehicle : vehicle.one {\n\
 odometer: 123\n\
}\n\
}\n"
        .to_string()
    }

    #[test]
    fn parse_money_input_covers_colloquial_and_malformed_values() {
        let cases: Vec<(&str, Option<i64>)> = vec![
            ("", None),
            ("abc", None),
            ("1кк", Some(1_000_000)),
            ("1kk", Some(1_000_000)),
            ("1к", Some(1_000)),
            ("1k", Some(1_000)),
            ("1 500", Some(1_500)),
            ("1'500", Some(1_500)),
            ("1,500,000", Some(1_500_000)),
            ("1,5", Some(2)),
            ("2,5", Some(2)),
            ("1м", Some(1_000_000)),
            ("1m", Some(1_000_000)),
            ("-100", None),
            ("-0", Some(0)),
            ("0", Some(0)),
            ("9223372036854775807", Some(i64::MAX)),
            ("9223372036854775808", None),
            ("999999999999999999999999", None),
            ("1e5", None),
            ("1ккк", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                parse_money_input(input),
                expected,
                "unexpected result for {:?}",
                input
            );
        }
    }

    #[test]
    fn read_money_reads_scalar_only() {
        assert_eq!(read_money("money_account: 12345\n"), 12345);
        assert_eq!(read_money("money_account: 1,500\n"), 1500);
        assert_eq!(read_money("money_account[0]: 9\n"), 0);
        assert_eq!(read_money("no balance here\n"), 0);
    }

    #[test]
    fn set_money_is_fail_closed_and_preserves_crlf() {
        let text = "SiiNunit\r\n{\r\n economy: economy.a {\r\n  money_account: 100\r\n }\r\n}\r\n";
        for bad in ["", "abc", "-5", "1e3", "1,5,6"] {
            let (edited, count) = set_money(text, bad);
            assert_eq!(edited, text, "bad input {:?} changed the save", bad);
            assert_eq!(count, 0);
        }
        let (edited, count) = set_money(text, "2000");
        assert_eq!(count, 1);
        assert!(edited.contains("money_account: 2000\r\n"));
        assert!(!edited.replace("\r\n", "").contains('\n'));
        let (edited, count) = set_money(text, "1кк");
        assert_eq!(count, 1);
        assert!(edited.contains("money_account: 1000000\r\n"));
    }

    #[test]
    fn money_preset_modes_and_saturation() {
        assert_eq!(money_preset(100, "add", 50), Some(150));
        assert_eq!(money_preset(100, "set", 50), Some(50));
        assert_eq!(money_preset(100, "clear", 50), None);
        assert_eq!(money_preset(100, "unknown", 50), None);
        assert_eq!(money_preset(-1, "add", 50), None);
        assert_eq!(money_preset(100, "add", -5), None);
        assert_eq!(money_preset(MAX_MONEY, "add", 10), Some(MAX_MONEY));
    }

    #[test]
    fn xp_thresholds_match_python_table() {
        assert_eq!(xp_for_level(1), 200);
        assert_eq!(xp_for_level(5), 3_400);
        assert_eq!(xp_for_level(30), 103_700);
        assert_eq!(xp_for_level(31), 111_000);
        assert_eq!(xp_for_level(151), 987_000);
        assert_eq!(xp_for_level(999), 987_000);
        assert_eq!(level_from_xp(-5), 0);
        assert_eq!(level_from_xp(199), 0);
        assert_eq!(level_from_xp(200), 1);
        assert_eq!(level_from_xp(700), 2);
        assert_eq!(level_from_xp(1_000_000), MAX_LEVEL);
    }

    #[test]
    fn read_player_xp_ignores_ai_drivers() {
        let text = sample_save();
        assert_eq!(read_player_xp(&text), 500);
        assert_eq!(current_level(&text), level_from_xp(500));
        let ai_only = "driver_ai : driver_ai.bot {\n experience_points: 999999\n}\n";
        assert_eq!(read_player_xp(ai_only), 0);
        let synthetic = "experience_points: 77\n";
        assert_eq!(read_player_xp(synthetic), 77);
    }

    #[test]
    fn read_skills_prefers_the_economy_unit_over_hired_drivers() {
        let text = sample_save();
        let skills = read_skills(&text, &player_skill_keys());
        assert_eq!(skills.get("long_dist"), Some(&1));
        assert_eq!(skills.get("adr"), Some(&0));

        // Python falls back to a whole-text scan when the save has no economy
        // unit at all (small synthetic saves), so an AI-only fixture reports
        // the AI values; a real save with an economy unit never does.
        let ai_only = "driver_ai : driver_ai.bot {\n long_dist: 5\n adr: 7\n}\n";
        let skills = read_skills(ai_only, &player_skill_keys());
        assert_eq!(skills.get("long_dist"), Some(&5));
        assert_eq!(skills.get("adr"), Some(&7));

        let synthetic = "long_dist: 4\nadr: 3\n";
        let skills = read_skills(synthetic, &["long_dist", "adr"]);
        assert_eq!(skills.get("long_dist"), Some(&4));
        assert_eq!(skills.get("adr"), Some(&3));
    }

    #[test]
    fn character_preset_values_only_raise_clamped_values() {
        let text = "economy : economy.player {\n experience_points: 3400\n long_dist: 4\n heavy: 99\n adr: 7\n}\n";
        let mut targets = HashMap::new();
        targets.insert("long_dist".to_string(), 2);
        targets.insert("heavy".to_string(), 999);
        let (level, values) = character_preset_values(text, 100, Some(&targets), 0);
        assert_eq!(level, 100);
        assert_eq!(values.get("long_dist"), Some(&4));
        assert_eq!(values.get("heavy"), Some(&MAX_SKILL));
        assert_eq!(values.get("adr"), Some(&MAX_ADR));

        let (level, values) = character_preset_values(text, 0, None, -5);
        assert_eq!(level, 5);
        assert_eq!(values.get("long_dist"), Some(&4));
        assert_eq!(values.get("heavy"), Some(&MAX_SKILL));
        assert_eq!(values.get("adr"), Some(&MAX_ADR));
    }

    #[test]
    fn set_experience_and_set_level_scope_correctly() {
        let text = sample_save();
        let (edited, count) = set_experience(&text, "2500");
        assert_eq!(count, 2);
        assert!(edited.contains("experience_points: 2500\n"));

        let (edited, count) = set_level(&text, 5);
        assert_eq!(count, 1);
        assert_eq!(xp_for_level(5), 3_400);
        assert!(edited.contains("experience_points: 3400\n"));
        assert!(edited.contains("experience_points: 999999\n"));

        let (unchanged, zero) = set_experience(&text, "nonsense");
        assert_eq!(zero, 0);
        assert_eq!(unchanged, text);
    }

    #[test]
    fn skills_for_mode_covers_all_modes() {
        let truck = skills_for_mode("truck");
        assert_eq!(
            truck.0,
            vec![
                "long_dist",
                "heavy",
                "fragile",
                "urgent",
                "mechanical",
                "adr"
            ]
        );
        assert_eq!(truck.1, SKILL_LABELS.to_vec());
        assert_eq!(
            truck.2,
            vec![
                ("long_dist", MAX_SKILL),
                ("heavy", MAX_SKILL),
                ("fragile", MAX_SKILL),
                ("urgent", MAX_SKILL),
                ("mechanical", MAX_SKILL),
                ("adr", MAX_ADR),
            ]
        );
        assert_eq!(skills_for_mode("unknown"), truck);

        let (keys, labels, caps) = skills_for_mode("bus");
        assert_eq!(keys, BUS_SKILL_KEYS.to_vec());
        assert_eq!(labels, BUS_SKILL_LABELS.to_vec());
        assert_eq!(caps.len(), BUS_SKILL_KEYS.len());
        assert!(caps.iter().all(|&(_, cap)| cap == 3));

        let empty: (Vec<&str>, Vec<(&str, &str)>, Vec<(&str, i64)>) =
            (Vec::new(), Vec::new(), Vec::new());
        assert_eq!(skills_for_mode("car"), empty);
    }

    #[test]
    fn set_skills_clamps_and_can_be_scoped_to_drivers() {
        let text = sample_save();
        let mut values = HashMap::new();
        values.insert("long_dist".to_string(), 99_i64);
        values.insert("adr".to_string(), 99_i64);
        values.insert("unknown_skill".to_string(), 5_i64);
        let (edited, count) = set_skills(&text, &values, None);
        assert_eq!(count, 4); // long_dist + adr in economy and driver_ai
        assert!(edited.contains("long_dist: 6\n"));
        assert!(edited.contains("adr: 7\n"));
        assert!(!edited.contains("unknown_skill:"));

        let ids: HashSet<String> = ["driver_ai.bot".to_string()].into_iter().collect();
        let mut one = HashMap::new();
        one.insert("long_dist".to_string(), 2_i64);
        let (scoped, scoped_count) = set_skills(&text, &one, Some(&ids));
        assert_eq!(scoped_count, 1);
        assert!(scoped.contains("long_dist: 2\n"));
        assert!(scoped.contains("long_dist: 1\n"));
    }

    #[test]
    fn bus_skill_constants_and_extra_setter_work() {
        assert_eq!(skill_cap("adr"), MAX_ADR);
        assert_eq!(skill_cap("long_duty"), 3);
        assert_eq!(skill_labels().len(), 6);
        assert_eq!(bus_skill_labels().len(), 6);
        let text = "long_duty: 0\ntight_schedule: 0\n";
        let mut values = HashMap::new();
        values.insert("long_duty".to_string(), 9_i64);
        let (edited, count) = set_skills_with_keys(text, &values, None, &BUS_SKILL_KEYS);
        assert_eq!(count, 1);
        assert!(edited.contains("long_duty: 3\n"));
    }

    #[test]
    fn has_skill_keys_detects_scalar_and_indexed_fields() {
        let keys = ["long_dist", "adr"];
        assert!(has_skill_keys("  long_dist: 3\n", &keys));
        assert!(has_skill_keys("long_dist[0]: 3\n", &keys));
        assert!(has_skill_keys("adr: 7\n", &keys));
        assert!(!has_skill_keys("not_long_dist: 3\n", &keys));
        assert!(!has_skill_keys("long_dist_extra: 3\n", &keys));
        assert!(!has_skill_keys("long_dist: abc\n", &keys));
        assert!(!has_skill_keys("long_dist[0]: abc\n", &keys));
        assert!(!has_skill_keys("no skills here\n", &keys));
    }

    #[test]
    fn set_skills_with_keys_respects_bus_and_adr_caps() {
        let mut bus_values = HashMap::new();
        bus_values.insert("long_duty".to_string(), 99_i64);
        bus_values.insert("tight_schedule".to_string(), 99_i64);
        let (bus_keys, _, _) = skills_for_mode("bus");
        let (bus_text, bus_count) = set_skills_with_keys(
            "long_duty: 0\ntight_schedule: 0\n",
            &bus_values,
            None,
            &bus_keys,
        );
        assert_eq!(bus_count, 2);
        assert!(bus_text.contains("long_duty: 3\n"));
        assert!(bus_text.contains("tight_schedule: 3\n"));

        let mut truck_values = HashMap::new();
        truck_values.insert("long_dist".to_string(), 99_i64);
        truck_values.insert("adr".to_string(), 99_i64);
        let (truck_keys, _, _) = skills_for_mode("truck");
        let (truck_text, truck_count) =
            set_skills_with_keys("long_dist: 0\nadr: 0\n", &truck_values, None, &truck_keys);
        assert_eq!(truck_count, 2);
        assert!(truck_text.contains("long_dist: 6\n"));
        assert!(truck_text.contains("adr: 7\n"));
    }

    #[test]
    fn owned_driver_ids_uses_owner_unit_references() {
        let text = "SiiNunit\n{\n\
player : player.player {\n\
 drivers: 1\n\
 drivers[0]: driver.a\n\
}\n\
driver : driver.a {\n\
}\n\
driver : driver.b {\n\
}\n\
vehicle_offer : vehicle_offer.dealer {\n\
 drivers: 1\n\
 drivers[0]: driver.b\n\
}\n\
}\n";
        let ids = owned_driver_ids(text);
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("driver.a"));
        assert!(!ids.contains("driver.b"));
    }

    #[test]
    fn owned_driver_ids_falls_back_without_owner_units() {
        let text = "SiiNunit\n{\n\
driver : driver.a {\n\
}\n\
driver : driver.b {\n\
}\n\
vehicle_offer : vehicle_offer.dealer {\n\
 drivers[0]: driver.b\n\
}\n\
}\n";
        let expected: HashSet<String> = ["driver.a", "driver.b"]
            .iter()
            .map(|id| (*id).to_string())
            .collect();
        assert_eq!(owned_driver_ids(text), expected);
    }

    #[test]
    fn repair_crash_risks_fixes_relative_paths_and_empty_garage() {
        let text = "SiiNunit\r\n{\r\n\
garage : garage.roma {\r\n\
 status: 1\r\n\
 vehicles: 0\r\n\
 drivers: 0\r\n\
 profit_log: profit_log.roma\r\n\
}\r\n\
vehicle : vehicle.one {\r\n\
 data_path: \"def/vehicle/truck/scania\"\r\n\
 data_path: \"/def/vehicle/truck/daf\"\r\n\
}\r\n\
}\r\n";
        let (fixed, total) = repair_crash_risks(text);
        assert_eq!(total, 2);
        assert!(fixed.contains("data_path: \"/def/vehicle/truck/scania\"\r\n"));
        assert!(fixed.contains("status: 6\r\n"));
        assert!(fixed.contains("vehicles: 1\r\n"));
        assert!(fixed.contains("vehicles[0]: null\r\n"));
        assert!(fixed.contains("drivers: 1\r\n"));
        assert!(fixed.contains("drivers[0]: null\r\n"));
        assert!(!fixed.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn repair_crash_risks_leaves_valid_garages_and_paths_alone() {
        let text = "SiiNunit\n{\n\
garage : garage.milan {\n\
 status: 1\n\
 vehicles: 1\n\
 vehicles[0]: vehicle.one\n\
 drivers: 0\n\
 profit_log: profit_log.milan\n\
}\n\
vehicle : vehicle.one {\n\
 data_path: \"/def/vehicle/truck/scania\"\n\
}\n\
}\n";
        assert_eq!(repair_absolute_data_paths(text).1, 0);
        let (fixed, total) = repair_crash_risks(text);
        assert_eq!(total, 0);
        assert_eq!(fixed, text);
    }

    #[test]
    fn read_skills_reads_economy_unit_and_ignores_ai_drivers() {
        let text = "SiiNunit\r\n{\r\n\
economy : economy.player {\r\n\
 long_dist: 4\r\n\
 heavy: 2\r\n\
 fragile: 0\r\n\
 urgent: 1\r\n\
 mechanical: 3\r\n\
 adr: 5\r\n\
}\r\n\
driver_ai : driver_ai.bot {\r\n\
 long_dist: 6\r\n\
 adr: 7\r\n\
}\r\n\
}\r\n";
        let keys = player_skill_keys();
        let skills = read_skills(text, &keys);
        assert_eq!(skills.get("long_dist"), Some(&4));
        assert_eq!(skills.get("heavy"), Some(&2));
        assert_eq!(skills.get("urgent"), Some(&1));
        assert_eq!(skills.get("adr"), Some(&5));

        let no_economy = "driver_ai : driver_ai.bot {\r\n long_dist: 6\r\n adr: 7\r\n}\r\n";
        let skills = read_skills(no_economy, &keys);
        assert_eq!(skills.get("long_dist"), Some(&6));
        assert_eq!(skills.get("adr"), Some(&7));
    }

    fn garage_parity_save() -> &'static str {
        "SiiNunit\n{\n\
garage : garage.a {\n\
 status: 0\n\
 vehicles: 0\n\
 drivers: 0\n\
 profit_log: profit.a\n\
}\n\
garage : garage.b {\n\
 status: 3\n\
 vehicles: 3\n\
 vehicles[0]: vehicle.t1\n\
 drivers: 1\n\
 drivers[0]: driver.1\n\
 profit_log: profit.b\n\
}\n\
garage : garage.c {\n\
 status: 6\n\
 vehicles: 0\n\
 drivers: 0\n\
 profit_log: profit.c\n\
}\n\
player : .player {\n\
 status: 0\n\
 trucks: 1\n\
 trucks[0]: vehicle.t1\n\
}\n\
vehicle : vehicle.t1 {\n\
 accessories: 0\n\
}\n\
}\n"
    }

    fn map_parity_save(crlf: bool) -> String {
        let text = "SiiNunit\n{\n\
 visited_cities: 1\n\
 visited_cities[0]: paris\n\
 visited_cities_count: 1\n\
 visited_cities_count[0]: 2\n\
 unlocked_dealers: 0\n\
 unlocked_recruitments: 0\n\
 discovered_items: 1\n\
 discovered_items[0]: 111\n\
}\n";
        if crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_string()
        }
    }

    #[test]
    fn city_names_keep_last_part_after_dropping_ignored_prefixes() {
        // Python filters ignored parts *before* taking the last one.  Every
        // save company starts with "company.", so rejecting the whole value
        // on that prefix used to yield only visited cities instead of all.
        let text = "SiiNunit\n{\nplayer : .player {\n companies: 2\n \
            companies[0]: company.volvo.las_vegas\n \
            companies[1]: company.scania.dodge_city\n \
            visited_cities: 1\n visited_cities[0]: las_vegas\n \
            visited_cities_count: 1\n visited_cities_count[0]: 1\n}\n}\n";
        let (edited, changed) = unlock_cities(text, true);
        let values = sii::array_values(&edited, "visited_cities");
        assert!(changed > 0, "expected visited_cities to be changed");
        assert_eq!(values, vec!["las_vegas", "dodge_city"]);
    }

    #[test]
    fn unlock_garages_matches_python_expectations() {
        let text = garage_parity_save();
        let (edited, changed) = unlock_garages(text);
        let expected = "SiiNunit\n{\n\
garage : garage.a {\n\
 status: 6\n\
 vehicles: 1\n\
 vehicles[0]: null\n\
 drivers: 1\n\
 drivers[0]: null\n\
 profit_log: profit.a\n\
}\n\
garage : garage.b {\n\
 status: 3\n\
 vehicles: 3\n\
 vehicles[0]: vehicle.t1\n\
 drivers: 1\n\
 drivers[0]: driver.1\n\
 profit_log: profit.b\n\
}\n\
garage : garage.c {\n\
 status: 6\n\
 vehicles: 0\n\
 drivers: 0\n\
 profit_log: profit.c\n\
}\n\
player : .player {\n\
 status: 0\n\
 trucks: 1\n\
 trucks[0]: vehicle.t1\n\
}\n\
vehicle : vehicle.t1 {\n\
 accessories: 0\n\
}\n\
}\n";
        assert_eq!(edited, expected);
        assert_eq!(changed, 1);
        assert_eq!(garage_unlock_stats(text), (2, 3));
        assert_eq!(garage_unlock_stats(&edited), (3, 3));
    }

    #[test]
    fn unlock_map_matches_python_expectations_and_preserves_crlf() {
        let reference: Vec<String> = ["222", "111"].iter().map(|v| v.to_string()).collect();
        let (edited, changed) = unlock_map(&map_parity_save(false), &reference, "");
        let expected = "SiiNunit\n{\n\
 visited_cities: 1\n\
 visited_cities[0]: paris\n\
 visited_cities_count: 1\n\
 visited_cities_count[0]: 2\n\
 unlocked_dealers: 1\n\
 unlocked_dealers[0]: paris\n\
 unlocked_recruitments: 1\n\
 unlocked_recruitments[0]: paris\n\
 discovered_items: 2\n\
 discovered_items[0]: 111\n\
 discovered_items[1]: 222\n\
}\n";
        assert_eq!(edited, expected);
        assert_eq!(changed, 11);
        assert_eq!(read_discovered_items(&edited), vec!["111", "222"]);

        let (crlf_edited, crlf_changed) = unlock_map(&map_parity_save(true), &reference, "");
        assert_eq!(crlf_edited, expected.replace('\n', "\r\n"));
        assert_eq!(crlf_changed, 11);
        assert!(!crlf_edited.replace("\r\n", "").contains('\n'));
        assert_eq!(read_discovered_items(&crlf_edited), vec!["111", "222"]);
    }

    #[test]
    fn character_preset_values_merge_without_lowering_existing_values() {
        let text = "SiiNunit\n{\n\
economy : economy.player {\n\
 experience_points: 103700\n\
 long_dist: 5\n\
 heavy: 3\n\
 fragile: 0\n\
 urgent: 2\n\
 mechanical: 0\n\
 adr: 7\n\
}\n\
}\n";
        let mut target = HashMap::new();
        target.insert("long_dist".to_string(), 2);
        target.insert("heavy".to_string(), 6);
        target.insert("fragile".to_string(), 4);
        target.insert("urgent".to_string(), 6);
        target.insert("mechanical".to_string(), 6);
        let (level, values) = character_preset_values(text, 999, Some(&target), -4);
        assert_eq!(level, MAX_LEVEL);
        assert_eq!(values.get("long_dist"), Some(&5));
        assert_eq!(values.get("heavy"), Some(&6));
        assert_eq!(values.get("fragile"), Some(&4));
        assert_eq!(values.get("urgent"), Some(&6));
        assert_eq!(values.get("mechanical"), Some(&6));
        assert_eq!(values.get("adr"), Some(&7));
    }
}
