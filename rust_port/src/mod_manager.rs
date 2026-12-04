//! Profile/mod list helpers ported from `src/save_manager.py`,
//! `src/mod_manager.py` and `src/save_tools.py`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Minimal representation of one installed mod.
pub struct ModEntry {
    pub path: PathBuf,
    pub name: String,
    pub enabled: bool,
}

/// Lowercase and turn every separator into a single space (`ModManager.normalize`).
pub fn normalize(text: &str) -> String {
    let separators = Regex::new(r"[\W_]+").unwrap();
    let whitespace = Regex::new(r"\s+").unwrap();
    whitespace
        .replace_all(&separators.replace_all(&text.to_lowercase(), " "), " ")
        .trim()
        .to_string()
}

/// Turn SII `\xNN` byte escapes into readable UTF-8 text (`_decode_sii_string`).
pub fn decode_sii_string(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if next == 'x' && i + 3 < chars.len() {
                let hex: String = chars[i + 2..i + 4].iter().collect();
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    out.push(byte);
                    i += 4;
                    continue;
                }
            }
            let simple = match next {
                'n' => Some(b'\n'),
                'r' => Some(b'\r'),
                't' => Some(b'\t'),
                '"' => Some(b'"'),
                '\\' => Some(b'\\'),
                _ => None,
            };
            if let Some(byte) = simple {
                out.push(byte);
                i += 2;
                continue;
            }
        }
        let mut buffer = [0u8; 4];
        out.extend_from_slice(chars[i].encode_utf8(&mut buffer).as_bytes());
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    // Python reads profile.sii through decode_sii_file(), which also handles
    // encrypted-text and binary SII.  A lossy fallback keeps older tests
    // working with plain fixture files.
    if let Ok((text, _)) = crate::sii_binary::decode_sii(&bytes) {
        return Some(text);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn profile_name(profile_dir: &Path) -> Option<String> {
    let text = read_text(&profile_dir.join("profile.sii"))?;
    let pattern = Regex::new(r#"profile_name:\s*"([^"]+)""#).unwrap();
    pattern
        .captures(&text)
        .map(|cap| decode_sii_string(&cap[1]))
}

/// All profile roots known to `SaveManager._profile_roots`.
fn profile_roots(docs: &Path) -> Vec<PathBuf> {
    let mut roots = vec![docs.join("profiles"), docs.join("steam_profiles")];
    if let Ok(entries) = fs::read_dir(docs) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path
                    .file_name()
                    .map(|name| name.to_string_lossy().starts_with("steam_profiles"))
                    .unwrap_or(false)
            {
                roots.push(path);
            }
        }
    }
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .filter(|root| root.exists())
        .filter(|root| seen.insert(root.file_name().map(|n| n.to_string_lossy().into_owned())))
        .collect()
}

/// Resolve a selected profile id to its real root.  Steam profiles live in
/// `steam_profiles*` folders, not always in `profiles/`.
pub fn profile_dir(docs: &Path, id: &str) -> PathBuf {
    let candidate = docs.join("profiles").join(id);
    if candidate.exists() {
        return candidate;
    }
    profile_roots(docs)
        .into_iter()
        .map(|root| root.join(id))
        .find(|path| path.exists())
        .unwrap_or(candidate)
}

/// `(folder_id, display_name)` for every game profile folder.
pub fn get_profiles(docs: Option<&Path>) -> Vec<(String, String)> {
    let Some(docs) = docs else {
        return Vec::new();
    };
    let mut result = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for root in profile_roots(docs) {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        dirs.sort();
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let Some(id) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            if !(dir.join("profile.sii").exists() || dir.join("save").exists()) {
                continue;
            }
            let display = profile_name(&dir)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| id.clone());
            result.push((id, display));
        }
    }
    result
}

/// `active_mods` entries from a profile's `profile.sii`, in load order.
pub fn active_mods(profile: &Path) -> Vec<String> {
    let Some(text) = read_text(&profile.join("profile.sii")) else {
        return Vec::new();
    };
    let pattern = Regex::new(r#"active_mods\[\d+\]\s*:\s*"([^"]+)""#).unwrap();
    pattern
        .captures_iter(&text)
        .map(|cap| cap[1].to_string())
        .collect()
}

/// Replace the `active_mods` block with exactly `mods`, after a unique backup.
pub fn set_active_mods(profile: &Path, mods: &[String]) -> Result<(), String> {
    let sii = profile.join("profile.sii");
    if !sii.exists() {
        return Err("profile.sii не найден".to_string());
    }
    let content = read_text(&sii).ok_or_else(|| "Ошибка чтения profile.sii".to_string())?;
    let header = Regex::new(r"^\s*active_mods\s*:\s*\d+\s*$").unwrap();
    let item = Regex::new(r"^\s*active_mods\[\d+\]\s*:").unwrap();

    let block: Vec<String> = std::iter::once(format!(" active_mods: {}", mods.len()))
        .chain(
            mods.iter()
                .enumerate()
                .map(|(index, key)| format!(" active_mods[{index}]: \"{key}\"")),
        )
        .collect();

    let mut out: Vec<String> = Vec::new();
    let mut inserted = false;
    for line in content.lines() {
        if header.is_match(line) {
            out.extend(block.iter().cloned());
            inserted = true;
            continue;
        }
        if item.is_match(line) {
            continue;
        }
        out.push(line.to_string());
    }
    if !inserted {
        let close = out
            .iter()
            .rposition(|line| line.trim() == "}")
            .map(|index| index + 1)
            .unwrap_or(out.len());
        out.splice(close..close, block.iter().cloned());
    }

    let edited = format!("{}\n", out.join("\n"));
    crate::save_manager::backup_first_write(&sii, &edited, "before-mods")?;
    Ok(())
}

const MAP_TARGET_TOKENS: [&str; 15] = [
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
    "map",
];
const PHYSICS_TOKENS: [&str; 5] = ["physics", "suspension", "brake", "handling", "cabin motion"];
const GRAPHICS_SUITES: [&str; 4] = ["png", "jbx", "rbwg", "realistic brutal graphics"];
const CONNECTOR_TOKENS: [&str; 5] = ["connector", "connection", "fix", "patch", "compatibility"];

/// Order conflicts as `(mod name, reason)` pairs, mirroring `_check_conflicts`.
pub fn detect_conflicts(mods: &[String]) -> Vec<(String, String)> {
    let names: Vec<String> = mods.iter().map(|name| normalize(name)).collect();
    let mut result: Vec<(String, String)> = Vec::new();

    let flag = |index: usize, reason: &str, result: &mut Vec<(String, String)>| {
        let entry = (mods[index].clone(), reason.to_string());
        if !result.contains(&entry) {
            result.push(entry);
        }
    };

    let physics: Vec<usize> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| PHYSICS_TOKENS.iter().any(|token| name.contains(token)))
        .map(|(index, _)| index)
        .collect();
    if physics.len() > 1 {
        for index in physics {
            flag(index, "Несколько модов физики — оставьте один", &mut result);
        }
    }

    let suites: Vec<usize> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| GRAPHICS_SUITES.iter().any(|token| name.contains(token)))
        .map(|(index, _)| index)
        .collect();
    if suites.len() > 1 {
        for index in suites {
            flag(
                index,
                "Несколько графических наборов — оставьте один",
                &mut result,
            );
        }
    }

    for (index, name) in names.iter().enumerate() {
        let is_connector = CONNECTOR_TOKENS.iter().any(|token| name.contains(token))
            && MAP_TARGET_TOKENS.iter().any(|token| name.contains(token));
        if !is_connector {
            continue;
        }
        let targets: Vec<&str> = MAP_TARGET_TOKENS
            .iter()
            .copied()
            .filter(|token| name.contains(token))
            .collect();
        for earlier in names.iter().take(index) {
            let is_map = MAP_TARGET_TOKENS
                .iter()
                .any(|token| earlier.contains(token));
            if is_map && targets.iter().any(|token| earlier.contains(token)) {
                flag(
                    index,
                    "Коннектор должен быть ВЫШЕ карты, которую патчит",
                    &mut result,
                );
                break;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ets2_mods_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const PROFILE: &str = "SiiNunit\n{\n active_mods: 1\n active_mods[0]: \"mod/old.scs\"\n}\n";

    #[test]
    fn get_profiles_reads_display_names_and_profile_roots() {
        let dir = temp_dir("profiles");
        let docs = dir.join("docs");
        let p1 = docs.join("profiles").join("p1");
        fs::create_dir_all(&p1).unwrap();
        fs::write(
            p1.join("profile.sii"),
            "SiiNunit\n{\n profile_name: \"Player One\"\n}\n",
        )
        .unwrap();
        let p2 = docs.join("steam_profiles").join("p2");
        fs::create_dir_all(p2.join("save")).unwrap();
        fs::create_dir_all(docs.join("other").join("not-a-profile")).unwrap();

        let profiles = get_profiles(Some(&docs));
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0], ("p1".to_string(), "Player One".to_string()));
        assert_eq!(profiles[1], ("p2".to_string(), "p2".to_string()));
        assert!(get_profiles(None).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn active_mods_round_trip_uses_a_backup() {
        let dir = temp_dir("active");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("profile.sii"), PROFILE).unwrap();
        assert_eq!(active_mods(&profile), vec!["mod/old.scs".to_string()]);

        let wanted = vec!["mod/a.scs".to_string(), "workshop/123/b.scs".to_string()];
        set_active_mods(&profile, &wanted).unwrap();
        assert_eq!(active_mods(&profile), wanted);

        let backups: Vec<PathBuf> = fs::read_dir(&profile)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(".bak"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), PROFILE);
        let edited = fs::read_to_string(profile.join("profile.sii")).unwrap();
        assert!(edited.contains("active_mods: 2"));
        assert!(edited.contains(" active_mods[1]: \"workshop/123/b.scs\""));

        assert!(set_active_mods(&dir.join("missing-profile"), &wanted).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_active_mods_inserts_block_when_header_is_missing() {
        let dir = temp_dir("insert");
        let profile = dir.join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("profile.sii"), "SiiNunit\n{\n}\n").unwrap();
        set_active_mods(&profile, &["mod/only.scs".to_string()]).unwrap();
        assert_eq!(active_mods(&profile), vec!["mod/only.scs".to_string()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detect_conflicts_flags_duplicate_physics_and_graphics() {
        let physics = vec!["Truck Physics".to_string(), "Suspension Tuning".to_string()];
        let conflicts = detect_conflicts(&physics);
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts
            .iter()
            .all(|(_, reason)| reason.contains("физики")));

        let graphics = vec!["PNG Graphics".to_string(), "JBX Weather".to_string()];
        let conflicts = detect_conflicts(&graphics);
        assert_eq!(conflicts.len(), 2);
        assert!(conflicts
            .iter()
            .all(|(_, reason)| reason.contains("графических")));

        assert!(detect_conflicts(&[]).is_empty());
        assert!(
            detect_conflicts(&["Economy Mod".to_string(), "Sound Pack".to_string()]).is_empty()
        );
    }

    #[test]
    fn detect_conflicts_flags_a_connector_below_its_map() {
        let ordered = vec!["Promods Connector".to_string(), "ProMods Map".to_string()];
        assert!(detect_conflicts(&ordered).is_empty());

        let broken = vec!["ProMods Map".to_string(), "Promods Connector".to_string()];
        let conflicts = detect_conflicts(&broken);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].0, "Promods Connector");
        assert!(conflicts[0].1.contains("ВЫШЕ"));
    }

    #[test]
    fn mod_entry_and_normalize_behave() {
        let dir = temp_dir("entry");
        let path = dir.join("my_mod-v2.scs");
        let entry = ModEntry {
            path: path.clone(),
            name: "my_mod-v2".to_string(),
            enabled: true,
        };
        assert_eq!(entry.path, path);
        assert!(entry.enabled);
        assert_eq!(
            normalize("Real_Company's - Mod 2.0"),
            "real company s mod 2 0"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
