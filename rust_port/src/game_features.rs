//! Conservative Rust port of `src/game_features.py`.
//!
//! Every write feature is a pure function over already-decoded text and returns
//! `(edited_text, changed_fields)`.  Only fields and arrays that already exist
//! are touched: no feature invents an SII key and report features never modify
//! the text they are given.

use std::collections::{HashMap, HashSet};

use regex::Regex;

use crate::{save_tools, sii};

/// One entry of the feature registry exposed to the UI.
pub struct Feature {
    pub key: &'static str,
    pub title: &'static str,
    pub category: &'static str,
    pub scope: &'static str,
    pub apply: fn(&str) -> (String, usize),
}

// ─── Small text helpers (mirror the Python line-based primitives) ────────────

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static feature regex")
}

/// `str::splitlines(keepends=True)` for the line endings found in SII files.
fn split_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(&text[start..=i]);
                start = i + 1;
            }
            b'\r' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    lines.push(&text[start..=i + 1]);
                    i += 1;
                } else {
                    lines.push(&text[start..=i]);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn owned_lines(text: &str) -> Vec<String> {
    split_lines(text).into_iter().map(str::to_owned).collect()
}

fn eol(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn strip_eol(line: &str) -> &str {
    if let Some(rest) = line.strip_suffix("\r\n") {
        rest
    } else if let Some(rest) = line.strip_suffix('\n') {
        rest
    } else if let Some(rest) = line.strip_suffix('\r') {
        rest
    } else {
        line
    }
}

fn leading_ws(line: &str) -> String {
    line.chars().take_while(|c| c.is_whitespace()).collect()
}

fn matching_unit(unit: &sii::UnitSpan, types: &[&str]) -> bool {
    types.is_empty() || types.iter().any(|kind| unit.unit_type == *kind)
}

fn unit_range(unit: &sii::UnitSpan, line_count: usize) -> Option<(usize, usize)> {
    if line_count == 0 || unit.start >= line_count {
        return None;
    }
    Some((unit.start, unit.end.min(line_count - 1)))
}

/// Python `_ids_of_type`: `driver` is the older spelling of `driver_ai`.
fn ids_of_type(text: &str, types: &[&str]) -> HashSet<String> {
    let expanded: Vec<&str> = types
        .iter()
        .map(|kind| {
            if *kind == "driver" {
                "driver_ai"
            } else {
                *kind
            }
        })
        .collect();
    sii::parse_units(text)
        .into_iter()
        .filter(|unit| matching_unit(unit, &expanded))
        .map(|unit| unit.id.to_owned())
        .collect()
}

fn all_ids(text: &str) -> HashSet<String> {
    sii::parse_units(text)
        .into_iter()
        .map(|unit| unit.id.to_owned())
        .collect()
}

fn has_numeric_field(text: &str, key: &str) -> bool {
    let pattern = format!(
        r"(?m)^[ \t]*{}:[ \t]*-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?",
        regex::escape(key)
    );
    re(&pattern).is_match(text)
}

fn dedupe_array(text: &str, key: &str) -> (String, usize) {
    let values = sii::array_values(text, key);
    if values.is_empty() {
        return (text.to_owned(), 0);
    }
    let mut unique: Vec<String> = Vec::new();
    for value in &values {
        if !unique.contains(value) {
            unique.push(value.clone());
        }
    }
    if unique.len() == values.len() {
        return (text.to_owned(), 0);
    }
    let edited = sii::replace_array(text, key, &unique);
    // `_replace_array` in Python rewrites the scalar count plus every item.
    (edited, unique.len() + 1)
}

const LOG_KEYS: &[&str] = &[
    "stats_data",
    "acc_distance_free",
    "acc_distance_on_job",
    "history_age",
];

fn zero_logs(text: &str) -> (String, usize) {
    sii::set_field_in_units(text, &["profit_log"], LOG_KEYS, "0", None)
}

fn zero_indexed_field(
    text: &str,
    types: &[&str],
    key: &str,
    ids: Option<&HashSet<String>>,
) -> (String, usize) {
    let pattern = format!(
        r"^(\s*{}\[\d+\]\s*:\s*)(-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)",
        regex::escape(key)
    );
    let field = re(&pattern);
    let mut lines = owned_lines(text);
    let mut changed = 0usize;
    let units = sii::parse_units(text);
    for unit in units {
        if !matching_unit(&unit, types) {
            continue;
        }
        if let Some(wanted) = ids {
            if !wanted.contains(&unit.id) {
                continue;
            }
        }
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        for index in start..=end {
            if let Some(caps) = field.captures(&lines[index]) {
                let prefix = caps.get(1).map_or("", |m| m.as_str()).to_owned();
                let newline = eol(&lines[index]);
                lines[index] = format!("{}0{}", prefix, newline);
                changed += 1;
            }
        }
    }
    (lines.concat(), changed)
}

fn number_after(block: &str, key: &str) -> Option<i64> {
    let pattern = format!(r"(?m)^[ \t]*{}:[ \t]*(\d+)[ \t]*\r?$", regex::escape(key));
    re(&pattern)
        .captures(block)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
}

fn find_zero_line(
    lines: &[String],
    start: usize,
    end: usize,
    key: &str,
    allow_one: bool,
) -> Option<usize> {
    let digits = if allow_one { "[01]" } else { "0" };
    let pattern = format!(
        r"^([ \t]*){}:[ \t]*{}[ \t]*\r?$",
        regex::escape(key),
        digits
    );
    let field = re(&pattern);
    (start..=end).find(|&index| field.is_match(strip_eol(&lines[index])))
}

// ─── Economy and skills ──────────────────────────────────────────────────────

fn money_max(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "money_account") {
        return (text.to_owned(), 0);
    }
    save_tools::set_money(text, "999999999")
}

fn money_million(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "money_account") {
        return (text.to_owned(), 0);
    }
    let current = save_tools::read_money(text);
    let amount = current.saturating_add(1_000_000);
    save_tools::set_money(text, &amount.to_string())
}

fn money_billion(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "money_account") {
        return (text.to_owned(), 0);
    }
    let current = save_tools::read_money(text);
    let amount = current.saturating_add(1_000_000_000);
    save_tools::set_money(text, &amount.to_string())
}

fn money_half(text: &str) -> (String, usize) {
    // A blank or malformed placeholder must never become `money_account: 0`.
    if !has_numeric_field(text, "money_account") {
        return (text.to_owned(), 0);
    }
    let current = save_tools::read_money(text);
    let half = (current / 2).max(0);
    save_tools::set_money(text, &half.to_string())
}

fn xp_max(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "experience_points") {
        return (text.to_owned(), 0);
    }
    save_tools::set_experience(text, "1000000000")
}

fn xp_million(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "experience_points") {
        return (text.to_owned(), 0);
    }
    let current = save_tools::read_player_xp(text);
    save_tools::set_experience(text, &(current + 1_000_000).to_string())
}

fn level_max(text: &str) -> (String, usize) {
    if !has_numeric_field(text, "experience_points") {
        return (text.to_owned(), 0);
    }
    save_tools::set_level(text, 100)
}

fn skill_values(maximum: i64, adr: i64) -> HashMap<String, i64> {
    let mut values = HashMap::new();
    for &key in save_tools::SKILL_KEYS.iter() {
        values.insert(key.to_owned(), maximum);
    }
    values.insert("adr".to_owned(), adr);
    values
}

fn skills_truck_max(text: &str) -> (String, usize) {
    let values = skill_values(save_tools::MAX_SKILL as i64, save_tools::MAX_ADR as i64);
    save_tools::set_skills(text, &values, None)
}

fn skills_bus_max(text: &str) -> (String, usize) {
    // Every entry of `BUS_SKILL_MAX_LEVEL` in the Python source is 3.
    let mut values = HashMap::new();
    for &key in save_tools::BUS_SKILL_KEYS.iter() {
        values.insert(key.to_owned(), 3_i64);
    }
    save_tools::set_skills(text, &values, None)
}

fn skills_professional(text: &str) -> (String, usize) {
    skill_values_set(text, 3, 0)
}

fn skill_values_set(text: &str, rank: i64, adr: i64) -> (String, usize) {
    let values = skill_values(rank, adr);
    save_tools::set_skills(text, &values, None)
}

fn skills_eco(text: &str) -> (String, usize) {
    let mut values = skill_values(1, 0);
    values.insert("long_dist".to_owned(), save_tools::MAX_SKILL as i64);
    values.insert("mechanical".to_owned(), save_tools::MAX_SKILL as i64);
    save_tools::set_skills(text, &values, None)
}

fn skills_adr_only(text: &str) -> (String, usize) {
    let mut values = HashMap::new();
    values.insert("adr".to_owned(), save_tools::MAX_ADR as i64);
    save_tools::set_skills(text, &values, None)
}

fn skills_reset(text: &str) -> (String, usize) {
    skill_values_set(text, 0, 0)
}

fn drivers_skills_max(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["driver"]);
    let values = skill_values(save_tools::MAX_SKILL as i64, save_tools::MAX_ADR as i64);
    save_tools::set_skills(text, &values, Some(&ids))
}

fn drivers_adr_max(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["driver"]);
    let mut values = HashMap::new();
    values.insert("adr".to_owned(), save_tools::MAX_ADR as i64);
    save_tools::set_skills(text, &values, Some(&ids))
}

fn drivers_xp_max(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["driver"]);
    sii::set_field_in_units(text, &[], &["experience_points"], "1000000", Some(&ids))
}

// ─── Fleet maintenance ───────────────────────────────────────────────────────

const UNFIXABLE_KEYS: &[&str] = &[
    "engine_wear_unfixable",
    "transmission_wear_unfixable",
    "cabin_wear_unfixable",
    "chassis_wear_unfixable",
    "body_wear_unfixable",
    "paint_wear_unfixable",
];
const WEAR_KEYS: &[&str] = &[
    "chassis_wear",
    "engine_wear",
    "transmission_wear",
    "cabin_wear",
    "body_wear",
    "paint_wear",
];
const ODOMETER_KEYS: &[&str] = &["odometer", "integrity_odometer", "trip_distance_km"];

fn repair_in_units(
    text: &str,
    ids: Option<&HashSet<String>>,
    unfixable_only: bool,
) -> (String, usize) {
    let types = ["vehicle", "trailer"];
    let mut edited = text.to_owned();
    let mut total = 0usize;
    for &key in UNFIXABLE_KEYS {
        let (next, count) = sii::set_field_in_units(&edited, &types, &[key], "0", ids);
        edited = next;
        total += count;
    }
    let (next, count) = zero_indexed_field(&edited, &types, "wheels_wear_unfixable", ids);
    edited = next;
    total += count;
    if !unfixable_only {
        for &key in WEAR_KEYS {
            let (next, count) = sii::set_field_in_units(&edited, &types, &[key], "0", ids);
            edited = next;
            total += count;
        }
        let (next, count) = zero_indexed_field(&edited, &types, "wheels_wear", ids);
        edited = next;
        total += count;
    }
    (edited, total)
}

fn repair_all(text: &str) -> (String, usize) {
    repair_in_units(text, None, false)
}

/// Repair exactly one owned vehicle or trailer, never a dealer offer.
pub fn repair_one(text: &str, unit_id: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["vehicle", "trailer"]);
    if !ids.contains(unit_id) {
        return (text.to_owned(), 0);
    }
    repair_in_units(text, Some(&HashSet::from([unit_id.to_owned()])), false)
}

/// Refuel exactly one owned vehicle or trailer.
pub fn refuel_one(text: &str, unit_id: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["vehicle", "trailer"]);
    if !ids.contains(unit_id) {
        return (text.to_owned(), 0);
    }
    refuel_units(text, Some(&HashSet::from([unit_id.to_owned()])))
}

/// Reset one owned vehicle/trailer odometer set.
pub fn odometer_one(text: &str, unit_id: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["vehicle", "trailer"]);
    if !ids.contains(unit_id) {
        return (text.to_owned(), 0);
    }
    reset_odometers(text, Some(&HashSet::from([unit_id.to_owned()])))
}

fn repair_unfixable(text: &str) -> (String, usize) {
    repair_in_units(text, None, true)
}

fn repair_trucks_only(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["vehicle"]);
    repair_in_units(text, Some(&ids), false)
}

fn repair_trailers_only(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["trailer"]);
    repair_in_units(text, Some(&ids), false)
}

fn refuel_units(text: &str, ids: Option<&HashSet<String>>) -> (String, usize) {
    let pattern =
        r"^(\s*fuel_relative\s*:\s*)(&[0-9a-fA-F]+|-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)";
    let field = re(pattern);
    let mut lines = owned_lines(text);
    let mut changed = 0usize;
    for unit in sii::parse_units(text) {
        if !matching_unit(&unit, &["vehicle", "trailer"]) {
            continue;
        }
        if let Some(wanted) = ids {
            if !wanted.contains(&unit.id) {
                continue;
            }
        }
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        for index in start..=end {
            if let Some(caps) = field.captures(&lines[index]) {
                let prefix = caps.get(1).map_or("", |m| m.as_str()).to_owned();
                let old = caps.get(2).map_or("", |m| m.as_str());
                let value = if old.starts_with('&') {
                    "&3f800000"
                } else {
                    "1"
                };
                lines[index] = format!("{}{}{}", prefix, value, eol(&lines[index]));
                changed += 1;
            }
        }
    }
    (lines.concat(), changed)
}

fn refuel_all(text: &str) -> (String, usize) {
    refuel_units(text, None)
}

fn refuel_half(text: &str) -> (String, usize) {
    sii::set_field_in_units(
        text,
        &["vehicle", "trailer"],
        &["fuel_relative"],
        "&3f000000",
        None,
    )
}

fn refuel_trucks_only(text: &str) -> (String, usize) {
    sii::set_field_in_units(text, &["vehicle"], &["fuel_relative"], "&3f800000", None)
}

fn refuel_trailers_only(text: &str) -> (String, usize) {
    sii::set_field_in_units(text, &["trailer"], &["fuel_relative"], "&3f800000", None)
}

fn reset_odometers(text: &str, ids: Option<&HashSet<String>>) -> (String, usize) {
    let types = ["vehicle", "trailer"];
    let mut edited = text.to_owned();
    let mut total = 0usize;
    for &key in ODOMETER_KEYS {
        let (next, count) = sii::set_field_in_units(&edited, &types, &[key], "0", ids);
        edited = next;
        total += count;
    }
    (edited, total)
}

fn odometers_all(text: &str) -> (String, usize) {
    reset_odometers(text, None)
}

fn odometers_trucks(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["vehicle"]);
    reset_odometers(text, Some(&ids))
}

fn odometers_trailers(text: &str) -> (String, usize) {
    let ids = ids_of_type(text, &["trailer"]);
    reset_odometers(text, Some(&ids))
}

fn profit_logs_reset(text: &str) -> (String, usize) {
    zero_logs(text)
}

/// Reset the profit log linked to one selected vehicle, never another truck's.
pub fn profit_log_reset_one(text: &str, unit_id: &str) -> (String, usize) {
    let lines = owned_lines(text);
    let link = re(r"^\s*profit_log\s*:\s*([\w.]+)");
    let mut target: Option<String> = None;
    for unit in sii::parse_units(text) {
        if unit.unit_type != "vehicle" || unit.id != unit_id {
            continue;
        }
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        for line in &lines[start..=end] {
            if let Some(caps) = link.captures(line) {
                target = Some(caps[1].to_owned());
                break;
            }
        }
    }
    let Some(target) = target else {
        return (text.to_owned(), 0);
    };
    let ids = HashSet::from([target]);
    sii::set_field_in_units(text, &["profit_log"], LOG_KEYS, "0", Some(&ids))
}

// ─── Map, garages, crash safety ──────────────────────────────────────────────

fn discovered_items(text: &str) -> Vec<String> {
    sii::array_values(text, "discovered_items")
        .into_iter()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

fn discovery_only(text: &str) -> (String, usize) {
    let mut unique: Vec<String> = Vec::new();
    for value in discovered_items(text) {
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    if unique.is_empty() || sii::array_values(text, "discovered_items").is_empty() {
        return (text.to_owned(), 0);
    }
    let edited = sii::replace_array(text, "discovered_items", &unique);
    (edited, unique.len() + 1)
}

fn map_dedupe(text: &str) -> (String, usize) {
    let mut edited = text.to_owned();
    let mut total = 0usize;
    let cities = sii::array_values(&edited, "visited_cities");
    let counts = sii::array_values(&edited, "visited_cities_count");
    if !cities.is_empty() && cities.len() == counts.len() {
        // Parallel arrays: keep the first count for each city in both arrays.
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (city, count) in cities.iter().zip(counts.iter()) {
            if !pairs.iter().any(|(known, _)| known == city) {
                pairs.push((city.clone(), count.clone()));
            }
        }
        if pairs.len() < cities.len() {
            let city_values: Vec<String> = pairs.iter().map(|(city, _)| city.clone()).collect();
            let count_values: Vec<String> = pairs.iter().map(|(_, count)| count.clone()).collect();
            edited = sii::replace_array(&edited, "visited_cities", &city_values);
            total += city_values.len() + 1;
            edited = sii::replace_array(&edited, "visited_cities_count", &count_values);
            total += count_values.len() + 1;
        }
    }
    for key in [
        "discovered_items",
        "unlocked_dealers",
        "unlocked_recruitments",
    ] {
        let (next, count) = dedupe_array(&edited, key);
        edited = next;
        total += count;
    }
    (edited, total)
}

fn garage_is_open(status: Option<i64>, vehicles: i64) -> bool {
    matches!(status, Some(2) | Some(3) | Some(6)) || (status == Some(1) && vehicles > 0)
}

fn open_garages(text: &str, placeholders_only: bool) -> (String, usize) {
    let mut lines = owned_lines(text);
    let units: Vec<sii::UnitSpan> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "garage")
        .collect();
    let mut changed = 0usize;
    for unit in units.into_iter().rev() {
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        let block = lines[start..=end].concat();
        let status = number_after(&block, "status");
        let vehicles = number_after(&block, "vehicles").unwrap_or(0);
        let drivers = number_after(&block, "drivers").unwrap_or(0);
        let needs_work = if placeholders_only {
            status == Some(1) && vehicles == 0 && drivers == 0
        } else {
            !garage_is_open(status, vehicles)
        };
        if !needs_work || !block.contains("profit_log:") {
            continue;
        }
        let (Some(status_index), Some(vehicle_index), Some(driver_index)) = (
            find_zero_line(&lines, start, end, "status", true),
            find_zero_line(&lines, start, end, "vehicles", false),
            find_zero_line(&lines, start, end, "drivers", false),
        ) else {
            continue;
        };
        let status_indent = leading_ws(&lines[status_index]);
        let status_eol = eol(&lines[status_index]);
        // Insert from the bottom up so earlier line numbers stay valid.
        let driver_indent = leading_ws(&lines[driver_index]);
        let driver_eol = eol(&lines[driver_index]);
        lines.splice(
            driver_index..=driver_index,
            [
                format!("{}drivers: 1{}", driver_indent, driver_eol),
                format!("{}drivers[0]: null{}", driver_indent, driver_eol),
            ],
        );
        let vehicle_indent = leading_ws(&lines[vehicle_index]);
        let vehicle_eol = eol(&lines[vehicle_index]);
        lines.splice(
            vehicle_index..=vehicle_index,
            [
                format!("{}vehicles: 1{}", vehicle_indent, vehicle_eol),
                format!("{}vehicles[0]: null{}", vehicle_indent, vehicle_eol),
            ],
        );
        lines[status_index] = format!("{}status: 6{}", status_indent, status_eol);
        changed += 1;
    }
    (lines.concat(), changed)
}

fn garages_open_all(text: &str) -> (String, usize) {
    open_garages(text, false)
}

/// Expand a numeric array field in one SII block to `count` null slots.
/// Existing entries are dropped: an upgraded garage starts empty anyway.
fn expand_empty_array(lines: &mut Vec<String>, start: usize, end: usize, key: &str, count: usize) -> Option<usize> {
    let header = re(&format!(
        r"^([ \t]*){}:[ \t]*\d+[ \t]*\r?$",
        regex::escape(key)
    ));
    let Some(index) = (start..=end).find(|&i| header.is_match(strip_eol(&lines[i]))) else {
        return None;
    };
    let indent = leading_ws(&lines[index]);
    let eol = eol(&lines[index]);
    let member = re(&format!(
        r"^[ \t]*{}\[\d+\]:",
        regex::escape(key)
    ));
    let mut cursor = index + 1;
    let mut removed = 0usize;
    while cursor <= end && member.is_match(strip_eol(&lines[cursor])) {
        lines.remove(cursor);
        removed += 1;
    }
    lines[index] = format!("{}{}: {}{}", indent, key, count, eol);
    for slot in 0..count {
        lines.insert(
            index + 1 + slot,
            format!("{}{}[{}]: null{}", indent, key, slot, eol),
        );
    }
    Some(end.saturating_sub(removed) + count)
}

/// `(already_upgraded, total_garages)` for the upgrade panel/status message.
pub fn garages_upgrade_stats(text: &str) -> (usize, usize) {
    let units: Vec<sii::UnitSpan> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "garage")
        .collect();
    let lines = crate::save_tools::split_lines_keepends(text);
    let mut upgraded = 0usize;
    for unit in &units {
        let end = unit.end.min(lines.len().saturating_sub(1));
        if end < unit.start {
            continue;
        }
        let block = lines[unit.start..=end].concat();
        if number_after(&block, "vehicles").unwrap_or(0) >= 6
            && number_after(&block, "drivers").unwrap_or(0) >= 6
            && number_after(&block, "trailers").unwrap_or(0) >= 4
            && number_after(&block, "status") == Some(6)
        {
            upgraded += 1;
        }
    }
    (upgraded, units.len())
}

/// Find a numeric field line anywhere in a block (not just 0/1).
fn find_number_line(lines: &[String], start: usize, end: usize, key: &str) -> Option<usize> {
    let pattern = format!(
        r"^([ \t]*){}:[ \t]*\d+[ \t]*\r?$",
        regex::escape(key)
    );
    let re = re(&pattern);
    (start..=end).find(|&index| re.is_match(strip_eol(&lines[index])))
}

/// Fully upgrade every purchased garage: maximum vehicle, driver and trailer
/// slots and an open status.  Garages that were never bought are untouched.
pub fn garages_upgrade_all(text: &str) -> (String, usize) {
    let mut lines = owned_lines(text);
    let units: Vec<sii::UnitSpan> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "garage")
        .collect();
    let mut changed = 0usize;
    for unit in units.into_iter().rev() {
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        let block = lines[start..=end].concat();
        // `profit_log` is only present on garages the player actually owns.
        if !block.contains("profit_log:") {
            continue;
        }
        let status = number_after(&block, "status");
        let vehicles = number_after(&block, "vehicles").unwrap_or(0);
        if !garage_is_open(status, vehicles) {
            continue;
        }
        let mut touched = false;
        let mut end = end;
        // Bottom-up keeps earlier line indices valid as arrays grow.
        if let Some(new_end) = expand_empty_array(&mut lines, start, end, "trailers", 4) {
            end = new_end;
            touched = true;
        }
        if let Some(new_end) = expand_empty_array(&mut lines, start, end, "drivers", 6) {
            end = new_end;
            touched = true;
        }
        if let Some(new_end) = expand_empty_array(&mut lines, start, end, "vehicles", 6) {
            end = new_end;
            touched = true;
        }
        if let Some(index) = find_number_line(&lines, start, end, "status") {
            let indent = leading_ws(&lines[index]);
            let eol = eol(&lines[index]);
            lines[index] = format!("{}status: 6{}", indent, eol);
            touched = true;
        }
        if touched {
            changed += 1;
        }
    }
    (lines.concat(), changed)
}

fn garages_repair_placeholders(text: &str) -> (String, usize) {
    open_garages(text, true)
}

fn garages_clear_dangling(text: &str) -> (String, usize) {
    let known = all_ids(text);
    let reference = re(r"^(\s*(?:vehicles|drivers)\[\d+\]\s*:\s*)([\w.]+)");
    let mut lines = owned_lines(text);
    let units: Vec<sii::UnitSpan> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "garage")
        .collect();
    let mut changed = 0usize;
    for unit in units.into_iter().rev() {
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        for index in start..=end {
            if let Some(caps) = reference.captures(&lines[index]) {
                let id = caps.get(2).map_or("", |m| m.as_str());
                if id == "null" || known.contains(id) {
                    continue;
                }
                let prefix = caps.get(1).map_or("", |m| m.as_str()).to_owned();
                lines[index] = format!("{}null{}", prefix, eol(&lines[index]));
                changed += 1;
            }
        }
    }
    (lines.concat(), changed)
}

fn repair_crash_risks(text: &str) -> (String, usize) {
    // Python `repair_crash_risks` returns a count per fix; the feature contract
    // is a single integer, so sum the two counts exactly like the registry does.
    let (after_paths, paths) = repair_absolute_data_paths(text);
    let (edited, garages) = open_garages(&after_paths, true);
    (edited, paths + garages)
}

fn repair_absolute_data_paths(text: &str) -> (String, usize) {
    let broken = re(r#"^(\s*data_path:\s*")def/"#);
    let mut lines = owned_lines(text);
    let mut changed = 0usize;
    for line in &mut lines {
        if broken.is_match(line) {
            *line = broken
                .replace(line, |caps: &regex::Captures| {
                    format!("{}/def/", caps.get(1).map_or("", |m| m.as_str()))
                })
                .into_owned();
            changed += 1;
        }
    }
    (lines.concat(), changed)
}

const MODE_FLAG_BITS: &[(&str, i64)] = &[("truck", 1), ("bus", 16), ("car", 32)];
const ALL_MODE_FLAGS: i64 = 689;

pub fn set_vehicle_mode_for_game(text: &str, mode: &str, game: &str) -> (String, usize) {
    set_vehicle_mode(text, mode, game)
}

fn set_vehicle_mode(text: &str, mode: &str, game: &str) -> (String, usize) {
    let allowed: &[&str] = match game {
        "ets2" => &["truck", "bus"],
        "ats" => &["truck", "car"],
        _ => &[],
    };
    if !allowed.contains(&mode) {
        return (text.to_owned(), 0);
    }
    let bit = MODE_FLAG_BITS
        .iter()
        .find(|(name, _)| *name == mode)
        .map(|(_, bit)| *bit)
        .unwrap_or(0);
    let mine = re(r"^(\s*my_vehicles_mode\s*:\s*)\S+");
    let assigned = re(r"^(\s*assigned_vehicles_mode\s*:\s*)\S+");
    let flags = re(r"^(\s*vehicle_mode_flags\s*:\s*)(\d+)");
    let mut lines = owned_lines(text);
    let mut total = 0usize;
    let units: Vec<sii::UnitSpan> = sii::parse_units(text)
        .into_iter()
        .filter(|unit| unit.unit_type == "player")
        .collect();
    for unit in units.into_iter().rev() {
        let Some((start, end)) = unit_range(&unit, lines.len()) else {
            continue;
        };
        for index in start..=end {
            let mut line = lines[index].clone();
            if mine.is_match(&line) {
                line = mine
                    .replace(&line, |caps: &regex::Captures| {
                        format!("{}{}", caps.get(1).map_or("", |m| m.as_str()), mode)
                    })
                    .into_owned();
                total += 1;
            }
            if assigned.is_match(&line) {
                line = assigned
                    .replace(&line, |caps: &regex::Captures| {
                        format!("{}{}", caps.get(1).map_or("", |m| m.as_str()), mode)
                    })
                    .into_owned();
                total += 1;
            }
            if let Some(caps) = flags.captures(&line) {
                let current = caps
                    .get(2)
                    .and_then(|m| m.as_str().parse::<i64>().ok())
                    .unwrap_or(0);
                let mut value = current | bit;
                if mode != "truck" {
                    value |= ALL_MODE_FLAGS;
                }
                line = flags
                    .replace(&line, |c: &regex::Captures| {
                        format!("{}{}", c.get(1).map_or("", |m| m.as_str()), value)
                    })
                    .into_owned();
                total += 1;
            }
            lines[index] = line;
        }
    }
    (lines.concat(), total)
}

fn career_mode_truck(text: &str) -> (String, usize) {
    set_vehicle_mode(text, "truck", "ats")
}

fn career_mode_alt(text: &str) -> (String, usize) {
    set_vehicle_mode(text, "car", "ats")
}

// ─── config.cfg ──────────────────────────────────────────────────────────────

const CONFIG_KEYS: &[&str] = &[
    "g_developer",
    "g_console",
    "t_limit_fps",
    "t_locked_fps",
    "g_traffic",
    "r_buffer_page_size",
    "g_save_format",
    "g_lang",
];

fn valid_cvar(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

fn config_get(text: &str, key: &str, default: &str) -> String {
    let pattern = format!(
        r#"(?m)^[ \t]*;?[ \t]*uset[ \t]+{}[ \t]+"([^"]*)""#,
        regex::escape(key)
    );
    match re(&pattern).captures(text) {
        Some(caps) => caps[1].to_owned(),
        None => default.to_owned(),
    }
}

/// Port of `save_tools.config_set`: replace an existing `uset` line, or append
/// a known cvar at the end of `config.cfg`.  Only allow-listed keys reach this
/// function, so no unknown/invented config entry can be written.
fn config_set(text: &str, key: &str, value: &str) -> String {
    if !valid_cvar(key) {
        return text.to_owned();
    }
    let pattern = format!(
        r#"(?m)^([ \t]*;?[ \t]*uset[ \t]+{}[ \t]+")[^"]*(")"#,
        regex::escape(key)
    );
    let field = re(&pattern);
    if field.is_match(text) {
        field
            .replace_all(text, |caps: &regex::Captures| {
                format!(
                    "{}{}{}",
                    caps.get(1).map_or("", |m| m.as_str()),
                    value,
                    caps.get(2).map_or("", |m| m.as_str())
                )
            })
            .into_owned()
    } else {
        format!(
            "{}\nuset {} \"{}\"\n",
            text.trim_end_matches(['\r', '\n']),
            key,
            value
        )
    }
}

fn config_set_value(text: &str, key: &str, value: &str) -> (String, usize) {
    if !valid_cvar(key) {
        return (text.to_owned(), 0);
    }
    let before = config_get(text, key, "");
    let edited = config_set(text, key, value);
    let changed = usize::from(before != value);
    (edited, changed)
}

fn config_set_known(text: &str, key: &str, value: &str) -> (String, usize) {
    if !CONFIG_KEYS.contains(&key) {
        return (text.to_owned(), 0);
    }
    config_set_value(text, key, value)
}

fn config_console_on(text: &str) -> (String, usize) {
    let (edited, a) = config_set_known(text, "g_developer", "1");
    let (edited, b) = config_set_known(&edited, "g_console", "1");
    (edited, a + b)
}

fn config_console_off(text: &str) -> (String, usize) {
    let (edited, a) = config_set_known(text, "g_developer", "0");
    let (edited, b) = config_set_known(&edited, "g_console", "0");
    (edited, a + b)
}

fn config_plaintext_saves(text: &str) -> (String, usize) {
    config_set_known(text, "g_save_format", "2")
}

fn config_binary_saves(text: &str) -> (String, usize) {
    config_set_known(text, "g_save_format", "0")
}

fn config_fps_unlimited(text: &str) -> (String, usize) {
    let (edited, a) = config_set_known(text, "t_limit_fps", "0");
    let (edited, _) = config_set_known(&edited, "t_locked_fps", "0");
    (edited, a)
}

fn config_fps_60(text: &str) -> (String, usize) {
    let (edited, a) = config_set_known(text, "t_limit_fps", "1");
    let (edited, _) = config_set_known(&edited, "t_locked_fps", "60");
    (edited, a)
}

fn config_fps_120(text: &str) -> (String, usize) {
    let (edited, a) = config_set_known(text, "t_limit_fps", "1");
    let (edited, _) = config_set_known(&edited, "t_locked_fps", "120");
    (edited, a)
}

fn config_traffic_off(text: &str) -> (String, usize) {
    config_set_known(text, "g_traffic", "0.0")
}

fn config_traffic_full(text: &str) -> (String, usize) {
    config_set_known(text, "g_traffic", "1.0")
}

fn config_page_size_20(text: &str) -> (String, usize) {
    config_set_known(text, "r_buffer_page_size", "20")
}

fn config_page_size_default(text: &str) -> (String, usize) {
    config_set_known(text, "r_buffer_page_size", "10")
}

fn config_dedupe(text: &str) -> (String, usize) {
    let use_line = re(r"^\s*;?\s*uset\s+([\w.]+)\s+");
    let lines = owned_lines(text);
    let mut last: HashMap<String, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(caps) = use_line.captures(line) {
            last.insert(caps[1].to_owned(), index);
        }
    }
    let mut drop = HashSet::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(caps) = use_line.captures(line) {
            if last.get(&caps[1]) != Some(&index) {
                drop.insert(index);
            }
        }
    }
    if drop.is_empty() {
        return (text.to_owned(), 0);
    }
    let edited: String = lines
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !drop.contains(index))
        .map(|(_, line)| line)
        .collect();
    (edited, drop.len())
}

const GRAPHICS_LOW: &[(&str, &str)] = &[
    ("g_gfx_quality", "-1"),
    ("g_gfx_advanced", "0"),
    ("g_veg_detail", "0"),
    ("g_grass_density", "0"),
    ("g_reflection", "0"),
    ("g_rain_reflection", "0"),
    ("r_texture_detail", "1"),
    ("r_anisotropy_factor", "0"),
    ("r_sun_shadow_quality", "0"),
    ("r_sun_shadow_texture_size", "512"),
    ("r_fake_shadows", "0"),
    ("r_ssao", "0"),
    ("r_sunshafts", "0"),
    ("r_cloud_shadows", "0"),
    ("r_mirror_scale_x", "0.5"),
    ("r_mirror_scale_y", "0.5"),
    ("r_mirror_view_distance", "80"),
    ("r_mlaa", "0"),
    ("r_scale_x", "0.75"),
    ("r_scale_y", "0.75"),
];

const GRAPHICS_ULTRA: &[(&str, &str)] = &[
    ("g_gfx_quality", "-1"),
    ("g_gfx_advanced", "1"),
    ("g_veg_detail", "2"),
    ("g_grass_density", "2"),
    ("g_reflection", "3"),
    ("g_rain_reflection", "3"),
    ("r_texture_detail", "0"),
    ("r_anisotropy_factor", "1"),
    ("r_sun_shadow_quality", "4"),
    ("r_sun_shadow_texture_size", "4096"),
    ("r_fake_shadows", "2"),
    ("r_ssao", "1"),
    ("r_sunshafts", "1"),
    ("r_cloud_shadows", "1"),
    ("r_mirror_scale_x", "1"),
    ("r_mirror_scale_y", "1"),
    ("r_mirror_view_distance", "160"),
    ("r_mlaa", "1"),
    ("r_scale_x", "1"),
    ("r_scale_y", "1"),
];

const FPS_BEST: &[(&str, &str)] = &[
    ("r_vsync", "0"),
    ("t_limit_fps", "60"),
    ("t_locked_fps", "60"),
    ("g_fps", "1"),
    // Prevent the game from slowing down when the real FPS drops below the
    // locked value (e.g. 40 FPS on weaker hardware).  Without this the
    // simulation runs at FPS/locked_fps instead of normal speed.
    ("g_ignore_low_fps", "1"),
];

const FPS_QUALITY: &[(&str, &str)] = &[
    ("r_vsync", "1"),
    ("t_limit_fps", "60"),
    ("t_locked_fps", "60"),
    ("g_fps", "0"),
    ("g_ignore_low_fps", "1"),
];

fn apply_preset(text: &str, preset: &[(&str, &str)]) -> (String, usize) {
    let mut edited = text.to_owned();
    let mut total = 0usize;
    for &(key, value) in preset {
        let (next, count) = config_set_value(&edited, key, value);
        edited = next;
        total += count;
    }
    (edited, total)
}

fn graphics_low(text: &str) -> (String, usize) {
    apply_preset(text, GRAPHICS_LOW)
}

fn graphics_ultra(text: &str) -> (String, usize) {
    apply_preset(text, GRAPHICS_ULTRA)
}

fn fps_best(text: &str) -> (String, usize) {
    apply_preset(text, FPS_BEST)
}

fn fps_quality(text: &str) -> (String, usize) {
    apply_preset(text, FPS_QUALITY)
}

// ─── profile.sii ─────────────────────────────────────────────────────────────

fn set_language_profile(text: &str, language: &str) -> (String, usize) {
    let field = re(r#"(g_lang:\s*")[^"]*(")"#);
    let edited = field
        .replace_all(text, |caps: &regex::Captures| {
            format!(
                "{}{}{}",
                caps.get(1).map_or("", |m| m.as_str()),
                language,
                caps.get(2).map_or("", |m| m.as_str())
            )
        })
        .into_owned();
    let changed = usize::from(edited != text);
    (edited, changed)
}

fn profile_language_ru(text: &str) -> (String, usize) {
    set_language_profile(text, "ru_ru")
}

fn profile_language_en(text: &str) -> (String, usize) {
    set_language_profile(text, "en_gb")
}

fn active_mods(text: &str) -> Vec<String> {
    re(r#"active_mods\[\d+\]\s*:\s*"([^"]+)""#)
        .captures_iter(text)
        .map(|caps| caps[1].to_owned())
        .collect()
}

fn set_active_mods(text: &str, keys: &[String]) -> (String, usize) {
    let mut unique: Vec<String> = Vec::new();
    for key in keys {
        if !unique.contains(key) {
            unique.push(key.clone());
        }
    }
    let mut lines = owned_lines(text);
    let scalar = re(r"^\s*active_mods\s*:\s*\d+\s*$");
    let indexed = re(r"^\s*active_mods\[\d+\]\s*:");
    let scalar_index = (0..lines.len()).find(|&i| scalar.is_match(strip_eol(&lines[i])));
    let indexed_indices: Vec<usize> = (0..lines.len())
        .filter(|&i| indexed.is_match(strip_eol(&lines[i])))
        .collect();
    if scalar_index.is_none() && indexed_indices.is_empty() {
        return (text.to_owned(), 0);
    }
    let first = scalar_index.unwrap_or(indexed_indices[0]);
    let last = indexed_indices
        .last()
        .copied()
        .or(scalar_index)
        .unwrap_or(first);
    let indent = leading_ws(&lines[first]);
    let newline = eol(&lines[first]);
    let mut replacement = Vec::with_capacity(unique.len() + 1);
    replacement.push(format!(
        "{}active_mods: {}{}",
        indent,
        unique.len(),
        newline
    ));
    for (index, key) in unique.iter().enumerate() {
        replacement.push(format!(
            "{}active_mods[{}]: \"{}\"{}",
            indent, index, key, newline
        ));
    }
    lines.splice(first..=last, replacement);
    (lines.concat(), unique.len())
}

fn profile_mods_dedupe(text: &str) -> (String, usize) {
    let keys = active_mods(text);
    let mut unique: Vec<String> = Vec::new();
    for key in &keys {
        if !unique.contains(key) {
            unique.push(key.clone());
        }
    }
    if unique.len() == keys.len() {
        return (text.to_owned(), 0);
    }
    set_active_mods(text, &unique)
}

fn profile_mods_sort(text: &str) -> (String, usize) {
    let mut keys = active_mods(text);
    keys.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    set_active_mods(text, &keys)
}

fn profile_mods_reverse(text: &str) -> (String, usize) {
    let mut keys = active_mods(text);
    keys.reverse();
    set_active_mods(text, &keys)
}

fn profile_mods_clear(text: &str) -> (String, usize) {
    set_active_mods(text, &[])
}

// ─── Read-only reports ───────────────────────────────────────────────────────
// The registry's `apply` signature cannot carry a report string, so these
// functions are strict no-ops on the text.  The reporting UI reads the same
// state through the read helpers in `sii`/`save_tools` directly.

fn report_noop(text: &str) -> (String, usize) {
    (text.to_owned(), 0)
}

fn report_inventory(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_duplicate_ids(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_garages(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_map(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_skills(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_drivers(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_config(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_mods(text: &str) -> (String, usize) {
    report_noop(text)
}

fn report_crash_risks(text: &str) -> (String, usize) {
    report_noop(text)
}

// ─── Registry (exact port of Python lines 652-730) ───────────────────────────

/// The 68 features shown in the "Фичи" panel, in the original order.
pub static FEATURES: &[Feature] = &[
    Feature {
        key: "money_max",
        title: "Деньги: максимум",
        category: "Карьера",
        scope: "save",
        apply: money_max,
    },
    Feature {
        key: "money_million",
        title: "Деньги: +1 млн",
        category: "Карьера",
        scope: "save",
        apply: money_million,
    },
    Feature {
        key: "money_billion",
        title: "Деньги: +1 млрд",
        category: "Карьера",
        scope: "save",
        apply: money_billion,
    },
    Feature {
        key: "money_half",
        title: "Деньги: оставить половину",
        category: "Карьера",
        scope: "save",
        apply: money_half,
    },
    Feature {
        key: "xp_max",
        title: "Опыт: максимум",
        category: "Карьера",
        scope: "save",
        apply: xp_max,
    },
    Feature {
        key: "xp_million",
        title: "Опыт: +1 млн",
        category: "Карьера",
        scope: "save",
        apply: xp_million,
    },
    Feature {
        key: "level_max",
        title: "Уровень: 100",
        category: "Карьера",
        scope: "save",
        apply: level_max,
    },
    Feature {
        key: "skills_truck_max",
        title: "Навыки фур: максимум",
        category: "Навыки",
        scope: "save",
        apply: skills_truck_max,
    },
    Feature {
        key: "skills_bus_max",
        title: "Навыки автобусов: максимум",
        category: "Навыки",
        scope: "save",
        apply: skills_bus_max,
    },
    Feature {
        key: "skills_professional",
        title: "Навыки: профи (3)",
        category: "Навыки",
        scope: "save",
        apply: skills_professional,
    },
    Feature {
        key: "skills_eco",
        title: "Навыки: эко-дальнобой",
        category: "Навыки",
        scope: "save",
        apply: skills_eco,
    },
    Feature {
        key: "skills_adr_only",
        title: "Только ADR 7",
        category: "Навыки",
        scope: "save",
        apply: skills_adr_only,
    },
    Feature {
        key: "skills_reset",
        title: "Сбросить навыки",
        category: "Навыки",
        scope: "save",
        apply: skills_reset,
    },
    Feature {
        key: "drivers_skills_max",
        title: "Водители: все навыки",
        category: "Водители",
        scope: "save",
        apply: drivers_skills_max,
    },
    Feature {
        key: "drivers_adr_max",
        title: "Водители: ADR 7",
        category: "Водители",
        scope: "save",
        apply: drivers_adr_max,
    },
    Feature {
        key: "drivers_xp_max",
        title: "Водители: опыт 1 млн",
        category: "Водители",
        scope: "save",
        apply: drivers_xp_max,
    },
    Feature {
        key: "repair_all",
        title: "Починить весь автопарк",
        category: "Автопарк",
        scope: "save",
        apply: repair_all,
    },
    Feature {
        key: "repair_unfixable",
        title: "Убрать неремонтируемый износ",
        category: "Автопарк",
        scope: "save",
        apply: repair_unfixable,
    },
    Feature {
        key: "repair_trucks",
        title: "Починить только фуры",
        category: "Автопарк",
        scope: "save",
        apply: repair_trucks_only,
    },
    Feature {
        key: "repair_trailers",
        title: "Починить только прицепы",
        category: "Автопарк",
        scope: "save",
        apply: repair_trailers_only,
    },
    Feature {
        key: "refuel_all",
        title: "Заправить всё",
        category: "Автопарк",
        scope: "save",
        apply: refuel_all,
    },
    Feature {
        key: "refuel_half",
        title: "Топливо: половина бака",
        category: "Автопарк",
        scope: "save",
        apply: refuel_half,
    },
    Feature {
        key: "refuel_trucks",
        title: "Заправить только фуры",
        category: "Автопарк",
        scope: "save",
        apply: refuel_trucks_only,
    },
    Feature {
        key: "refuel_trailers",
        title: "Заправить только прицепы",
        category: "Автопарк",
        scope: "save",
        apply: refuel_trailers_only,
    },
    Feature {
        key: "odometers_all",
        title: "Одометры: всё в ноль",
        category: "Автопарк",
        scope: "save",
        apply: odometers_all,
    },
    Feature {
        key: "odometers_trucks",
        title: "Одометры фур в ноль",
        category: "Автопарк",
        scope: "save",
        apply: odometers_trucks,
    },
    Feature {
        key: "odometers_trailers",
        title: "Одометры прицепов в ноль",
        category: "Автопарк",
        scope: "save",
        apply: odometers_trailers,
    },
    Feature {
        key: "profit_logs_reset",
        title: "Сбросить всю статистику рейсов",
        category: "Автопарк",
        scope: "save",
        apply: profit_logs_reset,
    },
    Feature {
        key: "discovery_only",
        title: "Только discovery карты",
        category: "Карта",
        scope: "save",
        apply: discovery_only,
    },
    Feature {
        key: "map_dedupe",
        title: "Убрать дубли карты",
        category: "Карта",
        scope: "save",
        apply: map_dedupe,
    },
    Feature {
        key: "garages_open_all",
        title: "Открыть все гаражи",
        category: "Гаражи",
        scope: "save",
        apply: garages_open_all,
    },
    Feature {
        key: "garages_repair",
        title: "Починить пустые гаражи",
        category: "Гаражи",
        scope: "save",
        apply: garages_repair_placeholders,
    },
    Feature {
        key: "garages_clear",
        title: "Убрать висячие ссылки гаражей",
        category: "Гаражи",
        scope: "save",
        apply: garages_clear_dangling,
    },
    Feature {
        key: "crash_repair",
        title: "Авто-починка рисков краша",
        category: "Безопасность",
        scope: "save",
        apply: repair_crash_risks,
    },
    Feature {
        key: "paths_absolute",
        title: "Сделать data_path абсолютными",
        category: "Безопасность",
        scope: "save",
        apply: repair_absolute_data_paths,
    },
    Feature {
        key: "career_truck",
        title: "Режим: грузовики",
        category: "Карьера",
        scope: "save",
        apply: career_mode_truck,
    },
    Feature {
        key: "career_alt",
        title: "Режим: автобусы/авто",
        category: "Карьера",
        scope: "save",
        apply: career_mode_alt,
    },
    Feature {
        key: "console_on",
        title: "Включить консоль ( ~ )",
        category: "Config",
        scope: "config",
        apply: config_console_on,
    },
    Feature {
        key: "console_off",
        title: "Выключить консоль",
        category: "Config",
        scope: "config",
        apply: config_console_off,
    },
    Feature {
        key: "plaintext_saves",
        title: "SII в текстовом формате",
        category: "Config",
        scope: "config",
        apply: config_plaintext_saves,
    },
    Feature {
        key: "binary_saves",
        title: "SII в бинарном формате",
        category: "Config",
        scope: "config",
        apply: config_binary_saves,
    },
    Feature {
        key: "fps_unlimited",
        title: "FPS: без лимита",
        category: "Config",
        scope: "config",
        apply: config_fps_unlimited,
    },
    Feature {
        key: "fps_60",
        title: "FPS: 60",
        category: "Config",
        scope: "config",
        apply: config_fps_60,
    },
    Feature {
        key: "fps_120",
        title: "FPS: 120",
        category: "Config",
        scope: "config",
        apply: config_fps_120,
    },
    Feature {
        key: "traffic_off",
        title: "Трафик: выключить",
        category: "Config",
        scope: "config",
        apply: config_traffic_off,
    },
    Feature {
        key: "traffic_full",
        title: "Трафик: 100%",
        category: "Config",
        scope: "config",
        apply: config_traffic_full,
    },
    Feature {
        key: "page_size_20",
        title: "Буфер страниц: 20",
        category: "Config",
        scope: "config",
        apply: config_page_size_20,
    },
    Feature {
        key: "page_size_default",
        title: "Буфер страниц: 10",
        category: "Config",
        scope: "config",
        apply: config_page_size_default,
    },
    Feature {
        key: "config_dedupe",
        title: "Убрать дубли cvar",
        category: "Config",
        scope: "config",
        apply: config_dedupe,
    },
    Feature {
        key: "graphics_low",
        title: "Графика: низкая",
        category: "Config",
        scope: "config",
        apply: graphics_low,
    },
    Feature {
        key: "graphics_ultra",
        title: "Графика: ультра",
        category: "Config",
        scope: "config",
        apply: graphics_ultra,
    },
    Feature {
        key: "fps_best",
        title: "Пресет: лучший FPS",
        category: "Config",
        scope: "config",
        apply: fps_best,
    },
    Feature {
        key: "fps_quality",
        title: "Пресет: лучшее качество",
        category: "Config",
        scope: "config",
        apply: fps_quality,
    },
    Feature {
        key: "lang_ru",
        title: "Язык профиля: русский",
        category: "Профиль",
        scope: "profile",
        apply: profile_language_ru,
    },
    Feature {
        key: "lang_en",
        title: "Язык профиля: английский",
        category: "Профиль",
        scope: "profile",
        apply: profile_language_en,
    },
    Feature {
        key: "mods_dedupe",
        title: "Моды: убрать дубли",
        category: "Профиль",
        scope: "profile",
        apply: profile_mods_dedupe,
    },
    Feature {
        key: "mods_sort",
        title: "Моды: сортировка A–Z",
        category: "Профиль",
        scope: "profile",
        apply: profile_mods_sort,
    },
    Feature {
        key: "mods_reverse",
        title: "Моды: обратный порядок",
        category: "Профиль",
        scope: "profile",
        apply: profile_mods_reverse,
    },
    Feature {
        key: "mods_clear",
        title: "Моды: очистить список",
        category: "Профиль",
        scope: "profile",
        apply: profile_mods_clear,
    },
    Feature {
        key: "report_inventory",
        title: "Отчёт: инвентарь",
        category: "Отчёты",
        scope: "report",
        apply: report_inventory,
    },
    Feature {
        key: "report_duplicates",
        title: "Отчёт: повторные ID",
        category: "Отчёты",
        scope: "report",
        apply: report_duplicate_ids,
    },
    Feature {
        key: "report_garages",
        title: "Отчёт: гаражи",
        category: "Отчёты",
        scope: "report",
        apply: report_garages,
    },
    Feature {
        key: "report_map",
        title: "Отчёт: карта",
        category: "Отчёты",
        scope: "report",
        apply: report_map,
    },
    Feature {
        key: "report_skills",
        title: "Отчёт: навыки",
        category: "Отчёты",
        scope: "report",
        apply: report_skills,
    },
    Feature {
        key: "report_drivers",
        title: "Отчёт: водители",
        category: "Отчёты",
        scope: "report",
        apply: report_drivers,
    },
    Feature {
        key: "report_config",
        title: "Отчёт: config.cfg",
        category: "Отчёты",
        scope: "report",
        apply: report_config,
    },
    Feature {
        key: "report_mods",
        title: "Отчёт: активные моды",
        category: "Отчёты",
        scope: "report",
        apply: report_mods,
    },
    Feature {
        key: "report_crash",
        title: "Отчёт: риски краша",
        category: "Отчёты",
        scope: "report",
        apply: report_crash_risks,
    },
];

/// Groups in first-appearance order, exactly like Python `feature_groups()`.
pub fn feature_groups() -> Vec<&'static str> {
    let mut groups = Vec::new();
    for feature in FEATURES {
        if !groups.contains(&feature.category) {
            groups.push(feature.category);
        }
    }
    groups
}

/// Find a feature by its registry key (or by its UI-prefixed config alias).
pub fn by_key(key: &str) -> Option<&'static Feature> {
    FEATURES
        .iter()
        .find(|feature| feature.key == key)
        .or_else(|| {
            // The UI refers to config entries with a `config_` prefix while the
            // registry keeps the historical Python keys.
            let bare = key.strip_prefix("config_")?;
            let alias = match bare {
                "console_on" => Some("console_on"),
                "console_off" => Some("console_off"),
                "plaintext_saves" => Some("plaintext_saves"),
                "binary_saves" => Some("binary_saves"),
                "fps_unlimited" => Some("fps_unlimited"),
                "fps_60" => Some("fps_60"),
                "fps_120" => Some("fps_120"),
                "traffic_off" => Some("traffic_off"),
                "traffic_full" => Some("traffic_full"),
                "page_size_20" => Some("page_size_20"),
                "page_size_default" => Some("page_size_default"),
                "dedupe" => Some("config_dedupe"),
                "graphics_low" | "graphics_ultra" | "fps_best" | "fps_quality" => Some(bare),
                _ => None,
            }?;
            FEATURES.iter().find(|feature| feature.key == alias)
        })
}

/// Categories in the order in which they first appear in the registry.
pub fn categories() -> Vec<&'static str> {
    let mut seen: Vec<&'static str> = Vec::new();
    for feature in FEATURES {
        if !seen.contains(&feature.category) {
            seen.push(feature.category);
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    // `sii::validate_edit` may report success as a bool, a Python-style
    // `(bool, message)` pair, or a `Result`; accept all of those shapes.
    trait ValidationOk {
        fn validation_ok(&self) -> bool;
    }
    impl ValidationOk for bool {
        fn validation_ok(&self) -> bool {
            *self
        }
    }
    impl ValidationOk for (bool, String) {
        fn validation_ok(&self) -> bool {
            self.0
        }
    }
    impl ValidationOk for (bool, &'static str) {
        fn validation_ok(&self) -> bool {
            self.0
        }
    }
    impl ValidationOk for Result<(), String> {
        fn validation_ok(&self) -> bool {
            self.is_ok()
        }
    }
    impl ValidationOk for Result<(), &'static str> {
        fn validation_ok(&self) -> bool {
            self.is_ok()
        }
    }

    fn assert_valid(original: &str, edited: &str, feature: &str) {
        let outcome = crate::sii::validate_edit(original, edited);
        assert!(
            ValidationOk::validation_ok(&outcome),
            "sii::validate_edit rejected the edit made by {}",
            feature
        );
    }

    const FIXTURE: &str = "SiiNunit {\n\
economy : economy.data {\n\
 money_account: 123456\n\
 experience_points: 5000\n\
 long_dist: 2\n\
 heavy: 1\n\
 fragile: 1\n\
 urgent: 1\n\
 mechanical: 1\n\
 adr: 2\n\
}\n\
player : player.data {\n\
 my_vehicles_mode: truck\n\
 assigned_vehicles_mode: truck\n\
 vehicle_mode_flags: 1\n\
}\n\
vehicle : vehicle.owned.1 {\n\
 fuel_relative: &3f000000\n\
 chassis_wear: 0.5\n\
 engine_wear: 0.4\n\
 transmission_wear: 0.3\n\
 cabin_wear: 0.2\n\
 body_wear: 0.1\n\
 paint_wear: 0.1\n\
 wheels_wear[0]: 0.5\n\
 engine_wear_unfixable: 0.2\n\
 wheels_wear_unfixable[0]: 0.2\n\
 odometer: 12345\n\
 integrity_odometer: 999\n\
 trip_distance_km: 12\n\
 profit_log: log.1\n\
 data_path: \"def/vehicle/truck/ Scania\"\n\
}\n\
trailer : trailer.owned.1 {\n\
 fuel_relative: 0.25\n\
 chassis_wear: 0.4\n\
 wheels_wear[0]: 0.3\n\
 odometer: 500\n\
 profit_log: log.2\n\
}\n\
driver_ai : driver.ai.1 {\n\
 experience_points: 100\n\
 long_dist: 1\n\
 adr: 1\n\
}\n\
garage : garage.1 {\n\
 status: 0\n\
 vehicles: 0\n\
 drivers: 0\n\
 profit_log: log.1\n\
 vehicles[0]: vehicle.owned.1\n\
 drivers[0]: missing.driver\n\
}\n\
profit_log : log.1 {\n\
 stats_data: 100\n\
 acc_distance_free: 10\n\
 acc_distance_on_job: 20\n\
 history_age: 5\n\
}\n\
profit_log : log.2 {\n\
 stats_data: 200\n\
 acc_distance_free: 1\n\
 acc_distance_on_job: 2\n\
 history_age: 3\n\
}\n\
visited_cities: 2\n\
visited_cities[0]: paris\n\
visited_cities[1]: paris\n\
visited_cities_count: 2\n\
visited_cities_count[0]: 3\n\
visited_cities_count[1]: 4\n\
discovered_items: 2\n\
discovered_items[0]: 111\n\
discovered_items[1]: 111\n\
unlocked_dealers: 2\n\
unlocked_dealers[0]: paris\n\
unlocked_dealers[1]: paris\n\
unlocked_recruitments: 1\n\
unlocked_recruitments[0]: paris\n\
active_mods: 2\n\
active_mods[0]: \"mod_b\"\n\
active_mods[1]: \"mod_a\"\n\
g_lang: \"en_gb\"\n\
}\n\
";

    #[test]
    fn registry_has_all_sixty_eight_features() {
        assert_eq!(FEATURES.len(), 68);
    }

    #[test]
    fn every_key_is_unique() {
        let mut seen = HashSet::new();
        for feature in FEATURES {
            assert!(seen.insert(feature.key), "duplicate key: {}", feature.key);
        }
    }

    #[test]
    fn metadata_is_complete() {
        for feature in FEATURES {
            assert!(!feature.title.is_empty(), "{}: empty title", feature.key);
            assert!(
                !feature.category.is_empty(),
                "{}: empty category",
                feature.key
            );
            assert!(!feature.scope.is_empty(), "{}: empty scope", feature.key);
        }
    }

    #[test]
    fn by_key_finds_expected_entries() {
        assert_eq!(by_key("money_max").map(|f| f.key), Some("money_max"));
        assert_eq!(
            by_key("garages_open_all").map(|f| f.key),
            Some("garages_open_all")
        );
        assert_eq!(
            by_key("config_console_on").map(|f| f.key),
            Some("console_on")
        );
        assert_eq!(by_key("report_map").map(|f| f.key), Some("report_map"));
        assert!(by_key("not_a_feature").is_none());
    }

    #[test]
    fn categories_are_first_seen_and_non_empty() {
        assert_eq!(
            categories(),
            vec![
                "Карьера",
                "Навыки",
                "Водители",
                "Автопарк",
                "Карта",
                "Гаражи",
                "Безопасность",
                "Config",
                "Профиль",
                "Отчёты",
            ]
        );
    }

    #[test]
    fn every_save_feature_is_safe_on_the_fixture() {
        for feature in FEATURES.iter().filter(|f| f.scope == "save") {
            let (edited, _) = (feature.apply)(FIXTURE);
            assert!(!edited.is_empty(), "{} produced empty text", feature.key);
            assert_valid(FIXTURE, &edited, feature.key);
        }
    }

    #[test]
    fn empty_or_malformed_money_never_becomes_zero() {
        let malformed = FIXTURE.replace("money_account: 123456", "money_account: ");
        let broken = FIXTURE.replace("money_account: 123456", "money_account: абв");
        for source in [&malformed, &broken] {
            for feature in FEATURES {
                let (edited, _) = (feature.apply)(source);
                assert!(
                    !edited.contains("money_account: 0\n")
                        && !edited.contains("money_account: 0\r\n")
                        && !edited.contains("money_account: 0.0"),
                    "{} created a zero balance from a malformed value",
                    feature.key
                );
            }
        }
    }

    #[test]
    fn report_features_never_modify_text() {
        for feature in FEATURES.iter().filter(|f| f.scope == "report") {
            let (edited, changed) = (feature.apply)(FIXTURE);
            assert_eq!(edited, FIXTURE, "{} modified the text", feature.key);
            assert_eq!(changed, 0, "{} reported changes", feature.key);
        }
    }

    #[test]
    fn parameterized_helpers_touch_only_named_units() {
        assert_eq!(config_get("uset g_console \"0\"\n", "g_console", "?"), "0");
        assert_eq!(config_get("", "g_console", "?"), "?");

        let (edited, changed) = profit_log_reset_one(FIXTURE, "vehicle.owned.1");
        assert!(changed >= 4);
        assert!(edited.contains("stats_data: 0"));
        assert!(edited.contains("history_age: 0"));
        // The second truck's log is a different unit and stays untouched.
        assert!(edited.contains("stats_data: 200"));

        let (unchanged, zero) = profit_log_reset_one(FIXTURE, "missing.truck");
        assert_eq!(unchanged, FIXTURE);
        assert_eq!(zero, 0);
    }

    #[test]
    fn garage_upgrade_stats_counts_fully_upgraded_units() {
        let done = "SiiNunit\n{\n garage : garage.a {\n  vehicles: 6\n  drivers: 6\n  trailers: 4\n  status: 6\n  profit_log: log.a\n }\n garage : garage.b {\n  vehicles: 1\n  drivers: 1\n  trailers: 0\n  status: 6\n  profit_log: log.b\n }\n}\n";
        assert_eq!(garages_upgrade_stats(done), (1, 2));
    }

    #[test]
    fn garages_upgrade_all_expands_only_owned_garages() {
        let owned = "SiiNunit\n{\n garage : garage.a {\n  vehicles: 1\n  vehicles[0]: null\n  drivers: 1\n  drivers[0]: null\n  trailers: 0\n  status: 6\n  profit_log: log.a\n }\n garage : garage.locked {\n  vehicles: 0\n  status: 0\n }\n}\n";
        let (edited, changed) = garages_upgrade_all(owned);
        assert_eq!(changed, 1);
        assert!(edited.contains("vehicles: 6"));
        assert!(edited.contains("vehicles[5]: null"));
        assert!(edited.contains("drivers: 6"));
        assert!(edited.contains("trailers: 4"));
        assert!(edited.contains("status: 0"), "unowned garage stays locked");
        let mid_status = "SiiNunit\n{\n garage : garage.mid {\n  vehicles: 1\n  vehicles[0]: null\n  drivers: 1\n  drivers[0]: null\n  trailers: 0\n  status: 2\n  profit_log: log.mid\n }\n}\n";
        let (fixed, count) = garages_upgrade_all(mid_status);
        assert_eq!(count, 1);
        assert!(fixed.contains("status: 6"));
        let (unchanged, none) = garages_upgrade_all("SiiNunit\n{\n garage : garage.locked {\n  status: 0\n }\n}\n");
        assert_eq!(none, 0);
        assert!(unchanged.contains("status: 0"));
    }

    #[test]
    fn config_and_profile_features_follow_python_cvar_rules() {
        let config = "uset g_developer \"0\"\nuset g_console \"0\"\nuset g_traffic \"0.5\"\n";
        let (edited, changed) = (by_key("console_on").unwrap().apply)(config);
        assert_eq!(changed, 2);
        assert!(edited.contains("uset g_developer \"1\""));
        assert!(edited.contains("uset g_console \"1\""));

        let (appended, missing) = (by_key("console_on").unwrap().apply)("uset g_lang \"ru_ru\"\n");
        assert_eq!(missing, 2, "Python appends known cvars that are absent");
        assert!(appended.contains("uset g_developer \"1\""));
        assert!(appended.contains("uset g_console \"1\""));

        let feature = by_key("config_dedupe").unwrap();
        let (deduplicated, dropped) =
            (feature.apply)("uset g_console \"0\"\nuset g_console \"1\"\n");
        assert_eq!(dropped, 1);
        assert_eq!(deduplicated, "uset g_console \"1\"\n");
    }

    #[test]
    fn representative_features_change_only_existing_fields() {
        let (rich, _) = (by_key("money_max").unwrap().apply)(FIXTURE);
        assert!(rich.contains("money_account: 999999999"));

        let (half, _) = (by_key("money_half").unwrap().apply)(FIXTURE);
        assert!(half.contains("money_account: 61728"));

        let (burned, _) = (by_key("refuel_half").unwrap().apply)(FIXTURE);
        assert!(burned.contains("fuel_relative: &3f000000"));

        let (opened, _) = (by_key("garages_open_all").unwrap().apply)(FIXTURE);
        assert!(opened.contains("status: 6"));
        assert!(opened.contains("drivers[0]: null"));

        let (deduped, _) = (by_key("map_dedupe").unwrap().apply)(FIXTURE);
        assert!(deduped.contains("visited_cities: 1"));
        assert!(deduped.contains("visited_cities_count: 1"));

        let (mods, _) = (by_key("mods_sort").unwrap().apply)(FIXTURE);
        assert!(mods.contains("active_mods[0]: \"mod_a\""));
    }
}
