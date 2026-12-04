//! SCS in-game plugin DLL manager, ported from `src/plugin_manager.py`.
//!
//! The game loads every `*.dll` from `bin/win_x64/plugins` at startup.  Adding
//! `.disabled` to a file name turns a plugin off reversibly — no file is ever
//! deleted.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const DISABLED_SUFFIX: &str = ".disabled";

/// One plugin DLL (enabled or renamed to `*.dll.disabled`).
#[derive(Clone)]
pub struct GamePlugin {
    pub path: PathBuf,
    /// Display name, i.e. the file name without `.dll` / `.dll.disabled`.
    pub name: String,
    pub enabled: bool,
    pub size: u64,
    /// Modification time in seconds since the Unix epoch (Python `st_mtime`).
    pub modified: f64,
}

/// Scan a plugins directory (auto-detected when `None`) and return Python's
/// `PluginManager.last_error` alongside the entries.
pub fn scan_with_error(plugins_dir: Option<&Path>) -> (Vec<GamePlugin>, String) {
    let dir = match plugins_dir {
        Some(path) => path.to_path_buf(),
        None => match detect_dir("ets2") {
            Some(path) => path,
            None => return (Vec::new(), "Папка плагинов не найдена".to_string()),
        },
    };
    if !dir.is_dir() {
        return (Vec::new(), "Папка плагинов не найдена".to_string());
    }

    let mut result = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) => return (Vec::new(), format!("Нет доступа к папке плагинов: {err}")),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name() else {
            continue;
        };
        let name = file_name.to_string_lossy().into_owned();
        let lowered = name.to_lowercase();
        let (display, enabled) = if lowered.ends_with(".dll") {
            (name[..name.len() - 4].to_string(), true)
        } else if lowered.ends_with(".dll.disabled") {
            (name[..name.len() - 13].to_string(), false)
        } else {
            continue;
        };
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0);
        result.push(GamePlugin {
            path,
            name: display,
            enabled,
            size: metadata.len(),
            modified,
        });
    }
    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then((!a.enabled).cmp(&!b.enabled))
    });
    (result, String::new())
}

/// Scan without surfacing the last error (convenience for tests/callers that
/// only need the entries).
pub fn scan(plugins_dir: Option<&Path>) -> Vec<GamePlugin> {
    scan_with_error(plugins_dir).0
}

/// Enable or disable one plugin by renaming it.  Never deletes a file.
pub fn toggle(plugin: &GamePlugin) -> Result<String, String> {
    let source = &plugin.path;
    let Some(parent) = source.parent() else {
        return Err("Папка плагинов не найдена".to_string());
    };
    if !parent.is_dir() {
        return Err("Папка плагинов не найдена".to_string());
    }
    let file_name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    let (target_name, action) = if plugin.enabled {
        (format!("{file_name}{DISABLED_SUFFIX}"), "выключен")
    } else {
        let base = file_name.len().saturating_sub(13);
        (format!("{}.dll", &file_name[..base]), "включён")
    };
    let target = parent.join(&target_name);

    if !source.exists() {
        return Err(format!("Файл не найден: {file_name}"));
    }
    if target.exists() {
        return Err(format!(
            "Имя {target_name} уже занято — переименуйте файл вручную"
        ));
    }
    fs::rename(source, &target).map_err(|error| {
        format!("Не удалось изменить имя: {error}. Запустите приложение от имени администратора.")
    })?;
    Ok(format!("«{}» {action}. Перезапустите игру.", plugin.name))
}

/// Read the plugin names hidden for `game` from persisted settings.
///
/// Non-string entries and malformed data are ignored, matching Python's
/// `set(app_settings.get("plugins_hidden", {}).get(game, []))`.
pub fn hidden_for_game(
    settings: &serde_json::Value,
    game: &str,
) -> std::collections::HashSet<String> {
    settings
        .get("plugins_hidden")
        .and_then(serde_json::Value::as_object)
        .and_then(|games| games.get(game))
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Return a copy of `settings` with the hidden-plugin list for `game` replaced.
///
/// All other settings and games are preserved; the new list is sorted just
/// like Python's `sorted(self.plugin_mgr.hidden)`.
pub fn merge_hidden_plugins(
    settings: &serde_json::Value,
    game: &str,
    hidden: &std::collections::HashSet<String>,
) -> serde_json::Value {
    let mut root = settings.as_object().cloned().unwrap_or_default();
    let mut games = root
        .get("plugins_hidden")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut names: Vec<String> = hidden.iter().cloned().collect();
    names.sort();
    games.insert(
        game.to_string(),
        serde_json::Value::Array(names.into_iter().map(serde_json::Value::String).collect()),
    );
    root.insert("plugins_hidden".into(), serde_json::Value::Object(games));
    serde_json::Value::Object(root)
}

/// Build the Python toast tuple for a plugin toggle: title, body, kind.
pub fn plugin_toggle_feedback(error: bool, message: &str) -> (&'static str, String, &'static str) {
    let body = message.replace('\n', " ");
    if error {
        ("Ошибка", body, "Error")
    } else {
        ("Плагин", body, "Success")
    }
}

/// Auto-detect the plugins directory for a game (Steam install roots).
pub fn detect_dir(game: &str) -> Option<PathBuf> {
    let steam_dir = if game == "ats" {
        "American Truck Simulator"
    } else {
        "Euro Truck Simulator 2"
    };
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from("C:/Program Files (x86)/Steam/steamapps/common")
            .join(steam_dir)
            .join("bin")
            .join("win_x64")
            .join("plugins"),
        PathBuf::from("C:/Program Files/Steam/steamapps/common")
            .join(steam_dir)
            .join("bin")
            .join("win_x64")
            .join("plugins"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(
            home.join("Steam")
                .join("steamapps")
                .join("common")
                .join(steam_dir)
                .join("bin")
                .join("win_x64")
                .join("plugins"),
        );
    }
    candidates.into_iter().find(|path| path.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ets2_plugins_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file_count(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().filter_map(Result::ok).count()
    }

    #[test]
    fn scan_reads_enabled_and_disabled_dlls() {
        let dir = temp_dir("scan");
        fs::write(dir.join("alpha.dll"), b"abc").unwrap();
        fs::write(dir.join("beta.dll.disabled"), b"12345").unwrap();
        fs::write(dir.join("readme.txt"), b"ignore").unwrap();
        fs::create_dir(dir.join("folder.dll")).unwrap();

        let plugins = scan(Some(&dir));
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0].name, "alpha");
        assert!(plugins[0].enabled);
        assert_eq!(plugins[0].size, 3);
        assert!(plugins[0].modified > 0.0);
        assert_eq!(plugins[1].name, "beta");
        assert!(!plugins[1].enabled);
        assert_eq!(plugins[1].size, 5);
        assert!(scan(Some(&dir.join("missing"))).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn toggle_round_trip_never_deletes_the_plugin() {
        let dir = temp_dir("toggle");
        let dll = dir.join("fake.dll");
        fs::write(&dll, b"fake dll").unwrap();
        let disabled = dir.join("fake.dll.disabled");

        let plugin = &scan(Some(&dir))[0];
        let message = toggle(plugin).unwrap();
        assert!(message.contains("выключен"));
        assert!(!dll.exists());
        assert!(disabled.exists());
        assert_eq!(file_count(&dir), 1);

        let plugin = &scan(Some(&dir))[0];
        assert!(!plugin.enabled);
        let message = toggle(plugin).unwrap();
        assert!(message.contains("включён"));
        assert!(dll.exists());
        assert!(!disabled.exists());
        assert_eq!(file_count(&dir), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn toggle_refuses_missing_or_occupied_targets() {
        let dir = temp_dir("conflict");
        let dll = dir.join("fake.dll");
        fs::write(&dll, b"original").unwrap();
        let plugin = &scan(Some(&dir))[0];

        fs::write(dir.join("fake.dll.disabled"), b"occupant").unwrap();
        assert!(toggle(plugin).is_err());
        assert_eq!(fs::read_to_string(&dll).unwrap(), "original");
        assert_eq!(
            fs::read_to_string(dir.join("fake.dll.disabled")).unwrap(),
            "occupant"
        );

        let ghost = GamePlugin {
            path: dir.join("ghost.dll"),
            name: "ghost".to_string(),
            enabled: true,
            size: 0,
            modified: 0.0,
        };
        assert!(toggle(&ghost).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scan_with_error_matches_python_last_error_strings() {
        let dir = temp_dir("scan_error");
        let (plugins, error) = scan_with_error(Some(&dir));
        assert!(plugins.is_empty());
        assert_eq!(error, "");

        let (plugins, error) = scan_with_error(Some(&dir.join("missing")));
        assert!(plugins.is_empty());
        assert_eq!(error, "Папка плагинов не найдена");

        let not_a_dir = dir.join("not_a_dir");
        fs::write(&not_a_dir, b"file").unwrap();
        let (plugins, error) = scan_with_error(Some(&not_a_dir));
        assert!(plugins.is_empty());
        assert_eq!(error, "Папка плагинов не найдена");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn toggle_error_strings_are_exact() {
        let dir = temp_dir("toggle_strings");
        fs::write(dir.join("fake.dll"), b"fake dll").unwrap();

        let plugins = scan(Some(&dir));
        assert_eq!(
            toggle(&plugins[0]).unwrap(),
            "«fake» выключен. Перезапустите игру."
        );

        let plugins = scan(Some(&dir));
        assert!(!plugins[0].enabled);
        assert_eq!(
            toggle(&plugins[0]).unwrap(),
            "«fake» включён. Перезапустите игру."
        );

        fs::write(dir.join("fake.dll.disabled"), b"occupant").unwrap();
        let plugins = scan(Some(&dir));
        assert!(plugins[0].enabled);
        assert_eq!(
            toggle(&plugins[0]).unwrap_err(),
            "Имя fake.dll.disabled уже занято — переименуйте файл вручную"
        );

        let ghost = GamePlugin {
            path: dir.join("ghost.dll"),
            name: "ghost".to_string(),
            enabled: true,
            size: 0,
            modified: 0.0,
        };
        assert_eq!(toggle(&ghost).unwrap_err(), "Файл не найден: ghost.dll");

        let orphan = GamePlugin {
            path: dir.join("missing_parent").join("orphan.dll"),
            name: "orphan".to_string(),
            enabled: true,
            size: 0,
            modified: 0.0,
        };
        assert_eq!(toggle(&orphan).unwrap_err(), "Папка плагинов не найдена");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detect_dir_does_not_panic_for_either_game() {
        let _ = detect_dir("ets2");
        let _ = detect_dir("ats");
        let _ = detect_dir("unknown");
    }
}
