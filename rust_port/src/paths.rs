//! Game installation / documents path detection, ported from the path helpers
//! in `src/mod_manager.py` and `src/history_store.py`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::Value;

/// Result of a cheap "is this game actually present?" check.
pub struct GameInfo {
    pub game: String,
    /// `installed`, `documents` or `missing`.
    pub state: String,
    pub docs: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    /// Steam root of the detected installation (when one was found).
    pub steam: Option<PathBuf>,
    /// Human-readable status note, mirroring Python's `GameAvailability.note`.
    pub error: String,
}

struct GameMeta {
    steam_dir: &'static str,
    exe: &'static str,
    docs: &'static str,
    app_id: &'static str,
}

fn meta(game: &str) -> GameMeta {
    if game == "ats" {
        GameMeta {
            steam_dir: "American Truck Simulator",
            exe: "amtrucks.exe",
            docs: "American Truck Simulator",
            app_id: "270880",
        }
    } else {
        GameMeta {
            steam_dir: "Euro Truck Simulator 2",
            exe: "ets2.exe",
            docs: "Euro Truck Simulator 2",
            app_id: "227300",
        }
    }
}

/// Known Steam folders, including extra libraries from `libraryfolders.vdf`
/// and Steam installed on a removable drive.
fn steam_library_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![
        PathBuf::from("C:/Program Files (x86)/Steam"),
        PathBuf::from("C:/Program Files/Steam"),
    ];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Steam"));
    }

    // A Steam library can live on any mounted drive, including a flash drive.
    // Check every drive root and the usual one-level nesting without following
    // symlinks or walking the whole disk.
    for letter in b'A'..=b'Z' {
        let drive = PathBuf::from(format!("{}:/", letter as char));
        if !drive.is_dir() {
            continue;
        }
        roots.push(drive.clone());
        roots.push(drive.join("Steam"));
        roots.push(drive.join("SteamLibrary"));
        roots.push(drive.join("Program Files").join("Steam"));
        roots.push(drive.join("Program Files (x86)").join("Steam"));
        if let Ok(entries) = fs::read_dir(&drive) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if matches!(
                    name.as_str(),
                    "windows" | "programdata" | "$recycle.bin" | "system volume information"
                ) {
                    continue;
                }
                roots.push(path.clone());
                if path.join("steamapps").is_dir() {
                    continue;
                }
                if let Ok(children) = fs::read_dir(&path) {
                    for child in children.flatten() {
                        let child = child.path();
                        if child.join("steamapps").is_dir() {
                            roots.push(child);
                        }
                    }
                }
            }
        }
    }

    let pattern = Regex::new(r#""path"\s+"([^"]+)""#).expect("libraryfolders regex");
    let discovered: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| {
            let vdf = root.join("steamapps").join("libraryfolders.vdf");
            let bytes = fs::read(&vdf).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            Some(
                pattern
                    .captures_iter(&text)
                    .map(|cap| PathBuf::from(cap[1].replace("\\\\", "\\")))
                    .filter(|candidate| candidate.exists())
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect();
    roots.extend(discovered);

    let mut seen: HashSet<String> = HashSet::new();
    roots
        .into_iter()
        .filter(|root| {
            let key = root.to_string_lossy().to_lowercase();
            seen.insert(key)
        })
        .collect()
}

/// Detect game installation and documents, tolerating missing paths.
pub fn detect_game(game: &str, docs_override: Option<PathBuf>) -> GameInfo {
    let info = meta(game);
    let mut exe: Option<PathBuf> = None;
    let mut steam: Option<PathBuf> = None;

    for root in steam_library_roots() {
        let candidate = root
            .join("steamapps")
            .join("common")
            .join(info.steam_dir)
            .join("bin")
            .join("win_x64")
            .join(info.exe);
        if candidate.is_file() {
            exe = Some(candidate);
            steam = Some(root);
            break;
        }
        let acf = root
            .join("steamapps")
            .join(format!("appmanifest_{}.acf", info.app_id));
        if acf.is_file() && steam.is_none() {
            steam = Some(root);
        }
    }

    let docs = match docs_override {
        Some(path) => path.exists().then_some(path),
        None => dirs::home_dir()
            .map(|home| {
                vec![
                    home.join("Documents").join(info.docs),
                    home.join("OneDrive").join("Documents").join(info.docs),
                ]
            })
            .unwrap_or_default()
            .into_iter()
            .find(|candidate| candidate.exists()),
    };

    let (state, error) = if exe.is_some() || steam.is_some() {
        ("installed", "Игра установлена в Steam")
    } else if docs.is_some() {
        (
            "documents",
            "Игра не найдена, но документы и сохранения доступны",
        )
    } else {
        ("missing", "Игра и документы не найдены")
    };

    GameInfo {
        game: game.to_string(),
        state: state.to_string(),
        docs,
        exe,
        steam,
        error: error.to_string(),
    }
}

/// Executable path for a game inside a known Steam root (`game_exe_path`).
pub fn game_exe(game: &str, steam: Option<&Path>) -> Option<PathBuf> {
    let info = meta(game);
    let root = steam?;
    let exe = root
        .join("steamapps")
        .join("common")
        .join(info.steam_dir)
        .join("bin")
        .join("win_x64")
        .join(info.exe);
    exe.exists().then_some(exe)
}

/// Existing recent save paths from `settings["recent_saves"]`.
///
/// Entries are objects with `path` and optional `game`; entries for another
/// game and paths that no longer exist are skipped (`recent_save_paths`).
pub fn recent_save_paths(settings: &Value, game: &str) -> Vec<PathBuf> {
    let Some(items) = settings.get("recent_saves").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for item in items {
        let Some(entry) = item.as_object() else {
            continue;
        };
        if let Some(value) = entry.get("game") {
            if !value.is_null() && value.as_str() != Some(game) {
                continue;
            }
        }
        let Some(path) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(path);
        if candidate.exists() {
            result.push(candidate);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "ets2_paths_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detect_game_missing_paths_does_not_panic() {
        let dir = temp_dir("missing");
        let missing = dir.join("does-not-exist");
        for game in ["ets2", "ats", "unknown-game"] {
            let info = detect_game(game, Some(missing.clone()));
            assert_eq!(info.game, game);
            assert!(["installed", "documents", "missing"].contains(&info.state.as_str()));
            assert_eq!(
                info.docs, None,
                "a nonexistent override must not become docs"
            );
            assert!(!info.error.is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detect_game_accepts_existing_docs_override() {
        let dir = temp_dir("docs");
        let info = detect_game("ets2", Some(dir.clone()));
        assert_eq!(info.docs.as_deref(), Some(dir.as_path()));
        assert!(info.state == "installed" || info.state == "documents");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn game_exe_requires_a_real_file_and_uses_game_names() {
        assert_eq!(game_exe("ets2", None), None);
        let dir = temp_dir("exe");
        assert_eq!(game_exe("ets2", Some(&dir)), None);
        let exe = dir
            .join("steamapps")
            .join("common")
            .join("Euro Truck Simulator 2")
            .join("bin")
            .join("win_x64")
            .join("ets2.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fake").unwrap();
        assert_eq!(game_exe("ets2", Some(&dir)), Some(exe.clone()));
        assert_eq!(game_exe("ats", Some(&dir)), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recent_save_paths_filters_game_and_missing_files() {
        let dir = temp_dir("recent");
        let live = dir.join("game.sii");
        fs::write(&live, "SiiNunit\n}\n").unwrap();
        let settings = json!({
            "recent_saves": [
                {"path": live.to_string_lossy(), "game": "ets2"},
                {"path": live.to_string_lossy(), "game": "ats"},
                {"path": dir.join("gone.sii").to_string_lossy(), "game": "ets2"},
                {"path": live.to_string_lossy()},
                "not an object",
                {"game": "ets2"}
            ]
        });
        let paths = recent_save_paths(&settings, "ets2");
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], live);
        assert_eq!(paths[1], live);
        assert!(recent_save_paths(&json!({}), "ets2").is_empty());
        assert!(recent_save_paths(&json!({"recent_saves": "bad"}), "ets2").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
