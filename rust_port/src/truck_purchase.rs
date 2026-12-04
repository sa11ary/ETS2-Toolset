//! Text-only "buy trucks" planner ported from `src/truck_shop.py`.
//!
//! This module never writes files.  It turns decoded SII text plus a real
//! installed-game [`TruckCatalog`] into an edited save text, a report and a
//! preview-only plan.  The caller remains responsible for the backup-first
//! write path (`save_manager::backup_first_write` / `validate_save_edit`).
//!
//! Ownership is derived exclusively from `player`, `garage` and
//! `player_vehicles` arrays, never from dealer offers or unlinked vehicles.
//! Models and accessory paths come only from definitions shipped by the game.
//! Catalog models without a save/dealer preview are bought as used trucks:
//! their maximum configuration is synthesised from those same definitions,
//! their odometer and wear are zeroed, and no dealer offer is ever edited.

use crate::sii::{self, UnitSpan};
use crate::truck_catalog::{self, Definition, TruckCatalog};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const ACCESSORY_TYPES: &[&str] = &[
    "vehicle_accessory",
    "vehicle_addon_accessory",
    "vehicle_wheel_accessory",
    "vehicle_paint_job_accessory",
    "vehicle_drv_plate_accessory",
];

const WHEEL_DIRS: &[&str] = &[
    "f_tire", "r_tire", "f_hub", "r_hub", "f_disc", "r_disc", "f_nuts", "r_nuts", "f_cover",
    "r_cover",
];

const WEAR_KEYS: &[&str] = &[
    "engine_wear",
    "transmission_wear",
    "cabin_wear",
    "chassis_wear",
    "body_wear",
    "paint_wear",
    "engine_wear_unfixable",
    "transmission_wear_unfixable",
    "cabin_wear_unfixable",
    "chassis_wear_unfixable",
    "body_wear_unfixable",
    "paint_wear_unfixable",
    "wheels_wear",
    "wheels_wear_unfixable",
    "fuel_relative",
];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("hard-coded truck purchase regex must compile")
}

fn is_accessory_type(unit_type: &str) -> bool {
    ACCESSORY_TYPES.contains(&unit_type)
}

// ── Public results ───────────────────────────────────────────────────────────

/// One truck added by a purchase plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedTruck {
    pub model: String,
    pub vehicle_id: String,
    pub garage: String,
    pub slot: usize,
    pub accessories: usize,
    pub upgrades: usize,
}

/// Python-compatible purchase report (including its exact Russian summary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseReport {
    pub game: String,
    pub added: Vec<AddedTruck>,
    pub skipped: BTreeMap<String, String>,
    pub upgrades: usize,
    pub free_slots: usize,
    pub catalog_models: usize,
}

impl PurchaseReport {
    pub fn ok(&self) -> bool {
        !self.added.is_empty()
    }

    /// Exactly `PurchaseReport.summary()` from the Python implementation.
    pub fn summary(&self) -> String {
        let mut lines = vec![
            format!("Игра: {}", self.game.to_uppercase()),
            format!("Моделей в каталоге: {}", self.catalog_models),
            format!("Добавлено грузовиков: {}", self.added.len()),
            format!("Улучшено/добавлено аксессуаров: {}", self.upgrades),
        ];
        if !self.skipped.is_empty() {
            lines.push(String::new());
            lines.push("Пропущено:".to_string());
            for (model, reason) in &self.skipped {
                lines.push(format!("  • {}: {}", model, reason));
            }
        }
        lines.join("\n")
    }
}

/// Edited save text plus its report.  Nothing here has been written to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchasePlan {
    pub text: String,
    pub report: PurchaseReport,
    pub backup_required: bool,
}

impl PurchasePlan {
    /// Convenience alias for the report's Python-format summary.
    pub fn summary(&self) -> String {
        self.report.summary()
    }
}

/// One card of the truck shop inventory list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruckOption {
    pub model: String,
    pub name: String,
    pub owned: bool,
    pub template: bool,
}

impl TruckOption {
    pub fn can_buy(&self) -> bool {
        self.template && !self.owned
    }
}

/// Python's `str.capitalize()`: first character upper, the rest lower.
fn py_capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase()),
        None => String::new(),
    }
}

/// Readable card title for a catalog model token.
pub fn model_display_name(model: &str) -> String {
    let parts: Vec<&str> = model.split('.').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return "Грузовик".to_string();
    }
    let brand = match parts[0].to_lowercase().as_str() {
        "intnational" | "international" => "International".to_string(),
        "westernstar" | "western_star" => "Western Star".to_string(),
        "man" => "MAN".to_string(),
        "daf" => "DAF".to_string(),
        "vw" => "Volkswagen".to_string(),
        "mercedes" | "mercedesbenz" => "Mercedes-Benz".to_string(),
        _ => py_capitalize(parts[0]),
    };
    let rest = parts[1..]
        .iter()
        .map(|part| py_capitalize(part))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{} {}", brand, rest).trim().to_string()
}

// ── Small SII helpers ────────────────────────────────────────────────────────

fn data_path(block: &str) -> Option<String> {
    re(r#"(?m)^\s*data_path:\s*"([^"]+)""#)
        .captures(block)
        .map(|caps| caps[1].to_string())
}

fn field(block: &str, key: &str) -> Option<String> {
    re(&format!(r"(?m)^\s*{}\s*:\s*([^\r\n]+)", regex::escape(key)))
        .captures(block)
        .map(|caps| caps[1].trim().to_string())
}

fn model_from_data_path(path: &str) -> Option<String> {
    re(r"^/?def/vehicle/truck/([^/]+)/data\.sii$")
        .captures(path)
        .map(|caps| caps[1].to_string())
}

/// A `null` (or empty) garage slot cell means the slot is free.
fn is_empty_slot(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || trimmed == "null"
}

/// Slot budget implied by the garage status codes: small (2) = 3 slots,
/// large (3) = 5 slots, tiny/starting (6) = 1 slot.
fn garage_capacity(status: i64) -> i64 {
    match status {
        2 => 3,
        3 => 5,
        _ => 1,
    }
}

fn model_of_vehicle(block: &str, accessory_paths: &HashMap<String, String>) -> Option<String> {
    for reference in sii::array_values(block, "accessories") {
        let path = accessory_paths.get(reference.trim())?;
        if let Some(model) = model_from_data_path(path) {
            return Some(model);
        }
    }
    None
}

fn replace_first(block: &str, regex: &Regex, replacement: String) -> String {
    match regex.captures(block) {
        Some(caps) => {
            let whole = caps.get(0).expect("capture 0 always exists");
            format!(
                "{}{}{}",
                &block[..whole.start()],
                replacement,
                &block[whole.end()..]
            )
        }
        None => block.to_string(),
    }
}

fn replace_unit_id(block: &str, unit_type: &str, new_id: &str) -> String {
    let regex = re(&format!(
        r"(?m)^(\s*{}\s*:\s*)[\w.]+",
        regex::escape(unit_type)
    ));
    let replacement = match regex.captures(block) {
        Some(caps) => format!("{}{}", &caps[1], new_id),
        None => return block.to_string(),
    };
    replace_first(block, &regex, replacement)
}

fn replace_data_path(block: &str, new_path: &str) -> String {
    let regex = re(r#"(?m)^(\s*data_path:\s*)"[^"]*""#);
    let replacement = match regex.captures(block) {
        Some(caps) => format!("{}\"{}\"", &caps[1], new_path),
        None => return block.to_string(),
    };
    replace_first(block, &regex, replacement)
}

fn leading_whitespace(line: &str) -> String {
    line.chars().take_while(|ch| ch.is_whitespace()).collect()
}

// ── Save state and scoped ownership ──────────────────────────────────────────

struct SaveState {
    lines: Vec<String>,
    units: Vec<UnitSpan>,
    by_id: HashMap<String, UnitSpan>,
    accessory_paths: HashMap<String, String>,
    accessory_units: HashMap<String, UnitSpan>,
    owned_ids: HashSet<String>,
}

impl SaveState {
    fn new(text: &str) -> Result<Self, String> {
        let lines = sii::lines(text);
        let units = sii::parse_units(text);
        let mut by_id = HashMap::new();
        for unit in &units {
            if by_id.insert(unit.id.clone(), unit.clone()).is_some() {
                return Err("В сохранении есть повторяющиеся ID — правка отменена".to_string());
            }
        }
        let mut accessory_paths = HashMap::new();
        let mut accessory_units = HashMap::new();
        for unit in &units {
            if !is_accessory_type(&unit.unit_type) {
                continue;
            }
            if let Some(path) = data_path(&sii::unit_block(&lines, unit)) {
                accessory_paths.insert(unit.id.clone(), path);
                accessory_units.insert(unit.id.clone(), unit.clone());
            }
        }
        let owned_ids = owned_vehicle_ids(&lines, &units, &by_id);
        Ok(Self {
            lines,
            units,
            by_id,
            accessory_paths,
            accessory_units,
            owned_ids,
        })
    }
}

/// Only `player`, `garage` and `player_vehicles` arrays confer ownership.
fn owned_vehicle_ids(
    lines: &[String],
    units: &[UnitSpan],
    by_id: &HashMap<String, UnitSpan>,
) -> HashSet<String> {
    let regex = re(r"(?m)^\s*(\w+)(?:\[\d+\])?:\s*([\w.]+)");
    let mut owned = HashSet::new();
    for unit in units {
        let keys: &[&str] = match unit.unit_type.as_str() {
            "player_vehicles" => &["vehicle", "trailer"],
            "player" | "garage" => &["trucks", "cars", "buses", "trailers", "vehicles"],
            _ => continue,
        };
        let block = sii::unit_block(lines, unit);
        for caps in regex.captures_iter(&block) {
            if !keys.contains(&&caps[1]) {
                continue;
            }
            let value = caps[2].trim();
            if value != "null" && by_id.contains_key(value) {
                owned.insert(value.to_string());
            }
        }
    }
    owned
}

/// Catalog models with their real ownership/template state in this save.
///
/// A save that is absent, empty or unparseable has no owned trucks, but the
/// catalog still exists: every model then appears as not owned and buyable
/// from the game's own definitions.  Returning an empty list here would make
/// the UI report "Моделей в каталоге: 0" for reasons unrelated to the catalog.
pub fn inventory(text: &str, catalog: &TruckCatalog) -> Vec<TruckOption> {
    let state = SaveState::new(text).ok();
    let mut owned_models = BTreeSet::new();
    let mut templates = BTreeSet::new();
    if let Some(state) = &state {
        for unit in &state.units {
            if unit.unit_type != "vehicle" {
                continue;
            }
            let block = sii::unit_block(&state.lines, unit);
            let Some(model) = model_of_vehicle(&block, &state.accessory_paths) else {
                continue;
            };
            if state.owned_ids.contains(&unit.id) {
                owned_models.insert(model.clone());
            }
            let references = sii::array_values(&block, "accessories");
            if catalog.models.contains_key(&model)
                && !references.is_empty()
                && references
                    .iter()
                    .all(|reference| state.accessory_paths.contains_key(reference.trim()))
            {
                templates.insert(model);
            }
        }
    }
    let mut models: Vec<String> = catalog.models.keys().cloned().collect();
    models.sort();
    models
        .into_iter()
        .map(|model| TruckOption {
            name: model_display_name(&model),
            owned: owned_models.contains(&model),
            // Every catalog model with a base definition can be bought:
            // save/preview clones are preferred, otherwise the purchase plan
            // synthesises a used truck from the game's own definitions.
            template: templates.contains(&model)
                || catalog
                    .models
                    .get(&model)
                    .and_then(|path| catalog.defs.get(path))
                    .is_some(),
            model,
        })
        .collect()
}

// ── Accessory items and compatibility ────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccItem {
    old_id: String,
    unit_type: String,
    path: String,
    slot_name: String,
    offset: String,
    /// Insertion-ordered so synthesised units match Python's dict iteration.
    extra: Vec<(String, String)>,
}

impl AccItem {
    fn group(&self) -> Vec<String> {
        item_group(&self.path, &self.offset)
    }
}

fn item_group(path: &str, offset: &str) -> Vec<String> {
    let trimmed = path.trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 3 || parts[0] != "def" || parts[1] != "vehicle" {
        return vec!["other".to_string(), trimmed.to_string()];
    }
    if parts[2] == "truck" {
        if parts.len() >= 5 && parts[4] == "accessory" {
            return vec![
                "acc".to_string(),
                parts.get(5).copied().unwrap_or("").to_string(),
            ];
        }
        if parts.len() >= 5 && parts[4] == "codrv_plate" {
            return vec!["plate".to_string(), "codrv_plate".to_string()];
        }
        return vec![
            "core".to_string(),
            parts.get(4).copied().unwrap_or("").to_string(),
        ];
    }
    if WHEEL_DIRS.contains(&parts[2]) {
        return vec![
            "wheel".to_string(),
            parts[2].to_string(),
            offset.to_string(),
        ];
    }
    vec!["common".to_string(), parts[2].to_string()]
}

fn extras_from_block(block: &str) -> Vec<(String, String)> {
    let mut extra = Vec::new();
    for key in ["slot_hookup", "paint_color"] {
        if let Some(value) = field(block, key) {
            extra.push((key.to_string(), value));
        }
    }
    extra
}

fn acc_item_from_block(old_id: String, unit_type: String, path: String, block: &str) -> AccItem {
    AccItem {
        old_id,
        unit_type,
        path,
        slot_name: field(block, "slot_name").unwrap_or_default(),
        offset: field(block, "offset").unwrap_or_default(),
        extra: extras_from_block(block),
    }
}

fn configuration_ids(catalog: &TruckCatalog, model: &str, items: &[AccItem]) -> HashSet<String> {
    let mut ids = HashSet::new();
    if let Some(path) = catalog.models.get(model) {
        if let Some(definition) = catalog.defs.get(path) {
            ids.insert(definition.unit_id.clone());
        }
    }
    for item in items {
        if let Some(definition) = catalog.defs.get(item.path.trim_start_matches('/')) {
            ids.insert(definition.unit_id.clone());
        }
    }
    ids
}

fn configuration_valid(catalog: &TruckCatalog, model: &str, items: &[AccItem]) -> bool {
    let ids = configuration_ids(catalog, model, items);
    let paths: HashSet<String> = items
        .iter()
        .map(|item| item.path.trim_start_matches('/').to_string())
        .collect();
    let groups: Vec<Vec<String>> = items.iter().map(AccItem::group).collect();
    let unique_groups: BTreeSet<Vec<String>> = groups.iter().cloned().collect();
    if unique_groups.len() != groups.len() {
        return false;
    }
    for item in items {
        let Some(definition) = catalog.defs.get(item.path.trim_start_matches('/')) else {
            // Mod-provided/unknown parts are preserved, never upgraded and
            // never block a known compatible replacement.
            continue;
        };
        for conflict in truck_catalog::array_values(definition, "conflict_with") {
            let hits_id = ids
                .iter()
                .any(|id| truck_catalog::pattern_matches(&conflict, id));
            let hits_path = paths
                .iter()
                .any(|path| truck_catalog::pattern_matches(&conflict, path));
            if hits_id || hits_path {
                return false;
            }
        }
        let suitable = truck_catalog::array_values(definition, "suitable_for");
        if !suitable.is_empty() {
            let id_ok = suitable.iter().any(|pattern| {
                ids.iter()
                    .any(|id| truck_catalog::pattern_matches(pattern, id))
            });
            let path_ok = suitable.iter().any(|pattern| {
                paths
                    .iter()
                    .any(|path| truck_catalog::pattern_matches(pattern, path))
            });
            if !id_ok && !path_ok {
                return false;
            }
        }
        // defaults/fallback/overrides are game-side pairings, not hard rules.
    }
    true
}

fn template_power(catalog: &TruckCatalog, model: &str, items: &[AccItem]) -> (i64, i64) {
    let mut core = 0_i64;
    for item in items {
        let Some(definition) = catalog.defs.get(item.path.trim_start_matches('/')) else {
            continue;
        };
        match definition.unit_type.as_str() {
            "accessory_engine_data" => {
                core += truck_catalog::definition_spec(definition).unwrap_or(0) * 100
                    + truck_catalog::definition_price(definition)
            }
            "accessory_chassis_data" | "accessory_cabin_data" | "accessory_transmission_data" => {
                core += truck_catalog::definition_price(definition);
            }
            _ => {}
        }
    }
    let _ = model;
    (core, items.len() as i64)
}

// ── Maximum compatible configuration ─────────────────────────────────────────

/// Extract the total wheel count from a chassis definition path such as
/// `def/vehicle/truck/foo/chassis/8x4_bar.sii`.  Returns `None` for paths
/// without an `NxM` pattern.
fn wheel_count_of(definition: &Definition) -> Option<i64> {
    use std::sync::OnceLock;
    static WHEEL_RE: OnceLock<Regex> = OnceLock::new();
    let re = WHEEL_RE.get_or_init(|| Regex::new(r"(\d+)x\d+").expect("wheel regex"));
    let caps = re.captures(&definition.path)?;
    caps.get(1)?.as_str().parse().ok()
}

type DefinitionPool<'a> = HashMap<(String, Vec<String>), Vec<&'a Definition>>;

fn build_pool(catalog: &TruckCatalog) -> DefinitionPool<'_> {
    let mut pool: DefinitionPool<'_> = HashMap::new();
    for definition in catalog.defs.values() {
        let save_type = truck_catalog::definition_save_type(definition);
        let group = item_group(&definition.path, "");
        let base: Vec<String> = group.iter().take(2).cloned().collect();
        pool.entry((save_type, base)).or_default().push(definition);
    }
    for definitions in pool.values_mut() {
        definitions.sort_by(|left, right| {
            // Prefer chassis with fewer wheels, as requested: "minimal wheel
            // count" avoids missing-wheel errors on high-axle chassis whose
            // wheel accessory arrays do not cover every wheel position.
            let left_wheels = wheel_count_of(left).unwrap_or(i64::MAX);
            let right_wheels = wheel_count_of(right).unwrap_or(i64::MAX);
            // Only apply the wheel-count preference to chassis definitions.
            let chassis_left = left.path.contains("/chassis/");
            let chassis_right = right.path.contains("/chassis/");
            if chassis_left && chassis_right && left_wheels != right_wheels {
                return left_wheels.cmp(&right_wheels);
            }
            truck_catalog::definition_power_score(right)
                .cmp(&truck_catalog::definition_power_score(left))
        });
    }
    pool
}

fn candidates_for<'a>(
    pool: &'a DefinitionPool<'a>,
    save_type: &str,
    group: &[String],
    prefix: &str,
    offset: &str,
) -> Vec<&'a Definition> {
    let base: Vec<String> = group.iter().take(2).cloned().collect();
    let Some(definitions) = pool.get(&(save_type.to_string(), base)) else {
        return Vec::new();
    };
    definitions
        .iter()
        .copied()
        .filter(|definition| {
            definition.path.starts_with(prefix) && item_group(&definition.path, offset) == group
        })
        .collect()
}

fn new_item_token(counter: &mut usize) -> String {
    *counter += 1;
    format!("__new__{}", counter)
}

fn group_replacement(
    items: &[AccItem],
    group: &[String],
    definition: &Definition,
    offset: &str,
    slot_name: &str,
    extra: &[(String, String)],
    counter: &mut usize,
) -> AccItem {
    let old_id = items
        .iter()
        .find(|item| item.group() == group)
        .map(|item| item.old_id.clone())
        .unwrap_or_else(|| new_item_token(counter));
    AccItem {
        old_id,
        unit_type: truck_catalog::definition_save_type(definition),
        path: format!("/{}", definition.path.trim_start_matches('/')),
        slot_name: slot_name.to_string(),
        offset: offset.to_string(),
        extra: extra.to_vec(),
    }
}

fn with_replacement(items: &[AccItem], group: &[String], item: AccItem) -> Vec<AccItem> {
    let mut trial = items.to_vec();
    match trial.iter().position(|current| current.group() == group) {
        Some(index) => trial[index] = item,
        None => trial.push(item),
    }
    trial
}

fn apply_for_model(
    catalog: &TruckCatalog,
    model: &str,
    pool: &DefinitionPool<'_>,
    items: &[AccItem],
    counter: &mut usize,
    save_type: &str,
    group: &[String],
    prefix: &str,
    offset: &str,
    slot_name: &str,
    extra: &[(String, String)],
) -> Option<Vec<AccItem>> {
    let candidates = candidates_for(pool, save_type, group, prefix, offset);
    if candidates.is_empty() {
        return None;
    }
    let current = items
        .iter()
        .find(|item| item.group() == group)
        .map(|item| item.path.trim_start_matches('/').to_string())
        .unwrap_or_default();
    for candidate in candidates {
        if candidate.path == current {
            break;
        }
        let replacement =
            group_replacement(items, group, candidate, offset, slot_name, extra, counter);
        let trial = with_replacement(items, group, replacement);
        if configuration_valid(catalog, model, &trial) {
            return Some(trial);
        }
    }
    None
}

fn definition_conflicts_with(definition: &Definition, unit_id: &str) -> bool {
    if unit_id.is_empty() {
        return false;
    }
    truck_catalog::array_values(definition, "conflict_with")
        .iter()
        .any(|pattern| pattern == unit_id)
}

#[allow(clippy::too_many_arguments)]
fn apply_pair(
    catalog: &TruckCatalog,
    model: &str,
    pool: &DefinitionPool<'_>,
    items: &[AccItem],
    counter: &mut usize,
    save_type: &str,
    first: &[String],
    second: &[String],
    prefix: &str,
) -> Option<Vec<AccItem>> {
    let mut first_candidates: Vec<&Definition> = candidates_for(pool, save_type, first, prefix, "")
        .into_iter()
        .collect();
    let mut second_candidates: Vec<&Definition> =
        candidates_for(pool, save_type, second, prefix, "")
            .into_iter()
            .collect();
    // Prefer the maximum cabin (highest price) and the smallest compatible
    // chassis (lowest price).  Skip special-edition chassis such as 100y /
    // anniversary — they require addons the generator does not synthesise.
    first_candidates.sort_by_key(|d| std::cmp::Reverse(truck_catalog::definition_price(d)));
    second_candidates.sort_by_key(|d| truck_catalog::definition_price(d));
    if first_candidates.is_empty() || second_candidates.is_empty() {
        return None;
    }
    let current = |group: &[String]| {
        items
            .iter()
            .find(|item| item.group() == group)
            .map(|item| item.path.trim_start_matches('/').to_string())
            .unwrap_or_default()
    };
    let current_first = current(first);
    let current_second = current(second);
    // Keep the existing cabin if it is already the most expensive one, except
    // when it is a day cab and a sleeper is available.
    for primary in first_candidates {
        // Always prefer the most expensive cabin; do not stop at the current
        // one just because it happens to be listed first.
        let _ = &current_first;
        let id = &primary.unit_id;
        for secondary in &second_candidates {
            let p = secondary.path.to_lowercase();
            if p.contains("100y") || p.contains("anniversary") || p.contains("_100") {
                continue;
            }
            if definition_conflicts_with(secondary, id) {
                continue;
            }
            // Do not break on the current chassis: a bigger cabin may need a
            // different one, and the current chassis is usually listed before
            // the compatible long variant.
            let mut trial = with_replacement(
                items,
                first,
                group_replacement(items, first, primary, "", "", &[], counter),
            );
            trial = with_replacement(
                &trial,
                second,
                group_replacement(items, second, secondary, "", "", &[], counter),
            );
            // Validate only the core mechanical slots.  Accessories carried
            // over from the template are tied to the OLD cabin (e.g. an
            // interior `suitable_for: duty...`), so they must not reject the
            // new cabin — they will be re-upgraded after the pair is chosen.
            let core: Vec<AccItem> = trial
                .iter()
                .filter(|item| {
                    let g = item.group();
                    g.first().map(String::as_str) == Some("core")
                        && matches!(
                            g.get(1).map(String::as_str),
                            Some("data")
                                | Some("cabin")
                                | Some("chassis")
                                | Some("engine")
                                | Some("transmission")
                        )
                })
                .cloned()
                .collect();
            let valid = configuration_valid(catalog, model, &core);
            if valid {
                return Some(trial);
            }
        }
    }
    None
}

/// Remove accessories whose `suitable_for` / `conflict_with` no longer
/// matches the chosen cabin/chassis after an upgrade.  Game addons often
/// declare a specific cabin in `suitable_for`; keeping such a part from the
/// old template would invalidate the whole configuration.
fn prune_incompatible_accessories(catalog: &TruckCatalog, model: &str, items: &mut Vec<AccItem>) {
    let ids = configuration_ids(catalog, model, items);
    let paths: HashSet<String> = items
        .iter()
        .map(|item| item.path.trim_start_matches('/').to_string())
        .collect();
    items.retain(|item| {
        let Some(def) = catalog.defs.get(item.path.trim_start_matches('/')) else {
            return true; // mod-provided parts are preserved
        };
        for conflict in truck_catalog::array_values(def, "conflict_with") {
            if ids
                .iter()
                .any(|id| truck_catalog::pattern_matches(&conflict, id))
                || paths
                    .iter()
                    .any(|p| truck_catalog::pattern_matches(&conflict, p))
            {
                return false;
            }
        }
        let suitable = truck_catalog::array_values(def, "suitable_for");
        if suitable.is_empty() {
            return true;
        }
        suitable.iter().any(|pat| {
            ids.iter().any(|id| truck_catalog::pattern_matches(pat, id))
                || paths.iter().any(|p| truck_catalog::pattern_matches(pat, p))
        })
    });
}

/// Build the strongest complete configuration available for a model, using
/// only parts from the installed game.  Every slot is filled from the game's
/// own definitions and checked for compatibility.
fn upgrade_configuration(
    catalog: &TruckCatalog,
    model: &str,
    original: &[AccItem],
    pool: &DefinitionPool<'_>,
) -> (Vec<AccItem>, usize) {
    let mut items = original.to_vec();
    let mut changed = 0_usize;
    let mut counter = 0_usize;
    let prefix = format!("def/vehicle/truck/{}/", model);
    let data_group = vec!["core".to_string(), "data".to_string()];

    // Base data definition.
    if !items.iter().any(|item| item.group() == data_group) {
        if let Some(path) = catalog.models.get(model) {
            if catalog.defs.contains_key(path) {
                if let Some(next) = apply_for_model(
                    catalog,
                    model,
                    pool,
                    &items,
                    &mut counter,
                    "vehicle_accessory",
                    &data_group,
                    path,
                    "",
                    "",
                    &[],
                ) {
                    items = next;
                    changed += 1;
                }
            }
        }
    }

    // Engine first: raw capability defines which chassis/cabin combinations work.
    let engine_group = vec!["core".to_string(), "engine".to_string()];
    if let Some(next) = apply_for_model(
        catalog,
        model,
        pool,
        &items,
        &mut counter,
        "vehicle_accessory",
        &engine_group,
        &prefix,
        "",
        "",
        &[],
    ) {
        items = next;
        changed += 1;
    }

    // Cabin + chassis as a compatible pair.
    let cabin_group = vec!["core".to_string(), "cabin".to_string()];
    let chassis_group = vec!["core".to_string(), "chassis".to_string()];
    if let Some(next) = apply_pair(
        catalog,
        model,
        pool,
        &items,
        &mut counter,
        "vehicle_accessory",
        &cabin_group,
        &chassis_group,
        &prefix,
    ) {
        items = next;
        changed += 2;
    }

    // Mechanical/cosmetic core slots: strongest compatible part in each.
    for slot in ["transmission", "interior", "head_light", "paint_job"] {
        let group = vec!["core".to_string(), slot.to_string()];
        let save_type = if slot == "paint_job" {
            "vehicle_paint_job_accessory"
        } else {
            "vehicle_accessory"
        };
        if let Some(next) = apply_for_model(
            catalog,
            model,
            pool,
            &items,
            &mut counter,
            save_type,
            &group,
            &prefix,
            "",
            "",
            &[],
        ) {
            items = next;
            changed += 1;
        }
    }

    // Wheels: standard front/rear pairs, best compatible part per slot.
    let mut wheel_dirs: Vec<&str> = WHEEL_DIRS.to_vec();
    wheel_dirs.sort_unstable();
    for directory in wheel_dirs {
        let offsets: &[&str] = if directory.starts_with("r_") {
            &["0", "2"]
        } else {
            &["0"]
        };
        for offset in offsets {
            let group = vec![
                "wheel".to_string(),
                directory.to_string(),
                offset.to_string(),
            ];
            let wheel_prefix = format!("def/vehicle/{}/", directory);
            if let Some(next) = apply_for_model(
                catalog,
                model,
                pool,
                &items,
                &mut counter,
                "vehicle_wheel_accessory",
                &group,
                &wheel_prefix,
                offset,
                "",
                &[],
            ) {
                items = next;
                changed += 1;
            }
        }
    }

    // Addon/cosmetic slots: hood, bumper, grill, mirrors, exhaust, tank, ...
    let mut addon_slots: BTreeSet<(String, String)> = BTreeSet::new();
    let acc_root = format!("def/vehicle/truck/{}/accessory/", model);
    for path in catalog.defs.keys() {
        if !path.starts_with(&acc_root) {
            continue;
        }
        let rest = &path[acc_root.len()..];
        let Some(slot) = rest.split('/').next() else {
            continue;
        };
        if slot.is_empty() {
            continue;
        }
        addon_slots.insert((slot.to_string(), format!("{}{}/", acc_root, slot)));
    }
    for (slot, item_prefix) in addon_slots {
        let group = vec!["acc".to_string(), slot.clone()];
        if items.iter().any(|current| current.group() == group) {
            continue;
        }
        let save_type = catalog
            .defs
            .values()
            .find(|d| d.path.starts_with(&item_prefix) && is_accessory_type(&d.unit_type))
            .map(truck_catalog::definition_save_type)
            .unwrap_or_else(|| "vehicle_addon_accessory".to_string());
        if let Some(next) = apply_for_model(
            catalog,
            model,
            pool,
            &items,
            &mut counter,
            &save_type,
            &group,
            &item_prefix,
            "",
            "",
            &[],
        ) {
            items = next;
            changed += 1;
        }
    }

    (items, changed)
}

// ── Templates ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TemplateSource {
    Preview,
    Save,
    /// Catalog-only model bought as a used truck: no save/preview clone was
    /// available, so accessories are synthesised from the game catalog.
    Fallback,
}

#[derive(Debug, Clone)]
struct Template {
    items: Vec<AccItem>,
    block: String,
    vehicle: Option<UnitSpan>,
    accessory_blocks: HashMap<String, String>,
    source: TemplateSource,
    score: (i64, i64, u8, String),
}

#[derive(Debug, Clone)]
struct PreviewTemplate {
    block: String,
    accessory_blocks: HashMap<String, String>,
    items: Vec<AccItem>,
}

/// Preview files put the opening brace on the next line; the save scanner
/// expects it on the header line.
fn normalized_preview_text(raw: &str) -> String {
    let regex = re(r"(?m)^(\s*[\w.]+\s*:\s*[\w.]+)\s*\r?\n\s*\{");
    regex.replace_all(raw, "$1 {").to_string()
}

/// Extract a clone-ready template from the game's own initial-save preview.
fn preview_template(catalog: &TruckCatalog, model: &str) -> Option<PreviewTemplate> {
    let raw = catalog.previews.get(model)?;
    let text = normalized_preview_text(raw);
    let lines = sii::lines(&text);
    let units = sii::parse_units(&text);
    let vehicles: Vec<&UnitSpan> = units
        .iter()
        .filter(|unit| unit.unit_type == "vehicle")
        .collect();
    if vehicles.len() != 1 {
        return None;
    }
    let block = sii::unit_block(&lines, vehicles[0]);
    let ref_regex = re(r"(?m)^\s*accessories\s*\[\s*\d*\s*\]\s*:\s*([^\r\n]+)");
    let references: Vec<String> = ref_regex
        .captures_iter(&block)
        .map(|caps| caps[1].trim().to_string())
        .collect();
    if references.is_empty() {
        return None;
    }
    let unique: BTreeSet<&String> = references.iter().collect();
    if unique.len() != references.len() {
        return None;
    }
    let by_id: HashMap<&str, &UnitSpan> =
        units.iter().map(|unit| (unit.id.as_str(), unit)).collect();
    let mut accessory_blocks = HashMap::new();
    let mut items = Vec::new();
    for reference in &references {
        let unit = *by_id.get(reference.as_str())?;
        if !is_accessory_type(&unit.unit_type) {
            return None;
        }
        let acc_block = sii::unit_block(&lines, unit);
        let path = data_path(&acc_block)?;
        if !catalog.paths.contains(path.trim_start_matches('/')) {
            return None;
        }
        accessory_blocks.insert(reference.clone(), acc_block.clone());
        items.push(acc_item_from_block(
            reference.clone(),
            unit.unit_type.clone(),
            path,
            &acc_block,
        ));
    }
    if !items
        .iter()
        .any(|item| item.path.trim_end_matches('/').ends_with("data.sii"))
    {
        return None;
    }
    Some(PreviewTemplate {
        block,
        accessory_blocks,
        items,
    })
}

fn pick_templates(state: &SaveState, catalog: &TruckCatalog) -> BTreeMap<String, Template> {
    let mut templates: BTreeMap<String, Template> = BTreeMap::new();
    for unit in &state.units {
        if unit.unit_type != "vehicle" {
            continue;
        }
        let block = sii::unit_block(&state.lines, unit);
        let references = sii::array_values(&block, "accessories");
        if references.is_empty()
            || references
                .iter()
                .any(|reference| !state.accessory_paths.contains_key(reference))
        {
            continue;
        }
        let paths: Vec<String> = references
            .iter()
            .filter_map(|reference| state.accessory_paths.get(reference).cloned())
            .collect();
        let Some(data_path_value) = paths.iter().find(|path| path.ends_with("/data.sii")) else {
            continue;
        };
        let Some(model) = model_from_data_path(data_path_value) else {
            continue;
        };
        let mut items = Vec::new();
        for (reference, path) in references.iter().zip(paths.iter()) {
            let acc_unit = &state.accessory_units[reference];
            let acc_block = sii::unit_block(&state.lines, acc_unit);
            items.push(acc_item_from_block(
                reference.clone(),
                acc_unit.unit_type.clone(),
                path.clone(),
                &acc_block,
            ));
        }
        let power = template_power(catalog, &model, &items);
        let score = (
            power.0,
            power.1,
            u8::from(state.owned_ids.contains(&unit.id)),
            unit.id.clone(),
        );
        let template = Template {
            items,
            block: block.clone(),
            vehicle: Some(unit.clone()),
            accessory_blocks: HashMap::new(),
            source: TemplateSource::Save,
            score: score.clone(),
        };
        if templates
            .get(&model)
            .map(|current| score > current.score)
            .unwrap_or(true)
        {
            templates.insert(model, template);
        }
    }

    let mut models: Vec<String> = catalog.models.keys().cloned().collect();
    models.sort();
    for model in models {
        let Some(preview) = preview_template(catalog, &model) else {
            continue;
        };
        let power = template_power(catalog, &model, &preview.items);
        let score = (power.0, power.1, 0, format!("preview:{}", model));
        if templates
            .get(&model)
            .map(|current| score > current.score)
            .unwrap_or(true)
        {
            templates.insert(
                model,
                Template {
                    items: preview.items,
                    block: preview.block,
                    vehicle: None,
                    accessory_blocks: preview.accessory_blocks,
                    source: TemplateSource::Preview,
                    score: score.clone(),
                },
            );
        }
    }
    templates
}

/// Minimum accessory set that still gives the new truck exactly one base
/// model definition.  The upgrade pass then fills every compatible slot from
/// the game catalog, including engines that are not offered in any dealership.
fn fallback_items(catalog: &TruckCatalog, model: &str) -> Option<Vec<AccItem>> {
    let path = catalog.models.get(model)?;
    let definition = catalog.defs.get(path)?;
    Some(vec![AccItem {
        old_id: format!("__new__{}", path),
        unit_type: truck_catalog::definition_save_type(definition),
        path: path.clone(),
        slot_name: String::new(),
        offset: String::new(),
        extra: Vec::new(),
    }])
}

fn synthetic_vehicle_block() -> String {
    "vehicle : __fallback__ {\n\
     accessories: 0\n\
     odometer: 0\n\
     integrity_odometer: 0\n\
     trip_distance_km: 0\n\
     engine_wear: 0\n\
     transmission_wear: 0\n\
     cabin_wear: 0\n\
     chassis_wear: 0\n\
     body_wear: 0\n\
     paint_wear: 0\n\
     engine_wear_unfixable: 0\n\
     transmission_wear_unfixable: 0\n\
     cabin_wear_unfixable: 0\n\
     chassis_wear_unfixable: 0\n\
     body_wear_unfixable: 0\n\
     paint_wear_unfixable: 0\n\
     wheels_wear[0]: 0\n\
     wheels_wear_unfixable[0]: 0\n\
     fuel_relative: &3f800000\n\
     }\n"
    .to_string()
}

/// Read-only structural donor for a catalog-only truck.  Game preview data is
/// preferred because it is the game's own vehicle layout; an existing save
/// vehicle (including a dealer offer) is only read, never edited.
fn fallback_vehicle_block(state: &SaveState, catalog: &TruckCatalog, model: &str) -> String {
    if let Some(raw) = catalog.previews.get(model) {
        let text = normalized_preview_text(raw);
        let lines = sii::lines(&text);
        let units = sii::parse_units(&text);
        if let Some(unit) = units.iter().find(|unit| unit.unit_type == "vehicle") {
            return sii::unit_block(&lines, unit);
        }
    }
    let donor = state
        .units
        .iter()
        .find(|unit| unit.unit_type == "vehicle" && state.owned_ids.contains(&unit.id))
        .or_else(|| state.units.iter().find(|unit| unit.unit_type == "vehicle"));
    donor
        .map(|unit| sii::unit_block(&state.lines, unit))
        .unwrap_or_else(synthetic_vehicle_block)
}

fn fallback_template(state: &SaveState, catalog: &TruckCatalog, model: &str) -> Option<Template> {
    let items = fallback_items(catalog, model)?;
    let power = template_power(catalog, model, &items);
    Some(Template {
        items,
        // Python only zeroes fields that already exist in the donor block; it
        // never invents attributes.  Adding fields such as `body_wear` to a
        // vehicle that does not declare them makes the game abort with
        // "has no attribute named ..." and produces the save-load loop.
        // clean_vehicle_block() already zeroes every supported field.
        block: fallback_vehicle_block(state, catalog, model),
        vehicle: None,
        accessory_blocks: HashMap::new(),
        source: TemplateSource::Fallback,
        score: (power.0, power.1, 0, format!("fallback:{}", model)),
    })
}

// ── Cloning and cleaning ─────────────────────────────────────────────────────

fn number_pattern() -> &'static str {
    r"-?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
}

/// Zero only the numeric part of matching fields (the Python `_zero_fields`
/// behaviour), preserving indentation and line endings.
fn zero_numbers(block: &str, keys: &[&str], indexed: bool) -> String {
    let alternation = keys
        .iter()
        .map(|key| regex::escape(key))
        .collect::<Vec<_>>()
        .join("|");
    let suffix = if indexed { r"(?:\[\d+\])?" } else { "" };
    let regex = re(&format!(
        r"^(\s*(?:{})(?:{}):\s*)({})([^\r\n]*)$",
        alternation,
        suffix,
        number_pattern()
    ));
    sii::lines(block)
        .iter()
        .map(|line| {
            let (content, eol) = split_eol(line);
            let edited = regex
                .replace(content, |caps: &regex::Captures| {
                    format!("{}0{}", &caps[1], &caps[3])
                })
                .to_string();
            format!("{}{}", edited, eol)
        })
        .collect()
}

fn split_eol(line: &str) -> (&str, &str) {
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

/// Replace the whole value of matching fields (Python's final wear loop).
fn set_field_values(block: &str, keys: &[&str], value: &str) -> String {
    let alternation = keys
        .iter()
        .map(|key| regex::escape(key))
        .collect::<Vec<_>>()
        .join("|");
    let regex = re(&format!(
        r"^(\s*(?:{})(?:\[\d+\])?:\s*)([^\r\n]+)$",
        alternation
    ));
    sii::lines(block)
        .iter()
        .map(|line| {
            let (content, eol) = split_eol(line);
            let edited = regex
                .replace(content, |caps: &regex::Captures| {
                    format!("{}{}", &caps[1], value)
                })
                .to_string();
            format!("{}{}", edited, eol)
        })
        .collect()
}

fn clean_vehicle_block(block: &str) -> String {
    let mut block = block.to_string();
    // save_tools._repair_all_block
    block = zero_numbers(
        &block,
        &[
            "engine_wear_unfixable",
            "transmission_wear_unfixable",
            "cabin_wear_unfixable",
            "chassis_wear_unfixable",
            "body_wear_unfixable",
            "paint_wear_unfixable",
        ],
        false,
    );
    block = zero_numbers(&block, &["wheels_wear_unfixable"], true);
    block = zero_numbers(
        &block,
        &[
            "chassis_wear",
            "engine_wear",
            "transmission_wear",
            "cabin_wear",
            "body_wear",
            "paint_wear",
        ],
        false,
    );
    block = zero_numbers(&block, &["wheels_wear"], true);
    // save_tools._reset_odometers_block
    block = zero_numbers(
        &block,
        &["odometer", "integrity_odometer", "trip_distance_km"],
        false,
    );
    // truck_shop._clean_vehicle_block final pass
    let mut wear_keys: Vec<&str> = WEAR_KEYS.to_vec();
    wear_keys.retain(|key| *key != "fuel_relative");
    block = set_field_values(&block, &wear_keys, "0");
    set_field_values(&block, &["fuel_relative"], "&3f800000")
}

fn clone_accessory_block(block: &str, unit_type: &str, new_id: &str, new_path: &str) -> String {
    replace_data_path(&replace_unit_id(block, unit_type, new_id), new_path)
}

fn clone_vehicle_block(block: &str, new_id: &str, new_refs: &[String]) -> String {
    let block = replace_unit_id(block, "vehicle", new_id);
    let scalar = re(r"^\s*accessories\s*:\s*\d+");
    let indexed = re(r"^\s*accessories\s*\[\s*\d*\s*\]\s*:");
    let lines = sii::lines(&block);
    let start = lines.iter().position(|line| {
        let (content, _eol) = split_eol(line);
        scalar.is_match(content) || indexed.is_match(content)
    });
    let Some(start) = start else {
        return block;
    };
    let mut stop = start + 1;
    while stop < lines.len() {
        let (content, _eol) = split_eol(&lines[stop]);
        if !indexed.is_match(content) {
            break;
        }
        stop += 1;
    }
    let (content, line_ending) = split_eol(&lines[start]);
    let indent = leading_whitespace(content);
    let newline = if line_ending == "\r\n" { "\r\n" } else { "\n" };
    let mut replacement = vec![format!(
        "{}{}: {}{}",
        indent,
        "accessories",
        new_refs.len(),
        newline
    )];
    replacement.extend(new_refs.iter().enumerate().map(|(index, reference)| {
        format!(
            "{}{}[{}]: {}{}",
            indent, "accessories", index, reference, newline
        )
    }));
    let mut edited = lines;
    edited.splice(start..stop, replacement);
    // Remove any ``accessories[]:`` lines (including commented ones).  These
    // reference game-defined default accessories that are NOT cloned as units;
    // leaving them creates dangling pointers and makes the game abort the load
    // with "has dangling pointer ... in the attribute named 'accessories'".
    edited.retain(|line| {
        let (content, _) = split_eol(line);
        !re(r"^\s*(?://\s*)?accessories\s*\[\s*\]\s*:").is_match(content)
    });
    clean_vehicle_block(&edited.concat())
}

fn synthesize_accessory(item: &AccItem, new_id: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("{} : {} {{\n", item.unit_type, new_id));
    if !item.offset.is_empty() {
        out.push_str(&format!(" offset: {}\n", item.offset));
    }
    if !item.slot_name.is_empty() {
        out.push_str(&format!(" slot_name: {}\n", item.slot_name));
    }
    for (key, value) in &item.extra {
        out.push_str(&format!(" {}: {}\n", key, value));
    }
    if item.unit_type == "vehicle_wheel_accessory"
        && !item.extra.iter().any(|(key, _)| key == "paint_color")
    {
        out.push_str(" paint_color: (1, 1, 1)\n");
    }
    if item.unit_type == "vehicle_paint_job_accessory" {
        out.push_str(" mask_r_color: (1, 0, 0)\n");
        out.push_str(" mask_g_color: (0, 1, 0)\n");
        out.push_str(" mask_b_color: (0, 0, 1)\n");
        out.push_str(" flake_color: (0, 1, 0)\n");
        out.push_str(" flip_color: (1, 0, 0)\n");
        // A neutral white base avoids the engine painting the whole cab/front
        // in a dark grey tint, which made hoods and fenders look black.
        out.push_str(" base_color: (&3f800000, &3f800000, &3f800000)\n");
    }
    let path = format!("/{}", item.path.trim_start_matches('/'));
    out.push_str(&format!(" data_path: \"{}\"\n", path));
    out.push_str(" refund: 0\n}\n");
    out
}

fn python_dict_repr(counts: &BTreeMap<String, usize>) -> String {
    let body = counts
        .iter()
        .map(|(key, value)| format!("'{}': {}", key, value))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{}}}", body)
}

// ── Purchase-specific validation ─────────────────────────────────────────────

fn validate_purchase(
    original: &str,
    edited: &str,
    vehicles: &BTreeSet<String>,
    accessories: &BTreeSet<String>,
    profits: &BTreeSet<String>,
    garages: &BTreeSet<String>,
    counts: &BTreeMap<String, usize>,
) -> Result<(), String> {
    sii::validate_edit(original, edited)?;
    let lines = sii::lines(edited);
    let units = sii::parse_units(edited);
    let mut by_id: HashMap<String, UnitSpan> = HashMap::new();
    for unit in &units {
        if by_id.insert(unit.id.clone(), unit.clone()).is_some() {
            return Err("после правки появились повторяющиеся ID".to_string());
        }
    }
    let mut new_objects: BTreeSet<String> = BTreeSet::new();
    new_objects.extend(vehicles.iter().cloned());
    new_objects.extend(accessories.iter().cloned());
    new_objects.extend(profits.iter().cloned());
    for unit_id in &new_objects {
        if !by_id.contains_key(unit_id) {
            return Err(format!("новый объект {} не найден после правки", unit_id));
        }
    }

    let player = units
        .iter()
        .find(|unit| unit.unit_type == "player")
        .ok_or_else(|| "после правки нет блока player".to_string())?;
    let pblock = sii::unit_block(&lines, player);
    let trucks: Vec<String> = sii::array_values(&pblock, "trucks")
        .into_iter()
        .map(|value| value.trim().to_string())
        .collect();
    let logs: Vec<String> = sii::array_values(&pblock, "truck_profit_logs")
        .into_iter()
        .map(|value| value.trim().to_string())
        .collect();
    let truck_set: BTreeSet<&str> = trucks.iter().map(String::as_str).collect();
    let log_set: BTreeSet<&str> = logs.iter().map(String::as_str).collect();
    if truck_set.len() != trucks.len() || log_set.len() != logs.len() {
        return Err("дубли в списках владения".to_string());
    }
    if !vehicles.iter().all(|id| truck_set.contains(id.as_str()))
        || !profits.iter().all(|id| log_set.contains(id.as_str()))
    {
        return Err("новые грузовики не привязаны к игроку".to_string());
    }
    match sii::scalar_int(&pblock, "trucks") {
        Some(count) if count as usize == trucks.len() => {}
        _ => return Err("счётчик trucks не совпадает со списком".to_string()),
    }
    match sii::scalar_int(&pblock, "truck_profit_logs") {
        Some(count) if count as usize == logs.len() => {}
        _ => return Err("счётчик truck_profit_logs не совпадает со списком".to_string()),
    }

    let mut used_garage: BTreeMap<String, usize> = BTreeMap::new();
    for unit in &units {
        if unit.unit_type != "garage" {
            continue;
        }
        let gblock = sii::unit_block(&lines, unit);
        let refs: Vec<String> = sii::array_values(&gblock, "vehicles")
            .into_iter()
            .map(|value| value.trim().to_string())
            .collect();
        for vehicle in vehicles {
            let occurrences = refs
                .iter()
                .filter(|reference| **reference == *vehicle)
                .count();
            if occurrences > 0 {
                *used_garage.entry(vehicle.clone()).or_insert(0) += occurrences;
            }
        }
        if let Some(count) = sii::scalar_int(&gblock, "vehicles") {
            if count as usize != refs.len() {
                return Err(format!(
                    "счётчик vehicles в гараже {} не совпадает",
                    unit.id
                ));
            }
        }
    }
    if let Some((vehicle, count)) = vehicles
        .iter()
        .map(|vehicle| (vehicle, used_garage.get(vehicle).copied().unwrap_or(0)))
        .find(|(_, count)| *count != 1)
    {
        let mut bad = BTreeMap::new();
        for id in vehicles {
            let count = used_garage.get(id).copied().unwrap_or(0);
            if count != 1 {
                bad.insert(id.clone(), count);
            }
        }
        let _ = (vehicle, count);
        return Err(format!(
            "новый грузовик не привязан ровно к одному гаражу: {}",
            python_dict_repr(&bad)
        ));
    }
    let _ = garages;

    let vehicle_owners: HashMap<&str, Vec<Vec<String>>> = units
        .iter()
        .filter(|unit| unit.unit_type == "vehicle")
        .map(|unit| {
            (
                unit.id.as_str(),
                vec![
                    sii::array_values(&sii::unit_block(&lines, unit), "accessories")
                        .into_iter()
                        .map(|value| value.trim().to_string())
                        .collect(),
                ],
            )
        })
        .collect();
    for vehicle in vehicles {
        let Some(unit) = by_id.get(vehicle) else {
            continue;
        };
        let vblock = sii::unit_block(&lines, unit);
        let refs: Vec<String> = sii::array_values(&vblock, "accessories")
            .into_iter()
            .map(|value| value.trim().to_string())
            .collect();
        match sii::scalar_int(&vblock, "accessories") {
            Some(count) if count as usize == refs.len() => {}
            _ => return Err(format!("счётчик accessories у {} не совпадает", vehicle)),
        }
        if counts.get(vehicle).copied() != Some(refs.len()) {
            return Err("число аксессуаров изменилось при клонировании".to_string());
        }
        let unique: BTreeSet<&str> = refs.iter().map(String::as_str).collect();
        if unique.len() != refs.len() {
            return Err("аксессуары нового грузовика дублируются".to_string());
        }
        if refs.iter().any(|reference| {
            by_id
                .get(reference)
                .map(|owner| !is_accessory_type(&owner.unit_type))
                .unwrap_or(true)
        }) {
            return Err("есть ссылка на несуществующий аксессуар".to_string());
        }
        let base_count = refs
            .iter()
            .filter_map(|reference| data_path(&sii::unit_block(&lines, &by_id[reference])))
            .filter(|path| path.ends_with("/data.sii"))
            .count();
        if base_count != 1 {
            return Err("у грузовика нет ровно одной базовой модели".to_string());
        }
    }
    for accessory in accessories {
        let owners = vehicle_owners
            .values()
            .filter(|refs| refs.iter().any(|group| group.contains(accessory)))
            .count();
        if owners != 1 {
            return Err("новый аксессуар используется более одного раза".to_string());
        }
    }
    Ok(())
}

// ── Plan construction ────────────────────────────────────────────────────────

/// Build, but do not write, the edited save text for a purchase.
///
/// `only_models` limits the plan to one (or several) catalog models, exactly
/// like Python's `prepare_purchase(..., only_models=...)`.  Errors are the
/// original Russian messages, suitable for a user-facing toast.
pub fn prepare_purchase(
    text: &str,
    game: &str,
    catalog: &TruckCatalog,
    only_models: Option<&BTreeSet<String>>,
) -> Result<PurchasePlan, String> {
    if !text.trim_start_matches('\u{feff}').starts_with("SiiNunit") {
        return Err("Сохранение не в текстовом формате SII".to_string());
    }
    let state = SaveState::new(text)?;
    let players: Vec<&UnitSpan> = state
        .units
        .iter()
        .filter(|unit| unit.unit_type == "player")
        .collect();
    if players.len() != 1 {
        return Err("Нужен ровно один блок player".to_string());
    }
    let player = players[0].clone();

    let mut templates = pick_templates(&state, catalog);
    // A catalog model with no save/preview clone is still buyable as a used
    // truck.  Build its accessories from the game's own definitions and use a
    // read-only vehicle layout donor; existing templates always win.
    for model in catalog.models.keys() {
        if !templates.contains_key(model) {
            if let Some(template) = fallback_template(&state, catalog, model) {
                templates.insert(model.clone(), template);
            }
        }
    }

    // Free slots come from owned garages and empty slot cells.  A garage is
    // open when its status is a valid owned state (6 = tiny/1, 2 = small/3, 3 =
    // large/5) or the legacy placeholder state (1) that already lists vehicles.
    // The slot budget is the garage's declared vehicle count (falling back to the
    // status-implied capacity), every entry holding a real truck occupies one
    // slot, and a `null` entry marks a free slot — partially filled garages
    // therefore still expose the slots they have not taken yet.
    let mut free_slots: Vec<(String, usize)> = Vec::new();
    for unit in &state.units {
        if unit.unit_type != "garage" {
            continue;
        }
        let block = sii::unit_block(&state.lines, unit);
        let Some(status) = sii::scalar_int(&block, "status") else {
            continue;
        };
        let declared = sii::scalar_int(&block, "vehicles").unwrap_or(0);
        let open = matches!(status, 2 | 3 | 6) || (status == 1 && declared > 0);
        if !open {
            continue;
        }
        let capacity = if declared > 0 {
            declared
        } else {
            garage_capacity(status)
        };
        let entries = sii::array_values(&block, "vehicles");
        let occupied = entries.iter().filter(|value| !is_empty_slot(value)).count() as i64;
        let free_count = (capacity - occupied).max(0);
        let mut remaining = free_count;
        for (index, value) in entries.iter().enumerate() {
            if remaining <= 0 {
                break;
            }
            if is_empty_slot(value) {
                free_slots.push((unit.id.clone(), index));
                remaining -= 1;
            }
        }
        let capacity_usize = capacity.max(0) as usize;
        for index in entries.len()..capacity_usize {
            if remaining <= 0 {
                break;
            }
            free_slots.push((unit.id.clone(), index));
            remaining -= 1;
        }
    }

    let mut owned_models = BTreeSet::new();
    for unit in &state.units {
        if unit.unit_type != "vehicle" || !state.owned_ids.contains(&unit.id) {
            continue;
        }
        if let Some(model) =
            model_of_vehicle(&sii::unit_block(&state.lines, unit), &state.accessory_paths)
        {
            owned_models.insert(model);
        }
    }

    let mut report = PurchaseReport {
        game: game.to_string(),
        added: Vec::new(),
        skipped: BTreeMap::new(),
        upgrades: 0,
        free_slots: free_slots.len(),
        catalog_models: catalog.models.len(),
    };

    let catalog_models: BTreeSet<String> = catalog.models.keys().cloned().collect();
    let wanted = only_models.cloned();
    let mut targets: Vec<String>;
    if let Some(ref wanted) = wanted {
        let unknown: Vec<String> = wanted.difference(&catalog_models).cloned().collect();
        if !unknown.is_empty() {
            return Err(format!(
                "Модели нет в каталоге игры: {}",
                unknown.join(", ")
            ));
        }
        let already: Vec<String> = wanted.intersection(&owned_models).cloned().collect();
        if !already.is_empty() {
            return Err(format!("Модель уже куплена: {}", already.join(", ")));
        }
        let no_template: Vec<String> = wanted
            .difference(&templates.keys().cloned().collect())
            .cloned()
            .collect();
        if !no_template.is_empty() {
            return Err(format!(
                "Для модели нет безопасного шаблона в игре и сохранении: {}",
                no_template.join(", ")
            ));
        }
        targets = wanted.iter().cloned().collect();
    } else {
        targets = templates
            .keys()
            .filter(|model| catalog_models.contains(*model) && !owned_models.contains(*model))
            .cloned()
            .collect();
        for model in &owned_models {
            if templates.contains_key(model) {
                report
                    .skipped
                    .insert(model.clone(), "уже куплена".to_string());
            }
        }
        for model in templates
            .keys()
            .filter(|model| !targets.contains(model) && !owned_models.contains(*model))
        {
            report
                .skipped
                .insert(model.clone(), "нет данных в установленной игре".to_string());
        }
        for model in catalog_models.difference(&templates.keys().cloned().collect()) {
            report.skipped.insert(
                model.clone(),
                "нет шаблона в игре или сохранении".to_string(),
            );
        }
        if targets.is_empty() {
            return Err("Все доступные модели уже куплены или кликать нечего".to_string());
        }
    }

    if targets.len() > free_slots.len() {
        if wanted.is_some() {
            return Err("Нет свободных мест в купленных гаражах".to_string());
        }
        targets.truncate(free_slots.len());
        for model in templates.keys() {
            if !targets.contains(model)
                && catalog_models.contains(model)
                && !owned_models.contains(model)
            {
                report
                    .skipped
                    .insert(model.clone(), "нет свободного места в гаражах".to_string());
            }
        }
    }
    if targets.is_empty() {
        return Err("Нет свободных мест в купленных гаражах".to_string());
    }

    let nameless = sii::first_line_id(&state.lines).unwrap_or_else(|| "_nameless.shop.0000".into());
    let prefix = nameless.split('.').nth(1).unwrap_or("shop").to_string();
    let mut used_ids: HashSet<String> = state.by_id.keys().cloned().collect();
    let mut counter = 0_u64;
    let mut new_id = || loop {
        counter += 1;
        let candidate = format!(
            "_nameless.{}.ff{:02x}.{:04x}",
            prefix,
            counter / 0x10000,
            counter % 0x10000
        );
        if used_ids.insert(candidate.clone()) {
            return candidate;
        }
    };

    let newline = sii::newline_of(text);
    let mut new_units: Vec<String> = Vec::new();
    let mut new_vehicle_ids = BTreeSet::new();
    let mut new_profit_ids = BTreeSet::new();
    let mut new_accessory_ids = BTreeSet::new();
    let mut replace_ops: Vec<(String, String)> = Vec::new();
    let mut slot_ops: Vec<(String, usize, String)> = Vec::new();
    let mut accessory_counts: BTreeMap<String, usize> = BTreeMap::new();

    // Build the definition pool once for all trucks instead of rescanning and
    // parsing 25k+ definitions for every single model.
    let pool = build_pool(catalog);
    for model in &targets {
        let template = &templates[model];
        let (mut items, mut upgrades) =
            upgrade_configuration(catalog, model, &template.items, &pool);
        // Drop accessories left over from the old cabin that declare a
        // `suitable_for` incompatible with the newly chosen cabin; otherwise
        // the final validation would reject the whole upgrade and restore the
        // old day cab (the source of the W900 / 579 crash and small cabins).
        prune_incompatible_accessories(catalog, model, &mut items);
        if !configuration_valid(catalog, model, &items) {
            let mut fallback = template.items.clone();
            prune_incompatible_accessories(catalog, model, &mut fallback);
            items = fallback;
            upgrades = 0;
        }
        report.upgrades += upgrades;

        let mut new_refs = Vec::new();
        for item in &items {
            let fresh = new_id();
            new_refs.push(fresh.clone());
            if item.old_id.starts_with("__new__") {
                new_units.push(synthesize_accessory(item, &fresh));
            } else if template.source == TemplateSource::Preview {
                let block = template.accessory_blocks[&item.old_id].clone();
                new_units.push(clone_accessory_block(
                    &block,
                    &item.unit_type,
                    &fresh,
                    &format!("/{}", item.path.trim_start_matches('/')),
                ));
            } else {
                let source = &state.accessory_units[&item.old_id];
                let block = sii::unit_block(&state.lines, source);
                new_units.push(clone_accessory_block(
                    &block,
                    &item.unit_type,
                    &fresh,
                    &format!("/{}", item.path.trim_start_matches('/')),
                ));
            }
            new_accessory_ids.insert(fresh);
        }

        let vehicle_id = new_id();
        let vehicle_block = match template.source {
            TemplateSource::Preview | TemplateSource::Fallback => template.block.clone(),
            TemplateSource::Save => {
                let vehicle = template
                    .vehicle
                    .as_ref()
                    .expect("save template always has a vehicle unit");
                sii::unit_block(&state.lines, vehicle)
            }
        };
        new_units.push(clone_vehicle_block(&vehicle_block, &vehicle_id, &new_refs));
        let profit_id = new_id();
        new_units.push(format!(
            "profit_log : {} {{\n stats_data: 0\n acc_distance_free: 0\n \
             acc_distance_on_job: 0\n history_age: nil\n}}{}",
            profit_id, newline
        ));
        new_vehicle_ids.insert(vehicle_id.clone());
        new_profit_ids.insert(profit_id);
        accessory_counts.insert(vehicle_id.clone(), new_refs.len());

        let (garage_id, slot) = free_slots.remove(0);
        slot_ops.push((garage_id.clone(), slot, vehicle_id.clone()));
        report.added.push(AddedTruck {
            model: model.clone(),
            vehicle_id,
            garage: garage_id,
            slot,
            accessories: new_refs.len(),
            upgrades,
        });
    }

    let mut player_block = sii::unit_block(&state.lines, &player);
    let mut trucks = sii::array_values(&player_block, "trucks");
    trucks.extend(new_vehicle_ids.iter().cloned());
    player_block = sii::replace_array_checked(&player_block, "trucks", &trucks)?;
    // Do NOT add the new truck to `my_vehicles`.  In ATS 1.62 a truck is owned
    // exactly once: `player.trucks` for the fleet plus `garage.vehicles` for
    // its parking spot.  Adding the same id to `my_vehicles` as well makes the
    // game abort with "referenced in 'trucks' ... is already owned by
    // something else" and the save will not load.
    let mut logs = sii::array_values(&player_block, "truck_profit_logs");
    logs.extend(new_profit_ids.iter().cloned());
    player_block = sii::replace_array_checked(&player_block, "truck_profit_logs", &logs)?;
    replace_ops.push((player.id.clone(), player_block));

    let mut garage_changes: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for (garage_id, slot, vehicle_id) in &slot_ops {
        garage_changes
            .entry(garage_id.clone())
            .or_default()
            .push((*slot, vehicle_id.clone()));
    }
    for (garage_id, changes) in garage_changes {
        let unit = &state.by_id[&garage_id];
        let mut block = sii::unit_block(&state.lines, unit);
        for (slot, vehicle_id) in changes {
            block = sii::set_array_item(&block, "vehicles", slot, &vehicle_id)?;
        }
        replace_ops.push((garage_id, block));
    }

    let root_close = state
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim() == "}")
        .map(|(index, _)| index)
        .max()
        .ok_or_else(|| "В сохранении нет закрывающей скобки".to_string())?;
    let mut operations: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for (unit_id, block) in replace_ops {
        let unit = &state.by_id[&unit_id];
        operations.push((unit.start, unit.end, sii::lines(&block)));
    }
    let mut insertion: Vec<String> = Vec::new();
    for block in new_units {
        for mut line in sii::lines(&block) {
            if !line.ends_with('\n') && !line.ends_with('\r') {
                line.push_str(newline);
            }
            insertion.push(line);
        }
    }
    operations.push((root_close, root_close.saturating_sub(1), insertion));

    let mut edited_lines = state.lines.clone();
    operations.sort_by(|left, right| right.0.cmp(&left.0));
    for (start, end, replacement) in operations {
        let finish = end.min(edited_lines.len().saturating_sub(1));
        if start <= finish {
            edited_lines.splice(start..=finish, replacement);
        } else if start <= edited_lines.len() {
            edited_lines.splice(start..start, replacement);
        }
    }
    let edited = edited_lines.concat();

    validate_purchase(
        text,
        &edited,
        &new_vehicle_ids,
        &new_accessory_ids,
        &new_profit_ids,
        &slot_ops.iter().map(|op| op.0.clone()).collect(),
        &accessory_counts,
    )?;

    Ok(PurchasePlan {
        text: edited,
        report,
        backup_required: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const OWNED_MODEL: &str = "freightliner.cascadia2019";
    const NEW_MODEL: &str = "volvo.vnl";
    const USED_MODEL: &str = "peterbilt.579";

    fn definition(
        path: &str,
        unit_type: &str,
        unit_id: &str,
        values: &[(&str, &str)],
    ) -> Definition {
        let mut map = HashMap::new();
        for (key, value) in values {
            map.insert((*key).to_string(), (*value).to_string());
        }
        Definition {
            path: path.to_string(),
            unit_type: unit_type.to_string(),
            unit_id: unit_id.to_string(),
            values: map,
        }
    }

    fn catalog(models: &[&str], engines: &[(&str, &str)]) -> TruckCatalog {
        let mut result = TruckCatalog {
            game: "ats".to_string(),
            root: PathBuf::from("."),
            defs: HashMap::new(),
            models: HashMap::new(),
            previews: HashMap::new(),
            paths: HashSet::new(),
            cache_version: 0,
        };
        for model in models {
            let data_path = format!("def/vehicle/truck/{}/data.sii", model);
            let base = definition(
                &data_path,
                "accessory_truck_data",
                &format!("vehicle.{}", model),
                &[],
            );
            result.paths.insert(data_path.clone());
            result.defs.insert(data_path.clone(), base);
            result.models.insert((*model).to_string(), data_path);
        }
        for (model, engine) in engines {
            let path = format!("def/vehicle/truck/{}/engine/{}.sii", model, engine);
            let def = definition(
                &path,
                "accessory_engine_data",
                &format!("{}.{}.engine", engine, model),
                &[("price", "1000"), ("unlock", "0")],
            );
            result.paths.insert(path.clone());
            result.defs.insert(path, def);
        }
        result
    }

    fn test_catalog() -> TruckCatalog {
        catalog(
            &[OWNED_MODEL, NEW_MODEL],
            &[
                (OWNED_MODEL, "dd13_370"),
                (OWNED_MODEL, "x15_605"),
                (NEW_MODEL, "d13_500"),
                (NEW_MODEL, "d13_780"),
            ],
        )
    }

    fn save(free_slot: bool) -> String {
        let data_a = format!("/def/vehicle/truck/{}/data.sii", OWNED_MODEL);
        let engine_a = format!("/def/vehicle/truck/{}/engine/dd13_370.sii", OWNED_MODEL);
        let data_b = format!("/def/vehicle/truck/{}/data.sii", NEW_MODEL);
        let engine_b = format!("/def/vehicle/truck/{}/engine/d13_500.sii", NEW_MODEL);
        let slot = if free_slot { "null" } else { "vehicle.other" };
        format!(
            "SiiNunit\n{{\n\
             player : .player {{\n\
             trucks: 1\n trucks[0]: vehicle.t1\n\
             truck_profit_logs: 1\n truck_profit_logs[0]: profit.p1\n\
             }}\n\
             vehicle : vehicle.t1 {{\n\
             accessories: 2\n accessories[0]: acc.data\n accessories[1]: acc.engine\n\
             odometer: 123456\n engine_wear: 0.5\n fuel_relative: 0.2\n\
             }}\n\
             vehicle_accessory : acc.data {{\n data_path: \"{}\"\n }}\n\
             vehicle_accessory : acc.engine {{\n data_path: \"{}\"\n }}\n\
             vehicle : vehicle.t2 {{\n\
             accessories: 2\n accessories[0]: acc.data_b\n accessories[1]: acc.engine_b\n\
             odometer: 654321\n wheels_wear[0]: 0.7\n fuel_relative: 0.1\n\
             }}\n\
             vehicle_accessory : acc.data_b {{\n data_path: \"{}\"\n }}\n\
             vehicle_accessory : acc.engine_b {{\n data_path: \"{}\"\n }}\n\
             profit_log : profit.p1 {{\n stats_data: 0\n }}\n\
             garage : garage.g1 {{\n status: 2\n vehicles: 2\n\
             vehicles[0]: vehicle.t1\n vehicles[1]: {}\n }}\n\
             }}\n",
            data_a, engine_a, data_b, engine_b, slot
        )
    }

    fn block_of(text: &str, id: &str) -> String {
        let lines = sii::lines(text);
        let units = sii::parse_units(text);
        let unit = units
            .iter()
            .find(|unit| unit.id == id)
            .unwrap_or_else(|| panic!("missing unit {id}"));
        sii::unit_block(&lines, unit)
    }

    fn with_best_engine(mut catalog: TruckCatalog, model: &str, engine: &str) -> TruckCatalog {
        let path = format!("def/vehicle/truck/{}/engine/{}.sii", model, engine);
        let def = definition(
            &path,
            "accessory_engine_data",
            &format!("{}.{}.engine", engine, model),
            &[("price", "50000"), ("unlock", "15")],
        );
        catalog.paths.insert(path.clone());
        catalog.defs.insert(path, def);
        catalog
    }

    #[test]
    fn purchase_uses_single_ownership() {
        // A truck must be owned exactly once.  Registering the same id in both
        // `player.trucks` and `my_vehicles` makes the game refuse to load.
        let source = save(true).replace(
            "trucks: 1\n trucks[0]: vehicle.t1\n",
            "trucks: 1\n trucks[0]: vehicle.t1\n my_vehicles: 1\n my_vehicles[0]: vehicle.t1\n",
        );
        let plan = prepare_purchase(&source, "ats", &test_catalog(), None).expect("plan");
        let added = &plan.report.added[0];
        assert!(
            !plan
                .text
                .contains(&format!("my_vehicles[1]: {}", added.vehicle_id)),
            "new truck must NOT be duplicated into my_vehicles"
        );
        assert!(plan
            .text
            .contains(&format!("trucks[1]: {}", added.vehicle_id)));
    }

    #[test]
    fn buy_all_skips_owned_and_clones_unowned_template() {
        let source = save(true);
        let plan = prepare_purchase(&source, "ats", &test_catalog(), None).expect("plan");
        assert_eq!(plan.report.added.len(), 1);
        assert_eq!(plan.report.added[0].model, NEW_MODEL);
        assert!(plan.report.added[0].upgrades >= 1);
        assert_eq!(
            plan.report.skipped.get(OWNED_MODEL).map(String::as_str),
            Some("уже куплена")
        );
        let added = &plan.report.added[0];
        assert!(plan
            .text
            .contains(&format!("trucks[1]: {}", added.vehicle_id)));
        assert!(plan.text.contains("truck_profit_logs[1]:"));
        assert!(plan
            .text
            .contains(&format!("vehicles[1]: {}", added.vehicle_id)));
        assert!(plan.text.contains("acc.data_b"));
        assert!(plan.text.contains("odometer: 123456\n"));
        assert!(plan.text.contains("odometer: 654321\n"));
        sii::validate_edit(&source, &plan.text).expect("valid save edit");
        assert!(plan.backup_required);
    }

    #[test]
    fn upgrades_pick_the_strongest_real_engine_and_clean_the_clone() {
        let catalog = with_best_engine(test_catalog(), NEW_MODEL, "d13_780");
        let plan = prepare_purchase(&save(true), "ats", &catalog, None).expect("plan");
        assert!(plan.text.contains(&format!(
            "data_path: \"/def/vehicle/truck/{}/engine/d13_780.sii\"",
            NEW_MODEL
        )));
        let vehicle_id = &plan.report.added[0].vehicle_id;
        let units = sii::parse_units(&plan.text);
        let unit = units
            .iter()
            .find(|unit| unit.id == *vehicle_id)
            .expect("new vehicle");
        let block = sii::unit_block(&sii::lines(&plan.text), unit);
        assert!(block.contains("odometer: 0\n"));
        assert!(block.contains("fuel_relative: &3f800000\n"));
        assert!(block.contains("wheels_wear[0]: 0\n"));
    }

    #[test]
    fn catalog_only_used_truck_is_bought_maxed_and_zeroed() {
        let source = save(true).replace(
            "vehicles: 2\nvehicles[0]: vehicle.t1\n vehicles[1]: null",
            "vehicles: 3\nvehicles[0]: vehicle.t1\n vehicles[1]: null\n vehicles[2]: null",
        );
        let base = catalog(
            &[OWNED_MODEL, NEW_MODEL, USED_MODEL],
            &[
                (OWNED_MODEL, "dd13_370"),
                (OWNED_MODEL, "x15_605"),
                (NEW_MODEL, "d13_500"),
                (NEW_MODEL, "d13_780"),
                (USED_MODEL, "used_350"),
            ],
        );
        let catalog = with_best_engine(base, USED_MODEL, "used_780");
        assert!(
            source.contains("vehicles[2]: null"),
            "second free slot missing"
        );

        let options = inventory(&source, &catalog);
        let used_option = options
            .iter()
            .find(|option| option.model == USED_MODEL)
            .expect("catalog option");
        assert!(!used_option.owned);
        assert!(used_option.can_buy());

        let plan = prepare_purchase(&source, "ats", &catalog, None).expect("buy-all plan");
        let used = plan
            .report
            .added
            .iter()
            .find(|item| item.model == USED_MODEL)
            .expect("used truck added");
        assert!(used.upgrades >= 1);
        assert_eq!(
            plan.report.skipped.get(OWNED_MODEL).map(String::as_str),
            Some("уже куплена")
        );

        let plan_lines = sii::lines(&plan.text);
        let plan_units = sii::parse_units(&plan.text);
        let by_id: HashMap<&str, &UnitSpan> = plan_units
            .iter()
            .map(|unit| (unit.id.as_str(), unit))
            .collect();
        let vehicle = by_id
            .get(used.vehicle_id.as_str())
            .expect("new used vehicle unit");
        let vehicle_block = sii::unit_block(&plan_lines, vehicle);
        // Only fields present in the donor may be zeroed; adding attributes
        // the vehicle type does not declare makes the game abort the load.
        for field in ["odometer: 0", "engine_wear: 0", "fuel_relative: &3f800000"] {
            assert!(
                vehicle_block.contains(&format!("{}\n", field)),
                "missing zeroed field {field}"
            );
        }
        let best_path = format!("/def/vehicle/truck/{}/engine/used_780.sii", USED_MODEL);
        let max_engine = sii::array_values(&vehicle_block, "accessories")
            .iter()
            .any(|id| {
                by_id
                    .get(id.trim())
                    .map(|unit| {
                        data_path(&sii::unit_block(&plan_lines, unit)).as_deref()
                            == Some(best_path.as_str())
                    })
                    .unwrap_or(false)
            });
        assert!(
            max_engine,
            "used truck must use the strongest catalog engine"
        );
        assert_eq!(
            block_of(&source, "vehicle.t2"),
            block_of(&plan.text, "vehicle.t2"),
            "unowned/dealer vehicle must stay untouched"
        );
        sii::validate_edit(&source, &plan.text).expect("valid used-truck edit");

        let wanted: BTreeSet<String> = [USED_MODEL.to_string()].into_iter().collect();
        let single =
            prepare_purchase(&source, "ats", &catalog, Some(&wanted)).expect("single plan");
        assert_eq!(single.report.added.len(), 1);
        assert_eq!(single.report.added[0].model, USED_MODEL);
        assert!(single.text.contains(&best_path));

        let limited = prepare_purchase(&save(true), "ats", &catalog, None).expect("limited plan");
        assert_eq!(
            limited.report.skipped.get(OWNED_MODEL).map(String::as_str),
            Some("уже куплена")
        );
        assert!(limited
            .report
            .skipped
            .values()
            .any(|reason| reason == "нет свободного места в гаражах"));
    }

    #[test]
    fn guards_for_slots_references_and_duplicate_ids() {
        assert_eq!(
            prepare_purchase(&save(false), "ats", &test_catalog(), None).unwrap_err(),
            "Нет свободных мест в купленных гаражах"
        );
        let broken = save(true).replace(
            "accessories[1]: acc.engine_b",
            "accessories[1]: acc.missing",
        );
        // A broken dealer/unowned vehicle is only a bad template source; it
        // must not be edited and must not block the catalog fallback.
        let plan = prepare_purchase(&broken, "ats", &test_catalog(), None).expect("plan");
        assert!(plan.text.contains("accessories[1]: acc.missing"));
        assert!(plan.report.added.iter().any(|item| item.model == NEW_MODEL));
        let duplicated =
            save(true).replace("profit_log : profit.p1", "vehicle_accessory : acc.data");
        assert_eq!(
            prepare_purchase(&duplicated, "ats", &test_catalog(), None).unwrap_err(),
            "В сохранении есть повторяющиеся ID — правка отменена"
        );
    }

    #[test]
    fn free_slots_follow_capacity_and_occupancy() {
        // A tiny (status 6) garage that already holds a truck has no free slot.
        let full_tiny =
            save(true).replace("status: 2\n vehicles: 2\n", "status: 6\n vehicles: 1\n");
        assert_eq!(
            prepare_purchase(&full_tiny, "ats", &test_catalog(), None).unwrap_err(),
            "Нет свободных мест в купленных гаражах"
        );
        // Closed garages are never treated as purchasable storage.
        let closed = save(true).replace("status: 2", "status: 0");
        assert_eq!(
            prepare_purchase(&closed, "ats", &test_catalog(), None).unwrap_err(),
            "Нет свободных мест в купленных гаражах"
        );
        // The legacy placeholder status stays open while vehicles are listed,
        // and the remaining slot stays free for a new truck.
        let legacy = save(true).replace("status: 2", "status: 1");
        let plan = prepare_purchase(&legacy, "ats", &test_catalog(), None).expect("plan");
        assert_eq!(plan.report.free_slots, 1);
    }

    #[test]
    fn single_model_guards_and_messages() {
        let source = save(true);
        let catalog = test_catalog();
        let wanted = |model: &str| {
            let mut set = BTreeSet::new();
            set.insert(model.to_string());
            set
        };
        assert!(
            prepare_purchase(&source, "ats", &catalog, Some(&wanted(OWNED_MODEL)))
                .unwrap_err()
                .contains("уже куплена")
        );
        assert!(
            prepare_purchase(&source, "ats", &catalog, Some(&wanted("unknown.truck")))
                .unwrap_err()
                .contains("нет в каталоге")
        );
        let plan =
            prepare_purchase(&source, "ats", &catalog, Some(&wanted(NEW_MODEL))).expect("plan");
        assert_eq!(plan.report.added.len(), 1);
        assert_eq!(plan.report.added[0].model, NEW_MODEL);
    }

    #[test]
    fn crlf_save_stays_crlf_and_passes_validation() {
        let source = save(true).replace('\n', "\r\n");
        let plan = prepare_purchase(&source, "ats", &test_catalog(), None).expect("CRLF plan");
        sii::validate_edit(&source, &plan.text).expect("valid CRLF edit");
        assert!(plan.text.contains("trucks: 2\r\n"));
        assert!(plan.text.contains("vehicles[1]: "));
        // The Python profit-log template intentionally uses LF inside the
        // block and only appends the detected newline after its closing brace.
        assert!(plan.text.contains("history_age: nil\n"));
        assert!(!plan.text.contains("history_age: nil\r\n"));
    }

    #[test]
    fn preview_template_supplies_a_missing_vehicle_and_extras() {
        let model = "preview.truck";
        let mut catalog = catalog(&[model], &[(model, "best")]);
        if let Some(def) = catalog
            .defs
            .get_mut(&format!("def/vehicle/truck/{}/engine/best.sii", model))
        {
            def.values.insert("price".into(), "50000".into());
        }
        let base = format!("def/vehicle/truck/{}/data.sii", model);
        let engine = format!("def/vehicle/truck/{}/engine/best.sii", model);
        catalog.previews.insert(
            model.to_string(),
            format!(
                "vehicle : start.truck\n{{\n\
                 accessories[]: p.data\n\
                 accessories[]: p.engine\n\
                 }}\n\
                 vehicle_accessory : p.data\n{{\n\
                 data_path: \"/{}\"\n\
                 }}\n\
                 vehicle_accessory : p.engine\n{{\n\
                 data_path: \"/{}\"\n\
                 slot_name: engine\n\
                 slot_hookup: engine/hookup\n\
                 paint_color: (1, 0, 0)\n\
                 }}\n",
                base, engine
            ),
        );
        let source = "SiiNunit\n{\n\
            player : .player {\n trucks: 0\n truck_profit_logs: 0\n}\n\
            garage : garage.x {\n status: 6\n vehicles: 1\n vehicles[0]: null\n}\n\
            }\n";
        let wanted: BTreeSet<String> = [model.to_string()].into_iter().collect();
        let plan = prepare_purchase(source, "ats", &catalog, Some(&wanted)).expect("preview plan");
        assert_eq!(plan.report.added.len(), 1);
        assert!(plan.text.contains("slot_hookup: engine/hookup"));
        assert!(plan.text.contains("paint_color: (1, 0, 0)"));
        assert!(plan
            .text
            .contains(&format!("vehicles[0]: {}", plan.report.added[0].vehicle_id)));
        sii::validate_edit(source, &plan.text).expect("valid preview edit");
    }

    #[test]
    fn summary_keeps_python_report_format() {
        let mut report = PurchaseReport {
            game: "ats".to_string(),
            added: Vec::new(),
            skipped: BTreeMap::new(),
            upgrades: 2,
            free_slots: 1,
            catalog_models: 2,
        };
        report
            .skipped
            .insert("zeta".to_string(), "уже куплена".to_string());
        report.skipped.insert(
            "alpha".to_string(),
            "нет шаблона в игре или сохранении".to_string(),
        );
        assert_eq!(
            report.summary(),
            concat!(
                "Игра: ATS\nМоделей в каталоге: 2\nДобавлено грузовиков: 0\n",
                "Улучшено/добавлено аксессуаров: 2\n\nПропущено:\n",
                "  • alpha: нет шаблона в игре или сохранении\n",
                "  • zeta: уже куплена"
            )
        );
    }

    #[test]
    fn inventory_uses_only_scoped_ownership() {
        let options = inventory(&save(true), &test_catalog());
        let by_model: HashMap<&str, &TruckOption> = options
            .iter()
            .map(|option| (option.model.as_str(), option))
            .collect();
        assert!(by_model[OWNED_MODEL].owned);
        assert!(!by_model[OWNED_MODEL].can_buy());
        assert!(!by_model[NEW_MODEL].owned);
        assert!(by_model[NEW_MODEL].can_buy());
        assert_eq!(by_model[OWNED_MODEL].name, "Freightliner Cascadia2019");
    }

    #[test]
    fn empty_or_unparseable_save_still_lists_every_catalog_model() {
        let catalog = test_catalog();
        // A missing save, an empty save and a structurally broken save must
        // never turn a healthy catalog into "Моделей в каталоге: 0".
        let broken = save(true).replace("profit_log : profit.p1", "vehicle_accessory : acc.data");
        for text in ["", "   ", "not a SII save", broken.as_str()] {
            let options = inventory(text, &catalog);
            assert_eq!(options.len(), catalog.models.len(), "input: {text:?}");
            for option in options {
                assert!(!option.owned, "input: {text:?}");
                assert!(option.can_buy(), "input: {text:?}");
            }
        }
    }

    /// Catalog with one strong and one weak part in every mechanical slot,
    /// including wheel parts whose `suitable_for` depends on a matching rim.
    fn rich_used_catalog() -> TruckCatalog {
        let model = USED_MODEL;
        let mut result = catalog(&[model], &[]);
        let mut add = |path: &str, unit_type: &str, id: &str, values: &[(&str, &str)]| {
            let def = definition(path, unit_type, id, values);
            result.paths.insert(path.to_string());
            result.defs.insert(path.to_string(), def);
        };
        let base = format!("def/vehicle/truck/{model}/");
        add(
            &format!("{base}engine/weak.sii"),
            "accessory_engine_data",
            "engine.weak",
            &[("price", "1000"), ("torque", "400")],
        );
        add(
            &format!("{base}engine/strong.sii"),
            "accessory_engine_data",
            "engine.strong",
            &[("price", "5000"), ("torque", "2000")],
        );
        for slot in [
            "cabin",
            "chassis",
            "transmission",
            "interior",
            "head_light",
            "paint_job",
        ] {
            let unit_type = if slot == "paint_job" {
                "accessory_paint_job_data"
            } else {
                match slot {
                    "cabin" => "accessory_cabin_data",
                    "chassis" => "accessory_chassis_data",
                    "transmission" => "accessory_transmission_data",
                    "interior" => "accessory_interior_data",
                    _ => "accessory_head_lights_data",
                }
            };
            add(
                &format!("{base}{slot}/weak.sii"),
                unit_type,
                &format!("{slot}.weak"),
                &[("price", "100")],
            );
            add(
                &format!("{base}{slot}/strong.sii"),
                unit_type,
                &format!("{slot}.strong"),
                &[("price", "900")],
            );
        }
        for (dir, rim_id, tire_id, suit) in [
            ("f_disc", "disc.f.weak", "tire.f.weak", "disc.f.weak"),
            ("r_disc", "disc.r.weak", "tire.r.weak", "disc.r.weak"),
        ] {
            add(
                &format!("def/vehicle/{dir}/weak.sii"),
                "accessory_rim_data",
                rim_id,
                &[("price", "100")],
            );
            add(
                &format!("def/vehicle/{dir}/strong.sii"),
                "accessory_rim_data",
                &format!("{rim_id}.strong"),
                &[("price", "900")],
            );
            let tire_dir = if dir.starts_with('f') {
                "f_tire"
            } else {
                "r_tire"
            };
            add(
                &format!("def/vehicle/{tire_dir}/weak.sii"),
                "accessory_wheel_data",
                tire_id,
                &[("price", "100"), ("suitable_for[0]", suit)],
            );
            add(
                &format!("def/vehicle/{tire_dir}/strong.sii"),
                "accessory_wheel_data",
                &format!("{tire_id}.strong"),
                &[
                    ("price", "900"),
                    ("suitable_for[0]", &format!("{rim_id}.strong")),
                ],
            );
        }
        for dir in ["f_hub", "r_hub", "f_nuts", "r_nuts"] {
            add(
                &format!("def/vehicle/{dir}/part.sii"),
                "accessory_wheel_data",
                &format!("{dir}.part"),
                &[("price", "100")],
            );
        }
        // A front hub cover absent from the template is a real physical slot.
        // The Python reference misses it because its generated group holds an
        // integer offset while definitions carry strings; Rust must fill it.
        add(
            "def/vehicle/f_cover/strong.sii",
            "accessory_rim_data",
            "fcover.strong",
            &[("price", "900")],
        );
        result
    }

    fn fitted_paths(text: &str, vehicle_id: &str) -> BTreeSet<String> {
        let lines = sii::lines(text);
        let units = sii::parse_units(text);
        let by_id: HashMap<&str, &UnitSpan> =
            units.iter().map(|unit| (unit.id.as_str(), unit)).collect();
        let vehicle = by_id
            .get(vehicle_id)
            .unwrap_or_else(|| panic!("missing vehicle {vehicle_id}"));
        let block = sii::unit_block(&lines, vehicle);
        sii::array_values(&block, "accessories")
            .iter()
            .filter_map(|reference| {
                let accessory = by_id.get(reference.trim())?;
                data_path(&sii::unit_block(&lines, accessory))
            })
            .map(|path| path.trim_start_matches('/').to_string())
            .collect()
    }

    #[test]
    fn catalog_only_used_truck_selects_maximum_compatible_parts_and_zeroes_wear() {
        let catalog = rich_used_catalog();
        let model = USED_MODEL;
        let wanted: BTreeSet<String> = [model.to_string()].into_iter().collect();
        let plan = prepare_purchase(&save(true), "ats", &catalog, Some(&wanted)).expect("plan");
        assert_eq!(plan.report.added.len(), 1);
        let added = &plan.report.added[0];
        let fitted = fitted_paths(&plan.text, &added.vehicle_id);
        for expected in [
            format!("def/vehicle/truck/{model}/engine/strong.sii"),
            format!("def/vehicle/truck/{model}/cabin/strong.sii"),
            format!("def/vehicle/truck/{model}/chassis/weak.sii"),
            format!("def/vehicle/truck/{model}/transmission/strong.sii"),
            format!("def/vehicle/truck/{model}/interior/strong.sii"),
            format!("def/vehicle/truck/{model}/head_light/strong.sii"),
            format!("def/vehicle/truck/{model}/paint_job/strong.sii"),
            "def/vehicle/f_disc/strong.sii".to_string(),
            "def/vehicle/f_tire/strong.sii".to_string(),
            "def/vehicle/r_disc/strong.sii".to_string(),
            "def/vehicle/r_tire/strong.sii".to_string(),
            "def/vehicle/f_hub/part.sii".to_string(),
            "def/vehicle/r_hub/part.sii".to_string(),
            "def/vehicle/f_nuts/part.sii".to_string(),
            "def/vehicle/r_nuts/part.sii".to_string(),
            "def/vehicle/f_cover/strong.sii".to_string(),
        ] {
            assert!(
                fitted.contains(&expected),
                "missing strongest part {expected}"
            );
        }
        for path in &fitted {
            assert!(
                catalog.defs.contains_key(path),
                "invented accessory path {path}"
            );
        }
        let vehicle_block = block_of(&plan.text, &added.vehicle_id);
        for field in ["odometer: 0", "engine_wear: 0", "fuel_relative: &3f800000"] {
            assert!(
                vehicle_block.contains(&format!("{field}\n")),
                "missing zeroed field {field}"
            );
        }
        sii::validate_edit(&save(true), &plan.text).expect("valid plan");
    }

    #[test]
    fn cloned_vehicle_never_invents_attributes_the_donor_lacks() {
        // The game aborts a save load with "has no attribute named ..." when a
        // vehicle unit declares a field its type does not support.  Python's
        // _clean_vehicle_block only zeroes fields that already exist; Rust
        // must do the same even for catalog-only / used-truck donors.
        let source = save(true);
        let donor = block_of(&source, "vehicle.t1");
        let plan = prepare_purchase(&source, "ats", &test_catalog(), None).expect("plan");
        let added = &plan.report.added[0];
        let cloned = block_of(&plan.text, &added.vehicle_id);
        const NEVER_INVENTED: &[&str] = &[
            "body_wear",
            "paint_wear",
            "body_wear_unfixable",
            "paint_wear_unfixable",
            "integrity_odometer",
            "trip_distance_km",
        ];
        for field in NEVER_INVENTED {
            let in_donor = donor
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{field}:")));
            let in_clone = cloned
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{field}:")));
            assert!(
                !in_clone || in_donor,
                "cloned vehicle invented attribute {field} absent from donor"
            );
        }
    }

    #[test]
    fn owned_dealer_and_occupied_slots_are_never_rewritten() {
        let source = save(true)
            .replace(
                "vehicles: 2\nvehicles[0]: vehicle.t1\n vehicles[1]: null",
                "vehicles: 3\nvehicles[0]: vehicle.t1\n vehicles[1]: vehicle.other\n vehicles[2]: null",
            )
            .replace(
                "garage : garage.g1",
                concat!(
                    "vehicle : vehicle.offer {\n accessories: 2\n",
                    " accessories[0]: acc.data_b\n accessories[1]: acc.engine_b\n",
                    " odometer: 999\n}\n",
                    "dealer : dealer.d1 {\n offers: 1\n offers[0]: vehicle.offer\n}\n",
                    "garage : garage.g1",
                ),
            );
        let plan = prepare_purchase(&source, "ats", &test_catalog(), None).expect("plan");
        assert_eq!(plan.report.added.len(), 1);
        assert_eq!(plan.report.added[0].model, NEW_MODEL);
        for id in [
            "vehicle.t1",
            "vehicle.t2",
            "vehicle.offer",
            "acc.data",
            "acc.engine",
            "acc.data_b",
            "acc.engine_b",
            "dealer.d1",
            "profit.p1",
        ] {
            assert_eq!(
                block_of(&source, id),
                block_of(&plan.text, id),
                "existing unit {id} was modified"
            );
        }
        let garage = block_of(&plan.text, "garage.g1");
        assert!(garage.contains("vehicles: 3\n"));
        assert!(garage.contains("vehicles[1]: vehicle.other\n"));
        assert!(garage.contains(&format!(
            "vehicles[2]: {}\n",
            plan.report.added[0].vehicle_id
        )));
        let player = block_of(&plan.text, ".player");
        assert!(player.contains("trucks[0]: vehicle.t1\n"));
        assert!(player.contains(&format!("trucks[1]: {}\n", plan.report.added[0].vehicle_id)));
        sii::validate_edit(&source, &plan.text).expect("valid edit");
    }
}
