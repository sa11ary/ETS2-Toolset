//! Full port of Python `ModManager` discovery, manifest parsing, ordering and
//! conflict detection.  The UI used to approximate these rules with a handful
//! of substring checks; this module keeps the actual categories, ranks, exact
//! profile keys and rule notes so a mod list round-trips without losing user
//! entries.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flate2::read::DeflateDecoder;
use regex::Regex;
use serde_json::Value;

use crate::mod_manager;
use crate::scs_archive::ArchiveReader;

/// `(category id, label, colour)` in Python `ModCategory` load order.
const CATEGORY_LABELS: &[(u8, &str, &str)] = &[
    (0, "Утилиты / Экономика", "#a78bfa"),
    (1, "Графика / Погода", "#38bdf8"),
    (2, "Звук", "#34d399"),
    (3, "Физика", "#c084fc"),
    (4, "Интерфейс / UI", "#818cf8"),
    (5, "Тюнинг / Аксессуары", "#fb923c"),
    (6, "Трафик / AI", "#a3e635"),
    (7, "Грузы", "#fbbf24"),
    (8, "Прицепы", "#facc15"),
    (9, "Грузовики", "#f59e0b"),
    (10, "Коннектор / Фикс карты", "#f43f5e"),
    (11, "Карты", "#ef4444"),
    (12, "Ассеты карт", "#dc2626"),
    (99, "Неизвестно", "#71717a"),
];

/// Generic fallback keywords, checked in category priority order.
const CATEGORY_KEYWORDS: &[(u8, &[&str])] = &[
    (
        0,
        &[
            "economy",
            "company",
            "companies",
            "real companies",
            "gas station",
            "map zoom",
            "world map",
            "background map",
            "loading screen",
            "utility",
        ],
    ),
    (
        1,
        &[
            "graphics",
            "weather",
            "rain",
            "reflection",
            "sky",
            "reshade",
            "texture",
            "photo",
            "lighting",
            "environment",
            "flare",
            "lens",
            "png",
            "jbx",
            "rbwg",
        ],
    ),
    (
        2,
        &["sound", "sfx", "audio", "horn", "engine sound", "sound fix"],
    ),
    (
        3,
        &["physics", "suspension", "brake", "handling", "cabin motion"],
    ),
    (
        4,
        &[
            "ui",
            "interface",
            "hud",
            "minimap",
            "compass",
            "font",
            "speedometer",
            "dashboard camera",
            "gps",
        ],
    ),
    (
        5,
        &[
            "tuning",
            "accessory",
            "interior",
            "cabin",
            "paint",
            "skin",
            "wheels",
            "rims",
            "cargo skin",
        ],
    ),
    (
        6,
        &[
            "traffic",
            "ai traffic",
            "jazzycat",
            "spawn",
            "density",
            "police",
        ],
    ),
    (7, &["cargo", "freight", "load pack"]),
    (8, &["trailer"]),
    (
        9,
        &[
            "truck",
            "vehicle",
            "scania",
            "volvo",
            "mercedes",
            "man",
            "daf",
            "iveco",
            "kenworth",
            "peterbilt",
            "freightliner",
            "western star",
        ],
    ),
    (
        10,
        &[
            "connector",
            "connection",
            "road fix",
            "compatibility fix",
            "map fix",
        ],
    ),
    (
        11,
        &[
            "map",
            "promods",
            "rusmap",
            "russia",
            "southern region",
            "roex",
            "poland",
            "romania",
            "balkan",
            "iberia",
            "great steppe",
            "nordic",
            "black sea",
            "sibirmap",
            "emden",
            "bulgaria",
        ],
    ),
    (12, &["asset", "model", "object", "building", "vegetation"]),
];

/// Exact `MOD_ORDER_RULES` from Python, first match wins.
const ORDER_RULES: &[(&str, u8, i32, &str, bool)] = &[
    (
        r"png.*base.?0|base.?0.*png",
        1,
        900,
        "PNG BASE_0 — последний мод во всём списке",
        true,
    ),
    (
        r"promods.*(cabin|accessor|trailer|skin|tuning|paint)",
        5,
        0,
        "Аксессуарный пак ProMods — выше карт",
        false,
    ),
    (
        r"(promods|rusmap|southern.?region|great.?steppe|roex|sibirmap|balkan|iberia|\bmap\b|\broad\b).*(connector|connection|fix|patch|compatibility)|(connector|connection|road_fix|map_fix|compatibility).*(promods|rusmap|southern.?region|great.?steppe|roex|sibirmap|balkan|iberia|\bmap\b|\broad\b)",
        10,
        0,
        "Коннектор — прямо над картой, которую патчит",
        false,
    ),
    (
        r"promods.*(def|definition)",
        11,
        0,
        "ProMods DEF — первый файл карты",
        false,
    ),
    (r"promods.*\bmap\b", 11, 1, "ProMods Map — после DEF", false),
    (
        r"promods.*assets",
        11,
        2,
        "ProMods Assets — после Map",
        false,
    ),
    (
        r"promods.*(model|models)",
        11,
        3,
        "ProMods Models — после Assets",
        false,
    ),
    (r"rusmap.*(def|definition)", 11, 10, "RusMap DEF", false),
    (r"rusmap.*(model|models)", 11, 12, "RusMap Models", false),
    (r"rusmap", 11, 11, "RusMap Map", false),
    (
        r"southern.?region.*(def|definition)",
        11,
        14,
        "Southern Region DEF",
        false,
    ),
    (
        r"southern.?region.*(model|models)",
        11,
        16,
        "Southern Region Models",
        false,
    ),
    (r"southern.?region", 11, 15, "Southern Region Map", false),
    (
        r"great.?steppe",
        11,
        20,
        "The Great Steppe — ниже основной карты",
        false,
    ),
    (
        r"roex|road.?to.?asia",
        11,
        25,
        "RoExtended / Road to Asia",
        false,
    ),
    (r"poland.?rebuilding", 11, 26, "Poland Rebuilding", false),
    (r"scandinavian", 11, 27, "Scandinavian add-on", false),
    (r"balkan", 11, 28, "Balkan add-on", false),
    (
        r"sibirmap|iberia|nordic|black.?sea",
        11,
        30,
        "Региональная карта",
        false,
    ),
    (
        r"physics|suspension|brake|handling|cabin_motion",
        3,
        10,
        "Только один мод физики — выше грузовиков",
        false,
    ),
    (
        r"tuning|accessory|interior|paint|skin|wheels|rims|cabin",
        5,
        10,
        "Тюнинг",
        false,
    ),
    (r"trailer", 8, 10, "Прицеп", false),
    (
        r"(truck|vehicle).*(def|definition)",
        9,
        0,
        "DEF файл грузовика — выше BASE",
        false,
    ),
    (
        r"truck|scania|volvo|mercedes|daf_|iveco|kenworth|peterbilt|freightliner",
        9,
        10,
        "Модель грузовика",
        false,
    ),
    (
        r"rain|reflection|wet",
        1,
        0,
        "Дождь/отражения — выше погоды",
        false,
    ),
    (
        r"traffic|ai_traffic|jazzycat|spawn|density",
        6,
        10,
        "Пак трафика — выше карт",
        false,
    ),
    (r"cargo|freight", 7, 10, "Грузы", false),
    (
        r"gps|minimap|hud|interface|compass|dashboard|speedometer",
        4,
        10,
        "Интерфейс",
        false,
    ),
    (r"sound|sfx|audio|horn", 2, 10, "Звук", false),
    (
        r"economy|company|gas_station|map_zoom|world_map|background_map|loading_screen",
        0,
        10,
        "Утилита/экономика — вверху",
        false,
    ),
    (
        r"\bmap\b|promods|rusmap|roex",
        11,
        50,
        "Карта — внизу списка",
        false,
    ),
];

const MAP_TARGET_TOKENS: &[&str] = &[
    "promods",
    "rusmap",
    "southern region",
    "great steppe",
    "roex",
    "road to asia",
    "poland rebuilding",
    "scandinavian",
    "balkan",
    "sibirmap",
    "iberia",
    "nordic",
    "black sea",
    "russia",
];
const FULL_GRAPHICS_SUITES: &[&str] = &["png", "jbx", "rbwg", "realistic brutal graphics"];

static ORDER_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug)]
pub struct Resolved {
    pub category: u8,
    pub label: String,
    pub color: String,
    pub rank: i32,
    pub note: String,
    pub force_last: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ScannedMod {
    pub name: String,
    pub filename: String,
    pub path: PathBuf,
    pub category: u8,
    pub category_label: String,
    pub category_color: String,
    pub version: String,
    pub description: String,
    pub rule_note: String,
    pub rank: i32,
    pub force_last: bool,
    pub is_workshop: bool,
    pub workshop_id: String,
    pub aliases: Vec<String>,
    pub profile_key: String,
    pub load_order: usize,
    pub active: bool,
    pub conflict_reason: String,
    pub conflict_with: Vec<String>,
    pub manifest_categories: Vec<String>,
    /// Raw mod icon bytes (JPEG/PNG) extracted from the archive or folder.
    pub icon: Vec<u8>,
}

impl ScannedMod {
    pub fn normalized_name(&self) -> String {
        mod_manager::normalize(&format!("{} {}", self.name, self.filename))
    }
}

#[derive(Clone)]
struct UserRule {
    needle: String,
    category: u8,
    rank: i32,
    note: String,
    force_last: bool,
}

/// Numeric id for a displayed category label (for UI round-trips).
pub fn category_id(label: &str) -> u8 {
    CATEGORY_LABELS
        .iter()
        .find(|(_, name, _)| *name == label)
        .map(|(id, _, _)| *id)
        .unwrap_or(99)
}

fn category_info(id: u8) -> (&'static str, &'static str) {
    CATEGORY_LABELS
        .iter()
        .find(|(number, _, _)| *number == id)
        .map(|(_, label, color)| (*label, *color))
        .unwrap_or(("Неизвестно", "#71717a"))
}

/// Extract the first ZIP member whose name ends with one of `wanted`.
/// Stored and deflated members are both supported.
fn zip_find(path: &Path, wanted: &[&str]) -> Option<(String, Vec<u8>)> {
    // Stream the central directory instead of `fs::read`: Workshop ZIPs are
    // hundreds of megabytes and reading them all blocked the startup scan.
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 22 {
        return None;
    }
    let tail_len = len.min(65_557) as usize;
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    let mut tail = vec![0_u8; tail_len];
    file.read_exact(&mut tail).ok()?;
    let eocd = tail
        .windows(4)
        .rposition(|window| window == [0x50, 0x4b, 0x05, 0x06])?;
    let eocd_abs = len - tail_len as u64 + eocd as u64;
    file.seek(SeekFrom::Start(eocd_abs)).ok()?;
    let mut end_record = [0_u8; 22];
    file.read_exact(&mut end_record).ok()?;
    let count = u16::from_le_bytes([end_record[10], end_record[11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        end_record[16],
        end_record[17],
        end_record[18],
        end_record[19],
    ]) as u64;
    file.seek(SeekFrom::Start(cd_offset)).ok()?;

    for _ in 0..count {
        let mut header = [0_u8; 46];
        if file.read_exact(&mut header).is_err() || header[0..4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes([header[10], header[11]]);
        let compressed_size = u32::from_le_bytes([
            header[20],
            header[21],
            header[22],
            header[23],
        ]) as usize;
        let name_len = u16::from_le_bytes([header[28], header[29]]) as usize;
        let extra_len = u16::from_le_bytes([header[30], header[31]]) as usize;
        let comment_len = u16::from_le_bytes([header[32], header[33]]) as usize;
        let local = u32::from_le_bytes([header[42], header[43], header[44], header[45]]) as u64;
        let mut name = vec![0_u8; name_len];
        file.read_exact(&mut name).ok()?;
        let name = String::from_utf8_lossy(&name).into_owned();
        if !wanted.iter().any(|suffix| name.ends_with(suffix)) {
            file.seek(SeekFrom::Current((extra_len + comment_len) as i64)).ok()?;
            continue;
        }
        if compressed_size > 16 * 1024 * 1024 {
            return None;
        }
        file.seek(SeekFrom::Start(local)).ok()?;
        let mut local_header = [0_u8; 30];
        file.read_exact(&mut local_header).ok()?;
        if local_header[0..4] != [0x50, 0x4b, 0x03, 0x04] {
            return None;
        }
        let local_name_len = u16::from_le_bytes([local_header[26], local_header[27]]) as usize;
        let local_extra_len = u16::from_le_bytes([local_header[28], local_header[29]]) as usize;
        file.seek(SeekFrom::Current((local_name_len + local_extra_len) as i64)).ok()?;
        let mut payload = vec![0_u8; compressed_size];
        file.read_exact(&mut payload).ok()?;
        let decoded = match method {
            0 => payload,
            8 => {
                let mut decoded = Vec::new();
                DeflateDecoder::new(payload.as_slice())
                    .read_to_end(&mut decoded)
                    .ok()?;
                decoded
            }
            _ => return None,
        };
        return Some((name, decoded));
    }
    None
}

fn zip_manifest(path: &Path) -> Option<String> {
    zip_find(path, &["manifest.sii"])
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
}

const ICON_NAMES: &[&str] = &[
    "mod_icon.jpg",
    "mod_icon.png",
    "icon.jpg",
    "icon.png",
    "mod_image.jpg",
    "mod_image.png",
];

/// Read display metadata and icon bytes from one mod archive.  SCS HashFS
/// archives need `scs_archive`; ZIP archives use the central-directory reader.
fn archive_meta(path: &Path) -> (Option<String>, Option<Vec<u8>>) {
    let is_zip = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);
    if is_zip {
        let manifest = zip_manifest(path);
        let icon = zip_find(path, ICON_NAMES).map(|(_, bytes)| bytes);
        return (manifest, icon);
    }
    let Ok(mut archive) = ArchiveReader::open(path) else {
        return (None, None);
    };
    let manifest = archive
        .read("manifest.sii")
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let icon = ICON_NAMES.iter().find_map(|name| archive.read(name).ok());
    (manifest, icon)
}

/// Find an icon in a mod folder (local folder or unpacked Workshop mod).
fn folder_icon(folder: &Path) -> Option<Vec<u8>> {
    for name in ICON_NAMES {
        let path = folder.join(name);
        if path.is_file() {
            if let Ok(bytes) = fs::read(path) {
                return Some(bytes);
            }
        }
    }
    let entries = fs::read_dir(folder).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let is_icon = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("icon_") || name.starts_with("mod_image"))
                .unwrap_or(false);
            if is_icon {
                return fs::read(path).ok();
            }
        }
    }
    None
}

fn capture(pattern: &str, text: &str) -> Option<String> {
    Regex::new(pattern)
        .ok()?
        .captures(text)
        .map(|cap| cap[1].to_string())
}

fn parse_manifest(mod_entry: &mut ScannedMod, content: &str) {
    if let Some(name) = capture(r#"display_name\s*:\s*"([^"]+)""#, content) {
        mod_entry.name = name;
    }
    if let Some(version) = capture(r#"version\s*:\s*"([^"]+)""#, content) {
        mod_entry.version = version;
    }
    if let Some(description) = capture(r#"description\s*:\s*"([^"]+)""#, content) {
        mod_entry.description = description.chars().take(200).collect();
    }
    if let Ok(regex) = Regex::new(r#"category\[\]\s*:\s*"([^"]+)""#) {
        mod_entry.manifest_categories = regex
            .captures_iter(content)
            .map(|cap| cap[1].to_lowercase())
            .collect();
    }
}

fn rules_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let external = exe
            .parent()
            .unwrap_or(Path::new("."))
            .join("mod_rules.json");
        if external.exists() {
            return external;
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let bundled = cwd.join("src").join("mod_rules.json");
    if bundled.exists() {
        return bundled;
    }
    cwd.join("mod_rules.json")
}

fn load_user_rules() -> Vec<UserRule> {
    let Ok(raw) = fs::read_to_string(rules_path()) else {
        return Vec::new();
    };
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(overrides) = value.get("overrides").and_then(Value::as_array) else {
        return Vec::new();
    };
    overrides
        .iter()
        .filter_map(|entry| {
            let match_text = entry.get("match")?.as_str()?.trim();
            if match_text.is_empty() {
                return None;
            }
            let category_name = entry
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_uppercase();
            let category = match category_name.as_str() {
                "UTILITY" => 0,
                "GRAPHICS" => 1,
                "SOUND" => 2,
                "PHYSICS" => 3,
                "INTERFACE" => 4,
                "TUNING" => 5,
                "TRAFFIC" => 6,
                "CARGO" => 7,
                "TRAILERS" => 8,
                "TRUCKS" => 9,
                "MAP_FIXES" => 10,
                "MAPS" => 11,
                "MAP_ASSETS" => 12,
                "UNKNOWN" => 99,
                _ => return None,
            };
            let rank = entry.get("rank").and_then(Value::as_i64).unwrap_or(50) as i32;
            let note = entry
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let force_last = entry
                .get("force_last")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(UserRule {
                needle: mod_manager::normalize(match_text),
                category,
                rank,
                note,
                force_last,
            })
        })
        .collect()
}

fn resolve(mod_entry: &mut ScannedMod, rules: &[UserRule]) {
    let text = mod_entry.normalized_name();
    let mut generic_text = text.clone();
    generic_text.push(' ');
    generic_text.push_str(&mod_manager::normalize(
        &mod_entry.manifest_categories.join(" "),
    ));

    let resolved = rules
        .iter()
        .find(|rule| !rule.needle.is_empty() && text.contains(&rule.needle))
        .map(|rule| Resolved {
            category: rule.category,
            label: category_info(rule.category).0.to_string(),
            color: category_info(rule.category).1.to_string(),
            rank: rule.rank,
            note: rule.note.clone(),
            force_last: rule.force_last,
        })
        .or_else(|| {
            ORDER_RULES
                .iter()
                .find_map(|(pattern, category, rank, note, force_last)| {
                    Regex::new(pattern).ok().and_then(|regex| {
                        regex.is_match(&text).then(|| Resolved {
                            category: *category,
                            label: category_info(*category).0.to_string(),
                            color: category_info(*category).1.to_string(),
                            rank: *rank,
                            note: (*note).to_string(),
                            force_last: *force_last,
                        })
                    })
                })
        })
        .or_else(|| {
            CATEGORY_KEYWORDS.iter().find_map(|(category, keywords)| {
                keywords
                    .iter()
                    .find(|keyword| {
                        let needle = mod_manager::normalize(keyword);
                        !needle.is_empty() && generic_text.contains(&needle)
                    })
                    .map(|_| Resolved {
                        category: *category,
                        label: category_info(*category).0.to_string(),
                        color: category_info(*category).1.to_string(),
                        rank: 50,
                        note: String::new(),
                        force_last: false,
                    })
            })
        })
        .unwrap_or_else(|| Resolved {
            category: 99,
            label: "Неизвестно".to_string(),
            color: "#71717a".to_string(),
            rank: 80,
            note: "Категория не определена — проверьте вручную".to_string(),
            force_last: false,
        });

    mod_entry.category = resolved.category;
    mod_entry.category_label = resolved.label;
    mod_entry.category_color = resolved.color;
    mod_entry.rank = resolved.rank;
    mod_entry.rule_note = resolved.note;
    mod_entry.force_last = resolved.force_last;
}

fn finish(mut mod_entry: ScannedMod, rules: &[UserRule]) -> ScannedMod {
    resolve(&mut mod_entry, rules);
    mod_entry
}

fn parse_file(path: &Path, is_workshop: bool, rules: &[UserRule]) -> ScannedMod {
    let name = path
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let filename = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mod_entry = ScannedMod {
        name,
        filename,
        path: path.to_path_buf(),
        is_workshop,
        ..ScannedMod::default()
    };
    let (manifest, icon) = archive_meta(path);
    if let Some(manifest) = manifest {
        parse_manifest(&mut mod_entry, &manifest);
    }
    mod_entry.icon = icon.unwrap_or_default();
    finish(mod_entry, rules)
}

fn parse_folder(folder: &Path, is_workshop: bool, rules: &[UserRule]) -> Option<ScannedMod> {
    let manifest_path = folder.join("manifest.sii");
    let manifest = fs::read_to_string(manifest_path).ok()?;
    let name = folder
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mod_entry = ScannedMod {
        name: name.clone(),
        filename: name,
        path: folder.to_path_buf(),
        is_workshop,
        ..ScannedMod::default()
    };
    parse_manifest(&mut mod_entry, &manifest);
    mod_entry.icon = folder_icon(folder).unwrap_or_default();
    Some(finish(mod_entry, rules))
}

/// Workshop items often keep the readable `manifest.sii` and preview image
/// in a nested subfolder while the top level only has `latest.scs`.
fn workshop_meta(folder: &Path) -> (Option<String>, Option<Vec<u8>>) {
    fn visit(dir: &Path, depth: u8, manifest: &mut Option<String>, icon: &mut Option<Vec<u8>>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, depth + 1, manifest, icon);
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if name == "manifest.sii" && manifest.is_none() {
                *manifest = fs::read_to_string(&path).ok();
            }
            if icon.is_none()
                && (ICON_NAMES.iter().any(|wanted| name.ends_with(wanted))
                    || name.starts_with("icon_")
                    || name.starts_with("mod_image"))
            {
                *icon = fs::read(&path).ok();
            }
        }
    }
    let mut manifest = None;
    let mut icon = None;
    visit(folder, 0, &mut manifest, &mut icon);
    (manifest, icon)
}

fn parse_workshop(folder: &Path, rules: &[UserRule]) -> Option<ScannedMod> {
    let mut scs = Vec::new();
    let mut zip = Vec::new();
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            match path
                .extension()
                .and_then(|value| value.to_str())
                .map(str::to_lowercase)
                .as_deref()
            {
                Some("scs") => scs.push(path),
                Some("zip") => zip.push(path),
                _ => {}
            }
        }
    }
    scs.sort();
    zip.sort();
    let id = folder
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (meta, meta_icon) = workshop_meta(folder);
    let apply_meta = |entry: &mut ScannedMod| {
        if let Some(manifest) = &meta {
            parse_manifest(entry, manifest);
        }
        if let Some(icon) = &meta_icon {
            entry.icon = icon.clone();
        }
    };
    if !scs.is_empty() || !zip.is_empty() {
        let archives: Vec<PathBuf> = scs.into_iter().chain(zip).collect();
        let mut mod_entry = parse_file(&archives[0], true, rules);
        mod_entry.workshop_id = id.clone();
        mod_entry.aliases = archives
            .iter()
            .filter_map(|path| {
                path.file_name()
                    .map(|value| value.to_string_lossy().into_owned())
            })
            .collect();
        mod_entry.aliases.push(id);
        apply_meta(&mut mod_entry);
        return Some(mod_entry);
    }
    let mut mod_entry = parse_folder(folder, true, rules)?;
    mod_entry.workshop_id = id.clone();
    mod_entry.aliases.push(id);
    apply_meta(&mut mod_entry);
    Some(mod_entry)
}

/// Scan the local mod folder and Steam Workshop, in Python's order.
pub fn scan(docs: &Path, workshop: Option<&Path>) -> Vec<ScannedMod> {
    let rules = load_user_rules();
    let mut result = Vec::new();
    let local = docs.join("mod");
    if let Ok(entries) = fs::read_dir(local) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                if let Some(mod_entry) = parse_folder(&path, false, &rules) {
                    result.push(mod_entry);
                }
            } else if matches!(
                path.extension()
                    .and_then(|value| value.to_str())
                    .map(str::to_lowercase)
                    .as_deref(),
                Some("scs") | Some("zip")
            ) {
                result.push(parse_file(&path, false, &rules));
            }
        }
    }
    if let Some(workshop) = workshop.filter(|path| path.is_dir()) {
        if let Ok(entries) = fs::read_dir(workshop) {
            let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            paths.sort();
            for path in paths {
                if path.is_dir() {
                    if let Some(mod_entry) = parse_workshop(&path, &rules) {
                        result.push(mod_entry);
                    }
                }
            }
        }
    }
    result
}

fn key_aliases(key: &str) -> Vec<String> {
    let key = key.trim();
    let mut aliases = vec![key.to_string(), key.replace('\\', "/")];
    let slashed = key.replace('\\', "/");
    let base = slashed.rsplit('/').next().unwrap_or("");
    aliases.push(base.to_string());
    let parts: Vec<&str> = slashed.split('/').collect();
    if parts.len() >= 2 && parts[parts.len() - 2].chars().all(|c| c.is_ascii_digit()) {
        aliases.push(format!(
            "{}/{}",
            parts[parts.len() - 2],
            parts[parts.len() - 1]
        ));
        aliases.push(parts[parts.len() - 2].to_string());
    }
    if let Ok(regex) = Regex::new(r"(?:mod_workshop_package\.)?([0-9a-fA-F]{8,16})(?:\||$)") {
        if let Some(cap) = regex.captures(key) {
            if let Ok(number) = u64::from_str_radix(&cap[1], 16) {
                aliases.push(number.to_string());
            }
            aliases.push(cap[1].to_lowercase());
        }
    }
    if let Some((_, tail)) = key.split_once('|') {
        aliases.push(tail.trim().to_string());
    }
    let mut seen = HashSet::new();
    aliases.retain(|alias| !alias.is_empty() && seen.insert(alias.clone()));
    aliases
}

fn mod_aliases(mod_entry: &ScannedMod) -> Vec<String> {
    let mut aliases = vec![mod_entry.filename.clone(), mod_entry.name.clone()];
    if mod_entry.is_workshop && !mod_entry.workshop_id.is_empty() {
        aliases.push(mod_entry.workshop_id.clone());
        aliases.push(format!("{}/{}", mod_entry.workshop_id, mod_entry.filename));
    }
    aliases.extend(mod_entry.aliases.iter().cloned());
    let mut seen = HashSet::new();
    aliases.retain(|alias| !alias.is_empty() && seen.insert(alias.clone()));
    aliases
}

/// Match installed mods against exact `active_mods[]` strings and sort by the
/// real in-game load order.  Returns the original profile keys.
pub fn apply_profile_order(
    mods: &mut Vec<ScannedMod>,
    profile: &Path,
) -> Result<Vec<String>, String> {
    let sii = profile.join("profile.sii");
    if !sii.exists() {
        return Err("profile.sii не найден".to_string());
    }
    let raw = fs::read(&sii).map_err(|err| err.to_string())?;
    let (content, _) = crate::sii_binary::decode_sii(&raw).map_err(|err| err.to_string())?;
    let regex = Regex::new(r#"active_mods\[\d+\]\s*:\s*"([^"]+)""#).unwrap();
    let active: Vec<String> = regex
        .captures_iter(&content)
        .map(|cap| cap[1].to_string())
        .collect();

    let mut index: HashMap<String, usize> = HashMap::new();
    for (position, key) in active.iter().enumerate() {
        for alias in key_aliases(key) {
            index.entry(alias).or_insert(position);
        }
    }
    for mod_entry in mods.iter_mut() {
        let found = mod_aliases(mod_entry)
            .iter()
            .filter_map(|alias| index.get(alias).copied())
            .min();
        match found {
            Some(position) => {
                mod_entry.active = true;
                mod_entry.load_order = position;
                mod_entry.profile_key = active[position].clone();
                // Workshop keys carry the human-readable title after `|`.
                // Use it when the scan only found a bare archive name like
                // `latest.scs` and the manifest itself has no display_name.
                if let Some((_, readable)) = active[position].split_once('|') {
                    let readable = readable.trim();
                    if !readable.is_empty()
                        && (mod_entry.name.len() < 20 || !mod_entry.name.contains(' '))
                    {
                        mod_entry.name = readable.to_string();
                    }
                }
            }
            None => {
                mod_entry.active = false;
                mod_entry.load_order = 9999;
            }
        }
    }
    mods.sort_by(|a, b| {
        a.load_order
            .cmp(&b.load_order)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(active)
}

fn connector_targets(mod_entry: &ScannedMod) -> Vec<&'static str> {
    let text = mod_entry.normalized_name();
    MAP_TARGET_TOKENS
        .iter()
        .copied()
        .filter(|token| text.contains(token))
        .collect()
}

/// Python `ModManager._place_connectors`: move connectors just above the map
/// they patch without changing the relative order of everything else.
pub fn place_connectors(active: &mut Vec<ScannedMod>) {
    let maps: Vec<String> = active
        .iter()
        .filter(|entry| entry.category == 11 || entry.category == 12)
        .map(|entry| entry.normalized_name())
        .collect();
    let connectors: Vec<usize> = active
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.category == 10)
        .map(|(index, _)| index)
        .collect();
    for position in connectors {
        if position >= active.len() {
            continue;
        }
        let targets = connector_targets(&active[position]);
        let target = targets
            .iter()
            .find_map(|token| maps.iter().position(|map_name| map_name.contains(token)));
        match target {
            Some(map_index) => {
                let connector = active.remove(position);
                let insert_at = if map_index >= position {
                    map_index.saturating_sub(1)
                } else {
                    map_index
                };
                active.insert(insert_at.min(active.len()), connector);
            }
            None => {
                active[position].rule_note =
                    "Коннектор без целевой карты — проверьте, нужна ли карта".to_string();
            }
        }
    }
}

/// Populate Python's `conflict_reason` and `conflict_with` for active mods.
pub fn check_conflicts(mods: &mut [ScannedMod]) {
    for mod_entry in mods.iter_mut() {
        mod_entry.conflict_reason.clear();
        mod_entry.conflict_with.clear();
    }
    let active: Vec<usize> = mods
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.active)
        .map(|(index, _)| index)
        .collect();
    let mut flags: Vec<(usize, String, Vec<String>)> = Vec::new();

    let physics: Vec<usize> = active
        .iter()
        .copied()
        .filter(|index| mods[*index].category == 3)
        .collect();
    if physics.len() > 1 {
        let others: Vec<String> = physics
            .iter()
            .map(|index| mods[*index].name.clone())
            .collect();
        for index in physics {
            flags.push((
                index,
                "Несколько модов физики — оставьте один".to_string(),
                others.clone(),
            ));
        }
    }

    let suites: Vec<usize> = active
        .iter()
        .copied()
        .filter(|index| {
            let text = mods[*index].normalized_name();
            FULL_GRAPHICS_SUITES
                .iter()
                .any(|token| text.contains(token))
        })
        .collect();
    if suites.len() > 1 {
        let others: Vec<String> = suites
            .iter()
            .map(|index| mods[*index].name.clone())
            .collect();
        for index in suites {
            flags.push((
                index,
                "Несколько графических наборов — оставьте один".to_string(),
                others.clone(),
            ));
        }
    }

    for (position, index) in active.iter().enumerate() {
        if mods[*index].category != 10 {
            continue;
        }
        let targets = connector_targets(&mods[*index]);
        if targets.is_empty() {
            continue;
        }
        if let Some(other) = active.iter().take(position).copied().find(|other| {
            (mods[*other].category == 11 || mods[*other].category == 12) && {
                let text = mods[*other].normalized_name();
                targets.iter().any(|token| text.contains(token))
            }
        }) {
            flags.push((
                *index,
                "Коннектор должен быть ВЫШЕ карты, которую патчит".to_string(),
                vec![mods[other].name.clone()],
            ));
        }
    }

    for (index, reason, others) in flags {
        let mod_entry = &mut mods[index];
        if !mod_entry.conflict_reason.contains(&reason) {
            mod_entry.conflict_reason = if mod_entry.conflict_reason.is_empty() {
                reason
            } else {
                format!("{}; {}", mod_entry.conflict_reason, reason)
            };
        }
        for other in others {
            if other != mod_entry.name && !mod_entry.conflict_with.contains(&other) {
                mod_entry.conflict_with.push(other);
            }
        }
    }
}

/// Python `ModManager.auto_sort()`.
pub fn auto_sort(mods: &mut Vec<ScannedMod>) {
    let mut active: Vec<ScannedMod> = mods.iter().filter(|entry| entry.active).cloned().collect();
    let mut inactive: Vec<ScannedMod> =
        mods.iter().filter(|entry| !entry.active).cloned().collect();
    active.sort_by(|a, b| {
        (a.force_last as u8, a.category, a.rank, a.normalized_name()).cmp(&(
            b.force_last as u8,
            b.category,
            b.rank,
            b.normalized_name(),
        ))
    });
    place_connectors(&mut active);
    for (index, mod_entry) in active.iter_mut().enumerate() {
        mod_entry.load_order = index;
    }
    for mod_entry in inactive.iter_mut() {
        mod_entry.load_order = 9999;
    }
    active.append(&mut inactive);
    *mods = active;
    check_conflicts(mods);
}

/// Save the displayed order while preserving every unrecognised profile key.
pub fn save_order(
    profile: &Path,
    mods: &[ScannedMod],
    original: &[String],
) -> Result<String, String> {
    let display_keys: Vec<String> = mods
        .iter()
        .filter(|entry| entry.active)
        .map(|entry| {
            if !entry.profile_key.is_empty() {
                entry.profile_key.clone()
            } else if entry.is_workshop && !entry.workshop_id.is_empty() {
                format!("workshop/{}/{}", entry.workshop_id, entry.filename)
            } else {
                format!("mod/{}", entry.filename)
            }
        })
        .collect();
    save_keys(profile, &display_keys, original)
}

/// Rewrite `active_mods` from already-resolved keys, appending every original
/// key the UI could not recognise so no user entry is ever deleted.
pub fn save_keys(
    profile: &Path,
    display_keys: &[String],
    original: &[String],
) -> Result<String, String> {
    let _guard = ORDER_WRITE_LOCK
        .lock()
        .map_err(|err| format!("Блокировка записи недоступна: {err}"))?;
    let sii = profile.join("profile.sii");
    if !sii.exists() {
        return Err("profile.sii не найден".to_string());
    }
    let raw = fs::read(&sii).map_err(|err| err.to_string())?;
    let (content, _) = crate::sii_binary::decode_sii(&raw).map_err(|err| err.to_string())?;

    let mut new_keys: Vec<String> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for key in display_keys {
        if used.insert(key.clone()) {
            new_keys.push(key.clone());
        }
    }
    for key in original {
        if used.insert(key.clone()) {
            new_keys.push(key.clone());
        }
    }

    let header = Regex::new(r"active_mods\s*:\s*\d+\s*$").unwrap();
    let item = Regex::new(r"active_mods\[\d+\]\s*:").unwrap();
    let block: Vec<String> = std::iter::once(format!(" active_mods: {}", new_keys.len()))
        .chain(
            new_keys
                .iter()
                .enumerate()
                .map(|(index, key)| format!(" active_mods[{index}]: \"{key}\"")),
        )
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut inserted = false;
    for line in content.lines() {
        if header.is_match(line.trim()) {
            out.extend(block.iter().cloned());
            inserted = true;
            continue;
        }
        if item.is_match(line.trim()) {
            continue;
        }
        out.push(line.to_string());
    }
    if !inserted {
        let close = out
            .iter()
            .rposition(|line| line.trim() == "}")
            .unwrap_or(out.len());
        out.splice(close..close, block.iter().cloned());
    }
    let edited = format!("{}\n", out.join("\n"));
    crate::save_manager::validate_save_edit(&content, &edited)?;
    let backup = crate::save_manager::backup_first_write(&sii, &edited, "before-mods")?;
    let backup_name = backup
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "profile.sii.bak".to_string());
    Ok(format!(
        "Порядок сохранён: {} активных модов. Бэкап: {}",
        new_keys.len(),
        backup_name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ets2_mod_order_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_mod(name: &str, category: u8, active: bool) -> ScannedMod {
        let (label, color) = category_info(category);
        ScannedMod {
            name: name.to_string(),
            filename: format!("{name}.scs"),
            category,
            category_label: label.to_string(),
            category_color: color.to_string(),
            active,
            rank: 50,
            ..ScannedMod::default()
        }
    }

    #[test]
    fn exact_rules_override_generic_map_keywords() {
        let mut accessory = make_mod("promods-accessories", 99, true);
        resolve(&mut accessory, &[]);
        assert_eq!(accessory.category, 5);
        assert_eq!(accessory.rule_note, "Аксессуарный пак ProMods — выше карт");

        let mut def = make_mod("ProMods DEF", 99, true);
        resolve(&mut def, &[]);
        assert_eq!(def.category, 11);
        assert_eq!(def.rank, 0);
        assert_eq!(def.rule_note, "ProMods DEF — первый файл карты");

        let mut unknown = make_mod("My Mystery Package", 99, true);
        resolve(&mut unknown, &[]);
        assert_eq!(unknown.category, 99);
        assert_eq!(
            unknown.rule_note,
            "Категория не определена — проверьте вручную"
        );
    }

    #[test]
    fn profile_order_preserves_exact_keys() {
        let dir = temp_dir("profile_order");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(
            profile.join("profile.sii"),
            "SiiNunit\n{\n active_mods: 2\n active_mods[0]: \"workshop/123/ProMods Map.scs\"\n active_mods[1]: \"mod/keep-me.scs\"\n}\n",
        )
        .unwrap();
        let mut mods = vec![make_mod("ProMods Map", 11, false)];
        mods[0].filename = "ProMods Map.scs".to_string();
        mods[0].is_workshop = true;
        mods[0].workshop_id = "123".to_string();
        let original = apply_profile_order(&mut mods, &profile).unwrap();
        assert_eq!(original.len(), 2);
        assert!(mods[0].active);
        assert_eq!(mods[0].profile_key, "workshop/123/ProMods Map.scs");

        let message = save_order(&profile, &mods, &original).unwrap();
        assert!(message.contains("Порядок сохранён: 2 активных модов"));
        let saved = fs::read_to_string(profile.join("profile.sii")).unwrap();
        assert!(saved.contains("active_mods[0]: \"workshop/123/ProMods Map.scs\""));
        assert!(saved.contains("active_mods[1]: \"mod/keep-me.scs\""));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workshop_manifest_and_icon_win_over_archive_filename() {
        let dir = temp_dir("workshop_meta");
        let docs = dir.join("docs");
        let local = docs.join("mod");
        fs::create_dir_all(&local).unwrap();
        let item = dir.join("workshop").join("123456");
        let nested = item.join("info");
        fs::create_dir_all(&nested).unwrap();
        fs::write(item.join("latest.scs"), b"not a real archive").unwrap();
        fs::write(
            nested.join("manifest.sii"),
            "SiiNunit\n{\n display_name: \"Proper Mod Name\"\n version: \"1.2\"\n}\n",
        )
        .unwrap();
        fs::write(nested.join("mod_image.jpg"), b"fake-jpeg").unwrap();

        let mods = scan(&docs, Some(&dir.join("workshop")));
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].name, "Proper Mod Name");
        assert_eq!(mods[0].version, "1.2");
        assert_eq!(mods[0].icon, b"fake-jpeg");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn auto_sort_places_connector_above_its_map() {
        let mut mods = vec![
            make_mod("ProMods Map", 11, true),
            make_mod("Promods Connector", 10, true),
        ];
        auto_sort(&mut mods);
        assert_eq!(mods[0].name, "Promods Connector");
        assert_eq!(mods[1].name, "ProMods Map");
        assert!(mods[0].conflict_reason.is_empty());
        assert!(mods[1].conflict_reason.is_empty());

        let mut broken = vec![
            make_mod("ProMods Map", 11, true),
            make_mod("Promods Connector", 10, true),
        ];
        check_conflicts(&mut broken);
        assert_eq!(
            broken[1].conflict_reason,
            "Коннектор должен быть ВЫШЕ карты, которую патчит"
        );
        assert_eq!(broken[1].conflict_with, vec!["ProMods Map".to_string()]);
    }
}
