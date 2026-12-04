//! Game definition catalog for truck configuration selection.
//!
//! Ported from the catalog half of `src/truck_shop.py`.  Every part offered by
//! [`choose_best_accessories`] comes from a definition actually shipped in an
//! installed game's `.scs` archives.  Compatibility is checked against the
//! game's own `suitable_for` / `conflict_with` arrays; `defaults`, `fallback`
//! and `overrides` are deliberately treated as soft metadata.  Missing
//! required fields reject a candidate rather than inventing values.

use crate::scs_archive::ArchiveReader;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const CATALOG_CACHE_VERSION: u32 = 2;

/// Models that must never be bought: Volvo VNR Electric has an incompatible
/// drivetrain definition set and its accessories conflict with other trucks.
fn is_excluded_model(model: &str) -> bool {
    model == "volvo.vnr_e"
}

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

const POWER_SLOTS: &[&str] = &[
    "engine",
    "cabin",
    "chassis",
    "transmission",
    "interior",
    "head_light",
    "paint_job",
];

const SPEC_KEYS: &[&str] = &[
    "torque",
    "power",
    "hp",
    "horsepower",
    "max_torque",
    "max_power",
];

/// One game definition file.  Array fields are stored in `values` with their
/// indexed keys (for example `suitable_for[0]`) so that the public shape stays
/// identical to the Python dataclass's four useful fields.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Definition {
    pub path: String,
    pub unit_type: String,
    pub unit_id: String,
    pub values: HashMap<String, String>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct TruckCatalog {
    pub game: String,
    pub root: PathBuf,
    pub defs: HashMap<String, Definition>,
    pub models: HashMap<String, String>,
    pub previews: HashMap<String, String>,
    pub paths: HashSet<String>,
    #[serde(default)]
    pub cache_version: u32,
}

impl TruckCatalog {
    /// Definitions belonging to one truck model (including its `data.sii`).
    pub fn defs_for_model(&self, model: &str) -> Vec<&Definition> {
        let prefix = format!("def/vehicle/truck/{}/", model);
        let mut result: Vec<&Definition> = self
            .defs
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .map(|(_, definition)| definition)
            .collect();
        result.sort_by(|a, b| a.path.cmp(&b.path));
        result
    }

    /// Definitions directly inside one directory, optionally of one unit type.
    pub fn defs_in_dir(&self, dir: &str, unit_type: &str) -> Vec<&Definition> {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        let mut result: Vec<&Definition> = self
            .defs
            .iter()
            .filter(|(path, definition)| {
                path.starts_with(&prefix)
                    && !path[prefix.len()..].contains('/')
                    && (unit_type.is_empty() || definition.unit_type == unit_type)
            })
            .map(|(_, definition)| definition)
            .collect();
        result.sort_by(|a, b| a.path.cmp(&b.path));
        result
    }

    /// Compute a cache signature from the game root and .scs file mtimes.
    fn catalog_cache_signature(root: &Path, extra_roots: &[PathBuf]) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        root.hash(&mut hasher);
        for path in collect_archives(root)
            .unwrap_or_default()
            .into_iter()
            .chain(extra_roots.iter().flat_map(|dir| collect_mod_archives(dir)))
        {
            path.hash(&mut hasher);
            if let Ok(meta) = fs::metadata(&path) {
                if let Ok(modified) = meta.modified() {
                    modified.hash(&mut hasher);
                }
                meta.len().hash(&mut hasher);
            }
        }
        format!("{:x}", hasher.finish())
    }

    /// Load a cached catalog from disk if the signature matches.
    fn load_cached_catalog(game: &str, root: &Path, sig: &str) -> Option<Self> {
        let cache_dir = root.join(".truck_catalog_cache");
        let cache_file = cache_dir.join(format!("{}.json", sig));
        let data = fs::read_to_string(&cache_file).ok()?;
        let catalog: Self = serde_json::from_str(&data).ok()?;
        if catalog.game == game
            && catalog.root == root
            && catalog.cache_version == CATALOG_CACHE_VERSION
        {
            let mut catalog = catalog;
            catalog.models.retain(|model, _| !is_excluded_model(model));
            Some(catalog)
        } else {
            None
        }
    }

    /// Save a catalog to disk cache.
    fn save_cached_catalog(catalog: &Self, sig: &str) -> Result<(), String> {
        let cache_dir = catalog.root.join(".truck_catalog_cache");
        fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
        let cache_file = cache_dir.join(format!("{}.json", sig));
        let data = serde_json::to_string(catalog).map_err(|e| e.to_string())?;
        fs::write(&cache_file, data).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Scan the archives of an installed game and build the definition catalog.
    pub fn from_install(game: &str, exe: &Path) -> Result<Self, String> {
        Self::from_install_with_mods(game, exe, &[])
    }

    /// Same as [`Self::from_install`], but also indexes installed mod archives
    /// so mod trucks can be bought in ATS/ETS2.
    pub fn from_install_with_mods(
        game: &str,
        exe: &Path,
        mod_roots: &[PathBuf],
    ) -> Result<Self, String> {
        if !exe.is_file() {
            return Err(format!("Game executable not found: {}", exe.display()));
        }
        let parent = exe
            .parent()
            .ok_or_else(|| format!("Cannot determine game folder from {}", exe.display()))?;
        let root = if parent.file_name().and_then(|name| name.to_str()) == Some("win_x64") {
            parent
                .parent()
                .and_then(|path| path.parent())
                .ok_or_else(|| format!("Cannot determine game root from {}", exe.display()))?
                .to_path_buf()
        } else {
            parent.to_path_buf()
        };
        if !root.is_dir() {
            return Err(format!("Game folder not found: {}", root.display()));
        }

        // Disk cache: avoid rescanning all .scs archives on every load.
        let cache_sig = Self::catalog_cache_signature(&root, mod_roots);
        if let Some(cached) = Self::load_cached_catalog(game, &root, &cache_sig) {
            return Ok(cached);
        }

        let mut archives = collect_archives(&root)?;
        for mod_root in mod_roots {
            archives.extend(collect_mod_archives(mod_root));
        }
        archives.sort();
        archives.dedup();

        let mut catalog = TruckCatalog {
            game: game.to_string(),
            root,
            defs: HashMap::new(),
            models: HashMap::new(),
            previews: HashMap::new(),
            paths: HashSet::new(),
            cache_version: 0,
        };

        let mut archive_of: HashMap<String, PathBuf> = HashMap::new();
        let mut model_paths: HashMap<String, String> = HashMap::new();
        let mut preview_paths: HashMap<String, String> = HashMap::new();
        // Keep one decompressed index per archive.  Reopening an archive for
        // the definition pass inflated the same multi-megabyte index twice.
        let mut readers: BTreeMap<PathBuf, ArchiveReader> = BTreeMap::new();

        for archive_path in &archives {
            let Ok(mut reader) = ArchiveReader::open(archive_path) else {
                continue;
            };
            let stem = archive_path
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let entries = match reader.paths(stem) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            for entry in entries {
                let normal = entry.trim_start_matches('/').to_string();
                if let Some(model) = capture_model(&normal) {
                    model_paths.entry(model).or_insert_with(|| normal.clone());
                }
                if let Some(basename) = capture_preview(&normal) {
                    preview_paths
                        .entry(basename)
                        .or_insert_with(|| normal.clone());
                }
                archive_of
                    .entry(normal.clone())
                    .or_insert_with(|| archive_path.clone());
                catalog.paths.insert(normal);
            }
            readers.insert(archive_path.clone(), reader);
        }

        let mut needed: HashSet<String> = model_paths.values().cloned().collect();
        needed.extend(preview_paths.values().cloned());
        // One pass over the path index instead of a full scan per model and
        // per wheel directory.
        let mut prefixes: Vec<String> = model_paths
            .values()
            .filter_map(|data_path| {
                data_path
                    .rsplit_once('/')
                    .map(|(directory, _)| format!("{}/", directory))
            })
            .collect();
        prefixes.extend(
            WHEEL_DIRS
                .iter()
                .map(|directory| format!("def/vehicle/{}/", directory)),
        );
        prefixes.sort();
        prefixes.dedup();
        for path in &catalog.paths {
            if prefixes.iter().any(|prefix| path.starts_with(prefix)) {
                needed.insert(path.clone());
            }
        }

        // Group paths by archive so each index is decompressed only once.
        // The previous per-entry `read_entry` call reopened and inflated the
        // index for every definition, which made a real catalog take minutes.
        let mut grouped: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        for path in needed {
            if let Some(archive_path) = archive_of.get(&path) {
                grouped.entry(archive_path.clone()).or_default().push(path);
            }
        }
        let mut preview_texts: HashMap<String, String> = HashMap::new();
        for (archive_path, mut paths) in grouped {
            paths.sort();
            let Some(mut reader) = readers.get_mut(&archive_path) else {
                continue;
            };
            for path in paths {
                let raw = match reader.read(&path) {
                    Ok(raw) => raw,
                    Err(_) => continue,
                };
                let text = match decode_definition(&raw) {
                    Some(text) => text,
                    None => continue,
                };
                let text = expand_includes(&text, &path, &mut reader, &catalog.paths, 0);
                if let Some(definition) = parse_definition(&text, &path) {
                    catalog.defs.insert(path.clone(), definition);
                }
                if let Some(basename) = capture_preview(&path) {
                    preview_texts.insert(basename, text);
                }
            }
        }

        model_paths.retain(|model, _| !is_excluded_model(model));
        catalog.models = model_paths;
        for (basename, text) in preview_texts {
            if let Some(model) = preview_model_key(&basename, &catalog.models) {
                catalog.previews.entry(model).or_insert(text);
            }
        }
        catalog.cache_version = CATALOG_CACHE_VERSION;
        let _ = Self::save_cached_catalog(&catalog, &cache_sig);
        Ok(catalog)
    }
}

fn collect_archives(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut archives = Vec::new();
    for directory in [root.to_path_buf(), root.join("dlc")] {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) == Some("scs") && path.is_file() {
                archives.push(path);
            }
        }
    }
    Ok(archives)
}

/// Collect `.scs` archives from an installed mod folder or Workshop item.
/// Workshop items keep the archive one or two levels below the item root.
fn collect_mod_archives(root: &Path) -> Vec<PathBuf> {
    fn visit(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
        if depth > 3 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, depth + 1, out);
            } else if path.extension().and_then(|value| value.to_str()) == Some("scs") {
                out.push(path);
            }
        }
    }
    let mut archives = Vec::new();
    visit(root, 0, &mut archives);
    archives
}

// These two patterns run for every one of the game's 400k+ archive paths.
// Compiling them inside the loop was the dominant catalog-load cost.
static MODEL_RE: OnceLock<Regex> = OnceLock::new();
static PREVIEW_RE: OnceLock<Regex> = OnceLock::new();

fn model_re() -> &'static Regex {
    MODEL_RE
        .get_or_init(|| Regex::new(r"^def/vehicle/truck/([^/]+)/data\.sii$").expect("model regex"))
}

fn preview_re() -> &'static Regex {
    PREVIEW_RE.get_or_init(|| {
        Regex::new(r"^def/initial_save/preview/([^/]+)\.sui$").expect("preview regex")
    })
}

fn capture_model(path: &str) -> Option<String> {
    model_re()
        .captures(path)
        .and_then(|captures| captures.get(1))
        .map(|m| m.as_str().to_string())
}

fn capture_preview(path: &str) -> Option<String> {
    preview_re()
        .captures(path)
        .and_then(|captures| captures.get(1))
        .map(|m| m.as_str().to_string())
}

fn preview_model_key(basename: &str, models: &HashMap<String, String>) -> Option<String> {
    let mut candidate = basename.replace('_', ".");
    while !models.contains_key(&candidate) && candidate.contains('.') {
        let (head, tail) = candidate.rsplit_once('.')?;
        if tail.len() > 2 || tail.is_empty() || !tail.chars().all(|c| c.is_alphabetic()) {
            break;
        }
        candidate = head.to_string();
    }
    if models.contains_key(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

static UNIT_HEADER_RE: OnceLock<Regex> = OnceLock::new();

fn unit_header_re() -> &'static Regex {
    UNIT_HEADER_RE
        .get_or_init(|| Regex::new(r"^[\w.]+\s*:\s*[\w.]+\s*\{").expect("unit header regex"))
}

fn decode_definition(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let head_len = raw.len().min(4096);
    let head = String::from_utf8_lossy(&raw[..head_len]);
    let trimmed = head.trim_start();
    if trimmed.starts_with("SiiNunit") || trimmed.starts_with("siiNunit") {
        return Some(String::from_utf8_lossy(raw).into_owned());
    }
    // Preview files are plain SII with a unit header but no SiiNunit wrapper.
    if let Ok(text) = std::str::from_utf8(raw) {
        let plain = text.trim_start_matches('\u{feff}').trim_start();
        if unit_header_re().is_match(plain) {
            return Some(text.to_string());
        }
    }
    // The game ships some definitions as binary SII.  Decode them with the
    // same parser used for saves; anything still undecodable is skipped rather
    // than fabricated, which is the fail-closed behaviour.
    if let Ok((text, _kind)) = crate::sii_binary::decode_sii(raw) {
        return Some(text);
    }
    None
}

fn normalize_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().map(|value| *value != "..").unwrap_or(false) {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            value => parts.push(value),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{}", joined)
    } else {
        joined
    }
}

static INCLUDE_RE: OnceLock<Regex> = OnceLock::new();

fn include_re() -> &'static Regex {
    INCLUDE_RE.get_or_init(|| Regex::new(r#"@include\s+"([^"]+)""#).expect("include regex"))
}

fn expand_includes(
    text: &str,
    path: &str,
    archive: &mut ArchiveReader,
    paths: &HashSet<String>,
    depth: usize,
) -> String {
    if depth > 4 || !text.contains("@include") {
        return text.to_string();
    }
    let directory = path.rsplit_once('/').map(|(head, _)| head).unwrap_or("");
    include_re()
        .replace_all(text, |captures: &regex::Captures| {
            let name = captures
                .get(1)
                .map(|m| m.as_str())
                .unwrap_or("")
                .trim_start_matches('/');
            let mut candidates = Vec::new();
            if !name.starts_with("def/") {
                candidates.push(normalize_posix(&format!("{}/{}", directory, name)));
            }
            candidates.push(name.to_string());
            for candidate in candidates {
                if !paths.contains(&candidate) {
                    continue;
                }
                let raw = match archive.read(&candidate) {
                    Ok(raw) => raw,
                    Err(_) => continue,
                };
                let child = match decode_definition(&raw) {
                    Some(child) => child,
                    None => continue,
                };
                return expand_includes(&child, &candidate, archive, paths, depth + 1);
            }
            String::new()
        })
        .into_owned()
}

static DEF_HEADER_RE: OnceLock<Regex> = OnceLock::new();
static DEF_ARRAY_RE: OnceLock<Regex> = OnceLock::new();
static DEF_INDEXED_RE: OnceLock<Regex> = OnceLock::new();
static DEF_SCALAR_RE: OnceLock<Regex> = OnceLock::new();

fn def_header_re() -> &'static Regex {
    DEF_HEADER_RE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*([A-Za-z_][\w.]*)[ \t]*:[ \t]*([\w.]+)[ \t]*\{?[ \t]*$")
            .expect("definition header regex")
    })
}

fn def_array_re() -> &'static Regex {
    DEF_ARRAY_RE.get_or_init(|| {
        Regex::new(r#"(?m)^[ \t]*([A-Za-z_]\w*)[ \t]*\[[ \t]*\][ \t]*:[ \t]*(?:"([^"]*)"|(\S+))"#)
            .expect("array regex")
    })
}

fn def_indexed_re() -> &'static Regex {
    DEF_INDEXED_RE.get_or_init(|| {
        Regex::new(
            r#"(?m)^[ \t]*([A-Za-z_]\w*)[ \t]*\[[ \t]*(\d+)[ \t]*\][ \t]*:[ \t]*(?:"([^"]*)"|(\S+))"#,
        )
        .expect("indexed array regex")
    })
}

fn def_scalar_re() -> &'static Regex {
    DEF_SCALAR_RE.get_or_init(|| {
        Regex::new(r#"(?m)^[ \t]*([A-Za-z_]\w*)[ \t]*:[ \t]*(?:"([^"]*)"|(\S+))"#)
            .expect("scalar regex")
    })
}

fn parse_definition(text: &str, path: &str) -> Option<Definition> {
    let header = def_header_re().captures(text)?;
    let unit_type = header.get(1)?.as_str().to_string();
    let unit_id = header.get(2)?.as_str().to_string();

    let mut values: HashMap<String, String> = HashMap::new();
    let mut array_counters: HashMap<String, usize> = HashMap::new();
    for captures in def_array_re().captures_iter(text) {
        let key = captures.get(1)?.as_str();
        let value = captures
            .get(2)
            .map(|m| m.as_str())
            .or_else(|| captures.get(3).map(|m| m.as_str()))
            .unwrap_or_default()
            .to_string();
        let counter = array_counters.entry(key.to_string()).or_default();
        values.insert(format!("{}[{}]", key, *counter), value);
        *counter += 1;
    }
    for captures in def_indexed_re().captures_iter(text) {
        let key = captures.get(1)?.as_str();
        let index = captures.get(2)?.as_str();
        let value = captures
            .get(3)
            .map(|m| m.as_str())
            .or_else(|| captures.get(4).map(|m| m.as_str()))
            .unwrap_or_default()
            .to_string();
        values.entry(format!("{}[{}]", key, index)).or_insert(value);
    }
    for captures in def_scalar_re().captures_iter(text) {
        let key = captures.get(1)?.as_str();
        if values.contains_key(key) {
            continue;
        }
        let value = captures
            .get(2)
            .map(|m| m.as_str())
            .or_else(|| captures.get(3).map(|m| m.as_str()))
            .unwrap_or_default()
            .to_string();
        values.insert(key.to_string(), value);
    }

    Some(Definition {
        path: path.to_string(),
        unit_type,
        unit_id,
        values,
    })
}

// ── Value helpers ───────────────────────────────────────────────────────────

fn parse_number(raw: Option<&String>) -> Option<f64> {
    let value = raw?.trim();
    let number: f64 = value.parse().ok()?;
    if number.is_finite() {
        Some(number)
    } else {
        None
    }
}

fn parse_int(raw: Option<&String>) -> Option<i64> {
    parse_number(raw).map(|value| value as i64)
}

/// Array field values in file order, including indexed keys.
pub(crate) fn array_values(definition: &Definition, key: &str) -> Vec<String> {
    let mut result = Vec::new();
    if let Some(value) = definition.values.get(key) {
        if !value.is_empty() {
            result.push(value.clone());
        }
    }
    let mut indexed: Vec<(usize, String)> = definition
        .values
        .iter()
        .filter_map(|(name, value)| {
            let rest = name.strip_prefix(&format!("{}[", key))?;
            let index = rest.strip_suffix(']')?.parse::<usize>().ok()?;
            Some((index, value.clone()))
        })
        .collect();
    indexed.sort_by_key(|(index, _)| *index);
    result.extend(indexed.into_iter().map(|(_, value)| value));
    result
}

/// Best documented power/torque number, if the definition has one.
pub(crate) fn definition_spec(definition: &Definition) -> Option<i64> {
    let mut best = None;
    for key in SPEC_KEYS {
        if let Some(value) = parse_int(definition.values.get(*key)) {
            best = Some(best.map(|current: i64| current.max(value)).unwrap_or(value));
        }
    }
    best
}

/// Numeric `price` of a definition, defaulting to zero like Python.
pub(crate) fn definition_price(definition: &Definition) -> i64 {
    parse_int(definition.values.get("price")).unwrap_or(0)
}

/// `(spec, price, unlock, path)` ranking used by the purchase planner.
pub(crate) fn definition_power_score(definition: &Definition) -> (i64, i64, i64, String) {
    (
        definition_spec(definition).unwrap_or(0),
        definition_price(definition),
        parse_int(definition.values.get("unlock")).unwrap_or(0),
        definition.path.clone(),
    )
}

/// SII unit type used for a definition inside a save file.
pub(crate) fn definition_save_type(definition: &Definition) -> String {
    let path = &definition.path;
    if path.contains("/accessory/codrv_plate/") || path.contains("/accessory/drv_plate/") {
        return "vehicle_drv_plate_accessory".to_string();
    }
    let mapped = match definition.unit_type.as_str() {
        "accessory_truck_data"
        | "accessory_engine_data"
        | "accessory_transmission_data"
        | "accessory_cabin_data"
        | "accessory_chassis_data"
        | "accessory_interior_data"
        | "accessory_head_lights_data" => Some("vehicle_accessory"),
        "accessory_rim_data" | "accessory_wheel_data" => Some("vehicle_wheel_accessory"),
        "accessory_paint_job_data" | "simple_paint_job_data" => Some("vehicle_paint_job_accessory"),
        _ => None,
    };
    if let Some(mapped) = mapped {
        return mapped.to_string();
    }
    if definition.unit_type.starts_with("accessory_addon") {
        return "vehicle_addon_accessory".to_string();
    }
    definition.unit_type.clone()
}

// ── Slot grouping and compatibility ─────────────────────────────────────────

/// `(kind, name)` slot group of a definition/save path.
pub(crate) fn group_parts(path: &str) -> (String, String) {
    let trimmed = path.trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() < 3 || parts[0] != "def" || parts[1] != "vehicle" {
        return ("other".to_string(), trimmed.to_string());
    }
    if parts[2] == "truck" {
        if parts.len() >= 5 && parts[4] == "accessory" {
            return (
                "acc".to_string(),
                parts.get(5).copied().unwrap_or("").to_string(),
            );
        }
        if parts.len() >= 5 && parts[4] == "codrv_plate" {
            return ("plate".to_string(), "codrv_plate".to_string());
        }
        return (
            "core".to_string(),
            parts.get(4).copied().unwrap_or("").to_string(),
        );
    }
    if WHEEL_DIRS.contains(&parts[2]) {
        return ("wheel".to_string(), parts[2].to_string());
    }
    ("common".to_string(), parts[2].to_string())
}

fn display_slot(kind: &str, name: &str, offset: &str) -> String {
    match kind {
        "core" => name.to_string(),
        "wheel" => format!("{}:{}", name, offset),
        "acc" => format!("acc:{}", name),
        "plate" => "plate".to_string(),
        "common" => format!("common:{}", name),
        _ => format!("other:{}", name),
    }
}

/// SCS wildcard matching (`*.standard.fdisc`) for compatibility arrays.
///
/// This is the literal equivalent of Python's cached
/// `^` + `re.escape(pattern).replace(r"\*", ".*")` + `$`: only `*` is a
/// wildcard, every other character is matched exactly.  Doing it without a
/// regex avoids compiling a pattern for every candidate/selected part pair.
pub(crate) fn pattern_matches(pattern: &str, value: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches('/');
    if pattern.is_empty() || value.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return pattern == value;
    }

    let starts_with_wildcard = pattern.starts_with('*');
    let ends_with_wildcard = pattern.ends_with('*');
    let parts: Vec<&str> = pattern.split('*').filter(|part| !part.is_empty()).collect();
    let mut cursor = 0_usize;

    for (index, part) in parts.iter().enumerate() {
        if index == 0 && !starts_with_wildcard {
            if !value[cursor..].starts_with(part) {
                return false;
            }
            cursor += part.len();
            continue;
        }
        let Some(found) = value[cursor..].find(part) else {
            return false;
        };
        cursor += found + part.len();
    }

    if !ends_with_wildcard {
        let last = parts.last().copied().unwrap_or(pattern);
        return value.ends_with(last);
    }
    true
}

type Selection<'a> = Vec<(&'a Definition, String)>;

fn configuration_valid(selection: &Selection<'_>) -> bool {
    let ids: HashSet<&str> = selection
        .iter()
        .map(|(def, _)| def.unit_id.as_str())
        .collect();
    let paths: HashSet<&str> = selection.iter().map(|(def, _)| def.path.as_str()).collect();

    let mut seen_slots = HashSet::new();
    for (_, slot) in selection {
        if !seen_slots.insert(slot) {
            return false;
        }
    }

    for (definition, _) in selection {
        for conflict in array_values(definition, "conflict_with") {
            for id in &ids {
                if pattern_matches(&conflict, id) {
                    return false;
                }
            }
            for path in &paths {
                if pattern_matches(&conflict, path) {
                    return false;
                }
            }
        }
        let suitable = array_values(definition, "suitable_for");
        if !suitable.is_empty() {
            let id_ok = suitable
                .iter()
                .any(|pattern| ids.iter().any(|id| pattern_matches(pattern, id)));
            let path_ok = suitable
                .iter()
                .any(|pattern| paths.iter().any(|path| pattern_matches(pattern, path)));
            if !id_ok && !path_ok {
                return false;
            }
        }
        // `defaults`, `fallback` and `overrides` are soft: they describe
        // game-side fallbacks or forced pairings, not hard requirements.
    }
    true
}

#[derive(Clone)]
struct Target {
    slot: String,
    kind: String,
    name: String,
    unit_type: String,
    prefix: String,
    offset: String,
    slot_name: String,
}

fn score(definition: &Definition, engine: bool) -> Option<(i64, i64, i64, String)> {
    if definition.path.is_empty()
        || definition.unit_id.is_empty()
        || definition.unit_type.is_empty()
    {
        return None;
    }
    let price = parse_int(definition.values.get("price"))?;
    let unlock = parse_int(definition.values.get("unlock")).unwrap_or(0);
    // Engines are ranked by real torque/power; other slots by price.
    let spec = if engine {
        definition_spec(definition)?
    } else {
        0
    };
    Some((spec, price, unlock, definition.path.clone()))
}

fn candidate_matches(definition: &Definition, target: &Target, engine: bool) -> bool {
    if !definition.path.starts_with(&target.prefix) {
        return false;
    }
    if !target.unit_type.is_empty() && definition_save_type(definition) != target.unit_type {
        return false;
    }
    let (kind, name) = group_parts(&definition.path);
    if kind != target.kind || name != target.name {
        return false;
    }
    if engine && definition.unit_type != "accessory_engine_data" {
        return false;
    }
    if !target.offset.is_empty() {
        match definition.values.get("offset") {
            Some(offset) if offset.trim() == target.offset => {}
            Some(_) => return false,
            None if kind == "wheel" => return false,
            None => {}
        }
    }
    if !target.slot_name.is_empty() {
        match definition.values.get("slot_name") {
            Some(slot) if slot.trim() == target.slot_name => {}
            Some(_) => return false,
            None if kind == "acc" || kind == "plate" => return false,
            None => {}
        }
    }
    score(definition, engine).is_some()
}

fn candidates_for<'a>(
    catalog: &'a TruckCatalog,
    target: &Target,
) -> Vec<(&'a Definition, (i64, i64, i64, String))> {
    let engine = target.name == "engine" && target.kind == "core";
    let mut result: Vec<(&Definition, (i64, i64, i64, String))> = catalog
        .defs
        .values()
        .filter(|definition| candidate_matches(definition, target, engine))
        .filter_map(|definition| score(definition, engine).map(|value| (definition, value)))
        .collect();
    result.sort_by(|a, b| b.1.cmp(&a.1));
    result
}

fn already_selected(selection: &Selection<'_>, definition: &Definition) -> bool {
    selection
        .iter()
        .any(|(current, _)| current.path == definition.path)
}

fn try_select<'a>(
    catalog: &'a TruckCatalog,
    selection: &mut Selection<'a>,
    target: &Target,
    limit: usize,
) -> bool {
    for (definition, _) in candidates_for(catalog, target).into_iter().take(limit) {
        if already_selected(selection, definition) {
            continue;
        }
        let mut trial = selection.clone();
        trial.push((definition, target.slot.clone()));
        if configuration_valid(&trial) {
            *selection = trial;
            return true;
        }
    }
    false
}

fn select_pair<'a>(
    catalog: &'a TruckCatalog,
    selection: &mut Selection<'a>,
    first: &Target,
    second: &Target,
) -> bool {
    let first_candidates: Vec<&Definition> = candidates_for(catalog, first)
        .into_iter()
        .take(10)
        .map(|(definition, _)| definition)
        .collect();
    let second_candidates: Vec<&Definition> = candidates_for(catalog, second)
        .into_iter()
        .take(16)
        .map(|(definition, _)| definition)
        .collect();
    for primary in first_candidates {
        if already_selected(selection, primary) {
            continue;
        }
        for secondary in &second_candidates {
            if already_selected(selection, secondary) {
                continue;
            }
            let mut trial = selection.clone();
            trial.push((primary, first.slot.clone()));
            trial.push(((*secondary), second.slot.clone()));
            if configuration_valid(&trial) {
                *selection = trial;
                return true;
            }
        }
    }
    false
}

#[derive(Clone)]
struct PreviewItem {
    path: String,
    unit_type: String,
    slot_name: String,
    offset: String,
}

struct Unit<'a> {
    unit_type: String,
    unit_id: String,
    block: &'a str,
}

static UNIT_SCAN_RE: OnceLock<Regex> = OnceLock::new();

fn unit_scan_re() -> &'static Regex {
    UNIT_SCAN_RE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*([A-Za-z_][\w.]*)[ \t]*:[ \t]*([\w.]+)[ \t]*(\{)?[ \t]*\r?$")
            .expect("unit scanner regex")
    })
}

fn scan_units(text: &str) -> Vec<Unit<'_>> {
    let mut units = Vec::new();
    for captures in unit_scan_re().captures_iter(text) {
        let header = match captures.get(0) {
            Some(header) => header,
            None => continue,
        };
        let unit_type = captures.get(1).map(|m| m.as_str()).unwrap_or("");
        let unit_id = captures.get(2).map(|m| m.as_str()).unwrap_or("");
        let brace = if captures.get(3).is_some() {
            Some(header.end() - 1)
        } else {
            text[header.end()..]
                .find('{')
                .map(|offset| header.end() + offset)
        };
        let open = match brace {
            Some(open) => open,
            None => continue,
        };
        let mut depth = 0_i32;
        let mut close = None;
        for (offset, byte) in text.bytes().enumerate().skip(open) {
            if byte == b'{' {
                depth += 1;
            } else if byte == b'}' {
                depth -= 1;
                if depth == 0 {
                    close = Some(offset + 1);
                    break;
                }
            }
        }
        let end = close.unwrap_or(text.len());
        units.push(Unit {
            unit_type: unit_type.to_string(),
            unit_id: unit_id.to_string(),
            block: &text[header.start()..end],
        });
    }
    units
}

fn field(block: &str, key: &str) -> String {
    // Same shape as `(?m)^[ \t]*key[ \t]*:[ \t]*([^\r\n]+)`, without building
    // a new regex for every accessory's slot_name/offset lookup.
    for line in block.lines() {
        let line = line.trim_start_matches(|ch| ch == ' ' || ch == '\t');
        let Some(after_key) = line.strip_prefix(key) else {
            continue;
        };
        let after_key = after_key.trim_start_matches(|ch| ch == ' ' || ch == '\t');
        let Some(value) = after_key.strip_prefix(':') else {
            continue;
        };
        return value
            .trim_start_matches(|ch| ch == ' ' || ch == '\t')
            .trim()
            .to_string();
    }
    String::new()
}

static ACCESSORY_REF_RE: OnceLock<Regex> = OnceLock::new();
static DATA_PATH_RE: OnceLock<Regex> = OnceLock::new();

fn accessory_ref_re() -> &'static Regex {
    ACCESSORY_REF_RE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*accessories[ \t]*\[[ \t]*\d*[ \t]*\][ \t]*:[ \t]*([^\r\n]+)")
            .expect("accessory reference regex")
    })
}

fn data_path_re() -> &'static Regex {
    DATA_PATH_RE
        .get_or_init(|| Regex::new(r#"data_path[ \t]*:[ \t]*"([^"]+)""#).expect("data_path regex"))
}

fn preview_items(catalog: &TruckCatalog, model: &str) -> Option<Vec<PreviewItem>> {
    let raw = catalog.previews.get(model)?;
    let units = scan_units(raw);
    let vehicles: Vec<&Unit<'_>> = units
        .iter()
        .filter(|unit| unit.unit_type == "vehicle")
        .collect();
    if vehicles.len() != 1 {
        return None;
    }
    let references: Vec<String> = accessory_ref_re()
        .captures_iter(vehicles[0].block)
        .filter_map(|captures| captures.get(1))
        .map(|value| value.as_str().trim().to_string())
        .collect();
    if references.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    for reference in references {
        let unit = units.iter().find(|unit| {
            unit.unit_id == reference && ACCESSORY_TYPES.contains(&unit.unit_type.as_str())
        })?;
        let path = data_path_re()
            .captures(unit.block)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str().trim().trim_start_matches('/').to_string())?;
        if !catalog.paths.contains(&path) {
            return None;
        }
        items.push(PreviewItem {
            path,
            unit_type: unit.unit_type.clone(),
            slot_name: field(unit.block, "slot_name"),
            offset: field(unit.block, "offset"),
        });
    }
    if !items.iter().any(|item| item.path.ends_with("data.sii")) {
        return None;
    }
    Some(items)
}

/// Build the strongest compatible configuration available for `model` from
/// real installed-game definitions.  Returns `(slot, definition path)` pairs.
///
/// Hard constraints: one part per slot, `slot_name`/`offset` agreement,
/// `suitable_for` and `conflict_with`.  Engine candidates must document
/// torque/power; other parts must document a price.  Missing fields reject a
/// candidate instead of being defaulted.  Cabins and chassis are selected as
/// one compatible pair.
pub fn choose_best_accessories(catalog: &TruckCatalog, model: &str) -> Vec<(String, String)> {
    let data_path = match catalog.models.get(model) {
        Some(path) => path.clone(),
        None => return Vec::new(),
    };
    let base = match catalog.defs.get(&data_path) {
        Some(definition) => definition,
        None => return Vec::new(),
    };
    if base.path.is_empty() || base.unit_id.is_empty() || base.unit_type.is_empty() {
        return Vec::new();
    }

    let preview = preview_items(catalog, model);
    let mut base_target = Target {
        slot: "data".to_string(),
        kind: "core".to_string(),
        name: "data".to_string(),
        unit_type: definition_save_type(base),
        prefix: data_path.clone(),
        offset: String::new(),
        slot_name: String::new(),
    };
    if let Some(items) = &preview {
        if let Some(item) = items.iter().find(|item| item.path == data_path) {
            base_target.offset = item.offset.clone();
            base_target.slot_name = item.slot_name.clone();
        }
    }

    let base_slot = base_target.slot.clone();
    let mut selection: Selection<'_> = vec![(base, base_slot)];
    if !configuration_valid(&selection) {
        return Vec::new();
    }

    let core_target = |slot: &str| Target {
        slot: slot.to_string(),
        kind: "core".to_string(),
        name: slot.to_string(),
        unit_type: if slot == "paint_job" {
            "vehicle_paint_job_accessory".to_string()
        } else {
            "vehicle_accessory".to_string()
        },
        prefix: format!("def/vehicle/truck/{}/", model),
        offset: String::new(),
        slot_name: String::new(),
    };

    // The engine defines raw capability, so it is chosen first.
    try_select(catalog, &mut selection, &core_target("engine"), usize::MAX);

    // Long chassis and small cabins are mutually incompatible in SCS data,
    // so neither slot can be upgraded on its own.  Try them together.
    let cabin = core_target("cabin");
    let chassis = core_target("chassis");
    if !selection
        .iter()
        .any(|(def, _)| def.path.starts_with(&cabin.prefix) && group_parts(&def.path).1 == "cabin")
    {
        select_pair(catalog, &mut selection, &cabin, &chassis);
    }

    // Three passes let interiors and other dependent slots settle around the
    // newly chosen cabin, as in the Python implementation.
    for _pass in 0..3 {
        for slot in POWER_SLOTS {
            let target = core_target(slot);
            try_select(catalog, &mut selection, &target, usize::MAX);
        }
    }

    // Wheel offsets are physical slots.  Prefer the offsets fitted in the
    // game's preview; otherwise use the standard front/rear pairs.
    let mut wheel_offsets: HashMap<String, BTreeSet<String>> = HashMap::new();
    if let Some(items) = &preview {
        for item in items {
            let (kind, name) = group_parts(&item.path);
            if kind == "wheel" {
                wheel_offsets
                    .entry(name)
                    .or_default()
                    .insert(item.offset.clone());
            }
        }
    }
    let mut wheel_dirs: Vec<&str> = WHEEL_DIRS.to_vec();
    wheel_dirs.sort_unstable();
    for directory in wheel_dirs {
        let offsets: Vec<String> = match wheel_offsets.get(directory) {
            Some(offsets) if !offsets.is_empty() => offsets.iter().cloned().collect(),
            _ => {
                let values: &[&str] = if directory.starts_with("r_") {
                    &["0", "2"]
                } else {
                    &["0"]
                };
                values.iter().map(|value| (*value).to_string()).collect()
            }
        };
        for offset in offsets {
            let target = Target {
                slot: display_slot("wheel", directory, &offset),
                kind: "wheel".to_string(),
                name: directory.to_string(),
                unit_type: "vehicle_wheel_accessory".to_string(),
                prefix: format!("def/vehicle/{}/", directory),
                offset,
                slot_name: String::new(),
            };
            try_select(catalog, &mut selection, &target, usize::MAX);
        }
    }

    // Cosmetic/addon slots come from the game's own preview, never invented.
    if let Some(items) = preview {
        for item in items {
            let (kind, name) = group_parts(&item.path);
            if kind == "core" || kind == "wheel" {
                continue;
            }
            let prefix = item
                .path
                .rsplit_once('/')
                .map(|(head, _)| format!("{}/", head))
                .unwrap_or_default();
            let target = Target {
                slot: display_slot(&kind, &name, &item.offset),
                kind,
                name,
                unit_type: item.unit_type,
                prefix,
                offset: item.offset,
                slot_name: item.slot_name,
            };
            try_select(catalog, &mut selection, &target, usize::MAX);
        }
    }

    // A lone base definition is not a configuration; fail closed.
    if selection.len() <= 1 {
        return Vec::new();
    }
    selection
        .into_iter()
        .map(|(definition, slot)| (slot, definition.path.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ets2-catalog-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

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

    fn catalog_with(model: &str, defs: Vec<Definition>) -> TruckCatalog {
        let mut catalog = TruckCatalog {
            game: "ets2".to_string(),
            root: PathBuf::from("."),
            defs: HashMap::new(),
            models: HashMap::new(),
            previews: HashMap::new(),
            paths: HashSet::new(),
            cache_version: 0,
        };
        let data_path = format!("def/vehicle/truck/{}/data.sii", model);
        for def in defs {
            catalog.paths.insert(def.path.clone());
            catalog.defs.insert(def.path.clone(), def);
        }
        if !catalog.defs.contains_key(&data_path) {
            let base = definition(
                &data_path,
                "accessory_truck_data",
                &format!("{}.base", model),
                &[],
            );
            catalog.paths.insert(data_path.clone());
            catalog.defs.insert(data_path.clone(), base);
        }
        catalog.models.insert(model.to_string(), data_path);
        catalog
    }

    fn add_def(catalog: &mut TruckCatalog, def: Definition) {
        catalog.paths.insert(def.path.clone());
        catalog.defs.insert(def.path.clone(), def);
    }

    fn paths_of(result: &[(String, String)]) -> Vec<String> {
        result.iter().map(|(_, path)| path.clone()).collect()
    }

    #[test]
    fn nonexistent_executable_is_rejected_clearly() {
        let dir = temp_dir("missing-exe");
        let exe = dir
            .join("win_x64")
            .join("bin")
            .join("x64")
            .join("eurotrucks2.exe");
        let error = TruckCatalog::from_install("ets2", &exe).expect_err("missing exe");
        assert!(error.contains("not found"), "unexpected error: {}", error);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_required_fields_return_no_configuration() {
        let model = "demo";
        let data_path = "def/vehicle/truck/demo/data.sii";
        let mut catalog = TruckCatalog {
            game: "ets2".into(),
            root: PathBuf::from("."),
            defs: HashMap::new(),
            models: HashMap::from([(model.to_string(), data_path.to_string())]),
            previews: HashMap::new(),
            paths: HashSet::new(),
            cache_version: 0,
        };
        // No base definition at all.
        assert!(choose_best_accessories(&catalog, model).is_empty());
        // A base definition without a unit id must not be trusted either.
        add_def(
            &mut catalog,
            definition(data_path, "accessory_truck_data", "", &[]),
        );
        assert!(choose_best_accessories(&catalog, model).is_empty());
        // Unknown model.
        assert!(choose_best_accessories(&catalog, "unknown").is_empty());
    }

    #[test]
    fn engines_are_ranked_by_torque_then_price() {
        let catalog = catalog_with(
            "demo",
            vec![
                definition(
                    "def/vehicle/truck/demo/engine/cheap.sii",
                    "accessory_engine_data",
                    "engine.cheap",
                    &[("price", "100"), ("torque", "500")],
                ),
                definition(
                    "def/vehicle/truck/demo/engine/strong.sii",
                    "accessory_engine_data",
                    "engine.strong",
                    &[("price", "900"), ("torque", "1500")],
                ),
                definition(
                    "def/vehicle/truck/demo/engine/expensive_but_weak.sii",
                    "accessory_engine_data",
                    "engine.weak",
                    &[("price", "5000"), ("torque", "400")],
                ),
                definition(
                    "def/vehicle/truck/demo/engine/no_spec.sii",
                    "accessory_engine_data",
                    "engine.unknown",
                    &[("price", "99999")],
                ),
            ],
        );
        let result = choose_best_accessories(&catalog, "demo");
        let paths = paths_of(&result);
        assert!(paths.contains(&"def/vehicle/truck/demo/engine/strong.sii".to_string()));
        assert!(!paths.contains(&"def/vehicle/truck/demo/engine/no_spec.sii".to_string()));
        assert!(result
            .iter()
            .any(|(slot, path)| slot == "engine"
                && path == "def/vehicle/truck/demo/engine/strong.sii"));
        assert_eq!(catalog.defs.len(), 5);
    }

    #[test]
    fn cabin_and_chassis_are_chosen_as_a_compatible_pair() {
        let mut catalog = catalog_with(
            "demo",
            vec![
                // The most expensive cabin refuses every chassis except the
                // cheap one; the mid cabin accepts the expensive chassis.
                definition(
                    "def/vehicle/truck/demo/cabin/long.sii",
                    "accessory_cabin_data",
                    "cabin.long",
                    &[("price", "9000")],
                ),
                definition(
                    "def/vehicle/truck/demo/cabin/day.sii",
                    "accessory_cabin_data",
                    "cabin.day",
                    &[("price", "1000")],
                ),
                definition(
                    "def/vehicle/truck/demo/chassis/long.sii",
                    "accessory_chassis_data",
                    "chassis.long",
                    &[("price", "8000")],
                ),
                definition(
                    "def/vehicle/truck/demo/chassis/short.sii",
                    "accessory_chassis_data",
                    "chassis.short",
                    &[("price", "2000")],
                ),
            ],
        );
        {
            let cabin = catalog
                .defs
                .get_mut("def/vehicle/truck/demo/cabin/long.sii")
                .unwrap();
            cabin
                .values
                .insert("conflict_with[0]".into(), "chassis.long".into());
        }
        {
            let chassis = catalog
                .defs
                .get_mut("def/vehicle/truck/demo/chassis/long.sii")
                .unwrap();
            chassis
                .values
                .insert("suitable_for[0]".into(), "cabin.day".into());
        }

        let result = choose_best_accessories(&catalog, "demo");
        let paths = paths_of(&result);
        assert!(paths.contains(&"def/vehicle/truck/demo/cabin/long.sii".to_string()));
        assert!(paths.contains(&"def/vehicle/truck/demo/chassis/short.sii".to_string()));
        assert!(!paths.contains(&"def/vehicle/truck/demo/chassis/long.sii".to_string()));
        assert!(result.iter().any(|(slot, _)| slot == "cabin"));
        assert!(result.iter().any(|(slot, _)| slot == "chassis"));
    }

    #[test]
    fn suitable_for_and_conflict_with_are_hard_constraints() {
        let mut catalog = catalog_with(
            "demo",
            vec![
                definition(
                    "def/vehicle/truck/demo/transmission/suitable.sii",
                    "accessory_transmission_data",
                    "transmission.ok",
                    &[("price", "3000")],
                ),
                definition(
                    "def/vehicle/truck/demo/transmission/unsuitable.sii",
                    "accessory_transmission_data",
                    "transmission.bad",
                    &[("price", "9000")],
                ),
                definition(
                    "def/vehicle/truck/demo/interior/conflicting.sii",
                    "accessory_interior_data",
                    "interior.bad",
                    &[("price", "7000")],
                ),
            ],
        );
        {
            let suitable = catalog
                .defs
                .get_mut("def/vehicle/truck/demo/transmission/suitable.sii")
                .unwrap();
            suitable
                .values
                .insert("suitable_for[0]".into(), "demo.base".into());
        }
        {
            let unsuitable = catalog
                .defs
                .get_mut("def/vehicle/truck/demo/transmission/unsuitable.sii")
                .unwrap();
            unsuitable
                .values
                .insert("suitable_for[0]".into(), "other.truck".into());
        }
        {
            let conflicting = catalog
                .defs
                .get_mut("def/vehicle/truck/demo/interior/conflicting.sii")
                .unwrap();
            conflicting
                .values
                .insert("conflict_with[0]".into(), "*.base".into());
        }

        let result = choose_best_accessories(&catalog, "demo");
        let paths = paths_of(&result);
        assert!(paths.contains(&"def/vehicle/truck/demo/transmission/suitable.sii".to_string()));
        assert!(!paths.contains(&"def/vehicle/truck/demo/transmission/unsuitable.sii".to_string()));
        assert!(!paths.contains(&"def/vehicle/truck/demo/interior/conflicting.sii".to_string()));
    }

    #[test]
    fn slot_name_and_offset_are_hard_but_defaults_are_soft() {
        let mut catalog = catalog_with("demo", Vec::new());
        let preview = concat!(
            "SiiNunit\n{\n",
            " vehicle : preview.truck {\n",
            "  accessories[0]: acc.base\n",
            "  accessories[1]: acc.right\n",
            "  accessories[2]: acc.wrong\n",
            " }\n",
            " vehicle_accessory : acc.base {\n",
            "  data_path: \"/def/vehicle/truck/demo/data.sii\"\n",
            " }\n",
            " vehicle_addon_accessory : acc.right {\n",
            "  data_path: \"/def/vehicle/truck/demo/accessory/mirror/right.sii\"\n",
            "  slot_name: mirror_right\n",
            "  offset: 0\n",
            " }\n",
            " vehicle_addon_accessory : acc.wrong {\n",
            "  data_path: \"/def/vehicle/truck/demo/accessory/mirror/wrong.sii\"\n",
            "  slot_name: mirror_left\n",
            "  offset: 0\n",
            " }\n",
            "}\n",
        );
        catalog.previews.insert("demo".into(), preview.to_string());
        add_def(
            &mut catalog,
            definition(
                "def/vehicle/truck/demo/accessory/mirror/right.sii",
                "accessory_addon_data",
                "mirror.right",
                &[
                    ("price", "1200"),
                    ("slot_name", "mirror_right"),
                    ("offset", "0"),
                    ("defaults[0]", "nonexistent.part"),
                    ("fallback[0]", "nonexistent.part"),
                    ("overrides[0]", "nonexistent.part"),
                ],
            ),
        );
        add_def(
            &mut catalog,
            definition(
                "def/vehicle/truck/demo/accessory/mirror/wrong.sii",
                "accessory_addon_data",
                "mirror.wrong",
                &[
                    ("price", "9000"),
                    ("slot_name", "mirror_left"),
                    ("offset", "2"),
                ],
            ),
        );
        catalog
            .paths
            .insert("def/vehicle/truck/demo/accessory/mirror/right.sii".into());
        catalog
            .paths
            .insert("def/vehicle/truck/demo/accessory/mirror/wrong.sii".into());

        let result = choose_best_accessories(&catalog, "demo");
        let paths = paths_of(&result);
        assert!(paths.contains(&"def/vehicle/truck/demo/accessory/mirror/right.sii".to_string()));
        assert!(!paths.contains(&"def/vehicle/truck/demo/accessory/mirror/wrong.sii".to_string()));
        assert!(result.iter().any(|(slot, _)| slot == "acc:mirror"));
    }

    #[test]
    fn definition_lookup_helpers_respect_directory_and_type() {
        let mut catalog = catalog_with("demo", Vec::new());
        add_def(
            &mut catalog,
            definition(
                "def/vehicle/truck/demo/engine/top.sii",
                "accessory_engine_data",
                "engine.top",
                &[("price", "5000")],
            ),
        );
        add_def(
            &mut catalog,
            definition(
                "def/vehicle/truck/demo/engine/nested/extra.sii",
                "accessory_engine_data",
                "engine.extra",
                &[("price", "9000")],
            ),
        );
        add_def(
            &mut catalog,
            definition(
                "def/vehicle/truck/demo/cabin/day.sii",
                "accessory_cabin_data",
                "cabin.day",
                &[],
            ),
        );
        assert_eq!(catalog.defs_for_model("demo").len(), 4);
        let engines = catalog.defs_in_dir("def/vehicle/truck/demo/engine", "accessory_engine_data");
        assert_eq!(engines.len(), 1);
        assert!(engines[0].path.ends_with("top.sii"));
        assert!(catalog
            .defs_in_dir(
                "def/vehicle/truck/demo/engine",
                "vehicle_paint_job_accessory"
            )
            .is_empty());
    }

    #[test]
    fn parse_definition_keeps_arrays_and_scalars_separate() {
        let text = concat!(
            "accessory_engine_data : engine.demo {\n",
            " price: 1200\n",
            " torque: 1500\n",
            " suitable_for[]: \"demo.base\"\n",
            " suitable_for[]: \"other.base\"\n",
            " conflict_with[]: \"*.bad\"\n",
            "}\n",
        );
        let definition = parse_definition(text, "def/vehicle/truck/demo/engine/demo.sii").unwrap();
        assert_eq!(definition.unit_type, "accessory_engine_data");
        assert_eq!(definition.unit_id, "engine.demo");
        assert_eq!(
            definition.values.get("price").map(String::as_str),
            Some("1200")
        );
        assert_eq!(array_values(&definition, "suitable_for").len(), 2);
        assert_eq!(array_values(&definition, "conflict_with"), vec!["*.bad"]);
        assert!(!definition.values.contains_key("suitable_for"));
    }

    #[test]
    fn preview_model_key_drops_only_short_variant_suffixes() {
        let models = HashMap::from([
            ("scania".to_string(), "a".to_string()),
            ("kenworth.t680".to_string(), "b".to_string()),
        ]);
        assert_eq!(
            preview_model_key("scania", &models).as_deref(),
            Some("scania")
        );
        assert_eq!(
            preview_model_key("kenworth_t680_a", &models).as_deref(),
            Some("kenworth.t680")
        );
        assert_eq!(preview_model_key("kenworth_t680_2022", &models), None);
    }

    fn test_adler32(data: &[u8]) -> u32 {
        let mut a = 1_u32;
        let mut b = 0_u32;
        for &byte in data {
            a += byte as u32;
            b += a;
        }
        (b % 65521) << 16 | (a % 65521)
    }

    fn test_zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let length = data.len() as u16;
        out.push(1); // BFINAL, stored block
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&test_adler32(data).to_be_bytes());
        out
    }

    fn test_listing(dirs: &[&str], files: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((dirs.len() + files.len()) as u32).to_le_bytes());
        for name in dirs {
            out.push((name.len() + 1) as u8);
        }
        for name in files {
            out.push(name.len() as u8);
        }
        for name in dirs {
            out.extend_from_slice(format!("/{}", name).as_bytes());
        }
        for name in files {
            out.extend_from_slice(name.as_bytes());
        }
        out
    }

    /// Build a small HashFS v2 archive entirely in memory; no game files used.
    fn test_archive(entries: &[(&str, Vec<u8>, bool)]) -> Vec<u8> {
        let hashes: Vec<u64> = entries
            .iter()
            .map(|(path, _, _)| crate::scs_archive::cityhash64(path.as_bytes()))
            .collect();
        let count = entries.len();
        let mut index1 = Vec::with_capacity(count * 16);
        for (index, hash) in hashes.iter().enumerate() {
            index1.extend_from_slice(&hash.to_le_bytes());
            index1.extend_from_slice(&(index as u32).to_le_bytes());
            index1.extend_from_slice(&1_u16.to_le_bytes());
            index1.extend_from_slice(&(if entries[index].2 { 1_u16 } else { 0_u16 }).to_le_bytes());
        }
        let mut index2 = vec![0_u8; count * 4];
        let mut headers = Vec::new();
        for (index, (_, data, _)) in entries.iter().enumerate() {
            let word = ((count * 4 + headers.len()) / 4) as u32;
            index2[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
            index2[index * 4 + 3] = 0x80;
            let mut header = vec![0_u8; 16];
            header[0..2].copy_from_slice(&(data.len() as u16).to_le_bytes());
            header[2] = ((data.len() >> 16) & 0xff) as u8;
            header[3] = 0x00;
            header[4..6].copy_from_slice(&(data.len() as u16).to_le_bytes());
            header[6] = ((data.len() >> 16) & 0xff) as u8;
            headers.extend_from_slice(&header);
        }
        index2.extend_from_slice(&headers);

        let compressed1 = test_zlib_stored(&index1);
        let placeholder2 = test_zlib_stored(&index2);
        let entry_offset = 0x40_u64;
        let meta_offset = (entry_offset + compressed1.len() as u64 + 15) & !15;
        let payload_offset = (meta_offset + placeholder2.len() as u64 + 15) & !15;
        let mut cursor = payload_offset as usize;
        for (index, (_, data, _)) in entries.iter().enumerate() {
            let block = (cursor as u32) / 0x10;
            let header_start = count * 4 + index * 16;
            index2[header_start + 12..header_start + 16].copy_from_slice(&block.to_le_bytes());
            cursor = (cursor + data.len() + 15) & !15;
        }
        let compressed2 = test_zlib_stored(&index2);
        assert_eq!(compressed2.len(), placeholder2.len());

        let mut out = vec![0_u8; payload_offset as usize];
        out[0..4].copy_from_slice(b"SCS#");
        out[4..6].copy_from_slice(&2_u16.to_le_bytes());
        out[8..12].copy_from_slice(b"CITY");
        out[12..16].copy_from_slice(&(count as u32).to_le_bytes());
        out[16..20].copy_from_slice(&(compressed1.len() as u32).to_le_bytes());
        out[20..24].copy_from_slice(&((index2.len() / 4) as u32).to_le_bytes());
        out[24..28].copy_from_slice(&(compressed2.len() as u32).to_le_bytes());
        out[28..36].copy_from_slice(&entry_offset.to_le_bytes());
        out[36..44].copy_from_slice(&meta_offset.to_le_bytes());
        out[entry_offset as usize..entry_offset as usize + compressed1.len()]
            .copy_from_slice(&compressed1);
        out[meta_offset as usize..meta_offset as usize + compressed2.len()]
            .copy_from_slice(&compressed2);
        let mut cursor = payload_offset as usize;
        for (_, data, _) in entries {
            let end = cursor + data.len();
            out.resize(end, 0);
            out[cursor..end].copy_from_slice(data);
            cursor = (end + 15) & !15;
        }
        out.resize(cursor, 0);
        out
    }

    #[test]
    fn from_install_builds_catalog_from_synthetic_archive() {
        use std::io::Write;

        let dir = temp_dir("from-install");
        let root = dir.clone();
        let bin = root.join("bin").join("win_x64");
        fs::create_dir_all(&bin).expect("create bin dir");
        let exe = bin.join("eurotrucks2.exe");
        File::create(&exe)
            .expect("create dummy exe")
            .write_all(b"exe")
            .expect("write exe");

        let base = b"SiiNunit\n{\n accessory_truck_data : demo.base {\n  price: 0\n }\n}\n";
        let engine = b"SiiNunit\n{\n accessory_engine_data : engine.top {\n  price: 5000\n  torque: 1800\n }\n}\n";
        let archive_bytes = test_archive(&[
            ("", test_listing(&["def"], &[]), true),
            ("def", test_listing(&["vehicle"], &[]), true),
            ("def/vehicle", test_listing(&["truck"], &[]), true),
            ("def/vehicle/truck", test_listing(&["demo"], &[]), true),
            (
                "def/vehicle/truck/demo",
                test_listing(&["engine"], &["data.sii"]),
                true,
            ),
            (
                "def/vehicle/truck/demo/engine",
                test_listing(&[], &["top.sii"]),
                true,
            ),
            ("def/vehicle/truck/demo/data.sii", base.to_vec(), false),
            (
                "def/vehicle/truck/demo/engine/top.sii",
                engine.to_vec(),
                false,
            ),
        ]);
        fs::write(root.join("base.scs"), archive_bytes).expect("write synthetic archive");

        let catalog = TruckCatalog::from_install("ets2", &exe).expect("build catalog");
        assert_eq!(catalog.game, "ets2");
        assert_eq!(catalog.root, root);
        assert_eq!(
            catalog.models.get("demo").map(String::as_str),
            Some("def/vehicle/truck/demo/data.sii")
        );
        assert!(catalog
            .defs
            .contains_key("def/vehicle/truck/demo/engine/top.sii"));
        let result = choose_best_accessories(&catalog, "demo");
        assert!(paths_of(&result).contains(&"def/vehicle/truck/demo/engine/top.sii".to_string()));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn collect_mod_archives_finds_nested_workshop_scs() {
        let dir = temp_dir("mod-archives");
        let item = dir.join("123456").join("universal");
        fs::create_dir_all(&item).unwrap();
        fs::write(item.join("mod.scs"), b"x").unwrap();
        fs::write(dir.join("latest.scs"), b"y").unwrap();
        let mut found = collect_mod_archives(&dir);
        found.sort();
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|path| path.ends_with("mod.scs")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wildcard_patterns_match_python_regex_semantics() {
        assert!(super::pattern_matches(
            "*.standard.fdisc",
            "front_hub_01.standard.fdisc"
        ));
        assert!(!super::pattern_matches(
            "*.standard.fdisc",
            "front_hub_01.custom.fdisc"
        ));
        assert!(super::pattern_matches("s72_*_rr", "s72_x_rr"));
        assert!(super::pattern_matches("s72_*_rr", "s72_xt_rr"));
        assert!(!super::pattern_matches("s72_*_rr", "s72_xt_std"));
        assert!(super::pattern_matches("**", "anything"));
        assert!(!super::pattern_matches("", "anything"));
        assert!(super::pattern_matches("a?b", "a?b"));
        assert!(!super::pattern_matches("a?b", "axb"));
    }
}
