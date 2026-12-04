//! Conservative, key-based SII text primitives.
//!
//! These functions mirror `save_tools._unit_spans` / `_array_values` /
//! `_replace_array` and `game_features._set_existing_field`.  They never
//! invent keys: a field or array is only rewritten when that exact key already
//! exists in the supplied text.  All edits are line based so CRLF files stay
//! CRLF files.
//!
//! `UnitSpan::start` and `UnitSpan::end` are **line indices** (inclusive), just
//! like the Python dictionaries they replace.  An unclosed unit gets `end =
//! lines.len() - 1`, which is what the Python callers assume via `.get(...)`.

use regex::Regex;
use std::collections::HashSet;

/// Keys checked by `validate_edit` for scalar/indexed array agreement.
pub const ARRAY_KEYS: [&str; 8] = [
    "visited_cities",
    "visited_cities_count",
    "unlocked_dealers",
    "unlocked_recruitments",
    "discovered_items",
    "companies",
    "cars",
    "buses",
];

/// One SII unit, addressed by line number exactly like the Python scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSpan {
    pub id: String,
    pub unit_type: String,
    pub start: usize,
    pub end: usize,
}

/// `str::splitlines(keepends=True)` for the line endings that occur in SII
/// files (LF, CRLF and lone CR).  No trailing empty element is produced.
fn split_lines_keepends(text: &str) -> Vec<&str> {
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

/// Split a line into its text and its original line ending.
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

/// `str::splitlines(keepends=True)` as owned lines, for callers that need to
/// splice whole unit blocks (see `truck_purchase`).
pub fn lines(text: &str) -> Vec<String> {
    split_lines_keepends(text)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Text of one unit, from its header through its closing brace.
pub fn unit_block(lines: &[String], unit: &UnitSpan) -> String {
    let end = unit.end.min(lines.len().saturating_sub(1));
    if unit.start > end {
        return String::new();
    }
    lines[unit.start..=end].concat()
}

/// Python's `re.search(r"\b_?nameless\.[0-9A-Fa-f]+", first two lines)`.
pub fn first_line_id(lines: &[String]) -> Option<String> {
    let re = anchored(r"\b_?nameless\.[0-9A-Fa-f]+");
    let head: String = lines.iter().take(2).cloned().collect();
    re.find(&head).map(|m| m.as_str().to_string())
}

/// Dominant line ending, as detected by Python's `_newline_of`.
pub fn newline_of(text: &str) -> &'static str {
    let head = &text.as_bytes()[..text.len().min(4096)];
    if head.windows(2).any(|pair| pair == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// First integer scalar `key: N` in a block, if present.
pub fn scalar_int(block: &str, key: &str) -> Option<i64> {
    let re = anchored(&format!(r"^\s*{}\s*:\s*(\d+)", regex::escape(key)));
    split_lines_keepends(block)
        .iter()
        .find_map(|line| re.captures(line_content_and_eol(line).0))
        .and_then(|caps| caps[1].parse::<i64>().ok())
}

/// Checked counterpart of `replace_array`: unlike the silent no-op variant,
/// it fails with the exact Python message when the scalar count is missing.
pub fn replace_array_checked(block: &str, key: &str, values: &[String]) -> Result<String, String> {
    let scalar = anchored(&format!(
        r"^\s*{}\s*:\s*\d+\s*(?:[^\r\n]*)$",
        regex::escape(key)
    ));
    let indexed = anchored(&format!(r"^\s*{}\s*\[\d+\]\s*:", regex::escape(key)));
    let mut lines = lines(block);
    let start = lines
        .iter()
        .position(|line| scalar.is_match(line_content_and_eol(line).0))
        .ok_or_else(|| format!("в блоке нет массива {}", key))?;
    let mut stop = start + 1;
    while stop < lines.len() && indexed.is_match(line_content_and_eol(&lines[stop]).0) {
        stop += 1;
    }
    let (content, line_ending) = line_content_and_eol(&lines[start]);
    let indent: String = content
        .chars()
        .take_while(|ch| ch.is_whitespace())
        .collect();
    let newline = if line_ending == "\r\n" { "\r\n" } else { "\n" };
    let mut replacement = vec![format!("{}{}: {}{}", indent, key, values.len(), newline)];
    replacement.extend(
        values
            .iter()
            .enumerate()
            .map(|(index, value)| format!("{}{}[{}]: {}{}", indent, key, index, value, newline)),
    );
    lines.splice(start..stop, replacement);
    Ok(lines.concat())
}

/// Replace one `key[index]: value` line, preserving indent and line ending.
pub fn set_array_item(block: &str, key: &str, index: usize, value: &str) -> Result<String, String> {
    let re = anchored(&format!(
        r"^(\s*{}\s*\[)(\d+)(\]\s*:\s*)([^\r\n]+)$",
        regex::escape(key)
    ));
    let mut lines = lines(block);
    for line in lines.iter_mut() {
        let (content, line_ending) = line_content_and_eol(line);
        let Some(caps) = re.captures(content) else {
            continue;
        };
        if caps[2] != index.to_string() {
            continue;
        }
        *line = format!("{}{}{}{}{}", &caps[1], index, &caps[3], value, line_ending);
        return Ok(lines.concat());
    }
    Err(format!("в блоке нет элемента {}[{}]", key, index))
}

/// Equivalent to Python's
/// `re.sub(r'"(?:\\.|[^"\\])*"', '""', line).split("//")[0]`:
/// braces inside strings and line comments must not affect unit depth.
fn clean_line_for_braces(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            if ch == '\\' {
                // Skip the escaped character entirely, as the Python regex does.
                chars.next();
            } else if ch == '"' {
                in_string = false;
                out.push('"');
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push('"');
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            break;
        }
        out.push(ch);
    }
    out
}

fn anchored(pattern: &str) -> Regex {
    Regex::new(pattern).expect("hard-coded SII regex must compile")
}

/// Scan a plaintext SII document and return every unit with its line range.
///
/// Nested units are supported; a unit is closed when brace depth returns to
/// the depth recorded when its `{` was seen.
pub fn parse_units(text: &str) -> Vec<UnitSpan> {
    let lines = split_lines_keepends(text);
    let header = anchored(r"^\s*([A-Za-z_][\w]*(?:\.[\w]+)*)\s*:\s*([\w.]+)\s*\{");
    let final_line = lines.len().saturating_sub(1);
    let mut stack: Vec<(UnitSpan, i64)> = Vec::new();
    let mut units = Vec::new();
    let mut depth: i64 = 0;

    for (index, line) in lines.iter().enumerate() {
        let clean = clean_line_for_braces(line);
        let (content, _eol) = line_content_and_eol(line);
        if clean.contains('{') {
            if let Some(caps) = header.captures(content) {
                stack.push((
                    UnitSpan {
                        unit_type: caps[1].to_string(),
                        id: caps[2].to_string(),
                        start: index,
                        end: final_line,
                    },
                    depth,
                ));
            }
        }

        let opens = clean.matches('{').count() as i64;
        let closes = clean.matches('}').count() as i64;
        depth += opens - closes;

        while let Some((_unit, base)) = stack.last() {
            if depth > *base {
                break;
            }
            let (mut unit, _) = stack.pop().expect("stack top just checked");
            unit.end = index;
            units.push(unit);
        }
        if depth < 0 {
            depth = 0;
        }
    }
    units
}

/// Values of `key[i]: value` lines, in file order (mirrors `_array_values`).
pub fn array_values(text: &str, key: &str) -> Vec<String> {
    let pattern = format!(r"^\s*{}\s*\[\d+\]\s*:\s*([^\r\n]+)$", regex::escape(key));
    let re = anchored(&pattern);
    split_lines_keepends(text)
        .iter()
        .filter_map(|line| {
            let (content, _eol) = line_content_and_eol(line);
            re.captures(content).map(|caps| caps[1].to_string())
        })
        .collect()
}

/// `(start, stop, indent)` of a scalar plus its contiguous indexed array.
fn array_bounds(lines: &[String], key: &str) -> Option<(usize, usize, String)> {
    let scalar = anchored(&format!(r"^\s*{}\s*:\s*\S", regex::escape(key)));
    let indexed = anchored(&format!(r"^\s*{}\s*\[\d+\]\s*:", regex::escape(key)));
    let indent_re = anchored(r"^\s*");

    let start = lines.iter().position(|line| {
        let (content, _eol) = line_content_and_eol(line);
        scalar.is_match(content)
    })?;
    let mut stop = start + 1;
    while stop < lines.len() {
        let (content, _eol) = line_content_and_eol(&lines[stop]);
        if !indexed.is_match(content) {
            break;
        }
        stop += 1;
    }
    let (content, _eol) = line_content_and_eol(&lines[start]);
    let indent = indent_re
        .find(content)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    Some((start, stop, indent))
}

pub fn replace_array_with_count(text: &str, key: &str, values: &[String]) -> (String, usize) {
    let mut lines: Vec<String> = split_lines_keepends(text)
        .iter()
        .map(|line| (*line).to_string())
        .collect();
    let Some((start, stop, indent)) = array_bounds(&lines, key) else {
        return (text.to_string(), 0);
    };
    let newline = if lines[start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut block = vec![format!("{}{}: {}{}", indent, key, values.len(), newline)];
    for (index, value) in values.iter().enumerate() {
        block.push(format!(
            "{}{}[{}]: {}{}",
            indent, key, index, value, newline
        ));
    }
    lines.splice(start..stop, block.iter().cloned());
    (lines.concat(), block.len())
}

/// Rewrite a whole indexed array, including its scalar count.  No-op when the
/// key does not already exist.  The return value is the edited text.
pub fn replace_array(text: &str, key: &str, values: &[String]) -> String {
    replace_array_with_count(text, key, values).0
}

/// Collapse duplicate array values while keeping first-seen order.
pub fn dedupe_array(text: &str, key: &str) -> String {
    let values = array_values(text, key);
    let mut seen = HashSet::new();
    let unique: Vec<String> = values
        .iter()
        .filter(|value| seen.insert((*value).clone()))
        .cloned()
        .collect();
    if values.is_empty() || unique.len() == values.len() {
        return text.to_string();
    }
    replace_array(text, key, &unique)
}

/// Replace an existing scalar line without touching indexed variants.
pub fn set_scalar_field(text: &str, key: &str, value: &str) -> (String, usize) {
    let re = anchored(&format!(r"^\s*{}\s*:", regex::escape(key)));
    let indent_re = anchored(r"^\s*");
    let mut lines: Vec<String> = split_lines_keepends(text)
        .iter()
        .map(|line| (*line).to_string())
        .collect();
    let mut changed = 0;
    for line in lines.iter_mut() {
        let (content, eol) = line_content_and_eol(line);
        if !re.is_match(content) {
            continue;
        }
        let indent = indent_re
            .find(content)
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        *line = format!("{}{}: {}{}", indent, key, value, eol);
        changed += 1;
    }
    (lines.concat(), changed)
}

/// Port of `game_features._set_existing_field`: rewrite a scalar only inside
/// units of the requested types, optionally restricted to `ids`.
///
/// An empty `types` slice means every unit.  The whole line is replaced, so
/// any trailing comment on that line is intentionally dropped, as in Python.
pub fn set_field_in_units(
    text: &str,
    types: &[&str],
    keys: &[&str],
    value: &str,
    ids: Option<&HashSet<String>>,
) -> (String, usize) {
    let key_res: Vec<Regex> = keys
        .iter()
        .map(|key| anchored(&format!(r"^\s*{}\s*:", regex::escape(key))))
        .collect();
    let indent_re = anchored(r"^\s*");
    let mut lines: Vec<String> = split_lines_keepends(text)
        .iter()
        .map(|line| (*line).to_string())
        .collect();
    let mut changed = 0;

    for unit in parse_units(text) {
        if !types.is_empty() && !types.contains(&unit.unit_type.as_str()) {
            continue;
        }
        if let Some(wanted) = ids {
            if !wanted.contains(&unit.id) {
                continue;
            }
        }
        let end = unit.end.min(lines.len().saturating_sub(1));
        for index in unit.start..=end {
            let (content, eol) = line_content_and_eol(&lines[index]);
            if !key_res.iter().any(|re| re.is_match(content)) {
                continue;
            }
            let indent = indent_re
                .find(content)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            let key = keys
                .iter()
                .zip(key_res.iter())
                .find(|(_, re)| re.is_match(content))
                .map(|(key, _)| *key)
                .unwrap_or(keys[0]);
            lines[index] = format!("{}{}: {}{}", indent, key, value, eol);
            changed += 1;
        }
    }
    (lines.concat(), changed)
}

/// Number of `{` minus `}` after removing quoted strings and `//` comments.
pub fn brace_balance(text: &str) -> i64 {
    split_lines_keepends(text)
        .iter()
        .map(|line| {
            let clean = clean_line_for_braces(line);
            clean.matches('{').count() as i64 - clean.matches('}').count() as i64
        })
        .sum()
}

fn array_state(text: &str, key: &str) -> (Option<i64>, usize) {
    let scalar = anchored(&format!(r"^\s*{}\s*:\s*(\d+)", regex::escape(key)));
    let indexed = anchored(&format!(r"^\s*{}\s*\[\d+\]\s*:", regex::escape(key)));
    let mut count = None;
    let mut indexed_count = 0;
    for line in split_lines_keepends(text) {
        let (content, _eol) = line_content_and_eol(line);
        if count.is_none() {
            if let Some(caps) = scalar.captures(content) {
                count = caps[1].parse::<i64>().ok();
            }
        }
        if indexed.is_match(content) {
            indexed_count += 1;
        }
    }
    (count, indexed_count)
}

/// Cheap structural check before an edited SII document is allowed to disk.
/// Mirrors `save_tools.validate_save_edit` and returns its error text in `Err`.
pub fn validate_edit(before: &str, after: &str) -> Result<(), String> {
    if !after.trim_start_matches('\u{feff}').starts_with("SiiNunit") {
        return Err("В файле нет заголовка SiiNunit — правка отменена".to_string());
    }
    if brace_balance(after) != 0 {
        return Err("Нарушен баланс фигурных скобок — правка отменена".to_string());
    }

    let mut visited = (None, 0_usize);
    let mut visited_counts = (None, 0_usize);
    for key in ARRAY_KEYS {
        let (_old_scalar, old_count) = array_state(before, key);
        let (new_scalar, new_count) = array_state(after, key);
        if key == "visited_cities" {
            visited = (new_scalar, new_count);
        } else if key == "visited_cities_count" {
            visited_counts = (new_scalar, new_count);
        }
        if old_count > 0 && new_count == 0 {
            return Err(format!("Массив {} пропал — правка отменена", key));
        }
        if let Some(scalar) = new_scalar {
            if scalar != new_count as i64 {
                return Err(format!(
                    "Счётчик {} ({}) не совпадает с числом элементов ({}) — правка отменена",
                    key, scalar, new_count
                ));
            }
        }
    }

    if (after.len() as f64) < (before.len() as f64) * 0.8 {
        return Err("Файл стал подозрительно коротким — правка отменена".to_string());
    }
    if visited.1 != visited_counts.1 {
        return Err(
            "Разная длина visited_cities и visited_cities_count — правка отменена".to_string(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_units_handles_nested_blocks() {
        let text = "SiiNunit\n{\n\
garage : garage.roma {\n\
  status: 0\n\
  vehicle : vehicle.abc.def {\n\
    odometer: 10\n\
  }\n\
}\n\
economy : economy.player {\n\
  money_account: 100\n\
}\n\
}\n";
        let units = parse_units(text);
        let found: Vec<(&str, &str)> = units
            .iter()
            .map(|u| (u.unit_type.as_str(), u.id.as_str()))
            .collect();
        // Python's scanner appends a unit when its brace depth closes, so a
        // nested unit appears before its parent.
        assert_eq!(
            found,
            vec![
                ("vehicle", "vehicle.abc.def"),
                ("garage", "garage.roma"),
                ("economy", "economy.player"),
            ]
        );
        for unit in &units {
            assert!(unit.end >= unit.start);
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines[unit.start].contains(&unit.id));
        }
    }

    #[test]
    fn parse_units_ignores_braces_in_strings_and_comments() {
        let text = "SiiNunit\n{\n\
vehicle : vehicle.one {\n\
  name: \"broken { brace\"\n\
  note: // } this comment closes nothing\n\
}\n\
}\n";
        let units = parse_units(text);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].id, "vehicle.one");
        assert_eq!(units[0].unit_type, "vehicle");
    }

    #[test]
    fn array_values_and_dedupe_keep_first_seen_order() {
        let text = "SiiNunit\n{\n\
visited_cities: 4\n\
visited_cities[0]: rome\n\
visited_cities[1]: milan\n\
visited_cities[2]: rome\n\
visited_cities[3]: turin\n\
}\n";
        assert_eq!(
            array_values(text, "visited_cities"),
            vec!["rome", "milan", "rome", "turin"]
        );
        let deduped = dedupe_array(text, "visited_cities");
        assert!(deduped.contains("visited_cities: 3\n"));
        assert_eq!(
            array_values(&deduped, "visited_cities"),
            vec!["rome", "milan", "turin"]
        );
    }

    #[test]
    fn replace_array_rewrites_scalar_and_keeps_missing_key_unchanged() {
        let text = "visited_cities: 2\nvisited_cities[0]: a\nvisited_cities[1]: b\n";
        let values = vec!["x".to_string(), "y".to_string(), "z".to_string()];
        let edited = replace_array(text, "visited_cities", &values);
        assert!(edited.starts_with("visited_cities: 3\n"));
        assert_eq!(array_values(&edited, "visited_cities"), values);
        let empty = replace_array(text, "visited_cities", &[]);
        assert!(empty.starts_with("visited_cities: 0\n"));
        assert_eq!(replace_array(text, "missing", &values), text);
    }

    #[test]
    fn crlf_is_preserved_by_array_and_scalar_edits() {
        let text = "SiiNunit\r\n{\r\nvisited_cities: 1\r\nvisited_cities[0]: rome\r\n}\r\n";
        let edited = replace_array(
            text,
            "visited_cities",
            &["rome".to_string(), "milan".to_string()],
        );
        assert!(edited.contains("visited_cities: 2\r\n"));
        assert!(edited.contains("visited_cities[1]: milan\r\n"));
        assert!(!edited.replace("\r\n", "").contains('\n'));

        let (edited, count) = set_scalar_field(&edited, "visited_cities", "7");
        assert_eq!(count, 1);
        assert!(edited.contains("visited_cities: 7\r\n"));
        assert!(!edited.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn set_scalar_field_only_touches_existing_scalar_keys() {
        let text = "data: 1\ndata[0]: keep\nother: 3\n";
        let (edited, count) = set_scalar_field(text, "data", "42");
        assert_eq!(count, 1);
        assert!(edited.contains("data: 42\n"));
        assert!(edited.contains("data[0]: keep\n"));
        let (unchanged, zero) = set_scalar_field(text, "absent", "9");
        assert_eq!(zero, 0);
        assert_eq!(unchanged, text);
    }

    #[test]
    fn set_field_in_units_filters_types_and_ids() {
        let text = "SiiNunit\n{\n\
driver : driver.a {\n\
  experience_points: 10\n\
}\n\
driver_ai : driver_ai.b {\n\
  experience_points: 20\n\
}\n\
vehicle : vehicle.c {\n\
  fuel_relative: 0.5\n\
}\n\
}\n";
        let ids: HashSet<String> = ["driver_ai.b".to_string()].into_iter().collect();
        let (edited, count) = set_field_in_units(
            text,
            &["driver", "driver_ai"],
            &["experience_points"],
            "999",
            Some(&ids),
        );
        assert_eq!(count, 1);
        assert!(edited.contains("experience_points: 10\n"));
        assert!(edited.contains("experience_points: 999\n"));
        assert!(!edited.contains("experience_points: 20\n"));
        assert!(edited.contains("fuel_relative: 0.5\n"));
    }

    #[test]
    fn validate_edit_accepts_consistent_arrays() {
        let text = "SiiNunit\n{\neconomy : economy.a {\n money_account: 10\n}\n\
visited_cities: 2\nvisited_cities[0]: rome\nvisited_cities[1]: milan\n\
visited_cities_count: 2\nvisited_cities_count[0]: 1\nvisited_cities_count[1]: 1\n\
}\n";
        assert!(validate_edit(text, text).is_ok());
    }

    #[test]
    fn checked_array_primitives_match_python_errors() {
        let block = "player : .player {\r\n trucks: 1\r\n trucks[0]: vehicle.a\r\n}\r\n";
        assert_eq!(newline_of(block), "\r\n");
        assert_eq!(scalar_int(block, "trucks"), Some(1));
        assert_eq!(first_line_id(&lines(block)), None);
        assert_eq!(
            array_values(&unit_block(&lines(block), &parse_units(block)[0]), "trucks"),
            vec!["vehicle.a"]
        );
        let edited = replace_array_checked(
            block,
            "trucks",
            &["vehicle.a".to_string(), "vehicle.b".to_string()],
        )
        .expect("trucks array exists");
        assert!(edited.contains("trucks: 2\r\n"));
        assert_eq!(
            replace_array_checked(block, "absent", &[]).unwrap_err(),
            "в блоке нет массива absent"
        );
        let slot = set_array_item(block, "trucks", 0, "vehicle.c").expect("item exists");
        assert!(slot.contains("trucks[0]: vehicle.c\r\n"));
        assert_eq!(
            set_array_item(block, "trucks", 3, "x").unwrap_err(),
            "в блоке нет элемента trucks[3]"
        );
    }

    #[test]
    fn validate_edit_rejects_broken_structure() {
        let good = "SiiNunit\n{\nvisited_cities: 1\nvisited_cities[0]: rome\n\
visited_cities_count: 1\nvisited_cities_count[0]: 1\n}\n";
        assert!(validate_edit(good, "SiiNunit\n{\n").is_err());
        let no_header = "money_account: 5\n";
        assert!(validate_edit(good, no_header).is_err());
        let bad_count = good.replace("visited_cities: 1", "visited_cities: 2");
        assert!(validate_edit(good, &bad_count).is_err());
        let lost = good.replace("visited_cities[0]: rome\n", "");
        assert!(validate_edit(good, &lost).is_err());
        let short = "SiiNunit\n{\n}\n";
        assert!(validate_edit(good, short).is_err());
    }
}
